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
//!
//! Real time (M54 S6, the GUI's default – `live`): no pre-read. The real head
//! follows the emulated one, and every visit of a track streams what passes under
//! the real head now; until it arrives the emulated head reads noise, as a real
//! 1541 does while its head steps and settles. The real motor follows the emulated
//! one. Written tracks go to the real disk as soon as the write ends; the real head
//! stays on such a track until it is written (written data is never lost), and
//! anything else waits for it.

use super::write::{rotate, sectors, track_name};
use super::{DriveSel, Error, FluxTrack, Unit};
use badline_core::media::{Disk, HALF_TRACKS, TrackSource, d64, speed_zone};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Motor off after this long without work.
const IDLE_MOTOR_OFF: Duration = Duration::from_secs(3);
/// Real time: the real motor stops this long after the emulated one (a loader that
/// toggles the motor briefly keeps the real one running).
const MOTOR_FOLLOW_OFF: Duration = Duration::from_millis(300);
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
    /// Real time: the disk goes in at once, the real head follows the emulated one
    /// and streams what passes under it.
    live: bool,
    /// Half-track the emulated head is on (live).
    want: Option<usize>,
    /// Visits of the emulated head so far (a new one = the head moved; live).
    visit: u64,
    /// The visit whose stream of `want` is complete.
    streamed: u64,
    /// The emulated drive's motor runs (live: the real one follows).
    motor: bool,
    /// Where the real head is (half-track), once it moved.
    real_head: Option<usize>,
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
    /// The emulated head's visit it belongs to.
    pub visit: u64,
    /// What arrived so far, as angles (partial tracks only).
    pub span: Option<(u32, u32)>,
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
    /// Real time: half-track the real head is on.
    pub real_head: Option<usize>,
    /// Real time: times the emulated head overtook the stream (read the old
    /// revolution or noise there).
    pub gaps: usize,
    /// Real time: how far the stream was ahead of the emulated head, ms (last
    /// measured while a track streamed in).
    pub lead_ms: Option<f64>,
    /// Phase error of the emulated disk against the real one, ms.
    pub lock_ms: Option<f64>,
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
    /// Last measured phase error of the emulated disk, ms (+ = behind).
    lock_err_ms: Option<f64>,
    /// Owned writes handed over at release (position, supplied, emulated track):
    /// `flush` merges each with its real track once read and writes it.
    pending: Vec<(usize, FluxTrack, FluxTrack)>,
    /// Real time: owned tracks whose merge already went to the real disk while the
    /// emulated head was still on them (it goes into the emulated disk once the
    /// head left).
    queued: u128,
    /// Real time: the half-track of the emulated head's current visit.
    visit_head: Option<usize>,
    /// Real time: what of the head's track arrived so far (angles) while it streams.
    cover: Option<(u32, u32)>,
    /// Real time: the emulated head is past what arrived.
    in_gap: bool,
    gaps: usize,
    lead_ms: Option<f64>,
    /// Real-time pacing from the emulation (`set_clock`): when the machine's current
    /// cycle is due on the wall clock, the speed factor, when it was told.
    clock: Option<(Instant, f64, Instant)>,
    /// Lock samples in a row outside [`JUMP_AHEAD`]..[`JUMP_BEHIND`].
    over: u8,
}

/// The emulated disk runs this far behind the real one: what the emulated head
/// reads has passed the real head that long ago (USB, emulation chunks).
const LAG: Duration = Duration::from_millis(6);
/// Rotation adjustment interval and limit while streaming (0.05 %: a real motor
/// drifts that much, a copier measuring a track does not notice it).
const LOCK_EVERY: Duration = Duration::from_millis(50);
const LOCK_MAX: f64 = 0.0005;
/// Phase errors (revolutions, + = the emulated disk further behind the real one)
/// that are set right at once when two samples in a row show them: the emulated
/// head closer than 2 ms to the real one or ahead of it (it would read what has
/// not arrived yet), or more than 40 ms further behind. In between only the speed
/// is nudged – a jump tears the sector being read, and a little more lag is
/// harmless (the head reads data that arrived a bit earlier). Pacing shifts
/// of ~12 ms (schedule re-anchored) made the old symmetric ±6 ms rule jump every
/// few seconds.
const JUMP_AHEAD: f64 = -0.01;
const JUMP_BEHIND: f64 = 0.2;
/// A pacing hint older than this is stale (the emulation stopped pacing).
const CLOCK_FRESH: Duration = Duration::from_millis(100);

/// One step of the rotation lock (see [`LiveDisk::lock_rotation`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lock {
    Keep,
    /// Set the emulated disk to this angle and speed.
    Jump(u32, u32),
    /// Run the emulated disk at this speed (rpm × 100).
    Speed(u32),
}

/// The rotation lock's decision. `since`: wall-clock seconds from a real index
/// pulse to the moment the machine's current cycle is due (the pacing schedule –
/// not when the chunk happens to run: emulation chunks start a few ms early or
/// late, and locking to that jitter jumped the disk every 50 ms under a busy
/// desktop, tearing the sector being read); `rev_s` the real revolution; `speed`
/// the emulation's pace (1 = real time; a display lock runs it slightly off,
/// e.g. 0.9973 on a 99.98 Hz panel). Returns the phase error (revolutions, + =
/// behind) and what to do; `over` counts samples outside [`JUMP_AHEAD`]..
/// [`JUMP_BEHIND`].
#[allow(clippy::too_many_arguments)]
fn lock_step(
    since: f64,
    rev_s: f64,
    speed: f64,
    angle: u32,
    centi: u32,
    force: bool,
    no_jump: bool,
    over: &mut u8,
) -> (f64, Lock) {
    let full = badline_core::media::REV as f64;
    let target = (since - LAG.as_secs_f64()).rem_euclid(rev_s) / rev_s;
    let e = (target - angle as f64 / full + 0.5).rem_euclid(1.0) - 0.5;
    // The real disk's speed in emulated time.
    let rpm = 60.0 / rev_s / speed.clamp(0.5, 2.0);
    *over = if !(JUMP_AHEAD..=JUMP_BEHIND).contains(&e) {
        over.saturating_add(1)
    } else {
        0
    };
    if (force || *over >= 2) && !no_jump {
        *over = 0;
        return (
            e,
            Lock::Jump((target * full) as u32, (rpm * 100.0).round() as u32),
        );
    }
    let k = (0.4 * e).clamp(-LOCK_MAX, LOCK_MAX);
    let c = (rpm * (1.0 + k) * 100.0).round() as u32;
    (
        e,
        if c == centi {
            Lock::Keep
        } else {
            Lock::Speed(c)
        },
    )
}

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
        pitch: Pitch,
        after: Option<JoinHandle<()>>,
        live: bool,
    ) -> LiveDisk {
        let shared = new_shared(live);
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("greaseweazle".into())
            .spawn(move || {
                if let Some(t) = after {
                    let _ = t.join();
                }
                let r = start(device, sel, pitch, &worker);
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
            // A 48 TPI drive has no half tracks: the emulated disk keeps it, the
            // real one can't (never silently).
            if st.tpi96 == Some(false) && half < HALF_TRACKS {
                let e = format!(
                    "track {}: half tracks can't be written on a 48 TPI drive – not on \
                     the real disk",
                    track_name(half)
                );
                if st.write_errors.last() != Some(&e) {
                    st.write_errors.push(e);
                }
                self.shared.cv.notify_all();
            }
            return;
        }
        st.writes.retain(|(h, _)| *h != half);
        st.writes.push_back((half, track));
        self.shared.cv.notify_all();
    }

    /// Wait until every queued write is on the disk (or the unit failed). Writes
    /// still waiting for their real track (see `collect`) are merged and queued
    /// first, once the worker has read that track.
    pub fn flush(&self) {
        let pending =
            std::mem::take(&mut self.host.lock().unwrap_or_else(|e| e.into_inner()).pending);
        for (i, supplied, emu) in pending {
            let real = {
                let mut st = self.shared.lock();
                st.urgent |= 1u128 << i;
                self.shared.cv.notify_all();
                while st.cache[i].is_none() && st.error.is_none() && st.present && st.reachable(i) {
                    st = self.shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                st.cache[i].clone()
            };
            // Unreadable (no disk, unit failed): nothing to merge with – the
            // emulated track goes back whole rather than not at all.
            let t = match real {
                Some(r) => merge(&r.unwrap_or_default(), &supplied, &emu),
                None => emu,
            };
            self.write(i, t);
        }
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

    /// A real-time disk is in the real drive: the emulation must run in real time
    /// (no warp – the real disk can't turn faster).
    pub fn streaming(&self) -> bool {
        let st = self.shared.lock();
        st.live && st.present
    }

    /// The real disk's speed once a revolution was measured (rpm).
    pub fn rpm(&self) -> Option<f64> {
        let st = self.shared.lock();
        st.phase.map(|(_, rev)| 60.0 / rev.as_secs_f64().max(0.01))
    }

    pub fn status(&self) -> Status {
        let (gaps, lead_ms, lock_ms) = {
            let h = self.host.lock().unwrap_or_else(|e| e.into_inner());
            (h.gaps, h.lead_ms, h.lock_err_ms)
        };
        let st = self.shared.lock();
        Status {
            real_head: st.real_head,
            gaps,
            lead_ms,
            lock_ms,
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

/// Fresh worker state (no disk read yet).
fn new_shared(live: bool) -> Arc<Shared> {
    Arc::new(Shared {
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
            visit: 0,
            streamed: u64::MAX,
            motor: false,
            real_head: None,
            urgent: 0,
            partial: vec![None; HALF_TRACKS],
            updates: Vec::new(),
            phase: None,
            phase_err_us: None,
            stop: false,
        }),
        cv: Condvar::new(),
    })
}

/// Open the unit and look at the disk: write protect, track pitch.
fn start(
    device: Option<PathBuf>,
    sel: DriveSel,
    pitch: Pitch,
    sh: &Shared,
) -> Result<Unit, String> {
    let mut unit = Unit::open(device.as_deref())?;
    // The head may be anywhere (another program, lost steps): find track 0 again.
    unit.reset()?;
    let rev = unit.info.sample_freq as u64 / 5;
    let (tpi, wp) = {
        let mut d = unit.drive(sel).map_err(String::from)?;
        let wp = d.write_protected().map_err(String::from)?;
        let tpi = match pitch {
            Pitch::Fixed(t) => t,
            Pitch::Detect | Pitch::DetectOr(_) => {
                match (super::detect_tpi(&mut d).map_err(String::from)?, pitch) {
                    (Some(t), _) => t,
                    (None, Pitch::DetectOr(t)) => t,
                    (None, _) => {
                        return Err("cannot tell the drive's track pitch from this disk \
                                    (blank or non-standard): set the drive type (360 KB \
                                    = 48 TPI, 1.2 MB = 96 TPI)"
                            .into());
                    }
                }
            }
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

/// How the live disk finds the drive's track pitch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pitch {
    /// From the disk's sector headers; a blank disk fails.
    Detect,
    /// Given (true = 96 TPI).
    Fixed(bool),
    /// From the disk, the drive type setting for a blank or non-standard disk.
    DetectOr(bool),
}

enum Job {
    Read(usize),
    /// Stream a position; true = the emulated head is on it (partials go out).
    Stream(usize, bool),
    Write(usize, FluxTrack),
}

impl Job {
    fn half(&self) -> usize {
        match self {
            Job::Read(h) | Job::Stream(h, _) | Job::Write(h, _) => *h,
        }
    }
}

/// Next job. Complete-first: the nearest unread position until the disk is
/// complete, then writes. Live: the emulated head's position, writes, then the
/// rest (urgent ones first, then nearest to the emulated head).
fn next_job(st: &mut State) -> Option<Job> {
    let unread = |st: &State, h: usize| st.present && st.reachable(h) && st.cache[h].is_none();
    if st.live {
        // Written data first: the real head stays until it is on the disk.
        if let Some((h, t)) = st.writes.pop_front() {
            st.writing = true;
            return Some(Job::Write(h, t));
        }
        // Tracks written before their real contents arrived (the head left during
        // the stream): read them for the merge.
        if let Some(h) = (0..HALF_TRACKS)
            .filter(|&h| st.urgent >> h & 1 != 0 && unread(st, h))
            .min_by_key(|&h| h.abs_diff(st.head))
        {
            return Some(Job::Read(h));
        }
        // Then the visit of the emulated head (a turning disk, or one going in).
        return st
            .want
            .and_then(|h| reachable_pos(st, h))
            .filter(|&h| {
                st.present
                    && (st.motor || !st.taken)
                    && (st.cache[h].is_none() || st.streamed != st.visit)
            })
            .map(|h| Job::Stream(h, true));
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
                let work = if st.live {
                    // The real motor follows the emulated one.
                    st.present && (st.motor || !st.taken || st.urgent != 0)
                } else {
                    st.present && !st.complete()
                };
                if !st.writes.is_empty() || work {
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
            {
                // The disk was standing: its rotation is unknown again (the first
                // stream waits for an index pulse before anything goes out).
                let mut st = sh.lock();
                if st.live {
                    st.phase = None;
                }
            }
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
                        Some(j) => {
                            st.real_head = Some(j.half());
                            j
                        }
                        None => {
                            let off = if st.live {
                                !st.motor && st.taken && idle_since.elapsed() > MOTOR_FOLLOW_OFF
                            } else {
                                idle_since.elapsed() > IDLE_MOTOR_OFF
                            };
                            if off {
                                return Ok(());
                            }
                            if st.live && st.motor {
                                // Turning with the emulated disk.
                                idle_since = Instant::now();
                            }
                            let _ = sh.cv.wait_timeout(st, SENSE_EVERY);
                            continue;
                        }
                    }
                };
                match job {
                    Job::Stream(h, head) => {
                        let visit = sh.lock().visit;
                        let t = stream(&mut d, sh, h, head, visit)?;
                        let mut st = sh.lock();
                        st.head = h;
                        if let Some((t, complete)) = t
                            && complete
                            && st.present
                        {
                            st.partial[h] = None;
                            st.urgent &= !(1u128 << h);
                            st.cache[h] = Some(Some(t.clone()).filter(|t| !t.flux.is_empty()));
                            if st.visit == visit {
                                st.streamed = visit;
                            }
                            st.updates.push(Update {
                                half: h,
                                track: t,
                                complete: true,
                                visit,
                                span: None,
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
                            st.urgent &= !(1u128 << h);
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
    visit: u64,
) -> Result<Option<(FluxTrack, bool)>, Error> {
    let (cyl, rev, phase, changes, old) = {
        let st = sh.lock();
        (
            st.cyl(half),
            st.rev,
            st.phase,
            st.changes,
            st.cache[half].clone().flatten(),
        )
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
            // The emulated head moved on (a new visit), or written data wait – unless
            // this track's real contents are needed for a merge (it was written
            // during this visit).
            let needed = st.urgent >> half & 1 != 0;
            let moved = st.visit != visit || !st.writes.is_empty();
            if st.stop || st.changes != changes || moved && !needed {
                drop(st);
                d.abort_stream()?;
                return Ok(None);
            }
            head && st.visit == visit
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
            let (t, span) = piece(&dec.flux, r, rev, zone, old.as_ref());
            let mut st = sh.lock();
            if st.changes == changes && st.present {
                st.partial[half] = Some(t.clone());
                st.updates.push(Update {
                    half,
                    track: t,
                    complete: false,
                    visit,
                    span,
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

/// What arrived of a stream so far as a track, with its span (angles of the first
/// and the last transition). Outside the span `old` (the last revolution read of
/// this track, if any) stays: a revisited track never reads as noise, a USB
/// hiccup reads the old revolution, and what arrives replaces it as it comes.
/// Without `old` only the arrived span (a first visit: noise elsewhere).
fn piece(
    flux: &[u64],
    r: u64,
    rev: u64,
    zone: u8,
    old: Option<&FluxTrack>,
) -> (FluxTrack, Option<(u32, u32)>) {
    let rev = rev.max(1);
    let angle = |t: u64| {
        let p = (t as i128 - r as i128).rem_euclid(rev as i128) as u128;
        (p * badline_core::media::REV as u128 / rev as u128) as u32
    };
    let t = to_track(flux, r, rev, zone);
    let (Some(&first), Some(&last)) = (flux.first(), flux.last()) else {
        return (t, None);
    };
    if last >= first + rev {
        return (t, None); // a whole revolution
    }
    let span = (angle(first), angle(last));
    let Some(old) = old.filter(|o| !o.flux.is_empty()) else {
        return (t, Some(span));
    };
    let full = badline_core::media::REV;
    let covered = (span.1 + full - span.0) % full;
    // Old transitions outside the arrived span, one cell away from both joints
    // (no doubled bit there).
    let lo = full / old.cells.max(20_000);
    let fill: Vec<u32> = old
        .flux
        .iter()
        .copied()
        .filter(|&a| {
            let d = (a + full - span.1) % full;
            let behind = (span.0 + full - a) % full;
            d >= lo && behind >= lo && (a + full - span.0) % full > covered
        })
        .collect();
    if fill.is_empty() {
        return (t, Some(span));
    }
    let mut a: Vec<u32> = t.flux.iter().copied().chain(fill).collect();
    a.sort_unstable();
    a.dedup();
    (
        FluxTrack {
            flux: Arc::new(a),
            cells: t.cells,
        },
        Some(span),
    )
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

/// Write a position and read it back (see [`super::write::write_track`]).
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
    let (back, rev) = super::write::write_track(d, cyl, half, rev, t)?;
    sh.lock().rev = rev;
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
            h.queued = 0;
            h.visit_head = None;
            h.cover = None;
            h.in_gap = false;
            return Some(Change::Removed);
        }
        if live {
            // Not in yet: the worker reads the track under the emulated head first.
            let head = m.drive(device).map(|d| d.bus.mech.half_track as usize);
            let motor = m.drive(device).is_some_and(|d| d.motor());
            let mut st = self.shared.lock();
            if !st.taken && (st.want != head || st.motor != motor) {
                if st.want != head {
                    st.want = head;
                    st.visit += 1;
                }
                st.motor = motor;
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
                h.queued = 0;
                h.locked_at = None;
                h.jumped = false;
                h.visit_head = st.want;
                h.cover = None;
                h.in_gap = false;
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

    /// Real time, per emulation chunk: tell the worker where the emulated head is
    /// and whether its motor runs, start a new visit when the head moved (the track
    /// reads as noise until the real one streams in), put arrived tracks in, hand
    /// written tracks over as soon as their write ends, keep the rotation in step.
    fn pump_live(&self, m: &mut badline_core::c64::C64, device: u8) {
        let Some((head, motor, at_speed)) = m.drive(device).map(|d| {
            let mech = &d.bus.mech;
            let rpm = mech.config().rpm_centi as f64 / 100.0;
            (
                mech.half_track as usize,
                d.motor(),
                (mech.rpm() - rpm).abs() < 0.03 * rpm,
            )
        }) else {
            return;
        };
        let (updates, visit) = {
            let mut st = self.shared.lock();
            let mut wake = st.motor != motor;
            st.motor = motor;
            if st.want != Some(head) {
                st.want = Some(head);
                st.visit += 1;
                wake = true;
            }
            if wake {
                self.shared.cv.notify_all();
            }
            (std::mem::take(&mut st.updates), st.visit)
        };
        // The rotation first: the very first data come with the first known phase,
        // and the emulated disk must stand at the real angle before they go in.
        self.lock_rotation(m, device, false);
        let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
        if h.visit_head != Some(head) {
            // A new visit: what the real head has not delivered yet is noise (the
            // real head still steps and settles) – except a track the emulated
            // drive wrote, which is what the real disk gets.
            h.visit_head = Some(head);
            h.cover = None;
            h.in_gap = false;
            // A track read completely before gets that whole revolution back (a
            // loader stepping out and back must find its data); the stream of this
            // visit leaves it alone. Pieces laid over an old revolution joined it
            // off by the phase error (up to ±2 ms) – when the head left before the
            // stream ended such a patchwork stayed in the track with one or two
            // broken sectors, and Hessian's loader retried them forever.
            let cached = self.shared.lock().cache.get(head).cloned().flatten();
            let ours = (h.owned | h.mine) >> head & 1 != 0;
            if !ours {
                match cached {
                    None => {
                        if m.set_live_track(device, head, FluxTrack::default()) {
                            h.supplied[head] = None;
                        }
                    }
                    Some(t) => {
                        let t = t.unwrap_or_default();
                        let same = h.supplied[head]
                            .as_ref()
                            .is_some_and(|s| s.1 && Arc::ptr_eq(&s.0.flux, &t.flux));
                        if !same && m.set_live_track(device, head, t.clone()) {
                            h.supplied[head] = Some((t, true));
                        }
                    }
                }
            }
        }
        for u in updates {
            if u.visit != visit || (h.owned | h.mine) >> u.half & 1 != 0 {
                continue;
            }
            // The whole track is in already (see above).
            if h.supplied[u.half].as_ref().is_some_and(|s| s.1) {
                continue;
            }
            if m.set_live_track(device, u.half, u.track.clone()) {
                h.supplied[u.half] = Some((u.track, u.complete));
                if u.half == head {
                    h.cover = u.span;
                }
            }
        }
        // Gaps: the emulated head past what arrived of a track still streaming in.
        if let Some((s, e)) = h.cover
            && motor
            && at_speed
            && let Some(a) = m.disk_angle(device)
        {
            let full = badline_core::media::REV;
            let (d, covered) = ((a + full - s) % full, (e + full - s) % full);
            // Behind the start: the head arriving on the track (it reads noise until
            // the stream reaches it), no gap.
            let gap = d > covered && d < full / 4 * 3;
            if gap && !h.in_gap {
                h.gaps += 1;
            }
            h.in_gap = gap;
            if d <= covered {
                let rev_ms = self.rpm().map_or(200.0, |r| 60_000.0 / r);
                h.lead_ms = Some((covered - d) as f64 / full as f64 * rev_ms);
            }
        }
        // Writes go out once the write gate closed (a format writes a track in
        // several passes: each one goes, the last one wins in the queue). A track
        // whose real contents went in whole goes back as it is; one written before
        // that waits for the real track and goes back merged.
        let writing = m.drive(device).is_some_and(|d| d.bus.mech.writing());
        let mask = m
            .drive(device)
            .and_then(|d| d.bus.mech.disk.as_ref())
            .and_then(|d| d.live.as_ref())
            .map_or(0, |l| l.written)
            & !if writing { 1u128 << head } else { 0 };
        if mask == 0 && h.owned == 0 {
            return;
        }
        let (complete, reachable): (Vec<Option<FluxTrack>>, u128) = {
            let st = self.shared.lock();
            (
                (0..HALF_TRACKS)
                    .map(|i| st.cache[i].clone().map(Option::unwrap_or_default))
                    .collect(),
                (0..HALF_TRACKS)
                    .filter(|&i| st.reachable(i))
                    .fold(0, |a, i| a | 1u128 << i),
            )
        };
        if mask != 0
            && let Some(disk) = m.disk_mut(device)
        {
            if let Some(l) = disk.live.as_mut() {
                l.written &= !mask;
            }
            disk.dirty = false;
            h.mine |= mask;
            h.queued &= !mask;
            for i in (0..HALF_TRACKS).filter(|i| mask >> i & 1 != 0) {
                let t = disk.tracks[i].clone();
                if reachable >> i & 1 == 0 {
                    self.write(i, t); // refused with a message (48 TPI half track)
                } else if h.supplied[i].as_ref().is_some_and(|s| s.1) && h.owned >> i & 1 == 0 {
                    self.write(i, t.clone());
                    h.supplied[i] = Some((t, true));
                } else {
                    h.owned |= 1u128 << i;
                    self.shared.lock().urgent |= 1u128 << i;
                    self.shared.cv.notify_all();
                }
            }
        }
        let owned = h.owned;
        for i in (0..HALF_TRACKS).filter(|i| owned >> i & 1 != 0) {
            let Some(real) = &complete[i] else { continue };
            // Still being written: next time.
            if i == head && writing {
                continue;
            }
            // Already on its way to the real disk, the emulated head still there.
            if i == head && h.queued >> i & 1 != 0 {
                continue;
            }
            let Some(disk) = m.disk_mut(device) else {
                break;
            };
            let empty = FluxTrack::default();
            let s = h.supplied[i].as_ref().map_or(&empty, |s| &s.0);
            let merged = merge(real, s, &disk.tracks[i]);
            let sent = h.queued >> i & 1 != 0;
            if !sent {
                // To the real disk at once: the real head stays until it is there.
                self.write(i, merged.clone());
            }
            if i == head {
                // Not under the head: the drive may be reading back what it just
                // wrote (copiers verify every track) – swapping the track there
                // restarts its read logic mid-byte. It goes in once the head moved.
                h.queued |= 1u128 << i;
                continue;
            }
            if m.set_live_track(device, i, merged.clone()) {
                h.supplied[i] = Some((merged, true));
                h.owned &= !(1u128 << i);
                h.queued &= !(1u128 << i);
            }
        }
    }

    /// Keep the emulated disk's rotation `LAG` behind the real one while tracks are
    /// still streamed: set the angle (`jump`, a disk just put in) or nudge the speed.
    fn lock_rotation(&self, m: &mut badline_core::c64::C64, device: u8, mut jump: bool) {
        let Some((at, rev)) = self.shared.lock().phase else {
            return;
        };
        let now = Instant::now();
        let rev_s = rev.as_secs_f64().max(0.01);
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
        let (due, pace) = {
            let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
            // The real rotation became known: one jump, then only speed nudges.
            jump |= !h.jumped;
            h.jumped = true;
            if !jump && h.locked_at.is_some_and(|t| now - t < LOCK_EVERY) {
                return;
            }
            h.locked_at = Some(now);
            h.clock
                .filter(|c| now.saturating_duration_since(c.2) < CLOCK_FRESH)
                .map_or((now, 1.0), |c| (c.0, c.1))
        };
        // A stopped or ramping motor: the real disk keeps turning – catch up once
        // the emulated one runs at speed again.
        let rpm = 60.0 / rev_s;
        if !jump && (speed - cfg.rpm_centi as f64 / 100.0).abs() > 0.03 * rpm {
            return;
        }
        let since = if due >= at {
            (due - at).as_secs_f64()
        } else {
            -(at - due).as_secs_f64()
        };
        let Some(angle) = m.disk_angle(device) else {
            return;
        };
        cfg.wobble = false;
        let (_, act) = {
            let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
            let r = lock_step(
                since,
                rev_s,
                pace,
                angle,
                cfg.rpm_centi,
                jump,
                no_jump,
                &mut h.over,
            );
            h.lock_err_ms = Some(r.0 * rev_s * 1000.0);
            r
        };
        match act {
            Lock::Keep => {}
            Lock::Jump(a, centi) => {
                m.set_disk_angle(device, a);
                cfg.rpm_centi = centi;
                m.set_drive_config(device, cfg);
            }
            Lock::Speed(centi) => {
                cfg.rpm_centi = centi;
                m.set_drive_config(device, cfg);
            }
        }
    }

    /// Real-time pacing for [`LiveDisk::pump`] (GUI, per emulation chunk): the
    /// machine's current cycle is due at `due` on the wall clock and emulated time
    /// runs at `speed` × real time. Without it the lock takes the moment of the
    /// call and real time.
    pub fn set_clock(&self, due: Instant, speed: f64) {
        self.host.lock().unwrap_or_else(|e| e.into_inner()).clock =
            Some((due, speed, Instant::now()));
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
        let mut h = self.host.lock().unwrap_or_else(|e| e.into_inner());
        for i in (0..HALF_TRACKS).filter(|i| mask >> i & 1 != 0) {
            if h.owned >> i & 1 != 0 {
                continue; // goes out merged below
            }
            self.write(i, disk.tracks[i].clone());
            n += 1;
        }
        // Tracks written before their real contents were read wait for a merge
        // with the real track (`pump_live`); on release they must not be dropped
        // (lost tracks 23/24 in the 15 Second Copy live test, 2026-12-13).
        if all {
            let owned = std::mem::take(&mut h.owned);
            for i in (0..HALF_TRACKS).filter(|i| owned >> i & 1 != 0) {
                let supplied = h.supplied[i]
                    .as_ref()
                    .map(|s| s.0.clone())
                    .unwrap_or_default();
                h.pending.push((i, supplied, disk.tracks[i].clone()));
                n += 1;
            }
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

    fn track(v: &[u32]) -> FluxTrack {
        FluxTrack {
            flux: Arc::new(v.to_vec()),
            cells: 1,
        }
    }

    /// Angle that puts the emulated disk `e` revolutions behind the lock target.
    fn lock_angle(since: f64, rev_s: f64, e: f64) -> u32 {
        let target = (since - LAG.as_secs_f64()) / rev_s;
        (((target - e).rem_euclid(1.0)) * badline_core::media::REV as f64) as u32
    }

    #[test]
    fn lock_tolerates_more_lag_but_never_runs_ahead() {
        let (rev_s, since) = (0.2, 12.345);
        let centi = 30000;
        let mut over = 0;
        // In step: only the speed (here already right).
        let (e, a) = lock_step(
            since,
            rev_s,
            1.0,
            lock_angle(since, rev_s, 0.0),
            centi,
            false,
            false,
            &mut over,
        );
        assert!(e.abs() < 1e-6 && a == Lock::Keep, "{e} {a:?}");
        // The pacing schedule moved by 12 ms (the emulated disk further behind): no
        // jump however long it lasts, the speed is nudged up instead.
        for _ in 0..5 {
            let (e, a) = lock_step(
                since,
                rev_s,
                1.0,
                lock_angle(since, rev_s, 0.06),
                centi,
                false,
                false,
                &mut over,
            );
            assert!((e - 0.06).abs() < 1e-6);
            assert!(
                matches!(a, Lock::Speed(c) if c > centi && c <= 30015),
                "{a:?}"
            );
        }
        // Closer than 2 ms to the real head: set right on the second sample.
        let near = lock_angle(since, rev_s, -0.015);
        let (_, a) = lock_step(since, rev_s, 1.0, near, centi, false, false, &mut over);
        assert!(
            matches!(a, Lock::Speed(_)),
            "one sample is no reason yet: {a:?}"
        );
        let (_, a) = lock_step(since, rev_s, 1.0, near, centi, false, false, &mut over);
        let want = lock_angle(since, rev_s, 0.0);
        assert!(
            matches!(a, Lock::Jump(x, c) if x.abs_diff(want) <= 1 && c == centi),
            "{a:?}"
        );
        // Far behind (a stall): set right too.
        over = 0;
        let far = lock_angle(since, rev_s, 0.3);
        lock_step(since, rev_s, 1.0, far, centi, false, false, &mut over);
        let (_, a) = lock_step(since, rev_s, 1.0, far, centi, false, false, &mut over);
        assert!(matches!(a, Lock::Jump(..)));
        // Never while writing; at once when forced (disk in, rotation just known).
        over = 0;
        for _ in 0..3 {
            let (_, a) = lock_step(since, rev_s, 1.0, near, centi, false, true, &mut over);
            assert!(!matches!(a, Lock::Jump(..)));
        }
        let (_, a) = lock_step(since, rev_s, 1.0, far, centi, true, false, &mut 0);
        assert!(matches!(a, Lock::Jump(..)));
    }

    #[test]
    fn lock_follows_the_emulation_pace() {
        // A display lock runs the emulation 0.27 % slow: the real disk turns that
        // much faster in emulated time (the ±0.05 % nudges alone could not follow).
        let (_, a) = lock_step(
            1.0,
            0.2,
            0.9973,
            lock_angle(1.0, 0.2, 0.0),
            30000,
            false,
            false,
            &mut 0,
        );
        assert_eq!(a, Lock::Speed((300.0 / 0.9973 * 100.0f64).round() as u32));
    }

    #[test]
    fn owned_writes_survive_the_release() {
        // A track written before its real contents were read must still reach the
        // real disk when the disk is released (15 Second Copy live, 2026-12-13).
        let live = LiveDisk {
            shared: new_shared(true),
            thread: None,
            host: Mutex::new(Host {
                supplied: vec![None; HALF_TRACKS],
                ..Host::default()
            }),
        };
        live.shared.lock().tpi96 = Some(true);
        let emu = FluxTrack {
            flux: Arc::new(vec![100, 5000, 90_000]),
            ..FluxTrack::default()
        };
        live.host
            .lock()
            .unwrap()
            .pending
            .push((44, FluxTrack::default(), emu.clone()));
        // Fake worker: reads the urgent track late, then "writes" the queue.
        let sh = live.shared.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let mut st = sh.lock();
            assert!(st.urgent >> 44 & 1 != 0, "the release asks for the track");
            st.cache[44] = Some(None);
            sh.cv.notify_all();
            loop {
                if let Some(w) = st.writes.pop_front() {
                    st.writes_done += 1;
                    sh.cv.notify_all();
                    return w;
                }
                st = sh.cv.wait(st).unwrap();
            }
        });
        live.flush();
        let (half, t) = worker.join().unwrap();
        assert_eq!(half, 44);
        assert!(!t.flux.is_empty(), "the emulated write goes out");
    }

    fn kind(j: Option<Job>) -> Option<(char, usize)> {
        j.map(|j| match j {
            Job::Read(h) => ('r', h),
            Job::Stream(h, _) => ('s', h),
            Job::Write(h, _) => ('w', h),
        })
    }

    #[test]
    fn real_time_follows_the_emulated_head_and_writes_first() {
        let sh = new_shared(true);
        let mut st = sh.lock();
        st.tpi96 = Some(false);
        st.taken = true;
        st.want = Some(34);
        st.visit = 1;
        // Disk standing: nothing to read (no prefetch either).
        assert_eq!(kind(next_job(&mut st)), None);
        st.motor = true;
        assert_eq!(kind(next_job(&mut st)), Some(('s', 34)));
        // Streamed in this visit: the real head just stays.
        st.cache[34] = Some(None);
        st.streamed = 1;
        assert_eq!(kind(next_job(&mut st)), None);
        // The head came back (a new visit): what passes now is read again.
        st.visit = 2;
        assert_eq!(kind(next_job(&mut st)), Some(('s', 34)));
        // Written data first, then a track that waits for its real contents
        // (merge), and only then the emulated head.
        st.urgent = 1 << 36;
        st.writes.push_back((32, FluxTrack::default()));
        assert_eq!(kind(next_job(&mut st)), Some(('w', 32)));
        st.writing = false;
        assert_eq!(kind(next_job(&mut st)), Some(('r', 36)));
        st.cache[36] = Some(None);
        assert_eq!(kind(next_job(&mut st)), Some(('s', 34)));
        // A half track on a 48 TPI drive: nothing to read, it stays empty.
        st.want = Some(35);
        st.visit = 3;
        assert_eq!(kind(next_job(&mut st)), None);
        // A disk going in is read under the emulated head with the motor off.
        st.want = Some(34);
        st.motor = false;
        st.taken = false;
        st.cache[34] = None;
        assert_eq!(kind(next_job(&mut st)), Some(('s', 34)));
    }

    #[test]
    fn half_tracks_are_refused_loudly_on_a_48_tpi_drive() {
        let live = LiveDisk {
            shared: new_shared(true),
            thread: None,
            host: Mutex::new(Host::default()),
        };
        live.shared.lock().tpi96 = Some(false);
        live.write(35, track(&[1, 2, 3]));
        live.write(34, track(&[1, 2, 3]));
        let st = live.status();
        assert_eq!(st.write_errors.len(), 1);
        assert!(st.write_errors[0].contains("18.5"), "{:?}", st.write_errors);
        assert_eq!(st.writes_pending, 1, "the whole track goes out");
        live.shared.lock().writes.clear();
    }

    #[test]
    fn a_stream_piece_lies_over_the_old_revolution() {
        let full = badline_core::media::REV;
        let rev = 1_000_000u64; // ticks per revolution
        // 30 % of a revolution arrived, from tick 100 000 on (angle 0 = tick 0).
        let flux: Vec<u64> = (100_000..400_000).step_by(1000).collect();
        let old = FluxTrack {
            flux: Arc::new((0..full).step_by(3200).collect()),
            cells: 61_538,
        };
        let (t, span) = piece(&flux, 0, rev, 0, Some(&old));
        let (s, e) = span.unwrap();
        assert_eq!(s, full / 10);
        assert!(e >= full / 10 * 4 - full / 1000 && e < full / 10 * 4);
        // Outside the span: the old revolution, right up to both joints.
        assert!(t.flux.iter().any(|&a| a > e && a <= e + full / 100));
        assert!(t.flux.iter().any(|&a| a < s && a + full / 100 >= s));
        assert!(t.flux.iter().any(|&a| a > full / 10 * 9));
        // Inside the span: only what arrived (the old flux is every 3200, the new
        // one every 3200 too but offset – none of the old ones inside).
        let arrived = t.flux.iter().filter(|&&a| a >= s && a <= e).count();
        assert_eq!(arrived, flux.len());
        // Without an old revolution only what arrived.
        let (t2, _) = piece(&flux, 0, rev, 0, None);
        assert!(t2.flux.iter().all(|&a| a >= s && a <= e));
        // A whole revolution is no piece.
        let whole: Vec<u64> = (0..1_000_100).step_by(1000).collect();
        assert_eq!(piece(&whole, 0, rev, 0, Some(&old)).1, None);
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
