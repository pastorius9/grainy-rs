//! Opt-in offscreen review using copies of the owner's ten numbered JPEGs.
//! Set GRAINY_REVIEW_PHOTOS and GRAINY_REVIEW_OUTPUT, then run this test with --ignored.
mod common;
use eframe::egui;
use egui_kittest::{kittest::Queryable, Harness};
use grainy_app::{
    dialogs::export::{ExportDialog, SamplePhoto},
    document::LabelField,
    panels::Tool,
    GrainyApp, Mode,
};
use grainy_i18n::Language;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

fn build(size: [f32; 2]) -> Harness<'static, GrainyApp> {
    let folder = PathBuf::from(std::env::var_os("GRAINY_REVIEW_PHOTOS").unwrap());
    let mut paths: Vec<_> = folder
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 10);
    Harness::builder()
        .with_size(egui::vec2(size[0], size[1]))
        .with_pixels_per_point(1.0)
        .with_context_setup(|ctx| {
            grainy_app::fonts::install(ctx);
            grainy_app::theme::apply(ctx);
        })
        .wgpu()
        .build_eframe(move |cc| {
            let mut app = GrainyApp::new(&cc.egui_ctx);
            app.open_paths(paths);
            app.set_mode(Mode::Develop);

            app
        })
}

fn setup(app: &mut GrainyApp) {
    for (i, rating, flag, color) in [(1, 4, 1, "초록"), (3, 3, -1, "빨강"), (8, 5, 1, "파랑")] {
        app.select_photo(i);
        for (field, value) in
            [(LabelField::Rating, json!(rating)), (LabelField::Flag, json!(flag)), (LabelField::Label, json!(color))]
        {
            app.doc.set_label_field(field, value).unwrap();
        }
    }
    for (key, value) in [
        ("exposure", 0.45),
        ("temperature", 9.),
        ("highlights", -58.),
        ("shadows", 34.),
        ("clarity", 18.),
        ("vibrance", 22.),
        ("sharpen", 40.),
        ("film_strength", 80.),
    ] {
        app.edit_state_mut().set(key, value);
    }
    app.edit_state_mut().set("film_look", "kodak-portra-400");
    app.edit_state_mut().commit("보정 변경");
    app.set_expanded_panels(&["basic"]);
    assert!(app.doc.current().unwrap().name.starts_with("09-"));
    assert_eq!(app.edit_state().settings().f64("shadows"), 34.);
}

fn shot(h: &mut Harness<'_, GrainyApp>, dir: &Path, name: &str) {
    common::snapshot::settle_frame(h);
    let img = h.render().unwrap();
    img.save(dir.join(format!("{name}.png"))).unwrap();
}

#[test]
#[ignore = "requires ten local sample copies"]
fn review_screens() {
    let _lock = common::language_lock();
    let dir = PathBuf::from(std::env::var_os("GRAINY_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    for (lang, suffix, w, hgt, full_suite) in [
        (Language::Korean, "ko", 1600., 1000., true),
        (Language::Korean, "ko-1920", 1920., 1040., false),
        (Language::English, "en", 1600., 1000., true),
        (Language::Korean, "ko-small", 1366., 768., false),
    ] {
        grainy_i18n::set_language(lang);
        let mut h = build([w, hgt]);
        common::snapshot::settle_frame(&mut h);
        setup(h.state_mut());
        common::snapshot::settle_frame(&mut h);
        let film = h.get_by_label(&grainy_i18n::tr("필름")).rect();
        let basic = h.get_by_label(&grainy_i18n::tr("기본")).rect();
        let footer = h.get_by_label(&grainy_i18n::tr("동기화")).rect();
        let scroll_bottom = footer.top() - 8.0;
        let closed_panels: Vec<_> = grainy_app::panels::PANELS
            .iter()
            .filter(|(k, _)| !matches!(*k, "crop" | "healing" | "masks" | "basic"))
            .collect();
        let mut visible_closed = 0usize;
        let mut hidden_names = Vec::new();
        for &(_, title) in &closed_panels {
            let r = h.get_by_label(&grainy_i18n::tr(title)).rect();
            if r.bottom() <= scroll_bottom + 1.0 {
                visible_closed += 1;
            } else {
                hidden_names.push(title);
            }
        }
        println!(
            "PANEL {suffix} basicHeight={} closedHeaderHeight={} visibleClosed={}/{} hiddenClosed={} ({:?})",
            film.top() - basic.top(),
            film.height(),
            visible_closed,
            closed_panels.len(),
            hidden_names.len(),
            hidden_names,
        );
        let id = |s| egui::Id::unique(("adjustment", s)).with("slider");
        let vid = |s| egui::Id::unique(("adjustment", s)).with("value");
        let first = h.ctx.read_response(id("temperature")).unwrap().rect;
        let first_val = h.ctx.read_response(vid("temperature")).unwrap().rect;
        let second_val = h.ctx.read_response(vid("tint")).unwrap().rect;
        let last = h.ctx.read_response(id("saturation")).unwrap().rect;
        println!(
            "GEOMETRY {suffix} rowHeight={} rowPitch={} WBtop={} saturationBottom={} saturationVisible={:?} trackWidth={}",
            first.bottom() - first_val.top(),
            second_val.top() - first_val.top(),
            first_val.top(),
            last.bottom(),
            h.ctx.read_response(id("saturation")).unwrap().interact_rect,
            first.width()
        );
        let row_pitch = second_val.top() - first_val.top();
        if hgt >= 900. {
            assert_eq!(row_pitch, 27.0, "{suffix} normal slider pitch");
            assert_eq!(film.height(), 25.0, "{suffix} closed panel header height");
            if w >= 1900. {
                assert!(hidden_names.len() <= 1, "{suffix} hidden closed panels: {hidden_names:?}");
            } else {
                assert!(hidden_names.len() <= 4, "{suffix} hidden closed panels: {hidden_names:?}");
            }
        } else {
            assert_eq!(row_pitch, 24.0, "{suffix} compact slider pitch");
        }
        h.ctx.memory_mut(|m| m.request_focus(id("shadows")));
        shot(&mut h, &dir, &format!("develop-{suffix}"));
        if !full_suite {
            continue;
        }
        h.state_mut().doc.toggle_selected(1);
        h.state_mut().doc.toggle_selected(3);
        h.state_mut().set_mode(Mode::Library);
        if lang == Language::Korean {
            shot(&mut h, &dir, "library-ko");
        }
        assert_eq!(h.state().doc.selected_indices().len(), 3);
        let record = json!({"path": h.state().doc.current().unwrap().path,"settings":{},"info":{},"user_metadata":{}});
        let mut dialog = ExportDialog::new(
            Default::default(),
            h.state().doc.selected_indices().len(),
            SamplePhoto::from_record(&record),
        );
        dialog.show_advanced = true;
        h.state_mut().open_dialog(Box::new(dialog));
        shot(&mut h, &dir, &format!("export-{suffix}"));
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        if lang == Language::Korean {
            h.state_mut().open_tool(Tool::Crop);
            shot(&mut h, &dir, "crop-ko");
        }
        h.state_mut().open_tool(Tool::Masks);
        grainy_app::masks::actions::create_mask(h.state_mut(), "linear");
        grainy_app::masks::actions::stroke(h.state_mut(), &[[0.3, 0.4], [0.7, 0.6]], false);
        shot(&mut h, &dir, &format!("masks-{suffix}"));
        if lang == Language::Korean {
            h.state_mut().open_tool(Tool::Edit);
            h.state_mut().set_expanded_panels(&["metadata"]);
            shot(&mut h, &dir, "metadata-ko");
            h.state_mut().set_expanded_panels(&["basic"]);
            h.state_mut().set_foldout("presets", true);
            h.state_mut().state::<grainy_app::commands::presets::PresetState>().open.insert("others".into());
            shot(&mut h, &dir, "presets-ko");
            h.state_mut().run("sync.choose_items");
            shot(&mut h, &dir, "copy-dialog-ko");
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
        }
        h.state_mut().set_mode(Mode::Library);
        let dialog =
            grainy_app::dialogs::filter::FilterDialog::new("상세 필터", &json!({"rating_min":3}), |_, _| {}).unwrap();
        h.state_mut().open_dialog(Box::new(dialog));
        shot(&mut h, &dir, &format!("filter-{suffix}"));
        if lang == Language::Korean {
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            h.get_by_label("설정").click();
            shot(&mut h, &dir, "settings-ko");
        }
    }
    // First-start empty Library screen
    grainy_i18n::set_language(Language::Korean);
    let empty_dir = dir.parent().unwrap_or(&dir).join("_empty_library_shot");
    let _ = std::fs::remove_dir_all(&empty_dir);
    std::fs::create_dir_all(&empty_dir).unwrap();
    let empty_for_app = empty_dir.clone();
    let mut empty_h = Harness::builder()
        .with_size(egui::vec2(1600., 1000.))
        .with_pixels_per_point(1.0)
        .with_context_setup(|ctx| {
            grainy_app::fonts::install(ctx);
            grainy_app::theme::apply(ctx);
        })
        .wgpu()
        .build_eframe(move |cc| GrainyApp::with_library(&cc.egui_ctx, &empty_for_app, None));
    common::snapshot::settle(&mut empty_h);
    empty_h.render().unwrap().save(dir.join("library-empty-ko.png")).unwrap();
    drop(empty_h);
    let _ = std::fs::remove_dir_all(&empty_dir);
}

#[test]
#[ignore = "local offscreen timing"]
fn review_timings() {
    let _lock = common::language_lock();
    let start = Instant::now();
    let mut h = build([1600., 1000.]);
    h.step();
    println!("first_ui_ms {:.3}", start.elapsed().as_secs_f64() * 1000.);
    common::snapshot::settle_frame(&mut h);
    let frame = h.state().frame().unwrap().id;
    println!("idle_repaint_delay {:?}", h.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay);
    let start = Instant::now();
    for _ in 0..120 {
        h.step();
    }
    println!(
        "ui_frame_ms {:.4} stable_preview {}",
        start.elapsed().as_secs_f64() * 1000. / 120.,
        frame == h.state().frame().unwrap().id
    );
    let track = h.ctx.read_response(egui::Id::unique(("adjustment", "exposure")).with("slider")).unwrap().rect;
    let p = track.center();
    h.hover_at(p);
    h.step();
    h.drag_at(p);
    h.step();
    let start = Instant::now();
    for i in 1..=24 {
        h.hover_at(p + egui::vec2(i as f32, 0.));
        h.step();
    }
    h.drop_at(p + egui::vec2(24., 0.));
    h.step();
    println!("drag_frame_ms {:.4}", start.elapsed().as_secs_f64() * 1000. / 25.);
    common::snapshot::settle_frame(&mut h);
    let start = Instant::now();
    for _ in 0..100 {
        grainy_app::commands::presets::hover(h.state_mut(), Some("film:kodak-portra-400"));
        grainy_app::commands::presets::hover(h.state_mut(), None);
    }
    println!("preset_enter_leave_ms {:.4}", start.elapsed().as_secs_f64() * 10.);
}

#[test]
#[ignore = "requires review photo copies and an output directory"]
fn six_meter_states() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let dir = PathBuf::from(std::env::var_os("GRAINY_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = build([1600., 1000.]);
    common::snapshot::settle_frame(&mut h);
    h.state_mut().set_expanded_panels(&["basic"]);
    h.step();
    let id = egui::Id::unique(("adjustment", "exposure")).with("slider");
    let vid = egui::Id::unique(("adjustment", "exposure")).with("value");
    let rect = h.ctx.read_response(id).unwrap().rect;
    let row_bounds = rect.union(h.ctx.read_response(vid).unwrap().rect).expand2(egui::vec2(8., 3.));
    let outside = egui::pos2(160., 420.);
    let save_row = |h: &mut Harness<'_, GrainyApp>, name: &str, warm: bool| {
        let screen = h.render().unwrap();
        let row = image::imageops::crop_imm(
            &screen,
            row_bounds.left().max(0.0) as u32,
            row_bounds.top().max(0.0) as u32,
            row_bounds.width() as u32,
            row_bounds.height() as u32,
        )
        .to_image();
        let has_light = row.pixels().any(|p| p.0[..3] == [255, 215, 156]);
        assert_eq!(has_light, warm, "{name}");
        row.save(dir.join(format!("{name}.png"))).unwrap();
    };
    h.hover_at(outside);
    h.step();
    save_row(&mut h, "1-default", false);
    h.hover_at(rect.center());
    h.step();
    save_row(&mut h, "2-hover", false);
    h.run_steps(6);
    h.render().unwrap().save(dir.join("tooltip.png")).unwrap();
    h.hover_at(outside);
    h.state_mut().edit_state_mut().set("exposure", 0.75);
    h.step();
    save_row(&mut h, "3-changed", true);
    h.drag_at(rect.center() + egui::vec2(32., 0.));
    h.step();
    h.hover_at(rect.center() + egui::vec2(48., 0.));
    h.step();
    save_row(&mut h, "4-dragging", true);
    h.drop_at(rect.center() + egui::vec2(48., 0.));
    h.step();
    h.hover_at(outside);
    h.ctx.memory_mut(|m| m.request_focus(id));
    h.step();
    save_row(&mut h, "5-focus", true);
    h.ctx.memory_mut(|m| m.surrender_focus(id));
    h.state_mut().edit_state_mut().switch_panel("basic", false);
    h.run_steps(2);
    save_row(&mut h, "6-off", false);
}
