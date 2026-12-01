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
