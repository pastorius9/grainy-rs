//! Lightroom-style inline Library Filter Bar (`Text` / `Attribute` / `Metadata` / `None`) above the grid.
//!
//! Kept in its own file with a single registration line in `view.rs` (`crate::filter_bar::show(ui, self)`).
//! Uses the existing catalog `Query` (`search` and `rules`) evaluated by `grainy_catalog::query::matches`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, Panel, Rect, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
};
use grainy_catalog::Catalog;
use serde_json::{json, Map, Value};

use crate::commands::{always, Command, Invocation};
use crate::context::{AppContext, Mode};
use crate::text::{tr, tr_with};
use crate::theme as t;
use crate::widgets;

pub const COMMANDS: &[Command] = &[
    Command { id: "view.filter_bar", label: "필터 바 켜기·끄기", enabled: always, run: toggle_filter_bar },
    Command { id: "view.focus_search", label: "검색창으로 이동", enabled: always, run: focus_search },
];

/// Active tab of the inline Filter Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    None,
    Text,
    Attribute,
    Metadata,
}

/// Which field the inline Text filter matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextField {
    #[default]
    Any,
    Name,
    Keywords,
    Camera,
    Lens,
}

impl TextField {
    const ALL: [Self; 5] = [Self::Any, Self::Name, Self::Keywords, Self::Camera, Self::Lens];

    fn label(self) -> &'static str {
        match self {
            Self::Any => "전체 (파일명·키워드)",
            Self::Name => "파일 이름",
            Self::Keywords => "키워드",
            Self::Camera => "카메라",
            Self::Lens => "렌즈",
        }
    }

    fn rule_key(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Name => Some("name"),
            Self::Keywords => Some("keywords"),
            Self::Camera => Some("camera"),
            Self::Lens => Some("lens"),
        }
    }
}

/// Rating comparison operator (`≥`, `≤`, `=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RatingOp {
    #[default]
    AtLeast,
    AtMost,
    Equal,
}

impl RatingOp {
    fn symbol(self) -> &'static str {
        match self {
            Self::AtLeast => "≥",
            Self::AtMost => "≤",
            Self::Equal => "=",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::AtLeast => Self::AtMost,
            Self::AtMost => Self::Equal,
            Self::Equal => Self::AtLeast,
        }
    }
}

/// Quick ISO range options in the Metadata tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsoRange {
    #[default]
    Any,
    Low,
    Mid,
    High,
}

impl IsoRange {
    const ALL: [Self; 4] = [Self::Any, Self::Low, Self::Mid, Self::High];

    fn label(self) -> String {
        match self {
            Self::Any => tr("모든 ISO"),
            Self::Low => "ISO ≤ 400".to_owned(),
            Self::Mid => "ISO 401–1600".to_owned(),
            Self::High => "ISO ≥ 1600".to_owned(),
        }
    }
}

/// Colour swatches matching Grainy's grid caption colours (`view.rs`).
const LABEL_SWATCHES: [(&str, Color32); 5] = [
    ("빨강", Color32::from_rgb(0xec, 0x99, 0x8c)),
    ("노랑", Color32::from_rgb(0xee, 0xd0, 0x8e)),
    ("초록", Color32::from_rgb(0x95, 0xc9, 0xaa)),
    ("파랑", Color32::from_rgb(0x95, 0xbc, 0xe9)),
    ("보라", Color32::from_rgb(0xc6, 0xa2, 0xe2)),
];

const ORIENTATIONS: [(&str, &str); 4] =
    [("전체", ""), ("가로", "landscape"), ("세로", "portrait"), ("정사각", "square")];

/// Cached metadata facet values and counts from the open catalog.
#[derive(Debug, Clone, Default)]
pub struct Facets {
    pub dates: Vec<(String, usize)>,
    pub cameras: Vec<(String, usize)>,
    pub lenses: Vec<(String, usize)>,
    pub extensions: Vec<(String, usize)>,
}

/// Persistent UI state for the inline Library Filter Bar (`cx.state::<FilterBarState>()`).
#[derive(Debug, Clone)]
pub struct FilterBarState {
    pub tab: Tab,
    /// Master enable switch (`Ctrl+L` toggles without losing criteria).
    pub enabled: bool,
    /// When set, the next frame focuses the Text search input (`Ctrl+F`).
    pub focus_text: bool,
    // Text filter
    pub text_field: TextField,
    pub text_query: String,
    // Attribute filters
    pub flags: BTreeSet<i64>,
    pub rating: Option<i64>,
    pub rating_op: RatingOp,
    pub labels: BTreeSet<String>,
    pub orientation: String,
    pub virtual_only: bool,
    pub missing_only: bool,
    // Metadata filters
    pub date: String,
    pub camera: String,
    pub lens: String,
    pub extension: String,
    pub iso: IsoRange,
    // Facets cache
    pub facets: Facets,
    facets_key: Option<(u64, usize)>,
    facets_loading: bool,
    /// Tracks rules/search last pushed by this bar so external clears (`필터·컬렉션 해제`) sync back cleanly.
    applied_rules: Value,
    applied_search: String,
}

impl Default for FilterBarState {
    fn default() -> Self {
        Self {
            tab: Tab::None,
            enabled: true,
            focus_text: false,
            text_field: TextField::Any,
            text_query: String::new(),
            flags: BTreeSet::new(),
            rating: None,
            rating_op: RatingOp::AtLeast,
            labels: BTreeSet::new(),
            orientation: String::new(),
            virtual_only: false,
            missing_only: false,
            date: String::new(),
            camera: String::new(),
            lens: String::new(),
            extension: String::new(),
            iso: IsoRange::Any,
            facets: Facets::default(),
            facets_key: None,
            facets_loading: false,
            applied_rules: json!({}),
            applied_search: String::new(),
        }
    }
}

impl FilterBarState {
    /// Whether any filter bar criterion is currently configured.
    pub fn has_criteria(&self) -> bool {
        !self.text_query.trim().is_empty()
            || !self.flags.is_empty()
            || self.rating.is_some()
            || !self.labels.is_empty()
            || !self.orientation.is_empty()
            || self.virtual_only
            || self.missing_only
            || !self.date.is_empty()
            || !self.camera.is_empty()
            || !self.lens.is_empty()
            || !self.extension.is_empty()
            || self.iso != IsoRange::Any
    }

    /// Clears all inline filter bar criteria (preserving facets cache).
    pub fn clear_criteria(&mut self) {
        self.text_query.clear();
        self.flags.clear();
        self.rating = None;
        self.rating_op = RatingOp::AtLeast;
        self.labels.clear();
        self.orientation.clear();
        self.virtual_only = false;
        self.missing_only = false;
        self.date.clear();
        self.camera.clear();
        self.lens.clear();
        self.extension.clear();
        self.iso = IsoRange::Any;
        self.enabled = true;
    }

    /// Builds the `Query.rules` JSON object and optional `Query.search` text for the active inline criteria.
    /// Compatible with `grainy_catalog::query::matches` and `dialogs::filter::FilterDialog`.
    pub fn build_query_parts(&self) -> (String, Value) {
        if !self.enabled {
            return (String::new(), json!({}));
        }
        let mut map = Map::new();
        let mut all_groups: Vec<Value> = Vec::new();
        let mut search = String::new();

        // Text filter
        let trimmed = self.text_query.trim();
        if !trimmed.is_empty() {
            match self.text_field.rule_key() {
                None => search = trimmed.to_owned(),
                Some(key) => {
                    map.insert(key.to_owned(), Value::String(trimmed.to_owned()));
                }
            }
        }

        // Flag filter
        if self.flags.len() == 1 {
            if let Some(&f) = self.flags.iter().next() {
                map.insert("flag".into(), json!(f));
            }
        } else if self.flags.len() > 1 {
            let any: Vec<Value> = self.flags.iter().map(|&f| json!({ "flag": f })).collect();
            all_groups.push(json!({ "any": any }));
        }

        // Rating filter
        if let Some(stars) = self.rating {
            let key = match self.rating_op {
                RatingOp::AtLeast => "rating_min",
                RatingOp::AtMost => "rating_max",
                RatingOp::Equal => "rating",
            };
            map.insert(key.into(), json!(stars));
        }

        // Colour label filter
        if self.labels.len() == 1 {
            if let Some(label) = self.labels.iter().next() {
                map.insert("label".into(), Value::String(label.clone()));
            }
        } else if self.labels.len() > 1 {
            let any: Vec<Value> = self.labels.iter().map(|l| json!({ "label": l })).collect();
            all_groups.push(json!({ "any": any }));
        }

        // Orientation, virtual, missing
        if !self.orientation.is_empty() {
            map.insert("orientation".into(), Value::String(self.orientation.clone()));
        }
        if self.virtual_only {
            map.insert("virtual".into(), Value::Bool(true));
        }
        if self.missing_only {
            map.insert("missing".into(), Value::Bool(true));
        }

        // Metadata filters (Camera / Lens merge cleanly if Text also targeted the same field)
        if !self.date.is_empty() {
            if let Some((from, to)) = date_bounds(&self.date) {
                map.insert("date_from".into(), Value::String(from));
                map.insert("date_to".into(), Value::String(to));
            }
        }
        if !self.camera.is_empty() {
            if map.contains_key("camera") {
                all_groups.push(json!({ "camera": self.camera }));
            } else {
                map.insert("camera".into(), Value::String(self.camera.clone()));
            }
        }
        if !self.lens.is_empty() {
            if map.contains_key("lens") {
                all_groups.push(json!({ "lens": self.lens }));
            } else {
                map.insert("lens".into(), Value::String(self.lens.clone()));
            }
        }
        if !self.extension.is_empty() {
            map.insert("extension".into(), Value::String(self.extension.to_lowercase()));
        }
        match self.iso {
            IsoRange::Any => {}
            IsoRange::Low => {
                map.insert("iso_max".into(), json!(400));
            }
            IsoRange::Mid => {
                map.insert("iso_min".into(), json!(401));
                map.insert("iso_max".into(), json!(1600));
            }
            IsoRange::High => {
                map.insert("iso_min".into(), json!(1600));
            }
        }

        if !all_groups.is_empty() {
            map.insert("all".into(), Value::Array(all_groups));
        }
        (search, Value::Object(map))
    }
}

/// Converts a `"YYYY"` or `"YYYY-MM"` facet key into inclusive `(date_from, date_to)` strings.
fn date_bounds(token: &str) -> Option<(String, String)> {
    if token.len() == 4 && token.chars().all(|c| c.is_ascii_digit()) {
        return Some((format!("{token}-01-01"), format!("{token}-12-31")));
    }
    if token.len() == 7 && token.as_bytes().get(4) == Some(&b'-') {
        return Some((format!("{token}-01"), format!("{token}-31")));
    }
    None
}

/// Applies the current `FilterBarState` to `cx.doc`'s `Query` (and syncs `cx.search`).
pub fn apply(cx: &mut AppContext) {
    let (search, rules) = {
        let state = cx.state::<FilterBarState>();
        let (search, rules) = state.build_query_parts();
        state.applied_search = search.clone();
        state.applied_rules = rules.clone();
        (search, rules)
    };
    cx.search = search.clone();
    cx.change_query(|q| {
        q.search = search;
        q.rules = rules;
    });
}

/// Clears all filter bar criteria and resets `Query.rules` and `Query.search`.
pub fn clear(cx: &mut AppContext) {
    cx.state::<FilterBarState>().clear_criteria();
    apply(cx);
}

/// `Ctrl+L` (`view.filter_bar`): toggles active filters off/on, or expands/collapses the Attribute bar.
fn toggle_filter_bar(cx: &mut AppContext, _: &Invocation) {
    cx.set_mode(Mode::Library);
    let state = cx.state::<FilterBarState>();
    if state.has_criteria() {
        state.enabled = !state.enabled;
        let enabled = state.enabled;
        apply(cx);
        cx.status = tr(if enabled { "필터 켜짐" } else { "필터 일시 꺼짐" });
    } else {
        state.tab = if state.tab == Tab::None { Tab::Attribute } else { Tab::None };
    }
}

/// `Ctrl+F` (`view.focus_search`): switches to Library, opens the Text filter tab, and focuses its input.
fn focus_search(cx: &mut AppContext, _: &Invocation) {
    cx.set_mode(Mode::Library);
    cx.bars = true;
    let state = cx.state::<FilterBarState>();
    state.tab = Tab::Text;
    state.enabled = true;
    state.focus_text = true;
}

/// Reads metadata facets from a SQLite catalog on a worker thread.
pub fn scan_catalog_facets(folder: &std::path::Path) -> Result<Facets, String> {
    let catalog = Catalog::open_reader(folder).map_err(|e| e.to_string())?;
    let mut stmt =
        catalog.connection().prepare("SELECT path, metadata, extras FROM photos").map_err(|e| e.to_string())?;
    let mut dates: BTreeMap<String, usize> = BTreeMap::new();
    let mut cameras: BTreeMap<String, usize> = BTreeMap::new();
    let mut lenses: BTreeMap<String, usize> = BTreeMap::new();
    let mut extensions: BTreeMap<String, usize> = BTreeMap::new();

    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .map_err(|e| e.to_string())?;

    for row in rows {
        let (path, metadata, extras) = row.map_err(|e| e.to_string())?;
        if let Some(ext) = std::path::Path::new(&path).extension().and_then(|e| e.to_str()) {
            let ext = ext.trim().to_ascii_uppercase();
            if !ext.is_empty() {
                *extensions.entry(ext).or_insert(0) += 1;
            }
        }
        let mut camera = String::new();
        let mut lens = String::new();
        let mut date = String::new();
        for raw in [&metadata, &extras] {
            if raw.is_empty() || raw == "{}" {
                continue;
            }
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
                if let Some(v) = map.get("camera").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    camera = v.to_owned();
                }
                if let Some(v) = map.get("lens").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    lens = v.to_owned();
                }
                if let Some(v) = map
                    .get("DateTimeOriginal")
                    .or_else(|| map.get("date"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| s.len() >= 7)
                {
                    let norm = v.replacen(':', "-", 2);
                    if norm.len() >= 7 {
                        date = norm[..7].to_owned();
                    }
                }
            }
        }
        if !date.is_empty() {
            *dates.entry(date).or_insert(0) += 1;
        }
        if !camera.is_empty() {
            *cameras.entry(camera).or_insert(0) += 1;
        }
        if !lens.is_empty() {
            *lenses.entry(lens).or_insert(0) += 1;
        }
    }

    let mut date_list: Vec<(String, usize)> = dates.into_iter().collect();
    date_list.sort_by(|a, b| b.0.cmp(&a.0)); // newest month first
    let mut camera_list: Vec<(String, usize)> = cameras.into_iter().collect();
    camera_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut lens_list: Vec<(String, usize)> = lenses.into_iter().collect();
    lens_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut ext_list: Vec<(String, usize)> = extensions.into_iter().collect();
    ext_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(Facets { dates: date_list, cameras: camera_list, lenses: lens_list, extensions: ext_list })
}

fn ensure_facets(cx: &mut AppContext) {
    let key = (cx.document_generation, cx.doc.total());
    let need = {
        let state = cx.state::<FilterBarState>();
        state.facets_key != Some(key) && !state.facets_loading
    };
    if !need {
        return;
    }
    if let Some(folder) = cx.doc.metadata_catalog().map(|c| c.directory().to_path_buf()) {
        cx.state::<FilterBarState>().facets_loading = true;
        spawn_facets(cx, folder, key);
    } else {
        // Session mode: gather extensions from in-memory entries.
        let mut extensions: BTreeMap<String, usize> = BTreeMap::new();
        for photo in cx.doc.photos() {
            if let Some(ext) = photo.path.extension().and_then(|e| e.to_str()) {
                let ext = ext.trim().to_ascii_uppercase();
                if !ext.is_empty() {
                    *extensions.entry(ext).or_insert(0) += 1;
                }
            }
        }
        let mut ext_list: Vec<(String, usize)> = extensions.into_iter().collect();
        ext_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let state = cx.state::<FilterBarState>();
        state.facets = Facets { extensions: ext_list, ..Facets::default() };
        state.facets_key = Some(key);
    }
}

fn spawn_facets(cx: &mut AppContext, folder: PathBuf, key: (u64, usize)) {
    cx.spawn_document_job(
        "filter_facets",
        "",
        move |_| scan_catalog_facets(&folder),
        move |cx: &mut AppContext, result| {
            let state = cx.state::<FilterBarState>();
            state.facets_loading = false;
            if let Ok(facets) = result {
                state.facets = facets;
                state.facets_key = Some(key);
            }
        },
    );
}

/// Syncs with external resets (e.g. `보기·필터 → 필터·컬렉션 해제` or typing in `library_toolbar`).
fn sync_external(cx: &mut AppContext) {
    let query = cx.doc.query();
    let state = cx.state::<FilterBarState>();
    let had_rules = state.applied_rules.as_object().is_some_and(|m| !m.is_empty());
    let now_empty = query.rules.as_object().is_none_or(Map::is_empty);
    if had_rules && now_empty && state.enabled {
        state.clear_criteria();
        state.applied_rules = json!({});
        state.applied_search = query.search.clone();
    } else if state.text_field == TextField::Any && query.search != state.applied_search && state.enabled {
        state.text_query = query.search.clone();
        state.applied_search = query.search;
    }
}

/// Draws the inline Filter Bar panel above the Library grid (single registration call in `view.rs`).
pub fn show(ui: &mut Ui, cx: &mut AppContext) {
    sync_external(cx);
    if cx.state::<FilterBarState>().tab == Tab::Metadata {
        ensure_facets(cx);
    }
    Panel::top("library_filter_bar")
        .frame(Frame::new().fill(t::PANEL_BODY).stroke(Stroke::new(1.0, t::PANEL_HEADER_LINE)).inner_margin(Margin {
            left: 15,
            right: 15,
            top: 3,
            bottom: 4,
        }))
        .show_separator_line(false)
        .resizable(false)
        .show(ui, |ui| draw_bar(ui, cx));
}

fn tab_button(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let font = if selected { t::bold(11.0) } else { t::font(11.0) };
    let color = if selected { t::CHECKED_TEXT } else { t::TEXT };
    let galley = widgets::galley(ui, label, font, color);
    let size = Vec2::new((galley.size().x + 16.0).max(46.0), 21.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if selected {
        t::CHECKED
    } else if response.hovered() {
        t::BUTTON_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let border = if selected {
        Some(t::CHECKED_BORDER)
    } else if response.hovered() {
        Some(t::BUTTON_BORDER)
    } else {
        None
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(3),
        fill,
        border.map_or(Stroke::NONE, |c| Stroke::new(1.0, c)),
        StrokeKind::Inside,
    );
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, label));
    response
}

fn chip_button(ui: &mut Ui, label: &str, active: bool, accessible: &str) -> egui::Response {
    let color = if active { t::LIT } else { t::TEXT };
    let galley = widgets::galley(ui, label, if active { t::bold(11.0) } else { t::font(11.0) }, color);
    let size = Vec2::new((galley.size().x + 12.0).max(24.0), 21.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if active {
        t::CHECKED
    } else if response.hovered() {
        t::BUTTON_HOVER
    } else {
        t::BUTTON
    };
    let border = if active {
        t::CHECKED_BORDER
    } else if response.hovered() {
        t::BUTTON_HOVER_BORDER
    } else {
        t::BUTTON_BORDER
    };
    ui.painter().rect(rect, CornerRadius::same(3), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, active, accessible));
    response
}

fn swatch_button(ui: &mut Ui, color: Color32, active: bool, accessible: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(20.0, 21.0), Sense::click());
    let bg = if active {
        t::CHECKED
    } else if response.hovered() {
        t::BUTTON_HOVER
    } else {
        t::BUTTON
    };
    let border = if active { t::LIT } else { t::BUTTON_BORDER };
    ui.painter().rect(rect, CornerRadius::same(3), bg, Stroke::new(1.0, border), StrokeKind::Inside);
    let dot = Rect::from_center_size(rect.center(), Vec2::splat(10.0));
    ui.painter().rect_filled(dot, CornerRadius::same(3), color);
    if active {
        ui.painter().rect_stroke(dot.expand(2.0), 2, Stroke::new(1.0, t::LIT), StrokeKind::Inside);
    } else {
        ui.painter().rect_stroke(
            dot,
            CornerRadius::same(3),
            Stroke::new(1.0, Color32::from_black_alpha(120)),
            StrokeKind::Inside,
        );
    }
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, active, accessible));
    response
}

fn draw_bar(ui: &mut Ui, cx: &mut AppContext) {
    let mut state = cx.state::<FilterBarState>().clone();
    let mut changed = false;
    let mut open_advanced = false;
    let mut clear_all = false;
    let query = cx.doc.query();
    let has_rules = query.rules.as_object().is_some_and(|m| !m.is_empty());
    let advanced_active = has_rules && query.rules != state.applied_rules;
    let any_active = state.has_criteria() || !query.search.is_empty() || query.mode != "all" || has_rules;

    // Row 1: Lightroom-style Filter Bar header (Text | Attribute | Metadata | None + controls)
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        widgets::label(ui, &tr("필터"), t::SECTION, 11.0);
        ui.add_space(4.0);
        for (tab, label) in
            [(Tab::Text, "텍스트"), (Tab::Attribute, "속성"), (Tab::Metadata, "메타데이터"), (Tab::None, "없음")]
        {
            let selected = state.tab == tab;
            if tab_button(ui, &tr(label), selected).clicked() {
                if tab == Tab::None {
                    state.tab = Tab::None;
                    if state.has_criteria() {
                        clear_all = true;
                    }
                } else if state.tab == tab {
                    state.tab = Tab::None;
                } else {
                    state.tab = tab;
                    state.enabled = true;
                    if tab == Tab::Text {
                        state.focus_text = true;
                    }
                }
            }
        }

        if state.has_criteria() {
            ui.add_space(6.0);
            let toggle_label = tr(if state.enabled { "필터 켜짐" } else { "필터 일시 꺼짐" });
            if chip_button(ui, &toggle_label, state.enabled, &toggle_label)
                .on_hover_text(tr("필터 바 켜기·끄기"))
                .clicked()
            {
                state.enabled = !state.enabled;
                changed = true;
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let adv_label = tr("상세…");
            if chip_button(ui, &adv_label, advanced_active, &tr("상세 필터")).clicked() {
                open_advanced = true;
            }
            if any_active {
                let clear_label = tr("초기화");
                if chip_button(ui, &clear_label, false, &clear_label).clicked() {
                    clear_all = true;
                }
            }
        });
    });

    // Row 2: Active tab controls
    match state.tab {
        Tab::None => {}
        Tab::Text => {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let fields: Vec<String> = TextField::ALL.iter().map(|f| tr(f.label())).collect();
                let current = TextField::ALL.iter().position(|f| *f == state.text_field).unwrap_or(0);
                if let Some(next) =
                    crate::panels::controls::choice(ui, "filter_bar_text_field", "", &fields, current, 155.0)
                {
                    state.text_field = TextField::ALL[next];
                    state.enabled = true;
                    changed = true;
                }
                let edit = ui
                    .allocate_ui(Vec2::new(260.0, 24.0), |ui| {
                        let frame = Frame::new()
                            .fill(t::INPUT_BG)
                            .stroke(Stroke::new(1.0, t::INPUT_BORDER))
                            .inner_margin(Margin::symmetric(6, 3));
                        egui::TextEdit::singleline(&mut state.text_query)
                            .id_salt("filter_bar_text_input")
                            .hint_text(egui::RichText::new(tr("검색어 입력…")).color(t::MUTED))
                            .frame(frame)
                            .desired_width(f32::INFINITY)
                            .text_color(t::TEXT)
                            .show(ui)
                            .response
                            .response
                    })
                    .inner;
                if state.focus_text {
                    edit.request_focus();
                    state.focus_text = false;
                }
                if edit.changed() {
                    state.enabled = true;
                    changed = true;
                }
                if !state.text_query.is_empty() && chip_button(ui, "×", false, &tr("초기화")).clicked() {
                    state.text_query.clear();
                    changed = true;
                }
            });
        }
        Tab::Attribute => {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                // Flags: Picked / Unflagged / Rejected
                widgets::label(ui, &tr("표시:"), t::MUTED, 11.0);
                for (flag_val, glyph, name) in
                    [(1i64, "✓", "선택 표시"), (0i64, "○", "미지정"), (-1i64, "×", "제외 표시")]
                {
                    let active = state.enabled && state.flags.contains(&flag_val);
                    let tip = tr(name);
                    if chip_button(ui, glyph, active, &tip).on_hover_text(tip).clicked() {
                        if !state.flags.remove(&flag_val) {
                            state.flags.insert(flag_val);
                        }
                        state.enabled = true;
                        changed = true;
                    }
                }

                ui.add_space(8.0);
                // Rating comparator + 5 stars
                widgets::label(ui, &tr("별점:"), t::MUTED, 11.0);
                let op_tip = tr("별점 조건: 이상 / 이하 / 같음");
                if chip_button(ui, state.rating_op.symbol(), state.enabled && state.rating.is_some(), &op_tip)
                    .on_hover_text(op_tip)
                    .clicked()
                {
                    state.rating_op = state.rating_op.next();
                    if state.rating.is_some() {
                        state.enabled = true;
                        changed = true;
                    }
                }
                for star in 1..=5i64 {
                    let filled = state.rating.is_some_and(|r| star <= r);
                    let glyph = if filled { "★" } else { "☆" };
                    let label = tr_with("별점 {0}개", &[&star.to_string()]);
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(18.0, 21.0), Sense::click());
                    let color = if filled && state.enabled {
                        t::LIT
                    } else if response.hovered() {
                        t::TEXT
                    } else {
                        t::MUTED
                    };
                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, t::font(13.0), color);
                    response.widget_info(|| WidgetInfo::selected(Role::Button, true, filled, &label));
                    if response.on_hover_text(label).clicked() {
                        state.rating = if state.rating == Some(star) { None } else { Some(star) };
                        state.enabled = true;
                        changed = true;
                    }
                }

                ui.add_space(8.0);
                // Colour labels
                widgets::label(ui, &tr("라벨:"), t::MUTED, 11.0);
                for (name, color) in LABEL_SWATCHES {
                    let active = state.enabled && state.labels.contains(name);
                    let tip = tr(name);
                    if swatch_button(ui, color, active, &tip).on_hover_text(tip).clicked() {
                        if !state.labels.remove(name) {
                            state.labels.insert(name.to_owned());
                        }
                        state.enabled = true;
                        changed = true;
                    }
                }

                ui.add_space(8.0);
                // Orientation + Virtual / Missing toggles
                widgets::label(ui, &tr("방향:"), t::MUTED, 11.0);
                let orient_names: Vec<String> = ORIENTATIONS.iter().map(|(l, _)| tr(l)).collect();
                let orient_idx = ORIENTATIONS.iter().position(|(_, v)| *v == state.orientation).unwrap_or(0);
                if let Some(next) =
                    crate::panels::controls::choice(ui, "filter_bar_orientation", "", &orient_names, orient_idx, 82.0)
                {
                    state.orientation = ORIENTATIONS[next].1.to_owned();
                    state.enabled = true;
                    changed = true;
                }
                let virt_label = tr("가상 사본");
                if chip_button(ui, &virt_label, state.enabled && state.virtual_only, &virt_label).clicked() {
                    state.virtual_only = !state.virtual_only;
                    state.enabled = true;
                    changed = true;
                }
                let miss_label = tr("누락");
                if chip_button(ui, &miss_label, state.enabled && state.missing_only, &miss_label).clicked() {
                    state.missing_only = !state.missing_only;
                    state.enabled = true;
                    changed = true;
                }
            });
        }
        Tab::Metadata => {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                // Date (YYYY-MM)
                if let Some(next) =
                    facet_picker(ui, "filter_bar_date", "날짜", "모든 날짜", &state.facets.dates, &state.date, 130.0)
                {
                    state.date = next;
                    state.enabled = true;
                    changed = true;
                }
                // Camera
                if let Some(next) = facet_picker(
                    ui,
                    "filter_bar_camera",
                    "카메라",
                    "모든 카메라",
                    &state.facets.cameras,
                    &state.camera,
                    165.0,
                ) {
                    state.camera = next;
                    state.enabled = true;
                    changed = true;
                }
                // Lens
                if let Some(next) =
                    facet_picker(ui, "filter_bar_lens", "렌즈", "모든 렌즈", &state.facets.lenses, &state.lens, 165.0)
                {
                    state.lens = next;
                    state.enabled = true;
                    changed = true;
                }
                // File Type (extension)
                if let Some(next) = facet_picker(
                    ui,
                    "filter_bar_ext",
                    "형식",
                    "모든 형식",
                    &state.facets.extensions,
                    &state.extension,
                    110.0,
                ) {
                    state.extension = next;
                    state.enabled = true;
                    changed = true;
                }
                // ISO range
                let iso_names: Vec<String> = IsoRange::ALL.iter().map(|r| r.label()).collect();
                let iso_idx = IsoRange::ALL.iter().position(|r| *r == state.iso).unwrap_or(0);
                if let Some(next) =
                    crate::panels::controls::choice(ui, "filter_bar_iso", "", &iso_names, iso_idx, 110.0)
                {
                    state.iso = IsoRange::ALL[next];
                    state.enabled = true;
                    changed = true;
                }
            });
        }
    }

    *cx.state::<FilterBarState>() = state;

    if clear_all {
        clear(cx);
        if query.mode != "all" {
            cx.change_query(|q| q.mode = "all".into());
        }
    } else if changed {
        apply(cx);
    }
    if open_advanced {
        cx.run("collections.filter");
    }
}

fn facet_picker(
    ui: &mut Ui,
    id: &str,
    accessible: &str,
    all_label: &str,
    items: &[(String, usize)],
    current: &str,
    width: f32,
) -> Option<String> {
    let mut names = Vec::with_capacity(items.len() + 1);
    names.push(tr(all_label));
    for (value, count) in items {
        names.push(format!("{value} ({count})"));
    }
    let index = if current.is_empty() { 0 } else { items.iter().position(|(v, _)| v == current).map_or(0, |i| i + 1) };
    let chosen = crate::panels::controls::choice(ui, id, &tr(accessible), &names, index, width)?;
    if chosen == 0 {
        Some(String::new())
    } else {
        items.get(chosen - 1).map(|(v, _)| v.clone())
    }
}
