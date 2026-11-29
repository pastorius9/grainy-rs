//! Compare the export shortcut with each stage evaluated in full, before quantization.
use grainy_core::Image;
use grainy_engine::{develop, develop_cached, working_settings, CameraSource, DevelopmentCache, Options, Output};
use grainy_raw::{proraw::ProfileGainTableMap, rawcolor::CameraInfo};
use grainy_testkit::Case;
use serde_json::{json, Value};

fn full_develop(camera: &CameraSource, edit: &Value) -> Image {
    let s = working_settings(edit.as_object().unwrap());
    let linear = grainy_raw::rawcolor::develop_camera(camera, &s).unwrap();
    let stock = |band: ndarray::ArrayView3<'_, f32>| {
        grainy_film::render(
            &band.to_owned(),
            s.str("film_look"),
            grainy_film::WorkingSpace::from_setting(s.str("working_space")),
        )
        .unwrap()
    };
    let film: Option<grainy_tone::FilmRender<'_>> = grainy_film::active(&s).then_some(&stock);
    let toned = grainy_tone::develop_tone_pixels(linear.view(), &s, None, 0, film).unwrap();
    let colored = grainy_colorgrade::develop_color(&toned, &s).unwrap();
    let mut result = grainy_detail::develop_detail(&colored, &s, 1.).unwrap();
    grainy_color::clip01_in_place(&mut result);
    result
}

#[test]
fn export_matches_full_stages_for_every_extended_edit() {
    let fixture = Case::open("engine", "camera_dcp3");
    let mut info: CameraInfo = serde_json::from_value(fixture.json()["info"].clone()).unwrap();
    // Use a DCP with a different tone curve from the embedded calibration, so Amount changes pixels.
    let profile = Case::open("raw", "profile_synthetic_dual");
    let dcp = &profile.json()["record"];
    info.metadata.insert("unique_camera".into(), dcp["camera"].clone());
    info.base_profile.as_mut().unwrap().gain_map = Some(ProfileGainTableMap {
        map_points_h: 2,
        map_points_v: 1,
        map_points_n: 1,
        map_spacing_h: 0.5,
        map_spacing_v: 1.,
        map_origin_h: 0.,
        map_origin_v: 0.,
        map_input_weights: [0.2, 0.6, 0.2, 0., 0.],
        table: vec![1.2, 1.6],
    });
    let camera = CameraSource::new(fixture.array("camera"), info).unwrap();
    assert!(grainy_engine::files::Photo::Camera(Box::new(camera.clone())).has_spatial_gain_map());
    let cube = json!({"cube": "LUT_3D_SIZE 2\n0 0 0\n0.5 0 0\n0 1 0\n0.5 1 0\n0 0 1\n0.5 0 1\n0 1 1\n0.5 1 1\n"});
    let base = json!({});
    let cases = [
        ("creative_profile", base.clone(), cube.clone()),
        ("profile_amount", json!({"creative_profile":cube}), json!(45)),
        ("shadows_tint", base.clone(), json!(-40)),
        ("bw_mix", json!({"monochrome":true}), json!([50, 20, -10, 30, 40, -20, 10, 60])),
        ("film_preset_amount", json!({"film_look":"kodak-portra-400","film_strength":90}), json!(160)),
        ("embedded_gain_map", base, json!(true)),
        ("dcp_amount", json!({"dcp_profile":dcp}), json!(45)),
    ];
    let mut covered: Vec<_> = cases.iter().map(|case| case.0).collect();
    let mut keys = grainy_core::settings::OPTIONAL_KEYS.to_vec();
    covered.sort_unstable();
    keys.sort_unstable();
    assert_eq!(covered, keys);
    let options = Options { output: Output::Working, ..Default::default() };
    for (key, mut edit, value) in cases {
        edit["raw_mode"] = json!("as_shot");
        let before = full_develop(&camera, &edit);
        let mut cache = DevelopmentCache::default();
        develop_cached(&camera, edit.as_object().unwrap(), &options, &mut cache, 1).unwrap();
        edit[key] = value;
        let settings = working_settings(edit.as_object().unwrap());
        assert!(settings.has_extended_edits(), "non-default {key}");
        assert!(!grainy_colorgrade::is_identity(&settings).unwrap(), "shortcut for {key}");
        let expected = full_develop(&camera, &edit);
        assert!(before != expected, "{key} must exercise a visible change");
        let exported = develop(&camera, edit.as_object().unwrap(), &options).unwrap();
        assert_eq!(exported, expected, "{key}");
        let cached = develop_cached(&camera, edit.as_object().unwrap(), &options, &mut cache, 1).unwrap();
        assert_eq!(cached, expected, "cached {key}");
    }
}
