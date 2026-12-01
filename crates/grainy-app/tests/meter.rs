//! The slider row on its own: where it reacts to the pointer, and where it must not.

use eframe::egui::{self, Id, Pos2};
use egui_kittest::Harness;
use grainy_app::{adjustments, widgets};

struct Row {
    value: f64,
    ui_enabled: bool,
    label: &'static str,
}

fn row(label: &'static str, ui_enabled: bool, height: f32) -> Harness<'static, Row> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(360.0, height))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(|ctx| {
            grainy_app::fonts::install(ctx);
            grainy_app::theme::apply(ctx);
        })
        .build_ui_state(
            |ui, state: &mut Row| {
                let spec = adjustments::spec("contrast").unwrap();
                ui.add_enabled_ui(state.ui_enabled, |ui| {
                    ui.set_width(300.0);
                    let event = widgets::adjustment_row(ui, "test", state.label, spec, state.value, true);
                    if let Some(value) = event.set {
                        state.value = value;
                    }
                });
            },
            Row { value: 40.0, ui_enabled, label },
        );
    harness.run_steps(2);
    harness
}

fn slider(harness: &Harness<'static, Row>) -> egui::Rect {
    harness.ctx.read_response(Id::unique(("adjustment", "test")).with("slider")).unwrap().rect
}

/// The middle of the label, above the track.
fn label(harness: &Harness<'static, Row>) -> Pos2 {
    let slider = slider(harness);
    Pos2::new(slider.left() + 14.0, slider.top() - 6.0)
}

fn click(harness: &mut Harness<'static, Row>, pos: Pos2) {
    harness.hover_at(pos);
    harness.run_steps(1);
    harness.drag_at(pos);
    harness.run_steps(1);
    harness.drop_at(pos);
    harness.run_steps(1);
}

#[test]
fn a_label_double_click_resets_only_an_enabled_row() {
    for (ui_enabled, expected) in [(true, 0.0), (false, 40.0)] {
        let mut harness = row("Contrast", ui_enabled, 1000.0);
        let pos = label(&harness);
        click(&mut harness, pos);
        assert_eq!(harness.state().value, 40.0, "one click on the label changes nothing");
        click(&mut harness, pos);
        assert_eq!(harness.state().value, expected, "ui enabled: {ui_enabled}");
    }
}

#[test]
fn the_track_is_tall_enough_to_grab() {
    for (height, least) in [(1000.0, 14.0), (768.0, 12.5)] {
        let harness = row("Contrast", true, height);
        let rect = slider(&harness);
        assert!(rect.height() >= least, "{height}: {rect:?}");
    }
}

#[test]
fn a_shortened_label_shows_its_full_text() {
    let long = "A label that is far too long to fit beside the number of this slider row";
    let id = Id::unique(("adjustment", "test")).with("label");
    assert!(row(long, true, 1000.0).ctx.read_response(id).is_some());
    assert!(row("Contrast", true, 1000.0).ctx.read_response(id).is_none());
}
