//! System ROM images. The core never loads files; frontends pass the bytes in.

pub const BASIC_SIZE: usize = 0x2000;
pub const KERNAL_SIZE: usize = 0x2000;
pub const CHAR_SIZE: usize = 0x1000;

#[derive(Clone)]
pub struct Roms {
    pub basic: Box<[u8; BASIC_SIZE]>,
    pub kernal: Box<[u8; KERNAL_SIZE]>,
    pub chargen: Box<[u8; CHAR_SIZE]>,
}

impl Roms {
    /// Build from raw images; fails if a size is wrong.
    pub fn new(basic: &[u8], kernal: &[u8], chargen: &[u8]) -> Result<Self, String> {
        fn arr<const N: usize>(name: &str, d: &[u8]) -> Result<Box<[u8; N]>, String> {
            let v: Box<[u8]> = d.into();
            v.try_into()
                .map_err(|_| format!("{name} ROM must be {N} bytes, got {}", d.len()))
        }
        Ok(Roms {
            basic: arr("BASIC", basic)?,
            kernal: arr("KERNAL", kernal)?,
            chargen: arr("character", chargen)?,
        })
    }

    /// Synthetic ROMs for tests: each image filled with a distinct byte, with the
    /// KERNAL's reset vector pointing at `reset`.
    pub fn synthetic(reset: u16) -> Self {
        let mut kernal = [0x4E; KERNAL_SIZE];
        kernal[0x1FFC] = reset as u8;
        kernal[0x1FFD] = (reset >> 8) as u8;
        Roms::new(&[0xBA; BASIC_SIZE], &kernal, &[0xC4; CHAR_SIZE]).unwrap()
    }
}

crate::fields!(Roms {
    basic,
    kernal,
    chargen
});

impl crate::state::Blank for Roms {
    fn blank() -> Self {
        Roms {
            basic: Box::new([0; BASIC_SIZE]),
            kernal: Box::new([0; KERNAL_SIZE]),
            chargen: Box::new([0; CHAR_SIZE]),
        }
    }
}
