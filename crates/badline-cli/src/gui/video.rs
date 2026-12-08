//! wgpu presentation of the VIC-II framebuffer (see `shader.wgsl`).

use std::sync::Arc;

use badline_core::c64::palette::{PaletteParams, colodore, for_machine};
use egui_wgpu::wgpu;
use egui_winit::winit::window::Window;

use badline_core::c64::vic::VicModel;

use super::emu::Frame;
use super::geometry::{self, MAX_H, MAX_W};
use crate::screenshot::Crop;
use crate::timing::bfi::{self, Light};

/// Picture rectangle `(x, y, w, h)` in a `win_w × win_h` window for a crop of
/// `crop_w × crop_h` frame pixels: as large as fits at the pixel aspect `aspect`,
/// centred; with `integer` the vertical scale is a whole number (if ≥ 1).
pub fn fit_picture(
    win_w: u32,
    win_h: u32,
    (crop_w, crop_h): (f64, f64),
    aspect: f64,
    integer: bool,
) -> (f32, f32, f32, f32) {
    let (cw, ch) = (crop_w * aspect, crop_h);
    let mut k = (win_w as f64 / cw).min(win_h as f64 / ch);
    if integer && k >= 1.0 {
        k = k.floor();
    }
    let (w, h) = ((cw * k).round(), (ch * k).round());
    let x = ((win_w as f64 - w) / 2.0).floor();
    let y = ((win_h as f64 - h) / 2.0).floor();
    (x as f32, y as f32, w as f32, h as f32)
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    crop: [f32; 4],
    view: [f32; 4],
    params: [f32; 4],
    bfi: [f32; 4],
    bfi2: [f32; 4],
    crt: [[f32; 4]; 3],
    fx: [f32; 4],
    layers: [[f32; 4]; 4],
    palette: [[f32; 4]; 16],
}

/// egui output for one frame.
pub struct UiPaint {
    pub prims: Vec<egui::ClippedPrimitive>,
    pub delta: egui::TexturesDelta,
    pub pixels_per_point: f32,
}

pub struct Renderer {
    pub window: Arc<Window>,
    egui: egui_wgpu::Renderer,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    ubuf: wgpu::Buffer,
    textures: [wgpu::Texture; 2],
    /// Frame sequence number held by each texture.
    loaded: [u64; 2],
    palette: [[f32; 4]; 16],
    /// Palette by name (`palette::NAMES`) and the (name, NTSC) it was computed for.
    palette_name: String,
    palette_for: (String, bool),
    /// The surface stores sRGB-encoded colours with automatic conversion (the
    /// shader works in linear light).
    srgb: bool,
    /// Picture area by name (visible, full, window); its rectangle follows the
    /// model of the frame shown last.
    pub crop_name: String,
    model: VicModel,
    pub integer: bool,
    /// Stretch the picture to 4:3 whatever the crop (#27).
    pub force_43: bool,
    /// CRT look (#22); `None` = sharp pixels.
    pub crt: Option<super::crt::Look>,
    /// Interlace blender (#26): frames carry a colour to mix with in the high nibble.
    pub interlace: bool,
    /// CRT power-on animation and degauss (#29): when each started.
    pub power_on: Option<std::time::Instant>,
    pub degauss: Option<std::time::Instant>,
    /// Layer effects (#24): shader values per layer group (`layerfx::uniforms`).
    pub layer_fx: [[f32; 4]; 4],
    /// Frame texels being uploaded (colour + layer group).
    texel_buf: Vec<u16>,
    /// Power-on asked for: starts with the next picture shown.
    power_pending: bool,
    /// Smart crop state (crop name `smart`) and the frame it saw last.
    smart: super::smartcrop::SmartCrop,
    smart_seq: u64,
    /// Physical pixels at the bottom kept free for a panel (display setup): the
    /// picture fits into the rest.
    pub reserve_bottom: u32,
    /// Width kept free at the right (inspector panel), physical pixels.
    pub reserve_right: u32,
    /// GPU adapter (name, backend) and whether it is a software rasterizer.
    pub adapter: String,
    pub software: bool,
    /// Presentation feedback (Wayland), set by the app after creation.
    pub feedback: Option<super::presented::PresentFeedback>,
    /// The surface supports mailbox presentation (used for VRR).
    mailbox: bool,
    /// Number of the last presented image (counts every present; feedback and the
    /// presentation log refer to it).
    pub presents: u64,
    /// Read the presented pictures back (window recording).
    pub capture: bool,
    can_capture: bool,
    /// The surface itself can be copied from; else a recording renders each
    /// picture a second time into `offscreen`.
    surface_copy: bool,
    offscreen: Option<wgpu::Texture>,
    readback: Option<Readback>,
    captured: Option<crate::record::WinImage>,
}

/// One picture on its way back from the GPU.
struct Readback {
    buf: wgpu::Buffer,
    w: u32,
    h: u32,
    row: u32,
    /// Copied in a submitted frame, mapping requested.
    pending: bool,
    ready: Arc<std::sync::atomic::AtomicBool>,
}

impl Renderer {
    pub async fn new(
        window: Arc<Window>,
        crop_name: String,
        model: VicModel,
    ) -> Result<Renderer, String> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
                Box::new(Arc::clone(&window)),
            ));
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| e.to_string())?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("badline"),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("surface not supported by the adapter")?;
        // VSync; the palette is converted to linear for sRGB surfaces.
        config.present_mode = wgpu::PresentMode::AutoVsync;
        config.desired_maximum_frame_latency = 1;
        let caps = surface.get_capabilities(&adapter);
        // Window recording reads the presented picture back.
        let surface_copy = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let can_capture = matches!(
            config.format,
            wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Bgra8UnormSrgb
                | wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Rgba8UnormSrgb
        );
        if can_capture && surface_copy {
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        surface.configure(&device, &config);
        let mailbox = surface
            .get_capabilities(&adapter)
            .present_modes
            .contains(&wgpu::PresentMode::Mailbox);

        let srgb = config.format.is_srgb();
        let palette = shader_palette(colodore(PaletteParams::default()), srgb);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("present"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("present"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(config.format.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let texture = |label| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: MAX_W as u32,
                    height: MAX_H as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // Low byte: colour index (+ interlace nibble), high byte: layer
                // group (#24).
                format: wgpu::TextureFormat::R16Uint,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let textures = [texture("frame a"), texture("frame b")];
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let views = textures
            .each_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("present"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
            ],
        });
        let egui = egui_wgpu::Renderer::new(&device, config.format, Default::default());
        let info = adapter.get_info();
        Ok(Renderer {
            adapter: format!("{} ({:?})", info.name, info.backend),
            software: info.device_type == wgpu::DeviceType::Cpu,
            feedback: None,
            presents: 0,
            mailbox,
            window,
            egui,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group,
            ubuf,
            textures,
            loaded: [0; 2],
            layer_fx: [[0.0; 4]; 4],
            texel_buf: Vec::new(),
            palette,
            palette_name: "colodore".into(),
            palette_for: ("colodore".into(), false),
            srgb,
            crop_name,
            model,
            integer: false,
            force_43: false,
            crt: None,
            interlace: false,
            power_on: None,
            degauss: None,
            power_pending: false,
            smart: super::smartcrop::SmartCrop::new(),
            smart_seq: u64::MAX,
            reserve_bottom: 0,
            reserve_right: 0,
            capture: false,
            can_capture,
            surface_copy,
            offscreen: None,
            readback: None,
            captured: None,
        })
    }

    /// Switch the colour palette by name (`palette::NAMES`; "colodore" follows the
    /// video standard of the frames shown).
    /// Start the CRT power-on animation (with degauss) at the next picture.
    pub fn start_power_on(&mut self) {
        self.power_pending = true;
    }

    /// The CRT power-on or degauss effect is still running.
    pub fn effects_running(&self) -> bool {
        self.crt.is_some()
            && super::crt::effects_running(
                self.power_on.map(|t| t.elapsed().as_secs_f32()),
                self.degauss.map(|t| t.elapsed().as_secs_f32()),
            )
    }

    pub fn set_palette(&mut self, name: &str) {
        self.palette_name = name.into();
        self.refresh_palette();
    }

    fn refresh_palette(&mut self) {
        let key = (self.palette_name.clone(), self.model.is_ntsc());
        if key == self.palette_for {
            return;
        }
        let rgb =
            for_machine(&key.0, key.1).unwrap_or_else(|| for_machine("colodore", key.1).unwrap());
        self.palette = shader_palette(rgb, self.config.format.is_srgb());
        self.palette_for = key;
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Mailbox instead of FIFO presentation (VRR with our own present pacing: FIFO
    /// holds each commit until the previous image's frame callback, so the flips
    /// lag ~one refresh behind the presents and drift against their grid).
    /// Reconfigures only on a change; ignored without mailbox support.
    pub fn set_mailbox(&mut self, on: bool) {
        let mode = if on && self.mailbox {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::AutoVsync
        };
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn upload(&mut self, slot: usize, frame: &Frame) {
        if self.loaded[slot] == frame.seq {
            return;
        }
        super::layerfx::texels(&frame.pixels, frame.layers.as_deref(), &mut self.texel_buf);
        self.queue.write_texture(
            self.textures[slot].as_image_copy(),
            bytemuck::cast_slice(&self.texel_buf),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width() as u32 * 2),
                rows_per_image: Some(frame.height() as u32),
            },
            wgpu::Extent3d {
                width: frame.width() as u32,
                height: frame.height() as u32,
                depth_or_array_layers: 1,
            },
        );
        self.loaded[slot] = frame.seq;
    }

    /// Picture area in the frames of the model shown last (whole pixels; the smart
    /// crop rounded).
    pub fn crop(&self) -> Crop {
        if self.crop_name == "smart"
            && let Some(c) = self.smart.crop(self.model)
        {
            return c;
        }
        geometry::crop(&self.crop_name, self.model)
            .unwrap_or_else(|_| geometry::crop("visible", self.model).unwrap())
    }

    /// Picture area `[x, y, w, h]` as drawn (fractional while the smart crop eases).
    pub fn crop_f32(&self) -> [f32; 4] {
        if self.crop_name == "smart"
            && let Some(r) = self.smart.shown(self.model)
        {
            return r;
        }
        let c = self.crop();
        [c.x as f32, c.y as f32, c.w as f32, c.h as f32]
    }

    /// Where the picture is drawn in the window, `(x, y, w, h)` in physical pixels.
    pub fn picture_rect(&self) -> (f32, f32, f32, f32) {
        let crop = self.crop_f32();
        let (cw, ch) = (crop[2] as f64, crop[3] as f64);
        fit_picture(
            self.config
                .width
                .saturating_sub(self.reserve_right)
                .max(self.config.width / 3),
            self.config
                .height
                .saturating_sub(self.reserve_bottom)
                .max(self.config.height / 3),
            (cw, ch),
            self.aspect_for(cw, ch),
            self.integer,
        )
    }

    /// Picture placement for the light pen (#21) and the timing of the shown model.
    pub fn pen_placement(
        &self,
    ) -> (
        super::pen::Placement,
        &'static badline_core::c64::vic::Timing,
    ) {
        let place = super::pen::Placement {
            rect: self.picture_rect(),
            crop: self.crop_f32(),
            curve: self.crt.map(|l| l.curve),
        };
        (place, self.model.timing())
    }

    /// Pixel aspect for a crop of `w × h` pixels: the model's, or the one that makes
    /// the crop 4:3.
    pub fn aspect_for(&self, w: f64, h: f64) -> f64 {
        if self.force_43 {
            4.0 / 3.0 * h / w
        } else {
            geometry::aspect(self.model)
        }
    }

    pub fn max_texture_side(&self) -> usize {
        self.device.limits().max_texture_dimension_2d as usize
    }

    /// Wait for the next swapchain image (with FIFO presentation this returns when
    /// the display released the previous one – the VSync clock's observation point).
    /// `None` when nothing can be drawn (window hidden, surface being rebuilt).
    pub fn acquire(&mut self) -> Option<wgpu::SurfaceTexture> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => Some(t),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                None
            }
            _ => None,
        }
    }

    /// Draw `older` blended towards `newer` by `w` (0 = older only) – or a black
    /// picture without frames – with the egui output on top, into `tex`, and present.
    /// `light`: BFI lighting of this refresh (a rolling scan shows `newer` with
    /// the bottom rows still from `older`); `compensation` scales its light gain.
    pub fn render(
        &mut self,
        tex: wgpu::SurfaceTexture,
        frames: Option<(&Frame, &Frame, f32)>,
        light: Light,
        compensation: f32,
        ui: UiPaint,
    ) {
        let (older, newer, w) = match frames {
            Some(f) if !light.dark() => f,
            _ => {
                return self.present_ui_only(tex, ui);
            }
        };
        let mode = match light.mode {
            bfi::Mode::Full => 0.0,
            bfi::Mode::Bfi => 1.0,
            bfi::Mode::Scan => 2.0,
        };
        // Frames of another model (a preset switch) are not blended into the new
        // geometry.
        let older = if older.model == newer.model {
            older
        } else {
            newer
        };
        if self.power_pending {
            self.power_pending = false;
            let now = std::time::Instant::now();
            (self.power_on, self.degauss) = (Some(now), Some(now));
        }
        self.upload(0, older);
        self.upload(1, newer);
        self.model = newer.model;
        self.refresh_palette();
        if self.crop_name == "smart" && newer.seq != self.smart_seq {
            self.smart_seq = newer.seq;
            self.smart.update(newer.model, &newer.pixels);
        }
        let crop = self.crop_f32();
        let (x, y, vw, vh) = self.picture_rect();
        let u = Uniforms {
            crop,
            view: [x, y, vw, vh],
            params: [
                w,
                vw / crop[2],
                vh / crop[3],
                if self.interlace { 1.0 } else { 0.0 },
            ],
            bfi: [mode, light.phase as f32, light.k as f32, light.lit as f32],
            bfi2: [
                light.gain(compensation),
                bfi::SCAN_EDGE,
                if self.srgb { 0.0 } else { 1.0 },
                0.0,
            ],
            crt: super::crt::uniforms(self.crt),
            fx: super::crt::effects(
                self.power_on.map(|t| t.elapsed().as_secs_f32()),
                self.degauss.map(|t| t.elapsed().as_secs_f32()),
            ),
            layers: self.layer_fx,
            palette: self.palette,
        };
        self.queue
            .write_buffer(&self.ubuf, 0, bytemuck::bytes_of(&u));
        self.draw(tex, true, ui);
    }

    fn present_ui_only(&mut self, tex: wgpu::SurfaceTexture, ui: UiPaint) {
        self.draw(tex, false, ui);
    }

    /// Surface size in physical pixels.
    pub fn config_size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Whether the window can be recorded as shown.
    pub fn can_capture(&self) -> bool {
        self.can_capture
    }

    /// The newest picture read back since the last call.
    pub fn take_captured(&mut self) -> Option<crate::record::WinImage> {
        self.captured.take()
    }

    /// Finish a readback whose mapping completed (never blocks).
    fn collect_readback(&mut self) {
        let Some(rb) = &mut self.readback else {
            return;
        };
        if !rb.pending {
            return;
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
        if !rb.ready.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        rb.pending = false;
        let (w, h) = (rb.w as usize, rb.h as usize);
        let mut data = Vec::with_capacity(w * h * 4);
        if let Ok(view) = rb.buf.get_mapped_range(..) {
            for y in 0..h {
                data.extend_from_slice(&view[y * rb.row as usize..][..w * 4]);
            }
        }
        rb.buf.unmap();
        if data.len() == w * h * 4 {
            self.captured = Some(crate::record::WinImage {
                w,
                h,
                bgra: matches!(
                    self.config.format,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
                ),
                data,
            });
        }
    }

    fn draw(&mut self, tex: wgpu::SurfaceTexture, picture: bool, ui: UiPaint) {
        self.collect_readback();
        let view = tex
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        for (id, deltas) in &ui.delta.set {
            for delta in deltas {
                self.egui
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: ui.pixels_per_point,
        };
        let extra =
            self.egui
                .update_buffers(&self.device, &self.queue, &mut enc, &ui.prims, &screen);
        // BFI dark refreshes stay out of a recording; one readback in flight.
        let record = self.capture
            && self.can_capture
            && picture
            && self.readback.as_ref().is_none_or(|r| !r.pending);
        let offscreen = (record && !self.surface_copy).then(|| self.offscreen_target());
        let off_view = offscreen
            .as_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        for v in std::iter::once(&view).chain(off_view.as_ref()) {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("present"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: v,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            if picture {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.egui.render(&mut pass, &ui.prims, &screen);
        }
        let copied = record && {
            let src = offscreen.as_ref().unwrap_or(&tex.texture);
            self.copy_out(&mut enc, src)
        };
        self.queue.submit(extra.into_iter().chain([enc.finish()]));
        if copied && let Some(rb) = &mut self.readback {
            rb.pending = true;
            let ready = Arc::clone(&rb.ready);
            rb.buf.map_async(wgpu::MapMode::Read, .., move |r| {
                if r.is_ok() {
                    ready.store(true, std::sync::atomic::Ordering::Release);
                }
            });
        }
        for id in &ui.delta.free {
            self.egui.free_texture(id);
        }
        self.window.pre_present_notify();
        self.presents += 1;
        if let Some(f) = &mut self.feedback {
            f.before_present(self.presents);
        }
        self.queue.present(tex);
    }
}

impl Renderer {
    /// Copy the presented picture into the readback buffer (only when the last one
    /// came back: at most one in flight).
    /// The texture a recording renders into when the surface cannot be copied
    /// (same size and format as the surface).
    fn offscreen_target(&mut self) -> wgpu::Texture {
        let (w, h) = (self.config.width, self.config.height);
        if let Some(t) = &self.offscreen
            && t.width() == w
            && t.height() == h
        {
            return t.clone();
        }
        let t = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("window recording"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        self.offscreen = Some(t.clone());
        t
    }

    fn copy_out(&mut self, enc: &mut wgpu::CommandEncoder, tex: &wgpu::Texture) -> bool {
        let (w, h) = (tex.width(), tex.height());
        if self.readback.as_ref().is_some_and(|r| r.pending) {
            return false;
        }
        let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        if self.readback.as_ref().is_none_or(|r| r.w != w || r.h != h) {
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("window readback"),
                size: row as u64 * h as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.readback = Some(Readback {
                buf,
                w,
                h,
                row,
                pending: false,
                ready: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            });
        }
        let rb = self.readback.as_ref().unwrap();
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &rb.buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Stop reading pictures back and free the buffer.
    pub fn stop_capture(&mut self) {
        self.capture = false;
        if let Some(rb) = self.readback.take()
            && rb.pending
        {
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        }
        self.captured = None;
        self.offscreen = None;
    }
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Palette as shader colours (linear for sRGB surfaces).
fn shader_palette(rgb: [[u8; 3]; 16], srgb: bool) -> [[f32; 4]; 16] {
    rgb.map(|[r, g, b]| {
        let c = |v: u8| {
            let v = v as f32 / 255.0;
            if srgb { srgb_to_linear(v) } else { v }
        };
        [c(r), c(g), c(b), 1.0]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_fits_at_pal_aspect() {
        use super::geometry::PAL_ASPECT;
        let crop = Crop::by_name("visible").unwrap();
        // Wide window: height limits, picture centred horizontally.
        let (x, y, w, h) = fit_picture(
            1920,
            1080,
            (crop.w as f64, crop.h as f64),
            PAL_ASPECT,
            false,
        );
        assert_eq!((y, h), (0.0, 1080.0));
        assert!((w as f64 / h as f64 - 384.0 * PAL_ASPECT / 272.0).abs() < 0.01);
        assert_eq!(x, ((1920.0 - w) / 2.0).floor());
        // Integer scaling: 1080 / 272 = 3.97 → 3×.
        let (_, _, _, h) =
            fit_picture(1920, 1080, (crop.w as f64, crop.h as f64), PAL_ASPECT, true);
        assert_eq!(h, 816.0);
        // Narrow window: width limits.
        let (x, _, w, _) =
            fit_picture(400, 1000, (crop.w as f64, crop.h as f64), PAL_ASPECT, false);
        assert_eq!((x, w), (0.0, 400.0));
    }
}
