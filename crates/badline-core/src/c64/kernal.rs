//! Helpers that rely on the stock KERNAL/BASIC (901227-03 / 901226-01) RAM layout:
//! screen text, keyboard buffer injection, PRG loading. Used by headless runners and
//! tests. `type_text_buffered` bypasses the keyboard matrix; `type_text` goes through it.

use super::C64;
use super::input::{Typer, keys_for_char, keys_for_paste};

/// Keyboard buffer ($0277) and its fill count.
const KEYD: u16 = 0x0277;
const NDX: u16 = 0x00C6;
/// Maximum keyboard buffer size (XMAX at $0289, default 10).
const XMAX: u16 = 0x0289;

/// Convert ASCII text to PETSCII as typed on an unshifted keyboard.
/// Lowercase letters become (unshifted) uppercase; `\n` becomes RETURN.
pub fn ascii_to_petscii(text: &str) -> Vec<u8> {
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\r' => Some(0x0D),
            'a'..='z' => Some(c as u8 - 0x20),
            ' '..='Z' => Some(c as u8),
            '[' => Some(0x5B),
            ']' => Some(0x5D),
            '£' => Some(0x5C),
            _ => None,
        })
        .collect()
}

/// Screen code to a printable ASCII approximation (reverse video ignored).
pub fn screen_code_to_ascii(code: u8) -> char {
    match code & 0x7F {
        0x00 => '@',
        c @ 0x01..=0x1A => (b'A' + c - 1) as char,
        0x1B => '[',
        0x1C => '£',
        0x1D => ']',
        0x1E => '^',
        0x1F => '<',
        c @ 0x20..=0x3F => c as char,
        _ => '#',
    }
}

impl C64 {
    /// Address of the text screen (VIC bank + $D018 video matrix base).
    pub fn screen_address(&self) -> u16 {
        let vm = ((self.bus.vic.regs[0x18] >> 4) as u16) << 10;
        self.bus.vic_bank() | vm
    }

    /// The 40×25 text screen as lines of ASCII (trailing spaces trimmed).
    pub fn screen_text(&self) -> Vec<String> {
        let base = self.screen_address() as usize;
        (0..25)
            .map(|row| {
                let line: String = (0..40)
                    .map(|col| screen_code_to_ascii(self.bus.ram[(base + row * 40 + col) & 0xFFFF]))
                    .collect();
                line.trim_end().to_string()
            })
            .collect()
    }

    /// True if the screen contains `needle` on some line.
    pub fn screen_contains(&self, needle: &str) -> bool {
        self.screen_text().iter().any(|l| l.contains(needle))
    }

    /// Append PETSCII bytes to the KERNAL keyboard buffer while there is room.
    /// Returns how many bytes were queued.
    pub fn queue_keys(&mut self, petscii: &[u8]) -> usize {
        let max = (self.bus.ram[XMAX as usize] as usize).clamp(1, 10);
        let mut n = self.bus.ram[NDX as usize] as usize;
        let mut queued = 0;
        for &b in petscii {
            if n >= max {
                break;
            }
            self.bus.ram[KEYD as usize + n] = b;
            n += 1;
            queued += 1;
        }
        self.bus.ram[NDX as usize] = n as u8;
        queued
    }

    /// Queue text for typing through the keyboard matrix (see [`Typer`]); characters
    /// without a key are skipped. Returns the number of characters queued.
    pub fn type_keys(&mut self, text: &str) -> usize {
        let chords: Vec<_> = text.chars().filter_map(keys_for_char).collect();
        let n = chords.len();
        match &mut self.typer {
            Some(t) => t.extend(chords),
            None => self.typer = Some(Typer::new(chords)),
        }
        n
    }

    /// Queue pasted host text for typing through the matrix: CR LF and lone CR become
    /// one RETURN, letter case follows the character set the VIC shows (see
    /// [`keys_for_paste`]), characters without a key are skipped. Returns the number
    /// of keys queued.
    pub fn paste_text(&mut self, text: &str) -> usize {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        // $D018 bit 1 selects the lower/upper case half of the character ROM.
        let lower = self.bus.vic.regs[0x18] & 2 != 0;
        let chords: Vec<_> = text
            .chars()
            .filter_map(|c| keys_for_paste(c, lower))
            .collect();
        let n = chords.len();
        match &mut self.typer {
            Some(t) => t.extend(chords),
            None => self.typer = Some(Typer::new(chords)),
        }
        n
    }

    /// Type text through the keyboard matrix and run until all keys were released.
    /// Returns false if `max_cycles` pass first.
    pub fn type_text(&mut self, text: &str, max_cycles: u64) -> bool {
        self.type_keys(text);
        let start = self.cpu.cycles;
        while self.typer.is_some() {
            if self.cpu.cycles - start > max_cycles {
                return false;
            }
            self.run_cycles(10_000);
        }
        true
    }

    /// Type text by feeding the KERNAL keyboard buffer, running the machine while it
    /// drains. Fast; bypasses the matrix. Returns false if `max_cycles` pass first.
    pub fn type_text_buffered(&mut self, text: &str, max_cycles: u64) -> bool {
        let keys = ascii_to_petscii(text);
        let mut pos = 0;
        let start = self.cpu.cycles;
        while pos < keys.len() {
            pos += self.queue_keys(&keys[pos..]);
            self.run_cycles(20_000);
            if self.cpu.cycles - start > max_cycles {
                return false;
            }
        }
        // Let the last chunk be consumed.
        while self.bus.ram[NDX as usize] != 0 {
            self.run_cycles(20_000);
            if self.cpu.cycles - start > max_cycles {
                return false;
            }
        }
        true
    }

    /// Run until the screen shows `READY.` (BASIC idle) or `max_cycles` pass.
    pub fn run_until_ready(&mut self, max_cycles: u64) -> bool {
        let start = self.cpu.cycles;
        while self.cpu.cycles - start < max_cycles {
            self.run_cycles(20_000);
            if self.screen_contains("READY.") {
                return true;
            }
        }
        false
    }

    /// Type `LOAD"*",<device>,1`, wait for the load to finish (a `READY.` below the
    /// LOAD line) and type `RUN`, or return once a self-starting boot file has taken
    /// over (CPU in RAM for a second). Returns the KERNAL status line on failure.
    pub fn autoload(&mut self, device: u8, max_cycles: u64) -> Result<(), String> {
        self.autoload_file(device, "*", max_cycles)
    }

    /// Like [`C64::autoload`], but loads the file `name` (ASCII, typed as is).
    pub fn autoload_file(&mut self, device: u8, name: &str, max_cycles: u64) -> Result<(), String> {
        let cmd = format!("LOAD\"{name}\",{device},1");
        if !self.type_text_buffered(&format!("{cmd}\n"), 2_000_000) {
            return Err("keyboard buffer not consumed (LOAD)".into());
        }
        let start = self.cpu.cycles;
        let mut in_ram = 0;
        loop {
            let screen = self.screen_text();
            if let Some(i) = screen.iter().rposition(|l| l.starts_with(&cmd)) {
                let after = &screen[i + 1..];
                if after.iter().any(|l| l.starts_with("READY.")) {
                    if let Some(err) = after.iter().find(|l| l.starts_with('?')) {
                        return Err(err.trim().to_string());
                    }
                    break;
                }
            }
            // A boot file that starts itself during the load (loaded over the stack
            // or a vector) and runs its own loader never returns to READY: once the
            // CPU has run from RAM for a second, the program has taken over.
            let pc = self.cpu.pc;
            if pc < 0xA000 || (0xC000..0xD000).contains(&pc) {
                in_ram += 1;
                if in_ram >= 10 {
                    return Ok(());
                }
            } else {
                in_ram = 0;
            }
            if self.cpu.cycles - start > max_cycles {
                return Err("load did not finish".into());
            }
            self.run_cycles(100_000);
        }
        // A program that starts itself (loaded over vectors or the stack) never reads
        // the RUN: that is fine, it runs.
        self.type_text_buffered("RUN\n", 2_000_000);
        Ok(())
    }

    /// Load from the datasette: type `LOAD`, press PLAY at the prompt, then either
    /// wait for `READY.` and type `RUN` (plain KERNAL tapes) or return once the CPU
    /// runs from RAM for a second (a turbo loader or the program took over).
    pub fn autoload_tape(&mut self, max_cycles: u64) -> Result<(), String> {
        if !self.bus.tape.inserted() {
            return Err("no tape inserted".into());
        }
        if !self.type_text_buffered("LOAD\n", 2_000_000) {
            return Err("keyboard buffer not consumed (LOAD)".into());
        }
        let start = self.cpu.cycles;
        let mut pressed = false;
        let mut in_ram = 0;
        loop {
            if self.cpu.cycles - start > max_cycles {
                return Err("tape load did not finish".into());
            }
            self.run_cycles(100_000);
            let screen = self.screen_text();
            if !pressed {
                if screen.iter().any(|l| l.starts_with("PRESS PLAY ON TAPE")) {
                    self.tape_press(super::datasette::Button::Play);
                    pressed = true;
                }
                continue;
            }
            if let Some(i) = screen.iter().rposition(|l| l.trim_end() == "LOAD") {
                let after = &screen[i + 1..];
                if after.iter().any(|l| l.starts_with("READY.")) {
                    if let Some(err) = after.iter().find(|l| l.starts_with('?')) {
                        return Err(err.trim().to_string());
                    }
                    self.type_text_buffered("RUN\n", 2_000_000);
                    return Ok(());
                }
            }
            let pc = self.cpu.pc;
            if pc < 0xA000 || (0xC000..0xD000).contains(&pc) {
                in_ram += 1;
                if in_ram >= 10 {
                    return Ok(());
                }
            } else {
                in_ram = 0;
            }
        }
    }

    /// Load a PRG image (2-byte load address + data) into RAM like `LOAD"…",8,1`.
    /// For BASIC programs at $0801 the BASIC end pointers are set so `RUN` works.
    /// Returns (load address, end address exclusive).
    pub fn load_prg(&mut self, prg: &[u8]) -> Result<(u16, u16), String> {
        if prg.len() < 2 {
            return Err("PRG too short".into());
        }
        let start = u16::from_le_bytes([prg[0], prg[1]]);
        let body = &prg[2..];
        if start as usize + body.len() > 0x10000 {
            return Err("PRG does not fit into memory".into());
        }
        self.bus.ram[start as usize..start as usize + body.len()].copy_from_slice(body);
        let end = start.wrapping_add(body.len() as u16);
        let [lo, hi] = end.to_le_bytes();
        // KERNAL load end address ($AE/$AF), BASIC VARTAB/ARYTAB/STREND.
        for zp in [0xAE, 0x2D, 0x2F, 0x31] {
            self.bus.ram[zp] = lo;
            self.bus.ram[zp + 1] = hi;
        }
        Ok((start, end))
    }
}
