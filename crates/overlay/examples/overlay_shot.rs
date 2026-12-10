//! Draws the real settings overlay to a PNG without the game or a disc, for looking at a page:
//! `FEPOR_OVERLAY=controls cargo run -p fepor-overlay --example overlay_shot -- out.png [WxH]`.
//!
//! Takes the overlay's own variables (`FEPOR_OVERLAY`, `FEPOR_OVERLAY_PAD=dpdown,dpdown`, `FEPOR_OVERLAY_SECTIONS`,
//! `FEPOR_OVERLAY_SCROLL`, `FEPOR_OVERLAY_SIZE`) and one of its own: `OVERLAY_SHOT_SETUP=<n>` starts the guided
//! gamepad setup of a fake "Test pad" and gives it `n` inputs (20 ends it on the summary); `OVERLAY_SHOT_FAMILY=xbox|nintendo|playstation` picks the
//! button names (and the drawing).

use std::sync::{Arc, Mutex};

use fepor_core::settings::{path_in, Settings, SettingsHandle};
use fepor_input::{Controls, DeviceInfo};
use fepor_overlay::{Overlay, Shared};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "overlay.png".into());
    let (w, h) = std::env::args()
        .nth(2)
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
        })
        .unwrap_or((1280, 720));
    let dir = tempfile::tempdir().unwrap();
    let controls = Arc::new(Mutex::new(Controls::new(dir.path().join("input.toml"))));
    controls.lock().unwrap().device_added(DeviceInfo { id: 1, guid: "shot".into(), name: "Test pad".into() });
    let settings = SettingsHandle::new(Settings::default(), path_in(dir.path()));
    let shared = Shared::new(settings, controls.clone(), dir.path().into());
    shared.set_open(true);
    let mut overlay = Overlay::new(shared);

    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .expect("no GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("no device");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shot"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let script = std::env::var("FEPOR_OVERLAY_PAD").map_or(0, |v| v.split(',').count());
    let frames = 6 + 2 * script;
    for frame in 0..frames {
        if frame == 1 {
            let family = match std::env::var("OVERLAY_SHOT_FAMILY").as_deref() {
                Ok("xbox") => Some(fepor_input::GlyphSet::Xbox),
                Ok("nintendo") => Some(fepor_input::GlyphSet::Nintendo),
                Ok("playstation") => Some(fepor_input::GlyphSet::PlayStation),
                _ => None,
            };
            if let Some(f) = family {
                controls.lock().unwrap().set_glyphs(f);
            }
        }
        if frame == 2 {
            if let Some(n) = std::env::var("OVERLAY_SHOT_SETUP").ok().and_then(|v| v.parse::<usize>().ok()) {
                let mut c = controls.lock().unwrap();
                c.start_setup();
                for i in 0..n {
                    c.pad_input(1, &format!("extra{i}"), 1.0);
                    c.pad_input(1, &format!("extra{i}"), 0.0);
                }
            }
        }
        let mut enc = device.create_command_encoder(&Default::default());
        {
            // the game's picture stands behind: a flat dark one
            let _clear = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        overlay.paint(&device, &queue, &mut enc, &view, format, [w, h], 1.0);
        queue.submit([enc.finish()]);
        // egui scrolls smoothly: let its clock run between frames
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        size,
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    let _ = device.poll(wgpu::PollType::Wait);
    let data = buf.slice(..).get_mapped_range();
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        pixels.extend_from_slice(&data[y * row as usize..y * row as usize + (w * 4) as usize]);
    }
    let file = std::fs::File::create(&out).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&pixels).unwrap();
    println!("wrote {out} ({w}x{h}, {frames} frames)");
}
