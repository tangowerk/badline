//! Virtual drive ("vdrive"): a disk drive simulated at IEC byte level instead of a
//! 6502 running the DOS. It speaks the standard serial protocol (ATN commands, LISTEN /
//! TALK, EOI, turnaround) on the shared [`crate::drive::Iec`] bus, with a DOS on top
//! ([`dos`]) and a D64 image or a host directory as storage. Fast loaders do not work
//! on it (no drive CPU). Optional KERNAL traps make LOAD/SAVE instant
//! (`C64::check_vdrive_trap`).
//!
//! Protocol timing follows the documented serial bus (Commodore 64 Programmer's
//! Reference Guide / Butterfield's serial bus description) with 1541-like delays; the
//! C64 side is the stock KERNAL. Time unit: drive cycles (1 µs) on the IEC time base.

pub mod dos;
pub mod fs;
pub mod host;

use crate::drive::{IEC_ATN, IEC_CLK, IEC_DATA};
pub use dos::{Dos, Storage};

/// Listener: delay before signalling "ready for data" (µs).
const RX_READY_DELAY: u64 = 10;
/// Listener: the talker not pulling CLK within this time after "ready for data"
/// signals EOI (spec: 200 µs).
const EOI_TIMEOUT: u64 = 200;
/// Listener: EOI acknowledge pulse on DATA (spec: ≥ 60 µs).
const EOI_ACK: u64 = 60;
/// Listener: frame acknowledge after the 8th bit (spec: within 1 ms).
const RX_ACK_DELAY: u64 = 20;
/// Talker turnaround, measured on the true-drive 1541 (DOS idle): CLK pulled ~70 µs
/// after ATN is released (and not before the C64 released CLK), released ~140 µs later.
/// Shorter holds let C64 code that releases ATN/CLK early and only then polls for CLK
/// low miss the pulse (VICE vdrive/bustakeover).
const TURN_PULL: u64 = 70;
const TURNAROUND: u64 = 140;
/// Talker: after "ready for data", time until CLK is pulled (must stay below the
/// C64's 256 µs EOI timeout).
const TX_START: u64 = 40;
/// Talker: bit setup (CLK low) and data valid (CLK high) times. Each phase must outlast
/// the KERNAL's polling loop plus a bad-line stall (14 + 43 cycles in the bit loop; the
/// loop before the first bit also polls the EOI timer, ~35 cycles).
const TX_FIRST_SETUP: u64 = 100;
const TX_SETUP: u64 = 75;
const TX_VALID: u64 = 75;
/// Talker: waiting for the frame acknowledge (spec: 1 ms).
const TX_ACK_TIMEOUT: u64 = 1000;
/// Talker: pause between frames.
const TX_GAP: u64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Not addressed: all lines released.
    Idle,
    // -- listener --
    /// Holding DATA, waiting for the talker to pull CLK.
    RxClkLow,
    /// Holding DATA, waiting for the talker to release CLK ("ready to send").
    RxClkHigh,
    /// Releasing DATA at `at`.
    RxReadyAt(u64),
    /// DATA released ("ready for data") since `since`; waiting for CLK low (bit 0).
    RxReady(u64),
    /// EOI acknowledge: DATA pulled until `until`.
    RxEoiAck(u64),
    /// After the EOI acknowledge, DATA released, waiting for CLK low.
    RxEoiWait,
    /// Receiving bit `n` (CLK low, waiting for the rising edge).
    RxBitLow(u8),
    /// Bit `n` sampled (CLK high, waiting for the falling edge).
    RxBitHigh(u8),
    /// All 8 bits in; acknowledge at `at`.
    RxAck(u64),
    // -- talker --
    /// After ATN: waiting for the C64 to release CLK (it holds DATA), not before the
    /// given time.
    TxTurn(u64),
    /// CLK pulled; "ready to send" at `at`.
    TxReadyAt(u64),
    /// CLK released ("ready to send"); waiting for the listener to release DATA.
    TxReady,
    /// EOI: waiting for the listener's acknowledge (DATA low) …
    TxEoiLow,
    /// … and its end (DATA high).
    TxEoiHigh,
    /// Pull CLK at `at` to start the bits.
    TxStart(u64),
    /// Bit `n`: CLK low with the data set up until `at`.
    TxSetup(u8, u64),
    /// Bit `n`: CLK high (data valid) until `at`.
    TxValid(u8, u64),
    /// Frame done, waiting for the listener's DATA acknowledge until the deadline.
    TxAck(u64),
    /// Nothing to send: CLK released, passive until the next ATN.
    TxNoData,
}

/// A virtual drive on the IEC bus.
#[derive(Clone, Debug)]
pub struct VDrive {
    pub device: u8,
    pub dos: Dos,
    /// KERNAL LOAD/SAVE traps for this device.
    pub traps: bool,
    state: State,
    clk_out: bool,
    data_out: bool,
    /// ATN seen low by the protocol logic.
    atn: bool,
    listening: bool,
    talking: bool,
    talk_sa: u8,
    byte: u8,
    eoi: bool,
}

impl VDrive {
    pub fn new(device: u8) -> Self {
        let mut dos = Dos::default();
        dos.set_device(device);
        VDrive {
            device,
            dos,
            traps: true,
            state: State::Idle,
            clk_out: false,
            data_out: false,
            atn: false,
            listening: false,
            talking: false,
            talk_sa: 0,
            byte: 0,
            eoi: false,
        }
    }

    /// Protocol state for debugging.
    pub fn debug_state(&self) -> String {
        format!(
            "{:?} clk_out {} data_out {} atn {} listen {} talk {} sa {} eoi {}",
            self.state,
            self.clk_out,
            self.data_out,
            self.atn,
            self.listening,
            self.talking,
            self.talk_sa,
            self.eoi
        )
    }

    /// IEC reset line.
    pub fn reset(&mut self) {
        self.dos.reset();
        self.state = State::Idle;
        self.clk_out = false;
        self.data_out = false;
        self.atn = false;
        self.listening = false;
        self.talking = false;
    }

    /// Lines this device pulls low. A falling ATN is acknowledged at once (pull DATA),
    /// like the 1541's hardware XOR.
    #[inline]
    pub fn pulls(&self, atn_low: bool) -> u8 {
        let mut p = 0;
        if self.clk_out {
            p |= IEC_CLK;
        }
        if self.data_out || (atn_low && !self.atn) {
            p |= IEC_DATA;
        }
        p
    }

    /// True when a tick with these lines would do nothing (skippable).
    #[inline]
    pub fn quiet(&self, lines: u8) -> bool {
        lines & IEC_ATN == 0 && !self.atn && matches!(self.state, State::Idle | State::TxNoData)
    }

    /// One µs at time `now` with the bus lines `lines` (mask of lines low, incl. ours).
    pub fn tick(&mut self, now: u64, lines: u8) {
        let atn_low = lines & IEC_ATN != 0;
        let clk_low = lines & IEC_CLK != 0;
        let data_low = lines & IEC_DATA != 0;
        if atn_low && !self.atn {
            // Abort whatever runs, become a listener for the command bytes.
            self.atn = true;
            self.clk_out = false;
            self.data_out = true;
            self.state = State::RxClkLow;
            return;
        }
        if !atn_low && self.atn {
            self.atn = false;
            if self.talking {
                self.data_out = true;
                self.clk_out = false;
                self.state = State::TxTurn(now + TURN_PULL);
            } else if self.listening {
                self.data_out = true;
                self.state = State::RxClkLow;
            } else {
                self.release();
            }
            return;
        }
        match self.state {
            State::Idle | State::TxNoData => {}
            State::RxClkLow => {
                if clk_low {
                    self.state = State::RxClkHigh;
                }
            }
            State::RxClkHigh => {
                if !clk_low {
                    self.state = State::RxReadyAt(now + RX_READY_DELAY);
                }
            }
            State::RxReadyAt(at) => {
                if now >= at {
                    self.data_out = false;
                    self.eoi = false;
                    self.state = State::RxReady(now);
                }
            }
            State::RxReady(since) => {
                if clk_low {
                    self.byte = 0;
                    self.state = State::RxBitLow(0);
                } else if now - since >= EOI_TIMEOUT {
                    self.eoi = true;
                    self.data_out = true;
                    self.state = State::RxEoiAck(now + EOI_ACK);
                }
            }
            State::RxEoiAck(until) => {
                if now >= until {
                    self.data_out = false;
                    self.state = State::RxEoiWait;
                }
            }
            State::RxEoiWait => {
                if clk_low {
                    self.byte = 0;
                    self.state = State::RxBitLow(0);
                }
            }
            State::RxBitLow(n) => {
                if !clk_low {
                    if !data_low {
                        self.byte |= 1 << n;
                    }
                    self.state = State::RxBitHigh(n);
                }
            }
            State::RxBitHigh(n) => {
                if clk_low {
                    self.state = if n == 7 {
                        State::RxAck(now + RX_ACK_DELAY)
                    } else {
                        State::RxBitLow(n + 1)
                    };
                }
            }
            State::RxAck(at) => {
                if now >= at {
                    self.data_out = true;
                    self.received();
                }
            }
            State::TxTurn(at) => {
                if !clk_low && now >= at {
                    self.clk_out = true;
                    self.data_out = false;
                    self.state = State::TxReadyAt(now + TURNAROUND);
                }
            }
            State::TxReadyAt(at) => {
                if now >= at {
                    self.clk_out = false;
                    self.state = match self.dos.talk_peek(self.talk_sa) {
                        Some((b, last)) => {
                            self.byte = b;
                            self.eoi = last;
                            State::TxReady
                        }
                        None => State::TxNoData,
                    };
                }
            }
            State::TxReady => {
                if !data_low {
                    self.state = if self.eoi {
                        State::TxEoiLow
                    } else {
                        State::TxStart(now + TX_START)
                    };
                }
            }
            State::TxEoiLow => {
                if data_low {
                    self.state = State::TxEoiHigh;
                }
            }
            State::TxEoiHigh => {
                if !data_low {
                    self.state = State::TxStart(now + TX_START);
                }
            }
            State::TxStart(at) => {
                if now >= at {
                    self.clk_out = true;
                    self.data_out = self.byte & 1 == 0;
                    self.state = State::TxSetup(0, now + TX_FIRST_SETUP);
                }
            }
            State::TxSetup(n, at) => {
                if now >= at {
                    self.clk_out = false;
                    self.state = State::TxValid(n, now + TX_VALID);
                }
            }
            State::TxValid(n, at) => {
                if now >= at {
                    self.clk_out = true;
                    if n == 7 {
                        self.data_out = false;
                        self.state = State::TxAck(now + TX_ACK_TIMEOUT);
                    } else {
                        self.data_out = self.byte & (2 << n) == 0;
                        self.state = State::TxSetup(n + 1, now + TX_SETUP);
                    }
                }
            }
            State::TxAck(deadline) => {
                if data_low {
                    self.dos.talk_consume(self.talk_sa);
                    if self.eoi {
                        // Last byte: release the bus and stop talking.
                        self.talking = false;
                        self.release();
                    } else {
                        self.state = State::TxReadyAt(now + TX_GAP);
                    }
                } else if now >= deadline {
                    // Frame error: give up until the next ATN.
                    self.talking = false;
                    self.release();
                }
            }
        }
    }

    fn release(&mut self) {
        self.clk_out = false;
        self.data_out = false;
        self.state = State::Idle;
    }

    /// A byte arrived (DATA already pulled as frame acknowledge).
    fn received(&mut self) {
        let b = self.byte;
        self.state = State::RxClkLow;
        if self.atn {
            self.command(b);
        } else if self.listening {
            self.dos.listen_byte(b, self.eoi);
        }
    }

    /// A command byte under ATN.
    fn command(&mut self, b: u8) {
        let dev = self.device & 0x1F;
        match b {
            0x3F => {
                if self.listening {
                    self.dos.unlisten();
                }
                self.listening = false;
            }
            0x5F => self.talking = false,
            0x20..=0x3E => {
                if self.listening && b & 0x1F != dev {
                    self.dos.unlisten();
                }
                self.listening = b & 0x1F == dev;
                if self.listening {
                    self.talking = false;
                }
            }
            0x40..=0x5E => {
                self.talking = b & 0x1F == dev;
                if self.talking {
                    if self.listening {
                        self.dos.unlisten();
                    }
                    self.listening = false;
                }
            }
            0x60..=0x6F | 0xE0..=0xFF => {
                if self.listening {
                    self.dos.listen_secondary(b);
                } else if self.talking {
                    self.talk_sa = b & 0x0F;
                }
            }
            _ => {}
        }
    }
}

impl crate::state::Field for State {
    fn field(&mut self, s: &mut crate::state::Snap) {
        use State::*;
        // Every variant as (tag, byte payload, cycle payload).
        let (tag, mut b, mut t) = match *self {
            Idle => (0, 0u8, 0u64),
            RxClkLow => (1, 0, 0),
            RxClkHigh => (2, 0, 0),
            RxReadyAt(t) => (3, 0, t),
            RxReady(t) => (4, 0, t),
            RxEoiAck(t) => (5, 0, t),
            RxEoiWait => (6, 0, 0),
            RxBitLow(b) => (7, b, 0),
            RxBitHigh(b) => (8, b, 0),
            RxAck(t) => (9, 0, t),
            TxTurn(t) => (10, 0, t),
            TxReadyAt(t) => (11, 0, t),
            TxReady => (12, 0, 0),
            TxEoiLow => (13, 0, 0),
            TxEoiHigh => (14, 0, 0),
            TxStart(t) => (15, 0, t),
            TxSetup(b, t) => (16, b, t),
            TxValid(b, t) => (17, b, t),
            TxAck(t) => (18, 0, t),
            TxNoData => (19, 0, 0),
        };
        let tag = s.tag(tag, 20);
        b.field(s);
        t.field(s);
        *self = match tag {
            0 => Idle,
            1 => RxClkLow,
            2 => RxClkHigh,
            3 => RxReadyAt(t),
            4 => RxReady(t),
            5 => RxEoiAck(t),
            6 => RxEoiWait,
            7 => RxBitLow(b),
            8 => RxBitHigh(b),
            9 => RxAck(t),
            10 => TxTurn(t),
            11 => TxReadyAt(t),
            12 => TxReady,
            13 => TxEoiLow,
            14 => TxEoiHigh,
            15 => TxStart(t),
            16 => TxSetup(b, t),
            17 => TxValid(b, t),
            18 => TxAck(t),
            _ => TxNoData,
        };
    }
}

crate::fields!(VDrive {
    device,
    dos,
    traps,
    state,
    clk_out,
    data_out,
    atn,
    listening,
    talking,
    talk_sa,
    byte,
    eoi,
});

impl crate::state::Blank for VDrive {
    fn blank() -> Self {
        VDrive::new(8)
    }
}
