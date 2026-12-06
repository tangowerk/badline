//! Windows timer resolution. Waits there round up to the system timer tick, 15.6 ms
//! unless a process asks for a finer one – the emulation thread's 2 ms pacing waits
//! then overslept whole frames at 50 Hz (tester report 2026-12-06: lock failed with
//! "VSyncs missed", audio underruns, judder in blend). Elsewhere a no-op.

/// Keeps the 1 ms timer resolution while it lives.
pub struct Fine;

#[cfg(windows)]
mod imp {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
        fn timeEndPeriod(period: u32) -> u32;
    }

    pub fn begin() {
        // SAFETY: plain winmm call without pointers; balanced in `end`.
        unsafe {
            timeBeginPeriod(1);
        }
    }

    pub fn end() {
        // SAFETY: as in `begin`.
        unsafe {
            timeEndPeriod(1);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn begin() {}
    pub fn end() {}
}

/// Ask for 1 ms timer resolution until the returned guard is dropped.
pub fn fine() -> Fine {
    imp::begin();
    Fine
}

impl Drop for Fine {
    fn drop(&mut self) {
        imp::end();
    }
}
