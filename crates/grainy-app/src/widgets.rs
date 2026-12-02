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
    let rect = Rect::from_min_max(
        Pos2::new(rect.left().round(), rect.top().round()),
        Pos2::new(rect.right().round(), rect.bottom().round()),
    );
    let arm = arm.min(rect.width() * 0.35).min(rect.height() * 0.35).round().max(2.0);
    let w = 2.0;
    let corners = [
        // top-left
        Rect::from_min_size(rect.left_top(), Vec2::new(arm, w)),
        Rect::from_min_size(rect.left_top(), Vec2::new(w, arm)),
        // top-right
        Rect::from_min_size(Pos2::new(rect.right() - arm, rect.top()), Vec2::new(arm, w)),
        Rect::from_min_size(Pos2::new(rect.right() - w, rect.top()), Vec2::new(w, arm)),
        // bottom-left
        Rect::from_min_size(Pos2::new(rect.left(), rect.bottom() - w), Vec2::new(arm, w)),
        Rect::from_min_size(Pos2::new(rect.left(), rect.bottom() - arm), Vec2::new(w, arm)),
        // bottom-right
        Rect::from_min_size(Pos2::new(rect.right() - arm, rect.bottom() - w), Vec2::new(arm, w)),
        Rect::from_min_size(Pos2::new(rect.right() - w, rect.bottom() - arm), Vec2::new(w, arm)),
    ];
    for bar in corners {
        painter.rect_filled(bar, CornerRadius::ZERO, Color32::WHITE);
    }
}

/// Use the focused widget's own layer and visible portion, including for popups and modals.
pub fn paint_focus(ctx: &egui::Context) {
    if let Some(response) = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)) {
        if response.interact_rect.is_positive() && !response.is_pointer_button_down_on() {
            let pass = ctx.cumulative_pass_nr();
            let row = ctx.data(|d| d.get_temp::<(u64, Id, Rect, Rect)>(Id::unique("focused_meter_bounds")));
            if let Some((_, _, bounds, clip)) = row.filter(|(stamp, id, _, _)| *stamp == pass && *id == response.id) {
                let painter = ctx.layer_painter(response.layer_id).with_clip_rect(clip);
                brackets(&painter, bounds, 7.0);
            } else {
                let painter = ctx.layer_painter(response.layer_id).with_clip_rect(response.interact_rect);
                brackets(&painter, response.rect, 6.5);
            }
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

/// The kinds of push buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Filled secondary button (`raised` / `hover` / `selected`, no outline).
    Normal,
    /// Primary confirmation button (`#F2F2F2`, dark text, bold).
    Primary,
    /// Quiet action button (transparent idle, filled on hover/active).
    Feedback,
    /// Left-column navigation list row (preserves full click height, pill painted inside).
    Nav,
    /// Compact quiet inline button (transparent idle, filled on hover/active).
    Quiet,
}

impl Kind {
    fn pad_x(self, ui: &Ui) -> f32 {
        let dev = t::in_develop_column(ui);
        match self {
            Kind::Primary if dev => 8.0,
            Kind::Primary => 15.0,
            Kind::Normal if dev => 7.0,
            Kind::Normal => 11.0,
            Kind::Feedback | Kind::Quiet if dev => 7.0,
            Kind::Feedback | Kind::Quiet => 9.0,
            Kind::Nav => 10.0,
        }
    }

    fn default_height(self, ui: &Ui) -> f32 {
        match self {
            Kind::Nav => 38.0,
            _ if t::in_develop_column(ui) => {
                if t::compact_height(ui.ctx()) {
                    23.0
                } else {
                    26.0
                }
            }
            _ => t::CONTROL_HEIGHT,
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
    pub height: Option<f32>,
    pub font_size: Option<f32>,
}

impl<'a> Button<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, kind: Kind::Normal, checked: false, enabled: true, width: None, height: None, font_size: None }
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
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    /// The button's size for its text.
    pub fn size(&self, ui: &Ui) -> Vec2 {
        let text = galley(ui, self.text, self.font(), Color32::WHITE);
        let pad_x = self.kind.pad_x(ui);
        let height = self.height.unwrap_or_else(|| self.kind.default_height(ui)).max(text.size().y + 4.0);
        Vec2::new(self.width.unwrap_or((text.size().x + 2.0 * pad_x).ceil()), height)
    }

    fn font(&self) -> FontId {
        let size = self.font_size.unwrap_or(t::FONT_SIZE);
        if self.kind == Kind::Primary || self.checked {
            t::bold(size)
        } else {
            t::font(size)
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
        let active_enabled = self.enabled && ui.is_enabled();
        let hover = active_enabled && response.hovered();
        let pressed = active_enabled && response.is_pointer_button_down_on();
        let (fill, border, text) = match self.kind {
            Kind::Nav if !active_enabled => (Color32::TRANSPARENT, None, t::DISABLED),
            Kind::Nav if pressed || self.checked => (t::CHECKED, None, t::CHECKED_TEXT),
            Kind::Nav if hover => (t::LIST_HOVER, None, t::TEXT),
            Kind::Nav => (Color32::TRANSPARENT, None, t::SECTION),
            _ if !active_enabled => (Color32::TRANSPARENT, Some(t::DISABLED_BORDER), t::BUTTON_DISABLED_TEXT),
            Kind::Primary if pressed => (Color32::from_gray(0xd8), None, t::PRIMARY_TEXT),
            Kind::Primary if hover => (t::PRIMARY_HOVER, None, t::PRIMARY_TEXT),
            Kind::Primary => (t::PRIMARY, None, t::PRIMARY_TEXT),
            Kind::Feedback | Kind::Quiet if pressed || self.checked => (t::CHECKED, None, t::CHECKED_TEXT),
            Kind::Feedback | Kind::Quiet if hover => (t::BUTTON_HOVER, None, t::FEEDBACK_HOVER_TEXT),
            Kind::Feedback | Kind::Quiet => (Color32::TRANSPARENT, None, t::FEEDBACK_TEXT),
            _ if pressed || self.checked => (t::CHECKED, None, t::CHECKED_TEXT),
            _ if hover => (t::BUTTON_HOVER, None, t::BRAND),
            _ => (t::BUTTON, None, t::TEXT),
        };
        let paint_rect = if self.kind == Kind::Nav { rect.shrink2(Vec2::new(0.0, 3.5)) } else { rect };
        let painter = ui.painter();
        painter.rect(
            paint_rect,
            CornerRadius::same(5),
            fill,
            border.map_or(Stroke::NONE, |c| Stroke::new(1.0, c)),
            StrokeKind::Inside,
        );
        let pad_x = self.kind.pad_x(ui);
        let max_width = (paint_rect.width() - if self.kind == Kind::Nav { 2.0 * pad_x } else { 6.0 }).max(4.0);
        let mut label = galley(ui, self.text, self.font(), text);
        if label.size().x > max_width {
            label = elided(ui, self.text, self.font(), text, max_width);
        }
        let pos = if self.kind == Kind::Nav {
            Pos2::new(paint_rect.left() + pad_x, paint_rect.center().y - label.size().y / 2.0)
        } else {
            paint_rect.center() - label.size() / 2.0
        };
        painter.galley(pos, label, text);
    }
}

/// One choice inside a [`segmented`] control.
#[derive(Debug, Clone, Copy)]
pub struct Segment<'a> {
    pub label: &'a str,
    pub selected: bool,
    pub tooltip: Option<&'a str>,
}

impl<'a> Segment<'a> {
    pub fn new(label: &'a str, selected: bool) -> Self {
        Self { label, selected, tooltip: None }
    }
    pub fn tooltip(mut self, tip: &'a str) -> Self {
        self.tooltip = Some(tip);
        self
    }
}

/// A segmented control for mutually exclusive alternatives: dark tray (`#121212`, radius 7) with
/// `#474747` active pill and bold white text. Returns the index clicked this frame.
pub fn segmented(ui: &mut Ui, id: &str, items: &[Segment<'_>], height: f32) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let pad = 3.0;
    let gap = 2.0;
    let max_label_w = items
        .iter()
        .map(|it| galley(ui, it.label, t::bold(t::FONT_SIZE), t::CHECKED_TEXT).size().x)
        .fold(0.0f32, f32::max);
    let each = (max_label_w + 22.0).ceil();
    let total_w = 2.0 * pad + items.len() as f32 * each + (items.len().saturating_sub(1)) as f32 * gap;
    let (tray, _) = ui.allocate_exact_size(Vec2::new(total_w, height), Sense::hover());
    ui.painter().rect_filled(tray, CornerRadius::same(7), t::INPUT_BG);
    let inner_h = (height - 2.0 * pad).max(16.0);
    let mut clicked = None;
    let enabled = ui.is_enabled();
    for (i, item) in items.iter().enumerate() {
        let min = Pos2::new(tray.left() + pad + i as f32 * (each + gap), tray.top() + pad);
        let rect = Rect::from_min_size(min, Vec2::new(each, inner_h));
        let response = ui.interact(rect, Id::unique(("seg", id, i)), Sense::click());
        let label_owned = item.label.to_owned();
        let selected = item.selected;
        response.widget_info(move || {
            if selected {
                WidgetInfo::selected(Role::Button, enabled, true, label_owned.clone())
            } else {
                WidgetInfo::labeled(Role::Button, enabled, label_owned.clone())
            }
        });
        let hover = enabled && response.hovered();
        let pressed = enabled && response.is_pointer_button_down_on();
        let (fill, text_color, font) = if selected || pressed {
            (t::CHECKED, t::CHECKED_TEXT, t::bold(t::FONT_SIZE))
        } else if hover {
            (t::BUTTON, t::TEXT, t::font(t::FONT_SIZE))
        } else {
            (Color32::TRANSPARENT, t::SECTION, t::font(t::FONT_SIZE))
        };
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
        }
        let g = galley(ui, item.label, font, text_color);
        ui.painter().galley(rect.center() - g.size() / 2.0, g, text_color);
        let response = match item.tooltip {
            Some(tip) => response.on_hover_text(tip),
            None => response,
        };
        if response.clicked() {
            clicked = Some(i);
        }
    }
    clicked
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

/// Buttons side by side with `gap` between them, filling `width` evenly with exact right-edge alignment.
/// Returns the index of the clicked button.
pub fn button_row(ui: &mut Ui, buttons: &[Button<'_>], width: f32, gap: f32) -> Option<usize> {
    let n = buttons.len().max(1);
    let each = ((width - gap * (n - 1) as f32) / n as f32).floor().max(12.0);
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (i, b) in buttons.iter().enumerate() {
            let w = if i + 1 == n { (width - (each + gap) * i as f32).max(each) } else { each };
            if b.width(w).show(ui).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// Group title in the Viewfinder style: 12 px semibold `#A0A0A0` with no letter spacing in Korean or
/// sentence-case English, and 11 px subtly tracked capitals for all-caps ASCII labels (`HISTOGRAM`, `LIBRARY`).
pub fn section(ui: &mut Ui, text: &str) {
    let all_caps_ascii = text.is_ascii()
        && text.chars().any(|c| c.is_ascii_alphabetic())
        && !text.chars().any(|c| c.is_ascii_lowercase());
    let g = if all_caps_ascii {
        spaced(ui, text, t::bold(11.0), t::MUTED, 0.8)
    } else {
        galley(ui, text, t::bold(12.0), t::MUTED)
    };
    if ui.layout().main_dir().is_horizontal() {
        let (rect, _) = ui.allocate_exact_size(g.size(), Sense::hover());
        ui.painter().galley(Pos2::new(rect.left(), rect.center().y - g.size().y / 2.0), g, t::MUTED);
        return;
    }
    let compact_h = t::compact_height(ui.ctx());
    let (above, below) = if t::in_develop_column(ui) {
        if compact_h {
            (4.0, 2.0)
        } else {
            (7.0, 5.0)
        }
    } else {
        (10.0, 4.0)
    };
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, above + g.size().y + below), Sense::hover());
    ui.painter().galley(Pos2::new(rect.left(), rect.top() + above), g, t::MUTED);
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

/// A crisp vector chevron pointing right (closed) or down (open).
pub fn arrow(ui: &Ui, center: Pos2, open: bool, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let points = if open {
        vec![center + Vec2::new(-3.6, -1.7), center + Vec2::new(0.0, 2.0), center + Vec2::new(3.6, -1.7)]
    } else {
        vec![center + Vec2::new(-1.7, -3.6), center + Vec2::new(2.0, 0.0), center + Vec2::new(-1.7, 3.6)]
    };
    ui.painter().add(Shape::line(points, stroke));
}

/// Thin vector chevron painter for [`egui::ComboBox`] menus, matching panel chevrons.
pub fn combo_chevron(ui: &Ui, rect: Rect, visuals: &egui::style::WidgetVisuals, is_open: bool) {
    let color = if is_open || visuals.fg_stroke.color == t::CHECKED_TEXT { visuals.fg_stroke.color } else { t::MUTED };
    let c = rect.center();
    let stroke = Stroke::new(1.5, color);
    let points = if is_open {
        vec![c + Vec2::new(-3.6, 1.7), c + Vec2::new(0.0, -2.0), c + Vec2::new(3.6, 1.7)]
    } else {
        vec![c + Vec2::new(-3.6, -1.7), c + Vec2::new(0.0, 2.0), c + Vec2::new(3.6, -1.7)]
    };
    ui.painter().add(Shape::line(points, stroke));
}

/// A [`egui::ComboBox`] styled with the Viewfinder thin chevron icon.
pub fn combo_box(id_salt: impl std::hash::Hash + std::fmt::Debug) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id_salt).icon(combo_chevron)
}

/// An [`egui::Atom`] drawing the thin right-pointing chevron for submenu entries.
fn submenu_chevron_atom() -> egui::Atom<'static> {
    egui::AtomKind::closure(|ui, _args| {
        let size = Vec2::splat(ui.spacing().icon_width);
        egui::IntoSizedResult {
            intrinsic_size: size,
            sized: egui::SizedAtomKind::Paint {
                paint: Arc::new(|ui: &Ui, args: egui::AtomPaintArgs| {
                    let color = if args.fallback_text_color == t::CHECKED_TEXT { t::CHECKED_TEXT } else { t::MUTED };
                    arrow(ui, args.rect.center(), false, color);
                }),
                size,
            },
        }
    })
    .into()
}

/// A submenu item inside a popup menu, using the Viewfinder thin right chevron instead of a filled triangle.
pub fn submenu<R>(
    ui: &mut Ui,
    label: impl Into<egui::WidgetText>,
    content: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<egui::InnerResponse<R>>) {
    let button = egui::Button::new(label).right_text(submenu_chevron_atom());
    egui::containers::menu::SubMenuButton::from_button(button).ui(ui, content)
}

/// `QToolButton#foldout`: a chevron and title that show or hide what follows.
pub fn foldout(ui: &mut Ui, title: &str, open: &mut bool) -> Response {
    let in_dev = t::in_develop_column(ui);
    let compact_h = t::compact_height(ui.ctx());
    let font = if in_dev { t::font(12.0) } else { t::bold(t::FONT_SIZE) };
    let base_color = if in_dev { t::SECTION } else { t::TEXT };
    let height = if in_dev {
        if compact_h {
            19.0
        } else {
            21.0
        }
    } else {
        28.0
    };
    let width = if in_dev {
        (galley(ui, title, font.clone(), base_color).size().x + 18.0).min(ui.available_width())
    } else {
        ui.available_width()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    if response.hovered() && !in_dev {
        ui.painter().rect_filled(rect, CornerRadius::same(5), t::LIST_HOVER);
    }
    let color = if response.hovered() { t::BRAND } else { base_color };
    let g = galley(ui, title, font, color);
    let arrow_x = rect.left() + if in_dev { 2.5 } else { 9.0 };
    let text_x = rect.left() + if in_dev { 13.0 } else { 21.0 };
    arrow(ui, Pos2::new(arrow_x, rect.center().y), *open, if response.hovered() { t::BRAND } else { t::MUTED });
    ui.painter().galley(Pos2::new(text_x, rect.center().y - g.size().y / 2.0), g, color);
    if response.clicked() {
        *open = !*open;
    }
    let is_open = *open;
    let accessible = title.to_owned();
    response.widget_info(move || WidgetInfo::selected(Role::Button, true, is_open, accessible.clone()));
    response
}

/// `QCheckBox`: a square indicator and the text.
pub fn checkbox(ui: &mut Ui, value: &mut bool, text: &str) -> Response {
    checkbox_sized(ui, value, text, t::FONT_SIZE)
}

/// A square checkbox with explicit label `font_size`.
pub fn checkbox_sized(ui: &mut Ui, value: &mut bool, text: &str, font_size: f32) -> Response {
    let in_dev = t::in_develop_column(ui);
    let compact_h = t::compact_height(ui.ctx());
    let box_size = if in_dev { 14.0 } else { 15.0 };
    let gap = if in_dev && font_size < t::FONT_SIZE { 5.0 } else { 7.0 };
    let g = galley(ui, text, t::font(font_size), t::TEXT);
    let height = if in_dev {
        if compact_h {
            23.0
        } else {
            26.0
        }
    } else {
        g.size().y.max(box_size) + 10.0
    };
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(box_size + gap + g.size().x, height), Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let checked = *value;
    let enabled = ui.is_enabled();
    let accessible = text.to_owned();
    response.widget_info(move || WidgetInfo::selected(Role::CheckBox, enabled, checked, accessible.clone()));
    let indicator =
        Rect::from_center_size(Pos2::new(rect.left() + box_size * 0.5, rect.center().y), Vec2::splat(box_size));
    let (fill, border) = if checked {
        let on = if response.hovered() { t::BRAND } else { t::CHECK_ON };
        (on, on)
    } else {
        (t::INPUT_BG, if response.hovered() { t::BUTTON_HOVER_BORDER } else { t::INPUT_BORDER })
    };
    ui.painter().rect(indicator, CornerRadius::same(3), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    if *value {
        let c = indicator.center();
        let stroke = Stroke::new(1.8, t::PRIMARY_TEXT);
        ui.painter().line_segment([c + Vec2::new(-3.6, 0.2), c + Vec2::new(-1.0, 2.9)], stroke);
        ui.painter().line_segment([c + Vec2::new(-1.0, 2.9), c + Vec2::new(3.9, -2.9)], stroke);
    }
    let text_color = if enabled { t::TEXT } else { t::DISABLED };
    ui.painter().galley(Pos2::new(rect.left() + box_size + gap, rect.center().y - g.size().y / 2.0), g, text_color);
    response
}

/// A thumb at the right end means the panel is on; off shows a hollow ring at the left.
pub fn paint_switch(ui: &Ui, rect: Rect, on: bool, hover: bool) {
    let painter = ui.painter();
    let radius_pill = (rect.height() * 0.5).round() as u8;
    if on {
        let track = if hover { lighter(t::SWITCH_TRACK_ON, 1.2) } else { t::SWITCH_TRACK_ON };
        let edge = if hover { t::BUTTON_HOVER_BORDER } else { t::SWITCH_EDGE_ON };
        let knob = if hover { t::BRAND } else { t::SWITCH_KNOB_ON };
        painter.rect(rect, CornerRadius::same(radius_pill), track, Stroke::new(1.0, edge), StrokeKind::Inside);
        let r = (rect.height() * 0.5 - 3.0).max(2.5);
        let x = rect.right() - r - 3.0;
        painter.circle_filled(Pos2::new(x, rect.center().y), r, knob);
    } else {
        let edge = if hover { t::BUTTON_HOVER_BORDER } else { t::INPUT_BORDER };
        let ring = if hover { t::SECTION } else { t::INPUT_BORDER };
        painter.rect(rect, CornerRadius::same(radius_pill), t::INPUT_BG, Stroke::new(1.0, edge), StrokeKind::Inside);
        let r = (rect.height() * 0.5 - 3.0).max(2.5);
        let x = rect.left() + r + 3.0;
        painter.circle_stroke(Pos2::new(x, rect.center().y), r, Stroke::new(1.2, ring));
    }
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

/// A single-line text field in the Viewfinder style, full width and uniform height.
pub fn line_edit(ui: &mut Ui, id: &str, text: &mut String, hint: &str) -> Response {
    let width = ui.available_width().max(24.0);
    line_edit_width(ui, id, text, hint, width)
}

/// A single-line text field of fixed `width` and uniform control height (`30 px` outside Develop).
pub fn line_edit_width(ui: &mut Ui, id: &str, text: &mut String, hint: &str, width: f32) -> Response {
    let height = if t::in_develop_column(ui) {
        if t::compact_height(ui.ctx()) {
            24.0
        } else {
            26.0
        }
    } else {
        t::CONTROL_HEIGHT
    };
    let frame = egui::Frame::new()
        .corner_radius(5)
        .fill(t::INPUT_BG)
        .stroke(Stroke::new(1.0, t::INPUT_BORDER))
        .inner_margin(egui::Margin::symmetric(8, 5));
    ui.add_sized(
        Vec2::new(width.max(24.0), height),
        egui::TextEdit::singleline(text)
            .id_salt(id)
            .hint_text(egui::RichText::new(hint).color(t::MUTED))
            .frame(frame)
            .align(Align2::LEFT_CENTER)
            .desired_width(width.max(24.0))
            .text_color(t::TEXT),
    )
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
    let width = ui.available_width().max(24.0);
    let compact = t::in_develop_column(ui);
    let compact_h = t::compact_height(ui.ctx());
    let height = if compact_h { 24.0 } else { 27.0 };
    let font_size = if compact_h { 12.0 } else { t::FONT_SIZE };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let base = Id::unique(("adjustment", id));
    let split_y = rect.top() + if compact_h { 13.5 } else { 15.5 };
    let rail_y = (rect.top() + if compact_h { 18.5 } else { 20.5 }).floor() + 0.5;
    // Track, label and value share the exact left/right edges of buttons and group titles;
    // slider_rect expands 4 px horizontally into the panel side margin so calibrated drag endpoints
    // remain reachable without shifting the visible edges.
    let track = Rect::from_min_max(Pos2::new(rect.left(), split_y), rect.max);
    // It also reaches up to the bottom of the label text, so the thin track is easy to grab.
    let reach = if compact_h { 2.0 } else { 2.5 };
    let slider_rect = Rect::from_min_max(
        Pos2::new(track.left() - 4.0, track.top() - reach),
        Pos2::new(track.right() + 4.0, track.bottom()),
    );
    let track_w = track.width().max(1.0);
    let field_left = (track.right() - VALUE_WIDTH).max(rect.left());
    let field_rect = Rect::from_min_max(Pos2::new(field_left, rect.top()), Pos2::new(track.right() + 4.0, split_y));
    let label_rect = Rect::from_min_max(
        Pos2::new(track.left(), rect.top()),
        Pos2::new((field_left - 2.0).max(track.left()), split_y),
    );
    let panel_off = ui.stack().iter().any(|node| node.tags().contains("panel_off"));
    let illuminated = enabled && ui.is_enabled() && !panel_off;

    // Slider interaction
    let (low, high) = spec.steps();
    let position = spec.position(value);
    let span = (high - low).max(1) as f32;
    let handle_size = Vec2::new(6.0, 12.0);
    let x_of = |p: i64| track.left() + (p - low) as f32 / span * track_w;
    let p_of = |x: f32| low + (((x - track.left()) / track_w).clamp(0.0, 1.0) * span).round() as i64;
    let slider_id = base.with("slider");
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let response = ui.interact(slider_rect, slider_id, sense);
    let label_hovered = ui.is_enabled() && ui.rect_contains_pointer(label_rect) && !egui::Popup::is_any_open(ui.ctx());
    let label_double_clicked =
        label_hovered && ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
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
        if response.double_clicked() || label_double_clicked {
            event.set = Some(origin.reset);
            event.reset = true;
            event.commit = true;
        }
    }
    if enabled && ui.is_enabled() {
        basic_keys::on_row(&response, spec, value, &mut event, compact);
    }
    if response.has_focus() {
        let focus_rect = rect.expand2(Vec2::new(5.5, 0.5));
        let bounds = (ui.ctx().cumulative_pass_nr(), response.id, focus_rect, ui.clip_rect());
        ui.data_mut(|d| d.insert_temp(Id::unique("focused_meter_bounds"), bounds));
    }

    let zero = spec.position(origin.start);
    let dragging = response.is_pointer_button_down_on();
    let field_id = base.with("value");
    let focused = ui.memory(|m| m.has_focus(field_id));
    let hover = (response.hovered() || label_hovered) && illuminated;
    if hover || dragging {
        ui.painter().rect_filled(rect.expand2(Vec2::new(5.0, 0.5)), CornerRadius::same(5), t::BUTTON);
    }

    // Number field (Lightroom-style: focus selects all, ↑/↓ fine-adjusts live, Shift+↑/↓ 10×, Esc reverts).
    let shown_before_field = event.set.map_or(position, |v| spec.position(v));
    let shown_value = spec.value_at(shown_before_field);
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
        apply_nudge(&mut text, shown_before_field, &mut event);
    }
    let shown = event.set.map_or(position, |v| spec.position(v));
    let changed = !crate::state::same_number(event.set.unwrap_or(value), origin.start);
    let row_font = if changed && illuminated { t::bold(font_size) } else { t::font(font_size) };
    let frame = if focused {
        egui::Frame::new().corner_radius(3).fill(t::INPUT_BG).stroke(Stroke::new(1.0, t::CHECKED_BORDER))
    } else {
        egui::Frame::new().stroke(Stroke::new(1.0, Color32::TRANSPARENT))
    }
    .inner_margin(egui::Margin::symmetric(2, 0));
    let mut field_ui = ui.new_child(egui::UiBuilder::new().max_rect(field_rect));
    field_ui.spacing_mut().interact_size.y = field_rect.height();
    let output = egui::TextEdit::singleline(&mut text)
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
        .font(row_font.clone())
        .interactive(enabled)
        .show(&mut field_ui);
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

    // Paint label (exact shared baseline with value, aligned with track.left()) and full-width meter track
    let painter = ui.painter();
    let label_color = if !illuminated {
        t::PANEL_OFF_TEXT
    } else if changed {
        t::BRAND
    } else {
        t::SECTION
    };
    let max_label_w = (field_rect.left() - track.left() - 4.0).max(8.0);
    let mut label_galley = galley(ui, label, row_font.clone(), label_color);
    if label_galley.size().x > max_label_w {
        label_galley = elided(ui, label, row_font, label_color, max_label_w);
        ui.interact(label_rect, base.with("label"), Sense::hover()).on_hover_text(label);
    }
    let label_y = output.galley_pos.y + (output.galley.size().y - label_galley.size().y) * 0.5;
    painter.galley(Pos2::new(track.left(), label_y), label_galley, label_color);

    let gradient_rail =
        matches!(spec.key, "temperature" | "raw_kelvin" | "kelvin" | "wb_reference" | "tint" | "raw_tint");
    let rail_half = if gradient_rail && illuminated { 1.0 } else { 0.5 };
    let rail =
        Rect::from_min_max(Pos2::new(track.left(), rail_y - rail_half), Pos2::new(track.right(), rail_y + rail_half));
    paint_rail(painter, rail, spec.key, illuminated);
    for x in [track.left(), track.right()] {
        painter.vline(x, rail_y - 2.5..=rail_y + 2.5, Stroke::new(1.0, t::INPUT_BORDER));
    }
    if hover || dragging {
        for i in 1..20 {
            let x = egui::lerp(track.x_range(), i as f32 / 20.0);
            painter.vline(x, rail_y - 5.0..=rail_y - 1.0, Stroke::new(1.0, t::TICK));
        }
    }
    let zero_color = if !illuminated {
        t::DOT_OFF
    } else if changed {
        t::ZERO_LIT
    } else {
        t::INPUT_BORDER
    };
    painter.vline(x_of(zero), rail_y - 3.5..=rail_y + 3.5, Stroke::new(1.0, zero_color));
    let ink = if !illuminated {
        t::DOT_OFF
    } else if changed {
        t::LIT
    } else {
        t::HANDLE
    };
    let center = Pos2::new(x_of(shown), rail_y);
    if changed {
        painter.hline(x_of(zero).min(center.x)..=x_of(zero).max(center.x), rail_y, Stroke::new(3.0, ink));
    }
    let needle_h = if changed {
        if compact_h {
            9.0
        } else {
            11.0
        }
    } else if compact_h {
        7.0
    } else {
        9.0
    };
    let needle = Rect::from_center_size(center, Vec2::new(if dragging { 4.0 } else { 3.0 }, needle_h));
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
