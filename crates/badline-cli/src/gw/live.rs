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
/// Partial tracks go to the host every this much of new stream.
const PUSH_EVERY: Duration = Duration::from_millis(2);
/// From sending the read command to the unit's first sample (estimated angles
/// before the stream's first index pulse use it).
const STREAM_LAT: Duration = Duration::from_micros(250);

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
    /// Live streaming: the disk goes in at once, the real head follows the
    /// emulated one and streams what passes under it.
    live: bool,
    /// Half-track the emulated head is on (live).
    want: Option<usize>,
    /// Positions the host needs complete soon (a write waits for them).
    urgent: u128,
    /// Latest partial track per position (live, not complete yet).
    partial: Vec<Option<FluxTrack>>,
    /// Tracks for the host to put into the emulated disk, oldest first.
    updates: Vec<Update>,
    /// Real rotation: wall time of an index pulse and the revolution time.
    phase: Option<(Instant, Duration)>,
    /// How far the predicted index was off at the last stream, µs.
    phase_err_us: Option<i64>,
    stop: bool,
}

/// A track for the emulated disk (live streaming).
#[derive(Clone, Debug)]
pub struct Update {
    pub half: usize,
    pub track: FluxTrack,
    /// The whole revolution (otherwise what arrived so far).
    pub complete: bool,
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
                self.partial.iter_mut().for_each(|c| *c = None);
                self.updates.clear();
                self.urgent = 0;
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
                self.partial.iter_mut().for_each(|c| *c = None);
                self.updates.clear();
                self.urgent = 0;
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
    /// Streamed live (the disk is in before it is read completely).
    pub live: bool,
    /// How far the predicted real rotation was off at the last stream, µs.
    pub phase_err_us: Option<i64>,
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
    host: Mutex<Host>,
}

/// What the emulation side knows (live streaming).
#[derive(Default)]
struct Host {
    /// Per position: the track last put into the emulated disk and whether it was
    /// the whole revolution.
    supplied: Vec<Option<(FluxTrack, bool)>>,
    /// Positions the emulated drive wrote before their real track was complete:
    /// the write goes out merged once it is.
    owned: u128,
    /// Positions the emulated drive wrote since the disk went in: its version is
    /// what the real disk gets, so streamed tracks (maybe read before the write
    /// reached the real disk) never replace it again.
    mine: u128,
    /// Last rotation adjustment.
    locked_at: Option<Instant>,
    /// The angle was set from the real rotation since the disk went in.
    jumped: bool,
    /// The speed went back to the real one after streaming.
    settled: bool,
    /// Last measured phase error of the emulated disk, ms (+ = behind).
    lock_err_ms: Option<f64>,
}

/// The emulated disk runs this far behind the real one: what the emulated head
/// reads has passed the real head that long ago (USB, emulation chunks).
const LAG: Duration = Duration::from_millis(4);
/// Rotation adjustment interval and limit while streaming (0.05 %: a real motor
/// drifts that much, a copier measuring a track does not notice it).
const LOCK_EVERY: Duration = Duration::from_millis(50);
const LOCK_MAX: f64 = 0.0005;
/// A phase error above this (in revolutions, 6 ms) is set right at once.
const JUMP_OVER: f64 = 0.03;

impl LiveDisk {
    /// Start the worker: it opens the unit (after `after` finished – the previous
    /// live disk still writing back), checks the disk and reads all of it. Returns
    /// at once; [`LiveDisk::take_disk`] gives the disk when it is complete, errors
    /// show in [`LiveDisk::status`]. `live` (only for an emulation paced in real
    /// time): the disk is given at once and streamed in while the emulated head
    /// moves – [`LiveDisk::pump`] keeps both in step.
    pub fn open(
        device: Option<PathBuf>,
        sel: DriveSel,
        tpi96: Option<bool>,
        after: Option<JoinHandle<()>>,
        live: bool,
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
                live,
                want: None,
                urgent: 0,
                partial: vec![None; HALF_TRACKS],
                updates: Vec::new(),
                phase: None,
                phase_err_us: None,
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
        LiveDisk {
            shared,
            thread,
            host: Mutex::new(Host {
                supplied: vec![None; HALF_TRACKS],
                ..Host::default()
            }),
        }
    }

    /// The whole disk, once every position is read (only once).
    pub fn take_disk(&self) -> Option<Disk> {
        let mut st = self.shared.lock();
        let ready = if st.live {
            // In once the track under the emulated head is whole: a DOS command
            // typed right away must find data there (a blank start track = the
            // DOS's initialisation fails and LOAD"*" says FILE NOT FOUND).
            st.present
                && st.tpi96.is_some()
                && st
                    .want
                    .and_then(|w| reachable_pos(&st, w))
                    .is_none_or(|w| st.cache[w].is_some())
        } else {
            st.complete()
        };
        if st.taken || st.error.is_some() || !ready {
            return None;
        }
        st.taken = true;
        let mut disk = Disk::live(Arc::new(Source(self.shared.clone())), 0, st.write_protect);
        for h in 0..HALF_TRACKS {
            if let Some(t) = st.cache[h]
                .clone()
                .flatten()
                .or_else(|| st.partial[h].clone())
            {
                disk.tracks[h] = t;
            }
        }
        st.updates.clear();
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

    /// Last measured phase error of the emulated disk against the real one, ms.
    pub fn lock_error_ms(&self) -> Option<f64> {
        self.host
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lock_err_ms
    }

    /// The disk is in the emulated drive but still being streamed in (the emulation
    /// must run in real time until it is complete).
    pub fn streaming(&self) -> bool {
        let st = self.shared.lock();
        st.live && st.taken && st.present && !st.complete()
    }

    /// The real disk's speed once a revolution was measured (rpm).
    pub fn rpm(&self) -> Option<f64> {
        let st = self.shared.lock();
        st.phase.map(|(_, rev)| 60.0 / rev.as_secs_f64().max(0.01))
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
            live: st.live,
            phase_err_us: st.phase_err_us,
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
    // The head may be anywhere (another program, lost steps): find track 0 again.
    unit.reset()?;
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
    /// Stream a position; true = the emulated head is on it (partials go out).
    Stream(usize, bool),
    Write(usize, FluxTrack),
}

/// Next job. Complete-first: the nearest unread position until the disk is
/// complete, then writes. Live: the emulated head's position, writes, then the
/// rest (urgent ones first, then nearest to the emulated head).
fn next_job(st: &mut State) -> Option<Job> {
    let unread = |st: &State, h: usize| st.present && st.reachable(h) && st.cache[h].is_none();
    if st.live {
        if let Some(h) = st
            .want
            .and_then(|h| reachable_pos(st, h))
            .filter(|&h| unread(st, h))
        {
            return Some(Job::Stream(h, true));
        }
        if let Some((h, t)) = st.writes.pop_front() {
            st.writing = true;
            return Some(Job::Write(h, t));
        }
        let base = st.want.unwrap_or(st.head);
        return (0..HALF_TRACKS)
            .filter(|&h| unread(st, h))
            .min_by_key(|&h| (st.urgent >> h & 1 == 0, h.abs_diff(base)))
            .map(|h| Job::Stream(h, false));
    }
    if let Some(h) = (0..HALF_TRACKS)
        .filter(|&h| unread(st, h))
        .min_by_key(|&h| h.abs_diff(st.head))
    {
        return Some(Job::Read(h));
    }
    let (h, t) = st.writes.pop_front()?;
    st.writing = true;
    Some(Job::Write(h, t))
}

/// The position the real drive serves for emulated half-track `h`: itself on a
/// 96 TPI drive; on a 48 TPI one only whole tracks exist (a half track reads as
/// empty there, like an unformatted one).
fn reachable_pos(st: &State, h: usize) -> Option<usize> {
    st.reachable(h).then_some(h)
}

fn run(mut unit: Unit, sel: DriveSel, sh: &Shared) {
    let t0 = Instant::now();
    let mut recal_at = 0;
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
            // A new disk: find track 0 again (cheap – the motor starts anyway).
            let changes = sh.lock().changes;
            if changes != recal_at {
                recal_at = changes;
                unit.reset()?;
            }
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
                    Job::Stream(h, head) => {
                        let t = stream(&mut d, sh, h, head)?;
                        let mut st = sh.lock();
                        st.head = h;
                        if let Some((t, complete)) = t
                            && complete
                            && st.present
                        {
                            st.partial[h] = None;
                            st.urgent &= !(1u128 << h);
                            st.cache[h] = Some(Some(t.clone()).filter(|t| !t.flux.is_empty()));
                            st.updates.push(Update {
                                half: h,
                                track: t,
                                complete: true,
                            });
                        }
                    }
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

/// Stream position `half` for one revolution: what passes under the real head goes
/// out as it comes when `head` (the emulated head is there), the whole track at the
/// end. None when it was cut short (the emulated head moved on, disk change, stop).
fn stream(
    d: &mut super::Drive,
    sh: &Shared,
    half: usize,
    head: bool,
) -> Result<Option<(FluxTrack, bool)>, Error> {
    let (cyl, rev, phase, changes) = {
        let st = sh.lock();
        (st.cyl(half), st.rev, st.phase, st.changes)
    };
    d.seek(cyl, 0)?;
    let freq = d.freq() as u64;
    let ticks_of = |t: Duration| (t.as_nanos() as u64 * freq / 1_000_000_000).max(1);
    let zone = speed_zone((half / 2 + 1) as u8);
    let t_cmd = Instant::now();
    // One revolution plus enough to find the seam by matching (see `Flux::spliced`).
    d.begin_stream(super::splice_window(rev, freq as u32), 0)?;
    let tick0 = t_cmd + STREAM_LAT;
    let mut dec = super::FluxDecoder::default();
    let mut buf = vec![0u8; 1 << 16];
    let mut pushed = 0;
    let limit = Duration::from_nanos(rev * 1_000_000_000 / freq) + Duration::from_millis(500);
    // Angle 0 of this stream, fixed once and kept for every piece and the finished
    // track: pieces that moved under an emulated head reading them would hand it
    // another sector's data block (with a good checksum). From the predicted real
    // rotation; on the very first stream (rotation unknown) from its first index
    // pulse – nothing goes out before it.
    let mut r_fixed = phase.map(|p| reference(&[], Some(p), tick0, freq));
    loop {
        let n = d.stream_read(&mut buf, Duration::from_millis(5))?;
        if n > 0 && dec.feed(&buf[..n])? {
            break;
        }
        if t_cmd.elapsed() > limit {
            return Err("Greaseweazle: flux stream stalled".to_string().into());
        }
        let head = {
            let st = sh.lock();
            let elsewhere = st.want.is_some_and(|w| {
                w != half && reachable_pos(&st, w).is_some_and(|w| st.cache[w].is_none())
            });
            if st.stop || st.changes != changes || elsewhere {
                drop(st);
                d.abort_stream()?;
                return Ok(None);
            }
            // A prefetch the emulated head stepped onto: its pieces go out from now
            // on too (else the head saw an empty track until the stream ended).
            head || st.want == Some(half)
        };
        if r_fixed.is_none()
            && let Some(&i0) = dec.index.first()
        {
            // The real rotation is known from now on (the host sets the emulated
            // disk's angle before the first data go in).
            r_fixed = Some(i0);
            sh.lock().phase = Some((
                tick0 + Duration::from_nanos(i0 * 1_000_000_000 / freq),
                Duration::from_nanos(rev * 1_000_000_000 / freq),
            ));
        }
        if head
            && let Some(r) = r_fixed
            && dec.time() >= pushed + ticks_of(PUSH_EVERY)
            && !dec.flux.is_empty()
        {
            pushed = dec.time();
            let t = to_track(&dec.flux, r, rev, zone);
            let mut st = sh.lock();
            if st.changes == changes && st.present {
                st.partial[half] = Some(t.clone());
                st.updates.push(Update {
                    half,
                    track: t,
                    complete: false,
                });
            }
        }
    }
    d.end_stream()?;
    // The real rotation, from the index pulses (for the next streams' prediction).
    let mut rev_now = rev;
    if let Some(&i0) = dec.index.first() {
        if let Some(&i1) = dec.index.get(1) {
            rev_now = i1 - i0;
        }
        let est = reference(&[], phase, tick0, freq);
        let mut st = sh.lock();
        st.rev = rev_now;
        st.phase = Some((
            tick0 + Duration::from_nanos(i0 * 1_000_000_000 / freq),
            Duration::from_nanos(rev_now * 1_000_000_000 / freq),
        ));
        if phase.is_some() {
            let e = (est as i64 - i0 as i64).rem_euclid(rev_now as i64);
            let e = if e > rev_now as i64 / 2 {
                e - rev_now as i64
            } else {
                e
            };
            st.phase_err_us = Some(e * 1_000_000 / freq as i64);
        }
    }
    let r = r_fixed.unwrap_or_else(|| reference(&dec.index, phase, tick0, freq));
    // Index-referenced tracks turned into this stream's angles (the pieces that
    // already went out were placed by `r`).
    let skew = dec.index.first().map_or(0, |&i0| {
        let d = (i0 as i128 - r as i128).rem_euclid(rev as i128) as u128;
        (d * badline_core::media::REV as u128 / rev as u128) as u32
    });
    // The whole revolution cut at a transition matched one turn later: exact
    // length, no seam. Cutting it by a predicted revolution time instead left a few
    // bits doubled or missing at the cut – a data block there failed its checksum
    // in the 1541 (23 READ ERROR) while our sector decoder still read it.
    let flux = super::Flux {
        flux: dec.flux.clone(),
        index: dec.index.clone(),
        freq: freq as u32,
    };
    let t = match flux.spliced(rev) {
        Some((times, rev_true)) => {
            sh.lock().rev = rev_true;
            rotate(&super::track_of(times, rev_true, zone), skew)
        }
        None => to_track(&dec.flux, r, rev_now, zone),
    };
    let want = if half.is_multiple_of(2) && half / 2 < 42 {
        d64::sectors((half / 2 + 1) as u8) as usize
    } else {
        0
    };
    if misplaced(d, &t, half)? {
        return Ok(None);
    }
    let got = sectors(&t, half);
    if got > 0 && got < want {
        // A sector read badly in this revolution: the careful reads.
        let best = read(d, sh, cyl, half)?.unwrap_or_default();
        if sectors(&best, half) > got {
            return Ok(Some((rotate(&best, skew), true)));
        }
    }
    Ok(Some((t, true)))
}

/// The head is not where the unit thinks (lost steps somewhere in the middle of
/// the disk, where the track-0 sensor can't tell): no sector of the expected track,
/// but sectors of a neighbour. Then recalibrate; true = the read must be redone.
fn misplaced(d: &mut super::Drive, t: &FluxTrack, half: usize) -> Result<bool, Error> {
    if half % 2 == 1 || half / 2 + 1 > 40 || sectors(t, half) > 0 {
        return Ok(false);
    }
    let track = half / 2 + 1;
    let other = (track.saturating_sub(3).max(1)..=(track + 3).min(42))
        .filter(|&o| o != track)
        .any(|o| d64::read_sectors(t, o as u8).iter().flatten().count() > 0);
    if other {
        d.recalibrate()?;
    }
    Ok(other)
}

/// Stream tick of angle 0: the stream's first index pulse, else the one predicted
/// from the last known rotation (wall clock), else the stream start.
fn reference(index: &[u64], phase: Option<(Instant, Duration)>, tick0: Instant, freq: u64) -> u64 {
    if let Some(&i) = index.first() {
        return i;
    }
    let Some((at, rev)) = phase else {
        return 0;
    };
    let rev_ns = rev.as_nanos().max(1) as i128;
    let d = if at >= tick0 {
        (at - tick0).as_nanos() as i128
    } else {
        -((tick0 - at).as_nanos() as i128)
    };
    (d.rem_euclid(rev_ns) as u64) * freq / 1_000_000_000
}

/// `t` turned by `by` angle units (an angle a becomes a + by).
/// Angle of the middle of the longest stretch of a track that holds no sector part
/// (header: sync + 10 GCR bytes, data block: sync + 325) – where a write seam does
/// no harm. None without syncs (non-standard data: written as it is).
fn splice_gap(t: &FluxTrack) -> Option<u32> {
    let bits = t.to_bits(0, false);
    let n = bits.bits as usize;
    if n < 1000 {
        return None;
    }
    let bit = |i: usize| bits.bit((i % n) as u32);
    // Start of a busy stretch (the sync's first 1) and its end, in bits.
    let mut busy: Vec<(usize, usize)> = Vec::new();
    // Start in a 0 so a sync crossing the end of the stream is seen whole.
    let z = (0..n).find(|&i| !bit(i))?;
    let mut ones = 0;
    for i in z + 1..=z + n {
        if bit(i) {
            ones += 1;
            continue;
        }
        if ones >= 10 {
            let first = (0..10).fold(0u32, |v, j| v << 1 | bit(i + j) as u32);
            // GCR of $08 (header) starts 01010 01001…, of $07 (data) 01010 10111.
            let len = if first >> 5 == 0b01010 && first & 31 == 0b01001 {
                10
            } else {
                325
            };
            busy.push((i - ones, i + len * 8));
        }
        ones = 0;
    }
    if busy.is_empty() {
        return None;
    }
    let mut best = (0usize, 0usize);
    for (k, &(_, end)) in busy.iter().enumerate() {
        let next = busy.get(k + 1).map_or(busy[0].0 + n, |b| b.0);
        if next > end && next - end > best.1 {
            best = (end, next - end);
        }
    }
    if best.1 == 0 {
        return None;
    }
    let mid = (best.0 + best.1 / 2) % n;
    Some((mid as u64 * badline_core::media::REV as u64 / n as u64) as u32)
}

fn rotate(t: &FluxTrack, by: u32) -> FluxTrack {
    let rev = badline_core::media::REV;
    let mut a: Vec<u32> = t.flux.iter().map(|&x| (x + by % rev) % rev).collect();
    a.sort_unstable();
    a.dedup();
    FluxTrack {
        flux: Arc::new(a),
        cells: t.cells,
    }
}

/// One revolution of stream transitions (from the first) as a track: angles from
/// the index reference `r` with `rev` ticks per turn.
fn to_track(flux: &[u64], r: u64, rev: u64, zone: u8) -> FluxTrack {
    let rev = rev.max(1);
    let Some(&first) = flux.first() else {
        return FluxTrack::default();
    };
    let mut a: Vec<u32> = flux
        .iter()
        .take_while(|&&t| t < first + rev)
        .map(|&t| {
            let p = (t as i128 - r as i128).rem_euclid(rev as i128) as u128;
            (p * badline_core::media::REV as u128 / rev as u128) as u32
        })
        .collect();
    a.sort_unstable();
    a.dedup();
    super::equalize(&FluxTrack {
        flux: Arc::new(a),
        cells: badline_core::media::REV / (4 * (16 - zone as u32)),
    })
}

/// A track the emulated drive wrote before its real contents were all known:
/// where its version `emu` differs from what it was given (`supplied`), it wrote –
/// those stretches come from `emu`, everything else from the complete `real`.
fn merge(real: &FluxTrack, supplied: &FluxTrack, emu: &FluxTrack) -> FluxTrack {
    // Differences closer than this belong to one written stretch (~0.1 ms).
    const JOIN: u32 = badline_core::media::REV / 2000;
    let (s, e) = (&supplied.flux, &emu.flux);
    let mut diff = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < s.len() || j < e.len() {
        match (s.get(i), e.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) if a < b => {
                diff.push(*a);
                i += 1;
            }
            (Some(_), Some(b)) => {
                diff.push(*b);
                j += 1;
            }
            (Some(a), None) => {
                diff.push(*a);
                i += 1;
            }
            (None, Some(b)) => {
                diff.push(*b);
                j += 1;
            }
            (None, None) => break,
        }
    }
    if diff.is_empty() {
        return real.clone();
    }
    let mut spans: Vec<(u32, u32)> = Vec::new();
    for d in diff {
        match spans.last_mut() {
            Some(sp) if d - sp.1 <= JOIN => sp.1 = d,
            _ => spans.push((d, d)),
        }
    }
    // The track is a ring: a stretch written across angle 0 (a whole-track write
    // always is) shows up as one span at the start and one at the end, with a
    // sliver at 0 between them that must not take old transitions.
    let rev = badline_core::media::REV;
    let (first, last) = (spans[0], spans[spans.len() - 1]);
    let wraps = first.0 + (rev - last.1) <= JOIN;
    let inside = |a: u32| {
        let k = spans.partition_point(|sp| sp.1 < a);
        spans.get(k).is_some_and(|sp| sp.0 <= a) || wraps && (a < first.0 || a > last.1)
    };
    let mut out: Vec<u32> = real
        .flux
        .iter()
        .copied()
        .filter(|&a| !inside(a))
        .chain(e.iter().copied().filter(|&a| inside(a)))
        .collect();
    out.sort_unstable();
    out.dedup();
    FluxTrack {
        flux: Arc::new(out),
        cells: if real.cells != 0 {
            real.cells
        } else {
            emu.cells
        },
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
    let t = read_once(d, sh, cyl, half)?;
    if let Some(t) = &t
        && misplaced(d, t, half)?
    {
        return read_once(d, sh, cyl, half);
    }
    Ok(t)
}

fn read_once(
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
        let t = super::track_of(times, rev, zone);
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
    // A write that does not read back is written again (dust, a weak spot passing
    // under the head) – twice more, then it is reported.
    let mut tries = 0;
    loop {
        match write_once(d, sh, half, t) {
            Err(e) if e.ack == 0 && e.msg.starts_with("verify") && tries < 2 => tries += 1,
            r => return r,
        }
    }
}

fn write_once(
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
    // The write runs from the index pulse to the next one, so its seam (where the
    // write current goes off on what it wrote first) is at the index. A 1541 has no
    // index sensor and puts the sectors of a whole-track write anywhere – one of them
    // would be cut. So the track is turned to put the seam into its longest gap
    // between sectors (the 1541 does not see the absolute angle).
    let turned;
    let t = match splice_gap(t) {
        Some(mid) => {
            turned = rotate(t, badline_core::media::REV - mid);
            &turned
        }
        None => t,
    };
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
        let (removed, live) = {
            let mut st = self.shared.lock();
            (std::mem::take(&mut st.removed), st.live)
        };
        if removed {
            if ours(m) {
                m.insert_disk(device, None);
            }
            let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
            h.supplied.iter_mut().for_each(|s| *s = None);
            h.owned = 0;
            h.mine = 0;
            return Some(Change::Removed);
        }
        if live {
            // Not in yet: the worker reads the track under the emulated head first.
            let head = m.drive(device).map(|d| d.bus.mech.half_track as usize);
            let mut st = self.shared.lock();
            if !st.taken && st.want != head {
                st.want = head;
                self.shared.cv.notify_all();
            }
        }
        if let Some(disk) = self.take_disk() {
            if live {
                let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
                let st = self.shared.lock();
                for (i, t) in disk.tracks.iter().enumerate() {
                    h.supplied[i] =
                        (!t.flux.is_empty()).then(|| (t.clone(), st.cache[i].is_some()));
                }
                h.owned = 0;
                h.mine = 0;
                h.locked_at = None;
                h.jumped = false;
            }
            m.insert_disk(device, Some(disk));
            if live {
                self.lock_rotation(m, device, true);
            }
            return Some(Change::Inserted);
        }
        if live && ours(m) {
            self.pump_live(m, device);
            return None;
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

    /// Live streaming, per emulation chunk: tell the worker where the emulated head
    /// is, put arrived tracks in, hand over writes, keep the rotation in step.
    fn pump_live(&self, m: &mut badline_core::c64::C64, device: u8) {
        let Some(head) = m.drive(device).map(|d| d.bus.mech.half_track as usize) else {
            return;
        };
        let updates = {
            let mut st = self.shared.lock();
            if st.want != Some(head) {
                st.want = Some(head);
                self.shared.cv.notify_all();
            }
            std::mem::take(&mut st.updates)
        };
        // The rotation first: the very first data come with the first known phase,
        // and the emulated disk must stand at the real angle before they go in.
        self.lock_rotation(m, device, false);
        let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
        for u in updates {
            if (h.owned | h.mine) >> u.half & 1 != 0 {
                continue;
            }
            let ok = m.set_live_track(device, u.half, u.track.clone());
            if ok {
                h.supplied[u.half] = Some((u.track, u.complete));
            }
        }
        // Writes: a track whose real contents went in whole goes back as it is; one
        // written before that waits for the real track and goes back merged.
        // The track under the head is taken only once the motor stands (or the head
        // left): taking it reaches into the drive (`disk_mut` = a host change), and the
        // DOS format measures a track over several writes and reads in a row.
        let busy = m
            .drive(device)
            .is_some_and(|d| d.bus.mech.writing() || d.bus.mech.rpm() > 0.0);
        let mask = m
            .drive(device)
            .and_then(|d| d.bus.mech.disk.as_ref())
            .and_then(|d| d.live.as_ref())
            .map_or(0, |l| l.written)
            & !if busy { 1u128 << head } else { 0 };
        if mask != 0 || h.owned != 0 {
            let complete: Vec<Option<FluxTrack>> = {
                let st = self.shared.lock();
                (0..HALF_TRACKS)
                    .map(|i| st.cache[i].clone().map(Option::unwrap_or_default))
                    .collect()
            };
            if let Some(disk) = m.disk_mut(device) {
                if let Some(l) = disk.live.as_mut() {
                    l.written &= !mask;
                }
                disk.dirty = false;
                h.mine |= mask;
                for i in (0..HALF_TRACKS).filter(|i| mask >> i & 1 != 0) {
                    let t = disk.tracks[i].clone();
                    if h.supplied[i].as_ref().is_some_and(|s| s.1) && h.owned >> i & 1 == 0 {
                        self.write(i, t.clone());
                        h.supplied[i] = Some((t, true));
                    } else {
                        h.owned |= 1u128 << i;
                        self.shared.lock().urgent |= 1u128 << i;
                    }
                }
            }
            let owned = h.owned;
            for i in (0..HALF_TRACKS).filter(|i| owned >> i & 1 != 0) {
                let Some(real) = &complete[i] else { continue };
                let Some(disk) = m.disk_mut(device) else {
                    break;
                };
                if disk.live.as_ref().is_some_and(|l| l.written >> i & 1 != 0) {
                    continue; // still being written: next time
                }
                // Not under the head: the drive may be reading back what it just
                // wrote (copiers verify every track) – swapping the track there
                // restarts its read logic mid-byte. It goes in once the head moved.
                if i == head {
                    continue;
                }
                let empty = FluxTrack::default();
                let s = h.supplied[i].as_ref().map_or(&empty, |s| &s.0);
                let merged = merge(real, s, &disk.tracks[i]);
                if m.set_live_track(device, i, merged.clone()) {
                    self.write(i, merged.clone());
                    h.supplied[i] = Some((merged, true));
                    h.owned &= !(1u128 << i);
                }
            }
        }
        drop(h);
    }

    /// Keep the emulated disk's rotation `LAG` behind the real one while tracks are
    /// still streamed: set the angle (`jump`, a disk just put in) or nudge the speed.
    fn lock_rotation(&self, m: &mut badline_core::c64::C64, device: u8, mut jump: bool) {
        let (phase, streaming) = {
            let st = self.shared.lock();
            (st.phase, !st.complete())
        };
        let Some((at, rev)) = phase else { return };
        let now = Instant::now();
        let rev_s = rev.as_secs_f64().max(0.01);
        let rpm = 60.0 / rev_s;
        let real_centi = (rpm * 100.0).round() as u32;
        let Some((mut cfg, speed, writing, head, written)) = m.drive(device).map(|d| {
            let mech = &d.bus.mech;
            let written = mech
                .disk
                .as_ref()
                .and_then(|d| d.live.as_ref())
                .map_or(0, |l| l.written);
            (
                mech.config(),
                mech.rpm(),
                mech.writing(),
                mech.half_track as usize,
                written,
            )
        }) else {
            return;
        };
        // No jump while the drive writes (a jump tears the written data, a sector
        // across it breaks) or while the head is on a track the emulation wrote (a
        // format or a copier lays out a track over several revolutions). The speed
        // is nudged all the time instead, but only within a real motor's drift:
        // pausing it there let the phase error pile up, and the large nudge that
        // followed changed the speed by 0.4 % while a copier measured the next
        // track (sectors written behind the wrong headers).
        let mine = self.host.lock().unwrap_or_else(|e| e.into_inner()).mine;
        let no_jump = writing || head < HALF_TRACKS && (written | mine) >> head & 1 != 0;
        {
            let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
            // The real rotation became known: one jump, then only speed nudges.
            jump |= !h.jumped;
            h.jumped = true;
            if !jump && !streaming {
                // Everything is in: the plain real speed from now on.
                if cfg.rpm_centi != real_centi && !h.settled {
                    h.settled = true;
                    cfg.rpm_centi = real_centi;
                    m.set_drive_config(device, cfg);
                }
                return;
            }
            h.settled = false;
            if !jump && h.locked_at.is_some_and(|t| now - t < LOCK_EVERY) {
                return;
            }
            h.locked_at = Some(now);
        }
        // A stopped or ramping motor: the real disk keeps turning – catch up once
        // the emulated one runs at speed again.
        if !jump && (speed - cfg.rpm_centi as f64 / 100.0).abs() > 0.03 * rpm {
            return;
        }
        let since = if now >= at {
            (now - at).as_secs_f64()
        } else {
            -(at - now).as_secs_f64()
        };
        let target = (since - LAG.as_secs_f64()).rem_euclid(rev_s) / rev_s;
        cfg.wobble = false;
        let e = match m.disk_angle(device) {
            Some(a) => {
                (target - a as f64 / badline_core::media::REV as f64 + 0.5).rem_euclid(1.0) - 0.5
            }
            None => return,
        };
        self.host
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lock_err_ms = Some(e * rev_s * 1000.0);
        if (jump || e.abs() > JUMP_OVER) && !no_jump {
            m.set_disk_angle(device, (target * badline_core::media::REV as f64) as u32);
            cfg.rpm_centi = real_centi;
            m.set_drive_config(device, cfg);
            return;
        }
        let k = (0.4 * e).clamp(-LOCK_MAX, LOCK_MAX);
        let centi = (rpm * (1.0 + k) * 100.0).round() as u32;
        if centi != cfg.rpm_centi {
            cfg.rpm_centi = centi;
            m.set_drive_config(device, cfg);
        }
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

    /// A whole-track write from index to index damages what lies at the index (the
    /// seam): `splice_gap` turns every sector away from it, at any start angle.
    #[test]
    fn write_seam_lands_between_sectors() {
        let payload: Vec<u8> = (0..9000u32).map(|i| (i * 13 % 253) as u8).collect();
        let img = d64::build("SEAM", b"01", &[("DATA", &payload)]).unwrap();
        let disk = badline_core::media::Disk::from_image(&img).unwrap();
        let rev = badline_core::media::REV;
        // The seam: no flux within ±40 µs of angle 0 (write current off/on).
        let seam = |t: &FluxTrack| FluxTrack {
            flux: Arc::new(
                t.flux
                    .iter()
                    .copied()
                    .filter(|&a| a > 640 && a < rev - 640)
                    .collect(),
            ),
            cells: t.cells,
        };
        for half in [0usize, 34, 48, 68] {
            let track = (half / 2 + 1) as u8;
            let full = d64::sectors(track) as usize;
            let mut cut_without = 0;
            for k in 0..24u32 {
                let t = rotate(&disk.tracks[half], k * (rev / 24));
                let ok = |t: &FluxTrack| {
                    d64::read_sectors(t, track)
                        .iter()
                        .filter(|s| s.is_some())
                        .count()
                };
                assert_eq!(ok(&t), full);
                if ok(&seam(&t)) < full {
                    cut_without += 1;
                }
                let mid = splice_gap(&t).expect("a standard track has gaps");
                let turned = rotate(&t, rev - mid);
                assert_eq!(ok(&seam(&turned)), full, "track {track}, start {k}/24");
            }
            assert!(cut_without > 12, "the seam should usually hit a sector");
        }
    }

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

    fn track(v: &[u32]) -> FluxTrack {
        FluxTrack {
            flux: Arc::new(v.to_vec()),
            cells: 1,
        }
    }

    #[test]
    fn merge_takes_the_written_stretch_from_the_emulation() {
        let real = track(&[100, 200, 300, 400_000, 400_100, 2_000_000, 3_000_000]);
        // The emulated drive got a part with a hole (only 100-300 and 3 000 000)…
        let supplied = track(&[100, 200, 300, 3_000_000]);
        // …and wrote over 400 000-400 300 (in the hole) and replaced 3 000 000.
        let emu = track(&[100, 200, 300, 400_000, 400_200, 400_300, 3_000_050]);
        let m = merge(&real, &supplied, &emu);
        assert_eq!(
            *m.flux,
            vec![
                100, 200, 300, 400_000, 400_200, 400_300, 2_000_000, 3_000_050
            ]
        );
        // Nothing written: the real track.
        assert_eq!(*merge(&real, &supplied, &supplied).flux, *real.flux);
    }

    /// A whole-track write (DOS format, copiers) covers angle 0: the sliver between
    /// its last and first transition is written too – no old transitions there (one
    /// went in and broke the sector across 0, a random sector per formatted track).
    #[test]
    fn merge_of_a_whole_track_write_keeps_nothing_old_at_angle_0() {
        let rev = badline_core::media::REV;
        let real = track(&[100, 50_000, 1_000_000, rev - 100]);
        // Transitions every 1000 units all round (16 µs at most in real data).
        let emu_flux: Vec<u32> = (0..3200).map(|k| 500 + k * 1000).collect();
        let emu = track(&emu_flux);
        let m = merge(&real, &FluxTrack::default(), &emu);
        assert!(!m.flux.contains(&100) && !m.flux.contains(&(rev - 100)));
        assert!(*m.flux == emu_flux, "old transitions went in");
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
