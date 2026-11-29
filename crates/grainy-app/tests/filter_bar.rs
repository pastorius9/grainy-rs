//! Tests for the inline Library Filter Bar (`Text` / `Attribute` / `Metadata` / `None`).

mod common;

use eframe::egui::{self, Key, Modifiers};
use egui_kittest::HarnessBuilder;
use grainy_app::document::catalog::CatalogDocument;
use grainy_app::filter_bar::{self, FilterBarState, IsoRange, RatingOp, Tab, TextField};
use grainy_app::render::TestCard;
use grainy_app::{AppContext, GrainyApp, Mode};
use grainy_catalog::Catalog;
use grainy_i18n::Language;
use serde_json::json;

fn build_catalog(name: &str) -> (std::path::PathBuf, AppContext) {
    let dir = common::temp_dir(name);
    let source = dir.join("photos");
    std::fs::create_dir_all(&source).unwrap();
    let files = [
        (
            "canon_01.cr3",
            "Canon EOS R5",
            "RF 50mm F1.2L",
            100,
            "2026:03:15 10:00:00",
            5,
            1,
            "빨강",
            "portrait, studio",
            6000,
            4000,
        ),
        (
            "fuji_02.raf",
            "FUJIFILM X-T5",
            "XF 35mm F1.4",
            800,
            "2026:03:20 14:30:00",
            3,
            0,
            "노랑",
            "street, seoul",
            4000,
            6000,
        ),
        (
            "nikon_03.nef",
            "NIKON Z 8",
            "NIKKOR Z 24-70mm",
            3200,
            "2026:04:02 21:10:00",
            1,
            -1,
            "파랑",
            "night, city",
            6000,
            4000,
        ),
        (
            "sony_04.arw",
            "SONY A7RV",
            "FE 85mm F1.4 GM",
            200,
            "2026:04:10 09:00:00",
            4,
            1,
            "초록",
            "portrait, park",
            5000,
            5000,
        ),
    ];
    let library = dir.join("Library");
    let catalog = Catalog::new(&library).unwrap();
    for (file, camera, lens, iso, date, rating, flag, label, keywords, w, h) in files {
        let path = source.join(file);
        std::fs::write(&path, b"stub").unwrap();
        let meta = json!({
            "camera": camera,
            "lens": lens,
            "iso": iso,
            "DateTimeOriginal": date,
            "width": w,
            "height": h,
        });
        let id = catalog.add(&path.to_string_lossy(), None, Some(&meta), false).unwrap();
        catalog.update_many(&[id], "rating", &json!(rating)).unwrap();
        catalog.update_many(&[id], "flag", &json!(flag)).unwrap();
        catalog.update_many(&[id], "label", &json!(label)).unwrap();
        let mut kw_fields = serde_json::Map::new();
        kw_fields.insert("keywords".into(), json!(keywords));
        catalog.update(id, &kw_fields).unwrap();
    }
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let cx = AppContext::new(&egui::Context::default(), Box::<TestCard>::default(), Box::new(doc));
    (library, cx)
}

fn names(cx: &mut AppContext) -> Vec<String> {
    cx.doc.refresh().unwrap();
    cx.doc.photos().iter().map(|p| p.name.clone()).collect()
}

#[test]
fn inline_attribute_filters_match_flags_ratings_labels_and_orientation() {
    let (_lib, mut cx) = build_catalog("filter-bar-attrs");
    assert_eq!(names(&mut cx).len(), 4);

    // Single flag: Picked (1)
    cx.state::<FilterBarState>().flags.insert(1);
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["canon_01.cr3", "sony_04.arw"]);

    // Multi-flag OR: Picked (1) OR Rejected (-1)
    cx.state::<FilterBarState>().flags.insert(-1);
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["canon_01.cr3", "nikon_03.nef", "sony_04.arw"]);

    // Rating >= 4 combined with flags
    {
        let st = cx.state::<FilterBarState>();
        st.rating = Some(4);
        st.rating_op = RatingOp::AtLeast;
    }
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["canon_01.cr3", "sony_04.arw"]);

    // Rating == 3 alone
    filter_bar::clear(&mut cx);
    {
        let st = cx.state::<FilterBarState>();
        st.rating = Some(3);
        st.rating_op = RatingOp::Equal;
    }
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["fuji_02.raf"]);

    // Multi-colour label OR: 빨강 OR 파랑
    filter_bar::clear(&mut cx);
    {
        let st = cx.state::<FilterBarState>();
        st.labels.insert("빨강".into());
        st.labels.insert("파랑".into());
    }
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["canon_01.cr3", "nikon_03.nef"]);

    // Orientation: portrait & square
    filter_bar::clear(&mut cx);
    cx.state::<FilterBarState>().orientation = "portrait".into();
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["fuji_02.raf"]);

    cx.state::<FilterBarState>().orientation = "square".into();
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["sony_04.arw"]);
}

#[test]
fn inline_text_and_metadata_facets_filter_catalog() {
    let (lib, mut cx) = build_catalog("filter-bar-meta");

    // Facets scan finds all cameras, lenses, dates, and extensions with counts.
    let facets = filter_bar::scan_catalog_facets(&lib).unwrap();
    assert_eq!(facets.cameras.len(), 4);
    assert_eq!(facets.lenses.len(), 4);
    assert_eq!(facets.dates, vec![("2026-04".to_owned(), 2), ("2026-03".to_owned(), 2)]);
    assert_eq!(facets.extensions.len(), 4);

    // Date facet filter
    cx.state::<FilterBarState>().date = "2026-04".into();
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["nikon_03.nef", "sony_04.arw"]);

    // Camera + ISO filter
    filter_bar::clear(&mut cx);
    cx.state::<FilterBarState>().iso = IsoRange::High;
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["nikon_03.nef"]);

    // Extension filter
    filter_bar::clear(&mut cx);
    cx.state::<FilterBarState>().extension = "RAF".into();
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["fuji_02.raf"]);

    // Text filter on specific field (Keywords)
    filter_bar::clear(&mut cx);
    {
        let st = cx.state::<FilterBarState>();
        st.text_field = TextField::Keywords;
        st.text_query = "portrait".into();
    }
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["canon_01.cr3", "sony_04.arw"]);

    // Text filter on Any field syncs Query.search and cx.search
    filter_bar::clear(&mut cx);
    {
        let st = cx.state::<FilterBarState>();
        st.text_field = TextField::Any;
        st.text_query = "seoul".into();
    }
    filter_bar::apply(&mut cx);
    assert_eq!(names(&mut cx), vec!["fuji_02.raf"]);
}

#[test]
fn filter_bar_shortcuts_and_rendering_work_in_both_languages() {
    let _turn = common::language_lock();
    let dir = common::temp_dir("filter-bar-ui");
    std::fs::create_dir_all(dir.join("source")).unwrap();
    let photos = common::eight_photos(&dir.join("source"))[..4].to_vec();
    let library = dir.join("Library");
    for lang in [Language::Korean, Language::English] {
        grainy_i18n::set_language(lang);
        let library = library.clone();
        let photos = photos.clone();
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
                if app.document().is_empty() {
                    app.open_paths(photos);
                }
                app.set_mode(Mode::Library);
                app
            });
        common::snapshot::settle(&mut harness);

        // Ctrl+F opens Text tab in Library.
        harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
        harness.run_steps(3);
        assert_eq!(harness.state().cx.state_ref::<FilterBarState>().map(|s| s.tab), Some(Tab::Text));

        // Open Attribute tab and Metadata tab cleanly without panicking.
        harness.state_mut().cx.state::<FilterBarState>().tab = Tab::Attribute;
        harness.run_steps(3);
        harness.state_mut().cx.state::<FilterBarState>().tab = Tab::Metadata;
        common::snapshot::settle(&mut harness);
        assert!(!harness.state().cx.state_ref::<FilterBarState>().unwrap().facets.extensions.is_empty());

        // Ctrl+L toggles active filter criteria off and back on.
        {
            let cx = &mut harness.state_mut().cx;
            cx.state::<FilterBarState>().rating = Some(5);
            filter_bar::apply(cx);
        }
        common::snapshot::settle(&mut harness);
        assert_eq!(harness.state().document().len(), 0);

        harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        common::snapshot::settle(&mut harness);
        assert_eq!(harness.state().document().len(), 4);

        harness.key_press_modifiers(Modifiers::COMMAND, Key::L);
        common::snapshot::settle(&mut harness);
        assert_eq!(harness.state().document().len(), 0);

        filter_bar::clear(&mut harness.state_mut().cx);
        common::snapshot::settle(&mut harness);
        assert_eq!(harness.state().document().len(), 4);
    }
    grainy_i18n::set_language(Language::Korean);
}
