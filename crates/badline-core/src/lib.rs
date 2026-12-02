//! badline-core: cycle-exact C64 emulation core.
//!
//! Pure library: no I/O, no threads, deterministic. Every component is clocked per cycle.

pub mod c64;
pub mod cpu;
pub mod drive;
pub mod machine;
pub mod media;
pub mod state;
pub mod vdrive;

/// PAL C64 CPU clock in Hz (6569 VIC-II, 17.734475 MHz / 18).
pub const PAL_CPU_HZ: f64 = 985_248.611;
/// NTSC C64 CPU clock in Hz (6567R8, 14.31818 MHz / 14).
pub const NTSC_CPU_HZ: f64 = 1_022_727.143;
