//! Presentation feedback (M13 S2b): when did a presented image really reach the
//! screen? On Wayland through `wp_presentation` on an own event queue of winit's
//! connection; elsewhere not available (yet) – the sync then stays with the swapchain
//! acquire times.

use egui_winit::winit::window::Window;

/// One presented image as the compositor reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feedback {
    /// Shown at `t` (seconds on the GUI's clock, `Shared::now`).
    Presented {
        /// Present number given to [`PresentFeedback::before_present`].
        seq: u64,
        t: f64,
        /// Refresh period the compositor predicts for the output (s); `None` for
        /// VRR outputs or when unknown (the protocol sends 0 then).
        refresh: Option<f64>,
        /// The flip happened on a VSync (not torn/immediate).
        vsync: bool,
        /// Timestamp from the display hardware clock (else a compositor estimate).
        hw_clock: bool,
        /// Completion signalled by the hardware (else estimated).
        hw_completion: bool,
        /// Scanned out directly from our buffer.
        zero_copy: bool,
    },
    /// Never shown (replaced by a newer image before the flip).
    Discarded { seq: u64 },
}

#[cfg(target_os = "linux")]
pub use wayland::PresentFeedback;

#[cfg(not(target_os = "linux"))]
pub struct PresentFeedback;

#[cfg(not(target_os = "linux"))]
impl PresentFeedback {
    pub fn new(_window: &Window, _now: impl Fn() -> f64 + Send + 'static) -> Option<Self> {
        None
    }
    pub fn before_present(&mut self, _seq: u64) {}
    pub fn poll(&mut self) -> Vec<Feedback> {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
mod wayland {
    use egui_winit::winit;
    use rustix::time::{ClockId, DynamicClockId};
    use wayland_backend::client::{Backend, ObjectId};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
    use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
    use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
        self, Kind as FbKind, WpPresentationFeedback,
    };
    use winit::raw_window_handle::{
        HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
    };

    use super::{Feedback, Window};

    #[derive(Default)]
    struct State {
        presentation: Option<WpPresentation>,
        /// Clock of the timestamps (`clock_id` event), usually CLOCK_MONOTONIC.
        clock: Option<u32>,
        got: Vec<Feedback>,
        /// Converts a timestamp in the presentation clock to `Shared::now` seconds.
        offset: Option<f64>,
    }

    /// `wp_presentation` feedback for the window's surface.
    pub struct PresentFeedback {
        conn: Connection,
        queue: EventQueue<State>,
        qh: QueueHandle<State>,
        surface: WlSurface,
        state: State,
        now: Box<dyn Fn() -> f64 + Send>,
    }

    impl PresentFeedback {
        /// `None` unless the window is a Wayland surface and the compositor offers
        /// `wp_presentation`. `now` = the GUI clock the timestamps are mapped to.
        pub fn new(window: &Window, now: impl Fn() -> f64 + Send + 'static) -> Option<Self> {
            let RawDisplayHandle::Wayland(d) = window.display_handle().ok()?.as_raw() else {
                return None;
            };
            let RawWindowHandle::Wayland(w) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            // SAFETY: the display and surface pointers come from winit and outlive
            // the window; `Renderer` (which owns this) drops before the window.
            let (conn, surface) = unsafe {
                let backend = Backend::from_foreign_display(d.display.as_ptr().cast());
                let conn = Connection::from_backend(backend);
                let id =
                    ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr().cast()).ok()?;
                let surface = WlSurface::from_id(&conn, id).ok()?;
                (conn, surface)
            };
            let mut queue = conn.new_event_queue();
            let qh = queue.handle();
            let _registry = conn.display().get_registry(&qh, ());
            let mut state = State::default();
            queue.roundtrip(&mut state).ok()?;
            // The clock_id event follows the bind.
            queue.roundtrip(&mut state).ok()?;
            state.presentation.as_ref()?;
            Some(PresentFeedback {
                conn,
                queue,
                qh,
                surface,
                state,
                now: Box::new(now),
            })
        }

        /// Ask for feedback on the next commit of the surface – call right before
        /// `Queue::present` (on the same thread, so the request precedes the
        /// commit on the wire). `seq` comes back with the feedback.
        pub fn before_present(&mut self, seq: u64) {
            if let Some(p) = &self.state.presentation {
                p.feedback(&self.surface, &self.qh, seq);
                let _ = self.conn.flush();
            }
        }

        /// Feedback that arrived since the last call (non-blocking).
        pub fn poll(&mut self) -> Vec<Feedback> {
            if let Some(clock) = self.state.clock {
                self.state.offset = clock_offset(clock, &self.now);
            }
            // No socket read of our own: `wl_display_read_events` waits for every
            // thread that prepared a read – winit's loop on this very thread, which
            // deadlocked. winit and the Vulkan WSI read the socket all the time;
            // their reads sort our events into our queue.
            let _ = self.queue.dispatch_pending(&mut self.state);
            std::mem::take(&mut self.state.got)
        }
    }

    /// `Shared::now` − presentation clock, sampled back to back.
    fn clock_offset(clock: u32, now: &dyn Fn() -> f64) -> Option<f64> {
        let id = match clock {
            1 => DynamicClockId::Known(ClockId::Monotonic),
            4 => DynamicClockId::Known(ClockId::MonotonicRaw),
            7 => DynamicClockId::Known(ClockId::Boottime),
            _ => return None,
        };
        let ts = rustix::time::clock_gettime_dynamic(id).ok()?;
        let ours = now();
        Some(ours - (ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9))
    }

    impl Dispatch<WlRegistry, ()> for State {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
                && interface == WpPresentation::interface().name
                && state.presentation.is_none()
            {
                state.presentation = Some(registry.bind(name, 1, qh, ()));
            }
        }
    }

    impl Dispatch<WpPresentation, ()> for State {
        fn event(
            state: &mut Self,
            _: &WpPresentation,
            event: wp_presentation::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wp_presentation::Event::ClockId { clk_id } = event {
                state.clock = Some(clk_id);
            }
        }
    }

    impl Dispatch<WpPresentationFeedback, u64> for State {
        fn event(
            state: &mut Self,
            _: &WpPresentationFeedback,
            event: wp_presentation_feedback::Event,
            &seq: &u64,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wp_presentation_feedback::Event::Presented {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    refresh,
                    flags,
                    ..
                } => {
                    let Some(off) = state.offset else {
                        return;
                    };
                    let secs = ((tv_sec_hi as u64) << 32 | tv_sec_lo as u64) as f64;
                    let flags = match flags {
                        WEnum::Value(f) => f,
                        WEnum::Unknown(b) => FbKind::from_bits_truncate(b),
                    };
                    state.got.push(Feedback::Presented {
                        seq,
                        t: secs + tv_nsec as f64 * 1e-9 + off,
                        refresh: (refresh != 0).then_some(refresh as f64 * 1e-9),
                        vsync: flags.contains(FbKind::Vsync),
                        hw_clock: flags.contains(FbKind::HwClock),
                        hw_completion: flags.contains(FbKind::HwCompletion),
                        zero_copy: flags.contains(FbKind::ZeroCopy),
                    });
                }
                wp_presentation_feedback::Event::Discarded => {
                    state.got.push(Feedback::Discarded { seq });
                }
                _ => {}
            }
        }
    }
}

/// The presentation log: a record waits for its feedback (at most
/// [`FEEDBACK_WAIT`]), then goes in present order to the file
/// (`BADLINE_PRESENT_LOG=<file>`, M13 S2c) and/or into memory while a capture runs
/// (display setup assistant, M13 S3b).
pub struct PresentLog {
    out: Option<std::io::BufWriter<std::fs::File>>,
    capture: Option<Vec<crate::timing::presentlog::Record>>,
    pending: std::collections::VecDeque<crate::timing::presentlog::Record>,
    /// Feedback is expected (else records are written at once as `Unknown`).
    pub feedback: bool,
}

/// Records whose feedback did not come within this long are written without (s).
const FEEDBACK_WAIT: f64 = 0.5;

impl PresentLog {
    /// A log that writes to `BADLINE_PRESENT_LOG` if set (else only captures).
    pub fn from_env() -> PresentLog {
        use std::io::Write;
        let out = std::env::var_os("BADLINE_PRESENT_LOG").and_then(|path| {
            match std::fs::File::create(&path) {
                Ok(f) => {
                    let mut out = std::io::BufWriter::new(f);
                    let _ = writeln!(out, "{}", crate::timing::presentlog::HEADER);
                    Some(out)
                }
                Err(e) => {
                    eprintln!("present log {}: {e}", path.to_string_lossy());
                    None
                }
            }
        });
        PresentLog {
            out,
            capture: None,
            pending: Default::default(),
            feedback: false,
        }
    }

    /// A log without a file (captures only).
    pub fn memory() -> PresentLog {
        PresentLog {
            out: None,
            capture: None,
            pending: Default::default(),
            feedback: false,
        }
    }

    /// Records are wanted (file or capture).
    pub fn active(&self) -> bool {
        self.out.is_some() || self.capture.is_some()
    }

    /// Start collecting records in memory (drops an earlier capture).
    pub fn start_capture(&mut self) {
        self.capture = Some(Vec::new());
    }

    /// Records collected so far (the capture goes on).
    pub fn captured(&self) -> &[crate::timing::presentlog::Record] {
        self.capture.as_deref().unwrap_or(&[])
    }

    /// End the capture and return its records.
    pub fn take_capture(&mut self) -> Vec<crate::timing::presentlog::Record> {
        self.capture.take().unwrap_or_default()
    }

    /// Attach feedback to its record.
    pub fn feedback(&mut self, fb: &Feedback) {
        use crate::timing::presentlog::Flip;
        let (seq, flip) = match *fb {
            Feedback::Presented {
                seq,
                t,
                vsync,
                hw_clock,
                ..
            } => (
                seq,
                Flip::Shown {
                    t,
                    vsync,
                    hw: hw_clock,
                },
            ),
            Feedback::Discarded { seq } => (seq, Flip::Discarded),
        };
        if let Some(r) = self.pending.iter_mut().find(|r| r.seq == seq) {
            r.flip = flip;
        }
    }

    /// A new present; writes every record that is complete or waited long enough.
    pub fn push(&mut self, rec: crate::timing::presentlog::Record, now: f64) {
        use crate::timing::presentlog::Flip;
        use std::io::Write;
        self.pending.push_back(rec);
        while let Some(r) = self.pending.front() {
            if self.feedback && r.flip == Flip::Unknown && now - r.acquire < FEEDBACK_WAIT {
                break;
            }
            let r = self.pending.pop_front().unwrap();
            if let Some(out) = &mut self.out {
                let _ = writeln!(out, "{}", r.line());
            }
            if let Some(c) = &mut self.capture {
                c.push(r);
            }
        }
    }

    pub fn flush(&mut self) {
        use std::io::Write;
        if let Some(out) = &mut self.out {
            let _ = out.flush();
        }
    }
}
