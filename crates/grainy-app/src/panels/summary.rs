//! Compact inspector summaries, rebuilt only when the photo, edits or language change.
use std::{collections::HashMap, sync::Arc};

use crate::{
    adjustments,
    context::AppContext,
    state::EditState,
    text::{tr, tr_with},
};
use serde_json::Value;
type Panels = HashMap<&'static str, Vec<String>>;

#[derive(Default)]
struct Cache {
    key: Option<(u64, u64, u64, grainy_i18n::Language)>,
    panels: Arc<Panels>,
}

pub(super) fn for_photo(cx: &mut AppContext) -> Arc<Panels> {
    let key = (cx.document_generation, cx.doc.current_id(), cx.edit_state().version(), grainy_i18n::language());
    if cx.state::<Cache>().key != Some(key) {
        let mut panels = Panels::new();
        for (key, value) in cx.edit_state().changed() {
            let panel = match key.as_str() {
                "negative" | "negative_range" | "negative_density" | "negative_base" | "negative_peak" | "raw_mode"
                | "raw_kelvin" | "raw_tint" | "raw_neutral" | "dcp_profile" | "dcp_amount" => "basic",
                "hdr" | "dcp_huesat" | "dcp_look" | "dcp_tone" | "dcp_exposure" | "embedded_gain_map" => "basic",
                "working_space" | "creative_profile" | "profile_amount" => "calibration",
                other => match super::owner(other) {
                    Some(panel) => panel,
                    None => continue,
                },
            };
            let list = panels.entry(panel).or_default();
            describe(list, key, value, cx.edit_state());
        }
        *cx.state::<Cache>() = Cache { key: Some(key), panels: Arc::new(panels) };
    }
    Arc::clone(&cx.state::<Cache>().panels)
}

fn describe(out: &mut Vec<String>, key: &str, value: &Value, edit: &EditState) {
    if key == "hsl" {
        let origin = edit.origin().value(key);
        for (i, color) in super::mixer::COLOURS.iter().enumerate() {
            for (j, label) in super::mixer::COLUMNS.iter().enumerate() {
                if !crate::state::py_eq(&value[i][j], &origin[i][j]) {
                    let v = value[i][j].as_f64().unwrap_or_default();
                    out.push(format!("{} {} {v:+}", tr(color), tr(label)));
                }
            }
        }
        return;
    }
    if key == "film_look" {
        let stock = value.as_str().unwrap_or_default();
        let label = grainy_film::entry(stock).map_or_else(|| tr("필름 없음"), |e| e.name.clone());
        out.insert(0, label);
        return;
    }
    if let Some(spec) = adjustments::spec(key) {
        let v = value.as_f64().unwrap_or_default();
        if key == "film_strength" {
            out.push(format!("{v}"));
        } else {
            out.push(format!("{} {}", tr(spec.label), spec.format(v)));
        }
        return;
    }
    let name = match key {
        "monochrome" => "흑백",
        "negative" | "negative_base" | "negative_peak" => "네거티브",
        "raw_mode" | "raw_neutral" | "kelvin_enabled" => "화이트 밸런스",
        "working_space" => "작업 색공간",
        "tone_mapping" => "톤 매핑",
        "ai_denoise" => "AI 노이즈 제거",
        "shadows_tint" => "그림자 색조",
        "curve" => "톤 곡선",
        "rgb_curves" => "채널 곡선",
        "parametric" => "파라메트릭 곡선",
        "point_colors" => "포인트 색상",
        "bw_mix" => "흑백 혼합",
        "mixer_mode" => "색상 혼합",
        "masks" => "마스크",
        "retouch" => "복구",
        "grading" => "컬러 그레이딩",
        "film_preset_amount" => "프리셋 강도",
        "calibration" | "camera_matrix" => "카메라 보정",
        "lens_profile" | "lensfun" | "lensfun_enabled" => "렌즈 프로파일",
        "lensfun_distortion" => "왜곡",
        "lensfun_tca" => "색수차",
        "lensfun_vignette" => "주변광량",
        "lensfun_scale" => "확대",
        "upright" | "upright_crop" | "guides" => "변형",
        "photo_filter" | "photo_filter_enabled" => "컬러 필터",
        "photo_filter_luminosity" => "밝기 유지",
        "creative_profile" | "dcp_profile" => "카메라 프로파일",
        "dcp_amount" | "profile_amount" => "프로파일 강도",
        _ => "보정 변경",
    };
    let name = tr(name);
    let label = if let Some(v) = value.as_bool() {
        tr_with(if v { "{0} 켜짐" } else { "{0} 꺼짐" }, &[&name])
    } else if let Some(v) = value.as_f64() {
        format!("{name} {v}")
    } else if let Some(list) =
        value.as_array().filter(|_| matches!(key, "masks" | "retouch" | "point_colors" | "guides"))
    {
        format!("{name} {}", list.len())
    } else {
        name
    };
    out.push(label);
}
