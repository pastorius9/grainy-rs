//! The window of 중복 파일 검사 (luma/manager.py `duplicates`): a tree with one branch per group of files whose
//! contents are the same (`그룹 {n} · {count}개`), each file with its name and path, every branch open
//! (`expandAll`), plus Lightroom-workflow actions to select, reject, or add duplicate photos to a collection.
//! It is not modal (`dialog.show()`); 720 × 480 like the oracle's.

use std::collections::BTreeSet;

use eframe::egui::{self, Role, WidgetInfo};
use serde_json::{json, Value};

use super::filter::{ChoiceBox, TextBox};
use super::Dialog;
use crate::commands::collections;
use crate::context::{AppContext, Mode};
use crate::document::LabelField;
use crate::text::{tr, tr_with};
use crate::theme as t;
use crate::widgets::{self, Button, Kind};

/// One group: the rows of `Catalog.photos()` whose files are byte-identical.
pub type Group = Vec<Value>;

/// The duplicates window.
pub struct DuplicatesDialog {
    pub groups: Vec<Group>,
    selected: BTreeSet<u64>,
    pending_select: Option<Vec<u64>>,
    open: bool,
}

fn photo_id(row: &Value) -> Option<u64> {
    row.get("id").and_then(Value::as_u64).or_else(|| {
        row.get("id").and_then(Value::as_i64).and_then(|v| u64::try_from(v).ok())
    })
}

impl DuplicatesDialog {
    pub fn new(groups: Vec<Group>) -> Self {
        Self { groups, selected: BTreeSet::new(), pending_select: None, open: true }
    }

    /// The branch text of group `n` (from 1): `f'그룹 {n} · {len(rows)}개'`.
    pub fn group_text(n: usize, count: usize) -> String {
        crate::commands::files::tr_files_with("그룹 {0} · {1}개", &[&n.to_string(), &count.to_string()])
    }

    /// The rows as the tree shows them: (branch text, [(name, path)]).
    pub fn rows(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.groups
            .iter()
            .enumerate()
            .map(|(i, rows)| {
                let files = rows
                    .iter()
                    .map(|p| {
                        let text = |k: &str| p[k].as_str().unwrap_or("").to_owned();
                        (text("name"), text("path"))
                    })
                    .collect();
                (Self::group_text(i + 1, rows.len()), files)
            })
            .collect()
    }

    /// Currently checked photo IDs in deterministic ascending order.
    pub fn selected_ids(&self) -> Vec<u64> {
        self.selected.iter().copied().collect()
    }

    /// Toggles selection of one photo ID.
    pub fn toggle_id(&mut self, id: u64) {
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
    }

    /// Keeps the first photo of every group unchecked and selects every other copy.
    pub fn select_duplicates(&mut self) {
        self.selected.clear();
        for group in &self.groups {
            for row in group.iter().skip(1) {
                if let Some(id) = photo_id(row) {
                    self.selected.insert(id);
                }
            }
        }
    }

    /// Selects every photo across all duplicate groups.
    pub fn select_all(&mut self) {
        self.selected.clear();
        for group in &self.groups {
            for row in group {
                if let Some(id) = photo_id(row) {
                    self.selected.insert(id);
                }
            }
        }
    }

    /// Clears the dialog's checkbox selection.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// Selects the checked photos in the Library grid, clearing filters first if any are hidden.
    pub fn action_select(&mut self, cx: &mut AppContext) -> usize {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return 0;
        }
        cx.set_mode(Mode::Library);
        if apply_library_selection(cx, &ids) {
            self.pending_select = None;
            cx.status = tr_with("{0}장을 라이브러리에서 선택했습니다.", &[&ids.len().to_string()]);
            return ids.len();
        }
        // Some checked photos are filtered out of the current listing: clear filters and select once refreshed.
        crate::filter_bar::clear(cx);
        collections::clear_filter(cx);
        if apply_library_selection(cx, &ids) {
            self.pending_select = None;
            cx.status = tr_with("{0}장을 라이브러리에서 선택했습니다.", &[&ids.len().to_string()]);
            ids.len()
        } else {
            self.pending_select = Some(ids);
            0
        }
    }

    /// Marks every checked photo as Rejected (`flag = -1`).
    pub fn action_reject(&mut self, cx: &mut AppContext) -> Result<usize, String> {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return Ok(0);
        }
        if cx.doc.library_folder().is_some() {
            if let Some(catalog) = cx.doc.metadata_catalog() {
                let ids_i64: Vec<i64> = ids.iter().map(|&id| id as i64).collect();
                catalog.update_many(&ids_i64, "flag", &json!(-1)).map_err(|e| e.to_string())?;
                cx.doc.request_refresh(false);
            }
        } else if apply_library_selection(cx, &ids) {
            cx.doc.set_label_field(LabelField::Flag, json!(-1))?;
        }
        // Update local cached flag so the dialog immediately shows the rejected marker.
        for group in &mut self.groups {
            for row in group {
                if photo_id(row).is_some_and(|id| self.selected.contains(&id)) {
                    row["flag"] = json!(-1);
                }
            }
        }
        cx.status = tr_with("{0}장을 제외 표시했습니다.", &[&ids.len().to_string()]);
        Ok(ids.len())
    }

    /// Adds all checked photos to an existing plain collection.
    pub fn add_to_existing_collection(&self, cx: &mut AppContext, collection_id: i64) -> usize {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return 0;
        }
        let count = ids.len();
        collections::add_to(cx, collection_id, ids);
        cx.status = tr_with("{0}장을 컬렉션에 추가했습니다.", &[&count.to_string()]);
        count
    }

    /// Creates a new plain collection containing all checked photos.
    pub fn add_to_new_collection(&self, cx: &mut AppContext, name: &str) -> usize {
        let ids = self.selected_ids();
        if ids.is_empty() || name.trim().is_empty() {
            return 0;
        }
        let count = ids.len();
        // Create at the top level rather than accidentally nesting under a currently viewed collection.
        cx.change_query(|q| q.collection = None);
        collections::create_named(cx, name, None, ids);
        cx.status = tr_with("{0}장을 컬렉션에 추가했습니다.", &[&count.to_string()]);
        count
    }

    /// Opens the collection picker (or new-collection prompt when no plain collections exist).
    pub fn prompt_add_to_collection(&self, cx: &mut AppContext) {
        let ids = self.selected_ids();
        if ids.is_empty() || cx.doc.library_folder().is_none() {
            return;
        }
        let plain = collections::plain(cx);
        if plain.is_empty() {
            open_new_collection_prompt(cx, ids);
            return;
        }
        let mut items = vec![tr("[새 컬렉션 만들기…]")];
        items.extend(collections::choice_items(&plain));
        cx.open_dialog(Box::new(ChoiceBox::new(
            "duplicates_collection_add",
            tr("컬렉션에 추가"),
            tr("중복 사진을 추가할 컬렉션"),
            items,
            move |cx, index| {
                if index == 0 {
                    open_new_collection_prompt(cx, ids);
                } else if let Some(collection) = plain.get(index - 1) {
                    let count = ids.len();
                    collections::add_to(cx, collection.id, ids);
                    cx.status = tr_with("{0}장을 컬렉션에 추가했습니다.", &[&count.to_string()]);
                }
            },
        )));
    }
}

fn open_new_collection_prompt(cx: &mut AppContext, ids: Vec<u64>) {
    let default_name = tr("중복 파일");
    cx.open_dialog(Box::new(TextBox::new(
        "duplicates_collection_new",
        tr("컬렉션"),
        tr("이름"),
        &default_name,
        move |cx, name| {
            if name.trim().is_empty() {
                return;
            }
            let count = ids.len();
            cx.change_query(|q| q.collection = None);
            collections::create_named(cx, &name, None, ids);
            cx.status = tr_with("{0}장을 컬렉션에 추가했습니다.", &[&count.to_string()]);
        },
    )));
}

/// Selects every photo in `ids` when all of them are present in the current listing.
fn apply_library_selection(cx: &mut AppContext, ids: &[u64]) -> bool {
    let mut indices = Vec::with_capacity(ids.len());
    for &id in ids {
        let Some(index) = cx.doc.index_of(id) else {
            return false;
        };
        indices.push(index);
    }
    let Some(&first) = indices.first() else {
        return false;
    };
    cx.select_photo(first);
    for &index in &indices[1..] {
        cx.doc.toggle_selected(index);
    }
    true
}

impl Dialog for DuplicatesDialog {
    fn id(&self) -> &'static str {
        "duplicates"
    }

    fn modal(&self) -> bool {
        false
    }

    fn show(&mut self, ctx: &egui::Context, cx: &mut AppContext) -> bool {
        if let Some(pending) = self.pending_select.clone() {
            if !cx.doc.listing_pending() && apply_library_selection(cx, &pending) {
                self.pending_select = None;
                cx.status = tr_with("{0}장을 라이브러리에서 선택했습니다.", &[&pending.len().to_string()]);
            }
        }
        let mut open = self.open;
        let mut close_clicked = false;
        let mut toggled_id: Option<u64> = None;
        let mut do_select = false;
        let mut do_reject = false;
        let mut do_collection = false;
        let can_collection = cx.doc.library_folder().is_some();

        egui::Window::new(tr("중복 파일 · 내용 해시 일치"))
            .id(egui::Id::unique("duplicates"))
            .open(&mut open)
            .frame(super::frame())
            .default_size([760.0, 520.0])
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                ui.set_min_size(egui::vec2(688.0, 440.0));
                // Quick-selection toolbar
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if widgets::button(ui, &tr("중복본만 선택")).clicked() {
                        self.select_duplicates();
                    }
                    if widgets::button(ui, &tr("모두 선택")).clicked() {
                        self.select_all();
                    }
                    if Button::new(&tr("선택 해제")).enabled(!self.selected.is_empty()).show(ui).clicked() {
                        self.clear_selection();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let count = tr_with("{0}개 선택됨", &[&self.selected.len().to_string()]);
                        widgets::label(ui, &count, t::MUTED, t::FONT_SIZE);
                    });
                });
                ui.add_space(6.0);
                let name_width = 240.0;
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.add_sized([name_width, 18.0], egui::Label::new(egui::RichText::new(tr("파일")).color(t::MUTED)));
                    ui.label(egui::RichText::new(tr("경로")).color(t::MUTED));
                });
                ui.separator();

                // Scrollable duplicate groups with checkboxes
                let footer_height = 46.0;
                let scroll_height = (ui.available_height() - footer_height).max(160.0);
                egui::ScrollArea::vertical()
                    .max_height(scroll_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (group_idx, rows) in self.groups.iter().enumerate() {
                            let branch = Self::group_text(group_idx + 1, rows.len());
                            widgets::label(ui, &branch, t::SECTION, t::FONT_SIZE);
                            for row in rows {
                                let id = photo_id(row);
                                let name = row["name"].as_str().unwrap_or("");
                                let path = row["path"].as_str().unwrap_or("");
                                let rejected = row.get("flag").and_then(Value::as_i64) == Some(-1);
                                let shown_name = if rejected { format!("× {name}") } else { name.to_owned() };
                                let mut checked = id.is_some_and(|i| self.selected.contains(&i));
                                ui.horizontal(|ui| {
                                    ui.add_space(8.0);
                                    if let Some(id) = id {
                                        let cb = ui.checkbox(&mut checked, "");
                                        cb.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, checked, name));
                                        if cb.changed() {
                                            toggled_id = Some(id);
                                        }
                                    } else {
                                        ui.add_space(20.0);
                                    }
                                    let name_color = if rejected { t::MUTED } else { t::TEXT };
                                    ui.add_sized(
                                        [name_width - 18.0, 18.0],
                                        egui::Label::new(egui::RichText::new(&shown_name).color(name_color)).truncate(),
                                    );
                                    ui.add(egui::Label::new(egui::RichText::new(path).color(t::VALUE)).truncate());
                                });
                            }
                        }
                    });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);
                // Bottom action bar: Select in Library / Reject / Add to Collection
                let has_sel = !self.selected.is_empty();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if Button::new(&tr("라이브러리에서 선택")).kind(Kind::Primary).enabled(has_sel).show(ui).clicked() {
                        do_select = true;
                    }
                    if Button::new(&tr("제외 표시")).enabled(has_sel).show(ui).clicked() {
                        do_reject = true;
                    }
                    if Button::new(&tr("컬렉션에 추가…"))
                        .enabled(has_sel && can_collection)
                        .show(ui)
                        .clicked()
                    {
                        do_collection = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(ui, &tr("닫기")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        if let Some(id) = toggled_id {
            self.toggle_id(id);
        }
        if close_clicked {
            open = false;
        }

        if do_select {
            self.action_select(cx);
        }
        if do_reject {
            if let Err(message) = self.action_reject(cx) {
                cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
            }
        }
        if do_collection {
            self.prompt_add_to_collection(cx);
        }
        self.open = open;
        self.open
    }
}
