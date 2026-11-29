//! Automated English-UI translation checks: fails whenever an English UI string contains Hangul.

mod common;

use std::path::{Path, PathBuf};

use eframe::egui;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use grainy_app::context::memory_document;
use grainy_app::dialogs::display::DisplayDialog;
use grainy_app::dialogs::duplicates::DuplicatesDialog;
use grainy_app::dialogs::dust::{self, DustReview};
use grainy_app::dialogs::dust_batch;
use grainy_app::dialogs::edit_in::ExternalEditorsDialog;
use grainy_app::dialogs::filter;
use grainy_app::dialogs::raw_defaults;
use grainy_app::dialogs::shortcuts::ShortcutList;
use grainy_app::menus_photo::{self, Node};
use grainy_app::render::TestCard;
use grainy_app::text::{contains_hangul, tr, tr_dynamic, ENGLISH};
use grainy_app::{adjustments, commands, context, panels, shortcuts, AppContext, GrainyApp, Mode, MENU_TITLES};
use grainy_i18n::Language;
use serde_json::json;

fn assert_no_hangul(where_: &str, value: &str) {
    assert!(!contains_hangul(value), "English UI leaked Hangul at {where_}: {value:?}");
}

fn check_photo_menu_nodes(nodes: &[Node], path: &str) {
    for node in nodes {
        match node {
            Node::Separator => {}
            Node::Sub(sub) => {
                let translated = tr(sub.title);
                assert_no_hangul(&format!("{path} > {}", sub.title), &translated);
                check_photo_menu_nodes(&sub.children, &format!("{path} > {}", sub.title));
            }
            Node::Item(item) => {
                let translated = tr(&item.title);
                assert_no_hangul(&format!("{path} > {}", item.title), &translated);
                if let Some(tip) = item.tip {
                    assert_no_hangul(&format!("{path} > tip({})", item.title), &tr(tip));
                }
            }
        }
    }
}

#[test]
fn translation_tables_and_ui_registries_have_no_hangul_in_english() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);

    for (ko, en) in grainy_i18n::english_table() {
        if ko == "언어 / Language…" {
            continue;
        }
        assert_no_hangul(&format!("grainy-i18n/en.json[{ko}]"), en);
    }
    for (ko, en) in ENGLISH {
        assert_no_hangul(&format!("text::ENGLISH[{ko}]"), en);
    }

    for title in MENU_TITLES {
        assert_no_hangul(&format!("MENU_TITLES[{title}]"), &tr(title));
    }
    for cmd in commands::all() {
        // Commands whose label is intentionally bilingual (Language / 언어) are exempted.
        if cmd.id == "settings.language" {
            continue;
        }
        assert_no_hangul(&format!("command[{}]", cmd.id), &tr(cmd.label));
    }
    for group in grainy_i18n::shortcuts::GROUPS {
        assert_no_hangul(&format!("shortcut_group[{group}]"), &tr(group));
        for row in shortcuts::group_rows(group) {
            assert_no_hangul(&format!("shortcut[{}]", row.text), &tr(row.text));
        }
    }
    for spec in &adjustments::ADJUSTMENTS {
        assert_no_hangul(&format!("adjustment[{}]", spec.key), &tr(spec.label));
    }
    for (key, title) in panels::PANELS {
        assert_no_hangul(&format!("panel[{key}]"), &tr(title));
    }
    for (key, title) in context::FILTERS {
        assert_no_hangul(&format!("filter[{key}]"), &tr(title));
    }
    for (key, title) in filter::FIELDS {
        assert_no_hangul(&format!("filter_dialog[{key}]"), &tr(title));
    }
    for (key, title) in filter::ORIENTATIONS {
        assert_no_hangul(&format!("filter_orientation[{key}]"), &tr(title));
    }
    for (key, title) in dust_batch::STATES {
        assert_no_hangul(&format!("dust_batch_state[{key}]"), &tr(title));
    }
    for (key, title) in commands::metadata::FIELDS {
        assert_no_hangul(&format!("metadata_field[{key}]"), &tr(title));
    }
    for (key, title) in commands::workflow::FIELDS {
        assert_no_hangul(&format!("workflow_field[{key}]"), &tr(title));
    }

    // Photo context menu items and tooltips.
    let egui = egui::Context::default();
    let mut cx = AppContext::new(&egui, Box::<TestCard>::default(), memory_document());
    let nodes = menus_photo::menu(&mut cx);
    check_photo_menu_nodes(&nodes, "photo_context_menu");
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn unescape_rust_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Extracts string literals immediately passed as the first argument to `tr(`, `tr_with(`, `tr_with!(`,
/// `tr_files(`, or `tr_lightroom(` in non-test code.
fn extract_translated_calls(source: &str) -> Vec<(usize, String)> {
    let code = source.split("\n#[cfg(test)]").next().unwrap_or(source);
    let bytes = code.as_bytes();
    let mut results = Vec::new();
    let mut i = 0;
    let mut line = 1usize;
    let mut in_block_comment = 0usize;

    let markers: &[&str] = &["tr(", "tr_with(", "tr_with!(", "tr_files(", "tr_lightroom("];

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if in_block_comment > 0 {
            if bytes[i..].starts_with(b"/*") {
                in_block_comment += 1;
                i += 2;
            } else if bytes[i..].starts_with(b"*/") {
                in_block_comment -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            in_block_comment += 1;
            i += 2;
            continue;
        }
        // Check if one of the tr* markers starts at a word boundary here.
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary {
            let mut matched = None;
            for marker in markers {
                if bytes[i..].starts_with(marker.as_bytes()) {
                    matched = Some(*marker);
                    break;
                }
            }
            if let Some(marker) = matched {
                let mut j = i + marker.len();
                let mut call_line = line;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    if bytes[j] == b'\n' {
                        call_line += 1;
                    }
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    j += 1;
                    let start = j;
                    while j < bytes.len() {
                        if bytes[j] == b'\\' {
                            j += 2;
                            continue;
                        }
                        if bytes[j] == b'"' {
                            break;
                        }
                        j += 1;
                    }
                    if j < bytes.len() {
                        let raw = &code[start..j];
                        let val = unescape_rust_string(raw);
                        if contains_hangul(&val) {
                            results.push((call_line, val));
                        }
                        i = j + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    results
}

#[test]
fn every_tr_call_in_source_translates_to_hangul_free_english() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);

    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    files.sort();

    let mut leaks = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&src_dir).unwrap_or(&file).display().to_string();
        if rel.ends_with("text.rs") || rel.ends_with("language.rs") {
            continue;
        }
        let content = std::fs::read_to_string(&file).expect("read source file");
        for (line_no, literal) in extract_translated_calls(&content) {
            if literal == "언어 / Language…" {
                continue;
            }
            let translated = tr(&literal);
            if contains_hangul(&translated) {
                leaks.push(format!("{rel}:{line_no}: {literal:?} -> {translated:?}"));
            }
        }
    }
    assert!(leaks.is_empty(), "Found untranslated tr(...) calls in English UI:\n{}", leaks.join("\n"));
}

fn assert_accesskit_no_hangul(where_: &str, harness: &Harness<'_, GrainyApp>) {
    for role in [
        egui::Role::Button,
        egui::Role::Label,
        egui::Role::CheckBox,
        egui::Role::Tab,
        egui::Role::Slider,
        egui::Role::Switch,
        egui::Role::MenuItem,
        egui::Role::TextInput,
    ] {
        for node in harness.query_all_by_role(role) {
            let ak = node.accesskit_node();
            if let Some(label) = ak.label() {
                if label == "언어 / Language…" {
                    continue;
                }
                assert_no_hangul(&format!("{where_}[{role:?}].label"), &label);
            }
            if let Some(val) = ak.value() {
                assert_no_hangul(&format!("{where_}[{role:?}].value"), &val);
            }
        }
    }
}

#[test]
fn live_english_ui_and_dialogs_contain_no_hangul() {
    let _lock = common::language_lock();
    grainy_i18n::set_language(Language::English);

    let dir = common::temp_dir("i18n_english_ui");
    let photo = dir.join("sample.png");
    image::RgbImage::from_pixel(24, 16, image::Rgb([110, 130, 150])).save(&photo).unwrap();

    let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(|cc| {
        let mut doc = memory_document();
        doc.add_files(vec![photo.clone()], &[]).unwrap();
        let mut app = GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), doc);
        app.cx.open_foldout("history");
        app.cx.open_foldout("presets");
        app.cx.open_panel("lens");
        app.cx.edit_state_mut().set("exposure", json!(0.5));
        app.cx.edit_state_mut().commit("보정 변경");
        app
    });
    harness.run_steps(3);

    // Check status bar and AccessKit nodes in Develop mode.
    assert_no_hangul("develop.status", &tr_dynamic(harness.state().cx.status()));
    assert_accesskit_no_hangul("develop", &harness);

    // Switch to Library mode (with inline Filter Bar).
    harness.state_mut().cx.set_mode(Mode::Library);
    harness.run_steps(3);
    assert_accesskit_no_hangul("library", &harness);

    // Open key dialogs in English mode and render them.
    harness.state_mut().cx.open_dialog(Box::new(ShortcutList));
    harness.run_steps(2);
    assert_accesskit_no_hangul("shortcuts_dialog", &harness);
    harness.state_mut().cx.close_dialog("shortcuts");

    harness.state_mut().cx.open_dialog(Box::new(ExternalEditorsDialog::new(Vec::new())));
    harness.run_steps(2);
    assert_accesskit_no_hangul("external_editors_dialog", &harness);
    harness.state_mut().cx.close_dialog("external_editors");

    harness.state_mut().cx.open_dialog(Box::new(DuplicatesDialog::new(Vec::new())));
    harness.run_steps(2);
    assert_accesskit_no_hangul("duplicates_dialog", &harness);
    harness.state_mut().cx.close_dialog("duplicates");

    let display_dialog = DisplayDialog::new(&mut harness.state_mut().cx);
    assert_no_hangul("display_dialog.status_for_ui", &display_dialog.status_for_ui(&mut harness.state_mut().cx));
    harness.state_mut().cx.open_dialog(Box::new(display_dialog));
    harness.run_steps(2);
    assert_accesskit_no_hangul("display_dialog", &harness);
    harness.state_mut().cx.close_dialog("display");

    // Verify Dust review validation, item labels, and RAW defaults errors have no Hangul in English.
    let bad_dust = grainy_dust::Options { sensitivity: 0, ..Default::default() };
    assert_no_hangul("dust.validate", &dust::validate(&bad_dust).unwrap_err());
    let mut review = DustReview::new(&harness.state().cx, None);
    review.spots.push(json!({"polarity": "dark", "detail_kind": "soft", "review": true, "diameter": 8.0}));
    review.spots.push(json!({"polarity": "bright", "detail_kind": "scratch", "diameter": 12.0}));
    assert_no_hangul("dust.item_text[0]", &review.item_text(0));
    assert_no_hangul("dust.item_text[1]", &review.item_text(1));

    assert_no_hangul(
        "raw_defaults.korean_error",
        &raw_defaults::korean_error(&grainy_raw::Error::Invalid("DCP camera mismatch".into()), &json!({})),
    );
    assert_no_hangul("tr_dynamic(history)", &tr_dynamic("보정 변경 이전"));
    assert_no_hangul("tr_dynamic(lens)", &tr_dynamic("50mm · f/2.8 · 센서 배율 1.0\n왜곡 · 색수차 · 주변광량"));
    assert_no_hangul("tr_dynamic(lens_err)", &tr_dynamic("카메라를 선택해 주세요."));
}
