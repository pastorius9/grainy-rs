//! 분류: flags, ratings, colour labels, virtual copies and Lightroom-style Auto-Advance of the selected photos
//! (luma/app.py `set_rating`, `set_flag`; luma/manager.py `set_label`, `toggle_label`, `virtual_copy`).

use std::path::PathBuf;

use grainy_platform::json::Value as Pref;
use serde_json::{json, Value};

use super::{always, has_photos, Command, Invocation};
use crate::context::AppContext;
use crate::document::LabelField;
use crate::text::{tr, tr_with};

/// Preference key for the Auto-Advance toggle in `settings.json`.
pub const AUTO_ADVANCE_KEY: &str = "auto_advance";

pub const COMMANDS: &[Command] = &[
    Command { id: "cull.pick", label: "선택 표시", enabled: has_photos, run: pick },
    Command { id: "cull.reject", label: "제외 표시", enabled: has_photos, run: reject },
    Command { id: "cull.unflag", label: "표시 해제", enabled: has_photos, run: unflag },
    Command { id: "cull.rating", label: "별점", enabled: has_photos, run: rating },
    Command { id: "cull.color_label", label: "색 라벨", enabled: has_photos, run: color_label },
    Command { id: "cull.virtual_copy", label: "가상 사본 만들기", enabled: has_photos, run: virtual_copy },
    Command {
        id: "cull.auto_advance", label: "자동 이동 (Auto-Advance)", enabled: always, run: toggle_auto_advance
    },
];

/// Feature state for Lightroom-style Auto-Advance after rating, flagging or colour labelling.
#[derive(Default)]
pub struct AutoAdvance {
    /// Menu toggle state (persisted in `settings.json` when a data folder is configured; defaults to `false`).
    pub enabled: bool,
    /// Optional Caps Lock override for deterministic tests without reading the host keyboard.
    pub caps_override: Option<bool>,
    synced_folder: Option<PathBuf>,
}

/// Returns whether the Auto-Advance menu toggle is currently enabled (lazy-loading from `settings.json`).
pub fn auto_advance_enabled(cx: &mut AppContext) -> bool {
    let folder = cx.data_folder().map(PathBuf::from);
    if cx.state::<AutoAdvance>().synced_folder != folder {
        let stored = crate::commands::settings::preferences(cx)
            .is_some_and(|p| matches!(p.values.get(AUTO_ADVANCE_KEY), Some(Pref::Bool(true))));
        let state = cx.state::<AutoAdvance>();
        state.enabled = stored;
        state.synced_folder = folder;
    }
    cx.state::<AutoAdvance>().enabled
}

/// Sets the Auto-Advance menu toggle and persists it to `settings.json` when available.
pub fn set_auto_advance(cx: &mut AppContext, on: bool) {
    let folder = cx.data_folder().map(PathBuf::from);
    let state = cx.state::<AutoAdvance>();
    state.enabled = on;
    state.synced_folder = folder;
    if let Some(mut prefs) = crate::commands::settings::preferences(cx) {
        if let Err(error) = prefs.save(AUTO_ADVANCE_KEY, Pref::Bool(on)) {
            log::warn!("auto_advance not saved: {error}");
        }
    }
}

/// Overrides the Caps Lock probe for tests (`None` restores the real OS check).
pub fn set_caps_lock_override(cx: &mut AppContext, value: Option<bool>) {
    cx.state::<AutoAdvance>().caps_override = value;
}

/// Check state for menu items in this module (`cull.auto_advance`).
pub fn checked(cx: &mut AppContext, id: &str) -> Option<bool> {
    (id == "cull.auto_advance").then(|| auto_advance_enabled(cx))
}

fn toggle_auto_advance(cx: &mut AppContext, _: &Invocation) {
    let next = !auto_advance_enabled(cx);
    set_auto_advance(cx, next);
    cx.status = tr(if next {
        "자동 이동 켜짐 · 별점·표시·라벨 지정 후 다음 사진으로 이동합니다."
    } else {
        "자동 이동 꺼짐"
    });
}

fn strip_shift(key: &str) -> (&str, bool) {
    match key.strip_prefix("Shift+") {
        Some(rest) => (rest, true),
        None => (key, false),
    }
}

fn should_advance(cx: &mut AppContext, invocation: &Invocation) -> bool {
    let shift = invocation.key.is_some_and(|k| strip_shift(k).1);
    let menu_on = auto_advance_enabled(cx);
    let caps = cx
        .state::<AutoAdvance>()
        .caps_override
        .unwrap_or_else(|| invocation.key.is_some() && crate::caps_lock::is_on());
    menu_on || shift || caps
}

fn maybe_advance(cx: &mut AppContext, invocation: &Invocation) {
    if !should_advance(cx, invocation) || cx.doc.multiple_selected() {
        return;
    }
    if let Some(current) = cx.doc.current_index() {
        if current + 1 < cx.doc.len() {
            cx.select_photo(current + 1);
        }
    }
}

fn set(cx: &mut AppContext, field: LabelField, value: Value) -> bool {
    if let Err(message) = cx.doc.set_label_field(field, value) {
        cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
        return false;
    }
    true
}

fn pick(cx: &mut AppContext, invocation: &Invocation) {
    if set(cx, LabelField::Flag, json!(1)) {
        maybe_advance(cx, invocation);
    }
}

fn reject(cx: &mut AppContext, invocation: &Invocation) {
    if set(cx, LabelField::Flag, json!(-1)) {
        maybe_advance(cx, invocation);
    }
}

fn unflag(cx: &mut AppContext, invocation: &Invocation) {
    if set(cx, LabelField::Flag, json!(0)) {
        maybe_advance(cx, invocation);
    }
}

/// The keys 0–5 (or Shift+0–5 for Auto-Advance), or a menu's value.
fn rating(cx: &mut AppContext, invocation: &Invocation) {
    let stars = invocation
        .value
        .as_ref()
        .and_then(Value::as_i64)
        .or_else(|| invocation.key.and_then(|k| strip_shift(k).0.parse::<i64>().ok()))
        .unwrap_or(0)
        .clamp(0, 5);
    if set(cx, LabelField::Rating, json!(stars)) {
        maybe_advance(cx, invocation);
    }
}

/// The keys 6–9 (or Shift+6–9 for Auto-Advance) (`toggle_label`: the label on the selected photos, or none when
/// they all have it already), or a menu's value (`set_label`, "" clears).
fn color_label(cx: &mut AppContext, invocation: &Invocation) {
    if let Some(value) = invocation.value.as_ref().and_then(Value::as_str) {
        if set(cx, LabelField::Label, json!(value)) {
            maybe_advance(cx, invocation);
        }
        return;
    }
    let Some(raw_key) = invocation.key else { return };
    let (key, _) = strip_shift(raw_key);
    let Some((_, label)) = grainy_i18n::shortcuts::LABELS.iter().find(|(k, _)| *k == key) else { return };
    let selected = cx.doc.selected_indices();
    let all = !selected.is_empty() && selected.iter().all(|i| cx.doc.photos()[*i].label == *label);
    if set(cx, LabelField::Label, json!(if all { "" } else { *label })) {
        maybe_advance(cx, invocation);
    }
}

/// Port of `manager.virtual_copy`.
fn virtual_copy(cx: &mut AppContext, _: &Invocation) {
    if let Err(message) = cx.doc.virtual_copies() {
        cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
    }
}
