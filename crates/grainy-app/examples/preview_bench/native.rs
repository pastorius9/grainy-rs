//! Nonactivating Windows native-window runner for the real Vulkan surface, monitor and frame loop.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::{egui, App};
use grainy_app::{paths::Arguments, render::Resolution, GrainyApp, Mode, Zoom};
use grainy_core::timing::preview_event;

use super::{elapsed, report};

enum Phase {
    WaitCatalog,
    WaitFit,
    Dwell { start: Instant, frames: usize, folder_timers: usize },
    BriefFocus { step: u8 },
    TriggerZoom { step: u8, pos: egui::Pos2 },
    WaitZoom { start: Instant },
    SliderStep { start: Option<Instant>, prev_id: u64, held: bool },
    Exporting { start: Instant, folder: PathBuf },
    IdleWait { start: Instant },
    Done,
}

struct Probe {
    app: GrainyApp,
    case: String,
    imported_ids: Vec<u64>,
    indices: Vec<usize>,
    visit: usize,
    last_visit: usize,
    dwell: Duration,
    motion: Duration,
    watched: bool,
    inactive: String,
    no_sides: bool,
    minimized: bool,
    focused: bool,
    logged_eligibility: bool,
    probe_rgb: bool,
    first_rgb: Option<String>,
    button_pos: Option<egui::Pos2>,
    pending_events: Vec<egui::Event>,
    slider_step: usize,
    slider_times: Vec<f64>,
    phase: Phase,
}

impl Probe {
    fn target_photo(&self) -> u64 {
        let idx = if self.visit >= 2 && self.imported_ids.len() >= 2 { usize::from(self.visit == 2) } else { 0 };
        self.imported_ids[idx]
    }

    fn inspect_painted(&mut self, ctx: &egui::Context) {
        let mut layer_ids: Vec<_> = ctx.memory(|m| m.areas().visible_layer_ids().into_iter().collect());
        layer_ids.push(egui::LayerId::background());
        ctx.graphics(|layers| {
            for layer_id in layer_ids {
                if let Some(list) = layers.get(layer_id) {
                    for shape in list.all_entries() {
                        if let egui::Shape::Text(text) = &shape.shape {
                            let value = &text.galley.job.text;
                            if value == "1:1" && shape.clip_rect.contains(text.visual_bounding_rect().center()) {
                                self.button_pos = Some(text.visual_bounding_rect().center());
                            }
                            if self.probe_rgb && value.starts_with("R ") && value.contains("%  G ") {
                                if let Some(first) = &self.first_rgb {
                                    if value != first {
                                        eprintln!("# sampled RGB changed {first} -> {value}");
                                        self.probe_rgb = false;
                                    }
                                } else {
                                    self.first_rgb = Some(value.clone());
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

impl App for Probe {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
        input.events.clear();
        input.dropped_files.clear();
        input.focused = self.focused;
        if let Some(root) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            root.focused = Some(self.focused);
            if self.minimized {
                root.minimized = Some(true);
            }
        }
        if !self.pending_events.is_empty() {
            input.events.append(&mut self.pending_events);
        }
        if let Phase::Dwell { start, .. } = &self.phase {
            let since = start.elapsed();
            if since < self.motion {
                if let Some(r) = self.app.photo_rect() {
                    let pos = r.center() + r.size() * (0.2 * (since.as_secs_f32() * 3.).sin());
                    input.events.push(egui::Event::PointerMoved(pos));
                }
            }
        }
        if !input.events.is_empty() {
            preview_event("ui_input", self.app.frame().map_or(0, |f| f.id));
        }
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app.logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        use winit::platform::windows::WindowExtWindows;
        {
            let window = frame.winit_window().unwrap();
            assert!(!window.has_focus(), "diagnostic window acquired focus");
            // eframe calls window.set_visible(true) after frame 1; winit's style diff rewrites
            // GWL_STYLE from WindowFlags, clearing WS_DISABLED. Re-disable once visible so the
            // window stays non-activatable and satisfies the disabled-HWND diagnostic guard.
            if window.is_visible() == Some(true) {
                window.set_enable(false);
            }
        }
        if matches!(self.phase, Phase::WaitCatalog) {
            if self.app.document().index_of(self.imported_ids[0]).is_some() {
                self.indices = self.imported_ids.iter().map(|id| self.app.document().index_of(*id).unwrap()).collect();
                self.app.select_photo(self.indices[0]);
                self.app.set_mode(Mode::Develop);
                if self.no_sides && self.app.sides_visible() {
                    self.app.run("view.sides");
                }
                self.phase = Phase::WaitFit;
            }
        }
        self.app.ui(ui, frame);
        self.inspect_painted(ui.ctx());

        let ctx = ui.ctx().clone();
        let target = self.target_photo();
        match &mut self.phase {
            Phase::WaitCatalog | Phase::Done => {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            Phase::WaitFit => {
                let ready = self.app.idle()
                    && self
                        .app
                        .frame()
                        .is_some_and(|f| f.photo == target && f.resolution == Resolution::Fit && f.gpu.is_some());
                if ready {
                    if !self.logged_eligibility {
                        self.logged_eligibility = true;
                        let fit = self.app.frame().unwrap();
                        println!("# fit {}x{}", fit.preview.width, fit.preview.height);
                        let window = frame.winit_window().unwrap();
                        let monitor = window.current_monitor().map(|m| m.size());
                        let inner = window.inner_size();
                        let photo_rect = self.app.photo_rect();
                        println!(
                            "# native Fit eligibility: visible={:?}, minimized={:?}, focused={}, pointer down={}, egui focused={}, hdr_enabled={}, scale={}, inner={}x{}, monitor={:?}, photo_rect={:?}",
                            window.is_visible(),
                            window.is_minimized(),
                            window.has_focus(),
                            ui.input(|i| i.pointer.any_down()),
                            ui.input(|i| i.focused),
                            grainy_app::hdr::enabled(),
                            window.scale_factor(),
                            inner.width,
                            inner.height,
                            monitor.map(|s| (s.width, s.height)),
                            photo_rect.map(|r| (r.width().round(), r.height().round())),
                        );
                        report_native_budget(frame);
                    }
                    let start = Instant::now();
                    if self.motion > Duration::ZERO {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    } else if !self.dwell.is_zero() {
                        ctx.request_repaint_after(self.dwell);
                    } else {
                        ctx.request_repaint();
                    }
                    self.phase = Phase::Dwell { start, frames: 0, folder_timers: 0 };
                } else {
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
            }
            Phase::Dwell { start, frames, folder_timers } => {
                *frames += 1;
                if self.watched && ctx.repaint_causes().iter().any(|c| c.file.ends_with("folder_watch.rs")) {
                    *folder_timers += 1;
                }
                let since = start.elapsed();
                if since < self.dwell {
                    if since < self.motion {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    } else {
                        ctx.request_repaint_after(self.dwell.saturating_sub(since));
                    }
                } else {
                    println!("# dwell frames {frames}, folder timers {folder_timers}");
                    if self.case == "native-idle" {
                        let id = self.app.frame().map_or(0, |f| f.id);
                        if self.inactive == "minimize-after-ready" {
                            self.minimized = true;
                            preview_event("bench_minimized", id);
                        }
                        preview_event("idle_sample_start", id);
                        let idle_start = Instant::now();
                        ctx.request_repaint_after(Duration::from_secs(6));
                        self.phase = Phase::IdleWait { start: idle_start };
                    } else if self.case == "native-export" {
                        self.app.document_mut().select_all();
                        let folder = self.app.document().library_folder().unwrap().parent().unwrap().join("exported");
                        std::fs::create_dir_all(&folder).unwrap();
                        let export_start = Instant::now();
                        self.app.start_export(grainy_app::export::ExportOptions {
                            folder: folder.to_string_lossy().into_owned(),
                            ..Default::default()
                        });
                        ctx.request_repaint_after(Duration::from_millis(50));
                        self.phase = Phase::Exporting { start: export_start, folder };
                    } else if self.case == "native-delay-step" {
                        self.phase =
                            Phase::SliderStep { start: None, prev_id: self.app.frame().unwrap().id, held: false };
                        ctx.request_repaint();
                    } else if self.inactive == "brief-focus" {
                        self.focused = false;
                        self.phase = Phase::BriefFocus { step: 0 };
                        ctx.request_repaint();
                    } else {
                        let pos = match self.case.as_str() {
                            "native-button" => self.button_pos.expect("visible 1:1 toolbar button"),
                            "native-double" => {
                                let rect = self.app.photo_rect().expect("visible photo");
                                rect.center() + rect.size() * 0.2
                            }
                            _ => egui::Pos2::ZERO,
                        };
                        self.phase = Phase::TriggerZoom { step: 0, pos };
                        ctx.request_repaint();
                    }
                }
            }
            Phase::BriefFocus { step } => match *step {
                0 => {
                    self.pending_events.push(egui::Event::PointerMoved(egui::pos2(30., 120.)));
                    *step = 1;
                    ctx.request_repaint();
                }
                1 => {
                    self.focused = true;
                    *step = 2;
                    ctx.request_repaint();
                }
                _ => {
                    let pos = match self.case.as_str() {
                        "native-button" => self.button_pos.expect("visible 1:1 toolbar button"),
                        "native-double" => {
                            let rect = self.app.photo_rect().expect("visible photo");
                            rect.center() + rect.size() * 0.2
                        }
                        _ => egui::Pos2::ZERO,
                    };
                    self.phase = Phase::TriggerZoom { step: 0, pos };
                    ctx.request_repaint();
                }
            },
            Phase::TriggerZoom { step, pos } => {
                let pos = *pos;
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                match self.case.as_str() {
                    "native-button" => {
                        if *step == 0 {
                            self.pending_events.push(egui::Event::PointerMoved(pos));
                            self.pending_events.push(button(true));
                            *step = 1;
                            ctx.request_repaint();
                        } else {
                            self.pending_events.push(button(false));
                            self.phase = Phase::WaitZoom { start: Instant::now() };
                            ctx.request_repaint();
                        }
                    }
                    "native-double" => match *step {
                        0 => {
                            self.pending_events.push(egui::Event::PointerMoved(pos));
                            self.pending_events.push(button(true));
                            *step = 1;
                            ctx.request_repaint();
                        }
                        1 => {
                            self.pending_events.push(button(false));
                            *step = 2;
                            ctx.request_repaint();
                        }
                        2 => {
                            assert_eq!(self.app.zoom(), Zoom::Fit, "single canvas click keeps Fit");
                            self.pending_events.push(button(true));
                            *step = 3;
                            ctx.request_repaint();
                        }
                        _ => {
                            self.pending_events.push(button(false));
                            self.phase = Phase::WaitZoom { start: Instant::now() };
                            ctx.request_repaint();
                        }
                    },
                    _ => {
                        self.pending_events.push(egui::Event::Key {
                            key: egui::Key::Z,
                            physical_key: Some(egui::Key::Z),
                            pressed: true,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                        self.phase = Phase::WaitZoom { start: Instant::now() };
                        ctx.request_repaint();
                    }
                }
            }
            Phase::WaitZoom { start } => {
                if let Some(f) = self.app.frame().filter(|f| f.photo == target && f.resolution == Resolution::Full) {
                    let ready_ms = elapsed(*start);
                    assert_eq!(f.scale, 1.0, "expected original photo pixels");
                    println!(
                        "# accepted {}x{}, gpu={} tile={:?}, worker={:.2} ms",
                        f.preview.width,
                        f.preview.height,
                        f.gpu.is_some(),
                        f.tile_uv,
                        f.millis
                    );
                    let label = match self.visit {
                        1 => "repeat key",
                        2 => "neighbour key",
                        3 => "return to photo key",
                        _ => self.case.as_str(),
                    };
                    report(label, vec![ready_ms]);
                    if self.visit < self.last_visit {
                        self.visit += 1;
                        self.pending_events.push(egui::Event::Key {
                            key: egui::Key::Z,
                            physical_key: Some(egui::Key::Z),
                            pressed: false,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                        self.app.run("view.fit");
                        if self.visit >= 2 {
                            self.app.select_photo(self.indices[usize::from(self.visit == 2)]);
                        }
                        self.phase = Phase::WaitFit;
                        ctx.request_repaint();
                    } else {
                        println!("# native nonfocused window accepted full-resolution viewport");
                        self.phase = Phase::Done;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                } else {
                    ctx.request_repaint_after(Duration::from_millis(8));
                }
            }
            Phase::SliderStep { start, prev_id, held } => {
                let slider = egui::Id::unique(("adjustment", "exposure")).with("slider");
                let track =
                    ctx.read_response(slider).expect("visible exposure slider").rect.shrink2(egui::vec2(4., 0.));
                let pos = track
                    .left_center()
                    .lerp(track.right_center(), if self.slider_step.is_multiple_of(2) { 0.40 } else { 0.60 });
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                if start.is_none() {
                    *prev_id = self.app.frame().unwrap().id;
                    *start = Some(Instant::now());
                    *held = true;
                    preview_event("input_press", *prev_id);
                    self.pending_events.push(egui::Event::PointerMoved(pos));
                    self.pending_events.push(button(true));
                    ctx.request_repaint();
                } else if self.app.frame().unwrap().id != *prev_id {
                    self.slider_times.push(elapsed(start.take().unwrap()));
                    if *held {
                        *held = false;
                        self.pending_events.push(button(false));
                    }
                    self.slider_step += 1;
                    if self.slider_step >= 5 {
                        println!("# slider samples {:?}", self.slider_times);
                        report("exposure input to fenced draw", std::mem::take(&mut self.slider_times));
                        self.phase = Phase::Done;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        self.phase = Phase::WaitFit;
                        ctx.request_repaint();
                    }
                } else {
                    ctx.request_repaint_after(Duration::from_millis(8));
                }
            }
            Phase::Exporting { start, folder } => {
                if !self.app.exporting() {
                    let duration = elapsed(*start);
                    let files: Vec<_> = std::fs::read_dir(&*folder).unwrap().flatten().collect();
                    assert_eq!(files.len(), 10);
                    report("ten raw export", vec![duration]);
                    self.phase = Phase::Done;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            }
            Phase::IdleWait { start } => {
                if start.elapsed() >= Duration::from_secs(6) {
                    let id = self.app.frame().map_or(0, |f| f.id);
                    preview_event("idle_sample_end", id);
                    self.phase = Phase::Done;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    ctx.request_repaint_after(Duration::from_secs(6).saturating_sub(start.elapsed()));
                }
            }
        }
    }

    fn on_exit(&mut self) {
        self.app.on_exit();
    }
}

/// Sample the production adapter/power guard independently at the start of the native dwell.
#[allow(unsafe_code)]
fn report_native_budget(frame: &eframe::Frame) {
    #[cfg(feature = "zoom-diagnostics")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        unsafe extern "C" {
            fn grainy_idle_tile_budget_test(vendor: u32, device: u32, window: u64) -> bool;
            fn grainy_idle_tile_budget(vendor: u32, device: u32, window: u64) -> bool;
        }
        let window = frame.winit_window().unwrap();
        let RawWindowHandle::Win32(handle) = window.window_handle().unwrap().as_raw() else { return };
        let hwnd = handle.hwnd.get() as usize as u64;
        let adapter = frame.wgpu_render_state().unwrap().adapter.get_info();
        let prod_unfocused = unsafe { grainy_idle_tile_budget(adapter.vendor, adapter.device, hwnd) };
        let eligible = unsafe { grainy_idle_tile_budget_test(adapter.vendor, adapter.device, hwnd) };
        let device = unsafe { grainy_idle_tile_budget(adapter.vendor, adapter.device, 0) };
        println!(
            "# native budget: adapter={} ({:?}), adapter and power={}, prod_unfocused_hwnd={}, disabled_visible_hwnd={}",
            adapter.name, adapter.backend, device, prod_unfocused, eligible
        );
    }
    #[cfg(not(feature = "zoom-diagnostics"))]
    {
        let adapter = frame.wgpu_render_state().unwrap().adapter.get_info();
        println!("# native budget: adapter={} ({:?}) (default build)", adapter.name, adapter.backend);
    }
}

pub(super) fn run(path: &Path, case: &str, scratch: &Path) {
    use winit::platform::windows::WindowExtWindows;
    let catalog = grainy_catalog::Catalog::new(scratch.join("library")).expect("catalog");
    let mut paths = vec![path.to_owned()];
    if let Some(neighbour) = std::env::args_os().nth(4) {
        paths.push(neighbour.into());
    }
    if case == "native-export" {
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
    let watched = std::env::var_os("GRAINY_BENCH_WATCH").is_some();
    if watched {
        catalog.save_preference("watch_folders", &serde_json::json!([folder])).unwrap();
    }
    if std::env::var_os("GRAINY_BENCH_MANUAL_ICC").is_some() {
        let icc_path = std::env::args_os().nth(2).expect("monitor ICC path");
        catalog
            .save_preference("display_color", &serde_json::json!({"mode":"manual","path":icc_path.to_string_lossy()}))
            .expect("catalog monitor profile");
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
    let imported_ids: Vec<u64> = imported.added.iter().map(|id| *id as u64).collect();
    drop(catalog);

    let mut prefs = grainy_platform::Preferences::new(scratch.join("app/settings.json"));
    prefs.save_language("en").unwrap();
    prefs.save("rs_version_seen", grainy_platform::json::Value::Str(env!("CARGO_PKG_VERSION").into())).unwrap();
    prefs.save("update_check", grainy_platform::json::Value::Bool(true)).unwrap();
    let args = Arguments { library: Some(scratch.join("library")), offline: true, ..Default::default() };
    grainy_app::logger::init();
    grainy_app::hdr::enable();
    grainy_app::session_state::lock_library(&args).unwrap();

    // Use the app's minimum width (1100x650) so the Develop toolbar buttons do not overlap
    // while keeping the nonactivating diagnostic window small relative to 1920x1080.
    let viewport =
        grainy_app::window_state::viewport(grainy_app::window_state::default_viewport(), &scratch.join("app"))
            .with_inner_size([1100., 650.])
            .with_min_inner_size([1100., 650.])
            .with_active(false);
    // Match main.rs's wgpu setup inline so dc270ce9 links against this same native runner.
    let mut setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
    setup.device_descriptor = std::sync::Arc::new(|adapter| {
        let limits = adapter.limits();
        eframe::wgpu::DeviceDescriptor {
            label: Some("Grainy shared wgpu device"),
            required_limits: limits,
            ..Default::default()
        }
    });
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration {
        wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(setup),
        on_surface_status: grainy_app::window_state::on_surface_status(),
        ..Default::default()
    };
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        window_builder: Some(Box::new(|w| w.with_active(false).with_visible(false).with_taskbar(false))),
        ..Default::default()
    };

    let dwell_ms = std::env::var("GRAINY_BENCH_DWELL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(5000);
    let dwell = Duration::from_millis(dwell_ms);
    let motion = match std::env::var("GRAINY_BENCH_POINTER").as_deref() {
        Ok("stop") => Duration::from_secs(4),
        Ok("continuous") => dwell,
        _ => Duration::ZERO,
    };
    let inactive = std::env::var("GRAINY_BENCH_INACTIVE").unwrap_or_default();
    let no_sides = std::env::var_os("GRAINY_BENCH_NO_SIDES").is_some();
    let last_visit = if case == "native-frame" && imported_ids.len() < 2 {
        0
    } else if imported_ids.len() >= 2 {
        3
    } else {
        1
    };
    let case_owned = case.to_owned();

    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(55));
        std::process::exit(124);
    });
    eframe::run_native(
        "Grainy",
        options,
        Box::new(move |cc| {
            // eframe creates the HWND hidden. Disabling it before the first present
            // prevents Windows from activating it even if the user clicks its surface.
            cc.winit_window().unwrap().set_enable(false);
            let rs = cc.wgpu_render_state.as_ref().unwrap();
            println!("# native adapter {:?} format {:?}", rs.adapter.get_info().backend, rs.target_format);
            #[allow(unused_mut)]
            let mut app = GrainyApp::from_arguments_with_wgpu(&cc.egui_ctx, cc.wgpu_render_state.clone(), args);
            #[cfg(feature = "zoom-diagnostics")]
            app.state::<grainy_app::display::SimulatedActiveWindow>();
            Ok(Box::new(Probe {
                app,
                case: case_owned,
                imported_ids,
                indices: Vec::new(),
                visit: 0,
                last_visit,
                dwell,
                motion,
                watched,
                focused: inactive != "unfocused",
                minimized: inactive == "minimized",
                inactive,
                no_sides,
                logged_eligibility: false,
                probe_rgb: motion > Duration::ZERO,
                first_rgb: None,
                button_pos: None,
                pending_events: Vec::new(),
                slider_step: 0,
                slider_times: Vec::new(),
                phase: Phase::WaitCatalog,
            }))
        }),
    )
    .unwrap();
}
