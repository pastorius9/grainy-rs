//! The right column of the Develop screen: the histogram with its clipping buttons, the photo's line, the tool
//! strip and the accordion of panels (port of luma/develop_panels.py `DevelopPanels` and the histogram of
//! luma/widgets.py). The panels themselves are the registered [`Panel`]s.

use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, Panel as EguiPanel, Pos2, Rect, Role, Sense, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo,
};

use super::controls::hint;
use super::{Panel, Tool, PANELS, TOOLS, TOOL_STRIP};
use crate::context::AppContext;
use crate::text::{tr, tr_with};
use crate::theme as t;
use crate::widgets::{self, Button};

/// Draws the column.
pub fn develop_column(ui: &mut Ui, cx: &mut AppContext, panels: &mut [Box<dyn Panel>]) {
    let compact_h = t::compact_height(ui.ctx());
    ui.spacing_mut().interact_size.y = if compact_h { 22.0 } else { 24.0 };
    ui.spacing_mut().button_padding = Vec2::new(7.0, 3.0);
    let footer = EguiPanel::bottom("develop_footer")
        .frame(Frame::new().inner_margin(Margin { left: 12, right: 15, top: if compact_h { 5 } else { 6 }, bottom: 2 }))
        .show_separator_line(false)
        .resizable(false)
        .show(ui, |ui| {
            let width = ui.available_width();
            let labels = [tr("동기화"), tr("초기화")];
            let row = [Button::new(&labels[0]), Button::new(&labels[1])];
            match widgets::button_row(ui, &row, width, 8.0) {
                Some(0) => {
                    cx.run("sync.selected");
                }
                Some(_) => {
                    cx.run("develop.reset");
                }
                None => {}
            }
        });
    let fr = footer.response.rect;
    ui.painter().hline(fr.x_range(), fr.top() + 0.5, Stroke::new(1.0, t::PANEL_HEADER_LINE));
    egui::CentralPanel::no_frame().show(ui, |ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let info = match cx.doc.current() {
            Some(photo) => match photo.original {
                Some((w, h)) => format!("{}  ·  {w} × {h}", photo.name),
                None => photo.name.clone(),
            },
            None if cx.picture_size.x > 0.0 => {
                format!("{} × {}", cx.picture_size.x as u32, cx.picture_size.y as u32)
            }
            None => tr("사진 정보"),
        };
        let summaries = super::summary::for_photo(cx);
        let col_x = ui.max_rect().x_range();
        Frame::new().inner_margin(Margin { left: 12, right: 15, top: 0, bottom: 0 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, if compact_h { 2.0 } else { 4.0 });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                widgets::section(ui, "HISTOGRAM");
                ui.add_space(12.0);
                let width = ui.available_width().max(0.0);
                let caption = widgets::elided_middle(ui, &info, t::font(11.5), t::MUTED, width);
                let (rect, response) =
                    ui.allocate_exact_size(Vec2::new(width, caption.size().y.max(16.0)), Sense::hover());
                let pos = Pos2::new(rect.right() - caption.size().x, rect.center().y - caption.size().y / 2.0);
                ui.painter().galley(pos, caption, t::MUTED);
                response.on_hover_text(&info);
            });
            histogram(ui, cx, compact_h);
            tool_strip(ui, cx, &summaries, compact_h);
        });
        let strip_bottom = ui.cursor().top();
        ui.painter().hline(col_x, strip_bottom - 0.5, Stroke::new(1.0, t::PANEL_HEADER_LINE));
        egui::ScrollArea::vertical().id_salt("develop_panels").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let width = ui.available_width().max(20.0);
            ui.set_max_width(width);
            for (key, title) in PANELS {
                if TOOLS.contains(&key) && cx.tool.panel() != Some(key) {
                    continue;
                }
                panel(ui, cx, key, title, panels, summaries.get(key).map(Vec::as_slice).unwrap_or_default(), compact_h);
            }
        });
    });
}

#[derive(Clone, Copy, Default)]
struct ToneDrag {
    document: u64,
    photo: u64,
    start_x: f32,
    value: f64,
}

/// Lock the tone control at the press position, even when a drag crosses a neighbouring band.
/// On the HDR histogram SDR white is halfway across; the remaining stops belong to Whites.
fn histogram_adjustments(ui: &mut Ui, cx: &mut AppContext, rect: Rect, hdr: bool) {
    let Some(photo) = cx.doc.current() else { return };
    let photo = photo.id;
    let plot = Rect::from_min_max(rect.min + Vec2::new(0.0, 23.0), rect.max);
    let sdr = if hdr { 0.5 } else { 1.0 };
    let keys = ["blacks", "shadows", "exposure", "highlights", "whites"];
    for (index, key) in keys.into_iter().enumerate() {
        let left = plot.left() + plot.width() * index as f32 / 5.0 * sdr;
        let right = if index == 4 { plot.right() } else { plot.left() + plot.width() * (index + 1) as f32 / 5.0 * sdr };
        let band = Rect::from_min_max(Pos2::new(left, plot.top()), Pos2::new(right, plot.bottom()));
        let id = egui::Id::unique(("histogram_tone", key));
        let response = ui.interact(band, id, Sense::drag());
        let spec = crate::adjustments::spec(key).expect("registered tone control");
        if response.hovered() || response.dragged() {
            ui.painter().rect_filled(band, CornerRadius::ZERO, Color32::from_white_alpha(18));
            let label = format!("{}  {}", tr(spec.label), spec.format(cx.settings().f64(key)));
            response.clone().on_hover_cursor(egui::CursorIcon::ResizeHorizontal).on_hover_text(label);
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
                let grab = ToneDrag {
                    photo,
                    document: cx.document_generation,
                    start_x: origin.x,
                    value: cx.settings().f64(key),
                };
                ui.data_mut(|d| d.insert_temp(id, grab));
            }
        }
        let stopped = response.drag_stopped();
        let grab = ui.data_mut(|d| if stopped { d.remove_temp::<ToneDrag>(id) } else { d.get_temp::<ToneDrag>(id) });
        if let Some(grab) = grab.filter(|g| g.photo == photo && g.document == cx.document_generation) {
            if response.dragged_by(egui::PointerButton::Primary) || stopped {
                let value = ui
                    .input(|i| i.pointer.interact_pos())
                    .map(|p| {
                        let fraction = f64::from((p.x - grab.start_x) / plot.width().max(1.0));
                        spec.value_at(spec.position(grab.value + fraction * (spec.high - spec.low)))
                    })
                    .filter(|v| *v != cx.settings().f64(key));
                cx.apply_row(key, widgets::RowEvent { set: value, commit: stopped, ..Default::default() });
            }
        }
    }
}

/// The histogram of the picture on screen (`Histogram.paintEvent`) with the two clipping buttons.
fn histogram(ui: &mut Ui, cx: &mut AppContext, compact_h: bool) {
    let width = ui.available_width().max(24.0);
    let height = if compact_h { 54.0 } else { 70.0 };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(5), t::HISTOGRAM_BG);
    // Five tone-zone guide lines matching the histogram drag bands.
    let zone_color = Color32::from_white_alpha(18);
    for i in 1..5 {
        let x = rect.left() + rect.width() * i as f32 / 5.0;
        painter.vline(x, rect.y_range(), Stroke::new(1.0, zone_color));
    }
    if let Some(bins) = &cx.bins {
        let high = bins.iter().map(crate::histogram::percentile98).fold(0.0f32, f32::max);
        let high = if high > 0.0 { high } else { 1.0 };
        let colors = [(0xe2, 0x67, 0x5a), (0x62, 0xb8, 0x78), (0x58, 0x92, 0xe4)];
        let top_pad = if compact_h { 18.0 } else { 22.0 };
        for (channel, (r, g, b)) in bins.iter().zip(colors) {
            let mut points = vec![Pos2::new(rect.left(), rect.bottom())];
            for (i, v) in channel.iter().enumerate() {
                let x = rect.left() + i as f32 / 127.0 * rect.width();
                let y = rect.bottom() - (*v as f32 / high).min(1.0) * (rect.height() - top_pad).max(4.0);
                points.push(Pos2::new(x, y));
            }
            points.push(Pos2::new(rect.right(), rect.bottom()));
            let line = Color32::from_rgb(r, g, b);
            // Filled area: vertical strips (the outline is not convex).
            for pair in points[1..points.len() - 1].windows(2) {
                let quad =
                    vec![pair[0], pair[1], Pos2::new(pair[1].x, rect.bottom()), Pos2::new(pair[0].x, rect.bottom())];
                painter.add(egui::Shape::convex_polygon(
                    quad,
                    Color32::from_rgba_unmultiplied(r, g, b, 92),
                    Stroke::NONE,
                ));
            }
            painter.add(egui::Shape::line(points, Stroke::new(0.8, line)));
        }
    }
    let hdr = cx.frame.as_ref().and_then(|f| f.hdr);
    if let Some(info) = &hdr {
        crate::hdr::paint_histogram(&painter, rect, info);
    }
    if cx.bins.is_some() {
        histogram_adjustments(ui, cx, rect, hdr.is_some());
    }
    if let Some([r, g, b]) = cx.cursor_rgb {
        let text = format!("R {r:4.1}%  G {g:4.1}%  B {b:4.1}%");
        let galley = painter.layout_no_wrap(text, egui::FontId::monospace(10.0), t::TEXT);
        let pill =
            Rect::from_center_size(Pos2::new(rect.center().x, rect.top() + 12.0), galley.size() + Vec2::new(8.0, 2.0));
        painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgba_unmultiplied(16, 16, 16, 205));
        painter.galley(pill.center() - galley.size() / 2.0, galley, t::TEXT);
    }
    let (btn_w, btn_h, pad) = if compact_h { (23.0, 19.0, 3.0) } else { (26.0, 22.0, 5.0) };
    for (index, active) in [(0, cx.clip_shadows), (1, cx.clip_highlights)] {
        let min = if index == 0 {
            rect.min + Vec2::new(pad, pad)
        } else {
            Pos2::new(rect.right() - btn_w - pad, rect.top() + pad)
        };
        let button = Rect::from_min_size(min, Vec2::new(btn_w, btn_h));
        let response = ui.interact(button, egui::Id::unique(("clip", index)), Sense::click());
        let fill = if active {
            t::CHECKED
        } else if response.hovered() {
            t::BUTTON_HOVER
        } else {
            t::CLIP_BG
        };
        let stroke = if active { Stroke::new(1.0, t::BRAND) } else { Stroke::NONE };
        painter.rect(button, CornerRadius::same(5), fill, stroke, StrokeKind::Inside);
        // `refresh_indicators`: the clipped channels' colour, grey when none.
        let channels = cx.frame.as_ref().map(|f| if index == 0 { f.channels.0 } else { f.channels.1 });
        let color = match channels.filter(|c| c.iter().any(|v| *v)) {
            Some(c) => {
                Color32::from_rgb(if c[0] { 255 } else { 0 }, if c[1] { 255 } else { 0 }, if c[2] { 255 } else { 0 })
            }
            None => t::CLIP_ICON,
        };
        let hdr_indicator = hdr.filter(|_| index == 1).map(|info| crate::hdr::indicator(&info));
        let color = hdr_indicator.as_ref().map_or(color, |(c, _)| *c);
        let c = button.center();
        painter.add(egui::Shape::convex_polygon(
            vec![c + Vec2::new(0.0, -4.0), c + Vec2::new(4.8, 3.8), c + Vec2::new(-4.8, 3.8)],
            color,
            Stroke::NONE,
        ));
        let name = match hdr_indicator {
            Some((_, title)) => title,
            None if index == 0 => tr("검정 클리핑"),
            None => tr("흰색 클리핑"),
        };
        let accessible = name.clone();
        response.widget_info(move || WidgetInfo::selected(Role::Button, true, active, accessible.clone()));
        if response.on_hover_text(name).clicked() {
            if index == 0 {
                cx.clip_shadows = !cx.clip_shadows;
            } else {
                cx.clip_highlights = !cx.clip_highlights;
            }
        }
    }
}

/// The tool strip: 보정 / 크롭 / 복구 / 마스크 (`developTool` buttons, equal widths).
fn tool_strip(
    ui: &mut Ui,
    cx: &mut AppContext,
    summaries: &std::collections::HashMap<&str, Vec<String>>,
    compact_h: bool,
) {
    let width = ui.available_width().max(24.0);
    let gap = 4.0;
    let each = ((width - gap * 3.0) / 4.0).max(16.0);
    let height = if compact_h { 23.0 } else { 26.0 };
    let (strip, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    for (i, (tool, title)) in TOOL_STRIP.iter().enumerate() {
        let rect =
            Rect::from_min_size(strip.min + Vec2::new(i as f32 * (each + gap), 0.0), Vec2::new(each, strip.height()));
        let response = ui.interact(rect, egui::Id::unique(("tool", i)), Sense::click());
        let checked = cx.tool == *tool;
        let painter = ui.painter();
        if response.hovered() && !checked {
            painter.rect_filled(rect.shrink2(Vec2::new(0.0, 2.0)), CornerRadius::same(4), t::LIST_HOVER);
        }
        if checked {
            let line = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 2.0), rect.max);
            painter.rect_filled(line, CornerRadius::ZERO, t::ACCENT);
        }
        let color = if checked {
            t::TOOL_CHECKED
        } else if response.hovered() {
            t::TEXT
        } else {
            t::TOOL_TEXT
        };
        let tab_label = tr(title);
        let font = if checked { t::bold(t::FONT_SIZE) } else { t::font(t::FONT_SIZE) };
        painter.text(rect.center() - Vec2::new(0.0, 1.0), egui::Align2::CENTER_CENTER, &tab_label, font, color);
        let accessible = tab_label.clone();
        response.widget_info(move || WidgetInfo::selected(Role::Tab, true, checked, accessible.clone()));
        // Healing and masks: their dot in the strip, since their panel shows only while the tool is open.
        if let Some(panel) = tool.panel().filter(|p| super::has_switch(p)) {
            if summaries.contains_key(panel) {
                let off = !super::is_on(cx.settings(), panel);
                widgets::paint_dot(ui, Pos2::new(rect.right() - 7.0, rect.top() + 7.0), off);
            }
        }
        let response = match tool {
            Tool::Healing => response.on_hover_text(format!("{tab_label} ({})", hint("Q"))),
            Tool::Masks => response.on_hover_text(tr_with(
                "마스크 · 새 마스크: 브러시 {0} · 선형 {1} · 방사형 {2}",
                &[&hint("K"), &hint("M"), &hint("Shift+M")],
            )),
            _ => response,
        };
        if response.clicked() {
            cx.select_tool(*tool);
        }
    }
}

/// One panel: the header (chevron, title, summary, switch, context menu) and, when expanded, its body.
fn panel(
    ui: &mut Ui,
    cx: &mut AppContext,
    key: &'static str,
    title: &str,
    panels: &mut [Box<dyn Panel>],
    summary: &[String],
    compact_h: bool,
) {
    let expanded = if TOOLS.contains(&key) { true } else { cx.expanded.contains(&key) };
    let settings = cx.settings();
    let switch = super::has_switch(key);
    let on = !switch || super::is_on(settings, key);
    let edited = !summary.is_empty();
    let width = ui.available_width().max(24.0);
    let title_text = tr(title);
    let galley = widgets::galley(ui, title_text.clone(), t::bold(t::FONT_SIZE), t::PANEL_HEADER_TEXT);
    let height = if compact_h { 23.0 } else { 25.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let header_label = title_text.clone();
    response.widget_info(move || WidgetInfo::selected(Role::Button, true, expanded, header_label.clone()));
    let (sw_w, sw_h) = if compact_h { (24.0, 14.0) } else { (26.0, 15.0) };
    let switch_rect =
        Rect::from_min_size(Pos2::new(rect.right() - 8.0 - sw_w, rect.center().y - sw_h * 0.5), Vec2::new(sw_w, sw_h));
    let switch_response = switch.then(|| {
        let resp = ui
            .interact(switch_rect.expand2(Vec2::new(4.0, 5.0)), egui::Id::unique(("panel_switch", key)), Sense::click())
            .on_hover_text(tr("이 패널의 보정을 켜고 끕니다. 꺼도 값은 그대로 남습니다."));
        let switch_label = tr_with("{0} 패널 켜기·끄기", &[&title_text]);
        resp.widget_info(move || WidgetInfo::selected(Role::Switch, true, on, switch_label.clone()));
        resp
    });
    let switch_hover = switch_response.as_ref().is_some_and(|r| r.hovered());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        if response.hovered() && !switch_hover { t::PANEL_HEADER_HOVER } else { t::PANEL_HEADER },
    );
    // Subtle divider above every panel except when right under the tool strip's own bottom border.
    if key != "basic" {
        painter.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, t::PANEL_HEADER_LINE));
    }
    let text_color = if on { t::PANEL_HEADER_TEXT } else { t::PANEL_OFF_TEXT };
    let arrow_color = if on { t::MUTED } else { t::PANEL_OFF_TEXT };
    widgets::arrow(ui, Pos2::new(rect.left() + 14.5, rect.center().y), expanded, arrow_color);
    let text_galley = widgets::galley(ui, title_text.clone(), t::bold(t::FONT_SIZE), text_color);
    ui.painter().galley(
        Pos2::new(rect.left() + 25.0, rect.center().y - text_galley.size().y / 2.0),
        text_galley,
        text_color,
    );
    let summary_left = rect.left() + 33.0 + galley.size().x;
    let summary_right = switch_rect.left() - 8.0;
    let room = summary_right - summary_left;
    if !on || (!expanded && edited) {
        let color = if on { t::LIT } else { t::PANEL_OFF_TEXT };
        let detail = super::summary::header(ui, cx, key, room, on, expanded);
        if room > 0.0 {
            let area = Rect::from_min_max(Pos2::new(summary_left, rect.top()), Pos2::new(summary_right, rect.bottom()));
            ui.painter_at(area).galley(
                Pos2::new(summary_right - detail.size().x, rect.center().y - detail.size().y / 2.0),
                detail,
                color,
            );
        }
    } else if switch && edited {
        // The changed values of an open panel can be on another tab or in a closed section.
        widgets::paint_dot(ui, Pos2::new(summary_right - 3.0, rect.center().y), false);
    }
    if edited && room > 0.0 {
        let left = if on && expanded { summary_right - 8.0 } else { summary_left };
        let area = Rect::from_min_max(Pos2::new(left, rect.top()), Pos2::new(summary_right, rect.bottom()));
        ui.interact(area, egui::Id::unique(("panel_dot", key)), Sense::hover()).on_hover_text(format!(
            "{}\n{}",
            tr("기본값과 다른 보정이 있습니다"),
            summary.join(" · ")
        ));
    }
    if switch {
        widgets::paint_switch(ui, switch_rect, on, switch_hover);
    }
    if let Some(r) = &switch_response {
        if r.clicked() {
            cx.doc.edit_mut().switch_panel(key, !on);
        }
    }
    let switch_clicked = switch_response.as_ref().is_some_and(|r| r.clicked());
    if response.clicked() && !switch_clicked {
        cx.toggle_panel(key, !expanded);
    }
    response.context_menu(|ui| {
        let mut solo = cx.solo;
        if ui.add(egui::Button::new(tr("단일 패널 모드")).selected(solo)).clicked() {
            solo = !solo;
            cx.solo = solo;
            if solo {
                cx.expanded.truncate(1);
            }
            ui.close();
        }
        if ui.button(tr("모든 패널 접기")).clicked() {
            cx.expanded.clear();
            ui.close();
        }
    });
    if expanded {
        Frame::new()
            .fill(t::PANEL_BODY)
            .inner_margin(Margin { left: 12, right: 8, top: if compact_h { 2 } else { 3 }, bottom: 3 })
            .show(ui, |ui| {
                ui.set_width((width - 20.0).max(20.0));
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                let mut body = |ui: &mut Ui| match panels.iter_mut().find(|p| p.key() == key) {
                    Some(panel) => panel.ui(ui, cx),
                    None => cx.sliders(ui, crate::adjustments::Place::Panel(key)),
                };
                if on {
                    body(ui);
                } else {
                    let tag = egui::UiStackInfo::default().with_tag("panel_off");
                    ui.scope_builder(egui::UiBuilder::new().ui_stack_info(tag), body);
                }
            });
    }
}
