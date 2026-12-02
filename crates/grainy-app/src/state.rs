//! The edit state of the open photo: its settings, the last committed settings and the undo/redo stacks.
//! Port of `set_setting`, `commit`, `undo`, `redo`, `apply_restored` and `DevelopPanels.switch_panel` of
//! luma/app.py and luma/develop_panels.py.
//!
//! The state itself never writes anything. Every commit and every undo/redo is also recorded in a journal
//! ([`Change`]); the document that owns the state ([`crate::document`]) drains the journal and stores the changes
//! (the catalogue writes `Catalog.edit` for a commit and `Catalog.set_settings` for an undo or redo, then the
//! `undo:{id}` preference), so code that edits never has to know where the photo lives.

mod slider;
pub use slider::{SliderPart, SliderReset};

use std::sync::{Arc, OnceLock};

use grainy_core::{normalized, Settings};
use grainy_i18n::tr_with;
use serde_json::{Map, Value};

use crate::panels;

/// How many undo and redo steps are stored with a photo (`save_undo` keeps the last 80 of each stack; in memory
/// the oracle keeps them all, and so does [`EditState`]).
pub const UNDO_LIMIT: usize = 80;

/// Python's `==` on JSON values: numbers compare by value (`0 == 0.0`), booleans equal 0 and 1.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    py_eq_depth(a, b, 0, false)
}

/// Equality for lights and summaries. History and serialization retain exact values.
pub(crate) fn display_eq(a: &Value, b: &Value) -> bool {
    py_eq_depth(a, b, 0, true)
}

pub(crate) fn same_number(x: f64, y: f64) -> bool {
    (x - y).abs() <= 8.0 * f64::EPSILON * x.abs().max(y.abs()).max(1.0)
}

fn py_eq_depth(a: &Value, b: &Value, depth: usize, display: bool) -> bool {
    const MAX_EQ_DEPTH: usize = 128;
    if depth >= MAX_EQ_DEPTH {
        return false;
    }
    fn number(v: &Value) -> Option<f64> {
        match v {
            Value::Number(n) => n.as_f64(),
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq_depth(p, q, depth + 1, display))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq_depth(v, w, depth + 1, display)))
        }
        _ => match (number(a), number(b)) {
            (Some(x), Some(y)) if display => same_number(x, y),
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// `dict == dict` for settings.
pub fn settings_eq(a: &Settings, b: &Settings) -> bool {
    a.0.len() == b.0.len() && a.0.iter().all(|(key, value)| b.0.get(key).is_some_and(|other| py_eq(value, other)))
}

/// Port of `panel_keys.changed_keys`: the keys whose values differ between two settings.
pub fn changed_keys(before: &Settings, after: &Settings) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for (key, value) in after.0.iter() {
        if !py_eq(before.value(key), value) {
            keys.push(key.clone());
        }
    }
    for key in before.0.keys() {
        if !after.0.contains_key(key) && !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    keys
}

/// What happened to the settings, for the document to store.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// `commit(label)`: the settings were committed as one undo step (the catalogue's `edit` with a history row).
    Committed { label: String, settings: Settings },
    /// `undo` / `redo` (`apply_restored`): the settings were replaced without a history row (`set_settings`).
    Restored { settings: Settings },
}

/// Auto Sync scope captured when a waiting open-photo reset is requested.
#[derive(Debug, Clone, PartialEq)]
pub struct DeferredSync {
    /// Other photos selected at request time that have remained continuously selected.
    pub targets: std::collections::BTreeSet<u64>,
    /// Copy keys selected at request time.
    pub copy_keys: std::collections::BTreeSet<String>,
    /// `SyncState::auto_epoch` at request time (must match with `auto == true` when finishing).
    pub auto_epoch: u64,
}

/// How Auto Sync scopes a [`Commit`].
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SyncScope {
    /// Normal live commit (uses current Auto Sync state and selection).
    #[default]
    Live,
    /// Deferred open-photo reset commit: syncs only within the surviving request-time snapshot
    /// (`None` means Auto Sync was off or broken, so no other photo may be synced).
    Deferred(Option<DeferredSync>),
}

/// One commit as `LibraryManager.after_commit(previous)` sees it: the settings before and after.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub label: String,
    pub(crate) whole_reset: bool,
    pub(crate) slider_reset: Option<SliderReset>,
    pub(crate) sync_scope: SyncScope,
    /// `last_saved` before the commit.
    pub previous: Settings,
    pub settings: Settings,
}

/// The settings of the photo being edited, with undo and redo.
#[derive(Debug, Clone)]
pub struct EditState {
    settings: Settings,
    last_saved: Settings,
    undo: Vec<Settings>,
    redo: Vec<Settings>,
    history: Vec<String>,
    version: u64,
    /// Counts real setting/undo/redo mutations (excludes origin/exposure resolution).
    mutations: u64,
    origin: Option<Arc<Settings>>,
    pub(crate) pending_exposure: Option<crate::document::catalog::origin::DngExposure>,
    changed: OnceLock<Map<String, Value>>,
    journal: Vec<Change>,
    commits: Vec<Commit>,
}

/// Local tools always clear on a full reset, including when a copy-import preset supplied them.
pub(crate) fn full_reset_settings(mut base: Settings) -> Settings {
    for key in ["masks", "retouch"] {
        base.set(key, Value::Array(Vec::new()));
    }
    base
}

fn panel_controls_match(panel: &str, before: &Settings, after: &Settings) -> bool {
    panels::keys(panel)
        .iter()
        .filter(|k| Some(k.as_str()) != panels::switch_key(panel))
        .all(|k| display_eq(before.value(k), after.value(k)))
}

impl Default for EditState {
    fn default() -> Self {
        Self::new(normalized(&Map::new()))
    }
}

impl EditState {
    /// A photo opened with these settings (already normalized).
    pub fn new(settings: Settings) -> Self {
        Self::with_stacks(settings, Vec::new(), Vec::new())
    }

    /// A photo opened with its stored undo and redo stacks (`activate`: `undo:{id}`, each entry normalized).
    pub fn with_stacks(settings: Settings, undo: Vec<Settings>, redo: Vec<Settings>) -> Self {
        Self {
            last_saved: settings.clone(),
            settings,
            undo: undo.iter().map(|s| normalized(&s.0)).collect(),
            redo: redo.iter().map(|s| normalized(&s.0)).collect(),
            history: Vec::new(),
            version: 0,
            mutations: 0,
            origin: None,
            pending_exposure: None,
            changed: OnceLock::new(),
            journal: Vec::new(),
            commits: Vec::new(),
        }
    }

    /// The current settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The last committed settings (`last_saved`).
    pub fn last_saved(&self) -> &Settings {
        &self.last_saved
    }

    /// Changes with every edit: the renderer runs when it changes.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Counts real edits, undos, redos, resets and replacements (excludes background origin resolution).
    pub(crate) fn mutations(&self) -> u64 {
        self.mutations
    }

    /// Port of `set_setting`: sets a value without committing, switches on the panel that owns it, and moves a
    /// roll-off photo to the current process when Highlights or Shadows move.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.settings.set(key, value);
        if (key == "highlights" || key == "shadows") && self.settings.i64("tone_version") == 2 {
            self.settings.set("tone_version", 3);
        }
        panels::switch_on(&mut self.settings, &[key]);
        self.mutations += 1;
        self.invalidate();
    }

    /// Find the transition that last changed this option. An adjustment can enable its
    /// panel or upgrade the tone process in the same step, including an uncommitted drag.
    fn last_transition(&self, active: impl Fn(&Settings) -> bool) -> Option<(&Settings, &Settings)> {
        let mut after = self.settings();
        for before in std::iter::once(&self.last_saved).chain(self.undo.iter().rev()) {
            if !active(before) {
                return Some((before, after));
            }
            after = before;
        }
        None
    }

    /// Restoring a RAW control must not enable its panel or upgrade an imported tone process.
    pub(crate) fn set_control(&mut self, key: &str, value: impl Into<Value>, reset: bool) {
        if reset && self.origin.is_some() {
            let panel = panels::owner(key).filter(|p| {
                !panels::is_on(self.origin(), p)
                    && panels::is_on(self.settings(), p)
                    && self
                        .last_transition(|s| panels::is_on(s, p))
                        .is_some_and(|(before, after)| !panel_controls_match(p, before, after))
            });
            let tones_match = |a: &Settings, b: &Settings| {
                ["shadows", "highlights"].iter().all(|k| display_eq(a.value(k), b.value(k)))
            };
            let upgraded = matches!(key, "shadows" | "highlights")
                && self.origin().i64("tone_version") == 2
                && self.settings.i64("tone_version") == 3
                && self
                    .last_transition(|s| s.i64("tone_version") == 3)
                    .is_some_and(|(before, after)| before.i64("tone_version") == 2 && !tones_match(before, after));
            let value = value.into();
            let absent_in_origin = !self.origin().0.contains_key(key);
            let matches_origin = if key == "ai_denoise" {
                value.is_null() || value.as_f64().is_some_and(|v| same_number(v, self.origin().f64(key)))
            } else {
                display_eq(&value, self.origin().value(key))
            };
            if absent_in_origin && matches_origin {
                self.settings.0.remove(key);
            } else {
                self.settings.set(key, value);
            }
            if let Some(panel) = panel.filter(|p| panel_controls_match(p, self.settings(), self.origin())) {
                if let Some(switch) = panels::switch_key(panel) {
                    self.settings.set(switch, false);
                } else {
                    self.settings.set("panels_off", panels::panels_off_with(&self.settings, panel, false));
                }
            }
            if upgraded && tones_match(self.settings(), self.origin()) {
                self.settings.set("tone_version", 2);
            }
            self.mutations += 1;
            self.invalidate();
        } else {
            self.set(key, value);
        }
    }

    pub(crate) fn restore_field(&mut self, key: &str) {
        self.set_control(key, self.origin().value(key).clone(), true);
    }

    /// Replaces the live settings without committing and without switching panels (an automatic result that has
    /// already switched its panels on). The caller commits.
    pub fn set_all(&mut self, settings: Settings) {
        self.settings = settings;
        self.mutations += 1;
        self.invalidate();
    }

    /// Whether there are changes since the last commit.
    pub fn dirty(&self) -> bool {
        !settings_eq(&self.settings, &self.last_saved)
    }

    /// Port of `commit(label)`: one undo step for everything changed since the last commit. Returns whether
    /// there was anything to commit.
    pub fn commit(&mut self, label: &str) -> bool {
        if !self.dirty() {
            return false;
        }
        self.undo.push(self.last_saved.clone());
        self.redo.clear();
        self.commits.push(Commit {
            whole_reset: false,
            slider_reset: None,
            sync_scope: SyncScope::Live,
            label: label.to_owned(),
            previous: self.last_saved.clone(),
            settings: self.settings.clone(),
        });
        self.last_saved = self.settings.clone();
        self.history.insert(0, label.to_owned());
        self.journal.push(Change::Committed { label: label.to_owned(), settings: self.settings.clone() });
        true
    }

    /// Port of `undo`.
    /// When uncommitted live changes exist (e.g. mid-drag), undo directly restores `last_saved`
    /// without pushing a bogus commit to `self.commits` (so Auto Sync never broadcasts undone edits).
    pub fn undo(&mut self) -> bool {
        if self.dirty() {
            let previous = self.last_saved.clone();
            self.redo.push(self.settings.clone());
            self.restore(previous);
            return true;
        }
        let Some(previous) = self.undo.pop() else { return false };
        self.redo.push(self.settings.clone());
        self.restore(previous);
        true
    }

    /// Port of `redo`.
    pub fn redo(&mut self) -> bool {
        self.commit("보정 변경");
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(self.settings.clone());
        self.restore(next);
        true
    }

    /// Port of `apply_restored`.
    fn restore(&mut self, settings: Settings) {
        self.settings = normalized(&settings.0);
        self.last_saved = self.settings.clone();
        self.mutations += 1;
        self.invalidate();
        self.journal.push(Change::Restored { settings: self.settings.clone() });
    }

    /// Steps available: (undo, redo).
    pub fn depth(&self) -> (usize, usize) {
        (self.undo.len(), self.redo.len())
    }

    /// The stacks as `save_undo` stores them: the last [`UNDO_LIMIT`] of each.
    pub fn stored_stacks(&self) -> (&[Settings], &[Settings]) {
        let tail = |v: &[Settings]| v.len().saturating_sub(UNDO_LIMIT);
        (&self.undo[tail(&self.undo)..], &self.redo[tail(&self.redo)..])
    }

    /// The labels committed in this session, newest first (the session's History list).
    pub fn history(&self) -> &[String] {
        &self.history
    }

    pub(crate) fn clear_history(&mut self) {
        self.history.clear();
    }

    pub(crate) fn journal(&self) -> &[Change] {
        &self.journal
    }

    /// Takes the changes recorded since the last call (the document stores them).
    pub fn take_journal(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.journal)
    }

    /// Takes the commits made since the last call (Auto Sync reads what each one changed).
    pub fn take_commits(&mut self) -> Vec<Commit> {
        std::mem::take(&mut self.commits)
    }

    /// Whether changes wait to be stored.
    pub fn has_journal(&self) -> bool {
        !self.journal.is_empty()
    }

    /// Port of `DevelopPanels.switch_panel`: the header switch, one undo step labelled "{title} 켜기/끄기"; the
    /// values stay.
    pub fn switch_panel(&mut self, panel: &str, on: bool) {
        if panels::is_on(&self.settings, panel) == on {
            return;
        }
        self.commit("보정 변경");
        match panels::switch_key(panel) {
            Some(key) => self.settings.set(key, on),
            None => {
                let list = panels::panels_off_with(&self.settings, panel, on);
                self.settings.set("panels_off", list);
            }
        }
        self.mutations += 1;
        self.invalidate();
        let title = grainy_i18n::tr(panels::title(panel));
        let label = if on { tr_with!("{0} 켜기", title) } else { tr_with!("{0} 끄기", title) };
        self.commit(&label);
    }

    /// Replaces every value (a paste, a preset, a history entry): one undo step labelled `label`.
    pub fn replace(&mut self, settings: Settings, label: &str) {
        self.commit("보정 변경");
        self.settings = normalized(&settings.0);
        self.mutations += 1;
        self.invalidate();
        self.commit(label);
    }

    /// Port of `reset_edits` without its confirmation: every value back to its default, one undo step (the
    /// oracle commits it with the default label). Returns whether anything changed.
    pub fn reset(&mut self) -> bool {
        let base = self.origin.as_deref().cloned().unwrap_or_else(|| normalized(&Map::new()));
        self.reset_to(base, "보정 변경")
    }

    pub(crate) fn reset_to(&mut self, base: Settings, label: &str) -> bool {
        self.commit("보정 변경");
        let target = full_reset_settings(base);
        if settings_eq(&self.settings, &target) {
            return false;
        }
        self.settings = target;
        self.mutations += 1;
        self.invalidate();
        if self.commit(label) {
            self.commits.last_mut().expect("reset commit").whole_reset = true;
            true
        } else {
            false
        }
    }

    fn invalidate(&mut self) {
        self.version += 1;
        self.changed.take();
    }

    pub(crate) fn set_origin(&mut self, settings: Settings) {
        self.origin = Some(Arc::new(settings));
        self.changed.take();
    }

    pub(crate) fn clear_origin(&mut self) {
        if self.origin.is_some() || self.pending_exposure.is_some() {
            self.origin = None;
            self.pending_exposure = None;
            self.changed.take();
        }
    }

    pub(crate) fn poll_exposure(&mut self) -> bool {
        let Some(probe) = self.pending_exposure.as_mut() else {
            return false;
        };
        if !probe.needs_poll() {
            return false;
        }
        if let Some(value) = probe.exposure() {
            self.pending_exposure = None;
            if let Some(base) = self.origin.as_mut() {
                Arc::make_mut(base).set("exposure", value);
            }
            self.changed.take();
            true
        } else {
            probe.mark_settled();
            false
        }
    }

    pub(crate) fn resolve_linear_raw(&mut self, linear: bool) {
        if let Some(pending) = &self.pending_exposure {
            let value = pending.exposure_for(linear);
            pending.resolve_known(linear);
            self.pending_exposure = None;
            if let Some(base) = self.origin.as_mut() {
                Arc::make_mut(base).set("exposure", value);
            }
            self.changed.take();
        }
    }

    pub fn origin(&self) -> &Settings {
        static DEFAULTS: OnceLock<Settings> = OnceLock::new();
        self.origin.as_deref().unwrap_or_else(|| DEFAULTS.get_or_init(grainy_core::defaults))
    }

    pub(crate) fn mark_last_commit_sync(&mut self, scope: SyncScope) {
        if let Some(last) = self.commits.last_mut() {
            last.sync_scope = scope;
        }
    }

    pub(crate) fn raw_origin(&self) -> Option<&Settings> {
        self.origin.as_deref()
    }

    /// A non-RAW slider keeps its historical double-click target, even where its scale starts elsewhere.
    pub(crate) fn meter_origin(&self, spec: &crate::adjustments::Spec, start: f64) -> crate::widgets::MeterOrigin {
        crate::widgets::MeterOrigin { start, reset: if self.origin.is_some() { start } else { spec.reset_value() } }
    }

    pub(crate) fn scalar_origin(&self, spec: &crate::adjustments::Spec) -> crate::widgets::MeterOrigin {
        self.meter_origin(spec, self.origin().f64(spec.key))
    }

    /// A snapshot of the values changed from the photo's defaults.
    pub fn changed(&self) -> Map<String, Value> {
        self.changed_values().clone()
    }

    /// Borrow the same cached map for painting. An absent optional key has its engine default.
    pub(crate) fn changed_values(&self) -> &Map<String, Value> {
        self.changed.get_or_init(|| {
            let base = self.origin();
            self.settings
                .0
                .keys()
                .chain(base.0.keys().filter(|k| !self.settings.0.contains_key(*k)))
                .filter_map(|key| {
                    if key == "exposure" && self.pending_exposure.is_some() {
                        return None;
                    }
                    let value = self.settings.value(key);
                    let differs = if key == "ai_denoise" {
                        !same_number(self.settings.f64(key), base.f64(key))
                    } else if matches!(key.as_str(), "tone_version" | "detail_version") {
                        // Versions 1..=3 are internal classic-PV3 compatibility tiers inferred for
                        // older saved settings; only switching between PV3 (< 4) and PV4 (>= 4) is
                        // a visible Process Version change.
                        (self.settings.i64(key) >= 4) != (base.i64(key) >= 4)
                    } else {
                        !display_eq(value, base.value(key))
                    };
                    differs.then(|| (key.clone(), value.clone()))
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[test]
    fn raw_reset_keeps_fractional_rule_values_and_clears_local_edits() {
        let mut base = normalized(&Map::new());
        base.set("noise_luma", 4.375);
        base.set("exposure", 1.5);
        let mut edit = EditState::new(base.clone());
        edit.set_origin(base.clone());
        edit.set("noise_luma", 11);
        edit.set("masks", serde_json::json!([{"enabled":true}]));
        edit.set("retouch", serde_json::json!([{"opacity":0.5}]));
        edit.set("ai_denoise", 35);
        edit.commit("Test");
        edit.reset();
        assert!(settings_eq(edit.settings(), &base));
        assert!(edit.changed().is_empty());
        assert!(edit.undo());
        assert_eq!(edit.settings().i64("ai_denoise"), 35);
        assert!(edit.redo());
        assert!(edit.changed().is_empty());
    }

    #[test]
    fn implicit_defaults_roundoff_and_one_real_change() {
        let mut base = grainy_core::defaults();
        base.set("exposure", 0.1 + 0.2);
        let mut edit = EditState::new(base.clone());
        edit.set_origin(base);
        edit.set("exposure", 0.3);
        edit.set("ai_denoise", 0);
        edit.set("dcp_amount", 100.0);
        assert!(edit.changed().is_empty());
        edit.set("exposure", 0.3001);
        assert_eq!(edit.changed().len(), 1);
        edit.set("dcp_amount", 99);
        assert_eq!(edit.changed().len(), 2);
    }

    #[test]
    fn legacy_process_versions_missing_from_older_settings_do_not_light_up() {
        // Older saved settings lacking `tone_version` / `detail_version` normalize to tier 1/2.
        let legacy: Map<String, Value> = serde_json::from_value(
            serde_json::json!({"exposure": 1.5, "blacks": -30, "sharpen": 60, "noise_color": 25}),
        )
        .unwrap();
        let loaded = normalized(&legacy);
        assert_eq!(loaded.i64("tone_version"), 1);
        assert_eq!(loaded.i64("detail_version"), 1);
        let mut origin = grainy_core::defaults();
        origin.set("exposure", 1.5);
        origin.set("blacks", -30);
        origin.set("sharpen", 60);
        origin.set("noise_color", 25);
        assert_eq!(origin.i64("tone_version"), 3);
        assert_eq!(origin.i64("detail_version"), 3);

        let mut edit = EditState::new(loaded);
        edit.set_origin(origin);
        assert!(edit.changed().is_empty(), "legacy PV1/2 tiers must not light up: {:?}", edit.changed());

        // Switching explicitly to PV4 lights up Process Version and clears on reset.
        edit.set("tone_version", 4);
        edit.set("detail_version", 4);
        assert!(edit.changed().contains_key("tone_version"));
        edit.reset();
        assert!(edit.changed().is_empty());
    }

    #[test]
    fn resetting_the_last_control_only_reverses_an_implicit_panel_switch() {
        for explicit in [false, true] {
            let mut edit = EditState::default();
            edit.set_origin(edit.settings().clone());
            if explicit {
                edit.switch_panel("photo_filter", true);
            }
            edit.set("photo_filter_density", 17);
            edit.commit("Test");
            edit.restore_field("photo_filter_density");
            assert_eq!(edit.settings().bool("photo_filter_enabled"), explicit);
            assert_eq!(edit.changed().is_empty(), !explicit);
        }
    }

    #[test]
    fn imported_point_range_restores_the_implicit_version_one_representation() {
        use crate::tools::point_color::{restore_component, PointColors};
        let mut base = grainy_core::defaults();
        base.set("point_colors", serde_json::json!([{"rgb":[0.3,0.5,0.7],"hue":17}]));
        let mut edit = EditState::new(base.clone());
        edit.set_origin(base);
        PointColors::default().changed(&mut edit, "lightness_range", 0.25);
        assert_eq!(edit.settings().value("point_colors")[0]["version"], 2);
        restore_component(&mut edit, 0, "lightness_range");
        assert!(edit.changed().is_empty());
    }

    #[test]
    fn white_control_restores_camera_mode_and_neutral_or_one_custom_value() {
        for mode in ["legacy", "as_shot", "daylight", "sample", "custom"] {
            let mut base = grainy_core::defaults();
            base.set("raw_mode", mode);
            base.set("raw_kelvin", 4123);
            base.set("raw_tint", 1.125);
            if mode == "sample" {
                base.set("raw_neutral", serde_json::json!([1.0, 0.9, 0.6]));
            }
            let mut edit = EditState::new(base.clone());
            edit.set_origin(base);
            crate::commands::raw::raw_temperature_changed(&mut edit, 6001., 23.);
            crate::commands::raw::reset_white_control(&mut edit, "raw_kelvin");
            if mode == "custom" {
                assert_eq!(edit.settings().f64("raw_tint"), 23.);
                crate::commands::raw::reset_white_control(&mut edit, "raw_tint");
            }
            assert!(edit.changed().is_empty(), "{mode}");
        }
    }

    #[test]
    fn edits_and_undo_use_the_import_baseline() {
        let mut base = grainy_core::defaults();
        base.set("exposure", 0.75);
        let mut edit = EditState::new(base.clone());
        assert!(edit.changed().contains_key("exposure"));
        edit.set_origin(base);
        assert!(edit.changed().is_empty());
        edit.set("exposure", 0.0);
        edit.commit("Exposure");
        assert_eq!(edit.changed()["exposure"].as_f64(), Some(0.0));
        assert!(edit.undo());
        assert!(!edit.changed().contains_key("exposure"));
    }
}
