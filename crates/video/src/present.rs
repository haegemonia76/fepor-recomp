//! Presents XFB copies in a window: the copied EFB region is stretched into the surface,
//! letterboxed to the frame's aspect ratio.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use fepor_core::settings::{Aspect, Filters, Fsr, Mask};
use wgpu::util::DeviceExt;

use crate::Picture;
use crate::fsr::{self, Easu};

const SHADER: &str = r#"
struct U { rect: vec4<f32>, a: vec4<f32>, b: vec4<f32>, c: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var t: texture_2d<f32>;
@group(0) @binding(2) var s: sampler;
struct VO { @builtin(position) p: vec4<f32>, @location(0) uv: vec2<f32>, @location(1) f: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> VO {
    var corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    let xy = corners[i];
    var o: VO;
    o.p = vec4<f32>(xy, 0.0, 1.0);
    o.f = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);
    o.uv = mix(u.rect.xy, u.rect.zw, o.f);
    return o;
}
// u.a = (scanlines, 1 / gamma, saturation, contrast), u.b = (brightness, mask kind, mask strength,
// source lines), u.c.x = filters on, u.c.y = RCAS constant when `t` is the FSR upscale (0: it is the
// game's picture). Off returns the sampled pixel untouched.
@fragment fn fs(i: VO) -> @location(0) vec4<f32> {
    var c: vec3<f32>;
    if (u.c.y > 0.0) {
        c = clamp(rcas(vec2<i32>(i.f * vec2<f32>(textureDimensions(t))), u.c.y), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        c = textureSample(t, s, i.uv).rgb;
    }
    if (u.c.x == 0.0) {
        return vec4<f32>(c, 1.0);
    }
    c = (c + u.b.x - 0.5) * u.a.w + 0.5;
    c = mix(vec3<f32>(dot(c, vec3<f32>(0.299, 0.587, 0.114))), c, u.a.z);
    c = pow(max(c, vec3<f32>(0.0)), vec3<f32>(u.a.y));
    // dark gaps between the game's lines, centred on the line borders
    c = c * (1.0 - u.a.x * (0.5 + 0.5 * cos(6.2831853 * i.f.y * u.b.w)));
    if (u.b.y > 0.5) {
        let px = vec2<u32>(i.p.xy);
        var k = px.x % 3u;
        var m = vec3<f32>(1.0 - u.b.z);
        if (u.b.y > 1.5) {
            k = (px.x + 2u * ((px.y / 2u) % 2u)) % 3u;
            if (px.y % 2u == 1u) {
                m = m * (1.0 - 0.5 * u.b.z);
            }
        }
        // only channel k is divided (a dynamic index on the left of `=` does not compile to DirectX 12)
        m = m * (vec3<f32>(f32(k == 0u), f32(k == 1u), f32(k == 2u)) * (1.0 / (1.0 - u.b.z) - 1.0) + 1.0);
        // keep the average brightness
        c = c * m * (3.0 / (3.0 - 2.0 * u.b.z));
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

/// GPU time of the scaling pass (FSR and filters), measured with timestamp queries where the device has
/// them. One measurement is in flight at a time; its result lands in `micros` once read back.
pub struct PassTimer {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f32,
    busy: Arc<AtomicBool>,
    micros: Arc<AtomicU32>,
}

impl PassTimer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        micros: Arc<AtomicU32>,
    ) -> Option<PassTimer> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scaling pass timer"),
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(PassTimer {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("scaling pass timer"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            period_ns: queue.get_timestamp_period(),
            busy: Arc::new(AtomicBool::new(false)),
            micros,
        })
    }

    fn idle(&self) -> bool {
        !self.busy.load(Ordering::Acquire)
    }

    /// Timestamps for a pass: the first pass of the measured work begins, the last one ends.
    pub fn writes(&self, begin: bool, end: bool) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: begin.then_some(0),
            end_of_pass_write_index: end.then_some(1),
        }
    }

    /// After the measured passes, before submitting.
    fn finish(&self, enc: &mut wgpu::CommandEncoder) {
        self.busy.store(true, Ordering::Release);
        enc.resolve_query_set(&self.set, 0..2, &self.resolve, 0);
        enc.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
    }

    /// After submitting: read the result back whenever the GPU is done.
    pub fn start_read(&self) {
        let (buf, busy, micros, period) = (
            self.read.clone(),
            self.busy.clone(),
            self.micros.clone(),
            self.period_ns,
        );
        self.read
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                if r.is_ok() {
                    let t = {
                        let data = buf.slice(..).get_mapped_range();
                        let at = |i: usize| {
                            u64::from_le_bytes(data[i..i + 8].try_into().expect("8 bytes"))
                        };
                        at(8).saturating_sub(at(0))
                    };
                    buf.unmap();
                    micros.store((t as f32 * period / 1000.0) as u32, Ordering::Relaxed);
                }
                busy.store(false, Ordering::Release);
            });
    }
}

/// The scaling pass: FSR (when on) and the render filters, drawing a region of a texture over a viewport.
pub struct Post {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    easu: Easu,
}

impl Post {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Post {
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present"),
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("present"),
            source: wgpu::ShaderSource::Wgsl(format!("{}{SHADER}", fsr::RCAS).into()),
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("present"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Post {
            layout,
            pipeline,
            sampler,
            easu: Easu::new(device),
        }
    }

    /// Draw the copied region `c` of `src` into the rectangle `rect` (x, y, width, height in pixels) of
    /// `target`, through FSR (upscaled to the rectangle's size, then sharpened) and the `filters`. The
    /// target is cleared to black first. Returns whether the pass's GPU time is being measured: call
    /// `PassTimer::start_read` after submitting then.
    #[allow(clippy::too_many_arguments)]
    pub fn scale(
        &mut self,
        device: &wgpu::Device,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        rect: (f32, f32, f32, f32),
        src: &wgpu::TextureView,
        c: &Picture,
        filters: &Filters,
        fsr: &Fsr,
        timer: Option<&PassTimer>,
    ) -> bool {
        let timer = timer.filter(|t| t.idle());
        let (vx, vy, vw, vh) = if fsr.is_on() {
            // the upscale is made for whole pixels and must land on them
            (
                rect.0.round(),
                rect.1.round(),
                rect.2.round().max(1.0),
                rect.3.round().max(1.0),
            )
        } else {
            rect
        };
        let rcas = fsr.is_on().then(|| {
            self.easu
                .run(device, enc, src, c, (vw as u32, vh as u32), timer);
            fsr::rcas_constant(fsr.sharpness)
        });
        let src = if rcas.is_some() {
            self.easu.output()
        } else {
            src
        };
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timer.map(|t| t.writes(rcas.is_none(), true)),
            occlusion_query_set: None,
        });
        pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
        self.draw(device, &mut pass, src, c, filters, rcas);
        drop(pass);
        if let Some(t) = timer {
            t.finish(enc);
        }
        timer.is_some()
    }

    /// Draw the copied region `c` of `src` into the pass's current viewport, through `filters`; with `rcas`
    /// (the sharpening constant) `src` is the FSR upscale of the region instead of the game's picture.
    fn draw(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        src: &wgpu::TextureView,
        c: &Picture,
        filters: &Filters,
        rcas: Option<f32>,
    ) {
        let (ew, eh) = c.efb;
        let (w, h) = (c.width.clamp(1, ew), c.height.clamp(1, eh));
        let (x, y) = (c.x.min(ew - 1), c.y.min(eh - 1));
        let on = !filters.is_identity();
        let mask = match filters.mask {
            Mask::Off => 0.0,
            Mask::Grille => 1.0,
            Mask::Dots => 2.0,
        };
        // the upscale holds just the region
        let rect = match rcas {
            Some(_) => [0.0, 0.0, 1.0, 1.0],
            None => [
                x as f32 / ew as f32,
                y as f32 / eh as f32,
                (x + w).min(ew) as f32 / ew as f32,
                (y + h).min(eh) as f32 / eh as f32,
            ],
        };
        let u: [f32; 16] = [
            rect[0],
            rect[1],
            rect[2],
            rect[3],
            filters.scanlines,
            1.0 / filters.gamma,
            filters.saturation,
            filters.contrast,
            filters.brightness,
            mask,
            filters.mask_strength.min(0.99),
            h as f32,
            on as u32 as f32,
            rcas.unwrap_or(0.0),
            0.0,
            0.0,
        ];
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&u),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub struct Presenter {
    surface: wgpu::Surface<'static>,
    window: Arc<winit::window::Window>,
    config: wgpu::SurfaceConfiguration,
    post: Post,
    filters: Filters,
    fsr: Fsr,
    timer: Option<PassTimer>,
    /// Height of the picture on the window, in pixels (what FSR upscales to).
    out_height: u32,
    aspect: Aspect,
    adapter: wgpu::Adapter,
    /// Images presented so far (read by the statistics overlay).
    pub shown: u64,
    /// `FEPOR_TRACE=present`: where the guest thread spends its time in the present path.
    trace: Option<PresentTrace>,
}

/// Per-second sums of the time `Presenter::show` spends in each step (ticket #69: what holds the guest
/// thread when a window is open and the game runs faster than real time).
struct PresentTrace {
    since: std::time::Instant,
    shown: u32,
    skipped: u32,
    acquire: std::time::Duration,
    acquire_max: std::time::Duration,
    encode: std::time::Duration,
    submit: std::time::Duration,
    present: std::time::Duration,
    present_max: std::time::Duration,
}

impl PresentTrace {
    fn new() -> PresentTrace {
        PresentTrace {
            since: std::time::Instant::now(),
            shown: 0,
            skipped: 0,
            acquire: Default::default(),
            acquire_max: Default::default(),
            encode: Default::default(),
            submit: Default::default(),
            present: Default::default(),
            present_max: Default::default(),
        }
    }
}

impl Presenter {
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        surface: wgpu::Surface<'static>,
        window: Arc<winit::window::Window>,
        low_latency: bool,
        video: &fepor_core::settings::Video,
        timer: Option<PassTimer>,
    ) -> Presenter {
        let caps = surface.get_capabilities(adapter);
        // the EFB holds gamma-space values: write them as they are
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: if low_latency {
                // images are paced by the renderer: the present call must not wait for the display
                [wgpu::PresentMode::Mailbox, wgpu::PresentMode::Immediate]
                    .into_iter()
                    .find(|m| caps.present_modes.contains(m))
                    .unwrap_or(wgpu::PresentMode::Fifo)
            } else {
                wgpu::PresentMode::Fifo
            },
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        fepor_core::applog::stage(format!(
            "video: configuring the swap chain, {:?} {}x{}, {:?}, {} formats and {} present modes offered",
            config.format,
            config.width,
            config.height,
            config.present_mode,
            caps.formats.len(),
            caps.present_modes.len()
        ));
        surface.configure(device, &config);
        fepor_core::applog::stage("video: swap chain configured");

        let trace = std::env::var("FEPOR_TRACE")
            .is_ok_and(|v| v.split(',').any(|x| x == "present"))
            .then(PresentTrace::new);
        if trace.is_some() {
            eprintln!("present: trace on, window {}x{}, present mode {:?}", size.width, size.height, config.present_mode);
        }
        Presenter {
            surface,
            window,
            config,
            post: Post::new(device, format),
            filters: video.filters.clone(),
            fsr: video.fsr.clone(),
            timer,
            out_height: size.height.max(1),
            aspect: Aspect::Fit,
            adapter: adapter.clone(),
            shown: 0,
            trace,
        }
    }

    /// Draw the copied region into the window and present it.
    pub fn show(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        efb: &wgpu::TextureView,
        c: &Picture,
        overlay: Option<&mut fepor_overlay::Overlay>,
    ) {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        if (size.width, size.height) != (self.config.width, self.config.height) {
            self.config.width = size.width;
            self.config.height = size.height;
            let started = std::time::Instant::now();
            self.surface.configure(device, &self.config);
            if trace_surface() {
                // the game thread waits for this; resizing the window repeats it for every size on the way
                eprintln!(
                    "surf: reconfigured to {}x{} in {:.1} ms",
                    size.width,
                    size.height,
                    started.elapsed().as_secs_f64() * 1e3
                );
            }
        }
        let t0 = std::time::Instant::now();
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(e @ (wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost)) => {
                self.trace_error(&e);
                let started = std::time::Instant::now();
                self.surface.configure(device, &self.config);
                if trace_surface() {
                    eprintln!(
                        "surf: {e} at {}x{}, reconfigured in {:.1} ms",
                        self.config.width,
                        self.config.height,
                        started.elapsed().as_secs_f64() * 1e3
                    );
                }
                return;
            }
            Err(e) => {
                self.trace_error(&e);
                return;
            }
        };
        let t1 = std::time::Instant::now();
        let (w, h) = (c.width.max(1), c.height.max(1));
        // letterbox to the chosen aspect ratio (default: the frame's own)
        let (sw, sh) = (size.width as f32, size.height as f32);
        let aspect = match self.aspect {
            // a widescreen picture already has the shape (`Aspect::window_shape`)
            Aspect::Fit | Aspect::Widescreen16x9 | Aspect::Widescreen21x9 | Aspect::Auto => {
                w as f32 / h as f32
            }
            Aspect::Wide16x9 => 16.0 / 9.0,
            Aspect::Wide21x9 => 21.0 / 9.0,
            Aspect::Stretch => sw / sh,
        };
        let (vw, vh) = if sw / sh > aspect {
            (sh * aspect, sh)
        } else {
            (sw, sw / aspect)
        };
        self.out_height = (vh.round() as u32).max(1);
        let view = frame.texture.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        let timed = self.post.scale(
            device,
            &mut enc,
            &view,
            ((sw - vw) / 2.0, (sh - vh) / 2.0, vw, vh),
            efb,
            c,
            &self.filters,
            &self.fsr,
            self.timer.as_ref(),
        );
        // the overlay goes on after the filters: it is never filtered
        if let Some(o) = overlay {
            o.paint(
                device,
                queue,
                &mut enc,
                &view,
                self.config.format,
                [size.width, size.height],
                self.window.scale_factor() as f32,
            );
        }
        let t2 = std::time::Instant::now();
        queue.submit([enc.finish()]);
        if let (true, Some(t)) = (timed, &self.timer) {
            t.start_read();
        }
        let t3 = std::time::Instant::now();
        self.window.pre_present_notify();
        frame.present();
        self.shown += 1;
        if let Some(tr) = &mut self.trace {
            let t4 = std::time::Instant::now();
            tr.shown += 1;
            tr.acquire += t1 - t0;
            tr.acquire_max = tr.acquire_max.max(t1 - t0);
            tr.encode += t2 - t1;
            tr.submit += t3 - t2;
            tr.present += t4 - t3;
            tr.present_max = tr.present_max.max(t4 - t3);
            self.trace_report();
        }
    }

    /// A swapchain error under `FEPOR_TRACE=present`: the frame is not shown (and not counted).
    fn trace_error(&mut self, e: &wgpu::SurfaceError) {
        if self.trace.is_some() {
            eprintln!("present: get_current_texture failed: {e} (frame not shown)");
        }
    }

    /// The renderer dropped a frame instead of showing it (faster than real time: one image per 8 ms).
    pub fn note_skipped(&mut self) {
        if let Some(tr) = &mut self.trace {
            tr.skipped += 1;
        }
        self.trace_report();
    }

    fn trace_report(&mut self) {
        let mode = self.config.present_mode;
        let Some(tr) = &mut self.trace else { return };
        let secs = tr.since.elapsed().as_secs_f32();
        if secs < 1.0 {
            return;
        }
        let ms = |d: std::time::Duration| d.as_secs_f32() * 1000.0 / secs;
        eprintln!(
            "present: {:.0} shown/s, {:.0} dropped/s ({mode:?}); ms per second in: acquire {:.0} (max {:.1}), encode {:.0}, submit {:.0}, present {:.0} (max {:.1})",
            tr.shown as f32 / secs,
            tr.skipped as f32 / secs,
            ms(tr.acquire),
            tr.acquire_max.as_secs_f32() * 1000.0,
            ms(tr.encode),
            ms(tr.submit),
            ms(tr.present),
            tr.present_max.as_secs_f32() * 1000.0,
        );
        *tr = PresentTrace::new();
    }

    pub fn set_filters(&mut self, filters: Filters) {
        self.filters = filters;
    }

    pub fn set_fsr(&mut self, fsr: Fsr) {
        self.fsr = fsr;
    }

    /// Height in pixels of the picture on the window.
    pub fn out_height(&self) -> u32 {
        self.out_height
    }

    /// The window's width over its height.
    pub fn window_aspect(&self) -> f32 {
        let s = self.window.inner_size();
        s.width.max(1) as f32 / s.height.max(1) as f32
    }

    pub fn set_aspect(&mut self, aspect: Aspect) {
        self.aspect = aspect;
    }

    pub fn set_fullscreen(&self, on: bool) {
        let want = on.then_some(winit::window::Fullscreen::Borderless(None));
        if self.window.fullscreen() != want {
            self.window.set_fullscreen(want);
        }
    }

    /// The display's refresh rate in mHz, if the platform tells.
    pub fn refresh_millihz(&self) -> Option<u32> {
        self.window.current_monitor()?.refresh_rate_millihertz()
    }

    /// Window, display and swapchain, for a bug report.
    pub fn describe(&self) -> String {
        let size = self.window.inner_size();
        let monitor = self.window.current_monitor();
        format!(
            "window: {}x{} px, scale factor {}, fullscreen {}\ndisplay: {} , refresh {} Hz\nswapchain: {:?}, present mode {:?}\n",
            size.width,
            size.height,
            self.window.scale_factor(),
            self.window.fullscreen().is_some(),
            monitor
                .as_ref()
                .map_or("unknown".to_string(), |m| format!("{}x{} px", m.size().width, m.size().height)),
            self.refresh_millihz().map_or("unknown".into(), |m| format!("{:.2}", m as f32 / 1000.0)),
            self.config.format,
            self.config.present_mode,
        )
    }

    /// Choose the present mode. With `vsync` an image waits for the display's refresh (no tearing), except
    /// that the renderer's interpolated images (`paced`) are timed by the renderer itself and must not block
    /// it, so they use the newest-image-wins mode. Without `vsync` images go out at once.
    pub fn set_present(&mut self, device: &wgpu::Device, paced: bool, vsync: bool) {
        use wgpu::PresentMode::{Fifo, Immediate, Mailbox};
        let caps = self.surface.get_capabilities(&self.adapter);
        let wanted: &[wgpu::PresentMode] = match (vsync, paced) {
            (true, false) => &[Fifo],
            (true, true) => &[Mailbox, Immediate],
            (false, _) => &[Immediate, Mailbox],
        };
        // `FEPOR_PRESENT_MODE=fifo|mailbox|immediate` forces a mode for diagnosis (ticket #69)
        let forced = match std::env::var("FEPOR_PRESENT_MODE").as_deref() {
            Ok("fifo") => Some(Fifo),
            Ok("mailbox") => Some(Mailbox),
            Ok("immediate") => Some(Immediate),
            _ => None,
        }
        .filter(|m| caps.present_modes.contains(m));
        self.config.present_mode = forced.unwrap_or_else(|| {
            wanted
                .iter()
                .copied()
                .find(|m| caps.present_modes.contains(m))
                .unwrap_or(Fifo)
        });
        self.surface.configure(device, &self.config);
    }
}

/// `FEPOR_TRACE=surf`: report every swapchain reconfiguration (window resize) and how long it took.
fn trace_surface() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "surf"))
    })
}
