//! System check: traffic lights for ROMs, audio, display, input and speed, each
//! with a concrete recommendation when it is not green. Pure: the GUI collects the
//! facts, this module judges them.

/// Traffic light.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Warn,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub what: &'static str,
    pub level: Level,
    pub detail: String,
    /// What to do about a yellow or red light.
    pub advice: Option<&'static str>,
    /// The ROM download can fix it (button next to the advice).
    pub fetch_roms: bool,
}

/// Facts the GUI collects for the check.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub dos_rom: bool,
    pub has_audio: bool,
    pub audio_rate: u32,
    /// Audio underruns in the last few seconds of normal-speed running.
    pub recent_underruns: u64,
    /// GPU adapter description; software rasterizer (llvmpipe, WARP …).
    pub adapter: String,
    pub software_render: bool,
    /// Display refresh rate in Hz, if the platform reports it.
    pub refresh_hz: Option<f32>,
    pub anti_stutter: bool,
    pub pads: usize,
    pub numpad_joystick: bool,
    /// Emulation speed in % of PAL realtime while neither warp nor paused (`None`
    /// = not measured, e.g. right after start).
    pub speed: Option<f32>,
    /// Share of the time the emulation thread worked, in % (same window as
    /// `speed`).
    pub busy: f32,
}

/// Above this busy share a too low speed is the host's fault; below it the
/// emulation waited (paced by the display).
const BUSY_LIMIT: f32 = 85.0;

/// Dropouts tolerated per steady stretch (a device starting up may miss a buffer).
const UNDERRUN_LIMIT: u64 = 2;

/// Judge the facts. Order: ROMs, audio, display, input, speed.
pub fn checks(f: &Facts) -> Vec<Check> {
    let mut v = Vec::new();
    let ok = |what, detail: String| Check {
        what,
        level: Level::Ok,
        detail,
        advice: None,
        fetch_roms: false,
    };
    v.push(if f.dos_rom {
        ok("ROMs", "C64 and 1541 DOS ROMs found".into())
    } else {
        Check {
            what: "ROMs",
            level: Level::Warn,
            detail: "no 1541 DOS ROM – only virtual drives".into(),
            advice: Some("download the stock ROMs; fast loaders need the true 1541"),
            fetch_roms: true,
        }
    });
    v.push(if !f.has_audio {
        Check {
            what: "Audio",
            level: Level::Bad,
            detail: "no output device – running silent".into(),
            advice: Some("connect or enable an audio output, then restart badline"),
            fetch_roms: false,
        }
    } else if f.recent_underruns > UNDERRUN_LIMIT {
        Check {
            what: "Audio",
            level: Level::Warn,
            detail: format!(
                "{} Hz, {} dropouts recently",
                f.audio_rate, f.recent_underruns
            ),
            advice: Some("close programs that load the CPU; dropouts crackle"),
            fetch_roms: false,
        }
    } else {
        ok("Audio", format!("{} Hz", f.audio_rate))
    });
    let hz = f
        .refresh_hz
        .map(|h| format!(", {h:.0} Hz"))
        .unwrap_or_default();
    v.push(if f.software_render {
        Check {
            what: "Display",
            level: Level::Bad,
            detail: format!("software rendering: {}{hz}", f.adapter),
            advice: Some("install the GPU's Vulkan/OpenGL driver – the CPU draws the picture now"),
            fetch_roms: false,
        }
    } else if !f.anti_stutter
        && f.refresh_hz
            .is_some_and(|h| (h / 50.0).fract().min(1.0 - (h / 50.0).fract()) > 0.02)
    {
        Check {
            what: "Display",
            level: Level::Warn,
            detail: format!("{}{hz} – not a multiple of 50 Hz", f.adapter),
            advice: Some("switch Anti-Micro-Stuttering on (VIDEO tab) for smooth motion"),
            fetch_roms: false,
        }
    } else {
        ok("Display", format!("{}{hz}", f.adapter))
    });
    v.push(if f.pads > 0 {
        ok("Input", format!("keyboard, {} gamepad(s)", f.pads))
    } else if f.numpad_joystick {
        ok("Input", "keyboard, numpad joystick".into())
    } else {
        Check {
            what: "Input",
            level: Level::Warn,
            detail: "keyboard only – no joystick".into(),
            advice: Some("connect a gamepad or switch the numpad joystick on (INPUT tab)"),
            fetch_roms: false,
        }
    });
    if let Some(s) = f.speed {
        v.push(if s < 97.0 {
            Check {
                what: "Speed",
                level: Level::Bad,
                detail: format!("{s:.0} % of a real C64"),
                advice: Some(if f.busy >= BUSY_LIMIT {
                    "the host is too slow: close other programs, plug in the power supply"
                } else {
                    "the display takes fewer pictures than needed (the computer is not \
                     busy): move the window to the focused screen, or try another \
                     display sync on the VIDEO tab"
                }),
                fetch_roms: false,
            }
        } else {
            ok("Speed", format!("{s:.0} %"))
        });
    }
    v
}

/// The worst light.
pub fn worst(checks: &[Check]) -> Level {
    checks.iter().map(|c| c.level).max().unwrap_or(Level::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Facts {
        Facts {
            dos_rom: true,
            has_audio: true,
            audio_rate: 48000,
            adapter: "GPU (Vulkan)".into(),
            refresh_hz: Some(60.0),
            anti_stutter: true,
            pads: 1,
            speed: Some(100.0),
            busy: 20.0,
            ..Facts::default()
        }
    }

    #[test]
    fn all_green() {
        let c = checks(&good());
        assert_eq!(c.len(), 5);
        assert_eq!(worst(&c), Level::Ok);
        assert!(c.iter().all(|c| c.advice.is_none()));
    }

    #[test]
    fn problems_get_advice() {
        let mut f = Facts {
            recent_underruns: 3,
            ..good()
        };
        assert_eq!(checks(&f)[1].level, Level::Warn);
        f.recent_underruns = 2;
        assert_eq!(checks(&f)[1].level, Level::Ok);
        let f = Facts {
            dos_rom: false,
            has_audio: false,
            software_render: true,
            pads: 0,
            speed: Some(80.0),
            ..good()
        };
        let c = checks(&f);
        assert_eq!(worst(&c), Level::Bad);
        assert!(
            c.iter()
                .all(|c| (c.level == Level::Ok) == c.advice.is_none())
        );
        assert!(c[0].fetch_roms);
        assert_eq!(c[3].level, Level::Warn);
    }

    #[test]
    fn display_rate_only_matters_without_blending() {
        let mut f = Facts {
            anti_stutter: false,
            ..good()
        };
        assert_eq!(checks(&f)[2].level, Level::Warn);
        f.refresh_hz = Some(100.0);
        assert_eq!(checks(&f)[2].level, Level::Ok);
        f.refresh_hz = Some(49.99);
        assert_eq!(checks(&f)[2].level, Level::Ok);
        f.refresh_hz = None;
        assert_eq!(checks(&f)[2].level, Level::Ok);
    }

    #[test]
    fn slow_speed_blames_the_host_only_when_busy() {
        let advice = |busy| {
            let f = Facts {
                speed: Some(43.0),
                busy,
                ..good()
            };
            checks(&f).last().unwrap().advice.unwrap()
        };
        assert!(advice(95.0).contains("host is too slow"));
        assert!(advice(8.0).contains("display"));
    }
}
