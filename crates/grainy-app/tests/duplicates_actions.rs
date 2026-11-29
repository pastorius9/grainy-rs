//! Tests for DuplicatesDialog actions: select duplicates, select in Library, reject, and add to collection.

mod common;

use eframe::egui;
use grainy_app::commands::collections;
use grainy_app::dialogs::duplicates::DuplicatesDialog;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::render::TestCard;
use grainy_app::{AppContext, Mode};
use grainy_catalog::Catalog;
use grainy_i18n::Language;
use serde_json::json;

fn setup(name: &str) -> (AppContext, Vec<Vec<serde_json::Value>>) {
    let dir = common::temp_dir(name);
    let source = dir.join("photos");
    std::fs::create_dir_all(&source).unwrap();
    let payload_a = b"identical-content-a";
    let payload_b = b"identical-content-b";
    let p1 = source.join("a_orig.png");
    let p2 = source.join("a_copy1.png");
    let p3 = source.join("a_copy2.png");
    let p4 = source.join("b_orig.png");
    let p5 = source.join("b_copy.png");
    for (p, data) in
        [(&p1, payload_a.as_slice()), (&p2, payload_a), (&p3, payload_a), (&p4, payload_b), (&p5, payload_b)]
    {
        std::fs::write(p, data).unwrap();
    }
    let library = dir.join("Library");
    let catalog = Catalog::new(&library).unwrap();
    let mut ids = Vec::new();
    for p in [&p1, &p2, &p3, &p4, &p5] {
        ids.push(catalog.add(&p.to_string_lossy(), None, None, false).unwrap());
    }
    let photos = catalog.photos().unwrap();
    let groups =
        grainy_library::library::duplicate_groups(grainy_catalog::folders::Platform::native(), &photos).unwrap();
    assert_eq!(groups.len(), 2);

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let cx = AppContext::new(&egui::Context::default(), Box::<TestCard>::default(), Box::new(doc));
    assert_eq!(ids.len(), 5);
    (cx, groups)
}

#[test]
fn select_duplicates_picks_non_first_copies_and_selects_them_in_library() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let (mut cx, groups) = setup("dupes-select");
    let mut dialog = DuplicatesDialog::new(groups);

    dialog.select_duplicates();
    assert_eq!(dialog.selected_ids().len(), 3, "2 copies from group 1 + 1 copy from group 2");

    let count = dialog.action_select(&mut cx);
    assert_eq!(count, 3);
    assert_eq!(cx.mode(), Mode::Library);
    let selected: Vec<u64> = cx.doc.selected_indices().iter().map(|&i| cx.doc.photos()[i].id).collect();
    assert_eq!(selected, dialog.selected_ids());

    dialog.select_all();
    assert_eq!(dialog.selected_ids().len(), 5);
    dialog.clear_selection();
    assert!(dialog.selected_ids().is_empty());
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn reject_action_flags_selected_duplicates_in_catalog() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let (mut cx, groups) = setup("dupes-reject");
    let mut dialog = DuplicatesDialog::new(groups);
    dialog.select_duplicates();
    let targets = dialog.selected_ids();

    let count = dialog.action_reject(&mut cx).unwrap();
    assert_eq!(count, 3);
    cx.doc.refresh().unwrap();

    for photo in cx.doc.photos() {
        let expected = if targets.contains(&photo.id) { -1 } else { 0 };
        assert_eq!(photo.flag, expected, "photo {}", photo.id);
    }
    // Local rows inside the dialog also reflect flag = -1 immediately.
    for group in &dialog.groups {
        for row in group {
            let id = row["id"].as_u64().unwrap();
            if targets.contains(&id) {
                assert_eq!(row["flag"], json!(-1));
            }
        }
    }
    grainy_i18n::set_language(Language::Korean);
}

#[test]
fn add_to_collection_creates_and_populates_collections() {
    let _turn = common::language_lock();
    grainy_i18n::set_language(Language::English);
    let (mut cx, groups) = setup("dupes-collection");
    let mut dialog = DuplicatesDialog::new(groups);
    dialog.select_duplicates();
    let targets = dialog.selected_ids();

    // Create new collection directly with the checked duplicates.
    let added = dialog.add_to_new_collection(&mut cx, "Duplicate Review");
    assert_eq!(added, 3);
    cx.doc.refresh().unwrap();
    let cols = collections::plain(&mut cx);
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "Duplicate Review");
    let listed: Vec<u64> = cx.doc.photos().iter().map(|p| p.id).collect();
    assert_eq!(listed, targets);

    // Add all 5 photos to that existing collection.
    dialog.select_all();
    let added2 = dialog.add_to_existing_collection(&mut cx, cols[0].id);
    assert_eq!(added2, 5);
    cx.doc.refresh().unwrap();
    assert_eq!(cx.doc.photos().len(), 5);
    grainy_i18n::set_language(Language::Korean);
}
