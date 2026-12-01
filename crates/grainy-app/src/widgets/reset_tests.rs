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
