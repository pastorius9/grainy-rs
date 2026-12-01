//! The slider operation carried by Auto Sync. Each peer resolves the addressed control locally:
//! RAW photos restore their own starting point, while non-RAW photos use the historical fixed reset.

use std::collections::BTreeSet;

use serde_json::Value;

use super::EditState;
use crate::{adjustments::Spec, tools::point_color, widgets::RowEvent};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SliderPart {
    Scalar,
    List(usize, Option<usize>),
    White,
    Point(usize, &'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderReset {
    pub(crate) key: &'static str,
    part: SliderPart,
    fixed: f64,
}

impl EditState {
    pub(crate) fn finish_slider(&mut self, label: &str, event: RowEvent, spec: &Spec, part: SliderPart) {
        if event.commit && self.commit(label) && event.reset {
            self.mark_last_commit_slider(SliderReset { key: spec.key, part, fixed: spec.reset_value() });
        }
    }

    pub(crate) fn mark_last_commit_slider(&mut self, slider: SliderReset) {
        if let Some(last) = self.commits.last_mut() {
            last.slider_reset = Some(slider);
        }
    }
}

impl SliderReset {
    pub(crate) fn scalar(spec: &Spec) -> Self {
        Self { key: spec.key, part: SliderPart::Scalar, fixed: spec.reset_value() }
    }

    pub(crate) fn apply_allowed(self, edit: &mut EditState, allowed: Option<&BTreeSet<String>>) {
        if let Some(allowed) = allowed {
            if !allowed.contains(self.key) {
                return;
            }
        }
        let before = allowed.map(|_| edit.settings().clone());
        let raw = edit.raw_origin().is_some();
        match self.part {
            SliderPart::Scalar => {
                if raw {
                    edit.restore_field(self.key);
                } else {
                    edit.set(self.key, self.fixed);
                }
            }
            SliderPart::White => {
                if raw {
                    crate::commands::raw::reset_white_control(edit, self.key);
                }
            }
            SliderPart::List(row, col) => {
                let mut values = edit.settings().value(self.key).clone();
                let Some(slot) = values.get_mut(row) else { return };
                let slot = match col {
                    Some(c) => slot.get_mut(c),
                    None => Some(slot),
                };
                if let Some(slot) = slot {
                    let base = &edit.origin().value(self.key)[row];
                    *slot = if raw { col.map_or(base, |c| &base[c]).clone() } else { Value::from(self.fixed) };
                    edit.set_control(self.key, values, raw);
                }
            }
            SliderPart::Point(index, key) => {
                if raw && point_color::import_point(edit, index).is_some() {
                    point_color::restore_component(edit, index, key);
                } else if edit.settings().value("point_colors").get(index).is_some() {
                    let mut point = point_color::PointColors::default();
                    point.select(index as isize);
                    point.changed(edit, key, self.fixed);
                }
            }
        }
        if let (Some(before), Some(allowed)) = (before, allowed) {
            let mut next = edit.settings().clone();
            let all_keys: Vec<String> = next
                .0
                .keys()
                .chain(before.0.keys().filter(|k| !next.0.contains_key(*k)))
                .cloned()
                .collect();
            for key in all_keys {
                if key == "panels_off" {
                    let allowed_panels = grainy_core::panel_keys::panels_of(allowed.iter().map(String::as_str));
                    let disallowed: Vec<&str> = grainy_core::panels()
                        .off_panels
                        .iter()
                        .map(String::as_str)
                        .filter(|p| !allowed_panels.contains(p))
                        .collect();
                    let off = grainy_core::panel_keys::carried(&next.0, &before.0, &disallowed);
                    next.0.insert("panels_off".into(), Value::Array(off));
                } else if !allowed.contains(&key) {
                    if let Some(old) = before.0.get(&key) {
                        next.0.insert(key, old.clone());
                    } else {
                        next.0.remove(&key);
                    }
                }
            }
            if !crate::state::settings_eq(&next, edit.settings()) {
                edit.set_all(next);
            }
        }
    }
}
