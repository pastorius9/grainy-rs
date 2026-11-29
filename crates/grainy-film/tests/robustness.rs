use grainy_core::Settings;
use grainy_film::{find, light, negative, Dyes, Found, Stock};
use ndarray::{Array2, Array3};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn huge_film_look_query_does_not_hang_fuzzy_matcher() {
    let huge = "a".repeat(200_000);
    let start = Instant::now();
    assert_eq!(find(Some(&huge)), Found::Suggestions(Vec::new()));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn invalid_lights_singular_dyes_and_non_finite_stock_fail_cleanly() {
    let huge_d = format!("D{}", "9".repeat(400));
    for bad in ["0K", "-100K", "NaNK", "infK", "D0", huge_d.as_str()] {
        assert!(light(bad).is_err(), "expected error for light {bad}");
    }
    let bad_dyes = json!({
        "c": [[400.0, 0.0], [700.0, 0.0]],
        "m": [[400.0, 0.0], [700.0, 0.0]],
        "y": [[400.0, 0.0], [700.0, 0.0]]
    });
    assert!(Dyes::new(&bad_dyes, [0.0, 0.0, 0.0], "D50").is_err());

    let bad_stock = json!({
        "id": "bad",
        "kind": "colour-slide",
        "log_h_ref": null,
        "curves": {"r": [[0.0, 0.0]], "g": [[0.0, 0.0]], "b": [[0.0, 0.0]]},
        "dyes": bad_dyes
    });
    assert!(Stock::new(bad_stock, None).is_err());
}

#[test]
fn negative_handles_extreme_rotation_empty_narrow_images_and_bad_settings() {
    let mut s = grainy_core::defaults();
    s.set("rotation", i64::MIN);
    let img = Array3::from_elem((8, 8, 3), 0.25f32);
    let measured = negative::measured(&img, &s).unwrap();
    assert_eq!(measured.dim().2, 3);

    let mono = Array3::from_elem((8, 8, 1), 0.5f32);
    let (base, peak) = negative::analyse(&mono);
    assert!(base.iter().all(|v| v.is_finite() && *v > 0.0));
    assert!(peak.iter().all(|v| v.is_finite() && *v > 0.0));
    let _ = negative::base_from(&mono);

    let empty = Array2::<f32>::zeros((0, 3));
    let placed = negative::placed(&Settings::from_value(json!({})).unwrap(), empty.view(), [0.5; 3], [0.1; 3]);
    assert!(placed.f64("negative_density").is_finite());

    let mut bad = grainy_core::defaults();
    bad.set("negative", true);
    bad.set("negative_base", json!([0.0, -1.0, 0.5]));
    bad.set("negative_peak", json!([0.1, 0.1, 0.1]));
    assert!(!negative::enabled(&bad));
    let out = negative::apply(&img, &bad);
    assert!(out.iter().all(|v| v.is_finite()));
}
