//! Widgets drawn to look like the oracle's Qt widgets under `STYLE`: buttons, section titles, fold-outs, check
//! boxes, the panel switch and edited dot, and the slider row (`Adjustment` in luma/widgets.py).

pub(crate) mod basic_keys;
pub mod curve;

use std::sync::Arc;

use crate::adjustments::Spec;
use crate::text::tr;
use crate::theme as t;
use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Galley, Id, Pos2, Rect, Response, Role, Sense, Shape,
    Stroke, StrokeKind, TextFormat, Ui, Vec2, WidgetInfo,
};

/// Four open corners leave the photograph or focused control visible.
pub fn brackets(painter: &egui::Painter, rect: Rect, arm: f32) {
    let arm = arm.min(rect.width() * 0.35).min(rect.height() * 0.35);
    for (corner, dx, dy) in [
        (rect.left_top(), arm, arm),
        (rect.right_top(), -arm, arm),
        (rect.left_bottom(), arm, -arm),
        (rect.right_bottom(), -arm, -arm),
    ] {
        let points = [corner + Vec2::new(dx, 0.0), corner, corner + Vec2::new(0.0, dy)];
        for (width, color) in [(4.0, t::WINDOW), (2.0, Color32::WHITE)] {
            painter.add(Shape::line(points.to_vec(), Stroke::new(width, color)));
        }
    }
}

/// Use the focused widget's own layer and visible portion, including for popups and modals.
pub fn paint_focus(ctx: &egui::Context) {
    if let Some(response) = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)) {
        if response.interact_rect.is_positive() && !response.is_pointer_button_down_on() {
            let pass = ctx.cumulative_pass_nr();
            let row = ctx.data(|d| d.get_temp::<(u64, Id, Rect, Rect)>(Id::unique("focused_meter_bounds")));
            let (bounds, clip) = row
                .filter(|(stamp, id, _, _)| *stamp == pass && *id == response.id)
                .map_or((response.rect, response.interact_rect), |(_, _, bounds, clip)| (bounds, clip));
            let painter = ctx.layer_painter(response.layer_id).with_clip_rect(clip.intersect(bounds));
            brackets(&painter, bounds.shrink(1.5), 7.0);
        }
    }
}

/// Lays out one line of text.
pub fn galley(ui: &Ui, text: impl Into<String>, font: FontId, color: Color32) -> Arc<Galley> {
    ui.painter().layout_no_wrap(text.into(), font, color)
}

/// Lays out text wrapped at `width`.
pub fn wrapped(ui: &Ui, text: impl Into<String>, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    ui.painter().layout(text.into(), font, color, width)
}

/// Text with extra letter spacing (`letter-spacing` in the stylesheet).
pub fn spaced(ui: &Ui, text: &str, font: FontId, color: Color32, spacing: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.append(text, 0.0, TextFormat { font_id: font, color, extra_letter_spacing: spacing, ..Default::default() });
    ui.painter().layout_job(job)
}

/// The kinds of `QPushButton` in the stylesheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `QPushButton`.
    Normal,
    /// `QPushButton#primary`.
    Primary,
    /// `QPushButton#feedback`.
    Feedback,
    /// `QPushButton#nav`: left-aligned, taller.
    Nav,
}

impl Kind {
    fn padding(self, ui: &Ui) -> Vec2 {
        match self {
            Kind::Normal if t::in_develop_column(ui) => ui.spacing().button_padding,
            Kind::Normal => Vec2::new(11.0, 7.0),
            Kind::Primary => Vec2::new(17.0, 9.0),
            Kind::Feedback => Vec2::new(12.0, 5.0),
            Kind::Nav => Vec2::new(10.0, 10.0),
        }
    }
}

/// A push button. `checked` draws the checked state; `width` fixes the width (else it fits the text).
#[derive(Debug, Clone, Copy)]
pub struct Button<'a> {
    pub text: &'a str,
    pub kind: Kind,
    pub checked: bool,
    pub enabled: bool,
    pub width: Option<f32>,
}

impl<'a> Button<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, kind: Kind::Normal, checked: false, enabled: true, width: None }
    }
    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// The button's size for its text.
    pub fn size(&self, ui: &Ui) -> Vec2 {
        let text = galley(ui, self.text, self.font(), Color32::WHITE);
        let pad = self.kind.padding(ui);
        let border = if self.kind == Kind::Primary { 0.0 } else { 2.0 };
        let height = text.size().y.max(16.0) + 2.0 * pad.y + border;
        Vec2::new(self.width.unwrap_or(text.size().x + 2.0 * pad.x + border), height)
    }

    fn font(&self) -> FontId {
        if self.kind == Kind::Primary || self.checked {
            t::bold(t::FONT_SIZE)
        } else {
            t::font(t::FONT_SIZE)
        }
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let size = self.size(ui);
        let sense = if self.enabled { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        let label = self.text.to_owned();
        let checked = self.checked;
        let enabled = self.enabled && ui.is_enabled();
        response.widget_info(move || {
            if checked {
                WidgetInfo::selected(Role::Button, enabled, true, label.clone())
            } else {
                WidgetInfo::labeled(Role::Button, enabled, label.clone())
            }
        });
        self.paint(ui, rect, &response);
        response
    }

    /// Paints the button in `rect` (already allocated).
    pub fn paint(&self, ui: &Ui, rect: Rect, response: &Response) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        let hover = self.enabled && response.hovered();
        let pressed = self.enabled && response.is_pointer_button_down_on();
        let (fill, border, text) = match self.kind {
            _ if !ui.is_enabled() => (t::BUTTON, Some(t::BUTTON_BORDER), t::VALUE),
            _ if !self.enabled => (t::BUTTON, Some(t::BUTTON_BORDER), t::BUTTON_DISABLED_TEXT),
            Kind::Primary => (if hover { t::PRIMARY_HOVER } else { t::PRIMARY }, None, t::PRIMARY_TEXT),
            Kind::Feedback if pressed => {
                (crate::theme::CHECKED, Some(t::FEEDBACK_HOVER_BORDER), crate::theme::CHECKED_TEXT)
            }
            Kind::Feedback if hover => (t::FEEDBACK_HOVER, Some(t::FEEDBACK_HOVER_BORDER), t::FEEDBACK_HOVER_TEXT),
            Kind::Feedback => (Color32::TRANSPARENT, Some(t::FEEDBACK_BORDER), t::FEEDBACK_TEXT),
            _ if pressed || self.checked => (t::CHECKED, Some(t::CHECKED_BORDER), t::CHECKED_TEXT),
            _ if hover => (t::BUTTON_HOVER, Some(t::BUTTON_HOVER_BORDER), t::TEXT),
            _ => (t::BUTTON, Some(t::BUTTON_BORDER), t::TEXT),
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(5),
            fill,
            border.map_or(Stroke::NONE, |c| Stroke::new(1.0, c)),
            StrokeKind::Inside,
        );
        let pad = self.kind.padding(ui);
        let max_width = rect.width() - if self.kind == Kind::Nav { 2.0 * pad.x } else { 4.0 };
        let mut label = galley(ui, self.text, self.font(), text);
        if label.size().x > max_width {
            label = elided(ui, self.text, self.font(), text, max_width);
        }
        let pos = if self.kind == Kind::Nav {
            Pos2::new(rect.left() + pad.x, rect.center().y - label.size().y / 2.0)
        } else {
            rect.center() - label.size() / 2.0
        };
        painter.galley(pos, label, text);
    }
}

/// A push button of the default kind.
pub fn button(ui: &mut Ui, text: &str) -> Response {
    Button::new(text).show(ui)
}

/// Text cut with "…" at the end to fit `width`.
pub fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "…";
        let g = galley(ui, candidate, font.clone(), color);
        if g.size().x <= width {
            return g;
        }
    }
    galley(ui, "…", font, color)
}

/// Text cut with "…" in the middle to fit `width` (`Qt.TextElideMode.ElideMiddle`).
pub fn elided_middle(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let full = galley(ui, text, font.clone(), color);
    if full.size().x <= width {
        return full;
    }
    // A ten-photo strip can otherwise shape hundreds of progressively shorter filenames per frame.
    // Cache only the chosen text. egui owns the galley and can rebuild it when its atlas changes.
    type Captions = egui::cache::FramePublisher<Id, Arc<str>>;
    let key = Id::unique((
        "fitted_caption",
        text,
        &font.family,
        font.size.to_bits(),
        width.to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
    ));
    let previous = ui.memory_mut(|m| {
        let entries = m.caches.cache::<Captions>();
        let value = entries.get(&key)?.clone();
        entries.set(key, value.clone());
        Some(value)
    });
    if let Some(previous) = previous {
        return galley(ui, previous.as_ref(), font, color);
    }
    let chars: Vec<char> = text.chars().collect();
    let candidate = |keep: usize| {
        let head = keep.div_ceil(2);
        let tail = keep / 2;
        chars[..head].iter().collect::<String>() + "…" + &chars[chars.len() - tail..].iter().collect::<String>()
    };
    let fits = |n| galley(ui, candidate(n), font.clone(), color).size().x <= width;
    let keep = if chars.len() <= 64 {
        (1..chars.len()).rev().find(|&n| fits(n)).unwrap_or_default()
    } else {
        let mut low = 0;
        let mut high = chars.len();
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            if fits(mid) {
                low = mid;
            } else {
                high = mid;
            }
        }
        low
    };
    let fitted: Arc<str> = candidate(keep).into();
    ui.memory_mut(|m| m.caches.cache::<Captions>().set(key, fitted.clone()));
    galley(ui, fitted.as_ref(), font, color)
}

/// Buttons side by side with no gap, filling `width` in equal parts (a row of QPushButtons in a QHBoxLayout
/// whose borders meet). Returns the index of the clicked button.
pub fn button_row(ui: &mut Ui, buttons: &[Button<'_>], width: f32, gap: f32) -> Option<usize> {
    let count = buttons.len().max(1) as f32;
    let each = ((width - gap * (count - 1.0)) / count).floor();
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (i, b) in buttons.iter().enumerate() {
            if b.width(each).show(ui).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// `QLabel#section`: small spaced capitals in the accent colour, with room above and below.
pub fn section(ui: &mut Ui, text: &str) {
    let g = spaced(ui, text, t::bold(10.0), t::SECTION, 2.0);
    let (above, below) = if t::in_develop_column(ui) { (4.0, 2.0) } else { (12.0, 6.0) };
    let width = if ui.layout().main_dir().is_horizontal() { g.size().x } else { ui.available_width() };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, above + g.size().y + below), Sense::hover());
    ui.painter().galley(Pos2::new(rect.left(), rect.top() + above), g, t::SECTION);
}

/// `QLabel#muted`, wrapped to the available width.
pub fn muted(ui: &mut Ui, text: &str) -> Response {
    label(ui, text, t::MUTED, t::FONT_SIZE)
}

/// A wrapped label in a colour.
pub fn label(ui: &mut Ui, text: &str, color: Color32, size: f32) -> Response {
    let g = wrapped(ui, text, t::font(size), color, ui.available_width());
    let (rect, response) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(rect.min, g, color);
    response
}

/// A small filled triangle pointing right (closed) or down (open), Qt's arrow icons.
pub fn arrow(ui: &Ui, center: Pos2, open: bool, color: Color32) {
    let s = 3.5;
    let points = if open {
        vec![center + Vec2::new(-s, -s * 0.6), center + Vec2::new(s, -s * 0.6), center + Vec2::new(0.0, s * 0.8)]
    } else {
        vec![center + Vec2::new(-s * 0.6, -s), center + Vec2::new(s * 0.8, 0.0), center + Vec2::new(-s * 0.6, s)]
    };
    ui.painter().add(Shape::convex_polygon(points, color, Stroke::NONE));
}

/// `QToolButton#foldout`: an arrow and a bold title that show or hide what follows.
pub fn foldout(ui: &mut Ui, title: &str, open: &mut bool) -> Response {
    let g = galley(ui, title, t::bold(t::FONT_SIZE), t::SECTION);
    let height = if t::in_develop_column(ui) { (g.size().y + 2.0).max(20.0) } else { g.size().y + 18.0 };
    let width = (g.size().x + 26.0).min(ui.available_width());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    arrow(ui, Pos2::new(rect.left() + 8.0, rect.center().y), *open, t::SECTION);
    ui.painter().galley(Pos2::new(rect.left() + 20.0, rect.center().y - g.size().y / 2.0), g, t::SECTION);
    if response.clicked() {
        *open = !*open;
    }
    let is_open = *open;
    let accessible = title.to_owned();
    response.widget_info(move || WidgetInfo::selected(Role::Button, true, is_open, accessible.clone()));
    response
}

/// `QCheckBox`: a dark square indicator and the text.
pub fn checkbox(ui: &mut Ui, value: &mut bool, text: &str) -> Response {
    let g = galley(ui, text, t::font(t::FONT_SIZE), t::TEXT);
    let height = if t::in_develop_column(ui) { g.size().y.max(20.0) } else { g.size().y.max(13.0) + 10.0 };
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(13.0 + 7.0 + g.size().x, height), Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let checked = *value;
    let enabled = ui.is_enabled();
    let accessible = text.to_owned();
    response.widget_info(move || WidgetInfo::selected(Role::CheckBox, enabled, checked, accessible.clone()));
    let indicator = Rect::from_center_size(Pos2::new(rect.left() + 6.5, rect.center().y), Vec2::splat(13.0));
    let border = if response.hovered() { t::BUTTON_HOVER_BORDER } else { t::INPUT_BORDER };
    ui.painter().rect(
        indicator,
        3,
        if checked { t::TEXT } else { t::INPUT_BG },
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    if *value {
        let c = indicator.center();
        let stroke = Stroke::new(1.6, t::PRIMARY_TEXT);
        ui.painter().line_segment([c + Vec2::new(-3.5, 0.0), c + Vec2::new(-1.0, 2.8)], stroke);
        ui.painter().line_segment([c + Vec2::new(-1.0, 2.8), c + Vec2::new(3.8, -3.0)], stroke);
    }
    ui.painter().galley(Pos2::new(rect.left() + 20.0, rect.center().y - g.size().y / 2.0), g, t::TEXT);
    response
}

/// A thumb at the right end means the panel is on.
pub fn paint_switch(ui: &Ui, rect: Rect, on: bool, hover: bool) {
    let (mut track, mut knob) =
        if on { (t::SWITCH_TRACK_ON, t::SWITCH_KNOB_ON) } else { (t::SWITCH_TRACK_OFF, t::SWITCH_KNOB_OFF) };
    if hover {
        track = lighter(track, 1.3);
        knob = lighter(knob, 1.15);
    }
    let painter = ui.painter();
    let edge = if on { Color32::from_gray(138) } else { t::INPUT_BORDER };
    painter.rect(rect, 6, if on { track } else { t::INPUT_BG }, Stroke::new(1.0, edge), StrokeKind::Inside);
    let radius = rect.height() * 0.5 - 2.5;
    let inset = radius + 2.5;
    let x = if on { rect.right() - inset } else { rect.left() + inset };
    painter.circle_filled(Pos2::new(x, rect.center().y), radius, knob);
}

/// `EditedDot`: the panel holds values other than the defaults (grey while the panel is off).
pub fn paint_dot(ui: &Ui, center: Pos2, off: bool) {
    ui.painter().circle_filled(center, 3.0, if off { t::DOT_OFF } else { t::DOT });
}

/// `QColor.lighter(factor)`, approximately (scales the value channel).
pub fn lighter(color: Color32, factor: f32) -> Color32 {
    let f = |c: u8| (f32::from(c) * factor).min(255.0) as u8;
    Color32::from_rgb(f(color.r()), f(color.g()), f(color.b()))
}

/// A single-line text field in the `QLineEdit` style, full width.
pub fn line_edit(ui: &mut Ui, id: &str, text: &mut String, hint: &str) -> Response {
    let frame = egui::Frame::new()
        .corner_radius(5)
        .fill(t::INPUT_BG)
        .stroke(Stroke::new(1.0, t::INPUT_BORDER))
        .inner_margin(egui::Margin::symmetric(7, 7));
    egui::TextEdit::singleline(text)
        .id_salt(id)
        .hint_text(egui::RichText::new(hint).color(t::MUTED))
        .frame(frame)
        .desired_width(f32::INFINITY)
        .text_color(t::TEXT)
        .show(ui)
        .response
        .response
}

/// What a slider row did this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RowEvent {
    /// The track received a double-click (needed for a camera white balance mode).
    pub reset: bool,
    /// A new value to set (live, without committing).
    pub set: Option<f64>,
    /// The interaction ended: commit one undo step (`committed` of the oracle's `Adjustment`).
    pub commit: bool,
}

#[derive(Debug, Clone, Copy)]
struct Grab {
    /// Preserve the initial grip on the handle. A track press centres it under the pointer.
    offset: f32,
}

/// Width of the number field in a compact row.
pub const VALUE_WIDTH: f32 = 55.0;

/// A label above its track, with a fixed-width numeric field at the right.
/// Dragging sets values live and commits on release; a double-click resets; typing a number and pressing Enter or
/// leaving the field sets and commits.
pub fn adjustment(ui: &mut Ui, spec: &Spec, value: f64, enabled: bool) -> RowEvent {
    adjustment_row(ui, spec.key, &tr(spec.label), spec, value, enabled)
}

/// [`adjustment`] for a row whose label and id are given (rows bound to list entries).
pub fn adjustment_row(ui: &mut Ui, id: &str, label: &str, spec: &Spec, value: f64, enabled: bool) -> RowEvent {
    meter(ui, id, label, spec, value, spec.reset_value(), enabled)
}

#[derive(Clone, Copy)]
pub struct MeterOrigin {
    pub start: f64,
    pub reset: f64,
}

impl From<f64> for MeterOrigin {
    fn from(start: f64) -> Self {
        Self { start, reset: start }
    }
}

/// The origin is a displayed value, in the same units as the needle. It may come from
/// a RAW import rule, the camera's as-shot white, or a selected entry of a compound setting.
pub fn meter(
    ui: &mut Ui,
    id: &str,
    label: &str,
    spec: &Spec,
    value: f64,
    origin: impl Into<MeterOrigin>,
    enabled: bool,
) -> RowEvent {
    let origin = origin.into();
    let mut event = RowEvent::default();
    let width = ui.available_width();
    let compact = t::in_develop_column(ui);
    let short = ui.ctx().content_rect().height() <= 860.0;
    let height = if short { 20.0 } else { 23.0 };
    let field_height = height - 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let inner = rect.shrink2(Vec2::new(2.0, 0.0));
    let base = Id::unique(("adjustment", id));
    let value_rect = Rect::from_min_max(Pos2::new(inner.right() - VALUE_WIDTH, inner.top()), inner.max);
    let slider_rect = Rect::from_min_max(inner.min, Pos2::new(value_rect.left() - 4.0, inner.bottom()));
    let rail_y = inner.bottom() - 4.0;
    let panel_off = ui.stack().iter().any(|node| node.tags().contains("panel_off"));
    let illuminated = enabled && ui.is_enabled() && !panel_off;

    // Slider
    let (low, high) = spec.steps();
    let position = spec.position(value);
    let span = (high - low).max(1) as f32;
    let handle_size = Vec2::new(3.0, 8.0);
    // Preserve the pointer's calibrated endpoints while drawing a narrower needle.
    let track = slider_rect.shrink2(Vec2::new(4.0, 0.0));
    let x_of = |p: i64| track.left() + (p - low) as f32 / span * track.width();
    let p_of = |x: f32| low + (((x - track.left()) / track.width()).clamp(0.0, 1.0) * span).round() as i64;
    let slider_id = base.with("slider");
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let response = ui.interact(slider_rect, slider_id, sense);
    let handle_rect = Rect::from_center_size(Pos2::new(x_of(position), rail_y), handle_size);
    if enabled {
        let (pressed, released, down, pointer) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
            )
        });
        let mut grab: Option<Grab> = ui.data(|d| d.get_temp(slider_id));
        if pressed && response.hovered() {
            if let Some(p) = pointer {
                let offset = if handle_rect.contains(p) { p.x - handle_rect.center().x } else { 0.0 };
                grab = Some(Grab { offset });
            }
        }
        if let (Some(Grab { offset }), Some(p)) = (grab, pointer) {
            let target = p_of(p.x - offset);
            if target != position {
                event.set = Some(spec.value_at(target));
            }
        }
        if grab.is_some() && (released || !down) {
            event.commit = true;
            grab = None;
        }
        ui.data_mut(|d| match grab {
            Some(g) => {
                d.insert_temp(slider_id, g);
            }
            None => d.remove::<Grab>(slider_id),
        });
        if response.double_clicked() {
            event.set = Some(origin.reset);
            event.reset = true;
            event.commit = true;
        }
    }
    if enabled && ui.is_enabled() {
        basic_keys::on_row(&response, spec, value, &mut event, compact);
    }
    if response.has_focus() {
        let bounds = (ui.ctx().cumulative_pass_nr(), response.id, rect, ui.clip_rect());
        ui.data_mut(|d| d.insert_temp(Id::unique("focused_meter_bounds"), bounds));
    }
    let painter = ui.painter();
    let shown = event.set.map_or(position, |v| spec.position(v));
    let zero = spec.position(origin.start);
    let changed = !crate::state::same_number(event.set.unwrap_or(value), origin.start);
    let dragging = response.is_pointer_button_down_on();
    let hover = response.hovered() && illuminated;
    let color = if !illuminated {
        t::PANEL_OFF_TEXT
    } else if changed {
        t::BRAND
    } else {
        t::SECTION
    };
    if hover || dragging {
        painter.rect_filled(rect, 3, t::BUTTON);
    }
    let label_font = if changed && illuminated { t::bold(12.0) } else { t::font(12.0) };
    painter.text(inner.left_top() + Vec2::new(8.0, 0.0), Align2::LEFT_TOP, label, label_font, color);
    let rail = Rect::from_min_max(Pos2::new(track.left(), rail_y - 0.5), Pos2::new(track.right(), rail_y + 0.5));
    paint_rail(painter, rail, spec.key, illuminated);
    for x in [track.left(), track.right()] {
        painter.vline(x, rail_y - 2.0..=rail_y + 2.0, Stroke::new(1.0, t::INPUT_BORDER));
    }
    if hover || dragging {
        for i in 0..=10 {
            let x = egui::lerp(track.x_range(), i as f32 / 10.0);
            painter.vline(x, rail_y - 2.0..=rail_y + 2.0, Stroke::new(1.0, t::INPUT_BORDER));
        }
    }
    painter.vline(x_of(zero), rail_y - 2.5..=rail_y + 2.5, Stroke::new(1.0, t::HANDLE));
    let ink = if !illuminated {
        t::DOT_OFF
    } else if changed {
        t::LIT
    } else {
        t::HANDLE
    };
    let center = Pos2::new(x_of(shown), rail_y);
    if changed {
        painter.hline(x_of(zero).min(center.x)..=x_of(zero).max(center.x), rail_y, Stroke::new(2.5, ink));
    }
    let needle =
        Rect::from_center_size(center, Vec2::new(if dragging { 4.0 } else { 3.0 }, if changed { 8.0 } else { 6.0 }));
    if changed && illuminated {
        let glow = Color32::from_rgba_unmultiplied(t::LIT.r(), t::LIT.g(), t::LIT.b(), 102);
        painter.add(egui::epaint::RectShape::filled(needle.expand(1.0), 2, glow).with_blur_width(6.0));
    }
    painter.rect_filled(needle, 1, ink);
    let slider_value = spec.value_at(shown);
    let slider_label = label.to_owned();
    let slider_enabled = enabled && ui.is_enabled();
    response.widget_info(move || WidgetInfo::slider(slider_enabled, slider_value, slider_label.clone()));
    response.on_hover_text(tr("더블클릭하면 기본값으로 돌아갑니다."));

    // Number field (Lightroom-style: focus selects all, ↑/↓ fine-adjusts live, Shift+↑/↓ 10×, Esc reverts).
    let field_id = base.with("value");
    let focused = ui.memory(|m| m.has_focus(field_id));
    let shown_value = spec.value_at(shown);
    let percentage = matches!(spec.key, "dcp_amount" | "profile_amount" | "preset_amount");
    let mut text: String = if focused {
        ui.data(|d| d.get_temp::<String>(field_id)).unwrap_or_else(|| spec.format(shown_value))
    } else if percentage {
        format!("{shown_value}%")
    } else {
        spec.format(shown_value)
    };
    let mut arrow_nudge: i64 = 0;
    let mut escape_pressed = false;
    let mut has_text_event = false;
    if focused && enabled && ui.is_enabled() && !egui::Popup::is_any_open(ui.ctx()) {
        ui.input_mut(|i| {
            has_text_event = i.events.iter().any(|e| matches!(e, egui::Event::Text(_)));
            i.events.retain(|e| {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = e else {
                    return true;
                };
                if modifiers.command || modifiers.ctrl || modifiers.alt || modifiers.mac_cmd {
                    return true;
                }
                match key {
                    egui::Key::ArrowUp => {
                        arrow_nudge += if modifiers.shift { 10 } else { 1 };
                        false
                    }
                    egui::Key::ArrowDown => {
                        arrow_nudge -= if modifiers.shift { 10 } else { 1 };
                        false
                    }
                    egui::Key::Escape if !modifiers.shift => {
                        escape_pressed = true;
                        false
                    }
                    _ => true,
                }
            });
        });
    }
    let apply_nudge = |text: &mut String, shown: i64, event: &mut RowEvent| {
        let base_value = spec.parse(text).unwrap_or_else(|| spec.value_at(shown));
        let (low, high) = spec.steps();
        let target = (spec.position(base_value) + arrow_nudge * basic_keys::arrow_step(spec)).clamp(low, high);
        let next_value = spec.value_at(target);
        *text = spec.format(next_value);
        if target != shown {
            event.set = Some(next_value);
        }
    };
    let nudged_before = arrow_nudge != 0 && !escape_pressed && !has_text_event;
    if nudged_before {
        apply_nudge(&mut text, shown, &mut event);
    }
    let frame = if focused {
        egui::Frame::new().fill(t::INPUT_BG).stroke(Stroke::new(1.0, t::CHECKED_BORDER))
    } else {
        egui::Frame::new().stroke(Stroke::new(1.0, Color32::TRANSPARENT))
    }
    .inner_margin(egui::Margin::symmetric(2, 0));
    let field_rect = Rect::from_center_size(value_rect.center(), Vec2::new(value_rect.width(), field_height));
    let output = ui
        .scope_builder(egui::UiBuilder::new().max_rect(field_rect), |ui| {
            egui::TextEdit::singleline(&mut text)
                .id(field_id)
                .frame(frame)
                .align(Align2::RIGHT_CENTER)
                .desired_width(field_rect.width())
                .min_size(field_rect.size())
                .text_color(if focused {
                    t::BRAND
                } else if illuminated && changed {
                    t::LIT
                } else if illuminated {
                    t::VALUE
                } else {
                    t::BUTTON_DISABLED_TEXT
                })
                .font(if changed && illuminated { t::bold(t::FONT_SIZE) } else { t::font(t::FONT_SIZE) })
                .interactive(enabled)
                .show(ui)
        })
        .inner;
    let field = output.response.response;
    let select_all = |state: &egui::text_edit::TextEditState, text: &str| {
        let mut state = state.clone();
        let all =
            egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()));
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), field_id);
    };
    if field.gained_focus() {
        ui.data_mut(|d| d.insert_temp(field_id.with("initial"), shown_value));
        // Select everything, as AdjustmentNumber.focusInEvent does.
        select_all(&output.state, &text);
    }
    if escape_pressed {
        if let Some(initial) = ui.data_mut(|d| d.remove_temp::<f64>(field_id.with("initial"))) {
            if spec.position(initial) != shown {
                event.set = Some(initial);
            }
        }
        ui.data_mut(|d| d.remove::<String>(field_id));
        ui.memory_mut(|m| m.surrender_focus(field_id));
    } else {
        if arrow_nudge != 0 && !nudged_before {
            apply_nudge(&mut text, shown, &mut event);
            ui.ctx().request_repaint();
        }
        if arrow_nudge != 0 && field.has_focus() {
            select_all(&output.state, &text);
        }
        if field.has_focus() {
            ui.data_mut(|d| d.insert_temp(field_id, text.clone()));
        }
        if field.lost_focus() {
            let initial = ui.data_mut(|d| {
                d.remove::<String>(field_id);
                d.remove_temp::<f64>(field_id.with("initial"))
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                if let Some(initial) = initial {
                    if spec.position(initial) != shown {
                        event.set = Some(initial);
                    }
                }
            } else {
                if let Some(number) = spec.parse(&text) {
                    if spec.position(number) != shown {
                        event.set = Some(number);
                    }
                }
                event.commit = true;
            }
        }
    }
    field.on_hover_text(crate::text::tr(
        "숫자를 입력하거나 ↑/↓(Shift: 10배) 키로 미세 조정한 뒤 Enter 또는 다른 곳을 클릭해 적용합니다.",
    ));
    event
}

fn paint_rail(painter: &egui::Painter, rail: Rect, key: &str, enabled: bool) {
    let ends = match key {
        "temperature" | "raw_kelvin" | "kelvin" | "wb_reference" => Some(([92, 134, 201], [207, 174, 78])),
        "tint" | "raw_tint" => Some(([95, 165, 107], [190, 108, 180])),
        _ => None,
    };
    if let Some((left, right)) = ends.filter(|_| enabled) {
        let mut mesh = egui::Mesh::default();
        for (x, rgb) in [(rail.left(), left), (rail.center().x, [139; 3]), (rail.right(), right)] {
            let [r, g, b] = rgb;
            for y in [rail.top(), rail.bottom()] {
                mesh.colored_vertex(Pos2::new(x, y), Color32::from_rgb(r, g, b));
            }
        }
        mesh.indices.extend([0, 1, 2, 2, 1, 3, 2, 3, 4, 4, 3, 5]);
        painter.add(mesh);
    } else {
        painter.rect_filled(rail, 0, t::GROOVE);
    }
}

/// The horizontal alignment helper: a rect of `width` at the left of the remaining row.
pub fn take_row(ui: &mut Ui, height: f32) -> Rect {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    rect
}

/// Paints text centred vertically at the left of `rect`.
pub fn paint_left(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) {
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, text, font, color);
}

#[cfg(test)]
mod reset_tests;
