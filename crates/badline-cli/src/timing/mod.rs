//! Display timing core (backlog #34, M13): which output strategy gives stutter-free
//! motion on this host, and the pacing that carries it out. Pure logic without I/O –
//! time is passed in as seconds (f64) so tests drive it with synthetic clocks.
//!
//! [`decide`] is a pure function `facts → strategy` with fixed tolerances. It is
//! re-run on every event (monitor move, fullscreen toggle, Hz change, a strategy that
//! stopped holding). Priorities when goals conflict: 1. even motion, 2. speed/pitch
//! (deviation ≤ [`MAX_SPEED_DEV`]), 3. latency, 4. sharpness (blending is the last
//! resort). See SPEC "Decisions (#34 display timing)".

pub mod audio;
pub mod bfi;
pub mod blend;
pub mod clock;
pub mod edid;
pub mod health;
pub mod host;
pub mod pacer;
pub mod presentlog;
#[cfg(test)]
mod scenarios;
pub mod system;
pub mod wsola;

use std::fmt;

use badline_core::{NTSC_CPU_HZ, PAL_CPU_HZ};

/// Largest emulation speed deviation a lock may use (±1 %, ≤ ~17 cent pitch).
pub const MAX_SPEED_DEV: f64 = 0.01;
/// From this refresh rate on the fallback shows whole frames in an uneven cadence
/// instead of blending (one refresh is ≤ 5 ms, the residual judder is invisible).
pub const CADENCE_FROM_HZ: f64 = 200.0;
/// VRR range limits are taken with this slack (EDID ranges are whole Hz).
const VRR_SLACK: f64 = 0.002;

/// The emulated machine's frame rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub hz: f64,
}

impl Target {
    /// PAL C64: 312 lines × 63 cycles (50.1245 Hz).
    pub const PAL: Target = Target {
        hz: PAL_CPU_HZ / (312.0 * 63.0),
    };
    /// NTSC C64 (6567R8): 263 lines × 65 cycles (59.8261 Hz).
    pub const NTSC: Target = Target {
        hz: NTSC_CPU_HZ / (263.0 * 65.0),
    };

    /// Frame rate of a VIC-II revision's machine (6567R56A: 64 × 262 = 60.99 Hz).
    pub fn of(model: badline_core::c64::vic::VicModel) -> Target {
        let t = model.timing();
        let hz = if model.is_ntsc() {
            NTSC_CPU_HZ
        } else {
            PAL_CPU_HZ
        };
        Target {
            hz: hz / (t.lines as f64 * t.cycles as f64),
        }
    }

    pub fn period(self) -> f64 {
        1.0 / self.hz
    }
}

/// Variable refresh range of the display (Hz), as far as it is active in the
/// current window state (VRR is often fullscreen-only).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrrRange {
    pub min: f64,
    pub max: f64,
}

/// What is known about the host right now (measured, with OS/EDID hints).
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub target: Target,
    /// Current refresh rate (measured; with VRR the mode's nominal maximum). `None`:
    /// unknown.
    pub refresh: Option<f64>,
    /// Active VRR range, if any.
    pub vrr: Option<VrrRange>,
    /// The usable VRR range not cut to the current mode's rate: switching to a
    /// faster mode can make VRR possible (M20 – a 99.98 Hz mode with VRR up to
    /// 120 Hz).
    pub vrr_full: Option<VrrRange>,
    pub fullscreen: bool,
    /// Refresh rates the display offers at the current resolution (mode switch).
    pub modes: Vec<f64>,
    /// Strategies that stopped holding at runtime in this environment.
    pub failed: Vec<Kind>,
}

impl Facts {
    pub fn new(target: Target) -> Facts {
        Facts {
            target,
            refresh: None,
            vrr: None,
            vrr_full: None,
            fullscreen: false,
            modes: Vec::new(),
            failed: Vec::new(),
        }
    }
}

/// User preferences that shape the decision.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// Switch the display mode in fullscreen ("match refresh rate").
    pub mode_switch: bool,
    /// Black frame insertion (flickers; off by default).
    pub bfi: bool,
    /// BFI with k ≥ [`bfi::SCAN_FROM_K`] refreshes per frame runs as a rolling scan.
    pub scan: bool,
    /// Use this strategy kind whenever it is possible.
    pub force: Option<Kind>,
    /// Mode switches also for a window (M20: the whole output switches while the
    /// window is on it).
    pub window_modes: bool,
    /// `sync = "free"`: the emulation runs by the wall clock and the sound alone
    /// (never following the display), each refresh shows the newest frame – for
    /// displays whose rate is not steady (screen recorders, remote desktops).
    pub free: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            mode_switch: true,
            bfi: false,
            scan: true,
            force: None,
            window_modes: false,
            free: false,
        }
    }
}

/// Strategy family (for overrides, exclusions and A/B in the setup screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Vrr,
    Lock,
    ModeSwitch,
    Cadence,
    Blend,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Vrr,
        Kind::Lock,
        Kind::ModeSwitch,
        Kind::Cadence,
        Kind::Blend,
    ];

    /// Config/profile name.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Vrr => "vrr",
            Kind::Lock => "lock",
            Kind::ModeSwitch => "mode",
            Kind::Cadence => "cadence",
            Kind::Blend => "blend",
        }
    }

    pub fn by_name(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// How frames reach the display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Strategy {
    /// A: the display follows the emulation; each frame is presented `repeat` times
    /// (low framerate compensation below the VRR floor).
    Vrr { repeat: u32 },
    /// B: fixed refresh ≈ k × target; exactly `k` refreshes per C64 frame, the
    /// emulation follows the display.
    Lock { refresh: f64, k: u32 },
    /// C: switch the display to `refresh`, then lock with `k` – or, with `vrr`,
    /// run VRR there (`k` unused).
    ModeSwitch { refresh: f64, k: u32, vrr: bool },
    /// D, high refresh: whole frames in an uneven cadence.
    Cadence { refresh: f64 },
    /// D: frames blended by their emulated time.
    Blend,
}

impl Strategy {
    pub fn kind(self) -> Kind {
        match self {
            Strategy::Vrr { .. } => Kind::Vrr,
            Strategy::Lock { .. } => Kind::Lock,
            Strategy::ModeSwitch { .. } => Kind::ModeSwitch,
            Strategy::Cadence { .. } => Kind::Cadence,
            Strategy::Blend => Kind::Blend,
        }
    }

    /// Refreshes per C64 frame when the display runs in lockstep.
    pub fn lock_k(self) -> Option<u32> {
        match self {
            Strategy::Lock { k, .. } | Strategy::ModeSwitch { k, vrr: false, .. } => Some(k),
            _ => None,
        }
    }
}

/// The chosen strategy with its consequences.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
    pub strategy: Strategy,
    /// Emulation speed factor (1.0 = nominal; a lock to 99.982 Hz runs at 0.9973).
    pub speed: f64,
    /// BFI: unlit refreshes per frame (per picture row for the rolling scan),
    /// 0 = off.
    pub bfi_dark: u32,
    /// BFI runs as a rolling scan.
    pub scan: bool,
}

impl Decision {
    fn new(strategy: Strategy, speed: f64) -> Decision {
        Decision {
            strategy,
            speed,
            bfi_dark: 0,
            scan: false,
        }
    }

    /// Lighting of refresh `phase` of a frame (lock strategies).
    pub fn light(&self, phase: u32) -> bfi::Light {
        match self.strategy.lock_k() {
            Some(k) => bfi::Light::new(k, self.bfi_dark, self.scan, phase),
            None => bfi::Light::FULL,
        }
    }
}

/// Compact tag (scenario tables, telemetry, test reports): `vrr2`, `lock2`,
/// `mode100/2`, `cadence`, `blend`; `+bfi1` when black frames are inserted (one
/// lit refresh, one dark), `+scan2` for a rolling scan (each row lit 2 refreshes).
impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.strategy {
            Strategy::Vrr { repeat } => write!(f, "vrr{repeat}")?,
            Strategy::Lock { k, .. } => write!(f, "lock{k}")?,
            Strategy::ModeSwitch {
                refresh, vrr: true, ..
            } => write!(f, "mode{}/vrr", refresh.round())?,
            Strategy::ModeSwitch { refresh, k, .. } => write!(f, "mode{}/{k}", refresh.round())?,
            Strategy::Cadence { .. } => write!(f, "cadence")?,
            Strategy::Blend => write!(f, "blend")?,
        }
        if self.bfi_dark > 0 {
            match self.strategy.lock_k() {
                Some(k) if self.scan => write!(f, "+scan{}", k - self.bfi_dark)?,
                _ => write!(f, "+bfi{}", self.bfi_dark)?,
            }
        }
        Ok(())
    }
}

/// Lock to a fixed `refresh`: refreshes per frame and the speed factor, if the
/// speed stays within [`MAX_SPEED_DEV`].
pub fn lock_for(refresh: f64, target: Target) -> Option<(u32, f64)> {
    let k = (refresh / target.hz).round();
    if k < 1.0 {
        return None;
    }
    let speed = refresh / (k * target.hz);
    ((speed - 1.0).abs() <= MAX_SPEED_DEV).then_some((k as u32, speed))
}

/// Smallest repeat count that puts the target into the VRR range.
fn vrr_repeat(range: VrrRange, target: Target) -> Option<u32> {
    let (lo, hi) = (range.min * (1.0 - VRR_SLACK), range.max * (1.0 + VRR_SLACK));
    (1..=8).find(|&r| {
        let hz = target.hz * r as f64;
        (lo..=hi).contains(&hz)
    })
}

/// All possible strategies, best first (the setup screen offers them for A/B).
pub fn candidates(f: &Facts, p: &Prefs) -> Vec<Decision> {
    let ok = |k: Kind| !f.failed.contains(&k);
    let with_bfi = |mut d: Decision| {
        if p.bfi
            && let Some(k) = d.strategy.lock_k()
            && k >= 2
        {
            if p.scan && k >= bfi::SCAN_FROM_K {
                d.bfi_dark = k - bfi::scan_lit(k);
                d.scan = true;
            } else {
                d.bfi_dark = k - 1;
            }
        }
        d
    };
    let lock = f
        .refresh
        .and_then(|r| lock_for(r, f.target).map(|(k, s)| (r, k, s)))
        .filter(|_| ok(Kind::Lock))
        .map(|(refresh, k, speed)| with_bfi(Decision::new(Strategy::Lock { refresh, k }, speed)));
    let vrr = f
        .vrr
        .filter(|_| ok(Kind::Vrr))
        .and_then(|range| vrr_repeat(range, f.target))
        .map(|repeat| Decision::new(Strategy::Vrr { repeat }, 1.0));
    let mode = if (f.fullscreen || p.window_modes) && p.mode_switch && ok(Kind::ModeSwitch) {
        // Most exact speed first, then BFI-capable (k ≥ 2) if wanted, then the
        // higher refresh (lower latency).
        f.modes
            .iter()
            .filter(|&&m| Some(m) != f.refresh)
            .filter_map(|&m| lock_for(m, f.target).map(|(k, s)| (m, k, s)))
            .min_by(|a, b| {
                let dev = |x: &(f64, u32, f64)| ((x.2 - 1.0).abs() * 1e4).round();
                let bfi = |x: &(f64, u32, f64)| p.bfi && x.1 < 2;
                dev(a)
                    .total_cmp(&dev(b))
                    .then(bfi(a).cmp(&bfi(b)))
                    .then(b.0.total_cmp(&a.0))
            })
            .map(|(refresh, k, speed)| {
                with_bfi(Decision::new(
                    Strategy::ModeSwitch {
                        refresh,
                        k,
                        vrr: false,
                    },
                    speed,
                ))
            })
    } else {
        None
    };
    // VRR that only a faster mode allows: the slowest such mode (closest to the
    // desktop's choice).
    let mode_ok = (f.fullscreen || p.window_modes) && p.mode_switch && ok(Kind::ModeSwitch);
    let vrr_mode = if vrr.is_none() && mode_ok && ok(Kind::Vrr) {
        f.vrr_full.and_then(|full| {
            f.modes
                .iter()
                .copied()
                .filter(|&m| f.refresh.is_none_or(|r| m > r + 0.5))
                .filter(|&m| {
                    let range = VrrRange {
                        min: full.min,
                        max: full.max.min(m.round().max(full.min)),
                    };
                    vrr_repeat(range, f.target).is_some()
                })
                .min_by(f64::total_cmp)
                .map(|refresh| {
                    Decision::new(
                        Strategy::ModeSwitch {
                            refresh,
                            k: 0,
                            vrr: true,
                        },
                        1.0,
                    )
                })
        })
    } else {
        None
    };

    let mut out = Vec::new();
    // BFI needs a fixed rate: a BFI-capable lock beats VRR when BFI is wanted.
    let lock_bfi = lock.filter(|d| d.bfi_dark > 0);
    out.extend(lock_bfi);
    out.extend(vrr);
    out.extend(vrr_mode);
    out.extend(lock.filter(|d| d.bfi_dark == 0));
    out.extend(mode);
    if let Some(r) = f.refresh
        && r >= CADENCE_FROM_HZ
        && ok(Kind::Cadence)
    {
        out.push(Decision::new(Strategy::Cadence { refresh: r }, 1.0));
    }
    // Blending works on any display, also with an unknown refresh rate.
    out.push(Decision::new(Strategy::Blend, 1.0));
    out
}

/// The strategy to use: the user's forced kind if it is possible, else the best one.
pub fn decide(f: &Facts, p: &Prefs) -> Decision {
    let all = candidates(f, p);
    if p.free {
        // Blend is always a candidate: its schedule is the free-running one.
        if let Some(d) = all.iter().find(|d| d.strategy.kind() == Kind::Blend) {
            return *d;
        }
    }
    p.force
        .and_then(|k| all.iter().find(|d| d.strategy.kind() == k).copied())
        .unwrap_or(all[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_rates() {
        assert!((Target::PAL.hz - 50.1245).abs() < 1e-4);
        assert!((Target::NTSC.hz - 59.8261).abs() < 1e-4);
        use badline_core::c64::vic::VicModel;
        assert_eq!(Target::of(VicModel::Mos6569), Target::PAL);
        assert_eq!(Target::of(VicModel::Mos8562), Target::NTSC);
        assert!((Target::of(VicModel::Mos6567R56A).hz - 60.9932).abs() < 1e-3);
    }

    #[test]
    fn lock_tolerance() {
        let (k, s) = lock_for(100.0, Target::PAL).unwrap();
        assert_eq!(k, 2);
        assert!((s - 0.99752).abs() < 1e-4, "{s}");
        assert_eq!(lock_for(60.0, Target::PAL), None);
        assert_eq!(lock_for(30.0, Target::PAL), None);
        assert_eq!(lock_for(60.0, Target::NTSC).unwrap().0, 1);
        // Right at the edge: 1 % slow still locks, a hair more doesn't.
        let hz = Target::PAL.hz;
        assert!(lock_for(hz * 0.99 + 1e-9, Target::PAL).is_some());
        assert!(lock_for(hz * 0.989, Target::PAL).is_none());
    }

    #[test]
    fn force_uses_a_possible_kind_only() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(100.0);
        let p = Prefs {
            force: Some(Kind::Blend),
            ..Prefs::default()
        };
        assert_eq!(decide(&f, &p).to_string(), "blend");
        let p = Prefs {
            force: Some(Kind::Vrr),
            ..Prefs::default()
        };
        assert_eq!(
            decide(&f, &p).to_string(),
            "lock2",
            "no VRR → forced kind ignored"
        );
    }

    #[test]
    fn free_always_runs_the_free_schedule() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(100.0);
        f.vrr = Some(VrrRange {
            min: 48.0,
            max: 120.0,
        });
        let p = Prefs {
            free: true,
            force: Some(Kind::Lock),
            ..Prefs::default()
        };
        assert_eq!(decide(&f, &p).strategy.kind(), Kind::Blend);
        assert_ne!(decide(&f, &Prefs::default()).strategy.kind(), Kind::Blend);
    }

    #[test]
    fn candidates_offer_every_possible_strategy() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(200.0);
        f.vrr = Some(VrrRange {
            min: 48.0,
            max: 200.0,
        });
        f.fullscreen = true;
        f.modes = vec![200.0, 100.0, 60.0];
        let tags: Vec<String> = candidates(&f, &Prefs::default())
            .iter()
            .map(|d| d.to_string())
            .collect();
        assert_eq!(tags, ["vrr1", "lock4", "mode100/2", "cadence", "blend"]);
    }
}
