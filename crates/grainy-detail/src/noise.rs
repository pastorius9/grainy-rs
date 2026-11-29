//! Noise reduction, ported from luma/processing.py: colour noise (`chroma_guided`, a colour-guided filter of a*
//! and b*) and luminance noise (`luma_wavelet` for `detail_version` 3, `luma_noise_reduction` for 1 and 2), with
//! their parameters and the wavelet's measured noise profiles. All float32 like the oracle, with the OpenCV
//! filters ported in `crate::cv`.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;

use grainy_core::{Image, Plane};
use grainy_imgproc::{
    box_filter_into, box_filter_slice_into, median5_row_channel, median_blur5_into, Border, BoxFilterScratch,
    Median5RowScratch, StreamingBoxFilter,
};
use grainy_tone::interp::interp;
use ndarray::Zip;
use rayon::prelude::*;

use crate::cv::{self, Mat};
use crate::np;

const CHUNK_PX: usize = 65536;

#[derive(Default)]
struct FullChromaScratch {
    guide: Vec<f32>,
    means: Vec<f32>,
    inv_lo: Vec<f32>,
    inv_hi: Vec<f32>,
    buf4_a: Vec<f32>,
    buf4_b: Vec<f32>,
    box_scratch: BoxFilterScratch,
}

#[derive(Default)]
struct StreamingChromaScratch {
    median_scratch: Median5RowScratch,
    ma_row: Vec<f32>,
    mb_row: Vec<f32>,
    guide_ring: Vec<f32>,
    means_row: Vec<f32>,
    cov4_row: Vec<f32>,
    cov2_row: Vec<f32>,
    gp4_a_row: Vec<f32>,
    gp4_b_row: Vec<f32>,
    kb4_a_row: Vec<f32>,
    kb4_b_row: Vec<f32>,
    box_means: StreamingBoxFilter,
    box_cov4: StreamingBoxFilter,
    box_cov2: StreamingBoxFilter,
    box_gp4_a: StreamingBoxFilter,
    box_gp4_b: StreamingBoxFilter,
    box_kb4_a: StreamingBoxFilter,
    box_kb4_b: StreamingBoxFilter,
}

thread_local! {
    static BATCH_DEPTH: Cell<usize> = const { Cell::new(0) };
    static BATCH_SCRATCH: RefCell<Option<StreamingChromaScratch>> = const { RefCell::new(None) };
}

/// RAII guard that enables thread-local scratch buffer reuse inside [`chroma_guided`] across
/// consecutive photos on a batch export worker thread, and releases all cached buffers when dropped.
pub struct BatchScratchGuard {
    _not_send: PhantomData<*mut ()>,
}

impl BatchScratchGuard {
    /// Enable per-thread `chroma_guided` scratch reuse on the current thread until the guard drops.
    pub fn enter() -> Self {
        BATCH_DEPTH.with(|d| d.set(d.get() + 1));
        Self { _not_send: PhantomData }
    }
}

impl Drop for BatchScratchGuard {
    fn drop(&mut self) {
        let next = BATCH_DEPTH.with(|d| {
            let v = d.get().saturating_sub(1);
            d.set(v);
            v
        });
        if next == 0 {
            BATCH_SCRATCH.with(|s| {
                s.borrow_mut().take();
            });
        }
    }
}

/// Levels of the à trous wavelet (`WAVELET_LEVELS`).
pub const WAVELET_LEVELS: usize = 5;
/// Finest levels whose noise is measured; coarser ones halve per level (`WAVELET_ESTIMATED`).
pub const WAVELET_ESTIMATED: usize = 3;
/// Brightness bins of the noise profile, L* 0..100 (`WAVELET_BINS`).
pub const WAVELET_BINS: usize = 8;
/// B3-spline taps (`_B3`: `[1, 4, 6, 4, 1] / 16` in float32).
pub const B3: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];

/// Port of luma/processing.py `wavelet_kernel`: the B3-spline taps of an à trous level with `2^level - 1` zeros
/// between them (`4·2^level + 1` taps).
pub fn wavelet_kernel(level: u32) -> Vec<f32> {
    let step = 1usize << level;
    let mut k = vec![0f32; 4 * step + 1];
    for (i, &b) in B3.iter().enumerate() {
        k[i * step] = b;
    }
    k
}

/// Port of luma/processing.py `_atrous_smooth`: `cv2.sepFilter2D` of the plane with the level's kernel on both
/// axes (reflect-101).
pub fn atrous_smooth(x: &Plane, level: u32) -> Plane {
    let k = wavelet_kernel(level);
    grainy_imgproc::sep_filter_2d(x, &k, &k, None, 0.0, Border::Reflect101).unwrap_or_else(|_| x.clone())
}

/// Port of luma/processing.py `_box`: `cv2.boxFilter` of size `2r+1` (normalized, reflect-101) on every channel.
pub fn box_filter(a: &Image, r: usize) -> Image {
    let k = 2 * r + 1;
    grainy_imgproc::box_filter(a, (k, k), None, true, grainy_imgproc::Border::Reflect101)
        .unwrap_or_else(|_| Mat::from_image(a).into_image())
}

/// Port of luma/processing.py `chroma_guided_params`: (box radius, eps of the L* guide, eps of the chroma guide,
/// blend) for a colour noise reduction `amount` at `pixel_scale`.
pub fn chroma_guided_params(amount: f64, pixel_scale: f64) -> (usize, f32, f32, f32) {
    let s = 2f64.min(0f64.max(amount / 50.0));
    let eps = (0.0005 + 0.02 * s) as f32;
    let r = ((2.0 + 14.0 * s) * pixel_scale).round_ties_even().max(1.0) as usize;
    (r, eps, 8.0 * eps, 1f64.min(2.0 * s) as f32)
}

fn extract_channel(lab_s: &[f32], ch: usize, dst: &mut [f32]) {
    dst.par_chunks_mut(CHUNK_PX).zip(lab_s.par_chunks(CHUNK_PX * 3)).for_each(|(d, l)| {
        for (slot, px) in d.iter_mut().zip(l.as_chunks::<3>().0) {
            *slot = px[ch];
        }
    });
}

fn box_into_1(src: &Plane, dst: &mut Plane, k: usize, scratch: &mut BoxFilterScratch) {
    if let Some(slice) = dst.as_slice_mut() {
        if box_filter_into(src, slice, (k, k), None, true, Border::Reflect101, scratch).is_ok() {
            return;
        }
    }
    *dst = grainy_imgproc::box_filter(src, (k, k), None, true, Border::Reflect101).unwrap_or_else(|_| src.clone());
}

fn ensure_len(buf: &mut Vec<f32>, len: usize) {
    if buf.is_empty() {
        // Use alloc_zeroed so the OS supplies zero pages lazily on parallel worker threads
        // instead of single-threaded memset faulting hundreds of megabytes on the caller.
        *buf = vec![0.0; len];
    } else if buf.len() < len {
        buf.resize(len, 0.0);
    }
}

/// Port of luma/processing.py `chroma_guided`: colour noise reduction of a Lab image in place, a colour-guided
/// filter (He et al.) of a* and b* whose guide is L* and a 5×5 median of a* and b* (all divided by 100).
pub fn chroma_guided(lab: &mut Image, amount: f64, pixel_scale: f64) {
    let _timing = grainy_core::timing::Span::new("detail.chroma_guided");
    let (h, w, _) = lab.dim();
    if h == 0 || w == 0 {
        return;
    }
    if lab.as_slice_mut().is_none() {
        let mut owned = lab.as_standard_layout().into_owned();
        chroma_guided_contiguous(&mut owned, amount, pixel_scale);
        lab.assign(&owned);
        return;
    }
    chroma_guided_contiguous(lab, amount, pixel_scale);
}

fn chroma_guided_contiguous(lab: &mut Image, amount: f64, pixel_scale: f64) {
    let (r, _, _, _) = chroma_guided_params(amount, pixel_scale);
    let k = 2 * r + 1;
    let (h, w, _) = lab.dim();
    let in_batch = BATCH_DEPTH.with(|d| d.get() > 0);
    // Use the 27 MB L3-resident streaming path in batch workers and small pools (eliminating
    // ~17 GB of DRAM traffic and multi-worker cache thrashing); single-photo runs on wide global
    // pools use the parallel full-frame AVX2 path for lowest single-image latency.
    if r >= 2 && h > 2 * k + 4 && w >= 4 && (in_batch || rayon::current_num_threads() <= 4) {
        if in_batch {
            BATCH_SCRATCH.with(|cell| {
                let mut slot = cell.borrow_mut();
                let scratch = slot.get_or_insert_with(StreamingChromaScratch::default);
                chroma_guided_streaming(lab, amount, pixel_scale, scratch);
            });
        } else {
            let mut scratch = StreamingChromaScratch::default();
            chroma_guided_streaming(lab, amount, pixel_scale, &mut scratch);
        }
    } else {
        let mut scratch = FullChromaScratch::default();
        chroma_guided_full(lab, amount, pixel_scale, &mut scratch);
    }
}

/// Row-streaming color-guided chroma denoiser: keeps all 7 box filters and guide/covariance state
/// in ~27 MB of L3-resident ring buffers (vs. ~1.94 GB full-frame intermediates), executing the
/// exact same float32/float64 operations in the exact same row order as [`chroma_guided_full`].
fn chroma_guided_streaming(lab: &mut Image, amount: f64, pixel_scale: f64, s: &mut StreamingChromaScratch) {
    let (r, eps, chroma_eps, blend) = chroma_guided_params(amount, pixel_scale);
    let k = 2 * r + 1;
    let (h, w, _) = lab.dim();
    let w2 = w * 2;
    let w3 = w * 3;
    let w4 = w * 4;
    let hundred = 100f32;
    let guide_ring_rows = 2 * r + 2;

    ensure_len(&mut s.ma_row, w);
    ensure_len(&mut s.mb_row, w);
    ensure_len(&mut s.guide_ring, guide_ring_rows * w3);
    ensure_len(&mut s.means_row, w3);
    ensure_len(&mut s.cov4_row, w4);
    ensure_len(&mut s.cov2_row, w2);
    ensure_len(&mut s.gp4_a_row, w4);
    ensure_len(&mut s.gp4_b_row, w4);
    ensure_len(&mut s.kb4_a_row, w4);
    ensure_len(&mut s.kb4_b_row, w4);

    s.box_means.reset(h, w, 3, k).expect("streaming box_means");
    s.box_cov4.reset(h, w, 4, k).expect("streaming box_cov4");
    s.box_cov2.reset(h, w, 2, k).expect("streaming box_cov2");
    s.box_gp4_a.reset(h, w, 4, k).expect("streaming box_gp4_a");
    s.box_gp4_b.reset(h, w, 4, k).expect("streaming box_gp4_b");
    s.box_kb4_a.reset(h, w, 4, k).expect("streaming box_kb4_a");
    s.box_kb4_b.reset(h, w, 4, k).expect("streaming box_kb4_b");

    let ma_row = &mut s.ma_row[..w];
    let mb_row = &mut s.mb_row[..w];
    let guide_ring = &mut s.guide_ring[..guide_ring_rows * w3];
    let means_row = &mut s.means_row[..w3];
    let cov4_row = &mut s.cov4_row[..w4];
    let cov2_row = &mut s.cov2_row[..w2];
    let gp4_a_row = &mut s.gp4_a_row[..w4];
    let gp4_b_row = &mut s.gp4_b_row[..w4];
    let kb4_a_row = &mut s.kb4_a_row[..w4];
    let kb4_b_row = &mut s.kb4_b_row[..w4];

    let lab_s = lab.as_slice_mut().expect("contiguous Lab image");

    for y in 0..h + 2 * r {
        if y < h {
            median5_row_channel(lab_s, ma_row, y, h, w, 3, 1, &mut s.median_scratch);
            median5_row_channel(lab_s, mb_row, y, h, w, 3, 2, &mut s.median_scratch);
            let lab_row = &lab_s[y * w3..(y + 1) * w3];
            let g_slot = (y % guide_ring_rows) * w3;
            let guide_row = &mut guide_ring[g_slot..g_slot + w3];
            for ((((((g, c4), c2), gpa), gpb), l), (&av, &bv)) in guide_row
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(cov4_row.as_chunks_mut::<4>().0.iter_mut())
                .zip(cov2_row.as_chunks_mut::<2>().0.iter_mut())
                .zip(gp4_a_row.as_chunks_mut::<4>().0.iter_mut())
                .zip(gp4_b_row.as_chunks_mut::<4>().0.iter_mut())
                .zip(lab_row.as_chunks::<3>().0)
                .zip(ma_row.iter().zip(mb_row.iter()))
            {
                let g0 = l[0] / hundred;
                let g1 = av / hundred;
                let g2 = bv / hundred;
                g[0] = g0;
                g[1] = g1;
                g[2] = g2;
                c4[0] = g0 * g0;
                c4[1] = g1 * g0;
                c4[2] = g2 * g0;
                c4[3] = g1 * g1;
                c2[0] = g1 * g2;
                c2[1] = g2 * g2;
                let pa = l[1];
                gpa[0] = pa;
                gpa[1] = g0 * pa;
                gpa[2] = g1 * pa;
                gpa[3] = g2 * pa;
                let pb = l[2];
                gpb[0] = pb;
                gpb[1] = g0 * pb;
                gpb[2] = g1 * pb;
                gpb[3] = g2 * pb;
            }
            s.box_means.push_row(guide_row);
            s.box_cov4.push_row(cov4_row);
            s.box_cov2.push_row(cov2_row);
            s.box_gp4_a.push_row(gp4_a_row);
            s.box_gp4_b.push_row(gp4_b_row);
        }

        if y >= r && y - r < h {
            s.box_means.pop_row(means_row);
            s.box_cov4.pop_row(cov4_row);
            s.box_cov2.pop_row(cov2_row);
            s.box_gp4_a.pop_row(gp4_a_row);
            s.box_gp4_b.pop_row(gp4_b_row);
            for ((((((kba, kbb), m), p), q), da), db) in kb4_a_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(kb4_b_row.as_chunks_mut::<4>().0.iter_mut())
                .zip(means_row.as_chunks::<3>().0)
                .zip(cov4_row.as_chunks::<4>().0)
                .zip(cov2_row.as_chunks::<2>().0)
                .zip(gp4_a_row.as_chunks::<4>().0)
                .zip(gp4_b_row.as_chunks::<4>().0)
            {
                let (m0, m1, m2) = (m[0], m[1], m[2]);
                let a11 = p[0] - m0 * m0 + eps;
                let a12 = p[1] - m0 * m1;
                let a13 = p[2] - m0 * m2;
                let a22 = p[3] - m1 * m1 + chroma_eps;
                let a23 = q[0] - m1 * m2;
                let a33 = q[1] - m2 * m2 + chroma_eps;
                let i11 = a22 * a33 - a23 * a23;
                let i12 = a13 * a23 - a12 * a33;
                let i13 = a12 * a23 - a13 * a22;
                let i22 = a11 * a33 - a13 * a13;
                let i23 = a13 * a12 - a11 * a23;
                let i33 = a11 * a22 - a12 * a12;
                let det = a11 * i11 + a12 * i12 + a13 * i13;
                let (l0, l1, l2) = (i11 / det, i12 / det, i13 / det);
                let (h0, h1, h2) = (i22 / det, i23 / det, i33 / det);

                let ca0 = da[1] - m0 * da[0];
                let ca1 = da[2] - m1 * da[0];
                let ca2 = da[3] - m2 * da[0];
                let ka0 = l0 * ca0 + l1 * ca1 + l2 * ca2;
                let ka1 = l1 * ca0 + h0 * ca1 + h1 * ca2;
                let ka2 = l2 * ca0 + h1 * ca1 + h2 * ca2;
                kba[0] = ka0;
                kba[1] = ka1;
                kba[2] = ka2;
                kba[3] = da[0] - (ka0 * m0 + ka1 * m1 + ka2 * m2);

                let cb0 = db[1] - m0 * db[0];
                let cb1 = db[2] - m1 * db[0];
                let cb2 = db[3] - m2 * db[0];
                let kb0 = l0 * cb0 + l1 * cb1 + l2 * cb2;
                let kb1 = l1 * cb0 + h0 * cb1 + h1 * cb2;
                let kb2 = l2 * cb0 + h1 * cb1 + h2 * cb2;
                kbb[0] = kb0;
                kbb[1] = kb1;
                kbb[2] = kb2;
                kbb[3] = db[0] - (kb0 * m0 + kb1 * m1 + kb2 * m2);
            }
            s.box_kb4_a.push_row(kb4_a_row);
            s.box_kb4_b.push_row(kb4_b_row);
        }

        if y >= 2 * r {
            let y2 = y - 2 * r;
            s.box_kb4_a.pop_row(kb4_a_row);
            s.box_kb4_b.pop_row(kb4_b_row);
            let g_slot = (y2 % guide_ring_rows) * w3;
            let guide_row = &guide_ring[g_slot..g_slot + w3];
            let lab_row = &mut lab_s[y2 * w3..(y2 + 1) * w3];
            for (((l, kba), kbb), g) in lab_row
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(kb4_a_row.as_chunks::<4>().0)
                .zip(kb4_b_row.as_chunks::<4>().0)
                .zip(guide_row.as_chunks::<3>().0)
            {
                let (g0, g1, g2) = (g[0], g[1], g[2]);
                let p1 = l[1];
                let q1 = kba[0] * g0 + kba[1] * g1 + kba[2] * g2 + kba[3];
                l[1] = p1 + (q1 - p1) * blend;
                let p2 = l[2];
                let q2 = kbb[0] * g0 + kbb[1] * g1 + kbb[2] * g2 + kbb[3];
                l[2] = p2 + (q2 - p2) * blend;
            }
        }
    }
}

fn chroma_guided_full(lab: &mut Image, amount: f64, pixel_scale: f64, s: &mut FullChromaScratch) {
    let (r, eps, chroma_eps, blend) = chroma_guided_params(amount, pixel_scale);
    let k = 2 * r + 1;
    let (h, w, _) = lab.dim();
    let n = h * w;
    let n2 = n * 2;
    let n3 = n * 3;
    let n4 = n * 4;
    let hundred = 100f32;

    ensure_len(&mut s.guide, n3);
    ensure_len(&mut s.means, n3);
    ensure_len(&mut s.inv_lo, n3);
    ensure_len(&mut s.inv_hi, n3);
    ensure_len(&mut s.buf4_a, n4);
    ensure_len(&mut s.buf4_b, n4);

    let guide = &mut s.guide[..n3];
    let means = &mut s.means[..n3];
    let inv_lo = &mut s.inv_lo[..n3];
    let inv_hi = &mut s.inv_hi[..n3];
    let buf4_a = &mut s.buf4_a[..n4];
    let buf4_b = &mut s.buf4_b[..n4];
    let box_scratch = &mut s.box_scratch;

    {
        let lab_s = lab.as_slice().expect("contiguous Lab image");
        let (p1, rest) = buf4_a.split_at_mut(n);
        let (ma, rest2) = rest.split_at_mut(n);
        let mb = &mut rest2[..n];
        extract_channel(lab_s, 1, p1);
        median_blur5_into(p1, ma, h, w, 1).expect("median_blur5_into a*");
        extract_channel(lab_s, 2, p1);
        median_blur5_into(p1, mb, h, w, 1).expect("median_blur5_into b*");

        guide
            .par_chunks_mut(CHUNK_PX * 3)
            .zip(lab_s.par_chunks(CHUNK_PX * 3))
            .zip(ma.par_chunks(CHUNK_PX))
            .zip(mb.par_chunks(CHUNK_PX))
            .for_each(|(((gd, lb), a), b)| {
                for (((g, l), &av), &bv) in
                    gd.as_chunks_mut::<3>().0.iter_mut().zip(lb.as_chunks::<3>().0).zip(a).zip(b)
                {
                    g[0] = l[0] / hundred;
                    g[1] = av / hundred;
                    g[2] = bv / hundred;
                }
            });
    }

    box_filter_slice_into(guide, means, (h, w, 3), (k, k), None, true, Border::Reflect101, box_scratch)
        .expect("box_filter means");

    // Pack the 6 unique upper-triangular guide products into one 4-ch frame ([g0*g0, g1*g0, g2*g0, g1*g1])
    // and one 2-ch frame ([g1*g2, g2*g2]) in a single pass over `guide`.
    buf4_a
        .par_chunks_mut(CHUNK_PX * 4)
        .zip(inv_lo[..n2].par_chunks_mut(CHUNK_PX * 2))
        .zip(guide.par_chunks(CHUNK_PX * 3))
        .for_each(|((out4, out2), gd)| {
            for ((o4, o2), g) in out4
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(out2.as_chunks_mut::<2>().0.iter_mut())
                .zip(gd.as_chunks::<3>().0)
            {
                o4[0] = g[0] * g[0];
                o4[1] = g[1] * g[0];
                o4[2] = g[2] * g[0];
                o4[3] = g[1] * g[1];
                o2[0] = g[1] * g[2];
                o2[1] = g[2] * g[2];
            }
        });
    box_filter_slice_into(buf4_a, buf4_b, (h, w, 4), (k, k), None, true, Border::Reflect101, box_scratch)
        .expect("box_filter cov4");
    box_filter_slice_into(
        &inv_lo[..n2],
        &mut buf4_a[..n2],
        (h, w, 2),
        (k, k),
        None,
        true,
        Border::Reflect101,
        box_scratch,
    )
    .expect("box_filter cov2");

    // Inverse of the guide's 3×3 covariance (+ eps), stored in inv_lo (i11, i12, i13) and inv_hi (i22, i23, i33).
    inv_lo
        .par_chunks_mut(CHUNK_PX * 3)
        .zip(inv_hi.par_chunks_mut(CHUNK_PX * 3))
        .zip(means.par_chunks(CHUNK_PX * 3))
        .zip(buf4_b.par_chunks(CHUNK_PX * 4))
        .zip(buf4_a[..n2].par_chunks(CHUNK_PX * 2))
        .for_each(|((((lo_c, hi_c), m_c), p_c), q_c)| {
            for ((((lo, hi), m), p), q) in lo_c
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(hi_c.as_chunks_mut::<3>().0.iter_mut())
                .zip(m_c.as_chunks::<3>().0)
                .zip(p_c.as_chunks::<4>().0)
                .zip(q_c.as_chunks::<2>().0)
            {
                let (m0, m1, m2) = (m[0], m[1], m[2]);
                let a11 = p[0] - m0 * m0 + eps;
                let a12 = p[1] - m0 * m1;
                let a13 = p[2] - m0 * m2;
                let a22 = p[3] - m1 * m1 + chroma_eps;
                let a23 = q[0] - m1 * m2;
                let a33 = q[1] - m2 * m2 + chroma_eps;
                let i11 = a22 * a33 - a23 * a23;
                let i12 = a13 * a23 - a12 * a33;
                let i13 = a12 * a23 - a13 * a22;
                let i22 = a11 * a33 - a13 * a13;
                let i23 = a13 * a12 - a11 * a23;
                let i33 = a11 * a22 - a12 * a12;
                let det = a11 * i11 + a12 * i12 + a13 * i13;
                lo[0] = i11 / det;
                lo[1] = i12 / det;
                lo[2] = i13 / det;
                hi[0] = i22 / det;
                hi[1] = i23 / det;
                hi[2] = i33 / det;
            }
        });

    for c in 1..3 {
        {
            let lab_s = lab.as_slice().expect("contiguous Lab");
            buf4_a
                .par_chunks_mut(CHUNK_PX * 4)
                .zip(lab_s.par_chunks(CHUNK_PX * 3))
                .zip(guide.par_chunks(CHUNK_PX * 3))
                .for_each(|((st, lb), gd)| {
                    for ((o, l), g) in
                        st.as_chunks_mut::<4>().0.iter_mut().zip(lb.as_chunks::<3>().0).zip(gd.as_chunks::<3>().0)
                    {
                        let p = l[c];
                        o[0] = p;
                        o[1] = g[0] * p;
                        o[2] = g[1] * p;
                        o[3] = g[2] * p;
                    }
                });
        }
        box_filter_slice_into(buf4_a, buf4_b, (h, w, 4), (k, k), None, true, Border::Reflect101, box_scratch)
            .expect("box_filter gp4");

        // k (channels 0..3) and b (channel 3) packed in one 4-ch frame, then their box means.
        buf4_a
            .par_chunks_mut(CHUNK_PX * 4)
            .zip(buf4_b.par_chunks(CHUNK_PX * 4))
            .zip(means.par_chunks(CHUNK_PX * 3))
            .zip(inv_lo.par_chunks(CHUNK_PX * 3))
            .zip(inv_hi.par_chunks(CHUNK_PX * 3))
            .for_each(|((((kb_c, d_c), m_c), lo_c), hi_c)| {
                for ((((kb, d), m), lo), hi) in kb_c
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(d_c.as_chunks::<4>().0)
                    .zip(m_c.as_chunks::<3>().0)
                    .zip(lo_c.as_chunks::<3>().0)
                    .zip(hi_c.as_chunks::<3>().0)
                {
                    let (m0, m1, m2) = (m[0], m[1], m[2]);
                    let c0 = d[1] - m0 * d[0];
                    let c1 = d[2] - m1 * d[0];
                    let c2 = d[3] - m2 * d[0];
                    let (i11, i12, i13) = (lo[0], lo[1], lo[2]);
                    let (i22, i23, i33) = (hi[0], hi[1], hi[2]);
                    let k0 = i11 * c0 + i12 * c1 + i13 * c2;
                    let k1 = i12 * c0 + i22 * c1 + i23 * c2;
                    let k2 = i13 * c0 + i23 * c1 + i33 * c2;
                    kb[0] = k0;
                    kb[1] = k1;
                    kb[2] = k2;
                    kb[3] = d[0] - (k0 * m0 + k1 * m1 + k2 * m2);
                }
            });
        box_filter_slice_into(buf4_a, buf4_b, (h, w, 4), (k, k), None, true, Border::Reflect101, box_scratch)
            .expect("box_filter kb4");

        {
            let lab_s = lab.as_slice_mut().expect("contiguous Lab");
            lab_s
                .par_chunks_mut(CHUNK_PX * 3)
                .zip(buf4_b.par_chunks(CHUNK_PX * 4))
                .zip(guide.par_chunks(CHUNK_PX * 3))
                .for_each(|((lb, kb_c), gd)| {
                    for ((l, kb), g) in
                        lb.as_chunks_mut::<3>().0.iter_mut().zip(kb_c.as_chunks::<4>().0).zip(gd.as_chunks::<3>().0)
                    {
                        let p = l[c];
                        let q = kb[0] * g[0] + kb[1] * g[1] + kb[2] * g[2] + kb[3];
                        l[c] = p + (q - p) * blend;
                    }
                });
        }
    }
}

/// Port of luma/processing.py `_noise_profile`: the noise scale of one wavelet level per brightness bin of the
/// guide (L*): mean |detail| clipped at 2.5× its global mean, per bin; bins with too few pixels use the overall
/// value. float64 sums like numpy's, float32 result.
pub fn noise_profile(detail: &Plane, guide: &Plane) -> [f32; WAVELET_BINS] {
    let a: Vec<f32> = detail.iter().map(|v| v.abs()).collect();
    let limit = (2.5 * np::mean_f64(&a)) as f32;
    let clipped: Vec<f32> = a.iter().map(|&v| np::minimum(v, limit)).collect();
    let scale = (WAVELET_BINS as f64 / 100.0) as f32;
    let mut sums = [0f64; WAVELET_BINS];
    let mut counts = [0usize; WAVELET_BINS];
    for (&g, &c) in guide.iter().zip(&clipped) {
        let index = np::f32_to_i32(g * scale).clamp(0, WAVELET_BINS as i32 - 1) as usize;
        sums[index] += f64::from(c);
        counts[index] += 1;
    }
    let overall = np::mean_f64(&clipped);
    let minimum = 256usize.max(clipped.len() / 2000);
    let mut out = [0f32; WAVELET_BINS];
    for (slot, (&s, &n)) in out.iter_mut().zip(sums.iter().zip(&counts)) {
        *slot = if n > minimum { (s / n.max(1) as f64) as f32 } else { overall as f32 };
    }
    out
}

/// Port of luma/processing.py `wavelet_lambda`: the shrinkage strength `(amount/100·3)²·pixel_scale`.
pub fn wavelet_lambda(amount: f64, pixel_scale: f64) -> f32 {
    ((amount / 100.0 * 3.0).powi(2) * pixel_scale) as f32
}

/// Port of luma/processing.py `wavelet_profiles`: the measured noise profiles of the estimated levels of L*.
pub fn wavelet_profiles(lightness: &Plane) -> Vec<[f32; WAVELET_BINS]> {
    let mut x = lightness.to_owned();
    let mut guide: Option<Plane> = None;
    let mut profiles = Vec::with_capacity(WAVELET_ESTIMATED);
    for level in 0..WAVELET_ESTIMATED {
        let smooth = atrous_smooth(&x, level as u32);
        let g = guide.get_or_insert_with(|| smooth.clone());
        profiles.push(noise_profile(&(&x - &smooth), g));
        x = smooth;
    }
    profiles
}

/// Port of luma/processing.py `luma_wavelet` (detail_version 3): à trous B3-spline wavelet of L* whose levels
/// are scaled by E/(E + λσ²), E the 5×5 mean energy of the level and σ its noise per brightness (measured on this
/// frame unless `profiles` are given).
pub fn luma_wavelet(
    lightness: &Plane,
    amount: f64,
    pixel_scale: f64,
    profiles: Option<&[[f32; WAVELET_BINS]]>,
) -> Plane {
    let _timing = grainy_core::timing::Span::new("detail.luma_wavelet");
    let lam = wavelet_lambda(amount, pixel_scale);
    let mut x = lightness.to_owned();
    let mut out = Plane::zeros(x.raw_dim());
    let mut guide: Option<Plane> = None;
    let mut profile = [0f32; WAVELET_BINS];
    let centres: Vec<f64> =
        (0..WAVELET_BINS).map(|i| f64::from((i as f32 + 0.5) * (100.0 / WAVELET_BINS as f64) as f32)).collect();
    let mut scratch = BoxFilterScratch::default();
    let mut energy = Plane::zeros(x.raw_dim());
    for level in 0..WAVELET_LEVELS {
        let smooth = atrous_smooth(&x, level as u32);
        let d = &x - &smooth;
        let g = guide.get_or_insert_with(|| smooth.clone());
        if level >= WAVELET_ESTIMATED {
            profile.iter_mut().for_each(|v| *v *= 0.5);
        } else {
            profile = match profiles.and_then(|p| p.get(level)) {
                Some(p) => *p,
                None => noise_profile(&d, g),
            };
        }
        let fp: Vec<f64> = profile.iter().map(|&v| f64::from(v)).collect();
        let squares = d.mapv(|v| v * v);
        box_into_1(&squares, &mut energy, 5, &mut scratch);
        Zip::from(&mut out).and(&d).and(&energy).and(&*g).par_for_each(|o, &d, &e, &g| {
            let sigma = interp(f64::from(g), &centres, &fp) as f32 * 1.25;
            *o += d * (e / (e + lam * sigma * sigma + 1e-12));
        });
        x = smooth;
    }
    out + &x
}

/// Scale-adaptive shrinkage weights across the 5 à trous wavelet levels in Process Version 4.
/// Fine sensor grain (levels 0-1) is attenuated strongly while coarser macro-structure (levels 3-4)
/// is preserved to avoid plastic smearing.
pub const PV4_WAVELET_SCALE_WEIGHTS: [f32; WAVELET_LEVELS] = [1.15, 1.00, 0.78, 0.45, 0.22];

/// Process Version 4 (`detail_version >= 4`) structure-adaptive edge-preserving wavelet luminance
/// denoiser. Augments the 5×5 local wavelet energy with cross-scale smoothed-base gradient energy
/// so real edges stay crisp while flat noisy areas receive steeper empirical Wiener attenuation.
pub fn luma_wavelet_v4(
    lightness: &Plane,
    amount: f64,
    pixel_scale: f64,
    profiles: Option<&[[f32; WAVELET_BINS]]>,
) -> Plane {
    let _timing = grainy_core::timing::Span::new("detail.luma_wavelet_v4");
    let lam = wavelet_lambda(amount, pixel_scale);
    let mut x = lightness.to_owned();
    let (h, w) = x.dim();
    let mut out = Plane::zeros((h, w));
    let mut guide: Option<Plane> = None;
    let mut profile = [0f32; WAVELET_BINS];
    let centres: Vec<f64> =
        (0..WAVELET_BINS).map(|i| f64::from((i as f32 + 0.5) * (100.0 / WAVELET_BINS as f64) as f32)).collect();
    let mut scratch = BoxFilterScratch::default();
    let mut energy = Plane::zeros((h, w));
    for (level, &scale_w) in PV4_WAVELET_SCALE_WEIGHTS.iter().enumerate() {
        let smooth = atrous_smooth(&x, level as u32);
        let d = &x - &smooth;
        let g = guide.get_or_insert_with(|| smooth.clone());
        if level >= WAVELET_ESTIMATED {
            profile.iter_mut().for_each(|v| *v *= 0.5);
        } else {
            profile = match profiles.and_then(|p| p.get(level)) {
                Some(p) => *p,
                None => noise_profile(&d, g),
            };
        }
        let fp: Vec<f64> = profile.iter().map(|&v| f64::from(v)).collect();
        let squares = d.mapv(|v| v * v);
        box_into_1(&squares, &mut energy, 5, &mut scratch);
        let lam_l = lam * scale_w;
        Zip::indexed(&mut out).and(&d).and(&energy).and(&*g).par_for_each(|(y, xi), o, &dv, &e, &gv| {
            let xm = xi.saturating_sub(1);
            let xp = (xi + 1).min(w - 1);
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(h - 1);
            let gx = smooth[[y, xp]] - smooth[[y, xm]];
            let gy = smooth[[yp, xi]] - smooth[[ym, xi]];
            let signal = e + 0.65 * 0.25 * (gx * gx + gy * gy);
            let sigma = interp(f64::from(gv), &centres, &fp) as f32 * 1.25;
            let threshold = lam_l * sigma * sigma;
            let w_snr = signal / (signal + threshold + 1e-12);
            let inv = 1.0 - w_snr;
            let gain = (w_snr * w_snr) / (w_snr + 0.55 * inv * inv);
            *o += dv * gain;
        });
        x = smooth;
    }
    out + &x
}

/// Port of luma/processing.py `luma_noise_reduction` (detail_version 1 and 2): a bilateral filter of L*
/// (diameter `2·round(3·pixel_scale)+1`), blended by the slider strength.
pub fn luma_noise_reduction(lightness: &Plane, amount: f64, pixel_scale: f64) -> Plane {
    let strength = amount / 100.0;
    let diameter = 2 * (3.0 * pixel_scale).round_ties_even() as i32 + 1;
    let filtered =
        cv::bilateral_filter(lightness, diameter, 2.0 + strength * 16.0, (1.0 + strength * 3.0) * pixel_scale);
    let keep = (1.0 - strength) as f32;
    let take = strength as f32;
    let mut out = lightness.to_owned();
    Zip::from(&mut out).and(&filtered).par_for_each(|o, &f| *o = *o * keep + f * take);
    out
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    use ndarray::Array3;

    #[test]
    fn chroma_guided_streaming_matches_full_bit_for_bit() {
        for &(h, w, amount, scale) in &[(64, 73, 25.0, 0.5), (95, 117, 25.0, 1.0), (120, 131, 60.0, 0.75)] {
            let src = Array3::from_shape_fn((h, w, 3), |(y, x, c)| {
                let base = ((y * 53 + x * 19 + c * 31) % 257) as f32;
                if c == 0 { base * (100.0 / 256.0) } else { base - 128.0 }
            });
            let mut streamed = src.clone();
            let mut full = src.clone();
            let mut ss = StreamingChromaScratch::default();
            let mut fs = FullChromaScratch::default();
            chroma_guided_streaming(&mut streamed, amount, scale, &mut ss);
            chroma_guided_full(&mut full, amount, scale, &mut fs);
            for (idx, (&a, &b)) in streamed.iter().zip(full.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "streaming vs full mismatch at elem {idx} for {h}x{w} amount={amount} scale={scale}: {a} vs {b}"
                );
            }
        }
    }
}
