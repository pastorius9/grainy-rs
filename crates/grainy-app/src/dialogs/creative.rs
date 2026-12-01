//! User-supplied creative profiles. A photo carries its table even after the source is moved.
use crate::{context::AppContext, text::tr};
use eframe::egui;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Browser {
    library: Option<u64>,
    files: Vec<PathBuf>,
}

fn load(path: &Path) -> Result<Value, String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(16 * 1024 * 1024 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > 16 * 1024 * 1024 {
        return Err("Creative profile exceeds 16 MiB".into());
    }
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let cube = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("xmp")) {
        let (cube, wide) = super::creative_xmp::cubes(&text)?;
        let mut profile = json!({"name":name, "cube":cube, "wide_cube":wide});
        if let Some((name, uuid)) = grainy_adobe::creative::identity(&text) {
            profile["name"] = name.into();
            profile["adobe_uuid"] = uuid.into();
        }
        return Ok(profile);
    } else {
        grainy_colorgrade::lut::Lut::parse(&text).map_err(str::to_owned)?;
        text
    };
    Ok(json!({"name": name, "cube": cube}))
}

fn choose(cx: &mut AppContext, existing: Option<PathBuf>) {
    let dialog = existing
        .is_none()
        .then(|| rfd::AsyncFileDialog::new().add_filter(tr("크리에이티브 프로파일"), &["cube", "xmp"]).pick_file());
    let owner = (cx.document_generation, cx.doc.current_id(), cx.doc.edit().version());
    cx.jobs.spawn(
        "creative-profile",
        tr("크리에이티브 프로파일"),
        move |_| {
            let path = existing.or_else(|| pollster::block_on(dialog?).map(super::native::path_of));
            path.map(|path| load(&path).map(|profile| (path, profile))).transpose()
        },
        move |cx, result| {
            if owner != (cx.document_generation, cx.doc.current_id(), cx.doc.edit().version()) {
                return;
            }
            match result {
                Ok(Some((path, profile))) => {
                    let files = &mut cx.state::<Browser>().files;
                    if !files.contains(&path) {
                        files.push(path);
                        let list = json!(files);
                        if let Err(e) = cx.doc.save_preference("creative_profiles", &list) {
                            cx.status = e;
                        }
                    }
                    let edit = cx.doc.edit_mut();
                    edit.commit("보정 변경");
                    edit.set("creative_profile", profile);
                    edit.set("profile_amount", 100.);
                    edit.commit("크리에이티브 프로파일");
                    cx.before = false;
                }
                Err(message) => {
                    cx.status = crate::text::ENGLISH
                        .iter()
                        .find(|(_, english)| *english == message)
                        .map(|(source, _)| tr(source))
                        .unwrap_or(message);
                }
                Ok(None) => (),
            }
        },
    );
}

pub(crate) fn browser(cx: &mut AppContext, ui: &mut egui::Ui) {
    let generation = cx.document_generation;
    if cx.state::<Browser>().library != Some(generation) {
        let files =
            cx.doc.preference("creative_profiles").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        *cx.state::<Browser>() = Browser { library: Some(generation), files };
    }
    let mut open = cx.foldouts.contains("creative_profiles");
    crate::widgets::foldout(ui, &tr("크리에이티브 프로파일"), &mut open);
    cx.set_foldout("creative_profiles", open);
    if !open {
        return;
    }
    let mut selected = None;
    for path in &cx.state::<Browser>().files {
        if ui
            .button(path.file_stem().unwrap_or_default().to_string_lossy().as_ref())
            .on_hover_text(path.display().to_string())
            .clicked()
        {
            selected = Some(path.clone());
        }
    }
    if let Some(path) = selected {
        choose(cx, Some(path));
    }
    if ui.button(tr("프로파일 추가…")).clicked() {
        choose(cx, None);
    }
    if let Some(name) = cx.settings().value("creative_profile")["name"].as_str() {
        ui.label(name);
        let spec = &crate::adjustments::PROFILE_AMOUNT;
        let value = cx.settings().f64(spec.key);
        let origin = cx.edit_state().scalar_origin(spec);
        let event = crate::widgets::meter(ui, spec.key, &crate::text::tr(spec.label), spec, value, origin, true);
        if let Some(next) = event.set {
            cx.doc.edit_mut().set_control(spec.key, next, event.reset);
            cx.before = false;
        }
        cx.doc.edit_mut().finish_slider("크리에이티브 프로파일", event, spec, crate::state::SliderPart::Scalar);
        if ui.button(tr("해제")).clicked() {
            cx.set_and_commit("creative_profile", Value::Null, "크리에이티브 프로파일");
        }
    }
}
