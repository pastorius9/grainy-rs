//! Viewfinder interface colours. The warm light identifies edits and active filters.
use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2};

pub const LIT: Color32 = Color32::from_rgb(255, 215, 156);
pub const BG: Color32 = Color32::from_gray(0x1a);
pub const TEXT: Color32 = Color32::from_gray(0xed);
pub const WINDOW: Color32 = Color32::from_gray(0x10);
pub const STRIP: Color32 = Color32::from_gray(0x0b);
pub const REGION_LINE: Color32 = Color32::from_gray(0x0d);
pub const MENU_BG: Color32 = Color32::from_gray(0x1a);
pub const MENU_BORDER: Color32 = Color32::from_gray(0x3a);
pub const CHECKED: Color32 = Color32::from_gray(0x47);
pub const CHECKED_BORDER: Color32 = Color32::from_gray(0xd6);
pub const CHECKED_TEXT: Color32 = Color32::from_gray(0xff);
pub const DISABLED: Color32 = Color32::from_gray(0x90);
pub const DISABLED_BORDER: Color32 = Color32::from_gray(0x3c);
pub const BRAND: Color32 = Color32::from_gray(0xff);
pub const MUTED: Color32 = Color32::from_gray(0xa0);
pub const SECTION: Color32 = Color32::from_gray(0xbd);
pub const BUTTON: Color32 = Color32::from_gray(0x26);
pub const BUTTON_BORDER: Color32 = Color32::from_gray(0x7c);
pub const BUTTON_HOVER: Color32 = Color32::from_gray(0x32);
pub const BUTTON_HOVER_BORDER: Color32 = Color32::from_gray(0xa8);
pub const BUTTON_DISABLED_TEXT: Color32 = Color32::from_gray(0x90);
pub const PRIMARY: Color32 = Color32::from_gray(0xf2);
pub const PRIMARY_HOVER: Color32 = Color32::from_gray(0xff);
pub const PRIMARY_TEXT: Color32 = Color32::from_gray(0x14);
pub const FEEDBACK_BORDER: Color32 = Color32::from_gray(0x7c);
pub const FEEDBACK_TEXT: Color32 = Color32::from_gray(0xbd);
pub const FEEDBACK_HOVER: Color32 = Color32::from_gray(0x32);
pub const FEEDBACK_HOVER_BORDER: Color32 = Color32::from_gray(0xa8);
pub const FEEDBACK_HOVER_TEXT: Color32 = Color32::from_gray(0xff);
pub const INPUT_BG: Color32 = Color32::from_gray(0x12);
pub const INPUT_BORDER: Color32 = Color32::from_gray(0x7c);
pub const CHECK_ON: Color32 = Color32::from_gray(0xe6);
pub const ACCENT: Color32 = Color32::from_gray(0xff);
pub const VALUE: Color32 = Color32::from_gray(0xa0);
pub const LIST_BG: Color32 = Color32::from_gray(0x12);
pub const PANEL_HEADER: Color32 = Color32::from_gray(0x1a);
pub const PANEL_HEADER_HOVER: Color32 = Color32::from_gray(0x23);
pub const PANEL_HEADER_LINE: Color32 = Color32::from_gray(0x2c);
pub const PANEL_HEADER_TEXT: Color32 = Color32::from_gray(0xed);
pub const PANEL_OFF_TEXT: Color32 = Color32::from_gray(0x90);
pub const PANEL_BODY: Color32 = Color32::from_gray(0x1a);
pub const TOOL_TEXT: Color32 = Color32::from_gray(0xbd);
pub const TOOL_CHECKED: Color32 = Color32::from_gray(0xff);
pub const GROOVE: Color32 = Color32::from_gray(0x42);
pub const HANDLE: Color32 = Color32::from_gray(0xb4);
pub const TICK: Color32 = Color32::from_gray(0x8e);
pub const ZERO_LIT: Color32 = Color32::from_gray(0xd8);
pub const SCROLL_HANDLE: Color32 = Color32::from_gray(0x40);
pub const SCROLL_HANDLE_HOVER: Color32 = Color32::from_gray(0x88);
pub const SCROLL_HANDLE_ACTIVE: Color32 = Color32::from_gray(0xb4);
pub const STATUS_BG: Color32 = Color32::from_gray(0x1a);
pub const STATUS_TEXT: Color32 = Color32::from_gray(0xa0);
pub const TOOLTIP_BG: Color32 = Color32::from_gray(0x26);
pub const TOOLTIP_BORDER: Color32 = Color32::from_gray(0x5a);
pub const DOT: Color32 = LIT;
pub const DOT_OFF: Color32 = Color32::from_gray(0x6a);
pub const SWITCH_TRACK_ON: Color32 = Color32::from_gray(0x5a);
pub const SWITCH_EDGE_ON: Color32 = Color32::from_gray(0x8a);
pub const SWITCH_TRACK_OFF: Color32 = Color32::from_gray(0x7c);
pub const SWITCH_KNOB_ON: Color32 = Color32::from_gray(0xf0);
pub const SWITCH_KNOB_OFF: Color32 = Color32::from_gray(0xa0);
pub const HISTOGRAM_BG: Color32 = Color32::from_gray(0x10);
pub const CLIP_BG: Color32 = Color32::from_rgba_premultiplied(35, 35, 35, 235);
pub const CLIP_ICON: Color32 = Color32::from_gray(0xa8);
pub const LIST_SELECTED: Color32 = Color32::from_gray(0x47);
pub const LIST_SELECTED_BORDER: Color32 = Color32::from_gray(0xc9);
pub const LIST_HOVER: Color32 = Color32::from_gray(0x23);
pub const THUMB_EMPTY: Color32 = Color32::from_gray(0x26);

/// Standard body and control text.
pub const FONT_SIZE: f32 = 13.0;

/// Uniform control height outside the Develop inspector column (buttons, fields, menus, segmented controls).
pub const CONTROL_HEIGHT: f32 = 30.0;

/// Compact vertical density when the viewport height is under 900 logical pixels.
pub fn compact_height(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < 900.0
}

/// The Develop inspector is the right panel. Dialogs and the library use their own spacing.
pub fn in_develop_column(ui: &egui::Ui) -> bool {
    ui.stack().contained_in(egui::UiKind::RightPanel)
}

/// The bold family registered by [`crate::fonts::install`].
pub fn bold_family() -> FontFamily {
    FontFamily::Name(crate::fonts::BOLD.into())
}

/// Interface text at `size` px.
pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Bold interface text (`font-weight:600`) at `size` px.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, bold_family())
}

/// Applies the style to egui's own widgets (menus, combo boxes, text fields, scroll bars, tooltips).
pub fn apply(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.10;
        style.text_styles = [
            (TextStyle::Small, font(10.0)),
            (TextStyle::Body, font(FONT_SIZE)),
            (TextStyle::Button, font(FONT_SIZE)),
            (TextStyle::Heading, bold(14.0)),
            (TextStyle::Monospace, FontId::new(11.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(6.0, 6.0);
        style.spacing.button_padding = Vec2::new(11.0, 6.0);
        style.spacing.menu_margin = Margin::symmetric(6, 6);
        style.spacing.interact_size.y = 22.0;
        // Thin, quiet scroll bar that stays clear of content and expands/brightens on hover.
        let mut scroll = egui::style::ScrollStyle::thin();
        scroll.floating_width = 3.5;
        scroll.bar_width = 6.0;
        scroll.floating_allocated_width = 7.0;
        scroll.bar_inner_margin = 1.5;
        scroll.bar_outer_margin = 1.5;
        scroll.handle_min_length = 28.0;
        scroll.foreground_color = false;
        scroll.dormant_background_opacity = 0.0;
        scroll.active_background_opacity = 0.0;
        scroll.interact_background_opacity = 0.25;
        scroll.dormant_handle_opacity = 1.0;
        scroll.active_handle_opacity = 1.0;
        scroll.interact_handle_opacity = 1.0;
        style.spacing.scroll = scroll;
        style.interaction.selectable_labels = false;

        let v = &mut style.visuals;
        v.dark_mode = true;
        // Keep field outlines readable when egui composites a disabled child over its panel.
        v.disabled_alpha = 0.90;
        v.window_highlight_topmost = false;
        v.override_text_color = None;
        v.panel_fill = BG;
        v.window_fill = MENU_BG;
        v.window_stroke = Stroke::new(1.0, MENU_BORDER);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(7);
        v.window_shadow = Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(155) };
        v.popup_shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(165) };
        v.extreme_bg_color = BG; // the scroll bar's track (`QScrollBar { background }`)
        v.text_edit_bg_color = Some(INPUT_BG);
        v.faint_bg_color = LIST_BG;
        v.code_bg_color = INPUT_BG;
        v.hyperlink_color = FEEDBACK_TEXT;
        v.selection.bg_fill = CHECKED;
        v.selection.stroke = Stroke::new(1.0, CHECKED_TEXT);
        v.text_cursor.stroke = Stroke::new(1.0, BRAND);
        v.striped = false;
        v.slider_trailing_fill = false;

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = BG;
        w.noninteractive.weak_bg_fill = BG;
        w.noninteractive.bg_stroke = Stroke::new(1.0, PANEL_HEADER_LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.inactive.bg_fill = SCROLL_HANDLE; // the scroll bar handle (egui's own sliders are not used)
        w.inactive.weak_bg_fill = INPUT_BG;
        w.inactive.bg_stroke = Stroke::new(1.0, INPUT_BORDER);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.hovered.bg_fill = SCROLL_HANDLE_HOVER;
        w.hovered.weak_bg_fill = BUTTON_HOVER;
        w.hovered.bg_stroke = Stroke::new(1.0, BUTTON_HOVER_BORDER);
        w.hovered.fg_stroke = Stroke::new(1.0, CHECKED_TEXT);
        w.active.bg_fill = SCROLL_HANDLE_ACTIVE;
        w.active.weak_bg_fill = CHECKED;
        w.active.bg_stroke = Stroke::new(1.0, CHECKED_BORDER);
        w.active.fg_stroke = Stroke::new(1.0, CHECKED_TEXT);
        w.open.bg_fill = INPUT_BG;
        w.open.weak_bg_fill = INPUT_BG;
        w.open.bg_stroke = Stroke::new(1.0, ACCENT);
        w.open.fg_stroke = Stroke::new(1.0, TEXT);
        for visuals in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            visuals.corner_radius = CornerRadius::same(5);
            visuals.expansion = 0.0;
        }
    });
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}
