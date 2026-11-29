//! Tests for 90–150% UI scale setting and AccessKit screen-reader labels on main controls.

mod common;

use eframe::egui;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use grainy_app::commands::settings::{
    self, apply_stored_ui_scale, clamp_ui_scale, set_ui_scale, ui_scale, UI_SCALE_MAX, UI_SCALE_MIN,
};
use grainy_app::commands::Invocation;
use grainy_app::context::memory_document;
use grainy_app::render::TestCard;
use grainy_app::{AppContext, GrainyApp, Mode};
use grainy_i18n::Language;

#[test]
fn ui_scale_clamps_persists_and_applies_zoom_factor() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);

    assert!((clamp_ui_scale(0.50) - UI_SCALE_MIN).abs() < 1e-6);
    assert!((clamp_ui_scale(2.50) - UI_SCALE_MAX).abs() < 1e-6);
    assert!((clamp_ui_scale(f32::NAN) - 1.0).abs() < 1e-6);
    assert!((clamp_ui_scale(125.0) - 1.25).abs() < 1e-6);
    assert!((clamp_ui_scale(1.10) - 1.10).abs() < 1e-6);

    let dir = common::temp_dir("ui_scale_persist");
    let data = common::data_dir(&dir);
    std::fs::create_dir_all(&data).unwrap();

    let ctx = egui::Context::default();
    let mut cx = AppContext::new(&ctx, Box::<TestCard>::default(), memory_document());
    cx.set_data_folder(Some(data.clone()));
    assert!((ui_scale(&mut cx) - 1.0).abs() < 1e-6);

    // Step up, clamp at 150%, step down, clamp at 90%, reset to 100%, then set 130%.
    assert!(cx.run_with("settings.ui_scale", &Invocation::value(1.4)));
    ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    assert!((ctx.zoom_factor() - 1.4).abs() < 1e-5);
    assert!(cx.run("settings.ui_scale_up"));
    assert!((ui_scale(&mut cx) - 1.5).abs() < 1e-5);
    assert!(cx.run("settings.ui_scale_up"));
    assert!((ui_scale(&mut cx) - 1.5).abs() < 1e-5, "must clamp at 150%");

    assert!(cx.run("settings.ui_scale_reset"));
    assert!((ui_scale(&mut cx) - 1.0).abs() < 1e-5);
    assert!(cx.run("settings.ui_scale_down"));
    assert!((ui_scale(&mut cx) - 0.9).abs() < 1e-5);
    assert!(cx.run("settings.ui_scale_down"));
    assert!((ui_scale(&mut cx) - 0.9).abs() < 1e-5, "must clamp at 90%");

    set_ui_scale(&mut cx, 1.30);
    assert!(cx.status().contains("130%"), "status={}", cx.status());

    // Verify startup restoration on a fresh egui context and AppContext.
    let fresh_ctx = egui::Context::default();
    apply_stored_ui_scale(&fresh_ctx, &data);
    fresh_ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    assert!((fresh_ctx.zoom_factor() - 1.30).abs() < 1e-5);
    let mut fresh_cx = AppContext::new(&fresh_ctx, Box::<TestCard>::default(), memory_document());
    fresh_cx.set_data_folder(Some(data));
    assert!((ui_scale(&mut fresh_cx) - 1.30).abs() < 1e-5);
}

#[test]
fn ui_renders_cleanly_at_90_and_150_percent_scale() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let dir = common::temp_dir("ui_scale_render");
    let photo = dir.join("sample.png");
    image::RgbImage::from_pixel(24, 16, image::Rgb([90, 120, 150])).save(&photo).unwrap();

    let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(|cc| {
        let mut doc = memory_document();
        doc.add_files(vec![photo.clone()], &[]).unwrap();
        GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), doc)
    });

    for factor in [0.90f32, 1.50f32, 1.00f32] {
        settings::set_ui_scale(&mut harness.state_mut().cx, factor);
        harness.run_steps(2);
        assert!((harness.ctx.zoom_factor() - factor).abs() < 1e-5);
        harness.state_mut().cx.set_mode(Mode::Library);
        harness.run_steps(2);
        harness.state_mut().cx.set_mode(Mode::Develop);
        harness.run_steps(2);
    }
}

#[test]
fn accesskit_exposes_labeled_main_controls_in_korean_and_english() {
    let _lock = common::language_lock();
    let dir = common::temp_dir("a11y_labels");
    let photo = dir.join("portrait.png");
    image::RgbImage::from_pixel(24, 16, image::Rgb([120, 100, 90])).save(&photo).unwrap();

    for (lang, develop_btn, exposure_label, tab_label, panel_label) in [
        (Language::Korean, "현상", "노출", "보정", "기본"),
        (Language::English, "Develop", "Exposure", "Edit", "Basic"),
    ] {
        grainy_i18n::set_language(lang);
        let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(|cc| {
            let mut doc = memory_document();
            doc.add_files(vec![photo.clone()], &[]).unwrap();
            let mut app = GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), doc);
            app.cx.set_solo(false);
            app.cx.open_panel("basic");
            app.cx.open_panel("lens");
            app
        });
        harness.run_steps(3);

        let labels_for = |role: egui::Role| -> Vec<String> {
            harness.query_all_by_role(role).filter_map(|n| n.accesskit_node().label()).collect()
        };

        let buttons = labels_for(egui::Role::Button);
        assert!(buttons.iter().any(|l| l == develop_btn), "{lang:?} buttons missing {develop_btn}: {buttons:?}");
        assert!(buttons.iter().any(|l| l == panel_label), "{lang:?} buttons missing {panel_label}: {buttons:?}");
        assert!(buttons.iter().any(|l| l == "portrait.png"), "{lang:?} filmstrip missing thumbnail label");

        let tabs = labels_for(egui::Role::Tab);
        assert!(tabs.iter().any(|l| l == tab_label), "{lang:?} tabs missing {tab_label}: {tabs:?}");

        let sliders = labels_for(egui::Role::Slider);
        assert!(sliders.iter().any(|l| l == exposure_label), "{lang:?} sliders missing {exposure_label}: {sliders:?}");

        let switches = labels_for(egui::Role::Switch);
        assert!(!switches.is_empty(), "{lang:?} expected labeled panel switches");

        let checkboxes = labels_for(egui::Role::CheckBox);
        assert!(!checkboxes.is_empty(), "{lang:?} expected labeled checkboxes");

        // Switch to Library mode and confirm Filter Bar tabs and grid thumbnail are labeled.
        harness.state_mut().cx.set_mode(Mode::Library);
        harness.run_steps(2);
        let lib_buttons: Vec<String> =
            harness.query_all_by_role(egui::Role::Button).filter_map(|n| n.accesskit_node().label()).collect();
        assert!(lib_buttons.iter().any(|l| l == "portrait.png"), "{lang:?} grid missing thumbnail label");
        let lib_tabs: Vec<String> =
            harness.query_all_by_role(egui::Role::Tab).filter_map(|n| n.accesskit_node().label()).collect();
        assert!(lib_tabs.len() >= 4, "{lang:?} expected 4 Filter Bar tabs, got {lib_tabs:?}");
    }
    grainy_i18n::set_language(Language::Korean);
}
