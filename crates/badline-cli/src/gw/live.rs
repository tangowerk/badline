//! Live disk (#70, M54 S2): a real disk in the Greaseweazle drive as the medium of
//! the emulated 1541. A worker thread owns the unit. It reads the whole disk first
//! (the emulation keeps running – nothing ever waits for the drive), then hands the
//! complete disk over; from then on it writes back what the emulated drive wrote
//! and reads it again to check the placement. The real 1541 reads from the first
//! bit under the head, the Greaseweazle needs index + a revolution per position –
//! reading on demand would stall the emulation, so the disk is only "inserted" once
//! every position is in memory.
//!
//! Disk changes are seen like a 1541 sees them: by the write-protect light barrier
//! (pin 28), which the jacket blocks while it slides out or in. The worker polls it
//! also with the motor off (the drive is selected only for the reading; on KC's
//! JA-551 that needs strap A cut and the motor jumper on MM). A removal takes the
//! disk out of the emulated drive at once (its own light barrier sees the jacket),
//! an insertion starts a new complete read; the new disk goes in when it is done.

use super::{DriveSel, Error, FluxTrack, Unit, track_intervals};
use badline_core::media::{Disk, HALF_TRACKS, TrackSource, d64, speed_zone};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Motor off after this long without work.
const IDLE_MOTOR_OFF: Duration = Duration::from_secs(3);
/// Light barrier polling interval (a jacket blocks it for 0.4-2 s).
const SENSE_EVERY: Duration = Duration::from_millis(50);
/// A level must hold this long to count (two polls).
const DEBOUNCE: Duration = Duration::from_millis(40);
/// Blocked this long after a jacket came in: the disk is write protected (no notch).
const STEADY: Duration = Duration::from_secs(3);
/// Light again this soon after STEADY: it was a slow insertion, not a protected disk.
const GRACE: Duration = Duration::from_secs(3);
/// Blocked this long after a removal: a protected disk went in without a gap.
const LEAVE_MAX: Duration = Duration::from_secs(5);

/// What the light barrier says happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SensorEvent {
    Removed,
    Inserted {
        protected: bool,
    },
    /// The disk taken for write protected has a notch after all (slow insertion).
    Unprotected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// A disk is in; `protected` = no notch (the barrier stays blocked).
    Present {
        protected: bool,
        grace_until: Option<Duration>,
    },
    /// The removed disk's jacket is still passing.
    Leaving { since: Duration },
    /// No disk (light passes).
    Empty,
    /// A jacket is coming in.
    Entering { since: Duration },
}

/// The write-protect light barrier as a disk-change detector (pure: fed with the
/// pin level and the time).
#[derive(Clone, Debug)]
struct Sensor {
    phase: Phase,
    /// Accepted (debounced) level: true = blocked (pin 28 low).
    blocked: bool,
    /// A level change waiting for the debounce: (level, first seen).
    cand: Option<(bool, Duration)>,
}

impl Sensor {
    /// Start with a disk in (`blocked` = it is write protected) or none.
    fn new(present: bool, blocked: bool) -> Sensor {
        Sensor {
            phase: if present {
                Phase::Present {
                    protected: blocked,
                    grace_until: None,
                }
            } else {
                Phase::Empty
            },
            blocked,
            cand: None,
        }
    }

    fn feed(&mut self, blocked: bool, t: Duration) -> Option<SensorEvent> {
        if blocked == self.blocked {
            self.cand = None;
        } else {
            match self.cand {
                Some((l, t0)) if l == blocked && t.saturating_sub(t0) >= DEBOUNCE => {
                    self.cand = None;
                    self.blocked = blocked;
                    if let Some(e) = self.edge(t0) {
                        return Some(e);
                    }
                }
                Some((l, _)) if l == blocked => {}
                _ => self.cand = Some((blocked, t)),
            }
        }
        self.timeout(t)
    }

    /// The accepted level changed at `t`.
    fn edge(&mut self, t: Duration) -> Option<SensorEvent> {
        let (phase, ev) = match (self.phase, self.blocked) {
            (
                Phase::Present {
                    protected: false, ..
                },
                true,
            ) => (Phase::Leaving { since: t }, Some(SensorEvent::Removed)),
            (
                Phase::Present {
                    protected: true,
                    grace_until: Some(g),
                },
                false,
            ) if t <= g => (
                Phase::Present {
                    protected: false,
                    grace_until: None,
                },
                Some(SensorEvent::Unprotected),
            ),
            (
                Phase::Present {
                    protected: true, ..
                },
                false,
            ) => (Phase::Empty, Some(SensorEvent::Removed)),
            (Phase::Leaving { .. }, false) => (Phase::Empty, None),
            (Phase::Empty, true) => (Phase::Entering { since: t }, None),
            (Phase::Entering { .. }, false) => (
                Phase::Present {
                    protected: false,
                    grace_until: None,
                },
                Some(SensorEvent::Inserted { protected: false }),
            ),
            (p, _) => (p, None),
        };
        self.phase = phase;
        ev
    }

    /// Long blocked phases decide by themselves.
    fn timeout(&mut self, t: Duration) -> Option<SensorEvent> {
        match self.phase {
            Phase::Entering { since } | Phase::Leaving { since }
                if self.blocked
                    && t.saturating_sub(since)
                        >= if matches!(self.phase, Phase::Entering { .. }) {
                            STEADY
                        } else {
                            LEAVE_MAX
                        } =>
            {
                self.phase = Phase::Present {
                    protected: true,
                    grace_until: Some(t + GRACE),
                };
                Some(SensorEvent::Inserted { protected: true })
            }
            Phase::Present {
                protected: true,
                grace_until: Some(g),
            } if t > g => {
                self.phase = Phase::Present {
                    protected: true,
                    grace_until: None,
                };
                None
            }
            _ => None,
        }
    }
}

struct State {
    /// Track pitch of the drive, once known.
    tpi96: Option<bool>,
    write_protect: bool,
    /// Per half-track: `None` = not read yet, `Some(track)` = read (or unreachable).
    cache: Vec<Option<Option<FluxTrack>>>,
    /// The complete disk went to the emulation.
    taken: bool,
    /// Tracks to write, in order.
    writes: VecDeque<(usize, FluxTrack)>,
    /// A write is in progress.
    writing: bool,
    /// Last position the real head was at (reads go nearest first).
    head: usize,
    /// Measured revolution in sample ticks.
    rev: u64,
    /// Fatal error (no unit, unit gone, no disk): nothing more happens.
    error: Option<String>,
    /// Write problems (verify failures, write protect), newest last.
    write_errors: Vec<String>,
    writes_done: usize,
    /// A disk is in the real drive (as the light barrier says).
    present: bool,
    /// A removal the host has not seen yet.
    removed: bool,
    /// Disk changes seen so far.
    changes: usize,
    stop: bool,
}

impl State {
    fn sensed(&mut self, ev: SensorEvent) {
        match ev {
            SensorEvent::Removed => {
                self.present = false;
                self.removed = true;
                self.changes += 1;
                self.taken = false;
                self.cache.iter_mut().for_each(|c| *c = None);
                if !self.writes.is_empty() {
                    let n = self.writes.len();
                    self.writes.clear();
                    self.write_errors
                        .push(format!("disk taken out: {n} track(s) were not written"));
                }
            }
            SensorEvent::Inserted { protected } => {
                self.present = true;
                self.write_protect = protected;
                self.changes += 1;
                self.taken = false;
                self.cache.iter_mut().for_each(|c| *c = None);
            }
            SensorEvent::Unprotected => self.write_protect = false,
        }
    }

    /// Positions the drive can reach: all on a 96 TPI drive, whole tracks 1-42 on
    /// a 48 TPI one (none while the pitch is unknown).
    fn reachable(&self, half: usize) -> bool {
        half < HALF_TRACKS
            && match self.tpi96 {
                Some(t) => t || half.is_multiple_of(2),
                None => false,
            }
    }

    fn cyl(&self, half: usize) -> i16 {
        (if self.tpi96 == Some(true) {
            half
        } else {
            half / 2
        }) as i16
    }

    fn total(&self) -> usize {
        (0..HALF_TRACKS).filter(|&h| self.reachable(h)).count()
    }

    fn read(&self) -> usize {
        (0..HALF_TRACKS)
            .filter(|&h| self.reachable(h) && self.cache[h].is_some())
            .count()
    }

    fn complete(&self) -> bool {
        self.present && self.tpi96.is_some() && self.read() == self.total()
    }
}

struct Shared {
    st: Mutex<State>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The core's view. The disk is handed over complete, so this only answers for
/// positions that are already cached (never blocks).
struct Source(Arc<Shared>);

impl TrackSource for Source {
    fn fetch(&self, half: usize) -> Option<FluxTrack> {
        self.0.lock().cache.get(half).cloned().flatten().flatten()
    }
}

/// Progress of a live disk for the status line.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Track pitch of the drive, once known.
    pub tpi96: Option<bool>,
    pub write_protect: bool,
    pub read: usize,
    pub total: usize,
    /// The disk is in the emulated drive.
    pub inserted: bool,
    pub writes_pending: usize,
    pub writes_done: usize,
    pub error: Option<String>,
    pub write_errors: Vec<String>,
    /// A disk is in the real drive.
    pub present: bool,
    /// Disk changes seen so far.
    pub changes: usize,
}

/// What [`LiveDisk::pump`] did to the emulated drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The disk is complete and went into the emulated drive.
    Inserted,
    /// The real disk was taken out, the emulated drive is empty now.
    Removed,
}

/// A real disk in a Greaseweazle drive, served to the emulation.
pub struct LiveDisk {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl LiveDisk {
    /// Start the worker: it opens the unit (after `after` finished – the previous
    /// live disk still writing back), checks the disk and reads all of it. Returns
    /// at once; [`LiveDisk::take_disk`] gives the disk when it is complete, errors
    /// show in [`LiveDisk::status`].
    pub fn open(
        device: Option<PathBuf>,
        sel: DriveSel,
        tpi96: Option<bool>,
        after: Option<JoinHandle<()>>,
    ) -> LiveDisk {
        let shared = Arc::new(Shared {
            st: Mutex::new(State {
                tpi96: None,
                write_protect: false,
                cache: vec![None; HALF_TRACKS],
                taken: false,
                writes: VecDeque::new(),
                writing: false,
                head: 0,
                rev: 0,
                error: None,
                write_errors: Vec::new(),
                writes_done: 0,
                present: true,
                removed: false,
                changes: 0,
                stop: false,
            }),
            cv: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("greaseweazle".into())
            .spawn(move || {
                if let Some(t) = after {
                    let _ = t.join();
                }
                let r = start(device, sel, tpi96, &worker);
                match r {
                    Ok(unit) => run(unit, sel, &worker),
                    Err(e) => {
                        worker.lock().error = Some(e);
                        worker.cv.notify_all();
                    }
                }
            })
            .ok();
        if thread.is_none() {
            shared.lock().error = Some("cannot start the Greaseweazle thread".into());
        }
        LiveDisk { shared, thread }
    }

    /// The whole disk, once every position is read (only once).
    pub fn take_disk(&self) -> Option<Disk> {
        let mut st = self.shared.lock();
        if st.taken || st.error.is_some() || !st.complete() {
            return None;
        }
        st.taken = true;
        let mut disk = Disk::live(Arc::new(Source(self.shared.clone())), 0, st.write_protect);
        for (h, t) in st.cache.iter().enumerate() {
            if let Some(Some(t)) = t {
                disk.tracks[h] = t.clone();
            }
        }
        Some(disk)
    }

    /// Block until the disk is complete (or failed) – for the CLI. `progress` gets
    /// (read, total) on every new position.
    pub fn wait_disk(&self, mut progress: impl FnMut(usize, usize)) -> Result<Disk, String> {
        let mut last = usize::MAX;
        loop {
            {
                let st = self.shared.lock();
                if let Some(e) = &st.error {
                    return Err(e.clone());
                }
                let (n, total) = (st.read(), st.total());
                if n != last && st.tpi96.is_some() {
                    last = n;
                    drop(st);
                    progress(n, total);
                }
            }
            if let Some(d) = self.take_disk() {
                return Ok(d);
            }
            let st = self.shared.lock();
            let _ = self.shared.cv.wait_timeout(st, Duration::from_millis(200));
        }
    }

    /// Queue a written track for the real disk (replaces an older queued copy).
    pub fn write(&self, half: usize, track: FluxTrack) {
        let mut st = self.shared.lock();
        if !st.reachable(half) {
            return;
        }
        st.writes.retain(|(h, _)| *h != half);
        st.writes.push_back((half, track));
        self.shared.cv.notify_all();
    }

    /// Wait until every queued write is on the disk (or the unit failed).
    pub fn flush(&self) {
        let mut st = self.shared.lock();
        while (!st.writes.is_empty() || st.writing) && st.error.is_none() {
            st = self.shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn status(&self) -> Status {
        let st = self.shared.lock();
        Status {
            tpi96: st.tpi96,
            write_protect: st.write_protect,
            read: st.read(),
            total: st.total(),
            inserted: st.taken,
            writes_pending: st.writes.len() + st.writing as usize,
            writes_done: st.writes_done,
            error: st.error.clone(),
            write_errors: st.write_errors.clone(),
            present: st.present,
            changes: st.changes,
        }
    }

    /// Finish in the background: write everything queued, then stop the worker.
    /// The handle ends when the unit is free again (pass it to the next `open`).
    pub fn finish_in_background(self) -> Option<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("greaseweazle-finish".into())
            .spawn(move || {
                self.flush();
                let st = self.status();
                for e in &st.write_errors {
                    eprintln!("real disk: {e}");
                }
                drop(self);
            })
            .ok()
    }
}

impl Drop for LiveDisk {
    fn drop(&mut self) {
        self.flush();
        self.shared.lock().stop = true;
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Open the unit and look at the disk: write protect, track pitch.
fn start(
    device: Option<PathBuf>,
    sel: DriveSel,
    tpi96: Option<bool>,
    sh: &Shared,
) -> Result<Unit, String> {
    let mut unit = Unit::open(device.as_deref())?;
    let rev = unit.info.sample_freq as u64 / 5;
    let (tpi, wp) = {
        let mut d = unit.drive(sel).map_err(String::from)?;
        let wp = d.write_protected().map_err(String::from)?;
        let tpi = match tpi96 {
            Some(t) => t,
            None => super::detect_tpi(&mut d).map_err(String::from)?.ok_or(
                "cannot tell the drive's track pitch from this disk (blank or \
                 non-standard): set it (48 for a 360 KB drive, 96 for 1.2 MB)",
            )?,
        };
        (tpi, wp)
    };
    let mut st = sh.lock();
    st.tpi96 = Some(tpi);
    st.write_protect = wp;
    st.rev = rev;
    sh.cv.notify_all();
    Ok(unit)
}

enum Job {
    Read(usize),
    Write(usize, FluxTrack),
}

/// Next job: the nearest unread position until the disk is complete, then writes.
fn next_job(st: &mut State) -> Option<Job> {
    if let Some(h) = (0..HALF_TRACKS)
        .filter(|&h| st.present && st.reachable(h) && st.cache[h].is_none())
        .min_by_key(|&h| h.abs_diff(st.head))
    {
        return Some(Job::Read(h));
    }
    let (h, t) = st.writes.pop_front()?;
    st.writing = true;
    Some(Job::Write(h, t))
}

fn run(mut unit: Unit, sel: DriveSel, sh: &Shared) {
    let t0 = Instant::now();
    let mut sensor = {
        let st = sh.lock();
        Sensor::new(true, st.write_protect)
    };
    let mut sense = |sh: &Shared, blocked: bool| {
        if let Some(ev) = sensor.feed(blocked, t0.elapsed()) {
            sh.lock().sensed(ev);
            sh.cv.notify_all();
        }
    };
    loop {
        // Idle with the motor off until there is work, watching the light barrier.
        loop {
            {
                let st = sh.lock();
                if st.stop {
                    return;
                }
                if st.error.is_some() {
                    drop(sh.cv.wait(st));
                    continue;
                }
                if !st.writes.is_empty() || (st.present && !st.complete()) {
                    break;
                }
                let _ = sh.cv.wait_timeout(st, SENSE_EVERY);
            }
            match unit.sense(sel) {
                Ok((p28, _)) => sense(sh, !p28),
                Err(e) => {
                    sh.lock().error = Some(e.msg);
                    sh.cv.notify_all();
                }
            }
        }
        let result = (|| -> Result<(), Error> {
            let mut d = unit.drive(sel)?;
            let mut idle_since = Instant::now();
            loop {
                let blocked = !d.pin(28)?;
                sense(sh, blocked);
                let job = {
                    let mut st = sh.lock();
                    if st.stop {
                        return Ok(());
                    }
                    match next_job(&mut st) {
                        Some(j) => j,
                        None => {
                            if idle_since.elapsed() > IDLE_MOTOR_OFF {
                                return Ok(());
                            }
                            let _ = sh.cv.wait_timeout(st, SENSE_EVERY);
                            continue;
                        }
                    }
                };
                match job {
                    Job::Read(h) => {
                        let (cyl, changes) = {
                            let st = sh.lock();
                            (st.cyl(h), st.changes)
                        };
                        let t = read(&mut d, sh, cyl, h)?;
                        let mut st = sh.lock();
                        // Never cache a read across a disk change.
                        if st.changes == changes && st.present {
                            st.cache[h] = Some(t);
                        }
                        st.head = h;
                    }
                    Job::Write(h, t) => {
                        let r = write(&mut d, sh, h, &t);
                        let mut st = sh.lock();
                        st.writing = false;
                        st.head = h;
                        match r {
                            Ok(back) => {
                                st.cache[h] = Some(Some(back));
                                st.writes_done += 1;
                            }
                            Err(e) if e.ack == 0 && e.msg.starts_with("verify") => {
                                st.write_errors.push(e.msg)
                            }
                            Err(e) if e.ack == super::ACK_WRPROT => st
                                .write_errors
                                .push(format!("track {}: disk is write protected", track_name(h))),
                            Err(e) => return Err(e),
                        }
                    }
                }
                sh.cv.notify_all();
                idle_since = Instant::now();
            }
        })();
        if let Err(e) = result {
            let mut st = sh.lock();
            st.error = Some(e.msg);
            st.writing = false;
            sh.cv.notify_all();
        }
    }
}

fn track_name(half: usize) -> String {
    format!("{}{}", half / 2 + 1, if half % 2 == 1 { ".5" } else { "" })
}

/// Standard sectors of whole track `half` decoded from `t` (0 for half tracks).
fn sectors(t: &FluxTrack, half: usize) -> usize {
    if half % 2 == 1 || half / 2 + 1 > 42 {
        return 0;
    }
    d64::read_sectors(t, (half / 2 + 1) as u8)
        .iter()
        .flatten()
        .count()
}

/// Read a position: a revolution spliced from a window that starts at once (no
/// wait for the index – the head comes from the previous read right behind it);
/// index to index when the splice is not clear, and two more revolutions when a
/// standard track misses sectors (the best one is kept).
fn read(
    d: &mut super::Drive,
    sh: &Shared,
    cyl: i16,
    half: usize,
) -> Result<Option<FluxTrack>, Error> {
    d.seek(cyl, 0)?;
    let zone = speed_zone((half / 2 + 1) as u8);
    let (rev_est, freq) = {
        let st = sh.lock();
        (st.rev, d.freq())
    };
    let want = if half.is_multiple_of(2) && half / 2 < 42 {
        d64::sectors((half / 2 + 1) as u8) as usize
    } else {
        usize::MAX
    };
    let mut best: Option<FluxTrack> = None;
    let w = d.read_window(super::splice_window(rev_est, freq))?;
    if let Some((times, rev)) = w.spliced(rev_est) {
        sh.lock().rev = rev;
        let t = FluxTrack::from_times(times, rev, zone);
        if want == usize::MAX || sectors(&t, half) >= want {
            return Ok(Some(t).filter(|t| !t.flux.is_empty()));
        }
        best = Some(t);
    }
    for revs in [1, 2] {
        let flux = d.read_flux(revs)?;
        if let Some((_, rev)) = flux.revolution(0) {
            sh.lock().rev = rev;
        }
        for t in (0..flux.revolutions()).filter_map(|k| flux.track(k, zone)) {
            if best
                .as_ref()
                .is_none_or(|b| sectors(&t, half) > sectors(b, half))
            {
                best = Some(t);
            }
        }
        let got = best.as_ref().map_or(0, |b| sectors(b, half));
        if got == 0 || got >= want {
            break;
        }
    }
    Ok(best.filter(|t| !t.flux.is_empty()))
}

/// Write a position and read it back: the written sectors must decode again (or,
/// for non-standard data, the transition count must match within 2 %).
fn write(
    d: &mut super::Drive,
    sh: &Shared,
    half: usize,
    t: &FluxTrack,
) -> Result<FluxTrack, Error> {
    let (rev, cyl) = {
        let st = sh.lock();
        (st.rev, st.cyl(half))
    };
    d.seek(cyl, 0)?;
    match track_intervals(t, rev) {
        Some(iv) => d.write_flux(&iv)?,
        None => d.erase((rev + rev / 10) as u32)?,
    }
    let back = d.read_flux(1)?;
    let zone = speed_zone((half / 2 + 1) as u8);
    let back = back.track(0, zone).unwrap_or_default();
    let (want, got) = (sectors(t, half), sectors(&back, half));
    let ok = if t.flux.is_empty() {
        true // erased
    } else if want > 0 {
        got >= want
    } else {
        let (a, b) = (t.flux.len() as i64, back.flux.len() as i64);
        (a - b).abs() * 50 <= a.max(1)
    };
    if !ok {
        return Err(Error {
            ack: 0,
            msg: format!(
                "verify failed on track {}: {got} of {want} sectors read back",
                track_name(half)
            ),
        });
    }
    Ok(back)
}

impl LiveDisk {
    /// Bring the emulated drive in line with the real one: a removal takes the disk
    /// out (timed, the emulated light barrier sees the jacket), a disk that is read
    /// completely goes in, and written tracks are queued for the real disk. Call it
    /// regularly from the thread that owns the machine; it never waits for the unit.
    pub fn pump(&self, m: &mut badline_core::c64::C64, device: u8) -> Option<Change> {
        let ours = |m: &mut badline_core::c64::C64| {
            m.drive(device)
                .and_then(|d| d.bus.mech.disk.as_ref())
                .is_some_and(|d| d.live.is_some())
        };
        let removed = std::mem::take(&mut self.shared.lock().removed);
        if removed {
            if ours(m) {
                m.insert_disk(device, None);
            }
            return Some(Change::Removed);
        }
        if let Some(disk) = self.take_disk() {
            m.insert_disk(device, Some(disk));
            return Some(Change::Inserted);
        }
        let written = m
            .drive(device)
            .and_then(|d| d.bus.mech.disk.as_ref())
            .and_then(|d| d.live.as_ref())
            .is_some_and(|l| l.written != 0);
        if written
            && self.collect(m, device, false) > 0
            && let Some(d) = m.disk_mut(device)
        {
            d.dirty = false;
        }
        None
    }

    /// Queue the tracks the emulated drive wrote since the last call. With `all`
    /// false the track the head is still writing stays until the head leaves it or
    /// the write ends (a later call picks it up). Returns the number queued.
    pub fn collect(&self, m: &mut badline_core::c64::C64, device: u8, all: bool) -> usize {
        let (head, writing) = m
            .drive(device)
            .map(|d| (d.bus.mech.half_track as usize, d.bus.mech.writing()))
            .unwrap_or((usize::MAX, false));
        let Some(disk) = m.disk_mut(device) else {
            return 0;
        };
        let Some(live) = disk.live.as_mut() else {
            return 0;
        };
        let mut mask = live.written;
        if !all && writing && head < HALF_TRACKS {
            mask &= !(1u128 << head);
        }
        live.written &= !mask;
        let mut n = 0;
        for h in (0..HALF_TRACKS).filter(|h| mask >> h & 1 != 0) {
            self.write(h, disk.tracks[h].clone());
            n += 1;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed a level timeline (start ms, blocked) sampled every 50 ms up to `end_ms`.
    fn run(s: &mut Sensor, steps: &[(u64, bool)], end_ms: u64) -> Vec<(u64, SensorEvent)> {
        let mut out = Vec::new();
        let mut t = 0;
        while t <= end_ms {
            let level = steps
                .iter()
                .rev()
                .find(|(at, _)| *at <= t)
                .is_some_and(|s| s.1);
            if let Some(e) = s.feed(level, Duration::from_millis(t)) {
                out.push((t, e));
            }
            t += 50;
        }
        out
    }

    fn kinds(ev: &[(u64, SensorEvent)]) -> Vec<SensorEvent> {
        ev.iter().map(|e| e.1).collect()
    }

    #[test]
    fn swap_of_unprotected_disks_like_measured() {
        // KC's JA-551, motor off: jacket out 29.03-29.47 s, in 31.73-32.92 s.
        let mut s = Sensor::new(true, false);
        let ev = run(
            &mut s,
            &[
                (0, false),
                (29_034, true),
                (29_466, false),
                (31_726, true),
                (32_921, false),
            ],
            40_000,
        );
        assert_eq!(
            kinds(&ev),
            [
                SensorEvent::Removed,
                SensorEvent::Inserted { protected: false }
            ]
        );
        // Removal reported while the jacket passes, insertion once the notch is there.
        assert!(ev[0].0 < 29_466 && ev[1].0 >= 32_921, "{ev:?}");
    }

    #[test]
    fn slow_two_second_jackets_still_pair_up() {
        // Motor on, before the strap was cut: 2.1 s and 1.6 s jacket passes.
        let mut s = Sensor::new(true, false);
        let ev = run(
            &mut s,
            &[
                (0, false),
                (18_523, true),
                (20_591, false),
                (23_374, true),
                (24_992, false),
            ],
            30_000,
        );
        assert_eq!(
            kinds(&ev),
            [
                SensorEvent::Removed,
                SensorEvent::Inserted { protected: false }
            ]
        );
    }

    #[test]
    fn protected_disks_in_and_out() {
        let mut s = Sensor::new(false, false);
        // A protected disk goes in: blocked for good.
        let ev = run(&mut s, &[(0, false), (1_000, true)], 10_000);
        assert_eq!(kinds(&ev), [SensorEvent::Inserted { protected: true }]);
        // Still blocked = still in; then taken out: light again.
        let mut ev = Vec::new();
        for t in (10_050..13_000).step_by(50) {
            if let Some(e) = s.feed(t < 11_000, Duration::from_millis(t)) {
                ev.push(e);
            }
        }
        assert_eq!(ev, [SensorEvent::Removed]);
    }

    #[test]
    fn very_slow_insertion_is_corrected_to_unprotected() {
        let mut s = Sensor::new(false, false);
        let ev = run(&mut s, &[(0, false), (1_000, true), (5_000, false)], 8_000);
        assert_eq!(
            kinds(&ev),
            [
                SensorEvent::Inserted { protected: true },
                SensorEvent::Unprotected
            ]
        );
    }

    #[test]
    fn glitches_shorter_than_the_debounce_are_ignored() {
        let mut s = Sensor::new(true, false);
        let mut ev = Vec::new();
        for (t, l) in [
            (0, false),
            (50, true),
            (60, false),
            (100, false),
            (150, false),
        ] {
            ev.extend(s.feed(l, Duration::from_millis(t)));
        }
        assert!(ev.is_empty(), "{ev:?}");
    }

    #[test]
    fn removal_and_protected_insertion_without_a_gap() {
        // Unprotected disk out, protected one in right away: the barrier never clears.
        let mut s = Sensor::new(true, false);
        let ev = run(&mut s, &[(0, false), (1_000, true)], 9_000);
        assert_eq!(
            kinds(&ev),
            [
                SensorEvent::Removed,
                SensorEvent::Inserted { protected: true }
            ]
        );
    }
}
