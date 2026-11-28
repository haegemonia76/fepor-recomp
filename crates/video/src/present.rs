//! Presents XFB copies in a window: the copied EFB region is stretched into the surface,
//! letterboxed to the frame's aspect ratio.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use fepor_core::settings::{Aspect, Filters, Fsr, Mask};
use fepor_gx::state::CopyEfb;
use wgpu::util::DeviceExt;

use crate::fsr::{self, Easu};
use crate::{EFB_HEIGHT, EFB_WIDTH};

/// EXPERIMENTAL (spike/41-upscaling, never merged): the scaler the scaling pass uses for the game's picture
/// when FSR is off. 0 bilinear, 1 Catmull-Rom, 2 Lanczos3, 3 sharp bilinear, 4 bilinear + CAS, 5 diagonal
/// edge-directed, 6 Catmull-Rom + CAS.
pub static SPIKE_MODE: AtomicU32 = AtomicU32::new(0);

/// Dump output factor and the list of scalers to dump for every frame (`FEPOR_SPIKE_OUT`, `FEPOR_SPIKE_MODES`).
pub fn spike_out() -> u32 {
    std::env::var("FEPOR_SPIKE_OUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
}
pub fn spike_modes() -> Vec<u32> {
    std::env::var("FEPOR_SPIKE_MODES")
        .map(|v| v.split(',').filter_map(|m| m.trim().parse().ok()).collect())
        .unwrap_or_default()
}

const SPIKE_SHADER: &str = r#"
fn tap(p: vec2<i32>) -> vec3<f32> {
    let d = vec2<f32>(textureDimensions(t));
    let lo = vec2<i32>(floor(u.rect.xy * d + 0.001));
    let hi = vec2<i32>(ceil(u.rect.zw * d - 0.001)) - vec2<i32>(1);
    return textureLoad(t, clamp(p, lo, hi), 0).rgb;
}
fn cr(x: f32) -> vec4<f32> {
    let x2 = x * x;
    let x3 = x2 * x;
    return vec4<f32>(-0.5 * x3 + x2 - 0.5 * x, 1.5 * x3 - 2.5 * x2 + 1.0, -1.5 * x3 + 2.0 * x2 + 0.5 * x, 0.5 * x3 - 0.5 * x2);
}
fn sinc(x: f32) -> f32 {
    if (abs(x) < 1e-5) { return 1.0; }
    let px = 3.14159265 * x;
    return sin(px) / px;
}
fn lz(x: f32) -> f32 {
    return select(0.0, sinc(x) * sinc(x / 3.0), abs(x) < 3.0);
}
fn lum(c: vec3<f32>) -> f32 { return dot(c, vec3<f32>(0.299, 0.587, 0.114)); }
fn base(uv: vec2<f32>, px: vec2<f32>, m: u32) -> vec3<f32> {
    let d = vec2<f32>(textureDimensions(t));
    let sp = uv * d - 0.5;
    let b0 = floor(sp);
    let f = sp - b0;
    let b = vec2<i32>(b0);
    if (m == 1u || m == 6u) {
        let wx = cr(f.x);
        let wy = cr(f.y);
        var acc = vec3<f32>(0.0);
        for (var j = -1; j <= 2; j++) {
            var row = vec3<f32>(0.0);
            for (var k = -1; k <= 2; k++) { row += wx[k + 1] * tap(b + vec2<i32>(k, j)); }
            acc += wy[j + 1] * row;
        }
        return acc;
    }
    if (m == 2u) {
        var acc = vec3<f32>(0.0);
        var wsum = 0.0;
        for (var j = -2; j <= 3; j++) {
            for (var k = -2; k <= 3; k++) {
                let w = lz(f32(k) - f.x) * lz(f32(j) - f.y);
                acc += w * tap(b + vec2<i32>(k, j));
                wsum += w;
            }
        }
        return acc / wsum;
    }
    if (m == 3u) {
        let ratio = max(1.0, 1.0 / max(px.x * d.x, 1e-6));
        let texel = uv * d;
        let fl = floor(texel);
        let range = 0.5 - 0.5 / ratio;
        let cd = fract(texel) - 0.5;
        let g = (cd - clamp(cd, vec2<f32>(-range), vec2<f32>(range))) * ratio + 0.5;
        return textureSampleLevel(t, s, (fl + g) / d, 0.0).rgb;
    }
    if (m == 5u) {
        let a = tap(b);
        let bb = tap(b + vec2<i32>(1, 0));
        let c = tap(b + vec2<i32>(0, 1));
        let dd = tap(b + vec2<i32>(1, 1));
        if (abs(lum(a) - lum(dd)) <= abs(lum(bb) - lum(c))) {
            if (f.x >= f.y) { return a * (1.0 - f.x) + bb * (f.x - f.y) + dd * f.y; }
            return a * (1.0 - f.y) + c * (f.y - f.x) + dd * f.x;
        }
        if (f.x + f.y <= 1.0) { return a * (1.0 - f.x - f.y) + bb * f.x + c * f.y; }
        return dd * (f.x + f.y - 1.0) + bb * (1.0 - f.y) + c * (1.0 - f.x);
    }
    return textureSampleLevel(t, s, uv, 0.0).rgb;
}
fn spike(uv: vec2<f32>, px: vec2<f32>, m: u32) -> vec3<f32> {
    if (m == 4u || m == 6u) {
        // CAS (AMD FidelityFX Contrast Adaptive Sharpening, cross pattern) on the upscaled picture
        let e = base(uv, px, m);
        let b = base(uv - vec2<f32>(0.0, px.y), px, m);
        let d = base(uv - vec2<f32>(px.x, 0.0), px, m);
        let f = base(uv + vec2<f32>(px.x, 0.0), px, m);
        let h = base(uv + vec2<f32>(0.0, px.y), px, m);
        let mn = min(min(min(d, e), min(f, b)), h);
        let mx = max(max(max(d, e), max(f, b)), h);
        let amp = sqrt(clamp(min(mn, vec3<f32>(1.0) - mx) / max(mx, vec3<f32>(1e-5)), vec3<f32>(0.0), vec3<f32>(1.0)));
        let w = amp * (-0.1785714);
        return clamp((w * (b + d + f + h) + e) / (1.0 + 4.0 * w), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return base(uv, px, m);
}
"#;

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
    let px = vec2<f32>(fwidth(i.uv.x), fwidth(i.uv.y));
    if (u.c.y > 0.0) {
        c = clamp(rcas(vec2<i32>(i.f * vec2<f32>(textureDimensions(t))), u.c.y), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        if (u.c.z > 0.5) {
            c = spike(i.uv, px, u32(u.c.z));
        } else {
            c = textureSample(t, s, i.uv).rgb;
        }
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
        m[k] = m[k] / (1.0 - u.b.z);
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
            source: wgpu::ShaderSource::Wgsl(format!("{}{SPIKE_SHADER}{SHADER}", fsr::RCAS).into()),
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
        c: &CopyEfb,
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
        c: &CopyEfb,
        filters: &Filters,
        rcas: Option<f32>,
    ) {
        let (w, h) = (c.width.clamp(1, EFB_WIDTH), c.height.clamp(1, EFB_HEIGHT));
        let (x, y) = (c.x.min(EFB_WIDTH - 1), c.y.min(EFB_HEIGHT - 1));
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
                x as f32 / EFB_WIDTH as f32,
                y as f32 / EFB_HEIGHT as f32,
                (x + w).min(EFB_WIDTH) as f32 / EFB_WIDTH as f32,
                (y + h).min(EFB_HEIGHT) as f32 / EFB_HEIGHT as f32,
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
            SPIKE_MODE.load(Ordering::Relaxed) as f32,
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
        surface.configure(device, &config);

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
        }
    }

    /// Draw the copied region into the window and present it.
    pub fn show(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        efb: &wgpu::TextureView,
        c: &CopyEfb,
        overlay: Option<&mut fepor_overlay::Overlay>,
    ) {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        if (size.width, size.height) != (self.config.width, self.config.height) {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(device, &self.config);
        }
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(device, &self.config);
                return;
            }
            Err(_) => return,
        };
        let (w, h) = (c.width.clamp(1, EFB_WIDTH), c.height.clamp(1, EFB_HEIGHT));
        // letterbox to the chosen aspect ratio (default: the frame's own)
        let (sw, sh) = (size.width as f32, size.height as f32);
        let aspect = match self.aspect {
            Aspect::Fit => w as f32 / h as f32,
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
        queue.submit([enc.finish()]);
        if let (true, Some(t)) = (timed, &self.timer) {
            t.start_read();
        }
        self.window.pre_present_notify();
        frame.present();
        self.shown += 1;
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
        self.config.present_mode = wanted
            .iter()
            .copied()
            .find(|m| caps.present_modes.contains(m))
            .unwrap_or(Fifo);
        self.surface.configure(device, &self.config);
    }
}
