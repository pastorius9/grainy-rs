use super::*;
use crate::{adjustments, state::EditState};
use egui_kittest::Harness;

#[test]
fn track_double_click_uses_exact_photo_or_historical_target_for_each_scale() {
    let specs: Vec<_> = adjustments::ADJUSTMENTS
        .iter()
        .chain([&adjustments::DCP_AMOUNT, &adjustments::PROFILE_AMOUNT, &adjustments::SHADOWS_TINT])
        .collect();
    for raw in [false, true] {
        let mut h = Harness::builder()
            .with_size(egui::vec2(360., 80.))
            .with_step_dt(0.02)
            .with_context_setup(|ctx| {
                crate::fonts::install(ctx);
                crate::theme::apply(ctx);
            })
            .build_ui_state(
                |ui, state: &mut (usize, EditState, Option<f64>)| {
                    let spec = specs[state.0];
                    let value = state.1.settings().f64(spec.key);
                    let event = meter(ui, spec.key, spec.label, spec, value, state.1.scalar_origin(spec), true);
                    if let Some(value) = event.set {
                        state.1.set_control(spec.key, value, event.reset);
                        if event.reset {
                            state.2 = Some(value);
                        }
                    }
                },
                (0, EditState::default(), None),
            );
        for (i, spec) in specs.iter().enumerate() {
            let mut edit = EditState::default();
            let expected = if raw {
                let value = spec.low + (spec.high - spec.low) * 0.41235;
                let mut base = edit.settings().clone();
                base.set(spec.key, value);
                edit.set_origin(base);
                value
            } else {
                spec.reset_value()
            };
            edit.set(spec.key, spec.high);
            *h.state_mut() = (i, edit, None);
            h.run_steps(1);
            let pos = h.ctx.read_response(Id::unique(("adjustment", spec.key)).with("slider")).unwrap().rect.center();
            double_click(&mut h, pos);
            assert_eq!(h.state().2, Some(expected), "{} raw={raw}", spec.key);
            h.run_steps(20);
        }
    }
}
fn double_click<S>(h: &mut Harness<'_, S>, pos: egui::Pos2) {
    h.event(egui::Event::PointerMoved(pos));
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(1);
        }
    }
}

#[test]
fn nested_slider_resets_only_the_selected_imported_component() {
    use crate::{context::AppContext, panels::controls::list_spec, render::TestCard, session::Session};
    let mut session = Session::default();
    session.add([std::path::PathBuf::from("test.dng")]);
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(session));
    let cases =
        [("hsl", Some(0)), ("grading", Some(1)), ("calibration", Some(0)), ("parametric", None), ("bw_mix", None)];
    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 80.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, state: &mut (AppContext, usize)| {
                let (key, col) = cases[state.1];
                state.0.list_slider(ui, &list_spec(key, -100., 100.), "", 0, col);
            },
            {
                // Install a baseline before painting the first row.
                cx.doc.edit_mut().set_origin(grainy_core::defaults());
                (cx, 0)
            },
        );
    for (i, (key, col)) in cases.iter().enumerate() {
        let edit = h.state_mut().0.doc.edit_mut();
        let mut base = grainy_core::defaults();
        let mut value = base.value(key).clone();
        match col {
            Some(c) => value[0][*c] = 2.125.into(),
            None => value[0] = 2.125.into(),
        };
        base.set(key, value.clone());
        edit.set_origin(base);
        match col {
            Some(c) => value[0][*c] = 78.into(),
            None => value[0] = 78.into(),
        };
        edit.set(key, value);
        h.state_mut().1 = i;
        h.run_steps(1);
        let id = col.map_or_else(|| format!("{key}.0"), |c| format!("{key}.0.{c}"));
        let pos = h.ctx.read_response(Id::unique(("adjustment", id)).with("slider")).unwrap().rect.center();
        double_click(&mut h, pos);
        let edit = h.state().0.edit_state();
        assert_eq!(edit.settings().value(key), edit.origin().value(key), "{key}");
        h.run_steps(20);
    }
}
#[test]
fn develop_curve_double_click_restores_the_imported_points() {
    let imported = [[0., 0.], [0.35, 0.27], [1., 1.]];
    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 320.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, state: &mut (curve::CurveEditor, Vec<[f64; 2]>)| {
                for signal in curve::develop_editor(ui, &mut state.0, &state.1, false, None, &imported) {
                    if let curve::Signal::Changed(points) = signal {
                        state.1 = points;
                    }
                }
            },
            (curve::CurveEditor::default(), vec![[0., 0.], [0.4, 0.7], [1., 1.]]),
        );
    let pos = h.state().0.rect.unwrap().center();
    double_click(&mut h, pos);
    assert_eq!(h.state().1.as_slice(), imported);
}

#[test]
fn pending_and_missing_dng_exposure_slider_allows_drag_and_defers_or_reports_double_click() {
    use crate::document::catalog::{
        origin::{DngExposure, DngKind},
        CatalogDocument,
    };
    use crate::{adjustments, context::AppContext, document::Document, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::{Arc, OnceLock};

    let temp = tempfile::tempdir().unwrap();
    let pending_path = temp.path().join("pending.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &pending_path).unwrap();
    let missing_path = temp.path().join("missing.dng");

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let pending_id = catalog.add(pending_path.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
    let missing_id = catalog.add(missing_path.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let slot = Arc::new(OnceLock::new());
    doc.edit_mut().pending_exposure = Some(DngExposure::with_slot(pending_path, slot, 0.75, 1.5));

    let spec = adjustments::spec("exposure").unwrap();
    let cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 80.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.slider(ui, spec, true);
            },
            cx,
        );
    h.run_steps(1);

    // Dragging the slider works while pending (slider is not disabled).
    let slider_rect = h.ctx.read_response(Id::unique(("adjustment", "exposure")).with("slider")).unwrap().rect;
    let right_pt = egui::pos2(slider_rect.right() - 12.0, slider_rect.center().y);
    h.event(egui::Event::PointerMoved(right_pt));
    h.event(egui::Event::PointerButton {
        pos: right_pt,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(1);
    h.event(egui::Event::PointerButton {
        pos: right_pt,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(1);
    let dragged = h.state().settings().f64("exposure");
    assert!(dragged > 0.0, "exposure slider should accept drags while pending, got {dragged}");
    h.state_mut().flush();

    // Double-clicking on the current handle position defers the reset until linear_raw arrives.
    h.run_steps(20);
    double_click(&mut h, right_pt);
    assert!(h.state().doc.pending_origin());
    assert_eq!(h.state().settings().f64("exposure"), dragged);
    h.state_mut().doc.set_linear_raw(pending_id, true);
    h.state_mut().flush();
    assert!(!h.state().doc.pending_origin());
    assert_eq!(h.state().settings().f64("exposure"), 0.75);

    // Switch to the missing legacy DNG: double-click leaves exposure unchanged and reports a plain message.
    let idx = h.state().doc.index_of(missing_id).unwrap();
    h.state_mut().doc.select(idx);
    let miss_slot = Arc::new(OnceLock::new());
    let _ = miss_slot.set(DngKind::Missing);
    h.state_mut().doc.edit_mut().pending_exposure = Some(DngExposure::with_slot(missing_path, miss_slot, 0.75, 1.5));
    h.state_mut().status.clear();
    h.run_steps(20);
    // Double-click at the handle for -2.0 so click 1 does not drag the value.
    let track = slider_rect.shrink2(egui::vec2(4.0, 0.0));
    let frac = ((-2.0 - spec.low) / (spec.high - spec.low)) as f32;
    let handle_pt = egui::pos2(track.left() + track.width() * frac, slider_rect.center().y);
    double_click(&mut h, handle_pt);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().doc.pending_origin() {
        h.state_mut().flush();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.state_mut().flush();
    assert_eq!(h.state().settings().f64("exposure"), -2.0);
    assert_eq!(
        h.state().status,
        crate::text::tr(crate::document::catalog::origin::unavailable_message(DngKind::Missing))
    );
}

#[test]
fn auto_sync_slider_double_click_resets_each_selected_photo_to_its_own_start() {
    use crate::document::catalog::{import, CatalogDocument};
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Linear DNG (exposure 0.75, sharpen 60), mosaic NEF (exposure 1.5, sharpen 60), and JPEG (exposure 0.0, sharpen 0).
    let dng = temp.path().join("linear.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &dng).unwrap();
    let dng_id = import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    let nef = temp.path().join("mosaic.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

    let jpg = temp.path().join("rendered.jpg");
    image::RgbImage::from_pixel(32, 24, image::Rgb([100, 120, 140])).save(&jpg).unwrap();
    let jpg_id = import::import_files(&catalog, std::slice::from_ref(&jpg), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // Edit exposure, sharpen, ai_denoise, and contrast on all 3 photos.
    for id in [dng_id, nef_id, jpg_id] {
        let mut s = cx.doc.stored_settings_of(id).unwrap();
        s.set("exposure", -2.5);
        s.set("sharpen", 15);
        s.set("ai_denoise", 35);
        s.set("contrast", 22);
        cx.doc.edit_photos(&[id], &[s], "Edit").unwrap();
    }
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.state::<crate::commands::sync::SyncState>().auto = true;

    let exp_spec = adjustments::spec("exposure").unwrap();
    let sharp_spec = adjustments::spec("sharpen").unwrap();
    let ai_spec = adjustments::Spec {
        key: "ai_denoise",
        label: "AI 노이즈 제거",
        low: 0.0,
        high: 100.0,
        scale: 1.0,
        reset: adjustments::Reset::Zero,
        place: adjustments::Place::Panel("detail"),
    };

    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 160.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.slider(ui, exp_spec, true);
                cx.slider(ui, sharp_spec, true);
                cx.slider(ui, &ai_spec, true);
            },
            cx,
        );
    h.run_steps(1);

    for key in ["exposure", "sharpen", "ai_denoise"] {
        let pos = h.ctx.read_response(Id::unique(("adjustment", key)).with("slider")).unwrap().rect.center();
        double_click(&mut h, pos);
        h.state_mut().flush();
        h.run_steps(20);
    }

    let dng_s = h.state().doc.stored_settings_of(dng_id).unwrap();
    let nef_s = h.state().doc.stored_settings_of(nef_id).unwrap();
    let jpg_s = h.state().doc.stored_settings_of(jpg_id).unwrap();
    assert_eq!(dng_s.f64("exposure"), 0.75);
    assert_eq!(nef_s.f64("exposure"), 1.5);
    assert_eq!(jpg_s.f64("exposure"), 0.0);
    assert_eq!(dng_s.i64("sharpen"), 60);
    assert_eq!(nef_s.i64("sharpen"), 60);
    assert_eq!(jpg_s.i64("sharpen"), 0);
    assert_eq!(dng_s.i64("ai_denoise"), 0);
    assert_eq!(nef_s.i64("ai_denoise"), 0);
    assert_eq!(jpg_s.i64("ai_denoise"), 0);
    // Unrelated edited sliders are preserved on all 3 photos.
    assert_eq!(dng_s.i64("contrast"), 22);
    assert_eq!(nef_s.i64("contrast"), 22);
    assert_eq!(jpg_s.i64("contrast"), 22);
}

#[test]
fn non_raw_auto_sync_slider_double_click_matches_070_scalar_list_point_and_panel_switches() {
    use crate::commands::sync::{auto_changes, auto_synced, fitted, SyncState};
    use crate::document::catalog::{import, CatalogDocument};
    use crate::panels::controls::list_spec;
    use crate::state::settings_eq;
    use crate::tools::point_color::{self, PointColors, CONTROLS};
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut ids = Vec::new();
    for name in ["a.jpg", "b.jpg"] {
        let path = temp.path().join(name);
        image::RgbImage::from_pixel(16, 16, image::Rgb([100, 110, 120])).save(&path).unwrap();
        let id =
            import::import_files(&catalog, std::slice::from_ref(&path), &[], &AtomicBool::new(false), &|_, _, _| {})
                .unwrap()
                .added[0] as u64;
        ids.push(id);
    }
    let (id1, id2) = (ids[0], ids[1]);
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    // Seed photo 1 and photo 2 with distinct scalar, list (HSL, parametric), point_colors, and panels_off.
    let mut s1 = grainy_core::defaults();
    s1.set("grain", 25);
    let mut hsl1 = s1.value("hsl").clone();
    hsl1[0][0] = json!(30);
    hsl1[0][1] = json!(20);
    hsl1[1][0] = json!(15);
    s1.set("hsl", hsl1);
    s1.set("parametric", json!([25, 10, -5, 0]));
    let mut pt1 = point_color::new_point([0.8, 0.2, 0.1]);
    pt1["hue"] = json!(20);
    pt1["saturation"] = json!(15);
    s1.set("point_colors", json!([pt1]));

    let mut s2 = grainy_core::defaults();
    s2.set("grain", 0);
    s2.set("vignette", 40);
    let mut hsl2 = s2.value("hsl").clone();
    hsl2[0][0] = json!(10);
    hsl2[0][1] = json!(-40);
    hsl2[1][0] = json!(50);
    s2.set("hsl", hsl2);
    s2.set("parametric", json!([10, 40, 20, -30]));
    let mut pt2 = point_color::new_point([0.1, 0.8, 0.2]);
    pt2["hue"] = json!(40);
    pt2["saturation"] = json!(30);
    s2.set("point_colors", json!([pt2]));
    s2.set("panels_off", json!(["effects", "mixer", "curve"]));

    cx.doc.edit_photos(&[id1, id2], &[s1.clone(), s2.clone()], "Seed").unwrap();
    cx.doc.select(0);
    cx.doc.toggle_selected(1);
    cx.flush();
    cx.state::<SyncState>().auto = true;
    cx.state::<PointColors>().select(0);

    let grain_spec = adjustments::spec("grain").unwrap();
    let hsl_spec = list_spec("hsl", -100.0, 100.0);
    let param_spec = list_spec("parametric", -100.0, 100.0);
    let pt_hue_spec = Spec {
        key: "point_colors",
        label: "",
        low: CONTROLS[3].2,
        high: CONTROLS[3].3,
        scale: CONTROLS[3].4,
        reset: adjustments::Reset::Value(CONTROLS[3].5),
        place: adjustments::Place::Panel(""),
    };

    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 260.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.slider(ui, grain_spec, true);
                cx.list_slider(ui, &hsl_spec, "색상", 0, Some(0));
                cx.list_slider(ui, &param_spec, "암부 곡선", 0, None);
                let settings = cx.settings().clone();
                let (values, enabled) = cx.state::<PointColors>().shown(&settings);
                let event = meter(ui, "point.hue", "색상", &pt_hue_spec, values[3], pt_hue_spec.reset_value(), enabled);
                if let Some(value) = event.set {
                    let state = std::mem::take(cx.state::<PointColors>());
                    state.changed(cx.doc.edit_mut(), "hue", value);
                    *cx.state::<PointColors>() = state;
                }
                cx.doc.edit_mut().finish_slider(
                    "보정 변경",
                    event,
                    &pt_hue_spec,
                    crate::state::SliderPart::Point(0, "hue"),
                );
            },
            cx,
        );
    h.run_steps(1);

    let keys = h.state().state_ref::<SyncState>().unwrap().copy_keys.clone();
    let info2 = h.state().doc.photo_info(id2);

    for (widget_id, label) in [
        ("grain", "scalar+panel_switch"),
        ("hsl.0.0", "hsl_list"),
        ("parametric.0", "parametric_curve_list"),
        ("point.hue", "point_color"),
    ] {
        let open_before = h.state().settings().clone();
        let peer_before = h.state().doc.stored_settings_of(id2).unwrap();
        let slider_rect = h.ctx.read_response(Id::unique(("adjustment", widget_id)).with("slider")).unwrap().rect;
        // Double-click the label so click 1 never drags the track before click 2 triggers reset.
        let pos = egui::pos2(slider_rect.left() + 16.0, slider_rect.top() - 6.0);
        double_click(&mut h, pos);
        let open_after = h.state().settings().clone();
        assert!(!settings_eq(&open_before, &open_after), "{label}: double-click must actually change open photo");
        // Compute exact 0.7.0 / 97f5c1cd expectation from the open photo's commit.
        let commit = crate::state::Commit {
            label: "보정 변경".into(),
            whole_reset: false,
            slider_reset: None,
            sync_scope: crate::state::SyncScope::Live,
            previous: open_before,
            settings: open_after.clone(),
        };
        let (changes, panels) = auto_changes(&commit, &keys);
        let expected_peer =
            fitted(&auto_synced(&changes, &panels, &open_after, &peer_before, &info2).unwrap(), &info2).unwrap();

        h.state_mut().flush();
        let actual_peer = h.state().doc.stored_settings_of(id2).unwrap();
        assert!(
            settings_eq(&actual_peer, &expected_peer),
            "{label}: JPEG->JPEG diverged from 0.7.0/97f5c1cd: diff={:?}",
            crate::state::changed_keys(&expected_peer, &actual_peer),
        );
        h.run_steps(20);
    }
}

#[test]
fn raw_or_mixed_auto_sync_slider_double_click_blocks_out_of_group_linked_values_and_switches() {
    use crate::commands::sync::SyncState;
    use crate::document::catalog::{import, CatalogDocument};
    use crate::state::settings_eq;
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Open photo 1: linear DNG (RAW).
    let dng1 = temp.path().join("open.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &dng1).unwrap();
    let dng1_id =
        import::import_files(&catalog, std::slice::from_ref(&dng1), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;

    // Peer photo 2: mosaic NEF (RAW).
    let nef = temp.path().join("peer.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

    // Peer photo 3: JPEG (non-RAW).
    let jpg = temp.path().join("peer.jpg");
    image::RgbImage::from_pixel(16, 16, image::Rgb([100, 120, 140])).save(&jpg).unwrap();
    let jpg_id = import::import_files(&catalog, std::slice::from_ref(&jpg), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.state::<SyncState>().auto = true;

    let hi_spec = adjustments::spec("highlights").unwrap();
    let pf_spec = adjustments::spec("photo_filter_density").unwrap();
    let rk_spec = adjustments::spec("raw_kelvin").unwrap();

    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 220.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.slider(ui, hi_spec, true);
                cx.slider(ui, pf_spec, true);
                let val = cx.settings().f64("raw_kelvin");
                let origin = cx.edit_state().meter_origin(rk_spec, cx.edit_state().origin().f64("raw_kelvin"));
                let event = meter(ui, rk_spec.key, rk_spec.label, rk_spec, val, origin, true);
                if event.reset && cx.edit_state().raw_origin().is_some() {
                    crate::commands::raw::reset_white_control(cx.doc.edit_mut(), rk_spec.key);
                } else if let Some(v) = event.set {
                    let tint = cx.settings().f64("raw_tint");
                    crate::commands::raw::raw_temperature_changed(cx.doc.edit_mut(), v, tint);
                }
                cx.doc.edit_mut().finish_slider("보정 변경", event, rk_spec, crate::state::SliderPart::White);
            },
            cx,
        );
    h.run_steps(1);

    let label_pos = |h: &Harness<'_, AppContext>, key: &str| {
        let r = h.ctx.read_response(Id::unique(("adjustment", key)).with("slider")).unwrap().rect;
        egui::pos2(r.left() + 16.0, r.top() - 6.0)
    };

    // Case 1: Only "highlights" in copy_keys (NOT "tone_version").
    // Peer JPEG has tone_version=2, highlights=25, shadows=15 -> highlights resets to 0, tone_version MUST stay 2!
    h.state_mut().state::<SyncState>().auto = false;
    let mut jpg_pv2 = grainy_core::defaults();
    jpg_pv2.set("tone_version", 2);
    jpg_pv2.set("highlights", 25);
    jpg_pv2.set("shadows", 15);
    h.state_mut().doc.edit_photos(&[jpg_id], &[jpg_pv2.clone()], "SeedPV2").unwrap();
    h.state_mut().doc.edit_mut().set("highlights", 30);
    h.state_mut().doc.edit_mut().commit("EditHi");
    h.state_mut().flush();
    h.state_mut().state::<SyncState>().copy_keys = ["highlights".to_owned()].into_iter().collect();
    h.state_mut().state::<SyncState>().auto = true;
    h.run_steps(1);
    let pos = label_pos(&h, "highlights");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let mut expected_jpg_pv2 = jpg_pv2.clone();
    expected_jpg_pv2.set("highlights", 0);
    let actual_jpg_pv2 = h.state().doc.stored_settings_of(jpg_id).unwrap();
    assert!(
        settings_eq(&actual_jpg_pv2, &expected_jpg_pv2),
        "out-of-group tone_version changed on JPEG: {:?}",
        crate::state::changed_keys(&expected_jpg_pv2, &actual_jpg_pv2),
    );
    h.run_steps(20);

    // Case 2: Only "photo_filter_density" in copy_keys (NOT "photo_filter_enabled").
    // Peer JPEG has photo_filter_enabled=false, photo_filter_density=60 -> density resets to 25, enabled MUST stay false!
    h.state_mut().state::<SyncState>().auto = false;
    let mut jpg_pf = grainy_core::defaults();
    jpg_pf.set("photo_filter_enabled", false);
    jpg_pf.set("photo_filter_density", 60);
    h.state_mut().doc.edit_photos(&[jpg_id], &[jpg_pf.clone()], "SeedPF").unwrap();
    h.state_mut().doc.edit_mut().set("photo_filter_density", 80);
    h.state_mut().doc.edit_mut().commit("EditPF");
    h.state_mut().flush();
    h.state_mut().state::<SyncState>().copy_keys = ["photo_filter_density".to_owned()].into_iter().collect();
    h.state_mut().state::<SyncState>().auto = true;
    h.run_steps(1);
    let pos = label_pos(&h, "photo_filter_density");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let mut expected_jpg_pf = jpg_pf.clone();
    expected_jpg_pf.set("photo_filter_density", 25);
    let actual_jpg_pf = h.state().doc.stored_settings_of(jpg_id).unwrap();
    assert!(
        settings_eq(&actual_jpg_pf, &expected_jpg_pf),
        "out-of-group photo_filter_enabled changed on JPEG: {:?}",
        crate::state::changed_keys(&expected_jpg_pf, &actual_jpg_pf),
    );
    h.run_steps(20);

    // Case 3: Only "raw_kelvin" in copy_keys (NOT "raw_mode", "raw_neutral", "raw_tint").
    // Peer NEF has raw_mode="custom", raw_kelvin=7000, raw_tint=25 -> only raw_kelvin resets, raw_mode & raw_tint stay!
    h.state_mut().state::<SyncState>().auto = false;
    let mut nef_wb = nef_start.clone();
    nef_wb.set("raw_mode", "custom");
    nef_wb.set("raw_kelvin", 7000);
    nef_wb.set("raw_tint", 25);
    h.state_mut().doc.edit_photos(&[nef_id], &[nef_wb.clone()], "SeedWB").unwrap();
    crate::commands::raw::raw_temperature_changed(h.state_mut().doc.edit_mut(), 7200.0, 18.0);
    h.state_mut().doc.edit_mut().commit("EditWB");
    h.state_mut().flush();
    h.state_mut().state::<SyncState>().copy_keys = ["raw_kelvin".to_owned()].into_iter().collect();
    h.state_mut().state::<SyncState>().auto = true;
    h.run_steps(1);
    let pos = label_pos(&h, "raw_kelvin");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let mut expected_nef_wb = nef_wb.clone();
    expected_nef_wb.set("raw_kelvin", nef_start.value("raw_kelvin").clone());
    let actual_nef_wb = h.state().doc.stored_settings_of(nef_id).unwrap();
    assert!(
        settings_eq(&actual_nef_wb, &expected_nef_wb),
        "out-of-group WB linked fields changed on NEF: {:?}",
        crate::state::changed_keys(&expected_nef_wb, &actual_nef_wb),
    );
    h.run_steps(20);

    // Case 4: Only "raw_mode" in copy_keys (NOT "raw_kelvin") -> double-clicking "raw_kelvin" on open RAW
    // MUST NOT broadcast raw_mode to peer NEF because the double-clicked control's key is outside copy_keys!
    h.state_mut().state::<SyncState>().auto = false;
    h.state_mut().doc.edit_photos(&[nef_id], &[nef_wb.clone()], "SeedWB2").unwrap();
    crate::commands::raw::raw_temperature_changed(h.state_mut().doc.edit_mut(), 6800.0, 12.0);
    h.state_mut().doc.edit_mut().commit("EditWB2");
    h.state_mut().flush();
    h.state_mut().state::<SyncState>().copy_keys = ["raw_mode".to_owned()].into_iter().collect();
    h.state_mut().state::<SyncState>().auto = true;
    h.run_steps(1);
    let pos = label_pos(&h, "raw_kelvin");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let actual_nef_wb2 = h.state().doc.stored_settings_of(nef_id).unwrap();
    assert!(
        settings_eq(&actual_nef_wb2, &nef_wb),
        "peer NEF changed even though double-clicked key raw_kelvin was outside copy_keys: {:?}",
        crate::state::changed_keys(&nef_wb, &actual_nef_wb2),
    );
    let _ = dng1_id;
}

#[test]
fn label_double_click_matches_track_double_click_and_respects_enabled() {
    use crate::commands::sync::SyncState;
    use crate::document::catalog::{import, CatalogDocument};
    use crate::state::settings_eq;
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let run = |click_label: bool| {
        let temp = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(temp.path().join("library")).unwrap();

        let dng = temp.path().join("open.dng");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
        std::fs::copy(&fixture, &dng).unwrap();
        let dng_id =
            import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
                .unwrap()
                .added[0] as u64;

        let nef = temp.path().join("peer.nef");
        let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
        let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
        let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

        let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
        doc.refresh_now().unwrap();
        let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
        cx.doc.select(0);
        cx.doc.toggle_selected(1);
        cx.flush();

        let open_start = cx.settings().clone();
        let mut open_edited = open_start.clone();
        open_edited.set("exposure", 2.4);
        open_edited.set("raw_mode", "custom");
        open_edited.set("raw_kelvin", 7100.0);
        open_edited.set("raw_tint", 22.0);
        open_edited.set("contrast", 35.0);
        let mut nef_edited = nef_start.clone();
        nef_edited.set("exposure", 3.1);
        nef_edited.set("raw_mode", "custom");
        nef_edited.set("raw_kelvin", 7800.0);
        nef_edited.set("raw_tint", -19.0);
        nef_edited.set("contrast", 40.0);
        cx.doc.edit_photos(&[dng_id, nef_id], &[open_edited, nef_edited], "Seed").unwrap();
        cx.doc.select(0);
        cx.doc.toggle_selected(1);
        cx.flush();
        cx.state::<SyncState>().auto = true;

        let exp_spec = adjustments::spec("exposure").unwrap();
        let rk_spec = adjustments::spec("raw_kelvin").unwrap();
        let con_spec = adjustments::spec("contrast").unwrap();

        let mut h = Harness::builder()
            .with_size(egui::vec2(360., 220.))
            .with_step_dt(0.02)
            .with_context_setup(|ctx| {
                crate::fonts::install(ctx);
                crate::theme::apply(ctx);
            })
            .build_ui_state(
                |ui, cx: &mut AppContext| {
                    cx.slider(ui, exp_spec, true);
                    let val = cx.settings().f64("raw_kelvin");
                    let origin = cx.edit_state().meter_origin(rk_spec, cx.edit_state().origin().f64("raw_kelvin"));
                    let event = meter(ui, rk_spec.key, rk_spec.label, rk_spec, val, origin, true);
                    if event.reset && cx.edit_state().raw_origin().is_some() {
                        crate::commands::raw::reset_white_control(cx.doc.edit_mut(), rk_spec.key);
                    } else if let Some(v) = event.set {
                        let tint = cx.settings().f64("raw_tint");
                        crate::commands::raw::raw_temperature_changed(cx.doc.edit_mut(), v, tint);
                    }
                    cx.doc.edit_mut().finish_slider("보정 변경", event, rk_spec, crate::state::SliderPart::White);
                    // Disabled slider: double-clicking its label MUST be ignored.
                    ui.add_enabled_ui(false, |ui| {
                        cx.slider(ui, con_spec, true);
                    });
                },
                cx,
            );
        h.run_steps(1);

        let target_pos = |h: &Harness<'_, AppContext>, key: &str| {
            let r = h.ctx.read_response(Id::unique(("adjustment", key)).with("slider")).unwrap().rect;
            if click_label {
                egui::pos2(r.left() + 16.0, r.top() - 6.0)
            } else {
                // Click near right edge so click 1 never coincides with reset value.
                egui::pos2(r.right() - 6.0, r.center().y)
            }
        };

        for key in ["exposure", "raw_kelvin", "contrast"] {
            let pos = target_pos(&h, key);
            double_click(&mut h, pos);
            h.state_mut().flush();
            h.run_steps(20);
        }

        let open_final = h.state().settings().clone();
        let peer_final = h.state().doc.stored_settings_of(nef_id).unwrap();
        // Disabled contrast slider must stay untouched on both photos.
        assert!((open_final.f64("contrast") - 35.0).abs() < 1e-6);
        assert!((peer_final.f64("contrast") - 40.0).abs() < 1e-6);
        // Exact fractional RAW exposure and linked camera WB restored on both photos.
        assert!((open_final.f64("exposure") - 0.75).abs() < 1e-6);
        assert!((peer_final.f64("exposure") - 1.5).abs() < 1e-6);
        assert_eq!(open_final.str("raw_mode"), open_start.str("raw_mode"));
        assert_eq!(peer_final.str("raw_mode"), nef_start.str("raw_mode"));
        assert_eq!(open_final.f64("raw_tint"), open_start.f64("raw_tint"));
        assert_eq!(peer_final.f64("raw_tint"), nef_start.f64("raw_tint"));
        (open_final, peer_final)
    };

    let (label_open, label_peer) = run(true);
    let (track_open, track_peer) = run(false);
    assert!(
        settings_eq(&label_open, &track_open),
        "label vs track open diff: {:?}",
        crate::state::changed_keys(&track_open, &label_open)
    );
    assert!(
        settings_eq(&label_peer, &track_peer),
        "label vs track peer diff: {:?}",
        crate::state::changed_keys(&track_peer, &label_peer)
    );
}

#[test]
fn jpeg_open_raw_target_slider_auto_sync_and_undo_with_exact_counts() {
    use crate::commands::sync::SyncState;
    use crate::document::catalog::{import, CatalogDocument};
    use crate::state::settings_eq;
    use crate::tools::point_color::{self, PointColors, CONTROLS};
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    // Open photo 0: JPEG (non-RAW).
    let jpg = temp.path().join("open.jpg");
    image::RgbImage::from_pixel(16, 16, image::Rgb([110, 120, 130])).save(&jpg).unwrap();
    let jpg_id = import::import_files(&catalog, std::slice::from_ref(&jpg), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    // Peer photo 1: linear DNG (RAW, starting exposure +0.75).
    let dng = temp.path().join("peer.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &dng).unwrap();
    let dng_id = import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
        .unwrap()
        .added[0] as u64;

    // Peer photo 2: NEF already at starting exposure +1.5 (must NOT be counted as changed on exposure reset!).
    let nef = temp.path().join("unchanged.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));

    let dng_start = cx.doc.stored_settings_of(dng_id).unwrap();
    let mut jpg_seed = grainy_core::defaults();
    jpg_seed.set("exposure", 1.2);
    let mut hsl_j = jpg_seed.value("hsl").clone();
    hsl_j[0][0] = json!(35);
    hsl_j[0][1] = json!(20);
    jpg_seed.set("hsl", hsl_j);
    let mut pt_j = point_color::new_point([0.7, 0.2, 0.2]);
    pt_j["hue"] = json!(25);
    pt_j["saturation"] = json!(-15);
    jpg_seed.set("point_colors", json!([pt_j]));

    let mut dng_seed = dng_start.clone();
    dng_seed.set("exposure", 2.5);
    let mut hsl_d = dng_seed.value("hsl").clone();
    hsl_d[0][0] = json!(-40);
    hsl_d[0][1] = json!(55);
    dng_seed.set("hsl", hsl_d);
    let mut pt_d = point_color::new_point([0.2, 0.6, 0.8]);
    pt_d["hue"] = json!(-30);
    pt_d["saturation"] = json!(45);
    dng_seed.set("point_colors", json!([pt_d]));

    cx.doc.edit_photos(&[jpg_id, dng_id], &[jpg_seed.clone(), dng_seed.clone()], "Seed").unwrap();
    cx.doc.select(0);
    cx.doc.select_range(2, false);
    cx.flush();
    cx.state::<SyncState>().auto = true;
    cx.state::<PointColors>().select(0);

    let exp_spec = adjustments::spec("exposure").unwrap();
    let hsl_spec = crate::panels::controls::list_spec("hsl", -100.0, 100.0);
    let pt_hue_spec = Spec {
        key: "point_colors",
        label: "",
        low: CONTROLS[3].2,
        high: CONTROLS[3].3,
        scale: CONTROLS[3].4,
        reset: adjustments::Reset::Value(CONTROLS[3].5),
        place: adjustments::Place::Panel(""),
    };

    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 220.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                cx.slider(ui, exp_spec, true);
                cx.list_slider(ui, &hsl_spec, "색상", 0, Some(0));
                let settings = cx.settings().clone();
                let (values, enabled) = cx.state::<PointColors>().shown(&settings);
                let event = meter(ui, "point.hue", "색상", &pt_hue_spec, values[3], pt_hue_spec.reset_value(), enabled);
                if let Some(value) = event.set {
                    let state = std::mem::take(cx.state::<PointColors>());
                    state.changed(cx.doc.edit_mut(), "hue", value);
                    *cx.state::<PointColors>() = state;
                }
                cx.doc.edit_mut().finish_slider(
                    "보정 변경",
                    event,
                    &pt_hue_spec,
                    crate::state::SliderPart::Point(0, "hue"),
                );
            },
            cx,
        );
    h.run_steps(1);

    let label_pos = |h: &Harness<'_, AppContext>, widget_id: &str| {
        let r = h.ctx.read_response(Id::unique(("adjustment", widget_id)).with("slider")).unwrap().rect;
        egui::pos2(r.left() + 16.0, r.top() - 6.0)
    };

    // 1. Double-click exposure on open JPEG: JPEG -> 0.0, peer linear DNG -> +0.75, unchanged NEF stays +1.5.
    // Exact changed count must be 2 (open JPEG + peer DNG), NOT 3!
    let pos = label_pos(&h, "exposure");
    double_click(&mut h, pos);
    h.state_mut().flush();
    assert!((h.state().settings().f64("exposure") - 0.0).abs() < 1e-6);
    let dng_after_exp = h.state().doc.stored_settings_of(dng_id).unwrap();
    let mut expected_dng = dng_seed.clone();
    expected_dng.set("exposure", 0.75);
    assert!(
        settings_eq(&dng_after_exp, &expected_dng),
        "peer DNG exposure diff: {:?}",
        crate::state::changed_keys(&expected_dng, &dng_after_exp)
    );
    assert!(settings_eq(&h.state().doc.stored_settings_of(nef_id).unwrap(), &nef_start));
    assert_eq!(
        h.state().status(),
        "Auto Sync · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );

    // 2. Double-click hsl[0][0] on open JPEG -> peer DNG only resets hsl[0][0], keeping hsl[0][1]=55!
    h.run_steps(20);
    let pos = label_pos(&h, "hsl.0.0");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let dng_after_hsl = h.state().doc.stored_settings_of(dng_id).unwrap();
    let mut expected_dng_hsl = expected_dng.clone();
    let mut hsl = expected_dng_hsl.value("hsl").clone();
    hsl[0][0] = dng_start.value("hsl")[0][0].clone();
    expected_dng_hsl.set("hsl", hsl);
    assert!(
        settings_eq(&dng_after_hsl, &expected_dng_hsl),
        "peer DNG hsl diff: {:?}",
        crate::state::changed_keys(&expected_dng_hsl, &dng_after_hsl)
    );

    // 3. Double-click point_color hue on open JPEG -> peer DNG only resets hue to 0, keeping saturation=45 and its own target color!
    h.run_steps(20);
    let pos = label_pos(&h, "point.hue");
    double_click(&mut h, pos);
    h.state_mut().flush();
    let dng_after_pt = h.state().doc.stored_settings_of(dng_id).unwrap();
    let mut expected_dng_pt = expected_dng_hsl.clone();
    let mut pts = expected_dng_pt.value("point_colors").clone();
    pts[0]["hue"] = json!(0.0);
    expected_dng_pt.set("point_colors", pts);
    assert!(
        settings_eq(&dng_after_pt, &expected_dng_pt),
        "peer DNG point_color diff: {:?}",
        crate::state::changed_keys(&expected_dng_pt, &dng_after_pt)
    );

    // 4. Undo on open JPEG (3 steps) restores jpg_seed exactly, without touching peer DNG.
    for _ in 0..3 {
        assert!(h.state_mut().doc.edit_mut().undo());
        h.state_mut().flush();
    }
    assert!(settings_eq(h.state().settings(), &jpg_seed));
    assert!(settings_eq(&h.state().doc.stored_settings_of(dng_id).unwrap(), &expected_dng_pt));

    // 5. Switch to peer DNG: verify exact history labels & 3 Auto Sync undo steps restoring dng_seed!
    h.state_mut().doc.select(1);
    h.state_mut().flush();
    let labels: Vec<String> = h.state().doc.history_rows().iter().take(3).map(|r| r.label.clone()).collect();
    assert_eq!(labels, vec!["Auto Sync 이전", "Auto Sync 이전", "Auto Sync 이전"]);
    for _ in 0..3 {
        assert!(h.state_mut().doc.edit_mut().undo());
        h.state_mut().flush();
    }
    assert!(settings_eq(h.state().settings(), &dng_seed));
}

#[test]
fn preset_amount_double_click_with_auto_sync_scales_peers_without_resetting() {
    use crate::commands::presets;
    use crate::commands::sync::SyncState;
    use crate::document::catalog::{import, CatalogDocument};
    use crate::state::settings_eq;
    use crate::{adjustments, context::AppContext, render::TestCard};
    use grainy_catalog::Catalog;
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();

    let dng = temp.path().join("open.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &dng).unwrap();
    let _dng_id =
        import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap()
            .added[0] as u64;

    let nef = temp.path().join("peer.nef");
    let nef_info = json!({"format":"NEF","iso":400,"raw_default_applied":["RAW 기본 현상"]});
    let (nef_start, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef), None).unwrap();
    let nef_id = catalog.add(nef.to_str().unwrap(), Some(&nef_start), Some(&nef_info), false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.toggle_selected(1);
    cx.flush();
    cx.state::<SyncState>().auto = true;

    // Apply a built-in native preset with Auto Sync ON (Amber film sets contrast=+12, temperature=+16, etc.).
    presets::apply(&mut cx, "Amber film");
    while !cx.jobs.jobs_idle() {
        for done in cx.jobs.poll() {
            done(&mut cx);
        }
        std::thread::yield_now();
    }
    for done in cx.jobs.poll() {
        done(&mut cx);
    }
    cx.flush();
    let open_at_100 = cx.settings().clone();
    let peer_at_100 = cx.doc.stored_settings_of(nef_id).unwrap();
    assert!((open_at_100.f64("contrast") - 12.0).abs() < 1e-6);
    assert!((peer_at_100.f64("contrast") - 12.0).abs() < 1e-6);

    // Lower preset amount to 50% (both open and peer scale to +6).
    presets::change_amount(&mut cx, 50.0, true);
    cx.flush();
    assert!((cx.settings().f64("contrast") - 6.0).abs() < 1e-6);
    assert!((cx.doc.stored_settings_of(nef_id).unwrap().f64("contrast") - 6.0).abs() < 1e-6);

    let mut h = Harness::builder()
        .with_size(egui::vec2(360., 120.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, cx: &mut AppContext| {
                if let Some(amount) = presets::amount(cx) {
                    let event = crate::widgets::adjustment(ui, &adjustments::PRESET_AMOUNT, amount, true);
                    if event.set.is_some() || event.commit {
                        presets::change_amount(cx, event.set.unwrap_or(amount), event.commit);
                    }
                }
            },
            cx,
        );
    h.run_steps(1);

    // Double-click preset amount label -> must restore 100% preset strength (+12) on both photos, NOT reset them!
    let r =
        h.ctx.read_response(Id::unique(("adjustment", adjustments::PRESET_AMOUNT.key)).with("slider")).unwrap().rect;
    double_click(&mut h, egui::pos2(r.left() + 16.0, r.top() - 6.0));
    h.state_mut().flush();
    assert!(
        settings_eq(h.state().settings(), &open_at_100),
        "open photo after PRESET_AMOUNT double-click: {:?}",
        crate::state::changed_keys(&open_at_100, h.state().settings())
    );
    let peer_after = h.state().doc.stored_settings_of(nef_id).unwrap();
    assert!(
        settings_eq(&peer_after, &peer_at_100),
        "peer photo must return to 100% preset strength, not reset: {:?}",
        crate::state::changed_keys(&peer_at_100, &peer_after)
    );
    assert!(!settings_eq(&peer_after, &nef_start));
}

#[test]
fn untouched_raw_panel_headers_show_no_dot_summary_or_tooltip() {
    use crate::document::catalog::{import, CatalogDocument};
    use crate::{context::AppContext, panels, render::TestCard};
    use grainy_catalog::Catalog;
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let dng = temp.path().join("untouched.dng");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files/linear.dng");
    std::fs::copy(&fixture, &dng).unwrap();
    import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {}).unwrap();

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.flush();
    cx.expanded = vec!["basic", "detail"];

    let mut develop_panels = panels::registry();
    let mut h = Harness::builder()
        .with_size(egui::vec2(340., 800.))
        .with_step_dt(0.02)
        .with_context_setup(|ctx| {
            crate::fonts::install(ctx);
            crate::theme::apply(ctx);
        })
        .build_ui_state(
            move |ui, cx: &mut AppContext| {
                panels::column::develop_column(ui, cx, &mut develop_panels);
            },
            cx,
        );
    h.run_steps(2);

    // Untouched linear DNG has exposure=+0.75, blacks=-30, sharpen=60, chroma_nr=25, etc.
    // Every panel header must report NO dot/tooltip (`panel_dot` widget is absent) and NO summary.
    for (key, _) in panels::PANELS {
        assert!(
            h.ctx.read_response(Id::unique(("panel_dot", key))).is_none(),
            "untouched RAW panel `{key}` unexpectedly showed dot/tooltip"
        );
    }
    assert!(h.state().edit_state().changed_values().is_empty());

    // Edit contrast -> basic panel gets dot/tooltip, detail still has none.
    h.state_mut().doc.edit_mut().set("contrast", 25.0);
    h.state_mut().doc.edit_mut().commit("Edit");
    h.state_mut().flush();
    h.run_steps(2);
    assert!(h.ctx.read_response(Id::unique(("panel_dot", "basic"))).is_some());
    assert!(h.ctx.read_response(Id::unique(("panel_dot", "detail"))).is_none());

    // Reset -> dot/tooltip disappears again.
    h.state_mut().run("develop.reset");
    h.state_mut().flush();
    h.run_steps(2);
    for (key, _) in panels::PANELS {
        assert!(
            h.ctx.read_response(Id::unique(("panel_dot", key))).is_none(),
            "reset RAW panel `{key}` still showed dot/tooltip"
        );
    }
}
