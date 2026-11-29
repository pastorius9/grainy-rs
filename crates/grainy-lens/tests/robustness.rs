use grainy_geometry::{LensFlags, LensModel, LensRequest};
use grainy_lens::{saved_lens, Database, ProfileModel};
use ndarray::Array3;
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn deeply_nested_lens_xml_is_rejected_without_stack_overflow() {
    let depth = 5000;
    let mut xml = String::from("<lensdatabase version=\"2\"><lens><maker>T</maker><model>M</model><mount>X</mount>");
    for _ in 0..depth {
        xml.push_str("<a>");
    }
    for _ in 0..depth {
        xml.push_str("</a>");
    }
    xml.push_str("</lens></lensdatabase>");
    let start = Instant::now();
    assert!(Database::from_xml(&xml, "deep.xml").is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn inverted_and_overflowing_focal_bounds_and_extreme_aspect_are_handled() {
    let inverted = "<lensdatabase version=\"2\"><lens><maker>T</maker><model>T 100-50mm</model><mount>X</mount><focal min=\"100\" max=\"50\"/></lens></lensdatabase>";
    let lens = saved_lens(inverted).unwrap();
    assert!(lens.min_focal <= lens.max_focal);
    assert!(lens.min_focal.is_finite() && lens.max_focal.is_finite());

    let inf_name = "<lensdatabase version=\"2\"><lens><maker>T</maker><model>T 99999999999999999999999999999999999999999mm</model><mount>X</mount></lens></lensdatabase>";
    let lens2 = saved_lens(inf_name).unwrap();
    assert!(lens2.min_focal.is_finite() && lens2.max_focal.is_finite());

    let extreme_aspect = "<lensdatabase version=\"2\"><lens><maker>T</maker><model>T 50mm</model><mount>X</mount><aspect-ratio>1e20:1</aspect-ratio></lens></lensdatabase>";
    assert!(saved_lens(extreme_aspect).is_err());
}

#[test]
fn zero_aperture_vignetting_and_zero_polynomial_never_produce_nan() {
    let xml = concat!(
        "<lensdatabase version=\"2\"><lens><maker>T</maker><model>T 50mm</model><mount>X</mount><cropfactor>1</cropfactor>",
        "<calibration>",
        "<vignetting model=\"pa\" focal=\"50\" aperture=\"0\" distance=\"0\" k1=\"-1\" k2=\"0\" k3=\"0\"/>",
        "<vignetting model=\"pa\" focal=\"50\" aperture=\"2.8\" distance=\"10\" k1=\"-10\" k2=\"0\" k3=\"0\"/>",
        "</calibration></lens></lensdatabase>"
    );
    let profile = json!({"xml": xml});
    let model = ProfileModel::from_profile(&profile).unwrap();
    let req = LensRequest {
        profile,
        width: 16,
        height: 16,
        crop: 1.0,
        focal: 50.0,
        aperture: 2.8,
        distance: 10.0,
        scale: 1.0,
        flags: LensFlags { distortion: false, tca: false, vignetting: true, scale: false },
    };
    let mut pixels = Array3::from_elem((16, 16, 3), 0.5f32);
    let _ = model.apply_color(&req, &mut pixels).unwrap();
    assert!(pixels.iter().all(|v| v.is_finite()), "vignetting must never produce NaN/Inf");
}

#[test]
fn fuzz_corrupted_lens_xml_fails_cleanly() {
    let valid = concat!(
        "<lensdatabase version=\"2\"><camera><maker>C</maker><model>M</model><mount>X</mount><cropfactor>1.5</cropfactor></camera>",
        "<lens><maker>C</maker><model>C 24-70mm f/2.8</model><mount>X</mount><cropfactor>1.5</cropfactor>",
        "<calibration><distortion model=\"poly3\" focal=\"24\" k1=\"-0.02\"/>",
        "<vignetting model=\"pa\" focal=\"24\" aperture=\"2.8\" distance=\"10\" k1=\"-0.3\" k2=\"0.1\" k3=\"0\"/>",
        "</calibration></lens></lensdatabase>"
    );
    let mut seed: u64 = 0x1e05_f00d_cafe_1234;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let start = Instant::now();
    for cut in (0..=valid.len()).step_by(9) {
        let _ = Database::from_xml(&valid[..cut], "fuzz.xml");
    }
    let bytes = valid.as_bytes();
    for _ in 0..150 {
        let mut mutated = bytes.to_vec();
        for _ in 0..(1 + next() % 6) {
            let idx = (next() as usize) % mutated.len();
            mutated[idx] = (next() & 0x7f) as u8;
        }
        if let Ok(text) = std::str::from_utf8(&mutated) {
            let _ = Database::from_xml(text, "fuzz.xml");
        }
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}
