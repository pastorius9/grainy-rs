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
    let required_features = if std::env::var("GRAINY_BENCH_GPU_TIME").as_deref() == Ok("1") {
        adapter.features() & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
    } else {
        wgpu::Features::empty()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: adapter.limits(),
        required_features,
        ..Default::default()
    }))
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
        let target_format = wgpu::TextureFormat::Bgra8Unorm;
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
        view_latency(path, settings, state, case, scratch);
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
                    println!("tile pixels {i} {}", frame_digest(&tile));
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
            println!("pixels {delta:+} {}", frame_digest(&frame));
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

fn frame_digest(frame: &grainy_app::render::Frame) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(frame.rgba().as_ref());
    for bin in frame.bins.iter().flatten() {
        digest.update(bin.to_le_bytes());
    }
    for flag in frame.channels.0.into_iter().chain(frame.channels.1) {
        digest.update([u8::from(flag)]);
    }
    let Some(gp) = &frame.gpu else {
        digest.update(&frame.clipping);
        return format!("{:x}", digest.finalize());
    };
    let presented = &gp.presented;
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
fn view_latency(path: &Path, settings: Settings, state: eframe::egui_wgpu::RenderState, case: &str, scratch: &Path) {
    use eframe::{egui, wgpu};
    use grainy_app::{paths::Arguments, render::Resolution, GrainyApp, Mode};
    let ctx = egui::Context::default();
    let (wake, repaints) = mpsc::channel();
    ctx.set_request_repaint_callback(move |request| {
        if request.viewport_id == egui::ViewportId::ROOT {
            if let Some(at) = Instant::now().checked_add(request.delay) {
                let _ = wake.send((request.current_cumulative_pass_nr, at, request.delay));
            }
        }
    });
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
    if case == "view-tour" {
        paths = paths.iter().cycle().take(30).cloned().collect();
    } else if case == "view-export" {
        let folder = std::env::args_os().nth(5).expect("folder with ten RAWs");
        paths.extend(std::fs::read_dir(folder).unwrap().flatten().map(|f| f.path()).filter(|p| p.is_file()));
        let mut seen = std::collections::HashSet::new();
        paths.retain(|p| seen.insert(p.clone()));
        assert_eq!(paths.len(), 10);
    }
    let folder = scratch.join("photos");
    std::fs::create_dir(&folder).unwrap();
    for (index, src) in paths.iter_mut().enumerate() {
        let copy = folder.join(format!("{index}-{}", src.file_name().unwrap().to_string_lossy()));
        std::fs::copy(&*src, &copy).expect("copy benchmark input");
        *src = copy;
    }
    if std::env::var_os("GRAINY_BENCH_WATCH").is_some() {
        catalog.save_preference("watch_folders", &serde_json::json!([folder])).unwrap();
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
    drop(catalog);
    let args = Arguments { library: Some(scratch.join("library")), offline: true, ..Default::default() };
    grainy_app::session_state::lock_library(&args).expect("scratch library lock");
    let mut prefs = grainy_platform::Preferences::new(scratch.join("app/settings.json"));
    prefs.save_language("en").unwrap();
    prefs.save("rs_version_seen", grainy_platform::json::Value::Str(env!("CARGO_PKG_VERSION").into())).unwrap();
    prefs.save("update_check", grainy_platform::json::Value::Bool(true)).unwrap();
    let mut app = GrainyApp::from_arguments_with_wgpu(&ctx, Some(state.clone()), args);
    #[cfg(feature = "zoom-diagnostics")]
    app.state::<grainy_app::display::SimulatedActiveWindow>();
    let mut host = eframe::Frame::_new_kittest();
    let tick = Duration::from_secs_f64(1. / 60.);
    let clock = Instant::now();
    let mut next_tick = clock;
    let preset_rows = std::cell::RefCell::new(Vec::<(String, egui::Pos2)>::new());
    let viewport = std::cell::Cell::new((1920., 1080., 1.));
    let inactive = std::env::var("GRAINY_BENCH_INACTIVE").unwrap_or_default();
    let minimized = std::cell::Cell::new(inactive == "minimized");
    let focused = std::cell::Cell::new(inactive != "unfocused");
    let mut probe_rgb = std::env::var_os("GRAINY_BENCH_POINTER").is_some();
    let mut first_rgb = None;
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
        let (width, height, scale) = viewport.get();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width / scale, height / scale))),
            events,
            time: Some(clock.elapsed().as_secs_f64()),
            focused: focused.get(),
            ..Default::default()
        };
        let root = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
        root.native_pixels_per_point = Some(scale);
        root.minimized = Some(minimized.get());
        root.inner_rect = input.screen_rect;
        root.outer_rect = input.screen_rect;
        root.monitor_size = Some(egui::vec2(width / scale, height / scale));
        root.focused = Some(input.focused);
        let ui_span = pointer.map(grainy_core::timing::Span::new);
        if !input.events.is_empty() {
            preview_event("ui_input", app.frame().map_or(0, |f| f.id));
        }
        let old_id = app.frame().map(|f| f.id);
        eframe::App::raw_input_hook(app, &ctx, &mut input);
        if minimized.get() && inactive == "minimize-after-ready" {
            let _ = ctx.run_logic(&input, |ctx| eframe::App::logic(app, ctx, &mut host));
            return (None, false);
        }
        let mut output = ctx.run_ui(input, |ui| {
            eframe::App::logic(app, ui.ctx(), &mut host);
            eframe::App::ui(app, ui, &mut host);
        });
        if probe_rgb {
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let value = &text.galley.job.text;
                    if value.starts_with("R ") && value.contains("%  G ") {
                        if let Some(first) = &first_rgb {
                            if value != first {
                                eprintln!("# sampled RGB changed {first} -> {value}");
                                probe_rgb = false;
                            }
                        } else {
                            first_rgb = Some(value.clone());
                        }
                        break;
                    }
                }
            }
        }
        if case == "view-hover" {
            let mut rows = preset_rows.borrow_mut();
            rows.clear();
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    let pos = t.visual_bounding_rect().center();
                    if pos.x < 350. && shape.clip_rect.contains(pos) {
                        rows.push((t.galley.job.text.clone(), pos));
                    }
                }
            }
        }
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
    let first_draw = std::env::var_os("GRAINY_BENCH_FROM_FIRST").is_some();
    let start = Instant::now();
    while app.document().index_of(imported.added[0] as u64).is_none() {
        frame(&mut app, vec![]);
        assert!(elapsed(start) < 60_000., "catalog listing");
    }
    let indices: Vec<_> = imported.added.iter().map(|id| app.document().index_of(*id as u64).unwrap()).collect();
    app.select_photo(indices[0]);
    app.set_mode(Mode::Develop);
    let opening = loop {
        let output = frame(&mut app, vec![]);
        assert!(elapsed(start) < 180_000., "opening timeout");
        if app.frame().is_some() && (first_draw || app.idle()) {
            break output;
        }
    };
    let fit = app.frame().unwrap();
    assert_eq!(fit.photo, imported.added[0] as u64);
    assert_eq!(fit.gpu.is_some(), std::env::var("GRAINY_GPU").as_deref() != Ok("0"));
    assert_eq!(app.settings(), &settings, "the catalog must use the fresh RAW import settings");
    println!("# fit {}x{}", fit.preview.width, fit.preview.height);
    let dwell = std::env::var("GRAINY_BENCH_DWELL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let dwell = Duration::from_millis(dwell);
    if case == "view-idle" {
        let id = fit.id;
        wait_at_fit(&mut app, &mut frame, dwell, &repaints);
        if inactive == "ai" {
            let service = app.state::<grainy_app::ai::AiState>().connection.as_ref().unwrap().service.clone();
            let job = service.new_job("zoom-diagnostic", 1);
            preview_event("bench_ai_busy", id);
            frame(&mut app, vec![]);
            wait_at_fit(&mut app, &mut frame, dwell, &repaints);
            assert!(job.running());
            service.end_job(&job, "done", None, None);
            preview_event("bench_ai_done", id);
            frame(&mut app, vec![]);
        }
        if inactive == "minimize-after-ready" {
            minimized.set(true);
            frame(&mut app, vec![]);
            preview_event("bench_minimized", id);
        }
        preview_event("idle_sample_start", id);
        wait_at_fit(&mut app, &mut frame, Duration::from_secs(8), &repaints);
        preview_event("idle_sample_end", id);
        return;
    }
    if case == "view-export" {
        app.document_mut().select_all();
        let folder = scratch.join("exported");
        std::fs::create_dir(&folder).unwrap();
        wait_at_fit(&mut app, &mut frame, dwell, &repaints);
        let start = Instant::now();
        app.start_export(grainy_app::export::ExportOptions {
            folder: folder.to_string_lossy().into_owned(),
            ..Default::default()
        });
        while app.exporting() {
            frame(&mut app, vec![]);
            std::thread::sleep(Duration::from_millis(80));
            assert!(elapsed(start) < 900_000.);
        }
        let duration = elapsed(start);
        let mut files: Vec<_> = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(files.len(), 10);
        report("ten raw export", vec![duration]);
        if std::env::var_os("GRAINY_BENCH_HASH").is_some() {
            use sha2::{Digest, Sha256};
            files.sort();
            for path in files {
                let rgb = image::open(&path).expect("decode exported JPEG").into_rgb8();
                println!(
                    "# exported pixels {} {:x}",
                    path.file_name().unwrap().to_string_lossy(),
                    Sha256::digest(rgb.as_raw())
                );
            }
        }
        return;
    }
    if case == "view-hover" {
        app.set_foldout("presets", true);
        app.state::<grainy_app::commands::presets::PresetState>().open.insert("others".into());
        frame(&mut app, vec![]);
        let names = ["Soft daylight", "Amber film", "Crisp landscape"].map(grainy_app::text::tr);
        let mut position = None;
        for _ in 0..40 {
            position = preset_rows.borrow().iter().find(|(name, _)| names.contains(name)).cloned();
            if position.is_some() {
                break;
            }
            let tree = preset_rows
                .borrow()
                .iter()
                .find(|(name, _)| name.ends_with(')') && name.contains(" ("))
                .map(|(_, p)| *p)
                .expect("visible preset tree folder");
            frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(tree),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Trackpad,
                        delta: egui::vec2(0., -65.),
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        position.expect("visible preset");
        // Let wheel smoothing finish before reading the target row for each hover.
        for _ in 0..36 {
            frame(&mut app, vec![egui::Event::PointerMoved(egui::pos2(900., 400.))]);
        }
        frame(&mut app, vec![egui::Event::PointerMoved(egui::pos2(900., 400.))]);
        let start = Instant::now();
        while !app.idle() {
            frame(&mut app, vec![]);
            assert!(elapsed(start) < 60_000.);
        }
        wait_at_fit(&mut app, &mut frame, dwell, &repaints);
        let (name, pos) = preset_rows
            .borrow()
            .iter()
            .find(|(name, _)| names.contains(name))
            .cloned()
            .expect("settled visible preset");
        println!("# hovered preset {name}");
        let previous = app.frame().unwrap().id;
        let start = Instant::now();
        frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
        while app.frame().unwrap().id == previous {
            frame(&mut app, vec![]);
            assert!(elapsed(start) < 30_000., "hover must produce a new frame");
        }
        let sample = elapsed(start);
        assert_eq!(app.settings(), &settings);
        report("hover", vec![sample]);
        return;
    }
    if case == "view-tour" {
        let mut times = Vec::new();
        let start = Instant::now();
        for &index in indices.iter().skip(1).chain(indices.first()) {
            wait_at_fit(&mut app, &mut frame, dwell, &repaints);
            let step = Instant::now();
            app.select_photo(index);
            frame(&mut app, vec![]);
            if dwell >= Duration::from_secs(1) {
                while !app.idle() {
                    frame(&mut app, vec![]);
                    assert!(elapsed(step) < 60_000.);
                }
            }
            times.push(elapsed(step));
        }
        while !app.idle() {
            frame(&mut app, vec![]);
            assert!(elapsed(start) < 300_000.);
        }
        println!("# switch samples {times:?}");
        report("switch action", times);
        report("tour elapsed", vec![elapsed(start)]);
        return;
    }
    if matches!(case, "view-step" | "view-delay-step" | "view-click" | "view-stroke") {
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
                if case != "view-delay-step" {
                    slot.set(Some(2 * i));
                    frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
                }
                wait_at_fit(
                    &mut app,
                    &mut frame,
                    if case == "view-delay-step" { dwell } else { Duration::from_millis(1500) },
                    &repaints,
                );
                let id = app.frame().unwrap().id;
                let previous = app.settings().f64("exposure");
                slot.set(Some(2 * i + 1));
                let start = Instant::now();
                preview_event("input_press", id);
                frame(&mut app, vec![egui::Event::PointerMoved(pos), button(pos, true)]);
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
            if case != "view-delay-step" {
                assert_eq!(changed_strips(10, 2), 5, "every exposure click must change picture pixels");
            }
            println!("# slider samples {times:?}");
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
                } else if app.idle() {
                    quiet += 1;
                }
                assert!(elapsed(last_move) < 30_000.);
            }
            report("last move to final fenced update", vec![settle]);
            let changed = changed_strips(121, 1);
            println!("fenced drag updates/s,{:.2},{}", updates as f64 / secs, updates);
            println!("picture changes/s,{:.2},{}", changed as f64 / secs, changed);
            let held = std::env::var_os("GRAINY_BENCH_HASH").map(|_| frame_digest(app.frame().unwrap()));
            frame(&mut app, vec![button(point(0.85), false)]);
            if let Some(held) = held {
                let released = Instant::now();
                while !app.idle() {
                    frame(&mut app, vec![]);
                    assert!(elapsed(released) < 180_000.);
                }
                assert_eq!(frame_digest(app.frame().unwrap()), held, "release changed settled pixels or statistics");
                println!("settled drag pixels, clipping and statistics {held}");
            }
        }
        return;
    }
    wait_at_fit(&mut app, &mut frame, dwell, &repaints);
    if matches!(case, "view-zoom-pan" | "view-zoom-slider" | "view-zoom-fit-zoom") {
        let key_z = |pressed| egui::Event::Key {
            key: egui::Key::Z,
            physical_key: Some(egui::Key::Z),
            pressed,
            repeat: false,
            modifiers: Default::default(),
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        if case == "view-zoom-fit-zoom" {
            let seq_start = Instant::now();
            let pre_z1_id = app.frame().map_or(0, |f| f.id);
            frame(&mut app, vec![key_z(true)]);
            // Switch back to Fit on the very next frame while decode/check is in flight.
            app.run("view.fit");
            frame(&mut app, vec![key_z(false)]);
            let mut fit_seen_between = false;
            for _ in 0..5 {
                frame(&mut app, vec![]);
                if app.frame().is_some_and(|f| f.resolution == Resolution::Fit && f.id > pre_z1_id) {
                    fit_seen_between = true;
                }
            }
            let span_ms = elapsed(seq_start);
            let pre_z2_id = app.frame().map_or(0, |f| f.id);
            let last_z_start = Instant::now();
            frame(&mut app, vec![key_z(true)]);
            let mut released = false;
            loop {
                if let Some(f) = app.frame().filter(|f| f.resolution == Resolution::Full && f.id > pre_z2_id) {
                    let ready_ms = elapsed(last_z_start);
                    assert_eq!(f.scale, 1.0, "expected original photo pixels");
                    println!(
                        "# z-fit-z span={span_ms:.2} ms fit_between={fit_seen_between} accepted {}x{}, gpu={} tile={:?}, worker={:.2} ms",
                        f.preview.width,
                        f.preview.height,
                        f.gpu.is_some(),
                        f.tile_uv,
                        f.millis
                    );
                    report("last z to sharp", vec![ready_ms]);
                    return;
                }
                assert!(elapsed(last_z_start) < 180_000., "view-zoom-fit-zoom timeout");
                let ev = if !released {
                    released = true;
                    vec![key_z(false)]
                } else {
                    vec![]
                };
                frame(&mut app, ev);
            }
        }
        let (drag_start_pos, drag_end_pos) = if case == "view-zoom-pan" {
            let rect = app.photo_rect().expect("visible photo");
            let dx = rect.width() * 0.12;
            let dy = (rect.height() * 0.08).min(60.0);
            (egui::pos2(rect.right() - dx, rect.center().y - dy), egui::pos2(rect.left() + dx, rect.center().y + dy))
        } else {
            let slider = egui::Id::unique(("adjustment", "exposure")).with("slider");
            let track = ctx.read_response(slider).expect("visible exposure slider").rect.shrink2(egui::vec2(4., 0.));
            (track.left_center().lerp(track.right_center(), 0.35), track.left_center().lerp(track.right_center(), 0.80))
        };
        const STEPS: usize = 30;
        let z_start = Instant::now();
        let mut first_sharp_ms: Option<f64> = None;
        let mut record_first = |app: &GrainyApp| {
            if first_sharp_ms.is_none() && app.frame().is_some_and(|f| f.resolution == Resolution::Full) {
                first_sharp_ms = Some(elapsed(z_start));
            }
        };
        // Frame 0: press Z.
        frame(&mut app, vec![key_z(true)]);
        record_first(&app);
        // Frame 1 (next frame): begin pointer drag immediately.
        frame(&mut app, vec![key_z(false), egui::Event::PointerMoved(drag_start_pos), button(drag_start_pos, true)]);
        record_first(&app);
        for step in 1..=STEPS {
            let pos = drag_start_pos.lerp(drag_end_pos, step as f32 / STEPS as f32);
            frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
            record_first(&app);
        }
        let drag_end = Instant::now();
        frame(&mut app, vec![button(drag_end_pos, false)]);
        record_first(&app);
        let mut last_full_id = app.frame().filter(|f| f.resolution == Resolution::Full).map(|f| f.id);
        let mut final_sharp_ms = last_full_id.map(|_| elapsed(drag_end));
        let mut quiet = 0;
        while quiet < 3 {
            frame(&mut app, vec![]);
            record_first(&app);
            if let Some(f) = app.frame().filter(|f| f.resolution == Resolution::Full) {
                if Some(f.id) != last_full_id {
                    last_full_id = Some(f.id);
                    final_sharp_ms = Some(elapsed(drag_end));
                    quiet = 0;
                } else if app.idle() {
                    quiet += 1;
                }
            }
            assert!(elapsed(z_start) < 180_000., "{case} timeout");
        }
        let final_frame = app.frame().expect("settled sharp frame");
        assert_eq!(final_frame.resolution, Resolution::Full);
        assert_eq!(final_frame.scale, 1.0, "expected original photo pixels");
        if case == "view-zoom-slider" {
            assert!(
                (app.settings().f64("exposure") - settings.f64("exposure")).abs() > 0.05,
                "slider drag must change exposure"
            );
        }
        println!(
            "# {case} accepted {}x{}, gpu={} tile={:?}, exposure={:.2}, worker={:.2} ms",
            final_frame.preview.width,
            final_frame.preview.height,
            final_frame.gpu.is_some(),
            final_frame.tile_uv,
            app.settings().f64("exposure"),
            final_frame.millis
        );
        report("z to first sharp", vec![first_sharp_ms.expect("first sharp frame")]);
        report("drag end to final sharp", vec![final_sharp_ms.expect("final sharp frame")]);
        return;
    }
    // The driver can deliver input on an observed worker event without changing its scheduler.
    let on_signal = std::env::var_os("GRAINY_BENCH_INPUT_SIGNAL").is_some();
    if on_signal {
        let mut signal = String::new();
        assert!(std::io::stdin().read_line(&mut signal).unwrap() > 0, "missing benchmark input signal");
    }
    if inactive == "brief-focus" {
        focused.set(false);
        frame(&mut app, vec![]);
        frame(&mut app, vec![egui::Event::PointerMoved(egui::pos2(30., 120.))]);
        focused.set(true);
        frame(&mut app, vec![]);
    }
    let change = std::env::var("GRAINY_BENCH_MUTATION").ok();
    if let Some(change) = change.as_deref() {
        let previous_display = grainy_app::display::revision(&app);
        preview_event("bench_change", app.frame().unwrap().id);
        match change {
            "source" => {
                // Both inputs were copied into the private scratch tree above.
                std::fs::copy(&paths[1], &paths[0]).expect("replace scratch RAW");
            }
            "before" => app.set_before(true),
            "clipping" => app.set_clipping(true),
            "proof" => {
                app.run("view.soft_proof");
                assert!(app.soft_proof().enabled);
            }
            "profile" => {
                let alternate = Path::new(&icc_path).with_file_name("Display_P3.icc");
                assert!(alternate.is_file(), "Display P3 validation profile is required");
                grainy_app::display::configure(&mut app, "manual", &alternate.to_string_lossy()).unwrap();
            }
            "resize" => viewport.set((1632., 960., 1.)),
            "scale" => viewport.set((1920., 1080., 1.25)),
            "preset" => grainy_app::commands::presets::apply(&mut app, "Soft daylight"),
            "edit" | "crop" | "rotation" | "mask" => {
                let (key, value) = match change {
                    "edit" => ("exposure", serde_json::json!(-0.4)),
                    "crop" => ("crop", serde_json::json!([0.09, 0.11, 0.87, 0.91])),
                    "rotation" => ("rotation", serde_json::json!(1)),
                    _ => (
                        "masks",
                        serde_json::json!([{"enabled":true,"components":[{"type":"linear","points":[[0.2,0.4],[0.7,0.5]]}],"adjustments":{"exposure":0.4}}]),
                    ),
                };
                app.edit_state_mut().set(key, value);
                app.edit_state_mut().commit("bench");
            }
            _ => panic!("unknown viewport validation action"),
        }
        let start = Instant::now();
        loop {
            frame(&mut app, vec![]);
            if app.idle() && (change != "profile" || grainy_app::display::revision(&app) > previous_display) {
                break;
            }
            assert!(elapsed(start) < 180_000.);
        }
    }
    if std::env::var_os("GRAINY_BENCH_FIT_HASH").is_some() {
        let f = app.frame().expect("settled Fit frame");
        assert_eq!(f.resolution, Resolution::Fit);
        println!("# fit photo, statistics and clipping {}", frame_digest(f));
    }
    let mut events = Vec::new();
    let mut start = Instant::now();
    if case == "view-switch" {
        let _selection = grainy_core::timing::Span::new("bench.select_photo");
        app.select_photo(indices[1]);
    } else if matches!(case, "view-key" | "view-button" | "view-double") {
        events = zoom_input(case, &mut app, &mut frame, opening.0);
        start = Instant::now();
    } else {
        app.run("view.zoom_toggle");
    }
    let mut first_picture = None;
    let mut visit = 0;
    let last_visit = if change.is_some() || on_signal || std::env::var_os("GRAINY_BENCH_SINGLE_VISIT").is_some() {
        0
    } else if indices.len() == 2 {
        3
    } else {
        1
    };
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
                    let centre = (app.photo_rect().unwrap().center().to_vec2() * ctx.pixels_per_point()).to_pos2();
                    println!("# fenced canvas {}", canvas_digest(&state, &offscreen, centre));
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
                    println!("# full photo, statistics and clipping {}", frame_digest(f));
                }
                if matches!(case, "view-key" | "view-button" | "view-double") && visit < last_visit {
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
                        app.frame().unwrap().resolution != Resolution::Fit || (!first_draw && !app.idle())
                    } {
                        assert!(elapsed(start) < 180_000.);
                    }
                    if visit >= 2 {
                        app.select_photo(indices[usize::from(visit == 2)]);
                        while {
                            frame(&mut app, vec![]);
                            app.frame().is_none_or(|f| f.photo != imported.added[usize::from(visit == 2)] as u64)
                                || (!first_draw && !app.idle())
                        } {
                            assert!(elapsed(start) < 180_000.);
                        }
                    }
                    wait_at_fit(&mut app, &mut frame, dwell, &repaints);
                    events = zoom_input(case, &mut app, &mut frame, opening.0);
                    start = Instant::now();
                } else {
                    return;
                }
            }
        }
    }
}

fn zoom_input<T>(
    case: &str,
    app: &mut grainy_app::GrainyApp,
    frame: &mut impl FnMut(&mut grainy_app::GrainyApp, Vec<eframe::egui::Event>) -> T,
    toolbar: Option<eframe::egui::Pos2>,
) -> Vec<eframe::egui::Event> {
    use eframe::egui;
    if case == "view-key" {
        vec![egui::Event::Key {
            key: egui::Key::Z,
            physical_key: Some(egui::Key::Z),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]
    } else {
        let pos = if case == "view-double" {
            let rect = app.photo_rect().expect("visible photo");
            rect.center() + rect.size() * 0.2
        } else {
            toolbar.expect("visible 1:1 toolbar button")
        };
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(app, vec![egui::Event::PointerMoved(pos), button(true)]);
        if case == "view-double" {
            frame(app, vec![button(false)]);
            assert_eq!(app.zoom(), grainy_app::Zoom::Fit, "a single canvas click keeps Fit");
            frame(app, vec![button(true)]);
        }
        vec![button(false)]
    }
}

/// Service the same repaint deadlines as the native event loop. Pointer input is local to egui.
fn wait_at_fit<T>(
    app: &mut grainy_app::GrainyApp,
    frame: &mut impl FnMut(&mut grainy_app::GrainyApp, Vec<eframe::egui::Event>) -> T,
    dwell: Duration,
    repaints: &mpsc::Receiver<(u64, Instant, Duration)>,
) {
    use eframe::egui;
    let start = Instant::now();
    let end = start + dwell;
    let motion = match std::env::var("GRAINY_BENCH_POINTER").as_deref() {
        Ok("stop") => Duration::from_secs(4),
        Ok("continuous") => dwell,
        _ => Duration::ZERO,
    };
    let mut deadline = end;
    let mut frames = 0;
    let mut one_second = false;
    let mut timer_frames = 0;
    let mut folder_frames = 0;
    let watched = std::env::var_os("GRAINY_BENCH_WATCH").is_some();
    while Instant::now() < end {
        if start.elapsed() < motion {
            let r = app.photo_rect().expect("photo");
            let pos = r.center() + r.size() * (0.2 * (start.elapsed().as_secs_f32() * 3.).sin());
            frame(app, vec![egui::Event::PointerMoved(pos)]);
        } else {
            match repaints.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((pass, at, delay)) => {
                    let current = app.egui.cumulative_pass_nr();
                    if (pass == current || pass.checked_add(1) == Some(current)) && at < deadline {
                        deadline = at;
                        one_second = (0.95..=1.0).contains(&delay.as_secs_f64());
                    }
                    continue;
                }
                Err(_) if Instant::now() < end => {
                    frame(app, vec![]);
                    timer_frames += usize::from(one_second);
                    if watched
                        && one_second
                        && app.egui.repaint_causes().iter().any(|c| c.file.ends_with("folder_watch.rs"))
                    {
                        folder_frames += 1;
                    }
                }
                Err(_) => break,
            }
        }
        deadline = end;
        one_second = false;
        frames += 1;
    }
    println!("# dwell frames {frames}, one-second timers {timer_frames}, folder timers {folder_frames}");
}

fn canvas_digest(
    state: &eframe::egui_wgpu::RenderState,
    texture: &eframe::wgpu::Texture,
    centre: eframe::egui::Pos2,
) -> String {
    use eframe::wgpu;
    use sha2::{Digest, Sha256};
    let (w, h) = (512, 384);
    let buffer = state.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(4 * w * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut commands = state.device.create_command_encoder(&Default::default());
    commands.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            origin: wgpu::Origin3d {
                x: (centre.x as u32).saturating_sub(w / 2).min(texture.width() - w),
                y: (centre.y as u32).saturating_sub(h / 2).min(texture.height() - h),
                z: 0,
            },
            ..texture.as_image_copy()
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: None },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    state.queue.submit([commands.finish()]);
    let (tx, rx) = mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
    state.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let bytes = buffer.slice(..).get_mapped_range().unwrap();
    format!("{:x}", Sha256::digest(&*bytes))
}
