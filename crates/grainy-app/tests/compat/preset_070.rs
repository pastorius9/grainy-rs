//! Offline interoperability driver. Build this file as a grainy-service example
//! in an archive of v0.7.0, then point GRAINY_TEST_PRESET_070 at the executable
//! when running catalog_round_trip_with_070_presets on the current version.

use grainy_catalog::Catalog;
use grainy_core::defaults;
use serde_json::{json, Value};
use std::path::Path;

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let folder = Path::new(&args[2]);
    let cat = Catalog::new(folder).unwrap();
    match args[1].as_str() {
        "write" => {
            let mut s = defaults();
            s.set("masks", json!([{"name":"legacy"}]));
            s.set("panels_off", json!(["masks"]));
            s.set("contrast", 27);
            cat.save_preset("legacy", &s).unwrap();
        }
        "read" => {
            let presets = cat.presets().unwrap();
            let source = cat.photo(1).unwrap().unwrap();
            for name in ["new-neither", "new-masks", "new-healing", "new-both"] {
                let preset = &presets[name];
                let result = grainy_service::edits::preset_settings(
                    preset,
                    &source["settings"],
                    &source,
                    &grainy_service::Plain,
                )
                .unwrap();
                for key in ["masks", "retouch", "panels_off"] {
                    assert_eq!(result[key], preset[key], "{name} {key}");
                }
                assert_eq!(
                    result["masks"].as_array().unwrap().is_empty(),
                    matches!(name, "new-neither" | "new-healing")
                );
                assert_eq!(
                    result["retouch"].as_array().unwrap().is_empty(),
                    matches!(name, "new-neither" | "new-masks")
                );
                if name == "new-neither" {
                    cat.set_settings(1, &grainy_catalog::settings(&result).unwrap()).unwrap();
                }
            }
            assert_eq!(cat.photo(1).unwrap().unwrap()["settings"]["masks"], Value::Array(vec![]));
        }
        _ => panic!(),
    }
}
