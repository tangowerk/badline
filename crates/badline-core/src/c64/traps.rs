//! Virtual drives on the C64: attach/detach and the KERNAL LOAD/SAVE traps.
//!
//! The traps sit inside the stock KERNAL (901227-03) after the "SEARCHING FOR" /
//! "SAVING" messages: LOAD at $F4C4 (before LISTEN/OPEN), SAVE at $F60B. They do the
//! whole transfer at once through the vdrive's DOS and continue in the KERNAL's own
//! exit paths, so messages, status ($90) and end address ($AE/$AF) look as usual.
//! They only fire when the KERNAL ROM is mapped in, its bytes at the trap address are
//! stock, and the device in $BA is a vdrive with traps enabled.

use super::C64;
use crate::cpu::Bus;
use crate::drive;
use crate::vdrive::VDrive;
use crate::vdrive::host::HostChange;

const LOAD_TRAP: u16 = 0xF4C4;
const LOAD_TRAP_BYTES: [u8; 5] = [0xA9, 0x60, 0x85, 0xB9, 0x20];
const SAVE_TRAP: u16 = 0xF60B;
const SAVE_TRAP_BYTES: [u8; 5] = [0xA5, 0xBA, 0x20, 0x0C, 0xED];
/// "LOADING"/"VERIFYING" message routine; returns to $F5A9 (CLC, LDX $AE, LDY $AF, RTS).
const LOAD_MESSAGE: u16 = 0xF5D2;
const LOAD_EXIT_MINUS_1: u16 = 0xF5A8;
/// I/O error #4 (FILE NOT FOUND).
const FILE_NOT_FOUND: u16 = 0xF704;
/// SAVE exit: CLC, RTS.
const SAVE_EXIT: u16 = 0xF657;

impl C64 {
    /// Attach a virtual drive as `device` (8 or 9), replacing a true drive there, or
    /// remove it (`None`).
    pub fn set_vdrive(&mut self, device: u8, vdrive: Option<VDrive>) {
        let c64 = self.bus.c64_iec_pulls();
        let t = self.cpu.cycles * drive::C64_CYCLE_UNITS;
        self.bus.iec.set_vdrive(device, vdrive, t, c64);
        self.trap_check = self.bus.iec.vdrives.iter().any(Option::is_some);
    }

    pub fn vdrive(&self, device: u8) -> Option<&VDrive> {
        self.bus.iec.vdrives[(device.clamp(8, 9) - 8) as usize].as_deref()
    }

    /// The virtual drive (caught up to now) for inspection or changes.
    pub fn vdrive_mut(&mut self, device: u8) -> Option<&mut VDrive> {
        self.sync_drives();
        self.bus.iec.vdrives[(device.clamp(8, 9) - 8) as usize].as_deref_mut()
    }

    /// Changes to a host directory on `device` the host has not applied yet.
    pub fn take_host_changes(&mut self, device: u8) -> Vec<HostChange> {
        match self.vdrive_mut(device).map(|v| &mut v.dos.storage) {
            Some(crate::vdrive::Storage::Host(h)) => std::mem::take(&mut h.changes),
            _ => Vec::new(),
        }
    }

    fn bytes_at(&self, addr: u16, n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| self.bus.peek(addr.wrapping_add(i as u16)))
            .collect()
    }

    /// At an instruction boundary: run a LOAD/SAVE trap if the CPU is at one.
    #[inline(never)]
    pub(super) fn check_vdrive_trap(&mut self) {
        let pc = self.cpu.pc;
        if pc != LOAD_TRAP && pc != SAVE_TRAP {
            return;
        }
        let stock = if pc == LOAD_TRAP {
            LOAD_TRAP_BYTES
        } else {
            SAVE_TRAP_BYTES
        };
        if self.bytes_at(pc, 5) != stock {
            return;
        }
        let device = self.bus.ram[0xBA];
        if !(8..=9).contains(&device) || !self.vdrive(device).is_some_and(|v| v.traps) {
            return;
        }
        self.sync_drives();
        let name_ptr = u16::from_le_bytes([self.bus.ram[0xBB], self.bus.ram[0xBC]]);
        let name = self.bytes_at(name_ptr, self.bus.ram[0xB7] as usize);
        if pc == LOAD_TRAP {
            self.trap_load(device, &name);
        } else {
            self.trap_save(device, &name);
        }
    }

    fn trap_load(&mut self, device: u8, name: &[u8]) {
        let verify = self.bus.ram[0x93] != 0;
        let sa = self.bus.ram[0xB9];
        let v = self.bus.iec.vdrives[(device - 8) as usize]
            .as_deref_mut()
            .unwrap();
        let data = match v.dos.load(name) {
            Ok(d) if d.len() >= 2 => d,
            _ => {
                self.bus.ram[0x90] |= 0x02;
                self.cpu.set_pc(FILE_NOT_FOUND);
                return;
            }
        };
        let mut addr = if sa == 0 {
            u16::from_le_bytes([self.bus.ram[0xC3], self.bus.ram[0xC4]])
        } else {
            u16::from_le_bytes([data[0], data[1]])
        };
        let mut status = 0x40;
        for &b in &data[2..] {
            if verify {
                if self.bus.peek(addr) != b {
                    status |= 0x10;
                }
            } else {
                self.bus.write(addr, b);
            }
            addr = addr.wrapping_add(1);
        }
        self.bus.ram[0x90] |= status;
        let [lo, hi] = addr.to_le_bytes();
        self.bus.ram[0xAE] = lo;
        self.bus.ram[0xAF] = hi;
        let [rlo, rhi] = LOAD_EXIT_MINUS_1.to_le_bytes();
        self.push(rhi);
        self.push(rlo);
        self.cpu.set_pc(LOAD_MESSAGE);
    }

    fn trap_save(&mut self, device: u8, name: &[u8]) {
        let start = u16::from_le_bytes([self.bus.ram[0xC1], self.bus.ram[0xC2]]);
        let end = u16::from_le_bytes([self.bus.ram[0xAE], self.bus.ram[0xAF]]);
        let mut data = start.to_le_bytes().to_vec();
        let mut a = start;
        while a != end {
            data.push(self.bus.peek(a));
            a = a.wrapping_add(1);
        }
        let v = self.bus.iec.vdrives[(device - 8) as usize]
            .as_deref_mut()
            .unwrap();
        // Errors end up in the drive's status channel, as with a real drive.
        let _ = v.dos.save(name, &data);
        self.cpu.set_pc(SAVE_EXIT);
    }

    fn push(&mut self, b: u8) {
        self.bus.ram[0x100 + self.cpu.s as usize] = b;
        self.cpu.s = self.cpu.s.wrapping_sub(1);
    }
}
