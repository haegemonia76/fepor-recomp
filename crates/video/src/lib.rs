//! wgpu backend for the GX front end: draws into an EFB-sized render target, handles EFB copies
//! (to the display and to textures) and can dump presented frames as PNG.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fepor_core::settings::SettingsHandle;
use fepor_gx::state::{CopyEfb, DrawCall, Event, Primitive, RenderState, Sink, TextureDesc, Tluts};
use fepor_gx::{tev, texture};
use wgpu::util::DeviceExt;

mod deint;
mod fsr;
mod icons;
mod interp;
mod present;
mod sysstat;
pub mod wide;

pub const EFB_WIDTH: u32 = 640;
pub const EFB_HEIGHT: u32 = 528;

/// The picture to show: a rectangle of the host EFB at scale 1 (`efb` is the EFB's size, which is wider than
/// the guest's when a widescreen picture is made, ADR 0087).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub efb: (u32, u32),
}

/// Frame dumps through the render filters or FSR are at least this many times the GameCube's frame.
const DUMP_OUTPUT_FACTOR: u32 = 3;

/// A multiply-rotate hasher (the maps here are keyed by small plain values hashed several times per draw;
/// SipHash was 4 % of the guest thread in a battle).
#[derive(Default, Clone, Copy)]
struct Fx(u64);

impl Fx {
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut v = 0u64;
            for (i, b) in c.iter().enumerate() {
                v |= (*b as u64) << (8 * i);
            }
            self.add(v);
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.add(v as u64);
    }
    fn write_u32(&mut self, v: u32) {
        self.add(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.add(v);
    }
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
}

type FastMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Fx>>;

/// The state recorded into the open render pass, to skip repeating it for every draw.
#[derive(Default)]
struct PassState {
    viewport: Option<[f32; 4]>,
    scissor: Option<[u32; 4]>,
    pipeline: Option<wgpu::RenderPipeline>,
    tbind: Option<wgpu::BindGroup>,
    buffers_bound: bool,
    uoff: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PipelineKey {
    shader: u64,
    topology: u8,
    blend: u32,
    z: u32,
    cull: u8,
    mask: u8,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TexKey {
    desc: TextureDesc,
    /// Hash of every byte of the texture (a sampled hash let changes between the samples through).
    content: u64,
    /// Hash of the palette of an indexed texture.
    palette: u64,
    /// A movie plane deinterlaced (`deint::yadif_field`): a hash of the three frames and the field used, else 0.
    deint: u64,
}

/// The last frames of one plane of a movie, to deinterlace it from (ADR 0099).
#[derive(Default)]
struct MovieHist {
    width: u32,
    height: u32,
    /// The newest frames, oldest first (at most three): content hash and grey levels.
    frames: Vec<(u64, Rc<Vec<u8>>)>,
    /// How many guest frames the newest movie frame has been drawn in, minus one: even is its first field.
    field: u32,
    /// The guest frame that last counted into `field`, and the last one that drew this plane.
    field_frame: u64,
    last_frame: u64,
}

struct EfbTexture {
    /// Kept for the save state, which reads it back.
    tex: wgpu::Texture,
    addr: u32,
    width: u32,
    height: u32,
    view: Rc<wgpu::TextureView>,
    /// How many bytes of main memory at `addr` the copy stands for, and their fingerprint when it was made.
    ram_len: usize,
    ram_fp: u64,
}

/// Which presented frames to write as PNG (`FEPOR_DUMP_FRAMES=dir`, `FEPOR_DUMP_EVERY=n`).
struct Dump {
    dir: PathBuf,
    every: u64,
}

const VBUF_SIZE: usize = 16 << 20;
const IBUF_SIZE: usize = 8 << 20;
const UBUF_SIZE: usize = 4 << 20;
const UNIFORM_BYTES: usize = tev::UNIFORM_FLOATS * 4;
/// Dynamic uniform offsets must be 256-aligned.
const UNIFORM_STRIDE: usize = UNIFORM_BYTES.div_ceil(256) * 256;

/// Texture bind group identity: the view pointers and the sampler state of the eight maps.
type TexBindKey = ([usize; 8], [u8; 8]);

/// Per-submit draw data: filled on the CPU while draws are recorded, uploaded once before the submit.
struct Stream {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    ubuf: wgpu::Buffer,
    ubind: wgpu::BindGroup,
    vdata: Vec<u8>,
    idata: Vec<u8>,
    udata: Vec<u8>,
    /// Offset of the uniforms recorded last, for reuse.
    last_u: Option<usize>,
}

impl Stream {
    fn new(device: &wgpu::Device, uniform_layout: &wgpu::BindGroupLayout) -> Stream {
        let buf = |size: usize, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gx stream"),
                size: size as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let ubuf = buf(UBUF_SIZE, wgpu::BufferUsages::UNIFORM);
        let ubind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tev uniforms"),
            layout: uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &ubuf,
                    offset: 0,
                    size: std::num::NonZeroU64::new(UNIFORM_BYTES as u64),
                }),
            }],
        });
        Stream {
            vbuf: buf(VBUF_SIZE, wgpu::BufferUsages::VERTEX),
            ibuf: buf(IBUF_SIZE, wgpu::BufferUsages::INDEX),
            ubuf,
            ubind,
            vdata: Vec::new(),
            idata: Vec::new(),
            udata: Vec::new(),
            last_u: None,
        }
    }
}

/// One draw as it was submitted, with everything needed to submit it again with other vertices.
struct RecDraw {
    /// Vertex stream (see `tev::vertex_stride`).
    verts: Vec<u8>,
    stride: usize,
    indices: Vec<u32>,
    uniforms: [f32; tev::UNIFORM_FLOATS],
    pipeline: wgpu::RenderPipeline,
    tbind: wgpu::BindGroup,
    viewport: [f32; 6],
    scissor: [i32; 4],
    /// Same shader, vertex/index counts and textures: the same object in the next frame.
    sig: u64,
}

impl RecDraw {
    fn shape(&self) -> interp::Shape<'_> {
        interp::Shape {
            sig: self.sig,
            stride: self.stride,
            verts: &self.verts,
            uniforms: &self.uniforms,
        }
    }
}

/// A pipeline that draws one full-target triangle writing only the alpha channel, value 1.
fn make_flat(device: &wgpu::Device, mask: wgpu::ColorWrites) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("alpha one"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                 var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
                 return vec4<f32>(p[i], 0.0, 1.0);
             }
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }"
                .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("alpha one"),
        layout: None,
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
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: mask,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}

/// Size of the small image the side fill averages the picture into.
const FILL_W: u32 = 128;
const FILL_H: u32 = 96;

/// What paints the sides of a widescreen picture behind a 2D image (ADR 0087): two pipelines (average the
/// picture down, blur and spread it) over one small target.
struct SideFill {
    down: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    rows: wgpu::RenderPipeline,
    /// The fraction of the picture's height that has colour (1x1, red).
    last: wgpu::TextureView,
    small: wgpu::TextureView,
    /// Where the picture sits in the EFB and the size of the EFB; written when those change.
    params: wgpu::Buffer,
    sampler: wgpu::Sampler,
    key: Option<(u32, u32)>,
}

impl SideFill {
    fn new(device: &wgpu::Device) -> SideFill {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("side fill"),
            source: wgpu::ShaderSource::Wgsl(
                "struct P { a: vec4<f32>, b: vec4<f32> }
                 @group(0) @binding(0) var<uniform> p: P;
                 @group(0) @binding(1) var src: texture_2d<f32>;
                 @group(0) @binding(2) var smp: sampler;
                 @group(0) @binding(3) var lastrow_tex: texture_2d<f32>;
                 const SMALL: vec2<f32> = vec2<f32>(128.0, 96.0);
                 @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                     var q = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
                     return vec4<f32>(q[i], 0.0, 1.0);
                 }
                 // the picture (a.xy, a.zw: its place in the EFB as texture coordinates) averaged into the
                 // small image: n x n taps inside each of its texels, n so that they are at most 2 source pixels
                 // apart (a bilinear tap covers 2): at x3 a texel is 14 source pixels wide, and 4 x 4 taps
                 // would skip most of it and shimmer with whatever moves in the picture
                 @fragment fn down(@builtin(position) f: vec4<f32>) -> @location(0) vec4<f32> {
                     let uv = f.xy / SMALL;
                     let footprint = p.a.zw * vec2<f32>(textureDimensions(src)) / SMALL;
                     let n = clamp(i32(ceil(max(footprint.x, footprint.y) / 2.0)), 4, 24);
                     var acc = vec3<f32>(0.0);
                     for (var j = 0; j < n; j++) {
                         for (var i = 0; i < n; i++) {
                             let o = ((vec2<f32>(f32(i), f32(j)) + 0.5) / f32(n) - 0.5) / SMALL;
                             acc += textureSampleLevel(src, smp, p.a.xy + (uv + o) * p.a.zw, 0.0).rgb;
                         }
                     }
                     return vec4<f32>(acc / f32(n * n), 1.0);
                 }
                 // the height of the picture that has colour, as a fraction of it: the last row of the small
                 // image whose mean brightness is not (nearly) black
                 @fragment fn rows() -> @location(0) vec4<f32> {
                     var lastrow = 0;
                     for (var j = 0; j < 96; j++) {
                         var sum = 0.0;
                         for (var i = 0; i < 128; i++) {
                             sum += dot(textureLoad(src, vec2<i32>(i, j), 0).rgb, vec3<f32>(0.299, 0.587, 0.114));
                         }
                         if (sum / 128.0 > 0.015) {
                             lastrow = j + 1;
                         }
                     }
                     return vec4<f32>(f32(lastrow) / 96.0, 0.0, 0.0, 1.0);
                 }
                 // the coloured part of the small image (the top r of it) blurred and enlarged until it covers
                 // the EFB: as wide as it (b.x = its width in guest pixels, b.z = the picture's) and at least
                 // as high as the picture, centred across, from the top down; b.y = scale
                 @fragment fn blur(@builtin(position) f: vec4<f32>) -> @location(0) vec4<f32> {
                     var r = textureLoad(lastrow_tex, vec2<i32>(0, 0), 0).r;
                     if (r < 0.15) {
                         r = 1.0;
                     }
                     let k = max(p.b.x / p.b.z, 1.0 / r);
                     let g = f.xy / p.b.y;
                     let uv = vec2<f32>(0.5 + (g.x - 0.5 * p.b.x) / (p.b.z * k), g.y / (448.0 * k));
                     var acc = vec3<f32>(0.0);
                     var sum = 0.0;
                     for (var j = -2; j <= 2; j++) {
                         for (var i = -2; i <= 2; i++) {
                             let d = vec2<f32>(f32(i), f32(j));
                             let w = exp(-dot(d, d) / 2.4);
                             let q = vec2<f32>(uv.x + d.x / SMALL.x, min(uv.y + d.y / SMALL.y, r - 0.5 / SMALL.y));
                             acc += w * textureSampleLevel(src, smp, q, 0.0).rgb;
                             sum += w;
                         }
                     }
                     return vec4<f32>(acc / sum * 0.55, 1.0);
                 }"
                .into(),
            ),
        });
        let pipeline = |entry: &'static str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };
        let small = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("side fill"),
                size: wgpu::Extent3d {
                    width: FILL_W,
                    height: FILL_H,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let last = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("side fill rows"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        SideFill {
            down: pipeline("down"),
            blur: pipeline("blur"),
            rows: pipeline("rows"),
            small,
            last,
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("side fill"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            key: None,
        }
    }
}

/// What a draw derived from its render state, for the next draw to reuse while the state is the same one.
struct DrawCache {
    state: Arc<fepor_gx::state::RenderState>,
    topology: wgpu::PrimitiveTopology,
    shader_hash: u64,
    pipeline: wgpu::RenderPipeline,
    uniforms: [f32; tev::UNIFORM_FLOATS],
    used: [bool; 8],
}

enum Rec {
    Clear {
        color: [f64; 4],
        z: f32,
        color_update: bool,
        z_update: bool,
    },
    Draw(RecDraw),
    /// The black pillars of a movie frame.
    Pillars,
    /// The blurred sides behind an image.
    SideFill,
}

/// The images still to be shown for one guest frame: interpolated ones between `prev` and `cur`, then (when
/// one falls on it) the real frame.
struct Plan {
    prev: Rc<Vec<Rec>>,
    cur: Rc<Vec<Rec>>,
    /// For each draw of `cur`: the draw of `prev` it was matched with and how they relate.
    links: Rc<Vec<(Option<usize>, interp::Link)>>,
    copy: Picture,
    start: Instant,
    period: Duration,
    /// Where in the guest frame the next image is: 0 is the frame before, 1 the real frame.
    t: f64,
}

fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x100_0000_01b3)
}

/// `FEPOR_TRACE=interp`: report draws the interpolation moves in a suspicious way.
fn trace_interp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "interp"))
    })
}

/// `FEPOR_TRACE=pipe`: report every shader/pipeline the game thread had to build (a first-seen GX state), with the time it took.
fn trace_pipe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "pipe"))
    })
}

/// The draws of a recorded frame, in order.
fn draws_of(f: &[Rec]) -> Vec<&RecDraw> {
    f.iter()
        .filter_map(|r| match r {
            Rec::Draw(d) => Some(d),
            Rec::Clear { .. } | Rec::Pillars | Rec::SideFill => None,
        })
        .collect()
}

/// Pair the draws of frame `cur` with those of the frame before it (`interp::align`, then `interp::link`
/// on each pair), once per frame: the images between the two reuse the result.
fn link_frames(prev: &[Rec], cur: &[Rec]) -> Vec<(Option<usize>, interp::Link)> {
    let (p, c) = (draws_of(prev), draws_of(cur));
    let (ps, cs): (Vec<interp::Shape>, Vec<interp::Shape>) = (
        p.iter().map(|d| d.shape()).collect(),
        c.iter().map(|d| d.shape()).collect(),
    );
    interp::align(&ps, &cs)
        .into_iter()
        .enumerate()
        .map(|(j, a)| match a {
            Some(i) => (Some(i), interp::link(p[i].shape(), c[j].shape())),
            None => (None, interp::Link::Unpaired),
        })
        .collect()
}

/// What the matcher did over the last 120 frames, printed with `FEPOR_TRACE=interp`.
#[derive(Default)]
struct InterpStats {
    frames: u32,
    /// Frames in which every draw found a counterpart.
    paired_frames: u32,
    draws: usize,
    paired: usize,
    still: usize,
    moving: usize,
    fading: usize,
    /// Time spent pairing the frames (on the guest thread, once per frame).
    link_time: Duration,
}

impl InterpStats {
    fn add(&mut self, links: &[(Option<usize>, interp::Link)], took: Duration) {
        let count = |k: interp::Link| links.iter().filter(|l| l.1 == k).count();
        self.frames += 1;
        self.draws += links.len();
        self.paired += links.iter().filter(|l| l.0.is_some()).count();
        self.still += count(interp::Link::Still);
        self.moving += count(interp::Link::Moving);
        self.fading += count(interp::Link::Fade);
        self.paired_frames += links.iter().all(|l| l.0.is_some()) as u32;
        self.link_time += took;
        if self.frames == 120 {
            if trace_interp() {
                let pc = |n: usize, d: usize| 100.0 * n as f64 / d.max(1) as f64;
                eprintln!(
                    "interp: 120 frames, {} draws: {:.0} % of frames fully aligned, draws {:.0} % paired, {:.0} % same object ({:.0} % moving, {:.0} % still, {:.1} % fading); pairing {:.2} ms per frame",
                    self.draws,
                    pc(self.paired_frames as usize, 120),
                    pc(self.paired, self.draws),
                    pc(self.still + self.moving + self.fading, self.draws),
                    pc(self.moving, self.draws),
                    pc(self.still, self.draws),
                    pc(self.fading, self.draws),
                    self.link_time.as_secs_f64() * 1000.0 / 120.0
                );
            }
            *self = InterpStats::default();
        }
    }
}

/// The render targets, all `scale` times the GameCube's EFB.
struct Targets {
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    depth: wgpu::Texture,
    depth_view: wgpu::TextureView,
    /// A second colour/depth target for interpolated frames, and a copy of the last real frame.
    alt: wgpu::Texture,
    alt_view: wgpu::TextureView,
    alt_depth_view: wgpu::TextureView,
    xfb: wgpu::Texture,
    xfb_view: wgpu::TextureView,
}

fn make_targets(device: &wgpu::Device, width: u32, scale: u32) -> Targets {
    let tex = |label: &'static str, format: wgpu::TextureFormat, usage: wgpu::TextureUsages| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width * scale,
                height: EFB_HEIGHT * scale,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    use wgpu::TextureFormat::{Depth32Float, Rgba8Unorm};
    use wgpu::TextureUsages as U;
    let efb = tex(
        "efb",
        Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC | U::COPY_DST | U::TEXTURE_BINDING,
    );
    let depth = tex(
        "efb depth",
        Depth32Float,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
    let alt = tex(
        "efb interp",
        Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC,
    );
    let alt_depth = tex("efb interp depth", Depth32Float, U::RENDER_ATTACHMENT);
    let xfb = tex("xfb", Rgba8Unorm, U::COPY_DST | U::TEXTURE_BINDING);
    Targets {
        efb_view: efb.create_view(&Default::default()),
        depth_view: depth.create_view(&Default::default()),
        alt_view: alt.create_view(&Default::default()),
        alt_depth_view: alt_depth.create_view(&Default::default()),
        xfb_view: xfb.create_view(&Default::default()),
        efb,
        depth,
        alt,
        xfb,
    }
}

/// Read `size` pixels at `origin` of an RGBA8 texture back to the CPU.
fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    origin: (u32, u32),
    size: (u32, u32),
) -> Vec<u8> {
    let (w, h) = size;
    let row = (w * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: origin.0,
                y: origin.1,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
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
    fepor_core::stall::time("gpu submit @487", || queue.submit([enc.finish()]));
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = fepor_core::stall::time("gpu readback @490", || device.poll(wgpu::PollType::Wait));
    let data = slice.get_mapped_range();
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for r in 0..h {
        out.extend_from_slice(&data[(r * row) as usize..(r * row + w * 4) as usize]);
    }
    out
}

/// One texel (4 bytes) of `tex` at `origin`; `depth` selects the depth aspect.
fn read_texel(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    origin: (u32, u32),
    depth: bool,
) -> [u8; 4] {
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: origin.0,
                y: origin.1,
                z: 0,
            },
            aspect: if depth {
                wgpu::TextureAspect::DepthOnly
            } else {
                wgpu::TextureAspect::All
            },
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(1),
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    fepor_core::stall::time("gpu submit @543", || queue.submit([enc.finish()]));
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = fepor_core::stall::time("gpu readback @546", || device.poll(wgpu::PollType::Wait));
    let data = slice.get_mapped_range();
    [data[0], data[1], data[2], data[3]]
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    depth: wgpu::Texture,
    depth_view: wgpu::TextureView,
    /// Pixels the guest peeked since the EFB last changed (key: `y << 16 | x`, depth in bit 31).
    peeks: std::collections::HashMap<u32, u32>,
    texture_layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    shaders: FastMap<u64, wgpu::ShaderModule>,
    /// Generated WGSL by `tev::shader_key`, with its hash: most draws repeat a shader seen before.
    shader_srcs: FastMap<u64, (u64, Rc<str>)>,
    pipelines: FastMap<PipelineKey, wgpu::RenderPipeline>,
    samplers: FastMap<(u8, u8, bool, bool), wgpu::Sampler>,
    textures: FastMap<TexKey, CachedTexture>,
    /// Bytes of the textures in `textures` (RGBA8): what `trim_textures` keeps under `TEXTURE_CACHE_BYTES`.
    texture_bytes: usize,
    efb_textures: Vec<EfbTexture>,
    white: Rc<wgpu::TextureView>,
    encoder: Option<wgpu::CommandEncoder>,
    /// The open render pass: consecutive draws share it until something else needs the encoder.
    pass: Option<wgpu::RenderPass<'static>>,
    stream: Stream,
    tex_binds: FastMap<TexBindKey, (wgpu::BindGroup, Vec<Rc<wgpu::TextureView>>)>,
    /// What the open pass already has set (see `emit`).
    pstate: PassState,
    pending_clear: Option<([f64; 4], f32)>,
    /// Images shown per guest frame (1 = every frame as it comes).
    mult: u32,
    /// The images a second asked for (0 = the whole multiplier), and where in its guest frame the first image
    /// of the next plan is (`image_step`, `tick_plan`).
    target_fps: u32,
    carry: f64,
    /// The game runs faster than real time (ADR 0036): no interpolation, no waiting for the display, and
    /// only some of the frames are shown. `last_fast_show` is when the last one was.
    fast: bool,
    last_fast_show: Option<Instant>,
    /// The least time between two shown images while faster than real time: 8 ms, `FEPOR_FAST_INTERVAL_MS`
    /// overrides it for diagnosis (ticket #69).
    fast_interval: Duration,
    /// Internal resolution factor (`FEPOR_RES`): render targets are `scale` times the GameCube's EFB.
    scale: u32,
    /// Columns the host EFB has on each side of the guest's 640 (0: the guest's own shape) and its width.
    pad: u32,
    efb_w: u32,
    /// The picture shape wanted when widening (`None`: the guest's own), and what the settings ask for.
    wide_target: Option<f32>,
    aspect: fepor_core::settings::Aspect,
    /// The per-scene fallback: the picture stays the guest's 4:3 and is stretched by the window instead.
    stretch_scene: bool,
    /// Deinterlace the movie planes (`video.deinterlace_movies`), and whether the draw being built is a movie.
    deinterlace: bool,
    deint_now: bool,
    /// Which of the movie's planes (Y, U, V in the order the draw uses them) the texture being made is.
    deint_plane: Option<usize>,
    /// The last frames of each movie plane (`movie_key`).
    movie_hist: std::collections::HashMap<usize, MovieHist>,
    /// `FEPOR_TRACE=wide`: the classification of every distinct kind of draw, and per frame totals.
    trace_wide: bool,
    wide_seen: std::collections::HashSet<String>,
    wide_counts: wide::Counts,
    /// Draws and clears go to the interpolation target (`alt_*`) while a frame is replayed.
    use_alt: bool,
    alt_view: wgpu::TextureView,
    alt: wgpu::Texture,
    /// `read_efb` reads the interpolation target instead (frame dumps).
    read_alt: bool,
    /// The render filters (ADR 0039); the window's presenter has its own copy, this one filters dumps.
    filters: fepor_core::settings::Filters,
    /// FSR (ADR 0042) and the internal resolution the player chose (FSR picks its own while on).
    fsr: fepor_core::settings::Fsr,
    resolution: u32,
    /// GPU time of the last measured scaling pass, in microseconds (0 until one was).
    post_us: Arc<std::sync::atomic::AtomicU32>,
    /// The scaling pass and its timer for frame dumps, made when a dump first needs them.
    dump_post: Option<(present::Post, Option<present::PassTimer>)>,
    alt_depth_view: wgpu::TextureView,
    /// The last real frame, kept so it can be shown after the interpolated ones.
    xfb: wgpu::Texture,
    xfb_view: wgpu::TextureView,
    /// The frame being drawn, and the one before it (only recorded when `mult > 1`).
    rec: Vec<Rec>,
    prev: Option<Rc<Vec<Rec>>>,
    plan: Option<Plan>,
    last_present: Option<Instant>,
    stat_frames: u32,
    stat_images: u32,
    stat_since: Instant,
    interp_stats: InterpStats,
    busy_events: Duration,
    busy_interp: Duration,
    busy_since: Instant,
    period: Duration,
    frame: u64,
    dump: Option<Dump>,
    /// Screenshots and recording (hotkeys, overlay page), shared with the overlay.
    capture: Option<Arc<fepor_core::capture::Capture>>,
    /// The image a capture with the overlay draws on, so that the game's picture stays untouched.
    capture_tex: Option<wgpu::Texture>,
    cull: bool,
    /// `FEPOR_DUMP_TEXTURES=dir`: write every newly decoded texture as PNG.
    dump_textures: Option<PathBuf>,
    trace: bool,
    /// `FEPOR_TRACE=stats`: the statistics HUD's figures, one line per second in the log.
    trace_stats: bool,
    trace_draws: bool,
    /// `FEPOR_TRACE=icons`: print where the known button icons are drawn.
    trace_icons: bool,
    /// `FEPOR_TRACE=gxhash`: print a hash of every presented frame (how often the picture really changes).
    trace_hash: bool,
    /// `FEPOR_BUG_REPORT=<frame>`: make the bug report when this guest frame is presented (headless checks).
    report_at: Option<u64>,
    /// Draws since the last presented frame.
    pub draws: u64,
    presenter: Option<present::Presenter>,
    overlay: Option<fepor_overlay::Overlay>,
    settings: SettingsHandle,
    /// The `generation` of `settings` last applied.
    settings_gen: u64,
    /// Whether this renderer can show interpolated images (windowed, or dumping frames).
    interpolates: bool,
    /// The vsync setting last applied to the presenter.
    vsync: bool,
    /// Guest frames since `fps_since`, to measure the game's frame rate for the overlay.
    fps_frames: u32,
    fps_since: Instant,
    /// `FEPOR_TRACE=tex`: count the textures the old sampled key would have got wrong.
    trace_tex: bool,
    /// `FEPOR_TRACE=texnew`: one line per texture decoded, with the frame number.
    trace_texnew: bool,
    /// `FEPOR_TEXWATCH=<hex address>`: print every use of a texture at that address.
    tex_watch: Option<u32>,
    /// `FEPOR_TEXWATCH_PAL=1`: the same for every palette texture.
    tex_watch_pal: bool,
    seen_sampled: FastMap<(TextureDesc, u64), (u64, u64)>,
    stale_data: u64,
    stale_palette: u64,
    stale_efb: u64,
    /// Hash of the texture data at (address, size), valid until the end of the frame.
    hash_memo: FastMap<(usize, usize), u64>,
    /// Index and vertex bytes of the draw being built, kept between draws to avoid allocating for each.
    scratch_idx: Vec<u32>,
    /// The decoded-vertex vector of the last draw, handed back to the GX parser (`Sink::recycle`).
    spare_verts: Vec<fepor_gx::state::Vertex>,
    scratch_vb: Vec<u8>,
    draw_cache: Option<DrawCache>,
    /// Writes alpha 1 over a texture and touches no colour (see `copy`).
    alpha_one: wgpu::RenderPipeline,
    /// Writes opaque black (the pillars of a movie frame), and whether this frame has them already.
    black: wgpu::RenderPipeline,
    movie_pillars: bool,
    /// The blurred fill of the sides behind a 2D picture (`side_fill_pass`), whether an image still waits for
    /// it, whether this frame has drawn a 3D scene, and `FEPOR_SIDE_FILL=0` (off: black pillars as before).
    side_fill: SideFill,
    fill_pending: bool,
    fill_pending_ui: bool,
    fill_done: bool,
    scene_seen: bool,
    side_fill_on: bool,
    /// `FEPOR_TRACE=wide`: the classes of this frame's draws in order (s, f, b, M, u), printed for movie frames.
    wide_seq: String,
    stats: StatsState,
    /// Whether the statistics overlay is shown (the settings' `show_stats`, applied each frame).
    show_stats: bool,
    /// The `icon_generation` the cached textures were made for.
    icon_gen: u64,
    /// Monotonic totals of the guest thread's time in draw/copy events and in interpolated images.
    tot_events: Duration,
    tot_interp: Duration,
}

fn png_bytes(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(color);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(data))
        .expect("encode png");
    out
}

/// Drop the alpha channel: the EFB's alpha is whatever the draws left there.
fn to_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect()
}

fn write_png(path: &std::path::Path, w: u32, h: u32, color: png::ColorType, data: &[u8]) {
    std::fs::write(path, png_bytes(w, h, color, data)).expect("write png");
}

fn hash_str(s: &str) -> u64 {
    // FNV-1a
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// The wgpu instance. `WGPU_BACKEND` (vulkan, dx12, gl) picks the graphics API; without it Windows uses DirectX 12:
/// on a Radeon RX 7800 XT the default (Vulkan, AMD's own driver) dropped 15 % of the seconds below 190 of the
/// 200 audio buffers the game must deliver every second, DirectX 12 4 % (`tools/windows-diagnostic.ps1` runs),
/// and the player found it much smoother. Falls back to every API when no DirectX 12 adapter exists.
fn new_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::from_env_or_default();
    if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
        desc.backends = wgpu::Backends::DX12;
        let dx12 = wgpu::Instance::new(&desc);
        if !dx12.enumerate_adapters(wgpu::Backends::DX12).is_empty() {
            return dx12;
        }
    }
    wgpu::Instance::new(&wgpu::InstanceDescriptor::from_env_or_default())
}

/// A window with its wgpu instance and surface. Winit on Windows hands out the window handle only on the
/// event-loop thread, so this is built there (`WindowTarget::new`) and then moved to the guest thread.
pub struct WindowTarget {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    window: Arc<winit::window::Window>,
}

impl WindowTarget {
    pub fn new(window: Arc<winit::window::Window>) -> Result<WindowTarget, String> {
        let instance = new_instance();
        let surface = match instance.create_surface(window.clone()) {
            Ok(surface) => surface,
            Err(e) => {
                // Reported by a player on Windows 11 ("the underlying handle is not available"): winit refuses
                // the handle when it believes this is not the thread that created the window. Say where we are.
                let thread = std::thread::current();
                eprintln!(
                    "video: surface refused ({e}) on thread {:?} {:?}; retrying without the thread check",
                    thread.name(),
                    thread.id()
                );
                surface_any_thread(&instance, &window).map_err(|e2| format!("surface: {e}; retry: {e2}"))?
            }
        };
        Ok(WindowTarget { instance, surface, window })
    }
}

/// The surface of `window` without winit's thread-affinity check (Windows only). Swap chains may be created
/// from any thread, and `WindowTarget` keeps the window alive for as long as the surface.
#[cfg(windows)]
fn surface_any_thread(
    instance: &wgpu::Instance,
    window: &Arc<winit::window::Window>,
) -> Result<wgpu::Surface<'static>, String> {
    use winit::platform::windows::WindowExtWindows;
    use winit::raw_window_handle::HasDisplayHandle;
    let display = window.display_handle().map_err(|e| e.to_string())?.as_raw();
    // SAFETY: the handle is only used to create a swap chain, which is thread-safe.
    let handle = unsafe { window.window_handle_any_thread() }.map_err(|e| e.to_string())?.as_raw();
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: display,
            raw_window_handle: handle,
        })
    }
    .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn surface_any_thread(
    _: &wgpu::Instance,
    _: &Arc<winit::window::Window>,
) -> Result<wgpu::Surface<'static>, String> {
    Err("no fallback on this platform".into())
}

impl Renderer {
    /// Create a renderer. With a window target it presents every XFB copy there; without one it only
    /// renders (frames can still be dumped with `FEPOR_DUMP_FRAMES`).
    pub fn new(
        target: Option<WindowTarget>,
        overlay: Option<fepor_overlay::Overlay>,
        settings: SettingsHandle,
    ) -> Result<Renderer, String> {
        let (instance, surface, window) = match target {
            Some(t) => (t.instance, Some(t.surface), Some(t.window)),
            None => (new_instance(), None, None),
        };
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: surface.as_ref(),
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("fepor"),
            // GPU time of the scaling pass on the statistics overlay, where the GPU can tell
            required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
        .map_err(|e| format!("device: {e}"))?;
        let timestamps = device.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let post_us = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let adapter_info = adapter.get_info();
        fepor_core::bugreport::note(
            "gpu",
            format!(
                "adapter: {}\nbackend: {:?}\ntype: {:?}\ndriver: {}\ndriver info: {}\nvendor/device id: {:04x}:{:04x}\nlimits: {:?}",
                adapter_info.name,
                adapter_info.backend,
                adapter_info.device_type,
                adapter_info.driver,
                adapter_info.driver_info,
                adapter_info.vendor,
                adapter_info.device,
                adapter.limits()
            ),
        );
        // The log is what a player sends when it runs badly: which GPU and which graphics API it ran on.
        eprintln!(
            "video: {} ({:?}, driver {} {})",
            adapter_info.name, adapter_info.backend, adapter_info.driver, adapter_info.driver_info
        );
        // Images shown per guest frame (interpolated between consecutive frames), windowed or dumped only.
        let interpolates = window.is_some() || std::env::var("FEPOR_DUMP_FRAMES").is_ok();
        let mult: u32 = if interpolates {
            settings.get().video.frame_multiplier
        } else {
            1
        };
        let target_fps = if interpolates { settings.get().video.interpolation_target() } else { 0 };
        let presenter = surface.map(|s| {
            present::Presenter::new(
                &adapter,
                &device,
                s,
                window.clone().expect("surface implies window"),
                mult > 1,
                &settings.get().video,
                present::PassTimer::new(&device, &queue, post_us.clone()),
            )
        });

        let video = settings.get().video;
        let scale = if video.fsr.is_on() {
            video.fsr.internal_scale(
                window
                    .as_ref()
                    .map_or(DUMP_OUTPUT_FACTOR * EFB_HEIGHT, |w| w.inner_size().height),
                EFB_HEIGHT,
            )
        } else {
            video.resolution
        };
        let (pad, wide_target) = wide::layout(
            video.aspect,
            window.as_ref().map(|w| {
                let s = w.inner_size();
                s.width as f32 / s.height.max(1) as f32
            }),
        );
        let Targets {
            efb,
            efb_view,
            depth,
            depth_view,
            alt,
            alt_view,
            alt_depth_view,
            xfb,
            xfb_view,
        } = make_targets(&device, wide::efb_width(pad), scale);

        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tev uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(UNIFORM_BYTES as u64),
                },
                count: None,
            }],
        });
        let mut entries = Vec::new();
        for i in 0..8 {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 8 + i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tev textures"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gx"),
            bind_group_layouts: &[&uniform_layout, &texture_layout],
            push_constant_ranges: &[],
        });
        let stream = Stream::new(&device, &uniform_layout);

        let white_tex = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("white"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &[255, 255, 255, 255],
        );
        let white = Rc::new(white_tex.create_view(&Default::default()));

        let dump = std::env::var("FEPOR_DUMP_FRAMES").ok().map(|d| Dump {
            dir: PathBuf::from(d),
            every: std::env::var("FEPOR_DUMP_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
        });
        if let Some(d) = &dump {
            let _ = std::fs::create_dir_all(&d.dir);
        }
        let alpha_one = make_flat(&device, wgpu::ColorWrites::ALPHA);
        let black = make_flat(&device, wgpu::ColorWrites::ALL);
        let side_fill = SideFill::new(&device);
        Ok(Renderer {
            alpha_one,
            black,
            movie_pillars: false,
            side_fill,
            fill_pending: false,
            fill_pending_ui: false,
            fill_done: false,
            scene_seen: false,
            side_fill_on: std::env::var("FEPOR_SIDE_FILL").map_or(true, |v| v != "0"),
            wide_seq: String::new(),
            device,
            queue,
            efb,
            efb_view,
            depth,
            depth_view,
            peeks: std::collections::HashMap::new(),
            texture_layout,
            pipeline_layout,
            shaders: FastMap::default(),
            shader_srcs: FastMap::default(),
            pipelines: FastMap::default(),
            samplers: FastMap::default(),
            textures: FastMap::default(),
            texture_bytes: 0,
            efb_textures: Vec::new(),
            white,
            encoder: None,
            pass: None,
            stream,
            tex_binds: FastMap::default(),
            pstate: PassState::default(),
            mult,
            target_fps,
            carry: 1.0,
            fast: false,
            last_fast_show: None,
            fast_interval: Duration::from_millis(
                std::env::var("FEPOR_FAST_INTERVAL_MS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(8),
            ),
            scale,
            pad,
            efb_w: wide::efb_width(pad),
            wide_target,
            aspect: video.aspect,
            stretch_scene: video.stretch_scene,
            deinterlace: video.deinterlace_movies,
            deint_now: false,
            deint_plane: None,
            movie_hist: Default::default(),
            trace_wide: std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "wide")),
            wide_seen: Default::default(),
            wide_counts: Default::default(),
            use_alt: false,
            alt_view,
            alt_depth_view,
            xfb,
            alt,
            read_alt: false,
            filters: video.filters,
            fsr: video.fsr,
            resolution: video.resolution,
            post_us,
            dump_post: None,
            xfb_view,
            rec: Vec::new(),
            prev: None,
            plan: None,
            last_present: None,
            stat_frames: 0,
            stat_images: 0,
            stat_since: Instant::now(),
            interp_stats: InterpStats::default(),
            busy_events: Duration::ZERO,
            busy_interp: Duration::ZERO,
            busy_since: Instant::now(),
            period: Duration::from_micros(16_683),
            pending_clear: Some(([0.0; 4], 1.0)),
            frame: 0,
            dump,
            capture: overlay.as_ref().map(|o| o.shared().capture.clone()),
            capture_tex: None,
            presenter,
            overlay,
            settings,
            settings_gen: 0,
            interpolates,
            vsync: true,
            fps_frames: 0,
            fps_since: Instant::now(),
            stats: StatsState::new(&adapter_info, timestamps),
            show_stats: false,
            icon_gen: 0,
            tot_events: Duration::ZERO,
            tot_interp: Duration::ZERO,
            cull: std::env::var("FEPOR_CULL").is_ok(),
            dump_textures: std::env::var("FEPOR_DUMP_TEXTURES")
                .ok()
                .map(PathBuf::from)
                .inspect(|d| {
                    let _ = std::fs::create_dir_all(d);
                }),
            report_at: std::env::var("FEPOR_BUG_REPORT").ok().and_then(|v| v.parse().ok()),
            trace_hash: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "gxhash")),
            trace_draws: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "gxdraw")),
            trace: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "gx" || x == "all")),
            trace_stats: std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "stats")),
            trace_tex: std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "tex")),
            trace_texnew: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "texnew")),
            tex_watch: std::env::var("FEPOR_TEXWATCH")
                .ok()
                .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            tex_watch_pal: std::env::var("FEPOR_TEXWATCH_PAL").is_ok(),
            seen_sampled: FastMap::default(),
            stale_data: 0,
            stale_palette: 0,
            stale_efb: 0,
            hash_memo: FastMap::default(),
            scratch_idx: Vec::new(),
            spare_verts: Vec::new(),
            scratch_vb: Vec::new(),
            trace_icons: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "icons")),
            draws: 0,
            draw_cache: None,
        })
    }

    fn end_pass(&mut self) {
        self.pass = None;
    }

    fn flush(&mut self) {
        self.end_pass();
        if let Some(e) = self.encoder.take() {
            let s = &mut self.stream;
            self.queue.write_buffer(&s.vbuf, 0, &s.vdata);
            self.queue.write_buffer(&s.ibuf, 0, &s.idata);
            self.queue.write_buffer(&s.ubuf, 0, &s.udata);
            s.vdata.clear();
            s.idata.clear();
            s.udata.clear();
            s.last_u = None;
            fepor_core::stall::time("gpu submit @1113", || self.queue.submit([e.finish()]));
        }
        self.tex_binds.clear();
        self.trim_textures();
    }

    fn sampler(&mut self, d: &TextureDesc) -> wgpu::Sampler {
        let key = (d.wrap_s, d.wrap_t, d.mag_linear, d.min_linear);
        let device = &self.device;
        self.samplers
            .entry(key)
            .or_insert_with(|| {
                let wrap = |w: u8| match w {
                    1 => wgpu::AddressMode::Repeat,
                    2 => wgpu::AddressMode::MirrorRepeat,
                    _ => wgpu::AddressMode::ClampToEdge,
                };
                let f = |l: bool| {
                    if l {
                        wgpu::FilterMode::Linear
                    } else {
                        wgpu::FilterMode::Nearest
                    }
                };
                device.create_sampler(&wgpu::SamplerDescriptor {
                    address_mode_u: wrap(d.wrap_s),
                    address_mode_v: wrap(d.wrap_t),
                    mag_filter: f(d.mag_linear),
                    min_filter: f(d.min_linear),
                    ..Default::default()
                })
            })
            .clone()
    }

    /// The texture is what an EFB copy made there (not a texture the game wrote since).
    fn is_efb_copy(&self, d: &TextureDesc) -> bool {
        self.efb_textures
            .iter()
            .any(|t| t.addr == d.addr && t.width == d.width && t.height == d.height)
    }

    fn texture(&mut self, d: &TextureDesc, ram: &[u8], tluts: &Tluts) -> Rc<wgpu::TextureView> {
        if d.width == 0 || d.height == 0 || d.width > 1024 || d.height > 1024 {
            return self.white.clone();
        }
        let a = d.addr as usize & 0x01FF_FFFF;
        if self.tex_watch == Some(d.addr) {
            let copies: Vec<(u32, u32)> = self
                .efb_textures
                .iter()
                .filter(|t| t.addr == d.addr)
                .map(|t| (t.width, t.height))
                .collect();
            eprintln!(
                "texuse: frame {} {:08x} {}x{} fmt {} efb copies there {:?}",
                self.frame, d.addr, d.width, d.height, d.format, copies
            );
        }
        if let Some(i) = self
            .efb_textures
            .iter()
            .position(|t| t.addr == d.addr && t.width == d.width && t.height == d.height)
        {
            let t = &self.efb_textures[i];
            let now = ram
                .get(a..a + t.ram_len)
                .map_or(0, |data| Self::fingerprint(data, t.ram_len));
            if now == t.ram_fp {
                return t.view.clone();
            }
            // the game put a real texture where an EFB copy used to be
            if self.trace_tex {
                eprintln!(
                    "efbstale: frame {} addr {:08x} {}x{} len {} ram fp {:x} -> {now:x}",
                    self.frame, d.addr, t.width, t.height, t.ram_len, t.ram_fp
                );
            }
            self.efb_textures.remove(i);
            self.stale_efb += 1;
        }
        let size = texture::image_size(d.format, d.width, d.height);
        let Some(data) = ram.get(a..a + size) else {
            return self.white.clone();
        };
        // The palette of an indexed texture is part of what it looks like.
        let tlut = tluts
            .data
            .get(&d.tlut_offset)
            .or_else(|| {
                tluts
                    .data
                    .iter()
                    .filter(|(k, _)| **k <= d.tlut_offset)
                    .max_by_key(|(k, _)| **k)
                    .map(|(_, v)| v)
            })
            .or_else(|| tluts.data.values().next())
            .map(|v| (v.as_slice(), d.tlut_format));
        // C4, C8 and C14X2 index a palette
        let palette = if (8..=10).contains(&d.format) {
            tlut.map_or(0, |(p, _)| Self::full_hash(p))
        } else {
            0
        };
        // hashing every byte at every draw is too slow (a background is a megabyte): once per frame
        let content = *self
            .hash_memo
            .entry((a, size))
            .or_insert_with(|| fepor_core::stall::time("tex hash", || Self::full_hash(data)));
        let key = TexKey {
            desc: *d,
            content,
            palette,
            deint: match self.deint_plane {
                Some(p) if self.deint_now && d.format == 1 => self.movie_key(p, d, data, content),
                _ => 0,
            },
        };
        if self.tex_watch == Some(d.addr) || (self.tex_watch_pal && (8..=10).contains(&d.format)) {
            eprintln!(
                "texwatch: frame {} {:08x} {}x{} tlut {:x} content {:016x} palette {:016x} cached {}",
                self.frame,
                d.addr,
                d.width,
                d.height,
                d.tlut_offset,
                key.content,
                key.palette,
                self.textures.contains_key(&key)
            );
        }
        if let Some(t) = self.textures.get_mut(&key) {
            t.used = self.frame;
            return t.view.clone();
        }
        // the sampled fingerprint names the texture in dumps and finds the button icons
        let sample = Self::fingerprint(data, size);
        if self.trace_texnew {
            let mut loaded: Vec<(u32, usize)> =
                tluts.data.iter().map(|(k, v)| (*k, v.len() / 2)).collect();
            loaded.sort();
            eprintln!(
                "texnew: frame {} addr {:08x} {}x{} fmt {} tlut {:x} (exact {}) content {:016x} palette {:016x} loaded {:x?}",
                self.frame,
                d.addr,
                d.width,
                d.height,
                d.format,
                d.tlut_offset,
                tluts.data.contains_key(&d.tlut_offset),
                key.content,
                key.palette,
                loaded
            );
        }
        if self.trace_tex {
            // what the cache used to key on: a hit there with another content was a wrong texture
            let old = (*d, sample);
            match self.seen_sampled.get(&old) {
                Some((content, pal)) if (*content, *pal) != (key.content, key.palette) => {
                    if *content != key.content {
                        self.stale_data += 1;
                    }
                    if *pal != key.palette {
                        self.stale_palette += 1;
                    }
                }
                _ => {}
            }
            self.seen_sampled.insert(old, (key.content, key.palette));
        }
        let mut rgba = if let (true, Some(p)) = (key.deint != 0, self.deint_plane) {
            fepor_core::stall::time("movie deinterlace", || self.movie_render(p))
        } else {
            fepor_core::stall::time("tex decode", || texture::decode(d.format, d.width, d.height, data, tlut))
        };
        // the dump keeps the game's own art: it is how new icons are found
        if let Some(dir) = &self.dump_textures {
            let path = dir.join(format!(
                "tex_{:08x}_{}x{}_f{}_{:016x}.png",
                d.addr, d.width, d.height, d.format, sample
            ));
            write_png(&path, d.width, d.height, png::ColorType::Rgba, &rgba);
        }
        // a replacement may have more texels than the game's texture (it is sampled by coordinate)
        let (mut tw, mut th) = (d.width, d.height);
        if let Some(icon) = icons::find(sample, d.width, d.height) {
            let replacement = self.overlay.as_ref().and_then(|o| {
                o.shared()
                    .button_icon(icon.action, d.width, d.height, icon.shape)
            });
            if let Some(img) = replacement {
                rgba = img;
            }
        } else if let Some(rep) =
            icons::find_label(sample, d.width, d.height).and_then(|l| l.replace.as_ref())
        {
            let (w, h) = (d.width * rep.texel_scale, d.height * rep.texel_scale);
            let replacement = self.overlay.as_ref().and_then(|o| {
                o.shared()
                    .button_icon(rep.action, w, h, fepor_overlay::glyphs::Shape::default())
            });
            if let Some(img) = replacement {
                (rgba, tw, th) = (img, w, h);
            }
        }
        let (device, queue) = (&self.device, &self.queue);
        let tex = fepor_core::stall::time("tex upload", || device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("gx texture"),
                size: wgpu::Extent3d {
                    width: tw,
                    height: th,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &rgba,
        ));
        let view = Rc::new(tex.create_view(&Default::default()));
        // a deinterlaced movie field is drawn once (the next guest frame shows the other one): kept out of the
        // cache, its view lives as long as the draws that use it. Cached, 60 of them a second filled the
        // cache in two seconds and the burst of frees that followed could stall the guest thread (audio cracks).
        if key.deint != 0 {
            return view;
        }
        let bytes = (tw * th * 4) as usize;
        self.texture_bytes += bytes;
        self.textures.insert(
            key,
            CachedTexture {
                view: view.clone(),
                bytes,
                used: self.frame,
            },
        );
        view
    }

    /// A movie plane about to be drawn: note it in its history (a new frame when its content changed, the
    /// other field of the same frame when another guest frame draws it again) and name what is to be shown, a
    /// hash of the frames and the field (0: nothing to deinterlace). The picture shown is the frame before the
    /// newest, so that `yadif` has the frame after it: a movie frame's delay (33 ms).
    fn movie_key(&mut self, plane: usize, d: &TextureDesc, data: &[u8], content: u64) -> u64 {
        let frame = self.frame;
        let h = self.movie_hist.entry(plane).or_default();
        if h.width != d.width || h.height != d.height || frame > h.last_frame + 4 {
            *h = MovieHist {
                width: d.width,
                height: d.height,
                ..Default::default()
            };
        }
        h.last_frame = frame;
        if h.frames.last().map_or(true, |f| f.0 != content) {
            let rgba = texture::decode(d.format, d.width, d.height, data, None);
            let grey: Vec<u8> = rgba.chunks_exact(4).map(|p| p[0]).collect();
            if h.frames.len() == 3 {
                h.frames.remove(0);
            }
            h.frames.push((content, Rc::new(grey)));
            h.field = 0;
            h.field_frame = frame;
        } else if h.field_frame != frame {
            h.field += 1;
            h.field_frame = frame;
        }
        let n = h.frames.len();
        let shown = n.saturating_sub(2);
        if self.trace_wide && plane == 0 {
            eprintln!("wide: frame {frame} movie plane 0: content {content:016x}, {n} frames kept, field {}", h.field & 1);
        }
        let around = |i: isize| h.frames[(i.clamp(0, n as isize - 1)) as usize].0;
        let mut k = mix(0xcbf2_9ce4_8422_2325, (h.field & 1) as u64 + 1);
        for i in [shown as isize - 1, shown as isize, shown as isize + 1] {
            k = mix(k, around(i));
        }
        k | 1
    }

    /// The grey levels (as RGBA) of the field `movie_key` named for plane `plane`.
    fn movie_render(&self, plane: usize) -> Vec<u8> {
        let h = &self.movie_hist[&plane];
        let n = h.frames.len();
        let shown = n.saturating_sub(2);
        let frame = |i: isize| &h.frames[i.clamp(0, n as isize - 1) as usize].1;
        let grey = deint::yadif_field(
            frame(shown as isize - 1),
            frame(shown as isize),
            frame(shown as isize + 1),
            h.width as usize,
            h.height as usize,
            h.field & 1 == 0,
            true,
        );
        grey.iter().flat_map(|g| [*g; 4]).collect()
    }

    /// Keep the texture cache under `TEXTURE_CACHE_BYTES`: past it, drop the textures unused for longest
    /// down to half of it. Called after a submit, when no bind group holds a view any more. A movie
    /// frame is a new texture every frame; kept for ever they filled the video memory, and on Windows the
    /// allocator then stalled the game thread for 50 ms every few hundred of them (audible as a gap).
    fn trim_textures(&mut self) {
        if self.texture_bytes <= TEXTURE_CACHE_BYTES {
            return;
        }
        let mut by_age: Vec<(u64, usize, TexKey)> = self
            .textures
            .iter()
            .map(|(k, t)| (t.used, t.bytes, k.clone()))
            .collect();
        by_age.sort_unstable_by_key(|e| e.0);
        for (_, bytes, key) in by_age {
            if self.texture_bytes <= TEXTURE_CACHE_BYTES / 2 {
                break;
            }
            self.textures.remove(&key);
            self.texture_bytes -= bytes;
        }
    }

    /// Hash of all of `data`, eight bytes at a time.
    fn full_hash(data: &[u8]) -> u64 {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = data.len() as u64;
        let mut words = data.chunks_exact(8);
        for w in &mut words {
            let v = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        for &b in words.remainder() {
            h = (h.rotate_left(5) ^ b as u64).wrapping_mul(K);
        }
        h
    }

    /// Cheap content fingerprint of texture data: size plus sampled bytes. It names textures in dumps and
    /// finds the button icons; the texture cache keys on `full_hash`.
    fn fingerprint(data: &[u8], size: usize) -> u64 {
        let mut sample = size as u64;
        for i in (0..size).step_by((size / 64).max(1)) {
            sample = sample.wrapping_mul(0x100_0000_01b3) ^ data[i] as u64;
        }
        sample
    }

    /// The known button icon or caption a texture is, if any.
    fn icon_of(&self, d: &TextureDesc, ram: &[u8]) -> Option<icons::Known> {
        if !icons::could_be(d.width, d.height) {
            return None;
        }
        let size = texture::image_size(d.format, d.width, d.height);
        let a = d.addr as usize & 0x01FF_FFFF;
        let data = ram.get(a..a + size)?;
        icons::find_any(Self::fingerprint(data, size), d.width, d.height)
    }

    /// How far (in NDC) a draw of a known face-button icon must move so that the icon sits where its
    /// physical button is on the chosen family's pad: the face buttons of Xbox, Nintendo and PlayStation pads
    /// form a diamond, the GameCube's do not.
    fn icon_shift(
        &self,
        state: &RenderState,
        used: &[bool; 8],
        ram: &[u8],
        vertices: &[fepor_gx::state::Vertex],
    ) -> Option<icons::Move> {
        if self.trace_icons {
            // find the labels of the hints: every textured draw near the bottom right corner
            if let Some(m) = (0..8).find(|m| used[*m]) {
                let d = &state.textures[m];
                let size = texture::image_size(d.format, d.width, d.height);
                let a = d.addr as usize & 0x01FF_FFFF;
                let q = icons::quad_px(vertices.iter().map(|v| v.pos), state.viewport);
                if let (Some(data), Some(q)) = (ram.get(a..a + size), q) {
                    if (400.0..800.0).contains(&q.cx) && (320.0..440.0).contains(&q.cy) {
                        eprintln!(
                            "icons: tex {}x{} f{} {:016x} centre ({:.1}, {:.1}) size {:.1}x{:.1}",
                            d.width,
                            d.height,
                            d.format,
                            Self::fingerprint(data, size),
                            q.cx,
                            q.cy,
                            q.w,
                            q.h
                        );
                    }
                }
            }
        }
        let known = (0..8)
            .filter(|m| used[*m])
            .find_map(|m| self.icon_of(&state.textures[m], ram))?;
        let quad = icons::quad_px(vertices.iter().map(|v| v.pos), state.viewport)?;
        let shared = self.overlay.as_ref()?.shared();
        let (dx, dy, scale) = match known {
            icons::Known::Icon(icon) => {
                if self.trace_icons {
                    eprintln!(
                        "icons: {:?} quad centre ({:.1}, {:.1}) size {:.1}x{:.1}",
                        icon.action, quad.cx, quad.cy, quad.w, quad.h
                    );
                }
                let slot = shared.button_slot(icon.action)?;
                let origin = icon.origin?;
                (slot.0 - origin.0, slot.1 - origin.1, 1.0)
            }
            icons::Known::Label(label) => {
                let (dx, dy) = icons::label_shift(&label.anchor, |a| shared.button_slot(a))?;
                (dx, dy, label.replace.as_ref().map_or(1.0, |r| r.grow))
            }
        };
        let (vp_x, vp_y, vw, vh) = (
            state.viewport[0],
            state.viewport[1],
            state.viewport[2],
            state.viewport[3],
        );
        Some(icons::Move {
            dx: dx * 2.0 / vw,
            dy: -dy * 2.0 / vh,
            scale,
            cx: (quad.cx - vp_x) / vw * 2.0 - 1.0,
            cy: 1.0 - (quad.cy - vp_y) / vh * 2.0,
        })
    }

    fn pipeline(
        &mut self,
        state: &RenderState,
        shader_hash: u64,
        src: &str,
        topology: wgpu::PrimitiveTopology,
    ) -> wgpu::RenderPipeline {
        let key = PipelineKey {
            shader: shader_hash,
            topology: topology as u8,
            blend: state.blend_mode & 0xFFFF,
            z: state.z_mode,
            cull: if self.cull { state.cull } else { 0 },
            mask: state.color_update as u8 | (state.alpha_update as u8) << 1,
        };
        if let Some(p) = self.pipelines.get(&key) {
            return p.clone();
        }
        let built = std::time::Instant::now();
        let device = &self.device;
        let module = self.shaders.entry(shader_hash).or_insert_with(|| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("tev"),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            })
        });

        let factor_src = |f: u32| match f & 7 {
            0 => wgpu::BlendFactor::Zero,
            1 => wgpu::BlendFactor::One,
            2 => wgpu::BlendFactor::Dst,
            3 => wgpu::BlendFactor::OneMinusDst,
            4 => wgpu::BlendFactor::SrcAlpha,
            5 => wgpu::BlendFactor::OneMinusSrcAlpha,
            6 => wgpu::BlendFactor::DstAlpha,
            _ => wgpu::BlendFactor::OneMinusDstAlpha,
        };
        let factor_dst = |f: u32| match f & 7 {
            0 => wgpu::BlendFactor::Zero,
            1 => wgpu::BlendFactor::One,
            2 => wgpu::BlendFactor::Src,
            3 => wgpu::BlendFactor::OneMinusSrc,
            4 => wgpu::BlendFactor::SrcAlpha,
            5 => wgpu::BlendFactor::OneMinusSrcAlpha,
            6 => wgpu::BlendFactor::DstAlpha,
            _ => wgpu::BlendFactor::OneMinusDstAlpha,
        };
        let bm = state.blend_mode;
        let blend = (bm & 1 != 0).then(|| {
            let comp = wgpu::BlendComponent {
                src_factor: factor_src(bm >> 8),
                dst_factor: factor_dst(bm >> 5),
                operation: if bm >> 11 & 1 != 0 {
                    wgpu::BlendOperation::ReverseSubtract
                } else {
                    wgpu::BlendOperation::Add
                },
            };
            wgpu::BlendState {
                color: comp,
                alpha: comp,
            }
        });
        let mut mask = wgpu::ColorWrites::empty();
        if state.color_update {
            mask |= wgpu::ColorWrites::RED | wgpu::ColorWrites::GREEN | wgpu::ColorWrites::BLUE;
        }
        if state.alpha_update {
            mask |= wgpu::ColorWrites::ALPHA;
        }
        let zm = state.z_mode;
        let compare = if zm & 1 != 0 {
            match zm >> 1 & 7 {
                0 => wgpu::CompareFunction::Never,
                1 => wgpu::CompareFunction::Less,
                2 => wgpu::CompareFunction::Equal,
                3 => wgpu::CompareFunction::LessEqual,
                4 => wgpu::CompareFunction::Greater,
                5 => wgpu::CompareFunction::NotEqual,
                6 => wgpu::CompareFunction::GreaterEqual,
                _ => wgpu::CompareFunction::Always,
            }
        } else {
            wgpu::CompareFunction::Always
        };
        let cull_mode = match key.cull {
            1 => Some(wgpu::Face::Back),
            2 => Some(wgpu::Face::Front),
            _ => None,
        };
        let n_uv = tev::tex_inputs(state);
        let mut attrs: Vec<wgpu::VertexAttribute> = vec![
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Unorm8x4,
                offset: 16,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Unorm8x4,
                offset: 20,
                shader_location: 2,
            },
        ];
        for i in 0..n_uv {
            attrs.push(wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 24 + 12 * i as u64,
                shader_location: 3 + i as u32,
            });
        }
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("gx draw"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: tev::vertex_stride(n_uv) as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &attrs,
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend,
                        write_mask: mask,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    cull_mode,
                    front_face: wgpu::FrontFace::Ccw,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: zm >> 4 & 1 != 0,
                    depth_compare: compare,
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });
        if trace_pipe() {
            // the game thread waits for this: a frame is 16.7 ms
            static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            eprintln!(
                "pipe: #{n} built in {:.1} ms (shader {:016x})",
                built.elapsed().as_secs_f64() * 1e3,
                shader_hash
            );
        }
        self.pipelines.insert(key, pipeline.clone());
        pipeline
    }

    fn draw(&mut self, d: &DrawCall, ram: &[u8], tluts: &Tluts) {
        let n = d.vertices.len();
        let mut indices = std::mem::take(&mut self.scratch_idx);
        indices.clear();
        let topology = match d.prim {
            Primitive::Triangles => {
                indices.extend(0..n as u32 / 3 * 3);
                wgpu::PrimitiveTopology::TriangleList
            }
            Primitive::Quads => {
                indices.extend(
                    (0..n as u32 / 4)
                        .flat_map(|q| [4 * q, 4 * q + 1, 4 * q + 2, 4 * q, 4 * q + 2, 4 * q + 3]),
                );
                wgpu::PrimitiveTopology::TriangleList
            }
            Primitive::TriangleStrip => {
                indices.extend((2..n as u32).flat_map(|i| {
                    if i % 2 == 0 {
                        [i - 2, i - 1, i]
                    } else {
                        [i - 1, i - 2, i]
                    }
                }));
                wgpu::PrimitiveTopology::TriangleList
            }
            Primitive::TriangleFan => {
                indices.extend((2..n as u32).flat_map(|i| [0, i - 1, i]));
                wgpu::PrimitiveTopology::TriangleList
            }
            Primitive::Lines => {
                indices.extend(0..n as u32 / 2 * 2);
                wgpu::PrimitiveTopology::LineList
            }
            Primitive::LineStrip => {
                indices.extend((1..n as u32).flat_map(|i| [i - 1, i]));
                wgpu::PrimitiveTopology::LineList
            }
            Primitive::Points => {
                indices.extend(0..n as u32);
                wgpu::PrimitiveTopology::PointList
            }
        };
        if indices.is_empty() {
            return;
        }
        self.draws += 1;
        if self.trace_draws {
            let v = &d.vertices;
            eprintln!(
                "gx: draw {:?} {} verts, tev {} stages, texgens {}, colors {}, vp {:?}, sc {:?}, z {:#x}, blend {:#x}, cupd {} aupd {}\n    v0 pos {:?} col {:?} uv {:?}\n    v1 pos {:?}",
                d.prim, n, d.state.num_tev_stages, d.state.num_tex_gens, d.state.num_colors, d.state.viewport, d.state.scissor, d.state.z_mode, d.state.blend_mode, d.state.color_update, d.state.alpha_update,
                v[0].pos, v[0].col[0], v[0].uv[0], v.get(1).map(|x| x.pos)
            );
            eprintln!(
                "    stage0 {:?}\n    tex0 {:?}",
                d.state.tev[0], d.state.textures[0]
            );
        }
        let nverts = d.vertices.len();
        let state = d.state.clone();
        // vertex stream: position, two 8-bit colours, and only the texture coordinate sets a stage reads
        let n_uv = tev::tex_inputs(&state);
        let stride = tev::vertex_stride(n_uv);
        let quant = |c: [f32; 4]| c.map(|x| (x * 255.0 + 0.5).clamp(0.0, 255.0) as u8);
        let mut vb = std::mem::take(&mut self.scratch_vb);
        vb.clear();
        vb.resize(nverts * stride, 0);
        for (v, out) in d.vertices.iter().zip(vb.chunks_exact_mut(stride)) {
            out[0..16].copy_from_slice(bytemuck::cast_slice(&v.pos));
            out[16..20].copy_from_slice(&quant(v.col[0]));
            out[20..24].copy_from_slice(&quant(v.col[1]));
            for (i, uv) in v.uv[..n_uv].iter().enumerate() {
                out[24 + 12 * i..36 + 12 * i].copy_from_slice(bytemuck::cast_slice(uv));
            }
        }
        // Most draws follow each other with the same render state (the GX parser keeps one snapshot until a
        // register changes): the shader, pipeline, uniforms and the maps in use come from that state alone, so
        // they are the last draw's. The textures are not: main memory behind them can change with the state
        // untouched (data that was not loaded yet at the first draw), so they are looked up every time.
        let cached = match &self.draw_cache {
            Some(c) if Arc::ptr_eq(&c.state, &state) && c.topology == topology => {
                Some((c.shader_hash, c.pipeline.clone(), c.uniforms, c.used))
            }
            _ => None,
        };
        let (shader_hash, pipeline, uniforms, used) = match cached {
            Some(c) => c,
            None => {
                let key = tev::shader_key(&state);
                let (shader_hash, src) = match self.shader_srcs.get(&key) {
                    Some((h, s)) => (*h, s.clone()),
                    None => {
                        let s = tev::wgsl(&state);
                        let h = hash_str(&s);
                        let s: Rc<str> = s.into();
                        self.shader_srcs.insert(key, (h, s.clone()));
                        (h, s)
                    }
                };
                let pipeline = fepor_core::stall::time("draw pipeline", || self.pipeline(&state, shader_hash, &src, topology));
                let uniforms = tev::uniforms(&state);
                // textures: only the maps a stage reads are fetched
                let mut used = [false; 8];
                for s in &state.tev[..state.num_tev_stages as usize] {
                    if s.tex_enable {
                        used[s.texmap as usize & 7] = true;
                    }
                }
                self.draw_cache = Some(DrawCache {
                    state: state.clone(),
                    topology,
                    shader_hash,
                    pipeline: pipeline.clone(),
                    uniforms,
                    used,
                });
                (shader_hash, pipeline, uniforms, used)
            }
        };
        // a movie frame (three or more 8-bit intensity planes, as `classify_draw` tells) is deinterlaced
        self.deint_now = self.deinterlace
            && !state.perspective
            && (0..8).filter(|m| used[*m] && state.textures[*m].format == 1).count() >= 3;
        let mut planes = 0;
        let plane_of: [Option<usize>; 8] = std::array::from_fn(|m| {
            if self.deint_now && used[m] && state.textures[m].format == 1 {
                planes += 1;
                Some(planes - 1)
            } else {
                None
            }
        });
        let views: [Rc<wgpu::TextureView>; 8] = std::array::from_fn(|m| {
            self.deint_plane = plane_of[m];
            if used[m] {
                fepor_core::stall::time("draw texture", || self.texture(&state.textures[m], ram, tluts))
            } else {
                self.white.clone()
            }
        });
        // how the widescreen picture treats this draw. A backdrop's texture goes on past its edges: an opaque
        // background (blending off) by mirroring, so that the picture looks continued; a blended image (a
        // gradient band, text on a transparent ground, a glow) by repeating its edge column, which is
        // transparent or uniform where those images end
        let class = fepor_core::stall::time("draw classify", || self.classify_draw(&state, &d.vertices, &used));
        // an image that spans the picture is a background: it stays at 4:3 and its sides are painted behind
        // it, unless the frame has a 3D scene (widened over the sides already), a movie, or the fill is off:
        // then it is treated as before (a blended one extended, an opaque one between pillars)
        let blended = state.blend_mode & 3 != 0;
        // A picture of the screen the game copied from the EFB and now draws back (a cross-fade out of the
        // previous frame, a freeze) is 4:3 and nothing continues beyond its edges: repeating its edge columns
        // over a widened scene smeared the sides. It stays at 4:3 over the scene, which shows beside it.
        let screen_copy = self.scene_seen
            && matches!(class, Some(wide::Class::Image | wide::Class::Backdrop))
            && (0..8).any(|m| used[m] && self.is_efb_copy(&state.textures[m]));
        let class = match class {
            Some(wide::Class::Image | wide::Class::Backdrop) if screen_copy => Some(wide::Class::Ui),
            Some(wide::Class::Image) if self.movie_pillars => Some(wide::Class::Ui),
            Some(wide::Class::Image)
                if self.pad == 0 || self.scene_seen || self.stretch_scene || !self.side_fill_on =>
            {
                Some(if blended { wide::Class::Backdrop } else { wide::Class::Ui })
            }
            c => c,
        };
        if class == Some(wide::Class::Scene) {
            self.scene_seen = true;
        }
        // an image is complete once something else is drawn: its sides are painted now, before it. A picture of
        // several draws waits for a layer that spreads over the width, and is dropped by a 3D scene or a movie
        if self.fill_pending && class != Some(wide::Class::Image) {
            self.fill_pending = false;
            self.fill_pending_ui = false;
            self.fill_done = true;
            self.side_fill_now();
        } else if self.fill_pending_ui {
            match class {
                Some(wide::Class::Fill | wide::Class::Backdrop) => {
                    self.fill_pending_ui = false;
                    self.fill_done = true;
                    self.side_fill_now();
                }
                Some(wide::Class::Scene | wide::Class::Movie) => self.fill_pending_ui = false,
                _ => {}
            }
        }
        if class == Some(wide::Class::Movie)
            && self.pad > 0
            && !self.stretch_scene
            && !self.movie_pillars
        {
            // the first movie draw of the frame: the columns beside the picture become black now, before
            // anything else of the frame (captions, a skip prompt) is drawn over them
            self.movie_pillars = true;
            if self.mult > 1 && !self.use_alt {
                self.rec.push(Rec::Pillars);
            }
            self.black_pillars();
        }
        // over a movie frame the layers stay inside the 4:3 picture (a white fade drawn after the movie would
        // whiten the pillars again)
        let class = match class {
            Some(wide::Class::Fill | wide::Class::Backdrop) if self.movie_pillars => {
                Some(wide::Class::Ui)
            }
            c => c,
        };
        if self.pad > 0 && !self.stretch_scene && self.side_fill_on && !self.movie_pillars && !self.fill_done && !self.scene_seen {
            // a picture built from several draws (no single image spans it) is a 4:3 scene too: its sides are
            // painted once the picture is there, before a layer that spreads over the whole width (a fade) or
            // at the end of the frame
            match class {
                Some(wide::Class::Image) => self.fill_pending = true,
                Some(wide::Class::Ui) => self.fill_pending_ui = true,
                _ => {}
            }
        }
        let edge_wrap: Option<u8> =
            if class == Some(wide::Class::Backdrop) && self.pad > 0 && !self.stretch_scene {
                Some(0)
            } else {
                None
            };
        let key: TexBindKey = (
            std::array::from_fn(|m| Rc::as_ptr(&views[m]) as usize),
            std::array::from_fn(|m| {
                let t = &state.textures[m];
                edge_wrap.unwrap_or(t.wrap_s & 3)
                    | (t.wrap_t & 3) << 2
                    | (t.mag_linear as u8) << 4
                    | (t.min_linear as u8) << 5
            }),
        );
        if !self.tex_binds.contains_key(&key) {
            let samplers: Vec<wgpu::Sampler> = (0..8)
                .map(|m| {
                    let mut t = state.textures[m];
                    if let Some(w) = edge_wrap {
                        t.wrap_s = w;
                    }
                    self.sampler(&t)
                })
                .collect();
            let mut entries = Vec::new();
            for m in 0..8 {
                entries.push(wgpu::BindGroupEntry {
                    binding: m as u32,
                    resource: wgpu::BindingResource::TextureView(&views[m]),
                });
                entries.push(wgpu::BindGroupEntry {
                    binding: 8 + m as u32,
                    resource: wgpu::BindingResource::Sampler(&samplers[m]),
                });
            }
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.texture_layout,
                entries: &entries,
            });
            // the views stay alive with the bind group, so their pointers stay unique keys
            self.tex_binds.insert(key, (bind, views.to_vec()));
        }
        let tbind = self.tex_binds[&key].0.clone();
        if let Some(m) = self.icon_shift(&state, &used, ram, &d.vertices) {
            let f = |v: &[u8], i: usize| f32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);
            for v in vb.chunks_exact_mut(stride) {
                // clip space: scale about the quad's centre, then shift (in NDC, so times w)
                let w = f(v, 12);
                for (k, centre, delta) in [(0, m.cx, m.dx), (4, m.cy, m.dy)] {
                    let ndc = f(v, k) / w;
                    let x = (centre + (ndc - centre) * m.scale + delta) * w;
                    v[k..k + 4].copy_from_slice(&x.to_le_bytes());
                }
            }
        }
        let (viewport, scissor) = self.place_draw(class, &state, &d.vertices, &mut vb, stride);

        // what makes two draws of consecutive frames "the same object" for interpolation
        let mut sig = mix(mix(shader_hash, nverts as u64), indices.len() as u64);
        for m in (0..8).filter(|m| used[*m]) {
            sig = mix(sig, state.textures[m].addr as u64);
        }
        let rec = RecDraw {
            verts: vb,
            stride,
            indices,
            uniforms,
            pipeline,
            tbind,
            viewport,
            scissor,
            sig,
        };
        fepor_core::stall::time("draw emit", || self.emit(&rec, &rec.verts, &rec.uniforms));
        if self.mult > 1 && !self.use_alt {
            self.rec.push(Rec::Draw(rec));
        } else {
            // not kept for interpolation: the buffers serve the next draw
            self.scratch_idx = rec.indices;
            self.scratch_vb = rec.verts;
        }
    }

    /// Record `r` (with `verts` as its vertices) into the open render pass.
    fn emit(&mut self, r: &RecDraw, vbytes: &[u8], uniforms: &[f32; tev::UNIFORM_FLOATS]) {
        // Draw data goes into per-submit staging vectors, uploaded once in `flush` (one buffer each, not
        // three buffers per draw: the buffer count dominated the frame time).
        let ibytes: &[u8] = bytemuck::cast_slice(&r.indices);
        if vbytes.len() > VBUF_SIZE || ibytes.len() > IBUF_SIZE {
            return;
        }
        let stride = r.stride;
        let pad = |len: usize| (stride - len % stride) % stride;
        let s = &self.stream;
        if s.vdata.len() + pad(s.vdata.len()) + vbytes.len() > VBUF_SIZE
            || s.idata.len() + ibytes.len() > IBUF_SIZE
            || s.udata.len() + UNIFORM_STRIDE > UBUF_SIZE
        {
            self.flush();
        }
        let s = &mut self.stream;
        // a vertex stream is addressed with base_vertex in units of this draw's stride: start on one
        let vpad = pad(s.vdata.len());
        s.vdata.resize(s.vdata.len() + vpad, 0);
        let (voff, ioff) = (s.vdata.len(), s.idata.len());
        s.vdata.extend_from_slice(vbytes);
        s.idata.extend_from_slice(ibytes);
        // most draws in a row share their TEV state: keep one copy of identical uniforms
        let ub: &[u8] = bytemuck::cast_slice(uniforms);
        let uoff = match s.last_u {
            Some(o) if s.udata[o..o + ub.len()] == *ub => o,
            _ => {
                let o = s.udata.len();
                s.udata.extend_from_slice(ub);
                s.udata.resize(o + UNIFORM_STRIDE, 0);
                s.last_u = Some(o);
                o
            }
        };

        let clear = self.pending_clear.take();
        if clear.is_some() {
            self.pass = None; // a clear is a load op: it needs a fresh pass
        }
        if self.pass.is_none() {
            let (efb_view, depth_view) = if self.use_alt {
                (&self.alt_view, &self.alt_depth_view)
            } else {
                (&self.efb_view, &self.depth_view)
            };
            let enc = self
                .encoder
                .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
            self.pass = Some(
                enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gx"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: efb_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: match clear {
                                Some((c, _)) => wgpu::LoadOp::Clear(wgpu::Color {
                                    r: c[0],
                                    g: c[1],
                                    b: c[2],
                                    a: c[3],
                                }),
                                None => wgpu::LoadOp::Load,
                            },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: match clear {
                                Some((_, z)) => wgpu::LoadOp::Clear(z),
                                None => wgpu::LoadOp::Load,
                            },
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime(),
            );
            self.pstate = PassState::default();
        }
        let pass = self.pass.as_mut().expect("render pass");
        let st = &mut self.pstate;
        let s = self.scale as f32;
        let [vx, vy, vw, vh, _, _] = r.viewport;
        let (x0, y0) = (vx.max(0.0), vy.max(0.0));
        let (x1, y1) = (
            (vx + vw).min(self.efb_w as f32),
            (vy + vh).min(EFB_HEIGHT as f32),
        );
        if x1 > x0 && y1 > y0 {
            let vp = [x0 * s, y0 * s, (x1 - x0) * s, (y1 - y0) * s];
            if st.viewport != Some(vp) {
                pass.set_viewport(vp[0], vp[1], vp[2], vp[3], 0.0, 1.0);
                st.viewport = Some(vp);
            }
        }
        let [sx, sy, sw, sh] = r.scissor;
        let (sx0, sy0) = (
            sx.clamp(0, self.efb_w as i32),
            sy.clamp(0, EFB_HEIGHT as i32),
        );
        let (sx1, sy1) = (
            (sx + sw).clamp(0, self.efb_w as i32),
            (sy + sh).clamp(0, EFB_HEIGHT as i32),
        );
        if sx1 > sx0 && sy1 > sy0 {
            let k = self.scale;
            let sc = [
                sx0 as u32 * k,
                sy0 as u32 * k,
                (sx1 - sx0) as u32 * k,
                (sy1 - sy0) as u32 * k,
            ];
            if st.scissor != Some(sc) {
                pass.set_scissor_rect(sc[0], sc[1], sc[2], sc[3]);
                st.scissor = Some(sc);
            }
        }
        // Most draws in a row share pipeline and textures: only changes are recorded. The vertex and index
        // buffers are bound whole, once per pass; each draw addresses its slice with first_index/base_vertex.
        if st.pipeline.as_ref() != Some(&r.pipeline) {
            pass.set_pipeline(&r.pipeline);
            st.pipeline = Some(r.pipeline.clone());
        }
        if st.uoff != Some(uoff) {
            pass.set_bind_group(0, &self.stream.ubind, &[uoff as u32]);
            st.uoff = Some(uoff);
        }
        if st.tbind.as_ref() != Some(&r.tbind) {
            pass.set_bind_group(1, &r.tbind, &[]);
            st.tbind = Some(r.tbind.clone());
        }
        if !st.buffers_bound {
            pass.set_vertex_buffer(0, self.stream.vbuf.slice(..));
            pass.set_index_buffer(self.stream.ibuf.slice(..), wgpu::IndexFormat::Uint32);
            st.buffers_bound = true;
        }
        let first_index = (ioff / 4) as u32;
        let base_vertex = (voff / r.stride) as i32;
        pass.draw_indexed(
            first_index..first_index + r.indices.len() as u32,
            base_vertex,
            0..1,
        );
    }

    /// Paint the columns outside the 4:3 picture black, in the target being drawn to.
    fn black_pillars(&mut self) {
        self.end_pass();
        let view = if self.use_alt { &self.alt_view } else { &self.efb_view };
        let s = self.scale;
        let enc = self
            .encoder
            .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pillars"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.black);
        for (x, w) in wide::pillars(self.pad) {
            if w > 0 {
                pass.set_scissor_rect(x * s, 0, w * s, EFB_HEIGHT * s);
                pass.draw(0..3, 0..1);
            }
        }
    }

    /// Paint the sides of the picture behind an `Image` draw (and record that for interpolation).
    fn side_fill_now(&mut self) {
        if self.mult > 1 && !self.use_alt {
            self.rec.push(Rec::SideFill);
        }
        self.side_fill_pass();
    }

    /// Fill the columns outside the 4:3 picture with a blurred, darkened enlargement of it: the picture,
    /// averaged down to a small image, the height of its coloured part found (a picture that stops short, the
    /// rest black until the dialogue box is drawn over it, must not bring its black to the sides), then that
    /// part blurred and spread over the whole width and height, written to the pillars only.
    fn side_fill_pass(&mut self) {
        self.end_pass();
        let (s, total) = (self.scale, self.efb_w);
        let f = &mut self.side_fill;
        if f.key != Some((total, s)) {
            let t = total as f32;
            let params: [f32; 8] = [
                self.pad as f32 / t,
                0.0,
                wide::PIC_W / t,
                wide::PIC_H / EFB_HEIGHT as f32,
                t,
                s as f32,
                wide::PIC_W,
                0.0,
            ];
            self.queue.write_buffer(&f.params, 0, bytemuck::cast_slice(&params));
            f.key = Some((total, s));
        }
        let target = if self.use_alt { &self.alt_view } else { &self.efb_view };
        fn entry(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource }
        }
        let group = |pipeline: &wgpu::RenderPipeline, entries: &[wgpu::BindGroupEntry<'_>]| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("side fill"),
                layout: &pipeline.get_bind_group_layout(0),
                entries,
            })
        };
        let down = group(
            &f.down,
            &[
                entry(0, f.params.as_entire_binding()),
                entry(1, wgpu::BindingResource::TextureView(target)),
                entry(2, wgpu::BindingResource::Sampler(&f.sampler)),
            ],
        );
        let rows = group(&f.rows, &[entry(1, wgpu::BindingResource::TextureView(&f.small))]);
        let blur = group(
            &f.blur,
            &[
                entry(0, f.params.as_entire_binding()),
                entry(1, wgpu::BindingResource::TextureView(&f.small)),
                entry(2, wgpu::BindingResource::Sampler(&f.sampler)),
                entry(3, wgpu::BindingResource::TextureView(&f.last)),
            ],
        );
        let enc = self
            .encoder
            .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
        for (label, view, pipeline, bind) in [
            ("side fill: average", &f.small, &f.down, &down),
            ("side fill: coloured rows", &f.last, &f.rows, &rows),
        ] {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("side fill: blur"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&f.blur);
        pass.set_bind_group(0, &blur, &[]);
        for (x, w) in wide::pillars(self.pad) {
            if w > 0 {
                pass.set_scissor_rect(x * s, 0, w * s, EFB_HEIGHT * s);
                pass.draw(0..3, 0..1);
            }
        }
    }

    fn clear_pass(&mut self, color: [f64; 4], z: f32, color_update: bool, z_update: bool) {
        // a clear wipes the pillars: the next movie draw paints them again
        self.movie_pillars = false;
        if color_update && !self.use_alt {
            // and the sides of an image: whatever comes next is another picture
            self.fill_pending = false;
            self.fill_pending_ui = false;
            self.fill_done = false;
            self.scene_seen = false;
        }
        if self.trace_wide && !self.use_alt {
            eprintln!("wide: frame {}: clear colour {:?}", self.frame, color.map(|c| (c * 255.0).round() as u8));
        }
        if self.mult > 1 && !self.use_alt {
            self.rec.push(Rec::Clear {
                color,
                z,
                color_update,
                z_update,
            });
        }
        self.end_pass();
        let (efb_view, depth_view) = if self.use_alt {
            (&self.alt_view, &self.alt_depth_view)
        } else {
            (&self.efb_view, &self.depth_view)
        };
        let enc = self
            .encoder
            .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
        let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: efb_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if color_update {
                        wgpu::LoadOp::Clear(wgpu::Color {
                            r: color[0],
                            g: color[1],
                            b: color[2],
                            a: color[3],
                        })
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: if z_update {
                        wgpu::LoadOp::Clear(z)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
    }

    /// Read back a region of the EFB (coordinates in GameCube pixels) as RGBA8; the result is `scale()`
    /// times larger in each direction.
    pub fn read_efb(&mut self, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
        self.flush();
        let s = self.scale;
        let tex = if self.read_alt { &self.alt } else { &self.efb };
        read_texture(
            &self.device,
            &self.queue,
            tex,
            (x.min(self.efb_w) * s, y.min(EFB_HEIGHT) * s),
            (
                w.min(self.efb_w - x.min(self.efb_w)) * s,
                h.min(EFB_HEIGHT - y.min(EFB_HEIGHT)) * s,
            ),
        )
    }

    /// Whether the window would show the frame exactly as the game drew it (no filters, no FSR).
    fn shows_plain(&self) -> bool {
        self.filters.is_identity() && !self.fsr.is_on()
    }

    /// The frame `c` of the EFB (or of the interpolation target with `alt`) as the window would show it:
    /// through FSR and the render filters, at least 3x the GameCube's size so that scanlines, mask and the
    /// upscale have room, and with the overlay drawn on top, unfiltered, when there is no window to draw
    /// it on.
    fn read_filtered(&mut self, c: &Picture, alt: bool) -> (u32, u32, Vec<u8>) {
        self.flush();
        let s = self.scale.max(DUMP_OUTPUT_FACTOR);
        let (w, h) = (c.width.max(1), c.height.max(1));
        let (tw, th) = (w * s, h * s);
        let out = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("filtered dump"),
            size: wgpu::Extent3d {
                width: tw,
                height: th,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = out.create_view(&Default::default());
        let (post, timer) = self.dump_post.get_or_insert_with(|| {
            (
                present::Post::new(&self.device, wgpu::TextureFormat::Rgba8Unorm),
                present::PassTimer::new(&self.device, &self.queue, self.post_us.clone()),
            )
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        let src = if alt { &self.alt_view } else { &self.efb_view };
        let timed = post.scale(
            &self.device,
            &mut enc,
            &view,
            (0.0, 0.0, tw as f32, th as f32),
            src,
            c,
            &self.filters,
            &self.fsr,
            timer.as_ref(),
        );
        if self.presenter.is_none() {
            if let Some(o) = &mut self.overlay {
                o.paint(
                    &self.device,
                    &self.queue,
                    &mut enc,
                    &view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    [tw, th],
                    s as f32,
                );
            }
        }
        fepor_core::stall::time("gpu submit @2174", || self.queue.submit([enc.finish()]));
        if let (true, Some(t)) = (timed, timer.as_ref()) {
            t.start_read();
        }
        let rgba = read_texture(&self.device, &self.queue, &out, (0, 0), (tw, th));
        (tw, th, rgba)
    }

    /// Apply what the player changed in the settings overlay since the last frame.
    fn apply_settings(&mut self) {
        let generation = self.settings.generation();
        if generation == self.settings_gen {
            return;
        }
        self.settings_gen = generation;
        let s = self.settings.get();
        self.aspect = s.video.aspect;
        self.stretch_scene = s.video.stretch_scene;
        self.deinterlace = s.video.deinterlace_movies;
        if let Some(p) = &mut self.presenter {
            p.set_aspect(s.video.aspect.window_shape(!s.video.stretch_scene));
            p.set_filters(s.video.filters.clone());
            p.set_fsr(s.video.fsr.clone());
            p.set_fullscreen(s.video.fullscreen);
        }
        let mult = if self.interpolates {
            s.video.frame_multiplier
        } else {
            1
        };
        self.target_fps = if self.interpolates { s.video.interpolation_target() } else { 0 };
        let paced_changed = mult != self.mult || s.video.vsync != self.vsync;
        if mult != self.mult {
            self.mult = mult;
            // the frames recorded so far were not kept for the new rate
            self.prev = None;
            self.plan = None;
            self.rec.clear();
        }
        self.filters = s.video.filters.clone();
        self.fsr = s.video.fsr.clone();
        self.resolution = s.video.resolution;
        self.vsync = s.video.vsync;
        self.show_stats = s.video.stats != fepor_core::settings::StatsMode::Off;
        if let (true, Some(p)) = (paced_changed, &mut self.presenter) {
            p.set_present(&self.device, mult > 1 || self.fast, self.vsync);
        }
    }

    /// The internal resolution: the player's choice, or while FSR is on the one that gives its quality's
    /// ratio to the picture's size on the window (or on a dump). Reallocates the targets when it changes.
    fn sync_targets(&mut self) {
        let wanted = if self.fsr.is_on() {
            let out = self
                .presenter
                .as_ref()
                .map_or(DUMP_OUTPUT_FACTOR * EFB_HEIGHT, |p| p.out_height());
            self.fsr.internal_scale(out, EFB_HEIGHT)
        } else {
            self.resolution
        };
        let window_aspect = self.presenter.as_ref().map(|p| p.window_aspect());
        let (pad, target) = wide::layout(self.aspect, window_aspect);
        self.wide_target = target;
        // the guest builds its projection and culls against the widened view (the runtime writes the camera)
        fepor_core::widecam::set_factor(if self.stretch_scene
            || pad == 0
            || std::env::var("FEPOR_WIDE_CULL").is_ok_and(|v| v == "0")
        {
            1.0
        } else {
            wide::efb_width(pad) as f32 / wide::GUEST_W
        });
        if wanted != self.scale || pad != self.pad {
            self.flush();
            self.scale = wanted;
            self.pad = pad;
            self.efb_w = wide::efb_width(pad);
            let t = make_targets(&self.device, self.efb_w, self.scale);
            self.efb = t.efb;
            self.efb_view = t.efb_view;
            self.depth = t.depth;
            self.depth_view = t.depth_view;
            self.peeks.clear();
            self.alt = t.alt;
            self.alt_view = t.alt_view;
            self.alt_depth_view = t.alt_depth_view;
            self.xfb = t.xfb;
            self.xfb_view = t.xfb_view;
            // copies already made keep their size: they are sampled by coordinate, not by pixel
            self.prev = None;
            self.plan = None;
            self.rec.clear();
            self.pending_clear = Some(([0.0; 4], 1.0));
        }
    }

    /// Frame dumps have no window to draw the overlay on: draw it on the EFB (the next frame redraws it).
    fn paint_overlay_on_efb(&mut self) {
        self.flush();
        let Some(o) = &mut self.overlay else { return };
        let mut enc = self.device.create_command_encoder(&Default::default());
        let s = self.scale;
        o.paint(
            &self.device,
            &self.queue,
            &mut enc,
            &self.efb_view,
            wgpu::TextureFormat::Rgba8Unorm,
            [self.efb_w * s, EFB_HEIGHT * s],
            s as f32,
        );
        fepor_core::stall::time("gpu submit @2284", || self.queue.submit([enc.finish()]));
    }

    /// The part of the host EFB that is the picture for the guest's copy `c`.
    fn picture(&self, c: &CopyEfb) -> Picture {
        let x = c.x.min(EFB_WIDTH - 1);
        let y = c.y.min(EFB_HEIGHT - 1);
        let guest = wide::Rect {
            x,
            y,
            w: c.width.clamp(1, EFB_WIDTH).min(EFB_WIDTH - x),
            h: c.height.clamp(1, EFB_HEIGHT).min(EFB_HEIGHT - y),
        };
        let aspect = if self.stretch_scene { None } else { self.wide_target };
        let r = wide::visible(guest, self.pad, aspect);
        Picture {
            x: r.x,
            y: r.y,
            width: r.w,
            height: r.h,
            efb: (self.efb_w, EFB_HEIGHT),
        }
    }

    /// The widescreen class of a draw (`None` while the picture is 4:3 and nothing traces it).
    fn classify_draw(
        &mut self,
        state: &RenderState,
        vertices: &[fepor_gx::state::Vertex],
        used: &[bool; 8],
    ) -> Option<wide::Class> {
        if self.pad == 0 && !self.trace_wide {
            return None;
        }
        let vp = state.viewport;
        let textured = state.tev[..state.num_tev_stages as usize]
            .iter()
            .any(|s| s.tex_enable)
            && used.iter().any(|u| *u);
        let vp4 = [vp[0], vp[1], vp[2], vp[3]];
        let x_span = if state.perspective {
            (0.0, 0.0)
        } else {
            vertices.iter().fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                let x = wide::guest_px(v.pos[0] / v.pos[3], vp4);
                (lo.min(x), hi.max(x))
            })
        };
        let texs: Vec<(u32, u32, u8)> = (0..8)
            .filter(|m| used[*m])
            .map(|m| {
                let t = &state.textures[m];
                (t.width, t.height, t.format)
            })
            .collect();
        let class = wide::classify(&wide::Probe {
            perspective: state.perspective,
            viewport: vp4,
            scissor: state.scissor,
            textured,
            x_span,
            // a movie frame: the THP player draws Y, U and V planes (three 8-bit intensity textures)
            movie: texs.iter().filter(|t| t.2 == 1).count() >= 3,
            blended: state.blend_mode & 3 != 0,
            tex_size: texs.first().map_or((0, 0), |t| (t.0, t.1)),
        });
        self.wide_counts.add(class);
        if self.trace_wide {
            self.wide_seq.push(match class {
                wide::Class::Scene => 's',
                wide::Class::Fill => 'f',
                wide::Class::Backdrop => 'b',
                wide::Class::Movie => 'M',
                wide::Class::Image => 'i',
                wide::Class::Ui => 'u',
            });
        }
        if self.trace_wide {
            let key = format!(
                "{} persp {} (aspect {:.3}) vp {:.0},{:.0} {:.0}x{:.0} sc {:?} tex {} x {} blend {:#x} z {:#x} textures {:?}",
                class.name(),
                state.perspective,
                state.proj_aspect,
                vp[0],
                vp[1],
                vp[2],
                vp[3],
                state.scissor,
                textured,
                wide::span_kind(x_span),
                state.blend_mode,
                state.z_mode,
                texs,
            );
            if self.wide_seen.len() < 600 && self.wide_seen.insert(key.clone()) {
                eprintln!(
                    "wide: frame {}: {key} ({} verts, first tex {:08x})",
                    self.frame,
                    vertices.len(),
                    (0..8)
                        .find(|m| used[*m])
                        .map_or(0, |m| state.textures[m].addr)
                );
            }
        }
        Some(class)
    }

    /// Where a draw goes in the host EFB: the viewport and scissor to draw with. A 3D scene's projection is
    /// widened and a full-width layer stretched in `vb` (the vertex stream, `stride` bytes a vertex).
    fn place_draw(
        &mut self,
        class: Option<wide::Class>,
        state: &RenderState,
        vertices: &[fepor_gx::state::Vertex],
        vb: &mut [u8],
        stride: usize,
    ) -> ([f32; 6], [i32; 4]) {
        let vp = state.viewport;
        let Some(class) = class.filter(|_| self.pad > 0) else {
            return (vp, state.scissor);
        };
        let class = if self.stretch_scene { wide::Class::Ui } else { class };
        let vp4 = [vp[0], vp[1], vp[2], vp[3]];
        let k = self.efb_w as f32 / wide::GUEST_W;
        let guest = wide::guest_widening(state.proj_aspect, k);
        let p = wide::place(class, self.pad, vp4, state.scissor, guest);
        if p.mv != wide::Move::None {
            let f = |v: &[u8], i: usize| f32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);
            let total = self.efb_w as f32;
            let pad = self.pad as f32;
            let n_uv = (stride - 24) / 12;
            let (mut old, mut new) = (Vec::new(), Vec::new());
            for v in vb.chunks_exact_mut(stride) {
                let (x, w) = (f(v, 0), f(v, 12));
                let moved = p.mv.apply(x, w);
                if class == wide::Class::Backdrop {
                    old.push(wide::guest_px(x / w, vp4));
                    new.push((moved / w + 1.0) * 0.5 * total - pad);
                }
                v[0..4].copy_from_slice(&moved.to_le_bytes());
            }
            // the image goes on past its edges at the slope it had: s and t of every coordinate set
            if class == wide::Class::Backdrop && vertices.len() == old.len() {
                for set in 0..n_uv {
                    for comp in 0..2 {
                        let at = 24 + 12 * set + 4 * comp;
                        let mut c: Vec<f32> = vb.chunks_exact(stride).map(|v| f(v, at)).collect();
                        wide::extend_uv(&old, &new, &mut c);
                        for (v, c) in vb.chunks_exact_mut(stride).zip(c) {
                            v[at..at + 4].copy_from_slice(&c.to_le_bytes());
                        }
                    }
                }
            }
        }
        (
            [p.viewport[0], p.viewport[1], p.viewport[2], p.viewport[3], vp[4], vp[5]],
            p.scissor,
        )
    }

    fn present(&mut self, c: &CopyEfb) {
        fepor_core::stall::time("present", || self.present_frame(c))
    }

    fn present_frame(&mut self, c: &CopyEfb) {
        let pic = self.picture(c);
        self.frame += 1;
        if self.frame == 1 {
            fepor_core::applog::stage("video: first game frame presented");
        }
        fepor_core::stats::GAME_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.hash_memo.clear();
        self.fps_frames += 1;
        self.stats_frame();
        let since = self.fps_since.elapsed();
        if since >= Duration::from_secs(1) {
            if let Some(o) = &self.overlay {
                o.shared()
                    .set_guest_fps(self.fps_frames as f32 / since.as_secs_f32());
                if let Some(mhz) = self.presenter.as_ref().and_then(|p| p.refresh_millihz()) {
                    o.shared().set_display_millihz(mhz);
                }
            }
            if self.trace_tex {
                eprintln!(
                    "tex: {} textures cached; wrongly reused by the old key since start: {} (data changed), {} (palette changed); EFB copies dropped after the game wrote there: {}",
                    self.textures.len(),
                    self.stale_data,
                    self.stale_palette,
                    self.stale_efb
                );
            }
            (self.fps_frames, self.fps_since) = (0, Instant::now());
        }
        if self.trace {
            eprintln!(
                "gx: frame {} ({}x{} at {},{}): {} draws",
                self.frame, c.width, c.height, c.x, c.y, self.draws
            );
        }
        // an image still waiting for its sides to be painted: the frame is over
        let pending = std::mem::take(&mut self.fill_pending) | std::mem::take(&mut self.fill_pending_ui);
        if pending {
            self.side_fill_now();
        }
        if self.trace_hash {
            let px = self.read_efb(pic.x, pic.y, pic.width, pic.height);
            let h = px.iter().fold(0xcbf2_9ce4_8422_2325u64, |a, b| {
                (a ^ *b as u64).wrapping_mul(0x100_0000_01b3)
            });
            eprintln!("gx: hash {} {h:016x}", self.frame);
        }
        if self.trace_wide {
            let seq = std::mem::take(&mut self.wide_seq);
            if seq.contains('M') {
                eprintln!("wide: frame {} movie frame, draws in order: {seq} (pillars painted: {})", self.frame, self.movie_pillars);
            }
            let n = std::mem::take(&mut self.wide_counts);
            eprintln!(
                "wide: frame {} picture {}x{} at {},{} of {}x{}: {} scene, {} fill, {} backdrop, {} image, {} movie, {} ui draws",
                self.frame, pic.width, pic.height, pic.x, pic.y, pic.efb.0, pic.efb.1, n.scene, n.fill, n.backdrop, n.image, n.movie, n.ui
            );
        }
        self.draws = 0;
        self.movie_pillars = false;
        self.scene_seen = false;
        self.fill_done = false;
        self.show_frame(&pic);
        if self.report_at == Some(self.frame) {
            if let Some(o) = &self.overlay {
                o.shared().request_report();
            }
        }
        if self.overlay.as_ref().is_some_and(|o| o.shared().take_report_request()) {
            self.make_bug_report(&pic);
        }
        self.capture_frame(&pic);
        let Some(d) = &self.dump else { return };
        if self.frame % d.every != 0 {
            return;
        }
        let path = d.dir.join(format!("frame_{:05}.png", self.frame));
        let (w, h) = (pic.width, pic.height);
        let (pw, ph, rgba) = if self.shows_plain() {
            if self.presenter.is_none() {
                self.paint_overlay_on_efb();
            }
            (
                w * self.scale,
                h * self.scale,
                self.read_efb(pic.x, pic.y, w, h),
            )
        } else {
            self.read_filtered(&pic, false)
        };
        write_png(&path, pw, ph, png::ColorType::Rgb, &to_rgb(&rgba));
    }

    /// The presented frame at internal resolution (before the render filters and FSR) as packed RGB, with the
    /// overlay drawn into it when `overlay`. Shared by screenshots, video frames and the bug report.
    fn picture_rgb(&mut self, c: &Picture, overlay: bool) -> (u32, u32, Vec<u8>) {
        let (w, h) = (c.width, c.height);
        let rgba = if overlay {
            self.read_efb_with_overlay(c.x, c.y, w, h)
        } else {
            self.read_efb(c.x, c.y, w, h)
        };
        (w * self.scale, h * self.scale, to_rgb(&rgba))
    }

    /// Screenshots and video frames (ADR 0044): what `picture_rgb` gives, with the overlay when the settings
    /// say so.
    fn capture_frame(&mut self, c: &Picture) {
        let Some(cap) = self.capture.clone() else {
            return;
        };
        cap.on_frame(self.frame);
        let (w, h) = (c.width, c.height);
        let shot = cap.take_screenshot();
        let recording = cap.sync_recording(w * self.scale, h * self.scale);
        if shot.is_none() && !recording {
            return;
        }
        let (pw, ph, rgb) = self.picture_rgb(c, self.settings.get().capture.overlay);
        if let Some(path) = shot {
            let result = std::fs::write(&path, png_bytes(pw, ph, png::ColorType::Rgb, &rgb))
                .map_err(|e| e.to_string());
            cap.screenshot_done(&path, result);
        }
        if recording {
            cap.frame(rgb, pw, ph);
        }
    }

    /// The EFB with the overlay drawn over it, read from a copy: the game's own EFB is left as it is.
    fn read_efb_with_overlay(&mut self, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
        self.flush();
        let s = self.scale;
        let size = wgpu::Extent3d {
            width: self.efb_w * s,
            height: EFB_HEIGHT * s,
            depth_or_array_layers: 1,
        };
        if self.capture_tex.as_ref().is_none_or(|t| t.size() != size) {
            self.capture_tex = Some(self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("capture"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            }));
        }
        let tex = self.capture_tex.as_ref().expect("capture image");
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(self.efb.as_image_copy(), tex.as_image_copy(), size);
        if let Some(o) = &mut self.overlay {
            o.paint_capture(
                &self.device,
                &self.queue,
                &mut enc,
                &tex.create_view(&Default::default()),
                wgpu::TextureFormat::Rgba8Unorm,
                [size.width, size.height],
                s as f32,
            );
        }
        fepor_core::stall::time("gpu submit @2604", || self.queue.submit([enc.finish()]));
        read_texture(
            &self.device,
            &self.queue,
            tex,
            (x.min(self.efb_w) * s, y.min(EFB_HEIGHT) * s),
            (
                w.min(self.efb_w - x.min(self.efb_w)) * s,
                h.min(EFB_HEIGHT - y.min(EFB_HEIGHT)) * s,
            ),
        )
    }

    /// The Help page's "Make bug report" (ADR 0047): the picture being shown now and the renderer's state go
    /// into the zip together with what the game process adds.
    fn make_bug_report(&mut self, c: &Picture) {
        let Some(shared) = self.overlay.as_ref().map(|o| o.shared().clone()) else {
            return;
        };
        let (w, h, rgb) = self.picture_rgb(c, false);
        let screenshot = png_bytes(w, h, png::ColorType::Rgb, &rgb);
        let mut sections = vec![("video".to_string(), self.report_text(&shared))];
        sections.extend(shared.report_sections());
        let made = fepor_core::bugreport::create_default(
            &shared.data_dir,
            fepor_core::bugreport::Extra {
                screenshot: Some(screenshot),
                sections,
            },
        );
        shared.set_report_message(match made {
            Ok(p) => format!("Saved {}", p.display()),
            Err(e) => format!("Bug report failed: {e}"),
        });
    }

    /// What the renderer is doing now, for a bug report.
    fn report_text(&self, shared: &fepor_overlay::Shared) -> String {
        let mut t = format!(
            "guest frames presented: {}\nguest frame rate: {:.1} /s\nimages per guest frame (frame multiplier in effect): {}\ninternal resolution factor in effect: {}\nrender target: {}x{}\ndraws in the last frame: {}\ntextures cached: {}\nvsync in effect: {}\n",
            self.frame,
            shared.guest_fps(),
            self.mult,
            self.scale,
            self.efb_w * self.scale,
            EFB_HEIGHT * self.scale,
            self.draws,
            self.textures.len(),
            self.vsync,
        );
        if let Some(p) = &self.presenter {
            t.push_str(&p.describe());
        } else {
            t.push_str("window: none (headless)\n");
        }
        t.push_str(&format!("settings in effect: {:#?}\n", self.settings.get()));
        let s = shared.stats();
        if s.gpu_name.is_empty() {
            t.push_str("statistics HUD: not shown in this run, no frame time history\n");
        } else {
            t.push_str(&format!(
                "statistics HUD (last snapshot): guest {:.1} fps, shown {:.1} fps, display {:.1} Hz, draw {:.0} ms/s, interpolation {:.0} ms/s, process CPU {:?} %, memory {:?} MiB, GPU busy {:?} %, GPU latency {:.2} ms, audio {:.0} AX/s {:.0} AI/s\n",
                s.guest_fps, s.shown_fps, s.display_hz, s.draw_ms_per_s, s.interp_ms_per_s,
                s.cpu_process, s.rss_mib, s.gpu_busy, s.gpu_latency_ms, s.ax_per_s, s.ai_per_s
            ));
            if let Some((avg, p99, worst)) = s.frame_summary() {
                t.push_str(&format!("frame interval: average {avg:.2} ms, 1% worst {p99:.2} ms, worst {worst:.2} ms over {} frames\n", s.frame_ms.len()));
            }
            for th in s.threads.iter().take(8) {
                t.push_str(&format!("thread {}: {:.0} %\n", th.name, th.percent));
            }
        }
        t
    }

    /// Show a finished frame: right away, or (with `mult > 1`) as the plan of interpolated images
    /// followed by the real one.
    fn show_frame(&mut self, c: &Picture) {
        self.apply_settings();
        // the window may have changed size
        self.sync_targets();
        // the player changed the bindings or the button-name family: icons made before are stale
        let icon_gen = self
            .overlay
            .as_ref()
            .map_or(0, |o| o.shared().icon_generation());
        if icon_gen != self.icon_gen {
            self.icon_gen = icon_gen;
            self.textures.clear();
            self.texture_bytes = 0;
            self.tex_binds.clear();
        }
        if self.presenter.is_none() && self.dump.is_none() {
            return;
        }
        let fast = fepor_core::speed::is_fast();
        if fast != self.fast {
            self.fast = fast;
            self.prev = None;
            self.plan = None;
            self.rec.clear();
            if let Some(p) = &mut self.presenter {
                p.set_present(&self.device, self.mult > 1 || fast, self.vsync);
            }
        }
        if fast {
            // faster than the display: show a frame every 8 ms at most, never wait for the refresh
            self.prev = None;
            self.plan = None;
            self.rec.clear();
            let now = Instant::now();
            if self
                .last_fast_show
                .is_some_and(|t| now - t < self.fast_interval)
            {
                if let Some(p) = &mut self.presenter {
                    p.note_skipped();
                }
                return;
            }
            self.last_fast_show = Some(now);
        }
        if self.mult <= 1 || fast {
            if let Some(p) = &mut self.presenter {
                p.show(
                    &self.device,
                    &self.queue,
                    &self.efb_view,
                    c,
                    self.overlay.as_mut(),
                );
            }
            return;
        }
        let now = Instant::now();
        if let Some(l) = self.last_present {
            let dt = (now - l).clamp(Duration::from_millis(5), Duration::from_millis(50));
            self.period = (self.period * 7 + dt) / 8;
        }
        self.last_present = Some(now);
        self.stat_frames += 1;
        if self.stat_frames == 120 {
            if self.trace {
                eprintln!(
                    "gx: interpolation: {} images over 120 frames in {:?}",
                    self.stat_images,
                    now - self.stat_since
                );
            }
            (self.stat_frames, self.stat_images, self.stat_since) = (0, 0, now);
        }
        let cur = Rc::new(std::mem::take(&mut self.rec));
        // keep the real frame: the efb is redrawn by the next one while the interpolated images show
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(
            self.efb.as_image_copy(),
            self.xfb.as_image_copy(),
            wgpu::Extent3d {
                width: self.efb_w * self.scale,
                height: EFB_HEIGHT * self.scale,
                depth_or_array_layers: 1,
            },
        );
        fepor_core::stall::time("gpu submit @2766", || self.queue.submit([enc.finish()]));
        match self.prev.replace(cur.clone()) {
            Some(prev) => {
                let started = Instant::now();
                let links = Rc::new(link_frames(&prev, &cur));
                self.interp_stats.add(&links, started.elapsed());
                // images of the last plan still waiting are dropped: the rhythm starts again
                if self.plan.take().is_some() {
                    self.carry = self.image_step();
                }
                self.plan = Some(Plan {
                    prev,
                    cur,
                    links,
                    copy: *c,
                    start: now,
                    period: self.period,
                    t: self.carry,
                });
                self.tick_plan();
            }
            None => {
                if let Some(p) = &mut self.presenter {
                    p.show(
                        &self.device,
                        &self.queue,
                        &self.xfb_view,
                        c,
                        self.overlay.as_mut(),
                    );
                }
            }
        }
    }

    /// The distance between two images of the plan, in guest frames: the whole multiplier's share (1/3 at
    /// x3), or with a frame rate asked for (`interpolation_target`) what gives that rate at the game's
    /// pace (144 images a second of a game drawing 60 frames a second: 1 / 2.4, so 2 or 3 images per frame).
    fn image_step(&self) -> f64 {
        let by_rate = if self.target_fps > 0 {
            1.0 / (self.target_fps as f64 * self.period.as_secs_f64())
        } else {
            1.0 / self.mult as f64
        };
        by_rate.clamp(1.0 / 8.0, 1.0)
    }

    /// Show the next image of the current plan once it is due (called often, from the guest's poll points).
    /// `Plan::t` is where in the guest frame (0 = the frame before, 1 = this one) the image is; what is left
    /// of a plan's last step carries into the next plan (`carry`), so that the images keep one rhythm.
    fn tick_plan(&mut self) {
        let Some(p) = &self.plan else { return };
        let step = self.image_step();
        let due = p.start + p.period.mul_f64((p.t - step).max(0.0));
        if Instant::now() < due {
            return;
        }
        let p = self.plan.take().expect("plan");
        self.stat_images += 1;
        // the guest may be in the middle of a frame: hand its work to the GPU first
        self.flush();
        if p.t < 1.0 - 1e-3 {
            self.show_interp(&p.prev, &p.cur, &p.links, p.t as f32, &p.copy);
        } else if let Some(pr) = &mut self.presenter {
            pr.show(
                &self.device,
                &self.queue,
                &self.xfb_view,
                &p.copy,
                self.overlay.as_mut(),
            );
        }
        let next = p.t + step;
        if next <= 1.0 + 1e-3 {
            self.plan = Some(Plan { t: next, ..p });
        } else {
            self.carry = next - 1.0;
        }
    }

    /// Draw the frame `cur` with every object `t` of the way from where it was in `prev`, and show it.
    fn show_interp(
        &mut self,
        prev: &[Rec],
        cur: &[Rec],
        links: &[(Option<usize>, interp::Link)],
        t: f32,
        c: &Picture,
    ) {
        self.use_alt = true;
        let before = draws_of(prev);
        let mut n = 0;
        for r in cur {
            match r {
                Rec::Clear {
                    color,
                    z,
                    color_update,
                    z_update,
                } => self.clear_pass(*color, *z, *color_update, *z_update),
                Rec::Pillars => self.black_pillars(),
                Rec::SideFill => self.side_fill_pass(),
                Rec::Draw(d) => {
                    let mut uniforms = d.uniforms;
                    let verts = match links[n] {
                        (Some(i), interp::Link::Moving) => {
                            interp::lerp(before[i].shape(), d.shape(), t)
                        }
                        (Some(i), interp::Link::Fade) => {
                            let (v, u) = interp::fade(before[i].shape(), d.shape(), t);
                            if let Ok(u) = u.try_into() {
                                uniforms = u;
                            }
                            v
                        }
                        _ => d.verts.clone(),
                    };
                    n += 1;
                    self.emit(d, &verts, &uniforms);
                }
            }
        }
        self.flush();
        self.use_alt = false;
        if let Some(p) = &mut self.presenter {
            p.show(
                &self.device,
                &self.queue,
                &self.alt_view,
                c,
                self.overlay.as_mut(),
            );
        }
        if self
            .dump
            .as_ref()
            .is_some_and(|d| self.frame % d.every == 0)
        {
            let (w, h) = (c.width, c.height);
            let (pw, ph, rgba) = if self.shows_plain() {
                self.read_alt = true;
                let rgba = self.read_efb(c.x, c.y, w, h);
                self.read_alt = false;
                (w * self.scale, h * self.scale, rgba)
            } else {
                self.read_filtered(c, true)
            };
            let rgb: Vec<u8> = rgba
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            let name = format!("frame_{:05}_t{:02}.png", self.frame, (t * 100.0) as u32);
            let path = self.dump.as_ref().expect("dump").dir.join(name);
            write_png(&path, pw, ph, png::ColorType::Rgb, &rgb);
        }
    }

    fn copy(&mut self, c: CopyEfb, ram: &[u8]) {
        if c.to_xfb {
            self.flush();
            self.present(&c);
        } else {
            // copy to texture: keep the pixels on the GPU, keyed by the destination address
            let (w, h) = (
                (c.width.min(EFB_WIDTH)).max(1),
                c.height.min(EFB_HEIGHT).max(1),
            );
            let (x, y) = (c.x.min(EFB_WIDTH - 1), c.y.min(EFB_HEIGHT - 1));
            let (w, h) = (w.min(EFB_WIDTH - x), h.min(EFB_HEIGHT - y));
            // the guest's columns start `pad` columns into the host's EFB
            let x = x + self.pad;
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("efb copy"),
                size: wgpu::Extent3d {
                    width: w * self.scale,
                    height: h * self.scale,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            self.end_pass();
            let efb = &self.efb;
            let enc = self
                .encoder
                .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
            enc.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: efb,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: x * self.scale,
                        y: y * self.scale,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: w * self.scale,
                    height: h * self.scale,
                    depth_or_array_layers: 1,
                },
            );
            let view = Rc::new(tex.create_view(&Default::default()));
            if c.format == 4 {
                // RGB565 has no alpha channel: what the game reads back is opaque, whatever alpha the draws
                // left in the EFB
                let enc = self
                    .encoder
                    .get_or_insert_with(|| self.device.create_command_encoder(&Default::default()));
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("opaque copy"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.alpha_one);
                pass.draw(0..3, 0..1);
            }
            self.efb_textures.retain(|t| t.addr != c.dest);
            let (tw, th) = if c.half_scale { (w / 2, h / 2) } else { (w, h) };
            // what main memory holds there now: if the game later writes a texture at that address, this
            // copy is no longer what the address means
            let ram_len = texture::image_size(c.format, tw, th);
            let a = c.dest as usize & 0x01FF_FFFF;
            let ram_fp = ram
                .get(a..a + ram_len)
                .map_or(0, |d| Self::fingerprint(d, ram_len));
            if self.trace_tex {
                eprintln!(
                    "efbcopy: frame {} dest {:08x} {tw}x{th} fmt {} len {ram_len} ram fp {ram_fp:x}",
                    self.frame, c.dest, c.format
                );
            }
            self.efb_textures.push(EfbTexture {
                tex,
                addr: c.dest,
                width: tw,
                height: th,
                view,
                ram_len,
                ram_fp,
            });
            if self.efb_textures.len() > 64 {
                self.efb_textures.remove(0);
            }
        }
        if self.trace_tex && self.tex_watch == Some(c.dest) {
            let px = self.read_efb(c.x + self.pad, c.y, c.width, c.height);
            let n = (px.len() / 4).max(1) as u64;
            let sum = |k: usize| px.chunks_exact(4).map(|p| p[k] as u64).sum::<u64>() / n;
            eprintln!(
                "efbcontent: frame {} dest {:08x} region {},{} {}x{} average r {} g {} b {} a {}",
                self.frame,
                c.dest,
                c.x,
                c.y,
                c.width,
                c.height,
                sum(0),
                sum(1),
                sum(2),
                sum(3)
            );
        }
        if c.clear {
            let cc = c.clear_color;
            self.clear_pass(
                [
                    cc[0] as f64 / 255.0,
                    cc[1] as f64 / 255.0,
                    cc[2] as f64 / 255.0,
                    cc[3] as f64 / 255.0,
                ],
                c.clear_z as f32 / 16_777_215.0,
                c.color_update || c.alpha_update,
                c.z_update,
            );
        }
    }
}

impl Sink for Renderer {
    fn tick(&mut self) {
        if self.plan.is_some() {
            let t = Instant::now();
            self.tick_plan();
            self.busy_interp += t.elapsed();
            self.tot_interp += t.elapsed();
        }
    }

    fn recycle(&mut self) -> Vec<fepor_gx::state::Vertex> {
        std::mem::take(&mut self.spare_verts)
    }

    fn peek_efb(&mut self, x: u32, y: u32, depth: bool) -> Option<u32> {
        if x >= EFB_WIDTH || y >= EFB_HEIGHT {
            return None;
        }
        let x = x + self.pad;
        let key = y << 16 | x | (depth as u32) << 31;
        if let Some(v) = self.peeks.get(&key) {
            return Some(*v);
        }
        self.flush();
        let s = self.scale;
        let v = if depth {
            let d = read_texel(&self.device, &self.queue, &self.depth, (x * s, y * s), true);
            // Depth32Float in 0..=1 -> the pixel engine's 24-bit Z
            (f32::from_le_bytes(d).clamp(0.0, 1.0) * 0xFF_FFFF as f32).round() as u32
        } else {
            let [r, g, b, a] =
                read_texel(&self.device, &self.queue, &self.efb, (x * s, y * s), false);
            u32::from_be_bytes([a, r, g, b])
        };
        self.peeks.insert(key, v);
        Some(v)
    }

    fn save_state(&mut self, w: &mut fepor_core::snap::W) {
        self.save_gpu_state(w);
    }

    fn load_state(&mut self, r: &mut fepor_core::snap::R, ram: &[u8]) {
        self.load_gpu_state(r, ram);
    }

    fn picture_hash(&mut self) -> Option<u64> {
        let px = self.read_efb(0, 0, self.efb_w, EFB_HEIGHT);
        Some(px.chunks_exact(8).fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
            (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x100_0000_01b3)
        }))
    }

    fn event(&mut self, event: Event, ram: &[u8], tluts: &Tluts) {
        let t = Instant::now();
        match event {
            Event::Draw(mut d) => {
                self.peeks.clear();
                fepor_core::stall::time("event draw", || self.draw(&d, ram, tluts));
                self.spare_verts = std::mem::take(&mut d.vertices);
            }
            Event::Copy(c) => {
                self.peeks.clear();
                fepor_core::stall::time("event copy", || self.copy(c, ram))
            }
            Event::Finish => {
                fepor_core::stall::time("event finish", || self.flush());
                self.hash_memo.clear();
            }
            Event::Token(_) => {}
        }
        self.busy_events += t.elapsed();
        self.tot_events += t.elapsed();
        if self.trace && self.busy_since.elapsed() >= Duration::from_secs(1) {
            eprintln!(
                "gx: guest thread per second: {} ms in draw/copy events, {} ms in interpolated images",
                self.busy_events.as_millis(),
                self.busy_interp.as_millis()
            );
            (self.busy_events, self.busy_interp, self.busy_since) =
                (Duration::ZERO, Duration::ZERO, Instant::now());
        }
    }
}

/// A converted GX texture kept for the next draw that needs the same one.
struct CachedTexture {
    view: Rc<wgpu::TextureView>,
    bytes: usize,
    /// The game frame of its last use.
    used: u64,
}

/// The converted textures kept between draws (RGBA8 bytes).
const TEXTURE_CACHE_BYTES: usize = 192 << 20;

/// What the statistics overlay needs from the renderer between two publications.
struct StatsState {
    frame_ms: std::collections::VecDeque<f32>,
    last_frame: Option<Instant>,
    cpu: sysstat::CpuSampler,
    gpu_busy_path: Option<PathBuf>,
    gpu_name: String,
    backend: String,
    /// Submission-to-completion time of the last batch of GPU work, in microseconds.
    gpu_latency_us: Arc<std::sync::atomic::AtomicU32>,
    /// Whether the device can time the scaling pass.
    timestamps: bool,
    at: Instant,
    frames: u32,
    shown: u64,
    events: Duration,
    interp: Duration,
    ax: u64,
    ai: u64,
}

impl StatsState {
    fn new(info: &wgpu::AdapterInfo, timestamps: bool) -> StatsState {
        use std::sync::atomic::Ordering::Relaxed;
        StatsState {
            frame_ms: Default::default(),
            last_frame: None,
            cpu: sysstat::CpuSampler::new(),
            gpu_busy_path: sysstat::gpu_busy_path(info.vendor, info.device),
            gpu_name: info.name.clone(),
            backend: format!("{:?}", info.backend),
            gpu_latency_us: Arc::new(Default::default()),
            timestamps,
            at: Instant::now(),
            frames: 0,
            shown: 0,
            events: Duration::ZERO,
            interp: Duration::ZERO,
            ax: fepor_core::stats::AX_FRAMES.load(Relaxed),
            ai: fepor_core::stats::AI_BUFFERS.load(Relaxed),
        }
    }
}

impl Renderer {
    /// One guest frame finished: update the frame-time history and, four times a second, publish a
    /// snapshot for the statistics overlay.
    fn stats_frame(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let (Some(overlay), true) = (&self.overlay, self.show_stats) else {
            return;
        };
        let now = Instant::now();
        let st = &mut self.stats;
        if let Some(l) = st.last_frame {
            if st.frame_ms.len() == 120 {
                st.frame_ms.pop_front();
            }
            st.frame_ms.push_back((now - l).as_secs_f32() * 1000.0);
        }
        st.last_frame = Some(now);
        st.frames += 1;
        // how long the GPU takes to finish what was submitted so far
        let (lat, t0) = (st.gpu_latency_us.clone(), now);
        self.queue.on_submitted_work_done(move || {
            lat.store(
                t0.elapsed().as_micros().min(u32::MAX as u128) as u32,
                Relaxed,
            )
        });
        let dt = st.at.elapsed();
        if dt < Duration::from_millis(250) {
            return;
        }
        let secs = dt.as_secs_f32();
        let shown = self.presenter.as_ref().map_or(0, |p| p.shown);
        let (ax, ai) = (
            fepor_core::stats::AX_FRAMES.load(Relaxed),
            fepor_core::stats::AI_BUFFERS.load(Relaxed),
        );
        let cpu = st.cpu.sample();
        let ms = |d: Duration| d.as_secs_f32() * 1000.0 / secs;
        if self.trace_stats {
            eprintln!(
                "stats: guest {:.1} fps, shown {:.1}/s, draws/frame {}, draw {:.0} ms/s, interp {:.0} ms/s, process CPU {:.0} %, AX {:.0}/s, AI {:.0}/s (200 = real time)",
                st.frames as f32 / secs,
                (shown - st.shown) as f32 / secs,
                self.draws,
                ms(self.tot_events - st.events),
                ms(self.tot_interp - st.interp),
                cpu.cpu_process.unwrap_or(0.0),
                (ax - st.ax) as f32 / secs,
                (ai - st.ai) as f32 / secs,
            );
        }
        overlay.shared().set_stats(fepor_overlay::StatsSnapshot {
            guest_fps: st.frames as f32 / secs,
            shown_fps: (shown - st.shown) as f32 / secs,
            display_hz: overlay.shared().display_hz(),
            frame_ms: st.frame_ms.iter().copied().collect(),
            draw_ms_per_s: ms(self.tot_events - st.events),
            interp_ms_per_s: ms(self.tot_interp - st.interp),
            draws_per_frame: self.draws as u32,
            cpu_process: cpu.cpu_process,
            rss_mib: cpu.rss_mib,
            threads: cpu.threads,
            gpu_busy: st.gpu_busy_path.as_deref().and_then(sysstat::read_gpu_busy),
            gpu_latency_ms: st.gpu_latency_us.load(Relaxed) as f32 / 1000.0,
            // 0 until a measurement came in (a plain frame dump has no scaling pass)
            scaling_gpu_ms: Some(self.post_us.load(Relaxed))
                .filter(|&us| st.timestamps && us > 0)
                .map(|us| us as f32 / 1000.0),
            gpu_name: st.gpu_name.clone(),
            backend: st.backend.clone(),
            target: (EFB_WIDTH * self.scale, EFB_HEIGHT * self.scale),
            ax_per_s: (ax - st.ax) as f32 / secs,
            ai_per_s: (ai - st.ai) as f32 / secs,
        });
        (
            st.at, st.frames, st.shown, st.events, st.interp, st.ax, st.ai,
        ) = (
            Instant::now(),
            0,
            shown,
            self.tot_events,
            self.tot_interp,
            ax,
            ai,
        );
    }
}

// ---- save states (ADR 0035) ------------------------------------------------------------------------------

/// Nearest-neighbour resize of an RGBA8 image (a state taken at another internal resolution).
fn resample(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((dw * dh * 4) as usize);
    for y in 0..dh {
        let sy = (y * sh / dh) as usize;
        for x in 0..dw {
            let sx = (x * sw / dw) as usize;
            let i = (sy * sw as usize + sx) * 4;
            out.extend_from_slice(&src[i..i + 4]);
        }
    }
    out
}

impl Renderer {
    /// Read several RGBA8 textures back with one submission and one wait.
    fn read_textures(&mut self, textures: &[(&wgpu::Texture, u32, u32)]) -> Vec<Vec<u8>> {
        let rows: Vec<u32> = textures.iter().map(|t| (t.1 * 4).div_ceil(256) * 256).collect();
        let sizes: Vec<u64> = textures
            .iter()
            .zip(&rows)
            .map(|(t, &r)| r as u64 * t.2 as u64)
            .collect();
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: sizes.iter().sum::<u64>().max(4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut offset = 0u64;
        for ((t, &row), &size) in textures.iter().zip(&rows).zip(&sizes) {
            enc.copy_texture_to_buffer(
                t.0.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(row),
                        rows_per_image: Some(t.2),
                    },
                },
                wgpu::Extent3d {
                    width: t.1,
                    height: t.2,
                    depth_or_array_layers: 1,
                },
            );
            offset += size;
        }
        fepor_core::stall::time("gpu submit @3302", || self.queue.submit([enc.finish()]));
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = fepor_core::stall::time("gpu readback @3305", || self.device.poll(wgpu::PollType::Wait));
        let data = slice.get_mapped_range();
        let mut out = Vec::new();
        let mut offset = 0usize;
        for ((t, &row), &size) in textures.iter().zip(&rows).zip(&sizes) {
            let mut px = Vec::with_capacity((t.1 * t.2 * 4) as usize);
            for y in 0..t.2 as usize {
                let a = offset + y * row as usize;
                px.extend_from_slice(&data[a..a + t.1 as usize * 4]);
            }
            out.push(px);
            offset += size as usize;
        }
        out
    }

    /// The picture a state needs that main memory does not hold: the EFB (colour; the depth buffer is
    /// not kept, the next frame starts with a clear) and the copies of it that textures are read from.
    fn save_gpu_state(&mut self, w: &mut fepor_core::snap::W) {
        self.flush();
        let s = self.scale;
        let mut list: Vec<(&wgpu::Texture, u32, u32)> =
            vec![(&self.efb, self.efb_w * s, EFB_HEIGHT * s)];
        list.extend(
            self.efb_textures
                .iter()
                .map(|t| (&t.tex, t.tex.width(), t.tex.height())),
        );
        // `read_textures` needs `&mut self`: copy out what it takes
        let list: Vec<(wgpu::Texture, u32, u32)> =
            list.into_iter().map(|(t, w, h)| (t.clone(), w, h)).collect();
        let refs: Vec<(&wgpu::Texture, u32, u32)> = list.iter().map(|(t, w, h)| (t, *w, *h)).collect();
        let px = self.read_textures(&refs);
        // the scale in the low byte, the EFB's extension in the rest (a state from before it reads as 0)
        w.u32(s | self.pad << 8);
        w.bytes(&px[0]);
        w.u32(self.efb_textures.len() as u32);
        for (t, px) in self.efb_textures.iter().zip(&px[1..]) {
            w.u32(t.addr);
            w.u32(t.width);
            w.u32(t.height);
            w.u32(t.tex.width());
            w.u32(t.tex.height());
            w.u64(t.ram_len as u64);
            w.u64(t.ram_fp);
            w.bytes(px);
        }
    }

    fn make_efb_copy(&mut self, w: u32, h: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb copy"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    }

    fn upload(&self, tex: &wgpu::Texture, w: u32, h: u32, px: &[u8]) {
        self.queue.write_texture(
            tex.as_image_copy(),
            px,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    fn load_gpu_state(&mut self, r: &mut fepor_core::snap::R, _ram: &[u8]) {
        // everything recorded for the old picture is void
        self.flush();
        self.plan = None;
        self.prev = None;
        self.rec.clear();
        self.draw_cache = None;
        self.pending_clear = None;
        self.hash_memo.clear();
        let s = self.scale;
        let saved = r.u32();
        let (saved_scale, saved_pad) = ((saved & 0xFF).max(1), saved >> 8);
        let efb = r.bytes();
        let (sw, sh) = (wide::efb_width(saved_pad) * saved_scale, EFB_HEIGHT * saved_scale);
        if efb.len() != (sw * sh * 4) as usize {
            r.failed = true;
            return;
        }
        // a state taken at another resolution or picture shape: resample, then move the guest's columns to
        // where this EFB has them (the extra columns repeat the picture's edge until the next frame)
        let (mw, dh) = (wide::efb_width(saved_pad) * s, EFB_HEIGHT * s);
        let dw = self.efb_w * s;
        let efb = if saved_scale == s {
            efb.to_vec()
        } else {
            resample(efb, sw, sh, mw, dh)
        };
        let efb = if saved_pad == self.pad {
            efb
        } else {
            wide::reframe(&efb, mw, dh, saved_pad * s, dw, self.pad * s)
        };
        self.upload(&self.efb, dw, dh, &efb);
        self.efb_textures.clear();
        for _ in 0..r.u32() {
            let (addr, width, height) = (r.u32(), r.u32(), r.u32());
            let (tw, th) = (r.u32(), r.u32());
            let (ram_len, ram_fp) = (r.u64() as usize, r.u64());
            let px = r.bytes();
            if r.failed || px.len() != (tw * th * 4) as usize || tw == 0 || th == 0 {
                r.failed = true;
                return;
            }
            // the copy was made at the saved resolution: its size follows the new one
            let (nw, nh) = ((tw * s / saved_scale).max(1), (th * s / saved_scale).max(1));
            let px = if saved_scale == s {
                px.to_vec()
            } else {
                resample(px, tw, th, nw, nh)
            };
            let tex = self.make_efb_copy(nw, nh);
            self.upload(&tex, nw, nh, &px);
            let view = Rc::new(tex.create_view(&Default::default()));
            self.efb_textures.push(EfbTexture {
                tex,
                addr,
                width,
                height,
                view,
                ram_len,
                ram_fp,
            });
        }
        self.tex_binds.clear();
    }
}
