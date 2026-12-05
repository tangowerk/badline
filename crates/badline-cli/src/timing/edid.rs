//! EDID hints for the display timing decision (M13 S2a): monitor name, vertical
//! range limits, the AMD FreeSync vendor block and the detailed timings.
//!
//! Hints only – measurement is the truth (SPEC "Decisions (#34 display timing)").
//! The range descriptor (tag $FD) is what Linux' amdgpu uses as the adaptive-sync
//! range on DisplayPort; the FreeSync block (CTA-861 vendor block, OUI 00-00-1A) is
//! the HDMI source and often wider. Neither proves that VRR is switched on.

/// A detailed timing (resolution and exact refresh).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub w: u32,
    pub h: u32,
    pub hz: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edid {
    /// Monitor name descriptor ($FC).
    pub name: Option<String>,
    /// Vertical rate limits from the range descriptor ($FD), Hz.
    pub range: Option<(f64, f64)>,
    /// FreeSync range from the AMD vendor-specific data block, Hz.
    pub freesync: Option<(f64, f64)>,
    /// EDID 1.4 "continuous frequency": the display takes any timing inside the
    /// range descriptor, not only the listed modes.
    pub continuous: bool,
    /// Detailed timings of the base block and the CTA extensions.
    pub timings: Vec<Timing>,
}

impl Edid {
    /// The adaptive-sync range a driver would use: the range descriptor, else the
    /// FreeSync block. `None` without any hint of VRR support (a range descriptor
    /// alone is only taken when the FreeSync block confirms VRR).
    pub fn vrr_range(&self) -> Option<(f64, f64)> {
        self.freesync?;
        self.range.or(self.freesync)
    }

    /// Refresh range in which a mode the display does not list may be set (M20):
    /// the range descriptor of a continuous-frequency display, or a VRR range.
    pub fn own_mode_range(&self) -> Option<(f64, f64)> {
        if self.continuous {
            self.range
        } else {
            self.vrr_range()
        }
    }
}

const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Parse an EDID blob (base block plus extensions). `None` for anything that is
/// not an EDID 1.x base block.
pub fn parse(data: &[u8]) -> Option<Edid> {
    if data.len() < 128 || data[..8] != HEADER {
        return None;
    }
    let mut e = Edid {
        continuous: data[18] == 1 && data[19] >= 4 && data[24] & 0x01 != 0,
        ..Edid::default()
    };
    for d in data[54..126].as_chunks::<18>().0 {
        descriptor(d, &mut e);
    }
    for ext in data[128..].as_chunks::<128>().0 {
        if ext[0] == 0x02 {
            cta(ext, &mut e);
        }
    }
    Some(e)
}

/// One 18-byte descriptor: a detailed timing or a display descriptor.
fn descriptor(d: &[u8], e: &mut Edid) {
    let clock = u16::from_le_bytes([d[0], d[1]]);
    if clock != 0 {
        if let Some(t) = timing(d) {
            e.timings.push(t);
        }
        return;
    }
    match d[3] {
        0xFC => {
            let text: String = d[5..18]
                .iter()
                .take_while(|&&b| b != 0x0A)
                .map(|&b| b as char)
                .collect();
            let text = text.trim().to_string();
            if !text.is_empty() {
                e.name = Some(text);
            }
        }
        0xFD => {
            // EDID 1.4: flag bits add 255 to the max (bit 1) / min (bit 0) rate.
            let min = d[5] as f64 + if d[4] & 0x01 != 0 { 255.0 } else { 0.0 };
            let max = d[6] as f64 + if d[4] & 0x02 != 0 { 255.0 } else { 0.0 };
            if min > 0.0 && max >= min {
                e.range = Some((min, max));
            }
        }
        _ => {}
    }
}

fn timing(d: &[u8]) -> Option<Timing> {
    let clock = u16::from_le_bytes([d[0], d[1]]) as f64 * 10_000.0;
    let ha = d[2] as u32 | ((d[4] as u32 >> 4) << 8);
    let hb = d[3] as u32 | ((d[4] as u32 & 0x0F) << 8);
    let va = d[5] as u32 | ((d[7] as u32 >> 4) << 8);
    let vb = d[6] as u32 | ((d[7] as u32 & 0x0F) << 8);
    let total = ((ha + hb) * (va + vb)) as f64;
    if ha == 0 || va == 0 || total == 0.0 {
        return None;
    }
    let interlaced = d[17] & 0x80 != 0;
    let hz = clock / total * if interlaced { 2.0 } else { 1.0 };
    Some(Timing {
        w: ha,
        h: if interlaced { va * 2 } else { va },
        hz,
    })
}

/// CTA-861 extension: data blocks (FreeSync VSDB) and detailed timings.
fn cta(ext: &[u8], e: &mut Edid) {
    let dtd = (ext[2] as usize).min(127);
    if dtd >= 4 {
        let mut i = 4;
        while i < dtd {
            let tag = ext[i] >> 5;
            let len = (ext[i] & 0x1F) as usize;
            let block = &ext[i + 1..(i + 1 + len).min(dtd)];
            // AMD vendor block: OUI 00-00-1A (little endian), version, flags, min, max.
            if tag == 3 && block.len() >= 7 && block[..3] == [0x1A, 0x00, 0x00] {
                let (min, max) = (block[5] as f64, block[6] as f64);
                if min > 0.0 && max > min {
                    e.freesync = Some((min, max));
                }
            }
            i += 1 + len;
        }
        for d in ext[dtd..127].as_chunks::<18>().0 {
            if u16::from_le_bytes([d[0], d[1]]) == 0 {
                break;
            }
            if let Some(t) = timing(d) {
                e.timings.push(t);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// 34" ultrawide (DP, 3440×1440 @ 100/120 Hz, FreeSync); serial descriptor
    /// blanked.
    const ULTRAWIDE: &str = "00ffffffffffff0026cd5676010101010c240104b55023783b8195a355539f250a5054bfef80d1c0e1c0d100b300a940a9c081808100e77c70a0d0a0295030203a0020593100001a000000ff0030303030303030303030303030000000fd003778b7b742010a202020202020000000fc00504c3334393357510a2020202001ab02032ff1463f900103020423090707830100006d1a000002013078000000000000e200eae305e000e60607018b6011d2ff70a0d0a04c5030203a0020593100001a4ed470a0d0a0465030203a0020593100001a6fc200a0a0a055503020350020593100001a565e00a0a0a029503020350020593100001a000000000000000032";
    /// 13" laptop panel (eDP, 1920×1200 @ 60 Hz, range 40-60 Hz, no FreeSync block).
    const PANEL: &str = "00ffffffffffff0030aeaf410000000009220104a51d1278e3e1e5a5534b9d240d505400000001010101010101010101010101010101423c80a070b02440302075041eb310000018000000fd00283c4b4b10010a2020202020200000000f00d10a3cd10a28280e0451a14620000000fc00544c31333356444d5030310a2001e7702079020020000c1b060046200000000000180021001d2c0bfe068007b004005a7a53b0249d4d920d0235540080008000801278260009020000000000010000220014945a02057f079f002f001f00af04230016000400810014731a00000301283c0000000000003c000000008d00000000000000000000000000000000ba90";

    #[test]
    fn ultrawide_freesync_and_range() {
        let e = parse(&hex(ULTRAWIDE)).unwrap();
        assert_eq!(e.name.as_deref(), Some("PL3493WQ"));
        assert_eq!(e.range, Some((55.0, 120.0)));
        assert_eq!(e.freesync, Some((48.0, 120.0)));
        // The driver's DP range is the range descriptor.
        assert_eq!(e.vrr_range(), Some((55.0, 120.0)));
        let rates: Vec<String> = e
            .timings
            .iter()
            .map(|t| format!("{}x{}@{:.2}", t.w, t.h, t.hz))
            .collect();
        assert_eq!(rates[0], "3440x1440@59.97");
        assert!(rates.contains(&"3440x1440@99.98".to_string()), "{rates:?}");
        assert!(rates.contains(&"3440x1440@120.00".to_string()), "{rates:?}");
        assert!(rates.contains(&"3440x1440@59.97".to_string()), "{rates:?}");
    }

    #[test]
    fn panel_range_without_freesync_is_no_vrr_hint() {
        let e = parse(&hex(PANEL)).unwrap();
        assert_eq!(e.name.as_deref(), Some("TL133VDMP01"));
        assert_eq!(e.range, Some((40.0, 60.0)));
        assert_eq!(e.freesync, None);
        assert_eq!(e.vrr_range(), None);
        assert!(e.continuous);
        assert_eq!(e.own_mode_range(), Some((40.0, 60.0)));
        assert_eq!(e.timings.len(), 1);
        assert_eq!((e.timings[0].w, e.timings[0].h), (1920, 1200));
        assert!((e.timings[0].hz - 60.0).abs() < 0.01);
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse(&[0u8; 128]), None);
        assert_eq!(parse(&hex(PANEL)[..100]), None);
    }
}
