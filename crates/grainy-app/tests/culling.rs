//! Lightroom-style culling (Auto-Advance via Caps Lock, Shift+key and menu toggle), Lightroom Classic shortcuts
//! without clashes, and the Shortcuts Help dialog in Korean and English.

mod common;

use std::collections::HashSet;
use std::path::PathBuf;

use eframe::egui::{self, Event, Key, Modifiers};
use egui_kittest::{Harness, HarnessBuilder};
use grainy_app::commands;
use grainy_app::commands::labels;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::render::TestCard;
use grainy_app::session::Session;
use grainy_app::shortcuts::{self, parse, EXTRA};
use grainy_app::text::tr;
use grainy_app::views::compare::{Compare, CompareMode};
use grainy_app::{AppContext, GrainyApp, Mode, Zoom};
use grainy_i18n::shortcuts::{GROUPS, TABLE};
use grainy_i18n::Language;

fn contains_hangul(text: &str) -> bool {
    text.chars().any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c) || ('\u{3131}'..='\u{318E}').contains(&c))
}

fn session_context(count: usize) -> AppContext {
    let mut session = Session::default();
    let paths: Vec<PathBuf> = (1..=count).map(|i| PathBuf::from(format!("photo-{i:02}.jpg"))).collect();
    session.add(paths);
    let mut cx = AppContext::new(&egui::Context::default(), Box::<TestCard>::default(), Box::new(session));
    labels::set_caps_lock_override(&mut cx, Some(false));
    cx
}

fn test_harness(count: usize) -> Harness<'static, GrainyApp> {
    HarnessBuilder::default()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_pixels_per_point(1.0)
        .with_context_setup(|ctx| {
            grainy_app::fonts::install(ctx);
            grainy_app::theme::apply(ctx);
        })
        .build_eframe(move |cc| {
            let mut session = Session::default();
            let paths: Vec<PathBuf> = (1..=count).map(|i| PathBuf::from(format!("photo-{i:02}.jpg"))).collect();
            session.add(paths);
            let mut app = GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), Box::new(session));
            labels::set_caps_lock_override(&mut app.cx, Some(false));
            app.set_debug_overlay(false);
            app
        })
}

#[test]
fn extra_shortcuts_parse_have_commands_and_do_not_clash_with_table() {
    let mut seen = HashSet::new();
    for row in TABLE.iter() {
        for key in row.keys {
            let chord = parse(key).unwrap_or_else(|| panic!("TABLE key {key} parses"));
            assert!(seen.insert((chord.key, chord.command, chord.shift, chord.alt)), "duplicate TABLE key {key}");
        }
    }
    for row in EXTRA.iter() {
        assert!(commands::find(row.command).is_some(), "EXTRA command {} exists", row.command);
        for key in row.keys {
            let chord = parse(key).unwrap_or_else(|| panic!("EXTRA key {key} parses"));
            assert!(
                seen.insert((chord.key, chord.command, chord.shift, chord.alt)),
                "EXTRA key {key} clashes with an existing binding"
            );
        }
    }
}

#[test]
fn every_shortcut_help_row_translates_to_clean_english() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    for group in GROUPS {
        let heading = tr(group);
        assert!(!contains_hangul(&heading), "group heading {group:?} -> {heading:?} still contains Hangul");
        for row in shortcuts::group_rows(group) {
            let description = tr(row.text);
            assert!(
                !contains_hangul(&description),
                "shortcut {:?} ({:?}) -> {description:?} still contains Hangul",
                row.keys,
                row.text
            );
            let key_label = grainy_i18n::shortcuts::written(row, grainy_i18n::Platform::Windows);
            assert!(!contains_hangul(&key_label), "shortcut key label {key_label:?} contains Hangul");
        }
    }
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn auto_advance_menu_toggle_advances_persists_and_respects_boundaries() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let data = common::temp_dir("culling-auto-advance-pref");
    let mut cx = session_context(3);
    cx.set_data_folder(Some(data.clone()));

    // Default is off so existing users' behaviour does not change.
    assert!(!labels::auto_advance_enabled(&mut cx));
    assert!(cx.run("cull.pick"));
    assert_eq!(cx.doc.current_index(), Some(0));
    assert_eq!(cx.doc.photos()[0].flag, 1);

    // Toggle menu option on: rating, flag and colour label advance one by one.
    assert!(cx.run("cull.auto_advance"));
    assert!(labels::auto_advance_enabled(&mut cx));
    assert!(!contains_hangul(cx.status()));

    assert!(cx.run_with("cull.rating", &commands::Invocation::key("4")));
    assert_eq!(cx.doc.photos()[0].rating, 4);
    assert_eq!(cx.doc.current_index(), Some(1));

    assert!(cx.run_with("cull.color_label", &commands::Invocation::key("6")));
    assert_eq!(cx.doc.photos()[1].label, "빨강");
    assert_eq!(cx.doc.current_index(), Some(2));

    // At the last photo: applies label and stays on the last photo without wrapping or panicking.
    assert!(cx.run("cull.reject"));
    assert_eq!(cx.doc.photos()[2].flag, -1);
    assert_eq!(cx.doc.current_index(), Some(2));

    // Multiple selection: applies to all selected photos and does not advance/clear the selection.
    cx.select_photo(0);
    cx.doc.toggle_selected(1);
    assert!(cx.run_with("cull.rating", &commands::Invocation::key("5")));
    assert_eq!(cx.doc.photos()[0].rating, 5);
    assert_eq!(cx.doc.photos()[1].rating, 5);
    assert_eq!(cx.doc.current_index(), Some(0));
    assert!(cx.doc.multiple_selected());

    // Preference persists to settings.json for a fresh context.
    let mut next = session_context(3);
    next.set_data_folder(Some(data));
    assert!(labels::auto_advance_enabled(&mut next));
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn auto_advance_works_with_caps_lock_and_shift_keys() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let mut harness = test_harness(5);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.current_index(), Some(0));

    // Plain key without Caps Lock or Shift stays on photo 0.
    harness.key_press(Key::P);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.photos()[0].flag, 1);
    assert_eq!(harness.state().cx.doc.current_index(), Some(0));

    // Shift+P advances to photo 1.
    harness.key_press_modifiers(Modifiers::SHIFT, Key::P);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.current_index(), Some(1));

    // Shift+1 arriving as Exclamationmark with physical_key Num1 (real US/Korean keyboard behaviour).
    harness.event(Event::Key {
        key: Key::Exclamationmark,
        physical_key: Some(Key::Num1),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::SHIFT,
    });
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.photos()[1].rating, 1);
    assert_eq!(harness.state().cx.doc.current_index(), Some(2));

    // Shift+6 applies Red label and advances to photo 3.
    harness.key_press_modifiers(Modifiers::SHIFT, Key::Num6);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.photos()[2].label, "빨강");
    assert_eq!(harness.state().cx.doc.current_index(), Some(3));

    // Caps Lock on: plain X rejects photo 3 and advances to photo 4.
    labels::set_caps_lock_override(&mut harness.state_mut().cx, Some(true));
    harness.key_press(Key::X);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.photos()[3].flag, -1);
    assert_eq!(harness.state().cx.doc.current_index(), Some(4));

    // Caps Lock off: plain U unflags photo 4 and stays on photo 4.
    labels::set_caps_lock_override(&mut harness.state_mut().cx, Some(false));
    harness.key_press(Key::U);
    harness.run_steps(2);
    assert_eq!(harness.state().cx.doc.photos()[4].flag, 0);
    assert_eq!(harness.state().cx.doc.current_index(), Some(4));
}

#[test]
fn lightroom_view_and_develop_shortcuts_work() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let mut harness = test_harness(3);
    harness.run_steps(2);

    // G -> Library, E -> Loupe (Develop + Fit + stops compare).
    harness.key_press(Key::G);
    harness.run_steps(2);
    assert_eq!(harness.state().mode(), Mode::Library);

    harness.state_mut().cx.set_zoom(Zoom::Actual);
    harness.key_press(Key::E);
    harness.run_steps(2);
    assert_eq!(harness.state().mode(), Mode::Develop);
    assert_eq!(harness.state().zoom(), Zoom::Fit);

    // Y toggles Before/After side-by-side compare.
    harness.key_press(Key::Y);
    harness.run_steps(2);
    assert!(harness.state().cx.state_ref::<Compare>().is_some_and(|c| c.on && c.mode == CompareMode::Before));
    harness.key_press(Key::Y);
    harness.run_steps(2);
    assert!(harness.state().cx.state_ref::<Compare>().is_none_or(|c| !c.on));

    // N toggles Survey view open and closed.
    harness.key_press(Key::N);
    harness.run_steps(2);
    assert!(harness.state().dialog_open("survey"));
    harness.key_press(Key::N);
    harness.run_steps(2);
    assert!(!harness.state().dialog_open("survey"));

    // S toggles Soft Proofing.
    assert!(!harness.state().cx.soft_proof().enabled);
    harness.key_press(Key::S);
    harness.run_steps(2);
    assert!(harness.state().cx.soft_proof().enabled);
    harness.key_press(Key::S);
    harness.run_steps(2);
    assert!(!harness.state().cx.soft_proof().enabled);

    // V toggles Black & White, Ctrl+Shift+R resets.
    assert!(!harness.state().settings().bool("monochrome"));
    harness.key_press(Key::V);
    harness.run_steps(2);
    assert!(harness.state().settings().bool("monochrome"));
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::R);
    harness.run_steps(2);
    assert!(!harness.state().settings().bool("monochrome"));

    // ? opens Shortcuts Help dialog cleanly in English.
    harness.key_press(Key::Questionmark);
    harness.run_steps(2);
    assert!(harness.state().shortcut_list_open());
    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().shortcut_list_open());
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn lightroom_catalog_shortcuts_stack_unstack_and_quick_collection() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::Korean);
    let dir = common::temp_dir("culling-catalog-shortcuts");
    std::fs::create_dir_all(dir.join("source")).unwrap();
    let photos = common::eight_photos(&dir.join("source"))[..3].to_vec();
    let library = dir.join("Library");
    let mut harness = HarnessBuilder::default()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_pixels_per_point(1.0)
        .with_context_setup(|ctx| {
            grainy_app::fonts::install(ctx);
            grainy_app::theme::apply(ctx);
        })
        .build_eframe(move |cc| {
            let doc = CatalogDocument::open(&library).expect("library");
            let mut app = GrainyApp::with_document(&cc.egui_ctx, Box::<TestCard>::default(), Box::new(doc));
            app.open_paths(photos);
            app
        });
    common::snapshot::settle(&mut harness);
    assert_eq!(harness.state().document().len(), 3);

    // Select first two photos and Ctrl+G to stack, then Ctrl+Shift+G to unstack.
    harness.state_mut().document_mut().toggle_selected(1);
    harness.key_press_modifiers(Modifiers::COMMAND, Key::G);
    common::snapshot::settle(&mut harness);
    assert!(harness.state().document().photos()[0].stack.is_some());
    assert_eq!(harness.state().document().photos()[0].stack, harness.state().document().photos()[1].stack);

    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::G);
    common::snapshot::settle(&mut harness);
    assert!(harness.state().document().photos()[0].stack.is_none());

    // B adds to Quick Collection, Ctrl+B switches to Quick Collection in Library.
    harness.key_press(Key::B);
    common::snapshot::settle(&mut harness);
    harness.key_press_modifiers(Modifiers::COMMAND, Key::B);
    common::snapshot::settle(&mut harness);
    assert_eq!(harness.state().mode(), Mode::Library);
    assert!(harness.state().document().query().collection.is_some());
}
