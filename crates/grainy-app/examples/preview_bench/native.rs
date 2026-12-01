//! A nonactivating Windows smoke test for the real surface, monitor and native frame.
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::{egui, App};
use grainy_app::{paths::Arguments, render::Resolution, GrainyApp, Mode};

struct Probe {
    app: GrainyApp,
    settled: Option<Instant>,
    pressed: bool,
}

impl App for Probe {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
        input.events.clear();
        input.dropped_files.clear();
        input.focused = true;
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().focused = Some(true);
        if !self.pressed && self.settled.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
            self.pressed = true;
            input.events.push(egui::Event::Key {
                key: egui::Key::Z,
                physical_key: Some(egui::Key::Z),
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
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
        if self.app.mode() != Mode::Develop && !self.app.document().photos().is_empty() {
            self.app.select_photo(0);
            self.app.set_mode(Mode::Develop);
        }
        self.app.ui(ui, frame);
        if self.settled.is_none() && self.app.idle() && self.app.frame().is_some_and(|f| f.gpu.is_some()) {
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
            self.settled = Some(Instant::now());
            ui.ctx().request_repaint_after(Duration::from_secs(5));
        }
        if self.pressed && self.app.frame().is_some_and(|f| f.resolution == Resolution::Full && f.tile_uv.is_some()) {
            println!("# native nonfocused window accepted full-resolution viewport");
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn on_exit(&mut self) {
        self.app.on_exit();
    }
}

/// Sample the production adapter/power guard independently at the start of the native dwell.
#[allow(unsafe_code)]
fn report_native_budget(frame: &eframe::Frame) {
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

pub(super) fn run(path: &Path, scratch: &Path) {
    use winit::platform::windows::WindowExtWindows;
    let photo = scratch.join(path.file_name().unwrap());
    std::fs::copy(path, &photo).unwrap();
    let mut prefs = grainy_platform::Preferences::new(scratch.join("app/settings.json"));
    prefs.save_language("en").unwrap();
    prefs.save("rs_version_seen", grainy_platform::json::Value::Str(grainy_platform::RS_VERSION.into())).unwrap();
    prefs.save("update_check", grainy_platform::json::Value::Bool(true)).unwrap();
    let args = Arguments { paths: vec![photo], offline: true, ..Default::default() };
    grainy_app::logger::init();
    grainy_app::hdr::enable();
    grainy_app::session_state::lock_library(&args).unwrap();
    let viewport =
        grainy_app::window_state::viewport(grainy_app::window_state::default_viewport(), &scratch.join("app"))
            .with_inner_size([900., 600.])
            .with_min_inner_size([900., 600.])
            .with_active(false);
    let mut options = grainy_app::window_state::native_options(viewport);
    options.window_builder = Some(Box::new(|w| w.with_active(false).with_visible(false).with_taskbar(false)));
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
            let mut app = GrainyApp::from_arguments_with_wgpu(&cc.egui_ctx, cc.wgpu_render_state.clone(), args);
            app.state::<grainy_app::display::SimulatedActiveWindow>();
            Ok(Box::new(Probe { app, settled: None, pressed: false }))
        }),
    )
    .unwrap();
}
