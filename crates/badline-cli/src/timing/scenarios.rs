//! Scenario catalogue: host situations × PAL/NTSC → expected strategy. A regression
//! test for [`super::decide`] – every change to the rules shows up here as a diff.
//! Tags: see `impl Display for Decision`.

use super::{Facts, Kind, Prefs, Target, VrrRange, decide};

struct Scenario {
    name: &'static str,
    refresh: Option<f64>,
    vrr: Option<(f64, f64)>,
    /// VRR range not cut to the current mode (`None`: same as `vrr`).
    vrr_full: Option<(f64, f64)>,
    fullscreen: bool,
    modes: &'static [f64],
    bfi: bool,
    mode_switch: bool,
    failed: &'static [Kind],
    pal: &'static str,
    ntsc: &'static str,
}

const BASE: Scenario = Scenario {
    name: "",
    refresh: None,
    vrr: None,
    vrr_full: None,
    fullscreen: false,
    modes: &[],
    bfi: false,
    mode_switch: true,
    failed: &[],
    pal: "",
    ntsc: "",
};

const fn fixed(name: &'static str, hz: f64, pal: &'static str, ntsc: &'static str) -> Scenario {
    Scenario {
        name,
        refresh: Some(hz),
        pal,
        ntsc,
        ..BASE
    }
}

const fn vrr(
    name: &'static str,
    hz: f64,
    min: f64,
    max: f64,
    pal: &'static str,
    ntsc: &'static str,
) -> Scenario {
    Scenario {
        name,
        refresh: Some(hz),
        vrr: Some((min, max)),
        pal,
        ntsc,
        ..BASE
    }
}

const CATALOGUE: &[Scenario] = &[
    Scenario {
        name: "refresh unknown",
        pal: "blend",
        ntsc: "blend",
        ..BASE
    },
    // Fixed rates (window, no VRR).
    fixed("48 Hz", 48.0, "blend", "blend"),
    fixed("50 Hz TV", 50.0, "lock1", "blend"),
    fixed("59.94 Hz", 59.94, "blend", "lock1"),
    fixed("60 Hz laptop panel", 60.0, "blend", "lock1"),
    fixed("75 Hz", 75.0, "blend", "blend"),
    fixed("100 Hz", 100.0, "lock2", "blend"),
    fixed("120 Hz", 120.0, "blend", "lock2"),
    fixed("144 Hz", 144.0, "blend", "blend"),
    fixed("150 Hz", 150.0, "lock3", "blend"),
    fixed("165 Hz", 165.0, "blend", "blend"),
    fixed("180 Hz", 180.0, "blend", "lock3"),
    fixed("200 Hz", 200.0, "lock4", "cadence"),
    fixed("240 Hz", 240.0, "cadence", "lock4"),
    fixed("250 Hz", 250.0, "lock5", "cadence"),
    fixed("300 Hz", 300.0, "lock6", "lock5"),
    fixed("360 Hz", 360.0, "cadence", "lock6"),
    fixed("480 Hz", 480.0, "cadence", "lock8"),
    fixed("500 Hz", 500.0, "lock10", "cadence"),
    // A display a bit off its nominal rate still locks (speed follows it).
    fixed("99.5 Hz", 99.5, "lock2", "blend"),
    fixed("101.2 Hz", 101.2, "lock2", "blend"),
    fixed("98.9 Hz (beyond 1 %)", 98.9, "blend", "blend"),
    // VRR (active in the current window state).
    vrr("FreeSync 48-144", 144.0, 48.0, 144.0, "vrr1", "vrr1"),
    vrr(
        "iiyama 55-120 (LFC for PAL)",
        120.0,
        55.0,
        120.0,
        "vrr2",
        "vrr1",
    ),
    vrr("eDP 40-60", 60.0, 40.0, 60.0, "vrr1", "vrr1"),
    vrr(
        "60-144 (NTSC below the floor)",
        144.0,
        60.0,
        144.0,
        "vrr2",
        "vrr2",
    ),
    vrr("90-120", 120.0, 90.0, 120.0, "vrr2", "vrr2"),
    vrr("110-120 (PAL no fit)", 120.0, 110.0, 120.0, "blend", "vrr2"),
    vrr("110-165 (PAL triples)", 165.0, 110.0, 165.0, "vrr3", "vrr2"),
    vrr("G-Sync 1-240", 240.0, 1.0, 240.0, "vrr1", "vrr1"),
    vrr("50-60 range edge", 60.0, 50.0, 60.0, "vrr1", "vrr1"),
    Scenario {
        name: "VRR failed at runtime (iiyama 120 Hz)",
        refresh: Some(120.0),
        vrr: Some((55.0, 120.0)),
        failed: &[Kind::Vrr],
        pal: "blend",
        ntsc: "lock2",
        ..BASE
    },
    Scenario {
        name: "lock failed at runtime (100 Hz)",
        refresh: Some(100.0),
        failed: &[Kind::Lock],
        pal: "blend",
        ntsc: "blend",
        ..BASE
    },
    // Fullscreen with mode switch.
    Scenario {
        name: "fullscreen 60 Hz, modes 50/60/100/120/144",
        refresh: Some(60.0),
        fullscreen: true,
        modes: &[60.0, 50.0, 100.0, 120.0, 144.0],
        pal: "mode100/2",
        ntsc: "lock1",
        ..BASE
    },
    Scenario {
        name: "fullscreen 144 Hz, modes 144/120/100/60",
        refresh: Some(144.0),
        fullscreen: true,
        modes: &[144.0, 120.0, 100.0, 60.0],
        pal: "mode100/2",
        ntsc: "mode120/2",
        ..BASE
    },
    Scenario {
        name: "fullscreen 59.94 Hz TV, modes 50/59.94",
        refresh: Some(59.94),
        fullscreen: true,
        modes: &[59.94, 50.0],
        pal: "mode50/1",
        ntsc: "lock1",
        ..BASE
    },
    Scenario {
        name: "fullscreen, mode switch off",
        refresh: Some(60.0),
        fullscreen: true,
        modes: &[60.0, 50.0],
        mode_switch: false,
        pal: "blend",
        ntsc: "lock1",
        ..BASE
    },
    Scenario {
        name: "window: no mode switch",
        refresh: Some(60.0),
        modes: &[60.0, 50.0],
        pal: "blend",
        ntsc: "lock1",
        ..BASE
    },
    Scenario {
        name: "fullscreen 75 Hz, no matching mode",
        refresh: Some(75.0),
        fullscreen: true,
        modes: &[75.0, 60.0],
        pal: "blend",
        ntsc: "mode60/1",
        ..BASE
    },
    Scenario {
        name: "fullscreen VRR beats the mode switch",
        refresh: Some(120.0),
        vrr: Some((55.0, 120.0)),
        fullscreen: true,
        modes: &[120.0, 100.0, 60.0],
        pal: "vrr2",
        ntsc: "vrr1",
        ..BASE
    },
    Scenario {
        name: "fullscreen 240 Hz, modes 240/200/120",
        refresh: Some(240.0),
        fullscreen: true,
        modes: &[240.0, 200.0, 120.0],
        pal: "mode200/4",
        ntsc: "lock4",
        ..BASE
    },
    // Black frame insertion wanted.
    Scenario {
        name: "BFI at 100 Hz",
        refresh: Some(100.0),
        bfi: true,
        pal: "lock2+bfi1",
        ntsc: "blend",
        ..BASE
    },
    Scenario {
        name: "BFI at 60 Hz (k = 1: no black frames)",
        refresh: Some(60.0),
        bfi: true,
        pal: "blend",
        ntsc: "lock1",
        ..BASE
    },
    Scenario {
        name: "BFI at 200 Hz (rolling scan)",
        refresh: Some(200.0),
        bfi: true,
        pal: "lock4+scan2",
        ntsc: "cadence",
        ..BASE
    },
    Scenario {
        name: "BFI at 240 Hz: NTSC scans, PAL can't lock",
        refresh: Some(240.0),
        bfi: true,
        pal: "cadence",
        ntsc: "lock4+scan2",
        ..BASE
    },
    Scenario {
        name: "BFI at 300 Hz",
        refresh: Some(300.0),
        bfi: true,
        pal: "lock6+scan3",
        ntsc: "lock5+scan2",
        ..BASE
    },
    Scenario {
        name: "BFI prefers the fixed lock over VRR",
        refresh: Some(120.0),
        vrr: Some((48.0, 120.0)),
        bfi: true,
        pal: "vrr1",
        ntsc: "lock2+bfi1",
        ..BASE
    },
    Scenario {
        // KC's ultrawide (M20 live test 2026-12-05): badline set 99.98 Hz for the
        // window; VRR 55-120 Hz in fullscreen only reaches 100.25 Hz in 120 Hz.
        name: "fullscreen VRR needs the faster mode",
        refresh: Some(99.982),
        vrr: Some((55.0, 100.0)),
        vrr_full: Some((55.0, 120.0)),
        fullscreen: true,
        modes: &[59.97, 99.98, 120.0],
        pal: "mode120/vrr",
        ntsc: "vrr1",
        ..BASE
    },
    Scenario {
        // Default prefs: no switches for a window (the GUI's automatic modes
        // turn them on).
        name: "same display in a window (VRR fullscreen only)",
        refresh: Some(99.982),
        modes: &[59.97, 99.98, 120.0],
        pal: "lock2",
        ntsc: "blend",
        ..BASE
    },
    Scenario {
        name: "BFI picks a k ≥ 2 mode",
        refresh: Some(60.0),
        fullscreen: true,
        modes: &[60.0, 50.0, 100.0],
        bfi: true,
        pal: "mode100/2+bfi1",
        ntsc: "lock1",
        ..BASE
    },
];

#[test]
fn scenario_catalogue() {
    let mut bad = Vec::new();
    for s in CATALOGUE {
        for (target, want) in [(Target::PAL, s.pal), (Target::NTSC, s.ntsc)] {
            let f = Facts {
                target,
                refresh: s.refresh,
                vrr: s.vrr.map(|(min, max)| VrrRange { min, max }),
                vrr_full: s.vrr_full.or(s.vrr).map(|(min, max)| VrrRange { min, max }),
                fullscreen: s.fullscreen,
                modes: s.modes.to_vec(),
                failed: s.failed.to_vec(),
            };
            let p = Prefs {
                mode_switch: s.mode_switch,
                bfi: s.bfi,
                force: None,
                ..Prefs::default()
            };
            let d = decide(&f, &p);
            let got = d.to_string();
            let sys = if target == Target::PAL { "PAL" } else { "NTSC" };
            if got != want {
                bad.push(format!("{} / {sys}: got {got}, want {want}", s.name));
            }
            // Invariants: speed within ±1 %, BFI only on fixed rates with k ≥ 2.
            assert!(
                (d.speed - 1.0).abs() <= super::MAX_SPEED_DEV,
                "{} {sys}",
                s.name
            );
            if d.bfi_dark > 0 {
                assert!(d.strategy.lock_k().is_some_and(|k| k >= 2));
            }
        }
    }
    assert!(bad.is_empty(), "scenario mismatches:\n{}", bad.join("\n"));
}

/// The decision is a pure function: same facts, same answer, independent of the
/// order of the mode list.
#[test]
fn decision_is_deterministic() {
    let mut f = Facts::new(Target::PAL);
    f.refresh = Some(60.0);
    f.fullscreen = true;
    f.modes = vec![144.0, 100.0, 50.0, 60.0];
    let a = decide(&f, &Prefs::default());
    f.modes.reverse();
    assert_eq!(decide(&f, &Prefs::default()), a);
    assert_eq!(a.to_string(), "mode100/2");
}
