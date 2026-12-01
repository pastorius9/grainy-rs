//! Settings dialog for external editors (Photoshop, Affinity Photo, GIMP, and others):
//! configure one or more editors with TIFF 16-bit or 8-bit format and ProPhoto RGB, Adobe RGB, or sRGB.

use std::path::Path;

use eframe::egui::{self, Role, Ui, Vec2, WidgetInfo};

use super::maintenance::{PathWait, Pick};
use super::Dialog;
use crate::context::AppContext;
use crate::edit_in::{self, EditColorSpace, EditFormat, EditInState, ExternalEditor};
use crate::text::{tr, tr_with};
use crate::theme as t;
use crate::widgets::{self, Button, Kind};

const LABEL_WIDTH: f32 = 120.0;

/// Modal dialog for managing external editors.
pub struct ExternalEditorsDialog {
    pub editors: Vec<ExternalEditor>,
    pub selected: usize,
    pub message: Option<String>,
}

impl ExternalEditorsDialog {
    pub fn new(mut editors: Vec<ExternalEditor>) -> Self {
        if editors.is_empty() {
            editors.push(ExternalEditor::default());
        }
        Self { editors, selected: 0, message: None }
    }

    fn apply_picked_path(&mut self, path: std::path::PathBuf) {
        if self.editors.is_empty() {
            self.editors.push(ExternalEditor::default());
            self.selected = 0;
        }
        let idx = self.selected.min(self.editors.len() - 1);
        let editor = &mut self.editors[idx];
        editor.path = path.to_string_lossy().into_owned();
        if editor.name.trim().is_empty() {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                editor.name = stem.to_owned();
            }
        }
        self.message = None;
    }

    fn validate_for_save(&self) -> Result<Vec<ExternalEditor>, String> {
        let mut out = Vec::new();
        for editor in &self.editors {
            let name_empty = editor.name.trim().is_empty();
            let path_empty = editor.path.trim().is_empty();
            if name_empty && path_empty {
                continue;
            }
            if path_empty {
                return Err(tr("외부 편집기 실행 파일 경로를 입력해 주세요."));
            }
            out.push(editor.clone());
        }
        Ok(out)
    }
}

fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        Vec2::new(width, t::CONTROL_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().interact_size.y = t::CONTROL_HEIGHT;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(LABEL_WIDTH, t::CONTROL_HEIGHT), egui::Sense::hover());
            widgets::paint_left(ui, rect, label, t::font(t::FONT_SIZE), t::SECTION);
            add(ui);
        },
    );
}

impl Dialog for ExternalEditorsDialog {
    fn id(&self) -> &'static str {
        "external_editors"
    }

    fn show(&mut self, ctx: &egui::Context, cx: &mut AppContext) -> bool {
        if let Some(path) = cx.state::<EditInState>().picked_path.take() {
            self.apply_picked_path(path);
        }

        let frame = super::frame().inner_margin(egui::Margin::same(18));
        let mut action: Option<bool> = None;
        let mut browse_for: Option<String> = None;

        let response = egui::Modal::new(egui::Id::unique("external_editors_dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(580.0);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 8.0);
            ui.label(egui::RichText::new(tr("외부 편집기 설정")).font(t::bold(14.0)).color(t::BRAND));
            widgets::muted(
                ui,
                &tr("원본 옆에 TIFF 사본을 내보내고 편집기에서 저장하면 자동으로 가져와 원본과 스택으로 묶습니다."),
            );

            ui.horizontal(|ui| {
                let add_label = tr("편집기 추가");
                let add_resp = Button::new(&add_label).show(ui);
                add_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, add_label.clone()));
                if add_resp.clicked() {
                    self.editors.push(ExternalEditor::default());
                    self.selected = self.editors.len() - 1;
                    self.message = None;
                }
                let can_up = self.selected > 0 && self.selected < self.editors.len();
                let up_label = tr("위로 이동");
                let up_resp = Button::new(&up_label).enabled(can_up).show(ui);
                up_resp.widget_info(|| WidgetInfo::labeled(Role::Button, can_up, up_label.clone()));
                if up_resp.clicked() && can_up {
                    self.editors.swap(self.selected, self.selected - 1);
                    self.selected -= 1;
                }
                let can_remove = !self.editors.is_empty();
                let remove_label = tr("삭제");
                let remove_resp = Button::new(&remove_label).enabled(can_remove).show(ui);
                remove_resp.widget_info(|| WidgetInfo::labeled(Role::Button, can_remove, remove_label.clone()));
                if remove_resp.clicked() && self.selected < self.editors.len() {
                    self.editors.remove(self.selected);
                    if self.editors.is_empty() {
                        self.editors.push(ExternalEditor::default());
                        self.selected = 0;
                    } else {
                        self.selected = self.selected.min(self.editors.len() - 1);
                    }
                    self.message = None;
                }
            });

            // Editor list
            let list_frame = egui::Frame::new()
                .fill(t::INPUT_BG)
                .stroke(egui::Stroke::new(1.0, t::PANEL_HEADER_LINE))
                .corner_radius(egui::CornerRadius::same(5))
                .inner_margin(egui::Margin::same(6));
            list_frame.show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("external_editors_list").max_height(130.0).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for (index, editor) in self.editors.iter().enumerate() {
                        let is_selected = index == self.selected;
                        let title = if editor.name.trim().is_empty() && editor.path.trim().is_empty() {
                            tr("(새 편집기)")
                        } else if index == 0 {
                            tr_with("{0} (기본)", &[&editor.display_name()])
                        } else {
                            editor.display_name()
                        };
                        let text = format!("{title}  —  {} · {}", editor.format.label(), editor.color_space.label());
                        let item = ui.selectable_label(is_selected, text.clone());
                        item.widget_info(|| WidgetInfo::selected(Role::Button, true, is_selected, text.clone()));
                        if item.clicked() {
                            self.selected = index;
                        }
                    }
                });
            });

            if let Some(editor) = self.editors.get_mut(self.selected) {
                let field_w = 420.0;
                row(ui, &tr("이름"), |ui| {
                    let resp = widgets::line_edit_width(
                        ui,
                        "edit_in_name",
                        &mut editor.name,
                        "Photoshop, Affinity Photo, GIMP…",
                        field_w,
                    );
                    resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, tr("이름")));
                });
                row(ui, &tr("프로그램 경로"), |ui| {
                    let browse_label = tr("찾아보기…");
                    let browse_w =
                        (widgets::galley(ui, &browse_label, t::font(t::FONT_SIZE), t::TEXT).size().x + 22.0).max(82.0);
                    let resp = widgets::line_edit_width(
                        ui,
                        "edit_in_path",
                        &mut editor.path,
                        "",
                        (field_w - browse_w - ui.spacing().item_spacing.x).max(120.0),
                    );
                    resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, tr("프로그램 경로")));
                    let browse_resp = Button::new(&browse_label).width(browse_w).show(ui);
                    browse_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, browse_label.clone()));
                    if browse_resp.clicked() {
                        browse_for = Some(editor.path.clone());
                    }
                });
                row(ui, &tr("파일 형식"), |ui| {
                    let names: Vec<String> = EditFormat::ALL.iter().map(|f| f.label().to_owned()).collect();
                    let current = EditFormat::ALL.iter().position(|f| *f == editor.format).unwrap_or(0);
                    if let Some(i) = crate::panels::controls::choice(
                        ui,
                        "edit_in_format",
                        &tr("파일 형식"),
                        &names,
                        current,
                        field_w,
                    ) {
                        editor.format = EditFormat::ALL[i];
                    }
                });
                row(ui, &tr("출력 색공간"), |ui| {
                    let names: Vec<String> = EditColorSpace::ALL.iter().map(|c| c.label().to_owned()).collect();
                    let current = EditColorSpace::ALL.iter().position(|c| *c == editor.color_space).unwrap_or(0);
                    if let Some(i) = crate::panels::controls::choice(
                        ui,
                        "edit_in_color_space",
                        &tr("출력 색공간"),
                        &names,
                        current,
                        field_w,
                    ) {
                        editor.color_space = EditColorSpace::ALL[i];
                    }
                });
            }

            if let Some(message) = &self.message {
                ui.label(egui::RichText::new(message).color(t::BRAND));
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save_label = tr("저장");
                    let save_resp = Button::new(&save_label).kind(Kind::Primary).show(ui);
                    save_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, save_label.clone()));
                    if save_resp.clicked() {
                        action = Some(true);
                    }
                    let cancel_label = tr("취소");
                    let cancel_resp = Button::new(&cancel_label).show(ui);
                    cancel_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, cancel_label.clone()));
                    if cancel_resp.clicked() {
                        action = Some(false);
                    }
                });
            });
        });

        if let Some(current_path) = browse_for {
            let start = Path::new(&current_path).parent().filter(|p| p.is_dir()).map(Path::to_path_buf);
            let pick = if cfg!(windows) {
                Pick::Open(Some((tr("응용 프로그램"), vec!["exe", "bat", "cmd"])))
            } else {
                Pick::Open(None)
            };
            cx.open_dialog(Box::new(PathWait::open(tr("외부 편집기 선택"), pick, start, |cx, path| {
                cx.state::<EditInState>().picked_path = Some(path);
            })));
        }

        if response.should_close() && action.is_none() {
            action = Some(false);
        }

        match action {
            Some(true) => match self.validate_for_save() {
                Ok(valid) => match edit_in::save_editors(cx, valid) {
                    Ok(()) => {
                        cx.status = tr("외부 편집기 설정을 저장했습니다.");
                        false
                    }
                    Err(error) => {
                        self.message = Some(tr_with("처리하지 못했습니다: {0}", &[&error]));
                        true
                    }
                },
                Err(message) => {
                    self.message = Some(message);
                    true
                }
            },
            Some(false) => false,
            None => true,
        }
    }
}
