//! Desktop frontend (feature `gui`): winit window, wgpu presentation, cpal audio.
//!
//! Threads: the emulation thread ([`emu`]) runs the C64 at PAL speed and publishes
//! frames; the main thread runs the winit event loop, renders per VSync and forwards
//! input. 50 Hz frames on other refresh rates are blended by time ([`pacing`]).

pub mod emu;
pub mod keymap;
pub mod pacing;
pub mod sound;
pub mod video;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use egui_winit::winit;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::roms;
use crate::screenshot::Crop;
use emu::{Cmd, Shared};

/// Display time behind the newest frame: one PAL frame, so there is a newer frame to
/// blend towards.
const BLEND_DELAY: Duration = Duration::from_micros(19_950);

pub struct Options {
    pub file: Option<PathBuf>,
    pub roms: Option<PathBuf>,
    pub crop: Crop,
    pub blend: bool,
    pub integer_scale: bool,
}

/// Open the window and run until it is closed.
pub fn run(opts: Options) -> Result<(), String> {
    let dir = roms::resolve_dir(opts.roms.as_deref());
    let c64_roms = roms::load(&dir).map_err(|e| {
        format!(
            "{e}\nROMs not found in {} – `badline roms fetch` downloads them",
            dir.display()
        )
    })?;
    let dos = roms::load_dos(&dir, roms::DriveModel::Ii).ok();
    if dos.is_none() {
        eprintln!(
            "no 1541 DOS ROM in {} – running without a drive",
            dir.display()
        );
    }
    let shared = Arc::new(Shared::new());
    let (tx, emu) = emu::spawn(c64_roms, dos, Arc::clone(&shared), opts.file.clone());
    let event_loop = EventLoop::new().map_err(|e| e.to_string())?;
    let mut app = App {
        opts,
        shared,
        tx: tx.clone(),
        renderer: None,
        held: Vec::new(),
        mods: ModifiersState::empty(),
        warp: false,
        presents: 0,
        stat_t: Instant::now(),
        error: None,
    };
    let result = event_loop.run_app(&mut app).map_err(|e| e.to_string());
    let _ = tx.send(Cmd::Quit);
    let _ = emu.join();
    result?;
    app.error.map_or(Ok(()), Err)
}

struct App {
    opts: Options,
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    renderer: Option<video::Renderer>,
    /// PC keys currently held (mapped to the C64 matrix on every change).
    held: Vec<KeyCode>,
    mods: ModifiersState,
    warp: bool,
    presents: u32,
    stat_t: Instant,
    error: Option<String>,
}

impl App {
    fn send_keys(&self) {
        let (matrix, restore) = keymap::matrix_for(self.held.iter().copied());
        let _ = self.tx.send(Cmd::Keys(matrix, restore));
    }

    /// Hotkeys (F9-F12 are never passed to the C64).
    fn hotkey(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::F10 => {
                self.warp = !self.warp;
                let _ = self.tx.send(Cmd::Warp(self.warp));
            }
            KeyCode::F11 => {
                if let Some(r) = &self.renderer {
                    let full = r.window.fullscreen().is_none();
                    r.window
                        .set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
                }
            }
            KeyCode::F12 if self.mods.control_key() => {
                let _ = self.tx.send(if self.mods.shift_key() {
                    Cmd::HardReset
                } else {
                    Cmd::Reset
                });
            }
            KeyCode::F9 | KeyCode::F12 => {} // port swap / overlay: P2a S2
            _ => return false,
        }
        true
    }

    fn key(&mut self, ev: &KeyEvent) {
        let PhysicalKey::Code(code) = ev.physical_key else {
            return;
        };
        let down = ev.state == ElementState::Pressed;
        if matches!(
            code,
            KeyCode::F9 | KeyCode::F10 | KeyCode::F11 | KeyCode::F12
        ) {
            if down && !ev.repeat {
                self.hotkey(code);
            }
            return;
        }
        // The C64 KERNAL repeats keys itself: ignore host auto-repeat.
        if ev.repeat {
            return;
        }
        let before = self.held.len();
        self.held.retain(|&c| c != code);
        if down {
            self.held.push(code);
        }
        if down || self.held.len() != before {
            self.send_keys();
        }
    }

    fn redraw(&mut self) {
        let Some(r) = &mut self.renderer else {
            return;
        };
        let frames: Vec<Arc<emu::Frame>> =
            self.shared.frames.lock().unwrap().iter().cloned().collect();
        if frames.is_empty() {
            return;
        }
        let warp = self.shared.warp.load(Ordering::Relaxed);
        let (a, b, w) = if self.opts.blend && !warp {
            let times: Vec<Duration> = frames.iter().map(|f| f.at).collect();
            let t = self.shared.epoch.elapsed().saturating_sub(BLEND_DELAY);
            pacing::blend_pair(&times, t).unwrap_or((0, 0, 0.0))
        } else {
            (frames.len() - 1, frames.len() - 1, 0.0)
        };
        if r.render(&frames[a], &frames[b], w) {
            self.presents += 1;
        }
        let dt = self.stat_t.elapsed();
        if dt >= Duration::from_millis(500) {
            let fps = self.presents as f64 / dt.as_secs_f64();
            let speed = self.shared.speed.load(Ordering::Relaxed) as f64 / 10.0;
            let mut title = format!("badline – {speed:.0} % – {fps:.0} fps");
            if warp {
                title.push_str(" – warp");
            }
            if let Some(m) = self.shared.message.lock().unwrap().as_deref() {
                title.push_str(" – ");
                title.push_str(m);
            }
            r.window.set_title(&title);
            (self.presents, self.stat_t) = (0, Instant::now());
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let crop = self.opts.crop;
        let size = winit::dpi::LogicalSize::new(
            (crop.w as f64 * video::PAL_ASPECT * 2.0).round(),
            crop.h as f64 * 2.0,
        );
        let attrs = Window::default_attributes()
            .with_title("badline")
            .with_inner_size(size);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.error = Some(e.to_string());
                event_loop.exit();
                return;
            }
        };
        match pollster::block_on(video::Renderer::new(window, crop)) {
            Ok(mut r) => {
                r.integer = self.opts.integer_scale;
                r.window.request_redraw();
                self.renderer = Some(r);
            }
            Err(e) => {
                self.error = Some(format!("graphics: {e}"));
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(s) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(s.width, s.height);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } => self.key(&event),
            WindowEvent::Focused(false) => {
                // Keys released while unfocused never arrive: let go of everything.
                self.held.clear();
                self.send_keys();
            }
            WindowEvent::DroppedFile(path) => {
                let _ = self.tx.send(Cmd::Open(path));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // Render continuously; presentation blocks on VSync.
        if let Some(r) = &self.renderer {
            r.window.request_redraw();
        }
    }
}
