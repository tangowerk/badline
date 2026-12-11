//! Snapshot cartridge (#58): the running machine's memory and chip registers as a
//! startable EasyFlash CRT. Plugged into a C64 (badline, another emulator, an
//! EasyFlash 3 or an Ultimate), it restores 64K RAM, colour RAM, VIC, SID, CIAs
//! and the CPU, switches itself off and continues the program.
//!
//! The restore code is `assets/snapcart/snapcart.asm` (bank 0 ROMH, Ultimax boot).
//! Not restored: the drives (a program that loads more later needs its disk in the
//! same state), the datasette, internal chip states that no register reaches (SID
//! envelope and oscillator phase, the VIC's raster position, CIA timer phase), and
//! up to 23 bytes of the stack page below the stack pointer (RTI frame + stub).
//!
//! [`build_prg`] makes the same snapshot a program instead (`LOAD"…",8` + `RUN`):
//! the memory image compressed, unpacked by code that runs from pages of the
//! snapshot holding a single byte value (filled back at the end), see
//! `assets/snapcart/snapprg*.asm`.

use badline_core::c64::C64;
use badline_core::machine::Machine;
use badline_core::media::crt::{Chip, ChipKind, Crt};

const CODE: &[u8; 0x2000] = include_bytes!("../assets/snapcart/snapcart.bin");

/// Offsets in the data block (bank 0 ROML), as in snapcart.asm.
const COLOR: usize = 0x000;
const VIC: usize = 0x400;
const SID: usize = 0x440;
const CIA1: usize = 0x460;
const CIA2: usize = 0x480;
const FINAL_S: usize = 0x4A0;
const STUB: usize = 0x4A1;

/// Runs the machine to the next instruction boundary (where the CPU state is
/// complete) – call before [`build`].
pub fn settle(c64: &mut C64) {
    if !c64.cpu.at_instruction_boundary() {
        c64.step();
    }
}

pub(crate) fn cia_block(c: &badline_core::c64::cia::Cia, now: u64) -> [u8; 32] {
    let mut d = [0u8; 32];
    let peek = |r: u8| c.peek_at(r, now);
    d[0] = c.pra;
    d[1] = c.prb;
    d[2] = c.ddra;
    d[3] = c.ddrb;
    d[4] = peek(4);
    d[5] = peek(5);
    d[6] = c.ta.latch as u8;
    d[7] = (c.ta.latch >> 8) as u8;
    d[8] = peek(6);
    d[9] = peek(7);
    d[10] = c.tb.latch as u8;
    d[11] = (c.tb.latch >> 8) as u8;
    d[12] = c.ta.cr;
    d[13] = c.tb.cr;
    d[14] = c.imr;
    d[15..19].copy_from_slice(&c.tod.time);
    d
}

/// The snapshot as an EasyFlash CRT image. The CPU must be at an instruction
/// boundary ([`settle`]).
pub fn build(c64: &C64, name: &str) -> Result<Vec<u8>, String> {
    let cpu = &c64.cpu;
    if !cpu.at_instruction_boundary() {
        return Err("the CPU is inside an instruction".into());
    }
    let s = cpu.s;
    // Stub (20 bytes) + RTI frame (3) below the stack pointer, without wrapping.
    if s < 22 {
        return Err(format!(
            "the stack is nearly full (S = ${s:02X}) – no room for the restart code"
        ));
    }
    let mut ram = c64.bus.ram.to_vec();
    let page = |a: u8| 0x100 | a as usize;
    ram[page(s)] = (cpu.pc >> 8) as u8;
    ram[page(s - 1)] = cpu.pc as u8;
    ram[page(s - 2)] = cpu.p;
    let stub_at = page(s - 22);
    let port = &c64.bus.port;
    let stub = [
        0xA9, 0x04, 0x8D, 0x02, 0xDE, // cartridge off
        0xA9, port.ddr, 0x85, 0x00, // 6510 port
        0xA9, port.data, 0x85, 0x01, //
        0xA9, cpu.a, 0xA2, cpu.x, 0xA0, cpu.y, //
        0x40,  // RTI
    ];
    ram[stub_at..stub_at + stub.len()].copy_from_slice(&stub);

    let now = c64.bus.now;
    let mut data = vec![0xFFu8; 0x2000];
    data[COLOR..COLOR + 0x400].copy_from_slice(&c64.bus.color[..]);
    data[VIC..VIC + 0x2F].copy_from_slice(&c64.bus.vic.regs[..0x2F]);
    data[SID..SID + 25].copy_from_slice(&c64.bus.sid.regs());
    data[CIA1..CIA1 + 32].copy_from_slice(&cia_block(&c64.bus.cia1, now));
    data[CIA2..CIA2 + 32].copy_from_slice(&cia_block(&c64.bus.cia2, now));
    data[FINAL_S] = s - 3;
    data[STUB] = stub_at as u8;
    data[STUB + 1] = (stub_at >> 8) as u8;

    let chip = |bank: u16, load: u16, d: &[u8]| Chip {
        kind: ChipKind::Flash,
        bank,
        load,
        data: d.to_vec(),
    };
    let mut chips = vec![chip(0, 0x8000, &data), chip(0, 0xA000, CODE)];
    for b in 0..4u16 {
        let base = b as usize * 0x4000;
        chips.push(chip(b + 1, 0x8000, &ram[base..base + 0x2000]));
        chips.push(chip(b + 1, 0xA000, &ram[base + 0x2000..base + 0x4000]));
    }
    let crt = Crt {
        version: 0x0100,
        hw_type: 32,
        hw_subtype: 0,
        exrom: true,
        game: false,
        name: name.chars().take(32).collect(),
        chips,
    };
    Ok(crt.to_bytes())
}

const BOOT: &[u8] = include_bytes!("../assets/snapcart/snapprg-boot.bin");
/// The restore part assembled at $1000 and $2000: the differing bytes are high
/// bytes to relocate.
const RESTORE_1000: &[u8] = include_bytes!("../assets/snapcart/snapprg-1000.bin");
const RESTORE_2000: &[u8] = include_bytes!("../assets/snapcart/snapprg-2000.bin");

/// Offsets in the restore part, as in snapprg.asm.
const P_S: usize = 3;
const P_STUB: usize = 4;
const P_END: usize = 6;
const P_SDEC: usize = 8;
const P_VIC: usize = 9;
const P_SID: usize = 56;
const P_RD: usize = 85;
/// Boot parameters (snapprg-boot.asm, $0810) as offsets into BOOT ($0801).
const BOOT_PARAMS: usize = 0x0F;
/// The restore part's pages in the PRG start here, the block follows them.
const RESTORE_PAGE: u8 = 0x09;
const PORT_RAM: u8 = 0x34;
const PORT_IO: u8 = 0x35;

/// The snapshot as a startable program (load address $0801, `RUN`). The CPU must
/// be at an instruction boundary ([`settle`]).
pub fn build_prg(c64: &C64) -> Result<Vec<u8>, String> {
    let cpu = &c64.cpu;
    if !cpu.at_instruction_boundary() {
        return Err("the CPU is inside an instruction".into());
    }
    if c64.bus.cart.is_some() {
        return Err(
            "a cartridge is plugged in – its ROM is not part of a program \
                    snapshot (save it as a cartridge instead)"
                .into(),
        );
    }
    let pages = (RESTORE_1000.len() + CIA_WRITES).div_ceil(256) as u8;
    let ram = &c64.bus.ram[..];
    let mut last_err = format!(
        "no free room: the restore code needs {pages} pages whose contents \
         also exist elsewhere in memory – save it as a cartridge instead"
    );
    for (page, src) in free_pages(ram, pages) {
        match prg_with(c64, page, src, pages) {
            Ok(prg) => return Ok(prg),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Where the restore part's pages get their contents back from at the end.
#[derive(Clone, Copy, Debug)]
enum Refill {
    /// They hold one byte value.
    Fill(u8),
    /// The same bytes lie at this address too.
    Copy(u16),
}

/// Candidate homes for the restore part: page-aligned runs of `pages` pages
/// outside page 0/1, the boot area and I/O whose contents the stub can rebuild
/// (one byte value, or a copy elsewhere – unused RAM keeps its power-on
/// pattern), lowest first.
fn free_pages(ram: &[u8], pages: u8) -> Vec<(u8, Refill)> {
    let len = pages as usize * 256;
    let usable =
        |a: usize| (0x200..=0xD000 - len).contains(&a) || (0xE000..=0x10000 - len).contains(&a);
    (0x02..=0xD0 - pages)
        .filter(|&p| p + pages <= 0x08 || p >= RESTORE_PAGE + pages)
        .filter_map(|p| {
            let at = p as usize * 256;
            let area = &ram[at..at + len];
            if area.iter().all(|&b| b == area[0]) {
                return Some((p, Refill::Fill(area[0])));
            }
            (0x200..=0x10000 - len)
                .filter(|&a| usable(a) && (a + len <= at || a >= at + len))
                .find(|&a| ram[a..a + len] == *area)
                .map(|a| (p, Refill::Copy(a as u16)))
        })
        .collect()
}

fn prg_with(c64: &C64, page: u8, refill: Refill, pages: u8) -> Result<Vec<u8>, String> {
    let cpu = &c64.cpu;
    let mut ram = c64.bus.ram.to_vec();
    // The stub (on the stack page below S, under the RTI frame): rebuild the
    // restore part's pages, the 6510 port, A/X/Y, RTI.
    let port = &c64.bus.port;
    let mut stub = Vec::new();
    let body = match refill {
        Refill::Fill(v) => {
            stub.extend([0xA9, v, 0xA2, 0x00]);
            3
        }
        Refill::Copy(_) => {
            stub.extend([0xA2, 0x00]);
            6
        }
    };
    for p in 0..pages {
        if let Refill::Copy(a) = refill {
            let [lo, hi] = (a + p as u16 * 256).to_le_bytes();
            stub.extend([0xBD, lo, hi]);
        }
        stub.extend([0x9D, 0x00, page + p]);
    }
    stub.extend([0xE8, 0xD0, (-(body * pages as i16 + 3)) as u8]);
    stub.extend([
        0xA9, port.ddr, 0x85, 0x00, 0xA9, port.data, 0x85, 0x01, //
        0xA9, cpu.a, 0xA2, cpu.x, 0xA0, cpu.y, 0x40,
    ]);
    let s = cpu.s as usize;
    if s < stub.len() + 4 {
        return Err(format!(
            "the stack is nearly full (S = ${s:02X}) – no room for the restart code"
        ));
    }
    let page1 = |a: usize| 0x100 | a;
    ram[page1(s)] = (cpu.pc >> 8) as u8;
    ram[page1(s - 1)] = cpu.pc as u8;
    ram[page1(s - 2)] = cpu.p;
    let stub_at = page1(s - 2 - stub.len());
    ram[stub_at..stub_at + stub.len()].copy_from_slice(&stub);
    // The unpacker's stack: the two bytes below the stub stay out of the image.
    let sdec = s - 3 - stub.len();

    let free = (page as usize * 256, (page + pages) as usize * 256);
    let color: Vec<u8> = c64.bus.color.iter().map(|c| c & 0x0F).collect();
    // The top of memory may stay uncompressed (it is in place after the move) –
    // grow it until the unpacker never overwrites stream bytes it has not read.
    let mut top = 0x10000usize;
    let (stream, start) = loop {
        if top > free.0 && top < free.1 {
            top = free.0; // never split the free pages
        }
        if top <= (RESTORE_PAGE + pages) as usize * 256 {
            return Err("the snapshot does not compress enough to unpack in place".into());
        }
        let mut stream = Vec::new();
        let mut marks = Vec::new();
        segment(&mut stream, 0xD800, PORT_IO, &color, None);
        let hole = page1(sdec - 1);
        segment(&mut stream, 2, PORT_RAM, &ram[2..hole], Some(&mut marks));
        let low_end = free.0.min(top);
        segment(
            &mut stream,
            hole + 2,
            PORT_RAM,
            &ram[hole + 2..low_end],
            Some(&mut marks),
        );
        if free.1 < top {
            segment(
                &mut stream,
                free.1,
                PORT_RAM,
                &ram[free.1..top],
                Some(&mut marks),
            );
        }
        let Some(start) = top.checked_sub(stream.len()) else {
            return Err("the snapshot does not compress enough".into());
        };
        if !marks
            .iter()
            .all(|&(o_end, i_after)| o_end <= start + i_after)
        {
            top -= 0x100;
            continue;
        }
        if free.1 <= top && free.1 > start / 256 * 256 {
            // The free pages would lie under the packed data: keep them and
            // everything above uncompressed (the stub rebuilds them anyway).
            top = free.0;
            continue;
        }
        break (stream, start);
    };
    let dst_page = (start / 256) as u8;
    let src_page = RESTORE_PAGE + pages;
    let block_pages = 0x100 - dst_page as usize;
    if dst_page < src_page || src_page as usize + block_pages > 0xD0 {
        return Err(format!(
            "the packed snapshot is too big for a program ({} KB)",
            (stream.len() + 0x10000 - top) / 1024
        ));
    }

    let mut restore = relocate(page);
    restore[P_S] = (s - 3) as u8;
    restore[P_STUB..P_STUB + 2].copy_from_slice(&(stub_at as u16).to_le_bytes());
    restore[P_SDEC] = sdec as u8;
    restore[P_VIC..P_VIC + 0x2F].copy_from_slice(&c64.bus.vic.regs[..0x2F]);
    restore[P_SID..P_SID + 25].copy_from_slice(&c64.bus.sid.regs());
    restore[P_RD..P_RD + 2].copy_from_slice(&(start as u16).to_le_bytes());
    restore[P_END..P_END + 2].copy_from_slice(&(top as u16).to_le_bytes());
    restore.extend(cia_writes(c64));
    debug_assert!(restore.len() <= pages as usize * 256);
    restore.resize(pages as usize * 256, 0);

    let mut boot = BOOT.to_vec();
    boot[BOOT_PARAMS..BOOT_PARAMS + 5].copy_from_slice(&[
        src_page,
        dst_page,
        block_pages as u8,
        page,
        pages,
    ]);
    boot.resize(0x0900 - 0x0801, 0);

    let mut prg = vec![0x01, 0x08];
    prg.extend(boot);
    prg.extend(restore);
    prg.resize(prg.len() + (start - dst_page as usize * 256), 0);
    prg.extend(&stream);
    prg.extend(&ram[top..]);
    debug_assert_eq!(
        prg.len(),
        2 + (src_page as usize - 8) * 256 - 1 + block_pages * 256
    );
    Ok(prg)
}

/// The CIA restore as two write lists (lo, hi, value; hi 0 ends a list) for
/// snapprg.asm `writes`: ports, TOD, counters via latch + force load, then the
/// real latches; after the restore code drops pending flags, the masks.
const CIA_WRITES: usize = 3 * (2 * 22 + 1 + 2 + 1);

fn cia_writes(c64: &C64) -> Vec<u8> {
    let now = c64.bus.now;
    let mut w = Vec::new();
    let cias = [(0xDCu8, &c64.bus.cia1), (0xDD, &c64.bus.cia2)];
    for (hi, cia) in cias {
        let d = cia_block(cia, now);
        let mut put = |reg: u8, v: u8| w.extend([reg, hi, v]);
        // The boot code masked all interrupts already ($7F to both ICRs).
        put(0x0E, 0);
        put(0x0F, 0);
        for r in 0..4 {
            put(r, d[r as usize]);
        }
        // TOD: hours stop the clock, tenths start it.
        for (reg, i) in [(0x0B, 18), (0x0A, 17), (0x09, 16), (0x08, 15)] {
            put(reg, d[i]);
        }
        for (reg, i) in [(4, 4), (5, 5), (6, 8), (7, 9)] {
            put(reg, d[i]);
        }
        put(0x0E, 0x10);
        put(0x0F, 0x10);
        put(0x0E, d[12] & 0xEF);
        put(0x0F, d[13] & 0xEF);
        for (reg, i) in [(4, 6), (5, 7), (6, 10), (7, 11)] {
            put(reg, d[i]);
        }
    }
    w.extend([0, 0, 0]);
    for (hi, cia) in cias {
        w.extend([0x0D, hi, cia.imr | 0x80]);
    }
    w.extend([0, 0, 0]);
    debug_assert_eq!(w.len(), CIA_WRITES);
    w
}

/// The restore part for `page`: the bytes that differ between the two
/// assemblies are high bytes of its own addresses.
fn relocate(page: u8) -> Vec<u8> {
    RESTORE_1000
        .iter()
        .zip(RESTORE_2000)
        .map(|(&a, &b)| {
            if a == b {
                a
            } else {
                a.wrapping_sub(0x10).wrapping_add(page)
            }
        })
        .collect()
}

/// Appends one segment (header + tokens) to the stream. `marks` gets, per token,
/// the address its output ends at and the stream length after it.
fn segment(
    out: &mut Vec<u8>,
    addr: usize,
    port: u8,
    data: &[u8],
    mut marks: Option<&mut Vec<(usize, usize)>>,
) {
    out.extend([0xFF, addr as u8, (addr >> 8) as u8, port]);
    for (end, tok) in lz(data) {
        out.extend(tok);
        if let Some(m) = marks.as_deref_mut() {
            m.push((addr + end, out.len()));
        }
    }
}

/// LZ tokens (see snapprg.asm) for `data`, each with the data offset it ends at.
/// Greedy with hash chains; matches stay inside `data`.
fn lz(data: &[u8]) -> Vec<(usize, Vec<u8>)> {
    const MAX_LEN: usize = 65;
    const NONE: u32 = u32::MAX;
    let n = data.len();
    let hash = |p: usize| {
        let v = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], 0]);
        (v.wrapping_mul(2_654_435_761) >> 16) as usize
    };
    let mut head = vec![NONE; 1 << 16];
    let mut prev = vec![NONE; n];
    let insert = |p: usize, head: &mut Vec<u32>, prev: &mut Vec<u32>| {
        if p + 3 <= n {
            let h = hash(p);
            prev[p] = head[h];
            head[h] = p as u32;
        }
    };
    let mut toks = Vec::new();
    let literals = |toks: &mut Vec<(usize, Vec<u8>)>, from: usize, to: usize| {
        let mut a = from;
        while a < to {
            let b = (a + 128).min(to);
            let mut t = vec![(b - a - 1) as u8];
            t.extend(&data[a..b]);
            toks.push((b, t));
            a = b;
        }
    };
    let (mut p, mut lit) = (0, 0);
    while p < n {
        let (mut len, mut off) = (0, 0);
        if p + 3 <= n {
            let max = MAX_LEN.min(n - p);
            let mut q = head[hash(p)];
            let mut tries = 0;
            while q != NONE && tries < 256 {
                let qu = q as usize;
                if p - qu > 0xFFFF {
                    break;
                }
                let l = (0..max)
                    .take_while(|&i| data[qu + i] == data[p + i])
                    .count();
                if l > len {
                    (len, off) = (l, p - qu);
                    if l == max {
                        break;
                    }
                }
                q = prev[qu];
                tries += 1;
            }
        }
        if len >= 3 {
            literals(&mut toks, lit, p);
            let t = if off <= 256 {
                vec![0x80 | (len - 2) as u8, (off - 1) as u8]
            } else {
                vec![0xC0 | (len - 3) as u8, off as u8, (off >> 8) as u8]
            };
            toks.push((p + len, t));
            for i in p..p + len {
                insert(i, &mut head, &mut prev);
            }
            p += len;
            lit = p;
        } else {
            insert(p, &mut head, &mut prev);
            p += 1;
        }
    }
    literals(&mut toks, lit, n);
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a token list the way snapprg.asm does.
    fn unlz(toks: &[(usize, Vec<u8>)]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        for (end, t) in toks {
            match t[0] {
                0x00..=0x7F => out.extend(&t[1..]),
                0x80..=0xBF => {
                    let d = t[1] as usize + 1;
                    for _ in 0..(t[0] & 0x3F) as usize + 2 {
                        out.push(out[out.len() - d]);
                    }
                }
                _ => {
                    let d = u16::from_le_bytes([t[1], t[2]]) as usize;
                    for _ in 0..(t[0] & 0x3F) as usize + 3 {
                        out.push(out[out.len() - d]);
                    }
                }
            }
            assert_eq!(out.len(), *end);
        }
        out
    }

    #[test]
    fn lz_round_trips() {
        let mut x = 12345u32;
        let mut data: Vec<u8> = (0..40000)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                match i / 5000 {
                    0 => 0,
                    1 | 5 => (x >> 16) as u8,
                    2 => (i % 7) as u8,
                    _ => (x >> 29) as u8,
                }
            })
            .collect();
        data.extend_from_within(1000..9000);
        let toks = lz(&data);
        assert_eq!(unlz(&toks), data);
        assert!(toks.iter().all(|(_, t)| t[0] != 0xFF));
    }

    #[test]
    fn restore_part_relocates_by_high_bytes_only() {
        assert_eq!(RESTORE_1000.len(), RESTORE_2000.len());
        // Two pages with the CIA write lists, the fewer the easier free room.
        assert!(RESTORE_1000.len() + CIA_WRITES <= 2 * 256);
        for (a, b) in RESTORE_1000.iter().zip(RESTORE_2000) {
            assert!(a == b || b.wrapping_sub(*a) == 0x10);
        }
        // $1000 + 119 holds LDA abs (the stream pointer's instruction).
        assert_eq!(RESTORE_1000[P_RD - 1], 0xAD);
        assert_eq!(BOOT[0x0C], 0x4C, "JMP at $080D");
    }

    #[test]
    fn code_is_the_assembled_rom() {
        // Reset vector into the ROMH bank at $E000.
        let reset = u16::from_le_bytes([CODE[0x1FFC], CODE[0x1FFD]]);
        assert_eq!(reset, 0xE000);
    }
}
