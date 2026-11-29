//! Noise reduction, ported from luma/processing.py: colour noise (`chroma_guided`, a colour-guided filter of a*
//! and b*) and luminance noise (`luma_wavelet` for `detail_version` 3, `luma_noise_reduction` for 1 and 2), with
//! their parameters and the wavelet's measured noise profiles. All float32 like the oracle, with the OpenCV
//! filters ported in `crate::cv`.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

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
const STREAM_CHUNK_ROWS: usize = 16;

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
    guide_ring: Vec<f32>,
    guide_chunk: Vec<f32>,
    means_out: Vec<f32>,
    cov4_in: Vec<f32>,
    cov4_out: Vec<f32>,
    cov2_in: Vec<f32>,
    cov2_out: Vec<f32>,
    gp4_a_in: Vec<f32>,
    gp4_a_out: Vec<f32>,
    gp4_b_in: Vec<f32>,
    gp4_b_out: Vec<f32>,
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
    static MEDIAN5_TLS: RefCell<(Median5RowScratch, Vec<f32>, Vec<f32>)> =
        RefCell::new((Median5RowScratch::default(), Vec::new(), Vec::new()));
}

static BATCH_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct ChromaSlot {
    pool: rayon::ThreadPool,
    scratch: Option<StreamingChromaScratch>,
}

fn chroma_gate() -> &'static Mutex<ChromaSlot> {
    static GATE: OnceLock<Mutex<ChromaSlot>> = OnceLock::new();
    GATE.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let threads = cpus.clamp(1, 8);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("chroma rayon pool");
        Mutex::new(ChromaSlot { pool, scratch: None })
    })
}

/// RAII guard that enables L3-resident pipelined `chroma_guided` execution and shared scratch
/// buffer reuse across batch export workers, releasing all cached buffers when the last worker exits.
pub struct BatchScratchGuard {
    _not_send: PhantomData<*mut ()>,
}

impl BatchScratchGuard {
    /// Enter batch export scratch mode on the current worker thread until the guard drops.
    pub fn enter() -> Self {
        let prev = BATCH_DEPTH.with(|d| {
            let v = d.get();
            d.set(v + 1);
            v
        });
        if prev == 0 {
            BATCH_WORKERS.fetch_add(1, Ordering::AcqRel);
        }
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
        if next == 0 && BATCH_WORKERS.fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Ok(mut guard) = chroma_gate().lock() {
                guard.scratch.take();
            }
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
    if r >= 2 && h > 2 * k + 4 && w >= 4 {
        if in_batch {
            // Pipeline chroma_guided one frame at a time on a single ~38 MB L3-resident scratch
            // set while sibling batch workers run RAW decode, tone, Lab conversion, sharpen, and
            // JPEG encode in parallel. Keeping only one streaming frame in L3 avoids multi-worker
            // cache eviction (measured 13.3s at 1 slot vs 16.2s at 2 slots vs 18.2s at 8 slots).
            let mut slot = chroma_gate().lock().unwrap_or_else(|e| e.into_inner());
            let ChromaSlot { pool, scratch } = &mut *slot;
            let scratch = scratch.get_or_insert_with(StreamingChromaScratch::default);
            pool.install(|| {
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

/// 8-pixel SoA inner loop so LLVM emits 8-wide AVX2 `vdivps` for the 6 covariance divisions
/// per pixel with zero FMA contraction (bit-exact IEEE-754 float32).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn solve_guided_row_inner(
    kba_row: &mut [f32],
    kbb_row: &mut [f32],
    m_row: &[f32],
    p_row: &[f32],
    q_row: &[f32],
    da_row: &[f32],
    db_row: &[f32],
    eps: f32,
    chroma_eps: f32,
) {
    let w = m_row.len() / 3;
    let body = w / 8 * 8;
    let mut x = 0usize;
    while x < body {
        let (mut m0, mut m1, mut m2) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        let (mut p0, mut p1, mut p2, mut p3) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        let (mut q0, mut q1) = ([0.0f32; 8], [0.0f32; 8]);
        let (mut da0, mut da1, mut da2, mut da3) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        let (mut db0, mut db1, mut db2, mut db3) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        for i in 0..8 {
            let xi = x + i;
            let o3 = xi * 3;
            let o4 = xi * 4;
            let o2 = xi * 2;
            m0[i] = m_row[o3];
            m1[i] = m_row[o3 + 1];
            m2[i] = m_row[o3 + 2];
            p0[i] = p_row[o4];
            p1[i] = p_row[o4 + 1];
            p2[i] = p_row[o4 + 2];
            p3[i] = p_row[o4 + 3];
            q0[i] = q_row[o2];
            q1[i] = q_row[o2 + 1];
            da0[i] = da_row[o4];
            da1[i] = da_row[o4 + 1];
            da2[i] = da_row[o4 + 2];
            da3[i] = da_row[o4 + 3];
            db0[i] = db_row[o4];
            db1[i] = db_row[o4 + 1];
            db2[i] = db_row[o4 + 2];
            db3[i] = db_row[o4 + 3];
        }
        let (mut ka0, mut ka1, mut ka2, mut ka3) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        let (mut kb0, mut kb1, mut kb2, mut kb3) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        for i in 0..8 {
            let a11 = p0[i] - m0[i] * m0[i] + eps;
            let a12 = p1[i] - m0[i] * m1[i];
            let a13 = p2[i] - m0[i] * m2[i];
            let a22 = p3[i] - m1[i] * m1[i] + chroma_eps;
            let a23 = q0[i] - m1[i] * m2[i];
            let a33 = q1[i] - m2[i] * m2[i] + chroma_eps;
            let i11 = a22 * a33 - a23 * a23;
            let i12 = a13 * a23 - a12 * a33;
            let i13 = a12 * a23 - a13 * a22;
            let i22 = a11 * a33 - a13 * a13;
            let i23 = a13 * a12 - a11 * a23;
            let i33 = a11 * a22 - a12 * a12;
            let det = a11 * i11 + a12 * i12 + a13 * i13;
            let l0 = i11 / det;
            let l1 = i12 / det;
            let l2 = i13 / det;
            let h0 = i22 / det;
            let h1 = i23 / det;
            let h2 = i33 / det;

            let ca0 = da1[i] - m0[i] * da0[i];
            let ca1 = da2[i] - m1[i] * da0[i];
            let ca2 = da3[i] - m2[i] * da0[i];
            let x0 = l0 * ca0 + l1 * ca1 + l2 * ca2;
            let x1 = l1 * ca0 + h0 * ca1 + h1 * ca2;
            let x2 = l2 * ca0 + h1 * ca1 + h2 * ca2;
            ka0[i] = x0;
            ka1[i] = x1;
            ka2[i] = x2;
            ka3[i] = da0[i] - (x0 * m0[i] + x1 * m1[i] + x2 * m2[i]);

            let cb0 = db1[i] - m0[i] * db0[i];
            let cb1 = db2[i] - m1[i] * db0[i];
            let cb2 = db3[i] - m2[i] * db0[i];
            let y0 = l0 * cb0 + l1 * cb1 + l2 * cb2;
            let y1 = l1 * cb0 + h0 * cb1 + h1 * cb2;
            let y2 = l2 * cb0 + h1 * cb1 + h2 * cb2;
            kb0[i] = y0;
            kb1[i] = y1;
            kb2[i] = y2;
            kb3[i] = db0[i] - (y0 * m0[i] + y1 * m1[i] + y2 * m2[i]);
        }
        for i in 0..8 {
            let o4 = (x + i) * 4;
            kba_row[o4] = ka0[i];
            kba_row[o4 + 1] = ka1[i];
            kba_row[o4 + 2] = ka2[i];
            kba_row[o4 + 3] = ka3[i];
            kbb_row[o4] = kb0[i];
            kbb_row[o4 + 1] = kb1[i];
            kbb_row[o4 + 2] = kb2[i];
            kbb_row[o4 + 3] = kb3[i];
        }
        x += 8;
    }
    for xi in body..w {
        let (o3, o4, o2) = (xi * 3, xi * 4, xi * 2);
        let (m0, m1, m2) = (m_row[o3], m_row[o3 + 1], m_row[o3 + 2]);
        let a11 = p_row[o4] - m0 * m0 + eps;
        let a12 = p_row[o4 + 1] - m0 * m1;
        let a13 = p_row[o4 + 2] - m0 * m2;
        let a22 = p_row[o4 + 3] - m1 * m1 + chroma_eps;
        let a23 = q_row[o2] - m1 * m2;
        let a33 = q_row[o2 + 1] - m2 * m2 + chroma_eps;
        let i11 = a22 * a33 - a23 * a23;
        let i12 = a13 * a23 - a12 * a33;
        let i13 = a12 * a23 - a13 * a22;
        let i22 = a11 * a33 - a13 * a13;
        let i23 = a13 * a12 - a11 * a23;
        let i33 = a11 * a22 - a12 * a12;
        let det = a11 * i11 + a12 * i12 + a13 * i13;
        let (l0, l1, l2) = (i11 / det, i12 / det, i13 / det);
        let (h0, h1, h2) = (i22 / det, i23 / det, i33 / det);

        let da0 = da_row[o4];
        let ca0 = da_row[o4 + 1] - m0 * da0;
        let ca1 = da_row[o4 + 2] - m1 * da0;
        let ca2 = da_row[o4 + 3] - m2 * da0;
        let ka0 = l0 * ca0 + l1 * ca1 + l2 * ca2;
        let ka1 = l1 * ca0 + h0 * ca1 + h1 * ca2;
        let ka2 = l2 * ca0 + h1 * ca1 + h2 * ca2;
        kba_row[o4] = ka0;
        kba_row[o4 + 1] = ka1;
        kba_row[o4 + 2] = ka2;
        kba_row[o4 + 3] = da0 - (ka0 * m0 + ka1 * m1 + ka2 * m2);

        let db0 = db_row[o4];
        let cb0 = db_row[o4 + 1] - m0 * db0;
        let cb1 = db_row[o4 + 2] - m1 * db0;
        let cb2 = db_row[o4 + 3] - m2 * db0;
        let kb0 = l0 * cb0 + l1 * cb1 + l2 * cb2;
        let kb1 = l1 * cb0 + h0 * cb1 + h1 * cb2;
        let kb2 = l2 * cb0 + h1 * cb1 + h2 * cb2;
        kbb_row[o4] = kb0;
        kbb_row[o4 + 1] = kb1;
        kbb_row[o4 + 2] = kb2;
        kbb_row[o4 + 3] = db0 - (kb0 * m0 + kb1 * m1 + kb2 * m2);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
fn solve_guided_row_avx2(
    kba_row: &mut [f32],
    kbb_row: &mut [f32],
    m_row: &[f32],
    p_row: &[f32],
    q_row: &[f32],
    da_row: &[f32],
    db_row: &[f32],
    eps: f32,
    chroma_eps: f32,
) {
    solve_guided_row_inner(kba_row, kbb_row, m_row, p_row, q_row, da_row, db_row, eps, chroma_eps);
}

#[allow(unsafe_code, clippy::too_many_arguments)]
fn solve_guided_row(
    kba_row: &mut [f32],
    kbb_row: &mut [f32],
    m_row: &[f32],
    p_row: &[f32],
    q_row: &[f32],
    da_row: &[f32],
    db_row: &[f32],
    eps: f32,
    chroma_eps: f32,
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 support verified above.
        unsafe {
            solve_guided_row_avx2(kba_row, kbb_row, m_row, p_row, q_row, da_row, db_row, eps, chroma_eps);
        }
        return;
    }
    solve_guided_row_inner(kba_row, kbb_row, m_row, p_row, q_row, da_row, db_row, eps, chroma_eps);
}

/// Chunked parallel row-streaming color-guided chroma denoiser: processes `STREAM_CHUNK_ROWS`
/// rows per wave across all 7 independent `StreamingBoxFilter`s and row stages in parallel,
/// keeping ~35 MB of L3-resident state (vs ~1.94 GB full-frame) with bit-exact arithmetic.
fn chroma_guided_streaming(lab: &mut Image, amount: f64, pixel_scale: f64, s: &mut StreamingChromaScratch) {
    let (r, eps, chroma_eps, blend) = chroma_guided_params(amount, pixel_scale);
    let k = 2 * r + 1;
    let (h, w, _) = lab.dim();
    let w2 = w * 2;
    let w3 = w * 3;
    let w4 = w * 4;
    let hundred = 100f32;
    let b = STREAM_CHUNK_ROWS;
    let guide_ring_rows = 2 * r + b + 2;

    ensure_len(&mut s.guide_ring, guide_ring_rows * w3);
    ensure_len(&mut s.guide_chunk, b * w3);
    ensure_len(&mut s.means_out, b * w3);
    ensure_len(&mut s.cov4_in, b * w4);
    ensure_len(&mut s.cov4_out, b * w4);
    ensure_len(&mut s.cov2_in, b * w2);
    ensure_len(&mut s.cov2_out, b * w2);
    ensure_len(&mut s.gp4_a_in, b * w4);
    ensure_len(&mut s.gp4_a_out, b * w4);
    ensure_len(&mut s.gp4_b_in, b * w4);
    ensure_len(&mut s.gp4_b_out, b * w4);

    s.box_means.reset(h, w, 3, k).expect("streaming box_means");
    s.box_cov4.reset(h, w, 4, k).expect("streaming box_cov4");
    s.box_cov2.reset(h, w, 2, k).expect("streaming box_cov2");
    s.box_gp4_a.reset(h, w, 4, k).expect("streaming box_gp4_a");
    s.box_gp4_b.reset(h, w, 4, k).expect("streaming box_gp4_b");
    s.box_kb4_a.reset(h, w, 4, k).expect("streaming box_kb4_a");
    s.box_kb4_b.reset(h, w, 4, k).expect("streaming box_kb4_b");

    let guide_ring = &mut s.guide_ring[..guide_ring_rows * w3];
    let guide_chunk = &mut s.guide_chunk[..b * w3];
    let means_out = &mut s.means_out[..b * w3];
    let cov4_in = &mut s.cov4_in[..b * w4];
    let cov4_out = &mut s.cov4_out[..b * w4];
    let cov2_in = &mut s.cov2_in[..b * w2];
    let cov2_out = &mut s.cov2_out[..b * w2];
    let gp4_a_in = &mut s.gp4_a_in[..b * w4];
    let gp4_a_out = &mut s.gp4_a_out[..b * w4];
    let gp4_b_in = &mut s.gp4_b_in[..b * w4];
    let gp4_b_out = &mut s.gp4_b_out[..b * w4];

    let box_means = &mut s.box_means;
    let box_cov4 = &mut s.box_cov4;
    let box_cov2 = &mut s.box_cov2;
    let box_gp4_a = &mut s.box_gp4_a;
    let box_gp4_b = &mut s.box_gp4_b;
    let box_kb4_a = &mut s.box_kb4_a;
    let box_kb4_b = &mut s.box_kb4_b;

    let lab_s = lab.as_slice_mut().expect("contiguous Lab image");
    let total_steps = h + 2 * r;
    let parallel = rayon::current_num_threads() > 1;

    let mut y_start = 0usize;
    while y_start < total_steps {
        let y_end = (y_start + b).min(total_steps);
        let n0 = y_end.min(h).saturating_sub(y_start);

        if n0 > 0 {
            let lab_ro: &[f32] = &*lab_s;
            let fill_row =
                |dy: usize,
                 g_row: &mut [f32],
                 c4_row: &mut [f32],
                 c2_row: &mut [f32],
                 gpa_row: &mut [f32],
                 gpb_row: &mut [f32],
                 ms: &mut Median5RowScratch,
                 ma_row: &mut Vec<f32>,
                 mb_row: &mut Vec<f32>| {
                    let y = y_start + dy;
                    if ma_row.len() < w {
                        ma_row.resize(w, 0.0);
                        mb_row.resize(w, 0.0);
                    }
                    let ma = &mut ma_row[..w];
                    let mb = &mut mb_row[..w];
                    median5_row_channel(lab_ro, ma, y, h, w, 3, 1, ms);
                    median5_row_channel(lab_ro, mb, y, h, w, 3, 2, ms);
                    let lab_row = &lab_ro[y * w3..(y + 1) * w3];
                    for ((((((g, c4), c2), gpa), gpb), l), (&av, &bv)) in g_row
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .zip(c4_row.as_chunks_mut::<4>().0.iter_mut())
                        .zip(c2_row.as_chunks_mut::<2>().0.iter_mut())
                        .zip(gpa_row.as_chunks_mut::<4>().0.iter_mut())
                        .zip(gpb_row.as_chunks_mut::<4>().0.iter_mut())
                        .zip(lab_row.as_chunks::<3>().0)
                        .zip(ma.iter().zip(mb.iter()))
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
                };

            if parallel && n0 > 1 {
                guide_chunk[..n0 * w3]
                    .par_chunks_mut(w3)
                    .zip(cov4_in[..n0 * w4].par_chunks_mut(w4))
                    .zip(cov2_in[..n0 * w2].par_chunks_mut(w2))
                    .zip(gp4_a_in[..n0 * w4].par_chunks_mut(w4))
                    .zip(gp4_b_in[..n0 * w4].par_chunks_mut(w4))
                    .enumerate()
                    .for_each(|(dy, ((((g, c4), c2), gpa), gpb))| {
                        MEDIAN5_TLS.with(|cell| {
                            let (ms, ma_row, mb_row) = &mut *cell.borrow_mut();
                            fill_row(dy, g, c4, c2, gpa, gpb, ms, ma_row, mb_row);
                        });
                    });
            } else {
                MEDIAN5_TLS.with(|cell| {
                    let (ms, ma_row, mb_row) = &mut *cell.borrow_mut();
                    for (dy, ((((g, c4), c2), gpa), gpb)) in guide_chunk[..n0 * w3]
                        .chunks_exact_mut(w3)
                        .zip(cov4_in[..n0 * w4].chunks_exact_mut(w4))
                        .zip(cov2_in[..n0 * w2].chunks_exact_mut(w2))
                        .zip(gp4_a_in[..n0 * w4].chunks_exact_mut(w4))
                        .zip(gp4_b_in[..n0 * w4].chunks_exact_mut(w4))
                        .enumerate()
                    {
                        fill_row(dy, g, c4, c2, gpa, gpb, ms, ma_row, mb_row);
                    }
                });
            }

            let slot0 = y_start % guide_ring_rows;
            let first_n = n0.min(guide_ring_rows - slot0);
            guide_ring[slot0 * w3..(slot0 + first_n) * w3].copy_from_slice(&guide_chunk[..first_n * w3]);
            if first_n < n0 {
                let rem = n0 - first_n;
                guide_ring[..rem * w3].copy_from_slice(&guide_chunk[first_n * w3..n0 * w3]);
            }
        }

        let y_end_l1 = y_end.min(h + r);
        let n1 = if y_start < y_end_l1 {
            let g_in = &guide_chunk[..n0 * w3];
            let c4_in = &cov4_in[..n0 * w4];
            let c2_in = &cov2_in[..n0 * w2];
            let gpa_in = &gp4_a_in[..n0 * w4];
            let gpb_in = &gp4_b_in[..n0 * w4];
            if parallel {
                let ((n_c4, _), (_, _)) = rayon::join(
                    || {
                        rayon::join(
                            || box_cov4.step_chunk(c4_in, cov4_out, y_start, y_end_l1),
                            || box_gp4_a.step_chunk(gpa_in, gp4_a_out, y_start, y_end_l1),
                        )
                    },
                    || {
                        rayon::join(
                            || box_gp4_b.step_chunk(gpb_in, gp4_b_out, y_start, y_end_l1),
                            || {
                                rayon::join(
                                    || box_means.step_chunk(g_in, means_out, y_start, y_end_l1),
                                    || box_cov2.step_chunk(c2_in, cov2_out, y_start, y_end_l1),
                                )
                            },
                        )
                    },
                );
                n_c4
            } else {
                let n = box_means.step_chunk(g_in, means_out, y_start, y_end_l1);
                box_cov4.step_chunk(c4_in, cov4_out, y_start, y_end_l1);
                box_cov2.step_chunk(c2_in, cov2_out, y_start, y_end_l1);
                box_gp4_a.step_chunk(gpa_in, gp4_a_out, y_start, y_end_l1);
                box_gp4_b.step_chunk(gpb_in, gp4_b_out, y_start, y_end_l1);
                n
            }
        } else {
            0
        };

        if n1 > 0 {
            // Reuse gp4_a_in / gp4_b_in to store kb4_a / kb4_b inputs for Level-2 box filters.
            if parallel && n1 > 1 {
                gp4_a_in[..n1 * w4]
                    .par_chunks_mut(w4)
                    .zip(gp4_b_in[..n1 * w4].par_chunks_mut(w4))
                    .zip(means_out[..n1 * w3].par_chunks(w3))
                    .zip(cov4_out[..n1 * w4].par_chunks(w4))
                    .zip(cov2_out[..n1 * w2].par_chunks(w2))
                    .zip(gp4_a_out[..n1 * w4].par_chunks(w4))
                    .zip(gp4_b_out[..n1 * w4].par_chunks(w4))
                    .for_each(|((((((kba, kbb), m), p), q), da), db)| {
                        solve_guided_row(kba, kbb, m, p, q, da, db, eps, chroma_eps);
                    });
            } else {
                for ((((((kba, kbb), m), p), q), da), db) in gp4_a_in[..n1 * w4]
                    .chunks_exact_mut(w4)
                    .zip(gp4_b_in[..n1 * w4].chunks_exact_mut(w4))
                    .zip(means_out[..n1 * w3].chunks_exact(w3))
                    .zip(cov4_out[..n1 * w4].chunks_exact(w4))
                    .zip(cov2_out[..n1 * w2].chunks_exact(w2))
                    .zip(gp4_a_out[..n1 * w4].chunks_exact(w4))
                    .zip(gp4_b_out[..n1 * w4].chunks_exact(w4))
                {
                    solve_guided_row(kba, kbb, m, p, q, da, db, eps, chroma_eps);
                }
            }
        }

        let y1_start = y_start.max(r) - r;
        let y1_end = y_end.max(r) - r;
        let n2 = if y1_start < y1_end {
            let kba_in = &gp4_a_in[..n1 * w4];
            let kbb_in = &gp4_b_in[..n1 * w4];
            if parallel {
                let (na, _) = rayon::join(
                    || box_kb4_a.step_chunk(kba_in, gp4_a_out, y1_start, y1_end),
                    || box_kb4_b.step_chunk(kbb_in, gp4_b_out, y1_start, y1_end),
                );
                na
            } else {
                let na = box_kb4_a.step_chunk(kba_in, gp4_a_out, y1_start, y1_end);
                box_kb4_b.step_chunk(kbb_in, gp4_b_out, y1_start, y1_end);
                na
            }
        } else {
            0
        };

        if n2 > 0 {
            let y2_first = y_start.max(2 * r) - 2 * r;
            let guide_ro: &[f32] = &*guide_ring;
            let blend_row = |dy: usize, lab_row: &mut [f32], kba_row: &[f32], kbb_row: &[f32]| {
                let g_slot = ((y2_first + dy) % guide_ring_rows) * w3;
                let guide_row = &guide_ro[g_slot..g_slot + w3];
                for (((l, kba), kbb), g) in lab_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(kba_row.as_chunks::<4>().0)
                    .zip(kbb_row.as_chunks::<4>().0)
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
            };
            let lab_dst = &mut lab_s[y2_first * w3..(y2_first + n2) * w3];
            if parallel && n2 > 1 {
                lab_dst
                    .par_chunks_mut(w3)
                    .zip(gp4_a_out[..n2 * w4].par_chunks(w4))
                    .zip(gp4_b_out[..n2 * w4].par_chunks(w4))
                    .enumerate()
                    .for_each(|(dy, ((lab_row, kba), kbb))| blend_row(dy, lab_row, kba, kbb));
            } else {
                for (dy, ((lab_row, kba), kbb)) in lab_dst
                    .chunks_exact_mut(w3)
                    .zip(gp4_a_out[..n2 * w4].chunks_exact(w4))
                    .zip(gp4_b_out[..n2 * w4].chunks_exact(w4))
                    .enumerate()
                {
                    blend_row(dy, lab_row, kba, kbb);
                }
            }
        }

        y_start = y_end;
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
                    "parallel streaming vs full mismatch at elem {idx} for {h}x{w} amount={amount} scale={scale}: {a} vs {b}"
                );
            }
        }
    }
}
