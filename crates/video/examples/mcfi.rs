//! Spike for #43: motion-compensated frame interpolation on the final image (no engine knowledge),
//! to compare with the draw-replay interpolation of ADR 0019. Not used by the game.
//!
//! `cargo run --release -p fepor-video --example mcfi -- list.txt`, one job per line:
//! `A.png B.png OUT.png [GROUND_TRUTH.png]` (OUT is the image half way between A and B). Env:
//! `MCFI_UPSCALE=k` (nearest-neighbour upscale of the inputs, to time larger targets), `MCFI_ITERS=n`
//! (timing runs per job, default 20). Prints PSNR against the ground truth when given and per-pass GPU
//! time from timestamp queries.
use std::time::Instant;

const SHADER: &str = r#"
struct P { w: u32, h: u32, lw: u32, lh: u32 }
@group(0) @binding(0) var ta: texture_2d<f32>;
@group(0) @binding(1) var tb: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var<uniform> p: P;
@group(0) @binding(4) var<storage, read_write> vlo: array<vec2<i32>>;
@group(0) @binding(5) var<storage, read_write> vhi: array<vec2<i32>>;
@group(0) @binding(6) var out: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(7) var lo_a: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(8) var lo_b: texture_storage_2d<rgba8unorm, write>;

fn luma(c: vec4<f32>) -> f32 { return dot(c.rgb, vec3<f32>(0.299, 0.587, 0.114)); }
fn sa(q: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(ta, smp, q / vec2<f32>(textureDimensions(ta)), 0.0);
}
fn sb(q: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(tb, smp, q / vec2<f32>(textureDimensions(tb)), 0.0);
}

// 4x4 box downsample of both frames
@compute @workgroup_size(8, 8)
fn ds(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= p.lw || g.y >= p.lh) { return; }
    let q = vec2<f32>(g.xy) * 4.0 + vec2<f32>(2.0, 2.0);
    textureStore(lo_a, g.xy, sa(q));
    textureStore(lo_b, g.xy, sb(q));
}

var<workgroup> best: atomic<u32>;

// One workgroup per 8x8 block, one thread per candidate (strided). cost<<12 | candidate index.
@compute @workgroup_size(64)
fn coarse(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) t: u32) {
    // here ta/tb are the low-res frames (bound by the host)
    if (t == 0u) { atomicStore(&best, 0xffffffffu); }
    workgroupBarrier();
    let R = 8;
    let n = 2 * R + 1;
    for (var i = t; i < u32(n * n); i += 64u) {
        let v = vec2<f32>(f32(i32(i) % n - R), f32(i32(i) / n - R));
        var s = 0.0;
        for (var y = 0u; y < 8u; y++) {
            for (var x = 0u; x < 8u; x++) {
                let q = vec2<f32>(wg.xy * 8u + vec2<u32>(x, y)) + vec2<f32>(0.5, 0.5);
                s += abs(luma(sa(q - v * 0.5)) - luma(sb(q + v * 0.5)));
            }
        }
        let cost = u32(s * 1024.0) + u32((abs(v.x) + abs(v.y)) * 64.0);
        atomicMin(&best, (cost << 12u) | i);
    }
    workgroupBarrier();
    if (t == 0u) {
        let i = i32(atomicLoad(&best) & 0xfffu);
        let bw = (p.lw + 7u) / 8u;
        vlo[wg.y * bw + wg.x] = vec2<i32>(i % n - R, i / n - R);
    }
}

// Refine at full resolution around the coarse vectors of the block and its nearest neighbours.
@compute @workgroup_size(64)
fn fine(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) t: u32) {
    if (t == 0u) { atomicStore(&best, 0xffffffffu); }
    workgroupBarrier();
    let lbw = (p.lw + 7u) / 8u;
    let lbh = (p.lh + 7u) / 8u;
    // this block's centre in coarse blocks (a coarse block is 32 px wide)
    let cx = f32(wg.x * 8u + 4u) / 32.0 - 0.5;
    let cy = f32(wg.y * 8u + 4u) / 32.0 - 0.5;
    let x0 = i32(floor(cx)); let y0 = i32(floor(cy));
    let nx = clamp(select(x0, x0 + 1, fract(cx) >= 0.5), 0, i32(lbw) - 1);
    let ny = clamp(select(y0, y0 + 1, fract(cy) >= 0.5), 0, i32(lbh) - 1);
    let ox = clamp(i32(floor(cx + 0.5)), 0, i32(lbw) - 1);
    let oy = clamp(i32(floor(cy + 0.5)), 0, i32(lbh) - 1);
    let c0 = vlo[u32(oy) * lbw + u32(ox)] * 4;
    let c1 = vlo[u32(oy) * lbw + u32(nx)] * 4;
    let c2 = vlo[u32(ny) * lbw + u32(ox)] * 4;
    let r = 3;
    let m = 2 * r + 1;
    for (var i = t; i < u32(4 * m * m); i += 64u) {
        let ci = i / u32(m * m);
        let j = i32(i % u32(m * m));
        var c = vec2<i32>(0, 0);
        if (ci == 0u) { c = c0; } else if (ci == 1u) { c = c1; } else if (ci == 2u) { c = c2; }
        let vi = c + vec2<i32>(j % m - r, j / m - r);
        let v = vec2<f32>(vi);
        var s = 0.0;
        for (var y = 0u; y < 8u; y++) {
            for (var x = 0u; x < 8u; x++) {
                let q = vec2<f32>(wg.xy * 8u + vec2<u32>(x, y)) + vec2<f32>(0.5, 0.5);
                s += abs(luma(sa(q - v * 0.5)) - luma(sb(q + v * 0.5)));
            }
        }
        let d = vec2<f32>(vi - c0);
        let cost = u32(s * 1024.0) + u32((abs(d.x) + abs(d.y)) * 96.0);
        atomicMin(&best, (cost << 12u) | i);
    }
    workgroupBarrier();
    if (t == 0u) {
        let i = atomicLoad(&best) & 0xfffu;
        let ci = i / u32(m * m);
        let j = i32(i % u32(m * m));
        var c = vec2<i32>(0, 0);
        if (ci == 0u) { c = c0; } else if (ci == 1u) { c = c1; } else if (ci == 2u) { c = c2; }
        let bw = (p.w + 7u) / 8u;
        vhi[wg.y * bw + wg.x] = c + vec2<i32>(j % m - r, j / m - r);
    }
}

fn win_err(q: vec2<f32>, v: vec2<f32>) -> f32 {
    var s = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let o = vec2<f32>(f32(x), f32(y));
            s += abs(luma(sa(q + o - v * 0.5)) - luma(sb(q + o + v * 0.5)));
        }
    }
    return s / 9.0;
}

// Per pixel: pick the best of the own block's vector and its four neighbours' (overlapped block MC),
// average the two motion-compensated samples; where nothing matches (occlusion, fades, UI popping in)
// fall back to a plain blend of the two frames.
@compute @workgroup_size(8, 8)
fn interp(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= p.w || g.y >= p.h) { return; }
    let bw = (p.w + 7u) / 8u;
    let bh = (p.h + 7u) / 8u;
    let b = vec2<i32>(g.xy / 8u);
    let q = vec2<f32>(g.xy) + vec2<f32>(0.5, 0.5);
    var bv = vec2<f32>(0.0);
    let ze = win_err(q, vec2<f32>(0.0));
    var be = ze;
    for (var k = 0; k < 5; k++) {
        var d = vec2<i32>(0, 0);
        if (k == 1) { d = vec2<i32>(-1, 0); } else if (k == 2) { d = vec2<i32>(1, 0); }
        else if (k == 3) { d = vec2<i32>(0, -1); } else if (k == 4) { d = vec2<i32>(0, 1); }
        let bb = clamp(b + d, vec2<i32>(0), vec2<i32>(i32(bw) - 1, i32(bh) - 1));
        let v = vec2<f32>(vhi[u32(bb.y) * bw + u32(bb.x)]);
        // a moving vector must beat "no motion" clearly: flat or static areas stay exactly as they are
        if (all(v == vec2<f32>(0.0))) { continue; }
        let e = win_err(q, v) + 0.002 * f32(k) + 0.25 * ze + 0.004;
        if (e < be) { be = e; bv = v; }
    }
    var c = 0.5 * (sa(q - bv * 0.5) + sb(q + bv * 0.5));
    if (be > 0.08) {
        c = 0.5 * (sa(q) + sb(q));
    }
    textureStore(out, g.xy, vec4<f32>(c.rgb, 1.0));
}
"#;

fn be(i: u32, r: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding: i, resource: r }
}

fn load(path: &str, up: u32) -> (u32, u32, Vec<u8>) {
    let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut r = d.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let i = r.next_frame(&mut buf).unwrap();
    let (w, h) = (i.width as usize, i.height as usize);
    let ch = i.color_type.samples();
    let (uw, uh) = (w * up as usize, h * up as usize);
    let mut rgba = vec![255u8; uw * uh * 4];
    for y in 0..uh {
        for x in 0..uw {
            let s = ((y / up as usize) * w + x / up as usize) * ch;
            for c in 0..3 {
                rgba[(y * uw + x) * 4 + c] = buf[s + c.min(ch - 1)];
            }
        }
    }
    (uw as u32, uh as u32, rgba)
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mut s = 0f64;
    let mut n = 0f64;
    for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        for c in 0..3 {
            let d = p[c] as f64 - q[c] as f64;
            s += d * d;
            n += 1.0;
        }
    }
    10.0 * (255.0 * 255.0 / (s / n).max(1e-9)).log10()
}

fn main() {
    let list = std::fs::read_to_string(std::env::args().nth(1).expect("list file")).unwrap();
    let up: u32 = std::env::var("MCFI_UPSCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let iters: u32 = std::env::var("MCFI_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let ts = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))
    .unwrap();
    eprintln!("adapter {:?}, timestamps {ts}", adapter.get_info().name);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("mcfi"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let pipe = |entry: &str| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: None,
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        })
    };
    let (p_ds, p_coarse, p_fine, p_interp) = (pipe("ds"), pipe("coarse"), pipe("fine"), pipe("interp"));
    let smp = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    for line in list.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (w, h, a) = load(f[0], up);
        let (_, _, b) = load(f[1], up);
        let (lw, lh) = (w / 4, h / 4);
        let tex = |w: u32, h: u32, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
        };
        let up_use = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let lo_use = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let (ta, tb) = (tex(w, h, up_use), tex(w, h, up_use));
        for (t, d) in [(&ta, &a), (&tb, &b)] {
            queue.write_texture(
                t.as_image_copy(),
                d,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        let (la, lb) = (tex(lw, lh, lo_use), tex(lw, lh, lo_use));
        let out = tex(w, h, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC);
        let v = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (bw, bh) = (w.div_ceil(8), h.div_ceil(8));
        let (lbw, lbh) = (lw.div_ceil(8), lh.div_ceil(8));
        let vbuf = |n: u32| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: n as u64 * 8,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let (vlo, vhi) = (vbuf(lbw * lbh), vbuf(bw * bh));
        let params = [w, h, lw, lh];
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&ubuf, 0, bytemuck::cast_slice(&params));
        let (vta, vtb, vla, vlb, vout) = (v(&ta), v(&tb), v(&la), v(&lb), v(&out));
        let g_ds = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &p_ds.get_bind_group_layout(0),
            entries: &[
                be(0, wgpu::BindingResource::TextureView(&vta)),
                be(1, wgpu::BindingResource::TextureView(&vtb)),
                be(2, wgpu::BindingResource::Sampler(&smp)),
                be(3, ubuf.as_entire_binding()),
                be(7, wgpu::BindingResource::TextureView(&vla)),
                be(8, wgpu::BindingResource::TextureView(&vlb)),
            ],
        });
        let g_coarse = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &p_coarse.get_bind_group_layout(0),
            entries: &[
                be(0, wgpu::BindingResource::TextureView(&vla)),
                be(1, wgpu::BindingResource::TextureView(&vlb)),
                be(2, wgpu::BindingResource::Sampler(&smp)),
                be(3, ubuf.as_entire_binding()),
                be(4, vlo.as_entire_binding()),
            ],
        });
        let g_fine = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &p_fine.get_bind_group_layout(0),
            entries: &[
                be(0, wgpu::BindingResource::TextureView(&vta)),
                be(1, wgpu::BindingResource::TextureView(&vtb)),
                be(2, wgpu::BindingResource::Sampler(&smp)),
                be(3, ubuf.as_entire_binding()),
                be(4, vlo.as_entire_binding()),
                be(5, vhi.as_entire_binding()),
            ],
        });
        let g_interp = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &p_interp.get_bind_group_layout(0),
            entries: &[
                be(0, wgpu::BindingResource::TextureView(&vta)),
                be(1, wgpu::BindingResource::TextureView(&vtb)),
                be(2, wgpu::BindingResource::Sampler(&smp)),
                be(3, ubuf.as_entire_binding()),
                be(5, vhi.as_entire_binding()),
                be(6, wgpu::BindingResource::TextureView(&vout)),
            ],
        });
        let qs = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: None,
            ty: wgpu::QueryType::Timestamp,
            count: 8,
        });
        let qbuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let qread = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let period = queue.get_timestamp_period() as f64;
        let mut tot = [0f64; 4];
        let mut wall = 0f64;
        let readback = (w * 4).next_multiple_of(256);
        let rb = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: readback as u64 * h as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        for it in 0..iters.max(1) {
            let mut enc = device.create_command_encoder(&Default::default());
            let passes: [(&wgpu::ComputePipeline, &wgpu::BindGroup, u32, u32); 4] = [
                (&p_ds, &g_ds, lw.div_ceil(8), lh.div_ceil(8)),
                (&p_coarse, &g_coarse, lbw, lbh),
                (&p_fine, &g_fine, bw, bh),
                (&p_interp, &g_interp, w.div_ceil(8), h.div_ceil(8)),
            ];
            for (k, (pl, bg, x, y)) in passes.iter().enumerate() {
                let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: None,
                    timestamp_writes: ts.then_some(wgpu::ComputePassTimestampWrites {
                        query_set: &qs,
                        beginning_of_pass_write_index: Some(2 * k as u32),
                        end_of_pass_write_index: Some(2 * k as u32 + 1),
                    }),
                });
                cp.set_pipeline(pl);
                cp.set_bind_group(0, *bg, &[]);
                cp.dispatch_workgroups(*x, *y, 1);
            }
            if ts {
                enc.resolve_query_set(&qs, 0..8, &qbuf, 0);
                enc.copy_buffer_to_buffer(&qbuf, 0, &qread, 0, 64);
            }
            let last = it + 1 == iters.max(1);
            if last {
                enc.copy_texture_to_buffer(
                    out.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &rb,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(readback),
                            rows_per_image: None,
                        },
                    },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
            }
            let t0 = Instant::now();
            queue.submit([enc.finish()]);
            device.poll(wgpu::PollType::Wait).unwrap();
            if it > 0 || iters == 1 {
                wall += t0.elapsed().as_secs_f64() * 1e3;
            }
            if ts {
                let s = qread.slice(..);
                s.map_async(wgpu::MapMode::Read, |_| {});
                device.poll(wgpu::PollType::Wait).unwrap();
                let d = s.get_mapped_range();
                let q: &[u64] = bytemuck::cast_slice(&d);
                if it > 0 || iters == 1 {
                    for k in 0..4 {
                        tot[k] += (q[2 * k + 1] - q[2 * k]) as f64 * period / 1e6;
                    }
                }
                drop(d);
                qread.unmap();
            }
        }
        let n = if iters == 1 { 1.0 } else { (iters - 1) as f64 };
        let s = rb.slice(..);
        s.map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::Wait).unwrap();
        let d = s.get_mapped_range();
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            px[y * w as usize * 4..(y + 1) * w as usize * 4]
                .copy_from_slice(&d[y * readback as usize..y * readback as usize + w as usize * 4]);
        }
        drop(d);
        rb.unmap();
        let mut rgb = Vec::new();
        for c in px.chunks_exact(4) {
            rgb.extend_from_slice(&c[..3]);
        }
        let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(f[2]).unwrap()), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
        let mut msg = format!("{} {}x{} gpu ms ds {:.3} coarse {:.3} fine {:.3} interp {:.3} total {:.3} (wall {:.3})", f[2], w, h, tot[0] / n, tot[1] / n, tot[2] / n, tot[3] / n, tot.iter().sum::<f64>() / n, wall / n);
        if let Some(gt) = f.get(3) {
            let (_, _, g) = load(gt, up);
            let blend: Vec<u8> = a.iter().zip(&b).map(|(x, y)| ((*x as u16 + *y as u16) / 2) as u8).collect();
            msg += &format!(" | psnr vs gt: mcfi {:.2} dB, blend {:.2} dB, repeat-A {:.2} dB", psnr(&px, &g), psnr(&blend, &g), psnr(&a, &g));
        }
        println!("{msg}");
    }
}
