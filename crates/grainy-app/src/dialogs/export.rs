//! The export dialog (luma/app.py `ExportDialog`): destination, presets (built-in, user CRUD,
//! multi-preset batch export), naming with live preview and collision policy, format/quality/size
//! limit/TIFF compression, post-resize output sharpening, colour-managed text/PNG watermark, and
//! advanced options. Also the failure summary dialog and the quick-export folder picker wait state.

use std::collections::HashSet;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

use eframe::egui::{self, Color32, CornerRadius, Sense, Stroke, StrokeKind, Ui, Vec2};
use grainy_core::export::{
    format_hex_color, parse_hex_color, CollisionPolicy, ExportPreset, SharpenAmount, SharpenMedia, TiffCompression,
    WatermarkAnchor, WatermarkFont, WatermarkKind, DEFAULT_PAPER_PPI, MAX_PAPER_PPI, MAX_SEQUENCE_START,
    MAX_SIZE_LIMIT_KB, MIN_PAPER_PPI, MIN_SIZE_LIMIT_KB,
};
use serde_json::Value;

use super::native::{self, Chosen, Purpose};
use super::Dialog;
use crate::commands::export as cmd;
use crate::context::AppContext;
use crate::export::{format_label, ExportOptions, COLOR_SPACES, FORMATS};
use crate::text::{tr, tr_with};
use crate::theme as t;
use crate::widgets::{self, Button, Kind};

const LABEL_WIDTH: f32 = 136.0;
const FIELD_WIDTH: f32 = 422.0;

/// Sample photo metadata used to render a live filename example inside the export dialog.
#[derive(Debug, Clone)]
pub struct SamplePhoto {
    pub stem: String,
    pub source_path: String,
    pub record: Value,
}

impl SamplePhoto {
    pub fn fallback() -> Self {
        let record = serde_json::json!({
            "path": "DSC01234.RAF",
            "settings": {},
            "info": {"date": "2026:05:15 10:30:00", "camera": "Camera"},
            "user_metadata": {}
        });
        Self { stem: "DSC01234".into(), source_path: "DSC01234.RAF".into(), record }
    }

    pub fn from_record(record: &Value) -> Self {
        let path = record.get("path").and_then(Value::as_str).unwrap_or("DSC01234.RAF");
        let stem = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("photo")
            .to_owned();
        Self { stem, source_path: path.to_owned(), record: record.clone() }
    }

    fn preview(&self, options: &ExportOptions) -> Result<String, String> {
        use grainy_service::export::{export_plans_with_options, PlanAction};
        let formatted = self.formatted_name(options)?;
        if options.folder.is_empty() {
            return Ok(formatted);
        }
        let base = std::path::Path::new(&options.folder);
        crate::paths::writable(base).map_err(|e| e.to_string())?;
        let folder = grainy_platform::export_safety::resolve_safe_subfolder(base, &options.subfolder)
            .map_err(|_| tr("하위 폴더는 경로 구분자 없는 한 단계 폴더 이름만 입력할 수 있습니다."))?;
        if !folder.try_exists().map_err(|_| tr("내보내기 폴더를 읽을 수 없습니다."))? {
            return Ok(formatted);
        }
        let plans = export_plans_with_options(std::slice::from_ref(&self.record), &folder, &options.service())
            .map_err(|_| tr("내보내기 폴더를 읽을 수 없습니다."))?;
        let plan = &plans[0];
        let file_name = std::path::Path::new(&plan.destination).file_name().unwrap_or_default().to_string_lossy();
        let relative = if options.subfolder.is_empty() {
            file_name.into_owned()
        } else {
            format!("{}/{file_name}", options.subfolder)
        };
        match &plan.action {
            PlanAction::Skip => Ok(tr_with("{0} (건너뛰기)", &[&relative])),
            PlanAction::Refuse(reason) => Err(tr(reason.korean_message())),
            _ => Ok(relative),
        }
    }

    fn formatted_name(&self, options: &ExportOptions) -> Result<String, String> {
        let values =
            grainy_service::export::name_values_ext(&self.record, &options.custom_text, &options.export_preset_name);
        let name = grainy_service::export::preview_filename(
            &options.naming,
            &self.stem,
            options.sequence_start.max(1),
            &values,
            options.format_name(),
            &self.source_path,
        )
        .map_err(|_| tr("파일 이름 규칙을 확인해 주세요."))?;
        let sub = &options.subfolder;
        if sub.is_empty() {
            Ok(name)
        } else {
            Ok(format!("{sub}/{name}"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PresetPrompt {
    None,
    SaveNew,
    Rename(String),
}

/// The export dialog with the values being edited.
pub struct ExportDialog {
    pub options: ExportOptions,
    /// The last validation or preset message (already localized).
    pub message: Option<String>,
    /// How many photos will be exported.
    pub count: usize,
    /// First selected photo's metadata for live filename preview.
    pub sample: SamplePhoto,
    // Directory enumeration can block on removable or network storage. Keep at most one lookup in flight.
    preview_pending: Option<Receiver<(ExportOptions, Result<String, String>)>>,
    preview_result: Option<(ExportOptions, std::time::Instant, Result<String, String>)>,
    /// Currently selected preset id (None = Custom / modified).
    pub active_preset: Option<String>,
    /// Whether multi-preset export mode is expanded.
    pub multi_preset_mode: bool,
    /// Preset ids checked for multi-preset export.
    pub selected_presets: HashSet<String>,
    /// Collapsible section expansion states.
    pub show_naming_details: bool,
    pub show_sharpen: bool,
    pub show_watermark: bool,
    pub show_advanced: bool,
    /// Inline preset name edit prompt.
    preset_prompt: PresetPrompt,
    preset_name_input: String,
    /// Editable hex string synced with `options.watermark.color`.
    watermark_hex: String,
    /// Last entered JPEG KB limit (kept when toggling checkbox off and on).
    size_limit_kb_draft: u32,
}

impl ExportDialog {
    pub fn new(options: ExportOptions, count: usize, sample: SamplePhoto) -> Self {
        let show_naming_details =
            !options.custom_text.is_empty() || !options.subfolder.is_empty() || options.sequence_start != 1;
        let show_sharpen = options.output_sharpen.is_enabled();
        let show_watermark = options.watermark.is_enabled();
        let watermark_hex = format_hex_color(options.watermark.color);
        let size_limit_kb_draft = options.max_file_size_kb.unwrap_or(500);
        Self {
            options,
            message: None,
            count,
            sample,
            preview_pending: None,
            preview_result: None,
            active_preset: None,
            multi_preset_mode: false,
            selected_presets: HashSet::new(),
            show_naming_details,
            show_sharpen,
            show_watermark,
            show_advanced: false,
            preset_prompt: PresetPrompt::None,
            preset_name_input: String::new(),
            watermark_hex,
            size_limit_kb_draft,
        }
    }

    fn filename_example(&mut self, ctx: &egui::Context) -> Result<String, String> {
        if let Some(pending) = &self.preview_pending {
            match pending.try_recv() {
                Ok((options, result)) => {
                    self.preview_result = Some((options, std::time::Instant::now(), result));
                    self.preview_pending = None;
                }
                Err(TryRecvError::Disconnected) => self.preview_pending = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let cached = self.preview_result.as_ref().filter(|(options, _, _)| options == &self.options);
        let interval = std::time::Duration::from_secs(2);
        if !self.options.folder.is_empty()
            && self.preview_pending.is_none()
            && cached.is_none_or(|(_, at, _)| at.elapsed() >= interval)
        {
            let (tx, rx) = channel();
            let sample = self.sample.clone();
            let options = self.options.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = sample.preview(&options);
                if tx.send((options, result)).is_ok() {
                    ctx.request_repaint();
                }
            });
            self.preview_pending = Some(rx);
        }
        if !self.options.folder.is_empty() {
            ctx.request_repaint_after(interval);
        }
        cached.map(|(_, _, result)| result.clone()).unwrap_or_else(|| self.sample.formatted_name(&self.options))
    }

    fn apply_preset(&mut self, preset: &ExportPreset) {
        let folder = self.options.folder.clone();
        self.options = ExportOptions::from_spec(&preset.spec, folder, preset.name.clone());
        self.active_preset = Some(preset.id.clone());
        self.watermark_hex = format_hex_color(self.options.watermark.color);
        if let Some(kb) = self.options.max_file_size_kb {
            self.size_limit_kb_draft = kb;
        }
        if self.options.output_sharpen.is_enabled() {
            self.show_sharpen = true;
        }
        if self.options.watermark.is_enabled() {
            self.show_watermark = true;
        }
        if !self.options.custom_text.is_empty()
            || !self.options.subfolder.is_empty()
            || self.options.sequence_start != 1
        {
            self.show_naming_details = true;
        }
        self.message = None;
    }
}

fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        Vec2::new(width, t::CONTROL_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().interact_size.y = t::CONTROL_HEIGHT;
            let (rect, response) = ui.allocate_exact_size(Vec2::new(LABEL_WIDTH, t::CONTROL_HEIGHT), Sense::hover());
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), label));
            widgets::paint_left(ui, rect, label, t::font(t::FONT_SIZE), t::SECTION);
            add(ui);
        },
    );
}

fn section_title(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(title).font(t::bold(t::FONT_SIZE)).color(t::TEXT));
}

fn collapsible_header(ui: &mut Ui, title: &str, summary: &str, active: bool, open: &mut bool) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, t::CONTROL_HEIGHT), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), title));
    let fill = if resp.hovered() || resp.has_focus() { t::PANEL_HEADER_HOVER } else { t::PANEL_HEADER };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    ui.painter().rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, t::PANEL_HEADER_LINE), StrokeKind::Inside);
    widgets::arrow(ui, egui::pos2(rect.left() + 13.0, rect.center().y), *open, t::MUTED);
    let left_rect = Rect::from_min_max(rect.min + Vec2::new(25.0, 0.0), rect.max - Vec2::new(10.0, 0.0));
    widgets::paint_left(ui, left_rect, title, t::bold(t::FONT_SIZE), t::PANEL_HEADER_TEXT);
    if !summary.is_empty() {
        let color = if active { t::LIT } else { t::MUTED };
        let g = widgets::galley(ui, summary, t::font(12.0), color);
        let pos = egui::pos2(rect.max.x - 10.0 - g.size().x, rect.center().y - g.size().y * 0.5);
        ui.painter().galley(pos, g, color);
    }
    if resp.clicked() {
        *open = !*open;
    }
}

use egui::Rect;

fn preset_label(preset: &ExportPreset) -> String {
    let base = match preset.id.as_str() {
        "builtin.web_jpeg" => tr("웹용 JPEG (2048px)"),
        "builtin.web_500kb" => tr("웹용 JPEG (500 KB 제한)"),
        "builtin.full_jpeg" => tr("원본 크기 JPEG"),
        "builtin.print_tiff_zip" => tr("인쇄용 16비트 TIFF (ZIP)"),
        "builtin.archive_tiff_lzw" => tr("보관용 16비트 TIFF (LZW)"),
        "builtin.original" => tr("원본 + 설정"),
        _ => preset.name.clone(),
    };
    if preset.builtin {
        format!("{base} · {}", tr("내장"))
    } else {
        base
    }
}

fn preset_brief(preset: &ExportPreset) -> String {
    let fmt = tr(format_label(&preset.spec.format));
    let mut parts = vec![fmt];
    if let Some(kb) = preset.spec.max_file_size_kb {
        parts.push(format!("≤ {kb} KB"));
    } else if preset.spec.format == "TIFF 16-bit" || preset.spec.format == "TIFF 8-bit" {
        match preset.spec.tiff_compression {
            TiffCompression::None => {}
            TiffCompression::Lzw => parts.push("LZW".into()),
            TiffCompression::Zip => parts.push("ZIP".into()),
        }
    }
    if preset.spec.longest > 0 {
        parts.push(format!("{}px", preset.spec.longest));
    }
    if !preset.spec.subfolder.is_empty() {
        parts.push(format!("{}/", preset.spec.subfolder));
    }
    parts.join(" · ")
}

fn sharpen_summary(options: &ExportOptions) -> (String, bool) {
    if options.is_original() {
        return (tr("원본 복사에서 사용 불가"), false);
    }
    let s = options.output_sharpen;
    if !s.is_enabled() {
        return (tr("끔"), false);
    }
    let media = match s.media {
        SharpenMedia::None => tr("끔"),
        SharpenMedia::Screen => tr("화면"),
        SharpenMedia::MattePaper => tr("무광 용지"),
        SharpenMedia::GlossyPaper => tr("유광 용지"),
    };
    let amount = match s.amount {
        SharpenAmount::Low => tr("약하게"),
        SharpenAmount::Standard => tr("보통"),
        SharpenAmount::High => tr("강하게"),
    };
    let text = if s.media.is_paper() {
        format!("{media} · {amount} · {} PPI", s.resolution_ppi)
    } else {
        format!("{media} · {amount}")
    };
    (text, true)
}

fn watermark_summary(options: &ExportOptions) -> (String, bool) {
    if options.is_original() {
        return (tr("원본 복사에서 사용 불가"), false);
    }
    match options.watermark.kind {
        WatermarkKind::None => (tr("끔"), false),
        WatermarkKind::Text => (format!("{} · {}%", tr("텍스트"), options.watermark.opacity.round() as u32), true),
        WatermarkKind::Image => (format!("{} · {}%", tr("PNG 이미지"), options.watermark.opacity.round() as u32), true),
    }
}

fn advanced_summary(options: &ExportOptions) -> String {
    let mut parts = Vec::new();
    if options.grayscale {
        parts.push(tr("흑백 자동"));
    }
    if options.dither {
        parts.push(tr("디더링"));
    }
    if parts.is_empty() {
        tr("모두 끔")
    } else {
        parts.join(" · ")
    }
}

impl Dialog for ExportDialog {
    fn id(&self) -> &'static str {
        "export"
    }

    fn receive(&mut self, chosen: &Chosen) {
        match (chosen.purpose, chosen.paths.first()) {
            (Purpose::ExportFolder, Some(folder)) => {
                self.options.folder = folder.to_string_lossy().into_owned();
                self.message = None;
            }
            (Purpose::WatermarkImage, Some(file)) => {
                self.options.watermark.image_path = file.to_string_lossy().into_owned();
                self.options.watermark.kind = WatermarkKind::Image;
                self.show_watermark = true;
                self.message = None;
            }
            _ => {}
        }
    }

    fn show(&mut self, ctx: &egui::Context, cx: &mut AppContext) -> bool {
        let frame = super::frame();
        let presets = cmd::all_presets(cx);
        let mut action: Option<bool> = None;
        let mut choose_folder = false;
        let mut choose_watermark = false;
        let mut preset_op: Option<PresetOp> = None;

        let max_body = (ctx.content_rect().height() - 150.0).clamp(320.0, 820.0);
        let response = egui::Modal::new(egui::Id::unique("export_dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(571.0);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 7.0);

            // Header
            ui.label(egui::RichText::new(tr("사진 내보내기")).font(t::bold(18.0)).color(t::BRAND));
            widgets::muted(ui, &tr_with("선택한 사진 {0}장을 새 파일로 저장합니다.", &[&self.count.to_string()]));

            // Scrollable body keeps the dialog comfortable even with all pro panels expanded.
            egui::ScrollArea::vertical()
                .max_height(max_body)
                .min_scrolled_height(max_body)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                ui.set_width(564.0);
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

                // --- Presets bar ---
                preset_op = self.presets_ui(ui, &presets);

                ui.separator();

                // --- Section 1: Destination & Naming ---
                section_title(ui, &tr("저장 위치 및 파일 이름"));
                row(ui, &tr("저장 위치"), |ui| {
                    let choose_label = tr("폴더 선택");
                    let btn_w = Button::new(&choose_label).size(ui).x;
                    widgets::line_edit_width(
                        ui,
                        "export_folder",
                        &mut self.options.folder,
                        "",
                        (FIELD_WIDTH - btn_w - 6.0).max(160.0),
                    );
                    if widgets::button(ui, &choose_label).clicked() {
                        choose_folder = true;
                    }
                });

                if !self.multi_preset_mode {
                    row(ui, &tr("파일 이름 규칙"), |ui| {
                        widgets::line_edit_width(ui, "export_naming", &mut self.options.naming, "", FIELD_WIDTH);
                    });

                    // Live filename example
                    ui.horizontal(|ui| {
                        ui.add_space(LABEL_WIDTH + 6.0);
                        match self.filename_example(ui.ctx()) {
                            Ok(example) => {
                                widgets::label(ui, &tr_with("예시: {0}", &[&example]), t::ACCENT, 11.5);
                            }
                            Err(err) => {
                                widgets::label(ui, &err, t::BRAND, 11.5);
                            }
                        }
                    });

                    // Collision policy
                    row(ui, &tr("중복 파일"), |ui| {
                        let names = vec![
                            tr("번호 붙이기 (안전)"),
                            tr("건너뛰기"),
                        ];
                        let cur = CollisionPolicy::ALL
                            .iter()
                            .position(|c| *c == self.options.collision)
                            .unwrap_or(0);
                        if let Some(i) = crate::panels::controls::choice(
                            ui,
                            "export_collision",
                            &tr("중복 파일"),
                            &names,
                            cur,
                            FIELD_WIDTH,
                        ) {
                            self.options.collision = CollisionPolicy::ALL[i];
                        }
                    });
                    // Collapsible naming details (tokens, custom text, sequence start, subfolder)
                    let naming_summary = if !self.options.custom_text.is_empty()
                        || !self.options.subfolder.is_empty()
                        || self.options.sequence_start != 1
                    {
                        tr("설정됨")
                    } else {
                        tr("기본값")
                    };
                    collapsible_header(
                        ui,
                        &tr("이름 세부 설정"),
                        &naming_summary,
                        naming_summary == tr("설정됨"),
                        &mut self.show_naming_details,
                    );
                    if self.show_naming_details {
                        egui::Frame::new()
                            .corner_radius(5)
            .fill(t::INPUT_BG)
                            .stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    widgets::label(ui, &tr("토큰 추가"), t::MUTED, 11.0);
                                    for token in [
                                        "{stem}",
                                        "{n:03d}",
                                        "{custom}",
                                        "{date}",
                                        "{yyyymmdd}",
                                        "{camera}",
                                        "{film}",
                                        "{export_preset}",
                                    ] {
                                        if ui.small_button(token).clicked() {
                                            if !self.options.naming.is_empty()
                                                && !self.options.naming.ends_with(['_', '-', ' '])
                                            {
                                                self.options.naming.push('_');
                                            }
                                            self.options.naming.push_str(token);
                                        }
                                    }
                                });
                                row(ui, &tr("사용자 텍스트"), |ui| {
                                    widgets::line_edit_width(
                                        ui,
                                        "export_custom_text",
                                        &mut self.options.custom_text,
                                        &tr("예: 서울여행, 클라이언트명"),
                                        FIELD_WIDTH - 24.0,
                                    );
                                });
                                row(ui, &tr("시작 번호"), |ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut self.options.sequence_start)
                                            .range(1..=MAX_SEQUENCE_START),
                                    );
                                    ui.add_space(12.0);
                                    widgets::label(ui, &tr("하위 폴더"), t::SECTION, t::FONT_SIZE);
                                    widgets::line_edit_width(
                                        ui,
                                        "export_subfolder",
                                        &mut self.options.subfolder,
                                        &tr("선택 사항 (예: web)"),
                                        190.0,
                                    );
                                });
                            });
                    }

                    // --- Section 2: Format & Sizing ---
                    section_title(ui, &tr("파일 형식 및 크기"));
                    let fields = self.options.fields();
                    row(ui, &tr("파일 형식"), |ui| {
                        let listed = crate::export::listed_formats();
                        let names: Vec<String> = listed.iter().map(|i| tr(format_label(FORMATS[*i]))).collect();
                        let current = listed.iter().position(|i| *i == self.options.format).unwrap_or(0);
                        if let Some(i) = crate::panels::controls::choice(
                            ui,
                            "export_format",
                            &tr("파일 형식"),
                            &names,
                            current,
                            FIELD_WIDTH,
                        ) {
                            self.options.set_format(listed[i]);
                            self.active_preset = None;
                        }
                    });

                    // Context-sensitive Quality / Size limit / TIFF compression row
                    let fmt_name = self.options.format_name();
                    if fmt_name == "Original" {
                        ui.horizontal(|ui| {
                            ui.add_space(LABEL_WIDTH + 6.0);
                            widgets::muted(ui, &tr("원본 파일과 Grainy XMP 보정 설정을 그대로 복사합니다."));
                        });
                    } else if fields.tiff_compression {
                        row(ui, &tr("TIFF 압축"), |ui| {
                            let names = vec![
                                tr("없음 (무압축)"),
                                tr("LZW (무손실)"),
                                tr("ZIP / Deflate (무손실)"),
                            ];
                            let cur = TiffCompression::ALL
                                .iter()
                                .position(|c| *c == self.options.tiff_compression)
                                .unwrap_or(0);
                            if let Some(i) = crate::panels::controls::choice(
                                ui,
                                "export_tiff_compression",
                                &tr("TIFF 압축"),
                                &names,
                                cur,
                                FIELD_WIDTH,
                            ) {
                                self.options.tiff_compression = TiffCompression::ALL[i];
                                self.active_preset = None;
                            }
                        });
                    } else if fmt_name == "JPEG XL" {
                        row(ui, &tr("품질"), |ui| {
                            ui.add_enabled(
                                !self.options.jxl_lossless,
                                egui::DragValue::new(&mut self.options.quality).range(0..=100),
                            );
                            widgets::checkbox(ui, &mut self.options.jxl_lossless, &tr("무손실"));
                            ui.selectable_value(&mut self.options.jxl_8bit, true, tr("8비트"));
                            ui.selectable_value(&mut self.options.jxl_8bit, false, tr("16비트"));
                        });
                    } else if fmt_name == "JPEG" {
                        row(ui, &tr("품질"), |ui| {
                            let mut limit_on = self.options.max_file_size_kb.is_some();
                            ui.add_enabled(!limit_on, egui::DragValue::new(&mut self.options.quality).range(40..=100));
                            ui.add_space(10.0);
                            if widgets::checkbox(ui, &mut limit_on, &tr("파일 크기 제한")).changed() {
                                self.options.max_file_size_kb =
                                    if limit_on { Some(self.size_limit_kb_draft.max(1)) } else { None };
                                self.active_preset = None;
                            }
                            if let Some(ref mut kb) = self.options.max_file_size_kb {
                                ui.add(
                                    egui::DragValue::new(kb)
                                        .range(MIN_SIZE_LIMIT_KB..=MAX_SIZE_LIMIT_KB)
                                        .speed(10.0)
                                        .suffix(" KB"),
                                );
                                self.size_limit_kb_draft = *kb;
                            }
                        });
                    } else if fields.quality {
                        row(ui, &tr("품질"), |ui| {
                            ui.add(egui::DragValue::new(&mut self.options.quality).range(40..=100));
                        });
                    }

                    row(ui, &tr("긴 변 (px)"), |ui| {
                        ui.add_enabled_ui(fields.longest, |ui| {
                            ui.add(egui::DragValue::new(&mut self.options.longest).range(0..=30000).speed(50.0));
                            if self.options.longest == 0 {
                                widgets::label(ui, &tr("원본 크기"), t::MUTED, t::FONT_SIZE);
                            }
                        });
                    });

                    row(ui, &tr("출력 색공간"), |ui| {
                        if fmt_name == "AVIF HDR 10-bit" {
                            widgets::label(ui, "Rec.2100 PQ · BT.2020", t::TEXT, t::FONT_SIZE);
                            return;
                        }
                        let names: Vec<String> = COLOR_SPACES.iter().map(|c| (*c).to_owned()).collect();
                        ui.add_enabled_ui(fields.color_space, |ui| {
                            if let Some(i) = crate::panels::controls::choice(
                                ui,
                                "export_space",
                                &tr("출력 색공간"),
                                &names,
                                self.options.color_space,
                                FIELD_WIDTH,
                            ) {
                                self.options.color_space = i;
                                self.active_preset = None;
                            }
                        });
                    });

                    ui.add_enabled_ui(fields.keep_metadata, |ui| {
                        widgets::checkbox(ui, &mut self.options.keep_metadata, &tr("EXIF·IPTC·GPS 메타데이터 유지"));
                    });

                    ui.add_space(4.0);

                    // --- Collapsible Section: Output Sharpening ---
                    let (sh_sum, sh_active) = sharpen_summary(&self.options);
                    collapsible_header(ui, &tr("출력 선명화"), &sh_sum, sh_active, &mut self.show_sharpen);
                    if self.show_sharpen {
                        self.sharpen_ui(ui, fields.output_sharpen);
                    }

                    // --- Collapsible Section: Watermark ---
                    let (wm_sum, wm_active) = watermark_summary(&self.options);
                    collapsible_header(ui, &tr("워터마크"), &wm_sum, wm_active, &mut self.show_watermark);
                    if self.show_watermark && self.watermark_ui(ui, fields.watermark) {
                        choose_watermark = true;
                    }

                    // --- Collapsible Section: Advanced options ---
                    let adv_sum = advanced_summary(&self.options);
                    collapsible_header(ui, &tr("고급 옵션"), &adv_sum, false, &mut self.show_advanced);
                    if self.show_advanced {
                        egui::Frame::new()
                            .corner_radius(5)
            .fill(t::INPUT_BG)
                            .stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add_enabled_ui(fields.grayscale, |ui| {
                                    widgets::checkbox(
                                        ui,
                                        &mut self.options.grayscale,
                                        &tr("흑백 사진은 흑백 파일로 저장 (sRGB)"),
                                    )
                                    .on_hover_text(tr("모든 픽셀이 무채색이면 1채널 흑백 파일과 흑백 ICC로 저장합니다. 화면에 보이는 밝기는 같고 파일이 작아집니다."));
                                });
                                ui.add_enabled_ui(fields.dither, |ui| {
                                    widgets::checkbox(
                                        ui,
                                        &mut self.options.dither,
                                        &tr("8비트 저장 시 계단 현상 방지 (디더링)"),
                                    )
                                    .on_hover_text(tr("8비트로 줄일 때 눈에 띄지 않는 고정 노이즈를 더해 하늘 같은 부드러운 영역의 띠를 막습니다. 순수한 검정·흰색은 그대로입니다."));
                                });
                            });
                    }
                }
            });

            // Footer (pinned outside scroll area)
            if let Some(ref message) = self.message {
                ui.label(egui::RichText::new(message).color(t::BRAND));
            }
            ui.add_space(4.0);
            ui.allocate_ui(Vec2::new(564.0, t::CONTROL_HEIGHT), |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, &tr("취소")).clicked() {
                        action = Some(false);
                    }
                    ui.add_space(6.0);
                    let save_label = if self.multi_preset_mode {
                        tr_with("프리셋 {0}개로 저장", &[&self.selected_presets.len().to_string()])
                    } else {
                        tr("저장")
                    };
                    if Button::new(&save_label).kind(Kind::Primary).show(ui).clicked() {
                        action = Some(true);
                    }
                });
            });
            if crate::hdr::enabled() {
                widgets::muted(
                    ui,
                    &tr("HDR TIFF: HDR 모드 사진만 저장 · 선형 작업 색공간 · 32비트\nJPEG·일반 PNG/TIFF는 SDR 미리보기 설정으로 저장합니다."),
                );
            }
        });

        // Apply deferred preset operations on AppContext.
        if let Some(op) = preset_op {
            self.handle_preset_op(cx, op);
        }

        if choose_folder {
            let kept = std::mem::replace(&mut cx.export_options.folder, self.options.folder.clone());
            cx.choose(Purpose::ExportFolder);
            cx.export_options.folder = kept;
        }
        if choose_watermark {
            let kept = std::mem::replace(
                &mut cx.export_options.watermark.image_path,
                self.options.watermark.image_path.clone(),
            );
            cx.choose(Purpose::WatermarkImage);
            cx.export_options.watermark.image_path = kept;
        }

        if response.should_close() && action.is_none() {
            action = Some(false);
        }
        match action {
            Some(true) => {
                if self.multi_preset_mode {
                    if self.options.folder.trim().is_empty() || !std::path::Path::new(&self.options.folder).is_dir() {
                        self.message = Some(tr("저장할 폴더를 선택해 주세요."));
                        return true;
                    }
                    let chosen: Vec<ExportPreset> =
                        presets.into_iter().filter(|p| self.selected_presets.contains(&p.id)).collect();
                    if chosen.is_empty() {
                        self.message = Some(tr("내보낼 프리셋을 하나 이상 선택해 주세요."));
                        return true;
                    }
                    cx.start_multi_export(self.options.folder.clone(), chosen);
                    false
                } else {
                    match self.validate_ink().and_then(|()| self.options.validate_dialog()) {
                        Ok(()) => {
                            cx.start_export(self.options.clone());
                            false
                        }
                        Err(message) => {
                            self.message = Some(message);
                            true
                        }
                    }
                }
            }
            Some(false) => false,
            None => true,
        }
    }
}

enum PresetOp {
    Apply(Box<ExportPreset>),
    SaveNew(String),
    UpdateExisting(String),
    Rename(String, String),
    Delete(String),
}

impl ExportDialog {
    fn presets_ui(&mut self, ui: &mut Ui, presets: &[ExportPreset]) -> Option<PresetOp> {
        let mut op = None;
        let active_obj = self.active_preset.as_deref().and_then(|id| presets.iter().find(|p| p.id == id));

        row(ui, &tr("내보내기 프리셋"), |ui| {
            let mut labels = vec![tr("사용자 지정")];
            labels.extend(presets.iter().map(preset_label));
            let current = self
                .active_preset
                .as_deref()
                .and_then(|id| presets.iter().position(|p| p.id == id))
                .map_or(0, |i| i + 1);
            let save_label = tr("새로 저장");
            let custom_active = active_obj.is_some_and(|p| !p.builtin);
            let combo_w = if custom_active {
                210.0
            } else {
                let save_w = Button::new(&save_label).size(ui).x;
                (FIELD_WIDTH - save_w - 6.0).max(210.0)
            };
            if let Some(choice_idx) = crate::panels::controls::choice(
                ui,
                "export_preset_choice",
                &tr("내보내기 프리셋"),
                &labels,
                current,
                combo_w,
            ) {
                if choice_idx == 0 {
                    self.active_preset = None;
                    self.options.export_preset_name.clear();
                } else if let Some(preset) = presets.get(choice_idx - 1) {
                    op = Some(PresetOp::Apply(Box::new(preset.clone())));
                }
            }
            if let Some(p) = active_obj.filter(|p| !p.builtin) {
                if widgets::button(ui, &tr("업데이트")).clicked() {
                    op = Some(PresetOp::UpdateExisting(p.name.clone()));
                }
            }
            if widgets::button(ui, &save_label).clicked() {
                self.preset_prompt = PresetPrompt::SaveNew;
                self.preset_name_input = active_obj.map(|p| p.name.clone()).unwrap_or_default();
            }
            if let Some(p) = active_obj.filter(|p| !p.builtin) {
                if widgets::button(ui, &tr("이름 변경")).clicked() {
                    self.preset_prompt = PresetPrompt::Rename(p.id.clone());
                    self.preset_name_input = p.name.clone();
                }
                if widgets::button(ui, &tr("삭제"))
                    .on_hover_text(tr("프리셋만 삭제하며 이미 내보낸 파일은 건드리지 않습니다."))
                    .clicked()
                {
                    op = Some(PresetOp::Delete(p.id.clone()));
                }
            }
        });

        // Inline prompt for Save New or Rename
        if self.preset_prompt != PresetPrompt::None {
            egui::Frame::new()
                .corner_radius(5)
                .fill(t::INPUT_BG)
                .stroke(Stroke::new(1.0, t::CHECKED_BORDER))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let label = match &self.preset_prompt {
                            PresetPrompt::SaveNew => tr("프리셋 이름"),
                            PresetPrompt::Rename(_) => tr("새 프리셋 이름"),
                            PresetPrompt::None => String::new(),
                        };
                        widgets::label(ui, &label, t::TEXT, t::FONT_SIZE);
                        widgets::line_edit_width(ui, "export_preset_name", &mut self.preset_name_input, "", 260.0);
                        if Button::new(&tr("확인")).kind(Kind::Primary).show(ui).clicked() {
                            let name = self.preset_name_input.trim().to_owned();
                            match self.preset_prompt.clone() {
                                PresetPrompt::SaveNew => op = Some(PresetOp::SaveNew(name)),
                                PresetPrompt::Rename(id) => op = Some(PresetOp::Rename(id, name)),
                                PresetPrompt::None => {}
                            }
                            self.preset_prompt = PresetPrompt::None;
                        }
                        if widgets::button(ui, &tr("취소")).clicked() {
                            self.preset_prompt = PresetPrompt::None;
                        }
                    });
                });
        }

        // Multi-preset batch export mode toggle + list
        ui.horizontal(|ui| {
            ui.add_space(LABEL_WIDTH + 6.0);
            widgets::checkbox(ui, &mut self.multi_preset_mode, &tr("여러 프리셋으로 한 번에 내보내기"));
        });
        if self.multi_preset_mode {
            egui::Frame::new()
                .corner_radius(5)
            .fill(t::INPUT_BG)
                .stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::muted(
                        ui,
                        &tr("체크한 프리셋을 모두 순서대로 한 번에 내보냅니다. 각 프리셋의 형식·크기·이름 규칙이 적용됩니다."),
                    );
                    ui.add_space(4.0);
                    for preset in presets {
                        let mut checked = self.selected_presets.contains(&preset.id);
                        ui.horizontal(|ui| {
                            if widgets::checkbox(ui, &mut checked, &preset_label(preset)).changed() {
                                if checked {
                                    self.selected_presets.insert(preset.id.clone());
                                } else {
                                    self.selected_presets.remove(&preset.id);
                                }
                            }
                            widgets::label(ui, &preset_brief(preset), t::MUTED, 11.0);
                        });
                    }
                });
        }
        op
    }

    fn validate_ink(&self) -> Result<(), String> {
        if !self.options.is_original()
            && self.options.watermark.kind == WatermarkKind::Text
            && parse_hex_color(&self.watermark_hex).is_none()
        {
            return Err(tr("워터마크 색상을 #RRGGBB 형식으로 입력해 주세요."));
        }
        Ok(())
    }

    fn handle_preset_op(&mut self, cx: &mut AppContext, op: PresetOp) {
        match op {
            PresetOp::Apply(preset) => self.apply_preset(&preset),
            PresetOp::SaveNew(name) | PresetOp::UpdateExisting(name) => {
                if let Err(message) = self.validate_ink() {
                    self.message = Some(message);
                    return;
                }
                let spec = self.options.to_spec();
                match cmd::save_user_preset(cx, &name, spec) {
                    Ok(saved) => {
                        self.active_preset = Some(saved.id);
                        self.options.export_preset_name = saved.name;
                        self.message = Some(tr("내보내기 프리셋을 저장했습니다."));
                    }
                    Err(err) => self.message = Some(err),
                }
            }
            PresetOp::Rename(id, new_name) => match cmd::rename_user_preset(cx, &id, &new_name) {
                Ok(renamed) => {
                    if self.selected_presets.remove(&id) {
                        self.selected_presets.insert(renamed.id.clone());
                    }
                    self.active_preset = Some(renamed.id);
                    self.options.export_preset_name = renamed.name;
                    self.message = Some(tr("프리셋 이름을 변경했습니다."));
                }
                Err(err) => self.message = Some(err),
            },
            PresetOp::Delete(id) => match cmd::delete_user_preset(cx, &id) {
                Ok(()) => {
                    self.selected_presets.remove(&id);
                    if self.active_preset.as_deref() == Some(id.as_str()) {
                        self.active_preset = None;
                        self.options.export_preset_name.clear();
                    }
                    self.message = Some(tr("프리셋을 삭제했습니다. 내보낸 파일은 그대로 유지됩니다."));
                }
                Err(err) => self.message = Some(err),
            },
        }
    }

    fn sharpen_ui(&mut self, ui: &mut Ui, enabled: bool) {
        egui::Frame::new()
            .corner_radius(5)
            .fill(t::INPUT_BG)
            .stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !enabled {
                    widgets::muted(
                        ui,
                        &tr("원본 + 설정 형식은 픽셀을 다시 렌더링하지 않으므로 출력 선명화를 사용할 수 없습니다."),
                    );
                    return;
                }
                row(ui, &tr("대상 매체"), |ui| {
                    let names = vec![tr("끔"), tr("화면"), tr("무광 용지"), tr("유광 용지")];
                    let cur =
                        SharpenMedia::ALL.iter().position(|m| *m == self.options.output_sharpen.media).unwrap_or(0);
                    if let Some(i) = crate::panels::controls::choice(
                        ui,
                        "export_sharpen_media",
                        &tr("대상 매체"),
                        &names,
                        cur,
                        FIELD_WIDTH - 24.0,
                    ) {
                        self.options.output_sharpen.media = SharpenMedia::ALL[i];
                        if self.options.output_sharpen.resolution_ppi == 0 {
                            self.options.output_sharpen.resolution_ppi = DEFAULT_PAPER_PPI;
                        }
                        self.active_preset = None;
                    }
                });
                if self.options.output_sharpen.is_enabled() {
                    row(ui, &tr("강도"), |ui| {
                        for (amount, label) in [
                            (SharpenAmount::Low, tr("약하게")),
                            (SharpenAmount::Standard, tr("보통")),
                            (SharpenAmount::High, tr("강하게")),
                        ] {
                            let active = self.options.output_sharpen.amount == amount;
                            if Button::new(&label).checked(active).width(92.0).show(ui).clicked() {
                                self.options.output_sharpen.amount = amount;
                                self.active_preset = None;
                            }
                        }
                    });
                    if self.options.output_sharpen.media.is_paper() {
                        row(ui, &tr("인쇄 해상도"), |ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.options.output_sharpen.resolution_ppi)
                                    .range(MIN_PAPER_PPI..=MAX_PAPER_PPI)
                                    .suffix(" PPI"),
                            );
                            widgets::muted(ui, &tr("크기 조정 후 해상도에 맞춰 자동 조절됩니다."));
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.add_space(LABEL_WIDTH + 6.0);
                            widgets::muted(ui, &tr("크기 조정 후 최종 픽셀 크기에 맞춰 적용됩니다."));
                        });
                    }
                }
            });
    }

    fn watermark_ui(&mut self, ui: &mut Ui, enabled: bool) -> bool {
        let mut pick_png = false;
        egui::Frame::new()
            .corner_radius(5)
            .fill(t::INPUT_BG)
            .stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !enabled {
                    widgets::muted(
                        ui,
                        &tr("원본 + 설정 형식은 원본 파일을 그대로 복사하므로 워터마크를 넣을 수 없습니다."),
                    );
                    return;
                }
                row(ui, &tr("워터마크 종류"), |ui| {
                    for (kind, label) in [
                        (WatermarkKind::None, tr("끔")),
                        (WatermarkKind::Text, tr("텍스트")),
                        (WatermarkKind::Image, tr("PNG 이미지")),
                    ] {
                        let active = self.options.watermark.kind == kind;
                        if Button::new(&label).checked(active).width(104.0).show(ui).clicked() {
                            self.options.watermark.kind = kind;
                            self.active_preset = None;
                        }
                    }
                });
                match self.options.watermark.kind {
                    WatermarkKind::None => return,
                    WatermarkKind::Text => {
                        row(ui, &tr("워터마크 문구"), |ui| {
                            widgets::line_edit_width(
                                ui,
                                "export_wm_text",
                                &mut self.options.watermark.text,
                                &tr("예: © 2026 이름"),
                                FIELD_WIDTH - 24.0,
                            );
                        });
                        row(ui, &tr("글꼴"), |ui| {
                            let names =
                                vec!["Ubuntu Sans".to_owned(), "Aileron Clean".to_owned(), "Hack Mono".to_owned()];
                            let cur =
                                WatermarkFont::ALL.iter().position(|f| *f == self.options.watermark.font).unwrap_or(0);
                            if let Some(i) =
                                crate::panels::controls::choice(ui, "export_wm_font", &tr("글꼴"), &names, cur, 180.0)
                            {
                                self.options.watermark.font = WatermarkFont::ALL[i];
                                self.active_preset = None;
                            }
                            widgets::muted(ui, &tr("대체 글꼴은 기기마다 다릅니다."));
                        });
                        row(ui, &tr("색상"), |ui| {
                            let [r, g, b] = self.options.watermark.color;
                            let (swatch_rect, _) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::hover());
                            ui.painter().rect_filled(swatch_rect, CornerRadius::same(2), Color32::from_rgb(r, g, b));
                            ui.painter().rect_stroke(
                                swatch_rect,
                                CornerRadius::same(2),
                                Stroke::new(1.0, t::MENU_BORDER),
                                StrokeKind::Inside,
                            );
                            let resp = widgets::line_edit_width(ui, "export_wm_hex", &mut self.watermark_hex, "", 86.0);
                            if resp.changed() {
                                if let Some(rgb) = parse_hex_color(&self.watermark_hex) {
                                    self.options.watermark.color = rgb;
                                    self.active_preset = None;
                                }
                            }
                            for (rgb, tip) in [
                                ([255, 255, 255], tr("흰색")),
                                ([20, 20, 20], tr("검정")),
                                ([210, 210, 210], tr("밝은 회색")),
                                ([240, 210, 150], tr("따뜻한 금색")),
                            ] {
                                let (r_box, r_resp) = ui.allocate_exact_size(Vec2::new(20.0, 20.0), Sense::click());
                                ui.painter().rect_filled(
                                    r_box,
                                    CornerRadius::same(2),
                                    Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                                );
                                let border =
                                    if self.options.watermark.color == rgb { t::ACCENT } else { t::MENU_BORDER };
                                ui.painter().rect_stroke(
                                    r_box,
                                    CornerRadius::same(2),
                                    Stroke::new(1.0, border),
                                    StrokeKind::Inside,
                                );
                                if r_resp.on_hover_text(&tip).clicked() {
                                    self.options.watermark.color = rgb;
                                    self.watermark_hex = format_hex_color(rgb);
                                    self.active_preset = None;
                                }
                            }
                        });
                    }
                    WatermarkKind::Image => {
                        row(ui, &tr("PNG 파일"), |ui| {
                            let pick_label = tr("PNG 선택");
                            let btn_w = Button::new(&pick_label).size(ui).x;
                            widgets::line_edit_width(
                                ui,
                                "export_wm_image",
                                &mut self.options.watermark.image_path,
                                &tr("투명 배경 PNG 로고"),
                                (FIELD_WIDTH - 24.0 - btn_w - 6.0).max(150.0),
                            );
                            if widgets::button(ui, &pick_label).clicked() {
                                pick_png = true;
                            }
                        });
                    }
                }

                // Placement grid + Size / Opacity / Inset sliders
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(LABEL_WIDTH, 76.0), Sense::hover());
                    widgets::paint_left(ui, rect, &tr("위치 및 크기"), t::font(t::FONT_SIZE), t::TEXT);

                    // 3x3 visual anchor selector
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(3.0, 3.0);
                        let grid = [
                            [WatermarkAnchor::TopLeft, WatermarkAnchor::TopCenter, WatermarkAnchor::TopRight],
                            [WatermarkAnchor::MiddleLeft, WatermarkAnchor::Center, WatermarkAnchor::MiddleRight],
                            [WatermarkAnchor::BottomLeft, WatermarkAnchor::BottomCenter, WatermarkAnchor::BottomRight],
                        ];
                        for row_anchors in grid {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(3.0, 3.0);
                                for anchor in row_anchors {
                                    let selected = self.options.watermark.anchor == anchor;
                                    let (cell, resp) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                                    let bg = if selected {
                                        t::CHECKED
                                    } else if resp.hovered() {
                                        t::BUTTON_HOVER
                                    } else {
                                        t::BUTTON
                                    };
                                    let border = if selected { t::CHECKED_BORDER } else { t::BUTTON_BORDER };
                                    ui.painter().rect_filled(cell, CornerRadius::same(2), bg);
                                    ui.painter().rect_stroke(
                                        cell,
                                        CornerRadius::same(2),
                                        Stroke::new(1.0, border),
                                        StrokeKind::Inside,
                                    );
                                    let dot_color = if selected { t::CHECKED_TEXT } else { t::MUTED };
                                    ui.painter().circle_filled(
                                        cell.center(),
                                        if selected { 3.5 } else { 2.0 },
                                        dot_color,
                                    );
                                    if resp.clicked() {
                                        self.options.watermark.anchor = anchor;
                                        self.active_preset = None;
                                    }
                                }
                            });
                        }
                    });

                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                        ui.horizontal(|ui| {
                            widgets::label(ui, &tr("상대 크기"), t::TEXT, t::FONT_SIZE);
                            ui.add(
                                egui::DragValue::new(&mut self.options.watermark.size)
                                    .range(1.0..=50.0)
                                    .speed(0.25)
                                    .fixed_decimals(1)
                                    .suffix(" %"),
                            );
                        });
                        ui.horizontal(|ui| {
                            widgets::label(ui, &tr("불투명도"), t::TEXT, t::FONT_SIZE);
                            ui.add(
                                egui::DragValue::new(&mut self.options.watermark.opacity)
                                    .range(1.0..=100.0)
                                    .speed(1.0)
                                    .fixed_decimals(0)
                                    .suffix(" %"),
                            );
                        });
                        ui.horizontal(|ui| {
                            widgets::label(ui, &tr("여백"), t::TEXT, t::FONT_SIZE);
                            ui.add(
                                egui::DragValue::new(&mut self.options.watermark.inset)
                                    .range(0.0..=25.0)
                                    .speed(0.25)
                                    .fixed_decimals(1)
                                    .suffix(" %"),
                            );
                        });
                    });
                });
                ui.horizontal(|ui| {
                    ui.add_space(LABEL_WIDTH + 6.0);
                    widgets::muted(ui, &tr("출력 색공간(HDR 포함)에 맞춰 워터마크 색상을 자동 변환합니다."));
                });
            });
        pick_png
    }
}

/// The box listing the photos an export could not write: `QMessageBox.warning(self, '일부 파일 내보내기 실패',
/// '\n'.join(result['failures']))`.
pub struct ExportFailures {
    /// `name: message` per photo.
    pub lines: Vec<String>,
}

impl Dialog for ExportFailures {
    fn id(&self) -> &'static str {
        "export_failures"
    }

    fn show(&mut self, ctx: &egui::Context, _cx: &mut AppContext) -> bool {
        let mut closed = false;
        let response = egui::Modal::new(egui::Id::unique("export_failures")).frame(super::frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(egui::RichText::new(tr("일부 파일 내보내기 실패")).font(t::bold(14.0)).color(t::BRAND));
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                for line in &self.lines {
                    widgets::label(ui, &crate::text::export_failure(line), t::TEXT, t::FONT_SIZE);
                }
            });
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if Button::new(&tr("확인")).kind(Kind::Primary).show(ui).clicked() {
                    closed = true;
                }
            });
        });
        !(closed || response.should_close())
    }
}

/// The wait for the answer of the folder dialog of a quick export
/// (`QFileDialog.getExistingDirectory(self, title, start)`): draws nothing; the answer starts the export with the
/// options of the quick export in that folder, a cancel does nothing.
pub struct QuickFolder {
    options: ExportOptions,
    answer: Receiver<Chosen>,
}

impl QuickFolder {
    /// Opens the native folder dialog (on its own thread) and waits for it.
    pub fn new(cx: &AppContext, title: &str, start: String, options: ExportOptions) -> Self {
        let (tx, answer) = channel();
        let start = (!start.is_empty()).then(|| std::path::PathBuf::from(start));
        native::open(Purpose::ExportFolder, tr(title), start, tx, cx.waker.clone());
        Self { options, answer }
    }
}

impl Dialog for QuickFolder {
    fn id(&self) -> &'static str {
        "export_quick_folder"
    }

    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, _ctx: &egui::Context, cx: &mut AppContext) -> bool {
        match self.answer.try_recv() {
            Ok(chosen) => {
                crate::commands::export::finish_quick(cx, self.options.clone(), chosen.paths.into_iter().next());
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::memory_document;
    use crate::render::TestCard;

    #[test]
    fn filename_example_uses_destination_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let options = ExportOptions {
            folder: dir.path().to_string_lossy().into_owned(),
            naming: "same".into(),
            ..ExportOptions::default()
        };
        std::fs::write(dir.path().join("same.jpg"), b"camera").unwrap();
        let sample = SamplePhoto::fallback();
        assert_eq!(sample.preview(&options).unwrap(), "same_2.jpg");
        let leading = ExportOptions { subfolder: " prints".into(), ..options.clone() };
        assert_eq!(sample.preview(&leading).unwrap(), " prints/same.jpg");
        let skip = ExportOptions { collision: CollisionPolicy::Skip, ..options };
        let example = sample.preview(&skip).unwrap();
        assert!(example.contains("same.jpg") && example != "same.jpg", "{example}");
    }

    #[test]
    fn invalid_displayed_ink_cannot_be_saved_in_a_preset() {
        let mut cx = AppContext::new(&egui::Context::default(), Box::<TestCard>::default(), memory_document());
        let mut dlg = ExportDialog::new(ExportOptions::default(), 1, SamplePhoto::fallback());
        dlg.options.watermark.kind = WatermarkKind::Text;
        dlg.options.watermark.text = "Proof".into();
        dlg.watermark_hex = "#12345Z".into();
        dlg.handle_preset_op(&mut cx, PresetOp::SaveNew("Print".into()));
        assert!(cmd::user_presets(&cx).is_empty());
        assert!(dlg.message.is_some());
        dlg.watermark_hex = "#+1FFFF".into();
        assert!(dlg.validate_ink().is_err());
    }

    #[test]
    fn renaming_a_checked_preset_keeps_it_in_the_batch() {
        let mut cx = AppContext::new(&egui::Context::default(), Box::<TestCard>::default(), memory_document());
        let preset = cmd::save_user_preset(&mut cx, "Print", Default::default()).unwrap();
        let mut dlg = ExportDialog::new(ExportOptions::default(), 1, SamplePhoto::fallback());
        dlg.selected_presets.insert(preset.id.clone());
        dlg.handle_preset_op(&mut cx, PresetOp::Rename(preset.id, "Paper".into()));
        assert_eq!(dlg.selected_presets, HashSet::from([cmd::user_presets(&cx)[0].id.clone()]));
    }
}
