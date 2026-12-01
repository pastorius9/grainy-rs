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
        assert!(!frame.winit_window().unwrap().has_focus(), "diagnostic window acquired focus");
        if self.app.mode() != Mode::Develop && !self.app.document().photos().is_empty() {
            self.app.select_photo(0);
            self.app.set_mode(Mode::Develop);
        }
        self.app.ui(ui, frame);
        if self.settled.is_none() && self.app.idle() && self.app.frame().is_some_and(|f| f.gpu.is_some()) {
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
