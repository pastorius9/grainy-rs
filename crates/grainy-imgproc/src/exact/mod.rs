//! AVX2 arithmetic measured by the detail and sky primitive goldens.
pub(crate) mod area;
pub(crate) mod bilateral;
pub(crate) mod deriv;
pub(crate) mod scaled_deriv;
mod sep;
use grainy_core::Image;
use ndarray::Array3;
/// A contiguous float32 image of `cn` interleaved channels (a numpy array's memory layout).
#[derive(Clone, Debug)]
pub(crate) struct Mat {
    pub h: usize,
    pub w: usize,
    pub cn: usize,
    pub data: Vec<f32>,
}
impl Mat {
    pub fn zeros(h: usize, w: usize, cn: usize) -> Self {
        Self { h, w, cn, data: vec![0.0; h * w * cn] }
    }

    pub fn row(&self, y: usize) -> &[f32] {
        let width = self.w * self.cn;
        &self.data[y * width..(y + 1) * width]
    }

    pub fn from_image(a: &Image) -> Self {
        let (h, w, cn) = a.dim();
        Self { h, w, cn, data: a.iter().copied().collect() }
    }

    pub fn into_image(self) -> Image {
        Array3::from_shape_vec((self.h, self.w, self.cn), self.data).unwrap_or_else(|_| Array3::zeros((0, 0, 0)))
    }
}

/// OpenCV's `borderInterpolate` for `BORDER_REFLECT_101` (`gfedcb|abcdefgh|gfedcba`).
pub(crate) fn reflect101(mut p: isize, len: usize) -> usize {
    let len = len as isize;
    if len <= 1 {
        return 0;
    }
    while p < 0 || p >= len {
        p = if p < 0 { -p } else { 2 * len - 2 - p };
    }
    p as usize
}
pub(crate) fn separable_slice(src: &[f32], h: usize, w: usize, cn: usize, x: &[f32], y: &[f32]) -> Vec<f32> {
    let rows = if x.len() == 1 {
        let kx = x[0];
        src.iter().map(|&v| v * kx).collect()
    } else {
        sep::row_pass_slice(src, h, w, cn, x)
    };
    if y.len() == 1 {
        let ky = y[0];
        let mut a = rows;
        for v in &mut a {
            *v *= ky;
        }
        a
    } else {
        sep::column_pass_slice(&rows, h, w, cn, y)
    }
}
