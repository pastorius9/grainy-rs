//! Compare the actual GPU colour pass with the reference on independently varying RGB values.
use grainy_core::{defaults, Image};
use grainy_gpu::{AdapterKind, Gpu};
use serde_json::json;

#[test]
fn cube_amount_matches_reference_at_each_endpoint_and_between_nodes() {
    let Some(gpu) = Gpu::with_adapter(AdapterKind::Hardware).unwrap() else { return };
    let image = Image::from_shape_fn((9, 15, 3), |(y, x, c)| ((y * 17 + x * 11 + c * 23) % 101) as f32 / 100.);
    let mut edits = defaults();
    edits.set(
        "creative_profile",
        json!({"name":"Swap red and blue",
        "cube":"LUT_3D_SIZE 2\n0 0 0\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1"}),
    );
    for amount in [0., 50., 100., 200.] {
        edits.set("profile_amount", amount);
        let cpu = grainy_colorgrade::develop_color(&image, &edits).unwrap();
        let device = gpu.color(&image, &edits).unwrap().expect("GPU LUT");
        grainy_testkit::assert_close(&device, &cpu, 1e-6, "cube amount");
        for c in 0..3 {
            let a = image[[3, 4, c]];
            let expected = a + (image[[3, 4, 2 - c]] - a) * (amount as f32 / 100.);
            assert!((cpu[[3, 4, c]] - expected).abs() < 1e-6);
        }
    }
}
