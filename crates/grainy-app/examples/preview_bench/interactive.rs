//! Release diagnostics for the zero-copy device, real import settings and view scheduler.
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use grainy_app::worker::Worker;
use grainy_cms::Profile;
use grainy_core::{timing::preview_event, Settings};
use grainy_engine::Crop;

use super::{draw, elapsed, report};

/// Use the window's device limits, import settings, view-sized fit and shared-texture path.
/// Fence each frame before timing it. Optional byte fingerprints are outside the measured interval.
pub(super) fn interactive(path: &Path, profile: &Profile, case: &str, scratch: &Path) {
    use eframe::wgpu;
    use grainy_app::gpu_worker::SharedWgpu;
    use grainy_app::render::{PreviewJob, Renderer, Reply, Resolution};
    use std::hash::{DefaultHasher, Hash, Hasher};

    let (_, _, settings) = grainy_app::document::catalog::import::preview(path, &[]).expect("import settings");
    let settings = settings.expect("RAW import");
    if case == "source-check" {
        use grainy_engine::files::{load_full_preview, PreparedFull};
        let (original, metadata) = load_full_preview(path, &settings).expect("foreground original");
        let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build().unwrap();
        let prepared = pool.install(|| PreparedFull::load(path, &settings)).expect("read-ahead original");
        let (decoded, validated) = prepared.take_matching(path, &settings).expect("original still matches");
        assert_eq!(std::mem::discriminant(&*original), std::mem::discriminant(&*decoded));
        assert_eq!(metadata, validated);
        let (a, b) = (original.pixels(), decoded.pixels());
        assert_eq!(a.dim(), b.dim());
        assert!(a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()), "full-resolution decode differs");
        println!("# {} source samples bit-identical", a.len());
        drop(decoded);
        let start = Instant::now();
        drop(prepared);
        println!("# release prepared original: {:.2} ms", elapsed(start));
        return;
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .expect("display adapter");
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() }),
    )
    .expect("shared device");
    println!(
        "# {} {:?}, sharpen={} luma={} chroma={} exposure={}",
        adapter.get_info().name,
        adapter.get_info().backend,
        settings.f64("sharpen"),
        settings.f64("noise_luma"),
        settings.f64("noise_color"),
        settings.f64("exposure")
    );
    if case.starts_with("view-") {
        use eframe::egui_wgpu;
        let target_format = wgpu::TextureFormat::Rgba8Unorm;
        let renderer = egui_wgpu::Renderer::new(&device, target_format, Default::default());
        let state = egui_wgpu::RenderState {
            available_adapters: vec![adapter.clone()],
            adapter,
            device,
            queue,
            instance,
            target_format,
            renderer: Arc::new(eframe::egui::mutex::RwLock::new(renderer)),
        };
        view_latency(path, profile, settings, state, case, scratch);
        return;
    }
    let shared = SharedWgpu { adapter, device: device.clone(), queue };
    let mut worker = Worker::with_gpu_shared(true, Some(shared));
    worker.set_monitor(Some(profile.clone()));
    let (tx, rx) = mpsc::channel();
    worker.set_waker(Arc::new(move || {
        let _ = tx.send(());
    }));
    let mut job = PreviewJob {
        photo: 1,
        id: 0,
        path: path.to_owned(),
        settings,
        resolution: Resolution::Fit,
        crop: Crop::Cropped,
    };
    let mut request = |job: &mut PreviewJob, roi: Option<[f32; 4]>, queue_viewport: bool| {
        job.id += 1;
        worker.set_tile_roi(roi);
        worker.set_view_size((job.resolution == Resolution::Fit).then_some(1024));
        let renders = worker.preview_renders();
        let start = Instant::now();
        worker.preview(job.clone());
        if queue_viewport {
            while worker.preview_renders() == renders {
                assert!(elapsed(start) < 30_000.);
                std::thread::sleep(Duration::from_millis(1));
            }
            job.id += 1;
            worker.set_tile_roi(Some([0.35, 0.35, 0.65, 0.65]));
            worker.preview(job.clone());
        }
        loop {
            for reply in worker.poll() {
                match reply {
                    Reply::Frame(frame) if frame.id == job.id => {
                        device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU fence");
                        let ms = elapsed(start);
                        if queue_viewport {
                            println!("# completed viewport in {} worker render(s)", worker.preview_renders() - renders);
                        }
                        if std::env::var_os("GRAINY_BENCH_HASH").is_some() {
                            let mut hash = DefaultHasher::new();
                            frame.rgba().hash(&mut hash);
                            frame.clipping.hash(&mut hash);
                            frame.bins.hash(&mut hash);
                            frame.channels.hash(&mut hash);
                            println!("# frame {} {:016x}", job.id, hash.finish());
                        }
                        return (ms, frame);
                    }
                    Reply::Failed { message, .. } => panic!("{message}"),
                    _ => {}
                }
            }
            rx.recv_timeout(Duration::from_secs(180)).expect("worker timeout");
        }
    };
    let (open, fit) = request(&mut job, None, false);
    assert!(fit.gpu.is_some(), "expected shared GPU fit frame");
    report("fit first", vec![open]);
    if case == "zoom-after-fallback" {
        drop(fit);
        job.resolution = Resolution::Full;
        let (ms, whole) = request(&mut job, None, false);
        println!("# first whole GPU={}", whole.gpu.is_some());
        report("first whole zoom", vec![ms]);
        drop(whole);
        let second = std::env::args_os().nth(4).expect("second RAW");
        job.path = second.into();
        job.photo += 1;
        let (_, _, settings) = grainy_app::document::catalog::import::preview(&job.path, &[]).expect("second import");
        job.settings = settings.expect("second RAW settings");
        job.resolution = Resolution::Fit;
        let (_, next_fit) = request(&mut job, None, false);
        println!("# next fit GPU={}", next_fit.gpu.is_some());
        job.resolution = Resolution::Full;
        let (ms, next_full) = request(&mut job, None, false);
        assert_eq!(next_full.scale, 1.);
        println!("# next whole GPU={}", next_full.gpu.is_some());
        report("next photo whole zoom", vec![ms]);
    } else if case == "fallback-replay" {
        drop(fit);
        job.resolution = Resolution::Full;
        let (_, warm) = request(&mut job, None, false);
        assert!(warm.gpu.is_none(), "requires a RAW that triggers full-frame CPU fallback");
        let mut times = Vec::new();
        for _ in 0..5 {
            let (ms, frame) = request(&mut job, None, true);
            assert!(frame.gpu.is_none() && frame.tile_uv.is_none());
            assert!(
                frame.preview.rgba == warm.preview.rgba
                    && frame.clipping == warm.clipping
                    && frame.bins == warm.bins
                    && frame.channels == warm.channels,
                "queued CPU viewport differs from the original whole frame"
            );
            times.push(ms);
        }
        report("cached whole plus queued viewport", times);
    } else if matches!(case, "zoom" | "pan") {
        let (w, h) = fit.original;
        let (du, dv) = (512. / w as f32, 350. / h as f32);
        let roi = Some([0.5 - du, 0.5 - dv, 0.5 + du, 0.5 + dv]);
        let dwell = std::env::var("GRAINY_BENCH_DWELL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(dwell));
        job.resolution = Resolution::Full;
        let (time, full) = request(&mut job, roi, false);
        assert_eq!(full.scale, 1.);
        println!(
            "# sharp {}x{} gpu={} tile={:?}",
            full.preview.width,
            full.preview.height,
            full.gpu.is_some(),
            full.tile_uv
        );
        report("first sharp", vec![time]);
        if case == "pan" {
            assert!(full.tile_uv.is_some(), "requires a supported 1:1 viewport tile");
            drop(full);
            let mut times = Vec::new();
            for i in 0..9 {
                let x = 0.30 + 0.05 * i as f32;
                let roi = Some([x - du, 0.5 - dv, x + du, 0.5 + dv]);
                let (ms, tile) = request(&mut job, roi, false);
                assert!(tile.tile_uv.is_some() && tile.gpu.is_some());
                times.push(ms);
                if std::env::var_os("GRAINY_BENCH_HASH").is_some() {
                    println!("tile pixels {i} {}", gpu_digest(&tile));
                }
            }
            report("pan to sharp tile", times);
        }
    } else if case == "tile-check" {
        // Compare a tight 1:1 tile against the same original pixels in the wider tile, including its edges.
        let (w, h) = fit.original;
        job.resolution = Resolution::Full;
        let (dx, dy) = (640.min(w / 4), 448.min(h / 4));
        let tight = [w / 2 - dx, h / 2 - dy, w / 2 + dx, h / 2 + dy];
        let inner = [
            tight[0] as f32 / w as f32,
            tight[1] as f32 / h as f32,
            tight[2] as f32 / w as f32,
            tight[3] as f32 / h as f32,
        ];
        let outer = [inner[0] - 0.05, inner[1] - 0.05, inner[2] + 0.05, inner[3] + 0.05];
        let (_, wide) = request(&mut job, Some(outer), false);
        let (_, narrow) = request(&mut job, Some(inner), false);
        let origin = |f: &grainy_app::render::Frame| {
            let uv = f.tile_uv.expect("expected GPU tile");
            ((uv[0] * w as f32).round() as usize, (uv[1] * h as f32).round() as usize)
        };
        let (left, top) = origin(&wide);
        let (x, y) = origin(&narrow);
        let same_pixels = |a: &[u8], b: &[u8]| {
            for row in 0..narrow.preview.height {
                let offset = 4 * ((y - top + row) * wide.preview.width + x - left);
                let stride = 4 * narrow.preview.width;
                assert!(a[offset..offset + stride] == b[row * stride..(row + 1) * stride], "tile row {row} differs");
            }
        };
        same_pixels(&wide.rgba(), &narrow.rgba());
        for (low, high) in [(true, false), (false, true)] {
            let overlay = |f: &grainy_app::render::Frame| {
                let gp = f.gpu.as_ref().unwrap();
                let p = &gp.presented;
                let (mask, _) = gp.gpu.render_clip_overlay(&p.clip_bits, p.width, p.height, low, high).unwrap();
                gp.gpu.readback_texture_rgba(&mask, p.width, p.height).unwrap()
            };
            same_pixels(&overlay(&wide), &overlay(&narrow));
        }
        assert_eq!(wide.bins, narrow.bins);
        assert_eq!(wide.channels, narrow.channels);
        println!("identical tile pixels and both clipping overlays,{}", narrow.preview.width * narrow.preview.height);
    } else if case == "pixel-check" {
        let exposure = job.settings.f64("exposure");
        for delta in [0., -1.5, 0.37, 2.0] {
            job.settings.set("exposure", exposure + delta);
            let (_, frame) = request(&mut job, None, false);
            println!("pixels {delta:+} {}", gpu_digest(&frame));
        }
    } else {
        let exposure = job.settings.f64("exposure");
        for (label, count, gap) in [("idle exposure", 5, 1500), ("continuous exposure", 60, 0)] {
            let mut times = Vec::new();
            for i in 0..count {
                std::thread::sleep(Duration::from_millis(gap));
                job.settings.set("exposure", exposure + (i + 1) as f64 * 0.03);
                times.push(request(&mut job, None, false).0);
            }
            println!("# {label} throughput {:.2}/s", 1000. * count as f64 / times.iter().sum::<f64>());
            report(label, times);
        }
    }
}

fn gpu_digest(frame: &grainy_app::render::Frame) -> String {
    use sha2::{Digest, Sha256};
    let gp = frame.gpu.as_ref().expect("shared GPU result");
    let presented = &gp.presented;
    let mut digest = Sha256::new();
    digest.update(frame.rgba().as_ref());
    for bin in frame.bins.iter().flatten() {
        digest.update(bin.to_le_bytes());
    }
    for flag in frame.channels.0.into_iter().chain(frame.channels.1) {
        digest.update([u8::from(flag)]);
    }
    for (low, high) in [(true, false), (false, true)] {
        let (mask, _) = gp
            .gpu
            .render_clip_overlay(&presented.clip_bits, presented.width, presented.height, low, high)
            .expect("clipping overlay");
        digest.update(gp.gpu.readback_texture_rgba(&mask, presented.width, presented.height).unwrap());
    }
    format!("{:x}", digest.finalize())
}

/// Run the production view layout and request scheduler against a 60 Hz clock without a window.
/// The frame ID advances only when the UI registers the worker's completed texture.
fn view_latency(
    path: &Path,
    profile: &Profile,
    settings: Settings,
    state: eframe::egui_wgpu::RenderState,
    case: &str,
    scratch: &Path,
) {
    use eframe::{egui, wgpu};
    use grainy_app::{document::Document, paths::Arguments, render::Resolution, GrainyApp, Mode};
    let ctx = egui::Context::default();
    let args = Arguments { memory: true, offline: true, ..Default::default() };
    let mut app = GrainyApp::from_arguments_with_wgpu(&ctx, Some(state.clone()), args);
    let offscreen = state.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("headless editing view"),
        size: wgpu::Extent3d { width: 1920, height: 1080, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: state.target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = offscreen.create_view(&Default::default());
    // Sample only the photo. Record all copies in the normal draw submission and map once after timing.
    const STRIP: u64 = 512 * 4;
    let slot = std::cell::Cell::new(None::<u64>);
    let strips = state.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("offscreen exposure samples"),
        size: STRIP * 121,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let changed_strips = |count: u64, step: usize| {
        let bytes = strips.slice(..STRIP * count);
        let (tx, rx) = mpsc::channel();
        bytes.map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        state.device.poll(wgpu::PollType::wait_indefinitely()).expect("sample fence");
        rx.recv().unwrap().expect("map exposure samples");
        let mapped = bytes.get_mapped_range().expect("mapped exposure samples");
        let (rows, _) = mapped.as_chunks::<{ STRIP as usize }>();
        let changes = rows.windows(2).step_by(step).filter(|pair| pair[0] != pair[1]).count();
        drop(mapped);
        strips.unmap();
        changes
    };
    // Exercise the actual catalog's thumbnail store, neighbour prefetch and per-frame I/O.
    let catalog = grainy_catalog::Catalog::new(scratch.join("library")).expect("catalog");
    let icc_path = std::env::args_os().nth(2).expect("monitor ICC path");
    catalog
        .save_preference("display_color", &serde_json::json!({"mode":"manual","path":icc_path.to_string_lossy()}))
        .expect("catalog monitor profile");
    let mut paths = vec![path.to_owned()];
    if let Some(neighbour) = std::env::args_os().nth(4) {
        paths.push(neighbour.into());
    } else {
        assert_ne!(case, "view-switch", "second RAW required for photo switching");
    }
    let folder = scratch.join("photos");
    std::fs::create_dir(&folder).unwrap();
    for (index, src) in paths.iter_mut().enumerate() {
        let copy = folder.join(format!("{index}-{}", src.file_name().unwrap().to_string_lossy()));
        std::fs::copy(&*src, &copy).expect("copy benchmark input");
        *src = copy;
    }
    let imported = grainy_app::document::catalog::import::import_files(
        &catalog,
        &paths,
        &[folder],
        &Default::default(),
        &|_, _, _| {},
    )
    .expect("import");
    assert_eq!(imported.added.len(), paths.len(), "{:?}", imported.errors);
    let mut doc = grainy_app::document::catalog::CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let indices: Vec<_> = imported.added.iter().map(|id| doc.index_of(*id as u64).unwrap()).collect();
    doc.select(indices[0]);
    app.set_document(Box::new(doc));
    app.set_mode(Mode::Develop);
    app.renderer.set_monitor(Some(profile.clone()));
    let tick = Duration::from_secs_f64(1. / 60.);
    let mut next_tick = Instant::now();
    let mut frame = |app: &mut GrainyApp, events: Vec<egui::Event>| {
        let now = Instant::now();
        if now.saturating_duration_since(next_tick) >= tick {
            next_tick = now;
        }
        std::thread::sleep(next_tick.saturating_duration_since(now));
        next_tick += tick;
        let pointer = events.iter().find_map(|e| match e {
            egui::Event::PointerButton { pressed: true, .. } => Some("bench.pointer_press_ui"),
            egui::Event::PointerButton { pressed: false, .. } => Some("bench.pointer_release_ui"),
            _ => None,
        });
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920., 1080.))),
            events,
            ..Default::default()
        };
        let ui_span = pointer.map(grainy_core::timing::Span::new);
        if !input.events.is_empty() {
            preview_event("ui_input", app.frame().map_or(0, |f| f.id));
        }
        let old_id = app.frame().map(|f| f.id);
        let mut output = ctx.run_ui(input, |ui| app.show(ui));
        let updated = app.frame().filter(|f| Some(f.id) != old_id).map(|f| f.id);
        drop(ui_span);
        let zoom_button = (case == "view-button")
            .then(|| {
                output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == "1:1" => Some(t.visual_bounding_rect().center()),
                    _ => None,
                })
            })
            .flatten();
        let picture = case == "view-switch" && app.photo_rect().is_some_and(|rect| {
            output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(mesh)
                if mesh.vertices.len() == 4 && mesh.calc_bounds() == rect && mesh.texture_id != egui::TextureId::default()))
        });
        {
            let mut renderer = state.renderer.write();
            for (id, updates) in &output.textures_delta.set {
                for update in updates {
                    renderer.update_texture(&state.device, &state.queue, *id, update);
                }
            }
            let jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
            let screen = eframe::egui_wgpu::ScreenDescriptor {
                size_in_pixels: [1920, 1080],
                pixels_per_point: output.pixels_per_point,
            };
            if let Some(id) = updated {
                preview_event("draw", id);
            }
            draw(&state.device, &state.queue, &mut renderer, &view, &jobs, &screen, |encoder| {
                if let Some(index) = slot.take() {
                    let center = app.photo_rect().expect("visible photo").center();
                    encoder.copy_texture_to_buffer(
                        wgpu::TexelCopyTextureInfo {
                            origin: wgpu::Origin3d { x: center.x as u32 - 256, y: center.y as u32, z: 0 },
                            ..offscreen.as_image_copy()
                        },
                        wgpu::TexelCopyBufferInfo {
                            buffer: &strips,
                            layout: wgpu::TexelCopyBufferLayout { offset: index * STRIP, ..Default::default() },
                        },
                        wgpu::Extent3d { width: 512, height: 1, depth_or_array_layers: 1 },
                    );
                }
            });
            if let Some(id) = updated {
                preview_event("draw_fenced", id);
            }
            for id in &output.textures_delta.free {
                renderer.free_texture(id);
            }
        }
        output.textures_delta.clear();
        (zoom_button, picture)
    };
    let start = Instant::now();
    let opening = loop {
        let output = frame(&mut app, vec![]);
        assert!(elapsed(start) < 180_000., "opening timeout");
        if app.frame().is_some() && app.idle() {
            break output;
        }
    };
    let fit = app.frame().unwrap();
    assert_eq!(fit.photo, imported.added[0] as u64);
    assert_eq!(fit.gpu.is_some(), std::env::var("GRAINY_GPU").as_deref() != Ok("0"));
    assert_eq!(app.settings(), &settings, "the catalog must use the fresh RAW import settings");
    println!("# fit {}x{}", fit.preview.width, fit.preview.height);
    if matches!(case, "view-step" | "view-click" | "view-stroke") {
        let slider = egui::Id::unique(("adjustment", "exposure")).with("slider");
        let track = ctx.read_response(slider).expect("visible exposure slider").rect.shrink2(egui::vec2(4., 0.));
        let point = |fraction| track.left_center().lerp(track.right_center(), fraction);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        if case != "view-stroke" {
            let mut times = Vec::new();
            for i in 0..5 {
                let pos = point(if i % 2 == 0 { 0.40 } else { 0.60 });
                slot.set(Some(2 * i));
                frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
                std::thread::sleep(Duration::from_millis(1500));
                let id = app.frame().unwrap().id;
                let previous = app.settings().f64("exposure");
                slot.set(Some(2 * i + 1));
                let start = Instant::now();
                preview_event("input_press", id);
                frame(&mut app, vec![button(pos, true)]);
                assert_ne!(previous, app.settings().f64("exposure"));
                let mut held = true;
                while app.frame().unwrap().id == id {
                    slot.set(Some(2 * i + 1));
                    let events = if held && case == "view-click" {
                        held = false;
                        vec![button(pos, false)]
                    } else {
                        vec![]
                    };
                    frame(&mut app, events);
                    assert!(elapsed(start) < 30_000.);
                }
                times.push(elapsed(start));
                if held {
                    frame(&mut app, vec![button(pos, false)]);
                }
                while !app.idle() {
                    frame(&mut app, vec![]);
                    assert!(elapsed(start) < 180_000.);
                }
            }
            assert_eq!(changed_strips(10, 2), 5, "every exposure click must change picture pixels");
            report("exposure input to fenced draw", times);
        } else {
            let pos = point(0.15);
            frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
            slot.set(Some(0));
            frame(&mut app, vec![button(pos, true)]);
            let start = Instant::now();
            let mut previous = app.frame().unwrap().id;
            let mut updates = 0;
            let mut last_move = start;
            for i in 1..=120 {
                slot.set(Some(i));
                last_move = Instant::now();
                frame(&mut app, vec![egui::Event::PointerMoved(point(0.15 + 0.7 * i as f32 / 120.))]);
                let id = app.frame().unwrap().id;
                updates += usize::from(id != previous);
                previous = id;
            }
            let secs = start.elapsed().as_secs_f64();
            // Wait while still held. Releasing can trigger thumbnail and journal work.
            let mut settle = elapsed(last_move);
            let mut quiet = 0;
            while quiet < 3 {
                frame(&mut app, vec![]);
                let id = app.frame().unwrap().id;
                if id != previous {
                    settle = elapsed(last_move);
                    previous = id;
                    quiet = 0;
                } else if app.renderer.idle() {
                    quiet += 1;
                }
                assert!(elapsed(last_move) < 30_000.);
            }
            report("last move to final fenced update", vec![settle]);
            let changed = changed_strips(121, 1);
            println!("fenced drag updates/s,{:.2},{}", updates as f64 / secs, updates);
            println!("picture changes/s,{:.2},{}", changed as f64 / secs, changed);
            let held = std::env::var_os("GRAINY_BENCH_HASH").map(|_| gpu_digest(app.frame().unwrap()));
            frame(&mut app, vec![button(point(0.85), false)]);
            if let Some(held) = held {
                let released = Instant::now();
                while !app.idle() {
                    frame(&mut app, vec![]);
                    assert!(elapsed(released) < 180_000.);
                }
                assert_eq!(gpu_digest(app.frame().unwrap()), held, "release changed settled pixels or statistics");
                println!("settled drag pixels, clipping and statistics {held}");
            }
        }
        return;
    }
    let dwell = std::env::var("GRAINY_BENCH_DWELL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    std::thread::sleep(Duration::from_millis(dwell));
    let mut events = Vec::new();
    let mut start = Instant::now();
    if case == "view-switch" {
        let _selection = grainy_core::timing::Span::new("bench.select_photo");
        app.select_photo(indices[1]);
    } else if case == "view-button" {
        let pos = opening.0.expect("visible 1:1 toolbar button");
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&mut app, vec![egui::Event::PointerMoved(pos), button(true)]);
        start = Instant::now();
        events.push(button(false));
    } else if case == "view-key" {
        events.push(egui::Event::Key {
            key: egui::Key::Z,
            physical_key: Some(egui::Key::Z),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
    } else {
        app.run("view.zoom_toggle");
    }
    let mut first_picture = None;
    let mut visit = 0;
    let last_visit = if indices.len() == 2 { 3 } else { 1 };
    loop {
        let output = frame(&mut app, std::mem::take(&mut events));
        if first_picture.is_none() && output.1 {
            first_picture = Some(elapsed(start));
        }
        assert!(elapsed(start) < 180_000., "view timeout");
        if let Some(f) = app.frame() {
            let ready = if case == "view-switch" {
                f.photo == imported.added[1] as u64
            } else {
                f.resolution == Resolution::Full
            };
            if ready {
                let ready_ms = elapsed(start);
                if case != "view-switch" {
                    assert_eq!(f.scale, 1.0, "expected original photo pixels");
                }
                println!(
                    "# accepted {}x{}, gpu={} tile={:?}, worker={:.2} ms",
                    f.preview.width,
                    f.preview.height,
                    f.gpu.is_some(),
                    f.tile_uv,
                    f.millis
                );
                if let Some(status) = app.renderer.gpu_status().filter(|_| f.gpu.is_none()) {
                    println!("# GPU status {}", status.text);
                }
                let label = match visit {
                    1 => "repeat key",
                    2 => "neighbour key",
                    3 => "return to photo key",
                    _ => case,
                };
                report(label, vec![ready_ms]);
                if case == "view-switch" {
                    report("switch first picture", vec![first_picture.expect("selected photo drawn")]);
                }
                if std::env::var_os("GRAINY_BENCH_HASH").is_some() {
                    use std::hash::{DefaultHasher, Hash, Hasher};
                    let (w, h) = f.full_size;
                    let (left, top) = f.tile_uv.map_or((0, 0), |uv| {
                        ((uv[0] * w as f32).round() as usize, (uv[1] * h as f32).round() as usize)
                    });
                    let width = 512.min(f.preview.width);
                    let height = 384.min(f.preview.height);
                    let x = (w / 2).saturating_sub(left + width / 2).min(f.preview.width - width);
                    let y = (h / 2).saturating_sub(top + height / 2).min(f.preview.height - height);
                    let rgba = f.rgba();
                    let mut hash = DefaultHasher::new();
                    for row in y..y + height {
                        let offset = 4 * (row * f.preview.width + x);
                        rgba[offset..offset + width * 4].hash(&mut hash);
                    }
                    println!("# center {width}x{height} {:016x}", hash.finish());
                    let mut hash = DefaultHasher::new();
                    f.bins.hash(&mut hash);
                    f.channels.hash(&mut hash);
                    println!("# histogram and flags {:016x}", hash.finish());
                    if f.gpu.is_some() {
                        println!("# full photo, statistics and clipping {}", gpu_digest(f));
                    }
                }
                if case == "view-key" && visit < last_visit {
                    visit += 1;
                    frame(
                        &mut app,
                        vec![egui::Event::Key {
                            key: egui::Key::Z,
                            physical_key: Some(egui::Key::Z),
                            pressed: false,
                            repeat: false,
                            modifiers: Default::default(),
                        }],
                    );
                    app.run("view.fit");
                    while {
                        frame(&mut app, vec![]);
                        app.frame().unwrap().resolution != Resolution::Fit || !app.idle()
                    } {
                        assert!(elapsed(start) < 180_000.);
                    }
                    if visit >= 2 {
                        app.select_photo(indices[usize::from(visit == 2)]);
                        while {
                            frame(&mut app, vec![]);
                            !app.idle()
                        } {
                            assert!(elapsed(start) < 180_000.);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(dwell));
                    events.push(egui::Event::Key {
                        key: egui::Key::Z,
                        physical_key: Some(egui::Key::Z),
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    });
                    start = Instant::now();
                } else {
                    return;
                }
            }
        }
    }
}
