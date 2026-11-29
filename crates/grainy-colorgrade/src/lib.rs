//! The colour stage of Grainy's develop: everything `luma/engine.py _develop_color` does to the tone stage's
//! result (saturation, vibrance, the colour mixer, channel and parametric curves, calibration, point colours,
//! colour grading, the camera matrix and the photo filter), and the Auto Color analysis.
//!
//! The maths is the oracle's float32 numpy/OpenCV code, ported operation by operation (see `convert` for the
//! OpenCV HLS details).

pub mod auto_color;
pub mod convert;
pub mod lut;
pub mod params;
pub mod photo_filter;
pub mod point_color;
pub mod tools;

use grainy_core::{Image, Settings};

pub use params::ColorParams;
pub use point_color::PointHook;
pub use tools::{color_tools, develop_color_mix, mix_hsl, mix_hsv};

/// Errors of the colour stage.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A setting of the wrong shape or kind.
    #[error("setting `{key}` has an unexpected value: {found}")]
    BadValue { key: String, found: String },
    /// A point colour the oracle rejects (its message).
    #[error("{0}")]
    InvalidPoint(&'static str),
    /// An image that is not H×W×3.
    #[error("the colour stage needs an H×W×3 image, got {0:?}")]
    BadImage(Vec<usize>),
}

/// Result of the colour stage.
pub type Result<T> = std::result::Result<T, Error>;

/// Returns `true` when the colour stage only clips values to `[0, 1]` (no saturation, vibrance,
/// mixer, curves, calibration, point colour, grading, camera matrix, HDR wrapper, or photo filter).
pub fn is_identity(s: &Settings) -> Result<bool> {
    let params = ColorParams::from_settings(s)?;
    Ok(!s.has_extended_edits()
        && !params.hdr
        && !s.bool("photo_filter_enabled")
        && params.saturation == 0.0
        && params.vibrance == 0.0
        && !params::any_set(&params.hsl)
        && params.rgb_curves.iter().take(3).all(|p| tools::ChannelCurve::new(p).is_none())
        && !params.parametric.iter().any(|&v| v != 0.0)
        && !params::any_set(&params.calibration)
        && params.point_colors.is_empty()
        && !params::any_set(&params.grading)
        && params.camera_matrix.is_none())
}

/// Port of `luma/engine.py _develop_color` (CPU path) for normalized settings.
pub fn develop_color(image: &Image, s: &Settings) -> Result<Image> {
    develop_color_with(image, s, None)
}

/// [`develop_color`] with the point-colour picker hook (`on_point_input`).
pub fn develop_color_with(image: &Image, s: &Settings, on_point_input: Option<PointHook<'_>>) -> Result<Image> {
    if image.dim().2 != 3 {
        return Err(Error::BadImage(image.shape().to_vec()));
    }
    let params = ColorParams::from_settings(s)?;
    if params.hdr {
        let mut bounded_settings = s.clone();
        bounded_settings.set("hdr", false);
        return color_operation(image, |bounded| develop_color_with(bounded, &bounded_settings, on_point_input));
    }
    let mixed = if params.saturation != 0.0 || params.vibrance != 0.0 || params::any_set(&params.hsl) {
        Some(develop_color_mix(image, &params))
    } else {
        None
    };
    let a = color_tools(mixed.as_ref().unwrap_or(image), &params, on_point_input)?;
    let mut a = if s.bool("photo_filter_enabled") { photo_filter::apply(&a, s) } else { a };
    let tint = s.f32("shadows_tint") * 0.01;
    if tint != 0. {
        use ndarray::{Axis, Zip};
        Zip::from(a.lanes_mut(Axis(2))).par_for_each(|mut p| {
            let y = ((p[0] * 0.2126 + p[1] * 0.7152) + p[2] * 0.0722).clamp(0., 1.);
            let delta = tint * y * (1. - y) * (1. - y);
            p[0] += delta;
            p[1] -= delta * 0.3982;
            p[2] += delta;
        });
    }
    if let Some((lut, amount)) = lut::active(s)? {
        use ndarray::{Axis, Zip};
        Zip::from(a.lanes_mut(Axis(2))).par_for_each(|mut pixel| {
            let input = [pixel[0], pixel[1], pixel[2]];
            let mapped = lut.sample(input);
            for c in 0..3 {
                pixel[c] = input[c] + (mapped[c] - input[c]) * amount;
            }
        });
    }
    Ok(a)
}

/// Port of `luma/hdr.py color_operation`: runs a bounded colour operation on pixels divided by their per-pixel
/// gain `max(1, max channel)` and multiplies the gain back.
pub fn color_operation<F>(pixels: &Image, operation: F) -> Result<Image>
where
    F: FnOnce(&Image) -> Result<Image>,
{
    let gain = |p: &[f32]| {
        let m = convert::np_max(convert::np_max(p[0], p[1]), p[2]);
        convert::np_max(1.0, m)
    };
    let bounded = tools::per_pixel(pixels, |_, _, p| {
        let g = gain(&p);
        [p[0] / g, p[1] / g, p[2] / g]
    });
    let mut out = operation(&bounded)?;
    ndarray::Zip::from(out.lanes_mut(ndarray::Axis(2))).and(pixels.lanes(ndarray::Axis(2))).par_for_each(|mut o, p| {
        let g = gain(&[p[0], p[1], p[2]]);
        for c in 0..3 {
            o[c] *= g;
        }
    });
    Ok(out)
}
