//! Minimal, owned C ABI for the oracle's rawpy and LittleCMS calls.
use crate::{invalid, Error, Result};
use ndarray::Array3;
use serde::{Deserialize, Serialize};
use std::{
    ffi::{c_char, c_void, CStr},
    path::Path,
    ptr::NonNull,
    sync::{
        atomic::{AtomicU64, Ordering},
        Once, OnceLock,
    },
};

#[repr(C)]
struct Meta {
    sizes: [u32; 8],
    pixel_aspect: f64,
    flip: i32,
    colors: i32,
    filters: u32,
    black: [u32; 4],
    white: u32,
    linear_max: [u32; 4],
    camera_wb: [f32; 4],
    daylight_wb: [f32; 4],
    rgb_xyz: [f32; 12],
    color_matrix: [f32; 12],
    iso: f32,
    shutter: f32,
    aperture: f32,
    focal: f32,
    timestamp: i64,
    color_desc: [c_char; 5],
    make: [c_char; 64],
    model: [c_char; 64],
    serial: [c_char; 64],
    lens: [c_char; 128],
}
extern "C" {
    fn gr_version() -> *const c_char;
    fn gr_error(code: i32) -> *const c_char;
    fn gr_set_max_threads(n: i32);
    fn gr_register_parallel_hooks(
        threads_fn: extern "C" fn(i32) -> i32,
        par_for_fn: extern "C" fn(i32, extern "C" fn(i32, *mut c_void), *mut c_void),
        par_for_slots_fn: extern "C" fn(i32, i32, extern "C" fn(i32, i32, *mut c_void), *mut c_void),
    );
    fn gr_open(path: *const c_void, meta: *mut Meta, error: *mut i32) -> *mut c_void;
    fn gr_close(handle: *mut c_void);
    fn gr_free_image(image: *mut c_void);
    fn gr_extract_thumb(
        path: *const c_void,
        is_jpeg: *mut i32,
        data: *mut *const u8,
        data_size: *mut u32,
        w: *mut u32,
        h: *mut u32,
        colors: *mut u32,
        bits: *mut u32,
        flip: *mut i32,
        full_w: *mut u32,
        full_h: *mut u32,
        error: *mut i32,
    ) -> *mut c_void;
    fn gr_process(
        handle: *mut c_void,
        mode: i32,
        half: i32,
        pixels: *mut *const u16,
        h: *mut u32,
        w: *mut u32,
        channels: *mut u32,
        error: *mut i32,
    ) -> *mut c_void;
    fn gr_process_raw(
        handle: *mut c_void,
        mode: i32,
        half: i32,
        image_data: *mut *const u16,
        image_pixels: *mut usize,
        curve_ptr: *mut *const u16,
        h: *mut u32,
        w: *mut u32,
        channels: *mut u32,
        soff: *mut i64,
        rstep: *mut i64,
        cstep: *mut i64,
        error: *mut i32,
    ) -> i32;
    fn gr_prophoto_srgb(input: *const f32, output: *mut f32, count: u32) -> i32;
}

fn libraw_single_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).clamp(1, 8);
        rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("libraw rayon pool")
    })
}

extern "C" fn rayon_threads(max_cap: i32) -> i32 {
    let cap = max_cap.max(1) as usize;
    let cur = rayon::current_num_threads().max(1);
    cur.min(cap).min(8) as i32
}

extern "C" fn rayon_parallel_for(count: i32, f: extern "C" fn(i32, *mut c_void), ctx: *mut c_void) {
    use rayon::prelude::*;
    let n = count.max(0) as usize;
    if n <= 1 || rayon::current_num_threads() <= 1 {
        for i in 0..n {
            f(i as i32, ctx);
        }
        return;
    }
    let ptr = ctx as usize;
    (0..n).into_par_iter().for_each(|i| {
        f(i as i32, ptr as *mut c_void);
    });
}

struct SlotPool(AtomicU64);
impl SlotPool {
    fn new(slots: usize) -> Self {
        let mask = if slots >= 64 { u64::MAX } else { (1u64 << slots) - 1 };
        Self(AtomicU64::new(mask))
    }

    fn acquire(&self) -> usize {
        loop {
            let avail = self.0.load(Ordering::Acquire);
            if avail != 0 {
                let slot = avail.trailing_zeros() as usize;
                let bit = 1u64 << slot;
                if self.0.fetch_and(!bit, Ordering::AcqRel) & bit != 0 {
                    return slot;
                }
            } else {
                std::thread::yield_now();
            }
        }
    }

    fn release(&self, slot: usize) {
        self.0.fetch_or(1u64 << slot, Ordering::Release);
    }
}

extern "C" fn rayon_parallel_for_slots(
    count: i32,
    num_slots: i32,
    f: extern "C" fn(i32, i32, *mut c_void),
    ctx: *mut c_void,
) {
    use rayon::prelude::*;
    let n = count.max(0) as usize;
    let slots = num_slots.clamp(1, 64) as usize;
    let cur = rayon::current_num_threads();
    if n <= 1 || slots <= 1 || cur <= 1 {
        for i in 0..n {
            f(i as i32, 0, ctx);
        }
        return;
    }
    let ptr = ctx as usize;
    if cur <= slots {
        (0..n).into_par_iter().for_each(|i| {
            let slot = rayon::current_thread_index().unwrap_or(0);
            debug_assert!(slot < slots);
            f(i as i32, slot as i32, ptr as *mut c_void);
        });
    } else {
        let pool = libraw_single_pool();
        if pool.current_num_threads() <= slots {
            pool.install(|| {
                (0..n).into_par_iter().for_each(|i| {
                    let slot = rayon::current_thread_index().unwrap_or(0);
                    debug_assert!(slot < slots);
                    f(i as i32, slot as i32, ptr as *mut c_void);
                });
            });
        } else {
            let slot_pool = SlotPool::new(slots);
            pool.install(|| {
                (0..n).into_par_iter().for_each(|i| {
                    let slot = slot_pool.acquire();
                    struct Guard<'a>(&'a SlotPool, usize);
                    impl Drop for Guard<'_> {
                        fn drop(&mut self) {
                            self.0.release(self.1);
                        }
                    }
                    let _g = Guard(&slot_pool, slot);
                    f(i as i32, slot as i32, ptr as *mut c_void);
                });
            });
        }
    }
}

fn ensure_parallel_hooks() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // SAFETY: registers static extern "C" function pointers in shim.cpp once.
        unsafe {
            gr_register_parallel_hooks(rayon_threads, rayon_parallel_for, rayon_parallel_for_slots);
        }
    });
}

/// Temporarily bounds LibRaw's OpenMP thread count on the current thread.
/// `max_threads == 0` restores the default LibRaw OpenMP thread limit.
pub fn with_max_threads<R>(max_threads: usize, f: impl FnOnce() -> R) -> R {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: sets a thread-local integer in shim.cpp.
            unsafe { gr_set_max_threads(0) };
        }
    }
    let cap = i32::try_from(max_threads).unwrap_or(i32::MAX);
    // SAFETY: sets a thread-local integer in shim.cpp.
    unsafe { gr_set_max_threads(cap) };
    let _guard = Guard;
    f()
}
fn decoder_error(code: i32) -> Error {
    if code == -2 {
        Error::UnsupportedRaw
    } else {
        // SAFETY: LibRaw returns a static NUL-terminated error description.
        let message = unsafe { CStr::from_ptr(gr_error(code)) }.to_string_lossy().into_owned();
        Error::LibRaw { code, message }
    }
}
fn string<const N: usize>(a: &[c_char; N]) -> String {
    let bytes: Vec<u8> = a.iter().take_while(|x| **x != 0).map(|x| *x as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
/// Port of rawpy.libraw_version: the linked decoder version.
pub fn libraw_version() -> String {
    // SAFETY: LibRaw::version returns static NUL-terminated storage.
    unsafe { CStr::from_ptr(gr_version()) }.to_string_lossy().into_owned()
}
/// Port of the rawpy metadata read by engine.load_image and rawcolor.decode.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RawMetadata {
    /// rawpy.sizes: raw_height, raw_width, height, width, top_margin, left_margin, iheight, iwidth.
    pub sizes: [u32; 8],
    /// rawpy.sizes.pixel_aspect.
    pub pixel_aspect: f64,
    /// rawpy.sizes.flip (LibRaw orientation).
    pub flip: i32,
    /// rawpy.num_colors.
    pub num_colors: i32,
    /// LibRaw's CFA filter descriptor.
    pub filters: u32,
    /// rawpy.color_desc, with the trailing NUL removed.
    pub color_desc: String,
    /// rawpy.black_level_per_channel.
    pub black_level_per_channel: [u32; 4],
    /// rawpy.white_level.
    pub white_level: u32,
    /// rawpy.camera_white_level_per_channel.
    pub camera_white_level_per_channel: Option<[u32; 4]>,
    /// rawpy.camera_whitebalance.
    pub camera_whitebalance: [f32; 4],
    /// rawpy.daylight_whitebalance.
    pub daylight_whitebalance: [f32; 4],
    /// rawpy.rgb_xyz_matrix (4 by 3).
    pub rgb_xyz_matrix: [[f32; 3]; 4],
    /// rawpy.color_matrix (3 by 4).
    pub color_matrix: [[f32; 4]; 3],
    /// engine.read_metadata make.
    pub make: String,
    /// engine.read_metadata camera.
    pub camera: String,
    /// engine.read_metadata serial.
    pub serial: String,
    /// engine.read_metadata lens.
    pub lens: String,
    /// engine.read_metadata iso.
    pub iso: f32,
    /// engine.read_metadata shutter, in seconds.
    pub shutter: f32,
    /// engine.read_metadata aperture.
    pub aperture: f32,
    /// engine.read_metadata focal_length.
    pub focal_length: f32,
    /// rawpy.other.timestamp, seconds since the Unix epoch.
    pub timestamp: i64,
}
/// The two postprocess parameter sets in engine.load_image and rawcolor.decode.
#[derive(Clone, Copy, Debug)]
pub enum DecodeMode {
    /// rawcolor.decode: unity white balance, camera RGB, adjust_maximum_thr=0.
    Camera,
    /// engine.load_image: camera WB, linear sRGB, adjust_maximum_thr=.75.
    Srgb,
    /// engine.load_image: camera WB, linear ProPhoto, adjust_maximum_thr=.75.
    ProPhoto,
}
/// Port of rawpy.imread. Owns a decoded file; each handle stays on its creating thread.
pub struct RawFile {
    handle: NonNull<c_void>,
    metadata: RawMetadata,
}
impl RawFile {
    /// Port of rawpy.imread(path), including native Windows Unicode paths.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let _timing = grainy_core::timing::Span::new("load.raw_open_unpack");
        #[cfg(windows)]
        let encoded: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            let mut v: Vec<u16> = path.as_ref().as_os_str().encode_wide().collect();
            if v.contains(&0) {
                return Err(invalid("NUL in RAW path"));
            }
            v.push(0);
            v
        };
        #[cfg(not(windows))]
        let encoded = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::CString::new(path.as_ref().as_os_str().as_bytes()).map_err(|_| invalid("NUL in RAW path"))?
        };
        let mut error = 0;
        // SAFETY: Meta is a C POD. gr_open initializes it before returning a
        // successful handle. The path remains alive throughout the synchronous call.
        let mut meta = std::mem::MaybeUninit::<Meta>::uninit();
        let handle = unsafe { gr_open(encoded.as_ptr().cast(), meta.as_mut_ptr(), &mut error) };
        let handle = NonNull::new(handle).ok_or_else(|| decoder_error(error))?;
        // SAFETY: successful gr_open has fully initialized the C POD.
        let m = unsafe { meta.assume_init() };
        let metadata = RawMetadata {
            sizes: m.sizes,
            pixel_aspect: m.pixel_aspect,
            flip: m.flip,
            num_colors: m.colors,
            filters: m.filters,
            color_desc: string(&m.color_desc),
            black_level_per_channel: m.black,
            white_level: m.white,
            camera_white_level_per_channel: m.linear_max.iter().all(|x| *x > 0).then_some(m.linear_max),
            camera_whitebalance: m.camera_wb,
            daylight_whitebalance: m.daylight_wb,
            rgb_xyz_matrix: std::array::from_fn(|i| std::array::from_fn(|j| m.rgb_xyz[i * 3 + j])),
            color_matrix: std::array::from_fn(|i| std::array::from_fn(|j| m.color_matrix[i * 4 + j])),
            make: string(&m.make),
            camera: string(&m.model),
            serial: string(&m.serial),
            lens: string(&m.lens),
            iso: m.iso,
            shutter: m.shutter,
            aperture: m.aperture,
            focal_length: m.focal,
            timestamp: m.timestamp,
        };
        Ok(Self { handle, metadata })
    }
    /// Port of the rawpy metadata properties, captured before postprocessing.
    pub fn metadata(&self) -> &RawMetadata {
        &self.metadata
    }
    /// Port of raw.postprocess for the exact parameter sets used by Grainy.
    pub fn postprocess(&mut self, mode: DecodeMode, half_size: bool) -> Result<Array3<u16>> {
        let _timing = grainy_core::timing::Span::new("load.raw_postprocess");
        let mut pixels = std::ptr::null();
        let (mut h, mut w, mut c, mut error) = (0, 0, 0, 0);
        let mode = match mode {
            DecodeMode::Camera => 0,
            DecodeMode::Srgb => 1,
            DecodeMode::ProPhoto => 4,
        };
        // SAFETY: the handle is uniquely borrowed. Returned storage belongs to
        ensure_parallel_hooks();
        // LibRaw until gr_free_image; it is copied into an owned ndarray below.
        let image = unsafe {
            gr_process(
                self.handle.as_ptr(),
                mode,
                i32::from(half_size),
                &mut pixels,
                &mut h,
                &mut w,
                &mut c,
                &mut error,
            )
        };
        if image.is_null() {
            return Err(decoder_error(error));
        }
        struct ImageGuard(*mut c_void);
        impl Drop for ImageGuard {
            fn drop(&mut self) {
                /* SAFETY: unique LibRaw image allocation. */
                unsafe { gr_free_image(self.0) }
            }
        }
        let _guard = ImageGuard(image);
        if h == 0 || w == 0 || !matches!(c, 1 | 3) {
            return Err(invalid("LibRaw returned empty or unsupported channel image"));
        }
        let len = (h as usize)
            .checked_mul(w as usize)
            .and_then(|n| n.checked_mul(c as usize))
            .filter(|n| *n <= isize::MAX as usize / 2)
            .ok_or_else(|| invalid("RAW dimensions overflow"))?;
        if pixels.is_null() {
            return Err(invalid("LibRaw returned a null pixel buffer"));
        }
        // SAFETY: validated bitmap dimensions describe image->data (16-bit).
        let data = unsafe { std::slice::from_raw_parts(pixels, len) }.to_vec();
        Array3::from_shape_vec((h as usize, w as usize, c as usize), data).map_err(|e| invalid(e.to_string()))
    }

    /// Direct LibRaw postprocess to normalized linear f32 RGB (`[0, 1]`), optionally fusing
    /// 3x3 false-color median suppression without allocating an intermediate 16-bit copy.
    /// Produces bit-identical output to `postprocess` -> `v as f32 / 65535.0` -> `reduce_false_color`.
    pub fn postprocess_f32(
        &mut self,
        mode: DecodeMode,
        half_size: bool,
        reduce_fc: bool,
    ) -> Result<grainy_core::Image> {
        use rayon::prelude::*;
        ensure_parallel_hooks();
        let timing = grainy_core::timing::Span::new("load.raw_postprocess");
        let mut image_data = std::ptr::null();
        let mut image_pixels = 0usize;
        let mut curve_ptr = std::ptr::null();
        let (mut h, mut w, mut c, mut error) = (0u32, 0u32, 0u32, 0i32);
        let (mut soff, mut rstep, mut cstep) = (0i64, 0i64, 0i64);
        let mode_code = match mode {
            DecodeMode::Camera => 0,
            DecodeMode::Srgb => 1,
            DecodeMode::ProPhoto => 4,
        };
        // SAFETY: `self.handle` is uniquely borrowed; returned pointers refer into `self.handle`'s
        // `imgdata.image` and `imgdata.color.curve` and remain valid while `&mut self` is held.
        let ok = unsafe {
            gr_process_raw(
                self.handle.as_ptr(),
                mode_code,
                i32::from(half_size),
                &mut image_data,
                &mut image_pixels,
                &mut curve_ptr,
                &mut h,
                &mut w,
                &mut c,
                &mut soff,
                &mut rstep,
                &mut cstep,
                &mut error,
            )
        };
        drop(timing);
        if ok == 0 {
            return Err(decoder_error(error));
        }
        if image_data.is_null() || curve_ptr.is_null() || h == 0 || w == 0 || !matches!(c, 1 | 3) {
            return Err(invalid("LibRaw returned invalid direct image view"));
        }
        let (h, w, c) = (h as usize, w as usize, c as usize);
        let total_u16 = image_pixels.checked_mul(4).ok_or_else(|| invalid("RAW buffer size overflow"))?;
        // Verify affine index bounds at all four corners of [0..h) x [0..w).
        let max_y = (h - 1) as i64;
        let max_x = (w - 1) as i64;
        for &(cy, cx) in &[(0i64, 0i64), (0, max_x), (max_y, 0), (max_y, max_x)] {
            let idx = cy
                .checked_mul(rstep)
                .and_then(|ry| cx.checked_mul(cstep).and_then(|rx| soff.checked_add(ry)?.checked_add(rx)))
                .ok_or_else(|| invalid("RAW index overflow"))?;
            if idx < 0 || (idx as usize) >= image_pixels {
                return Err(invalid("LibRaw flip index out of bounds"));
            }
        }
        // SAFETY: `image_data` points to `image_pixels` 4-channel u16 pixels in `imgdata.image`,
        // and `curve_ptr` points to LibRaw's 65536-entry `imgdata.color.curve` LUT.
        let raw_u16 = unsafe { std::slice::from_raw_parts(image_data, total_u16) };
        let raw_px: &[[u16; 4]] = raw_u16.as_chunks::<4>().0;
        let curve = unsafe { std::slice::from_raw_parts(curve_ptr, 65536) };
        let identity_curve = curve.iter().enumerate().all(|(i, &v)| v as usize == i);

        let out_len = h.checked_mul(w).and_then(|n| n.checked_mul(3)).ok_or_else(|| invalid("RAW output overflow"))?;
        let mut out = vec![0.0_f32; out_len];

        if !reduce_fc || c != 3 || h < 3 || w < 3 {
            let _norm = grainy_core::timing::Span::new("load.normalize16");
            out.par_chunks_mut(w * 3).enumerate().for_each(|(y, out_row)| {
                let row_base = soff + (y as i64) * rstep;
                if c == 1 {
                    if identity_curve {
                        for (x, dst) in out_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                            let idx = (row_base + (x as i64) * cstep) as usize;
                            let v = raw_px[idx][0] as f32 / 65535.0;
                            *dst = [v, v, v];
                        }
                    } else {
                        for (x, dst) in out_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                            let idx = (row_base + (x as i64) * cstep) as usize;
                            let v = curve[raw_px[idx][0] as usize] as f32 / 65535.0;
                            *dst = [v, v, v];
                        }
                    }
                } else if cstep == 1 && identity_curve {
                    let src_row = &raw_px[row_base as usize..row_base as usize + w];
                    for (dst, px) in out_row.as_chunks_mut::<3>().0.iter_mut().zip(src_row) {
                        dst[0] = px[0] as f32 / 65535.0;
                        dst[1] = px[1] as f32 / 65535.0;
                        dst[2] = px[2] as f32 / 65535.0;
                    }
                } else if identity_curve {
                    for (x, dst) in out_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                        dst[0] = px[0] as f32 / 65535.0;
                        dst[1] = px[1] as f32 / 65535.0;
                        dst[2] = px[2] as f32 / 65535.0;
                    }
                } else {
                    for (x, dst) in out_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                        dst[0] = curve[px[0] as usize] as f32 / 65535.0;
                        dst[1] = curve[px[1] as usize] as f32 / 65535.0;
                        dst[2] = curve[px[2] as usize] as f32 / 65535.0;
                    }
                }
            });
            return Array3::from_shape_vec((h, w, 3), out).map_err(|e| invalid(e.to_string()));
        }

        let _fc = grainy_core::timing::Span::new("load.reduce_false_color");
        let use_avx2 = has_avx2();
        let rows = (grainy_core::parallel::TILE_PIXELS / w).max(1);
        out.par_chunks_mut(rows * w * 3).enumerate().for_each(|(band, output)| {
            let first = band * rows;
            let stop = first + output.len() / (w * 3);
            let top = first.saturating_sub(1);
            let bottom = (stop + 1).min(h);
            let halo_rows = bottom - top;
            let mut diff_rg = vec![0i32; halo_rows * w];
            let mut diff_bg = vec![0i32; halo_rows * w];
            let mut greens = vec![0.0_f32; (stop - first) * w];

            for y in top..bottom {
                let row_base = soff + (y as i64) * rstep;
                let hy = (y - top) * w;
                let rg_row = &mut diff_rg[hy..hy + w];
                let bg_row = &mut diff_bg[hy..hy + w];
                let green_row = if y >= first && y < stop {
                    let gy = (y - first) * w;
                    Some(&mut greens[gy..gy + w])
                } else {
                    None
                };
                if cstep == 1 && identity_curve {
                    let src_row = &raw_px[row_base as usize..row_base as usize + w];
                    if let Some(g_out) = green_row {
                        for (((px, rg), bg), g_slot) in
                            src_row.iter().zip(rg_row.iter_mut()).zip(bg_row.iter_mut()).zip(g_out.iter_mut())
                        {
                            let r = px[0] as f32 / 65535.0;
                            let g = px[1] as f32 / 65535.0;
                            let b = px[2] as f32 / 65535.0;
                            *g_slot = g;
                            *rg = f32_to_sortable(r - g);
                            *bg = f32_to_sortable(b - g);
                        }
                    } else {
                        for ((px, rg), bg) in src_row.iter().zip(rg_row.iter_mut()).zip(bg_row.iter_mut()) {
                            let r = px[0] as f32 / 65535.0;
                            let g = px[1] as f32 / 65535.0;
                            let b = px[2] as f32 / 65535.0;
                            *rg = f32_to_sortable(r - g);
                            *bg = f32_to_sortable(b - g);
                        }
                    }
                } else if identity_curve {
                    if let Some(g_out) = green_row {
                        for x in 0..w {
                            let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                            let r = px[0] as f32 / 65535.0;
                            let g = px[1] as f32 / 65535.0;
                            let b = px[2] as f32 / 65535.0;
                            g_out[x] = g;
                            rg_row[x] = f32_to_sortable(r - g);
                            bg_row[x] = f32_to_sortable(b - g);
                        }
                    } else {
                        for x in 0..w {
                            let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                            let r = px[0] as f32 / 65535.0;
                            let g = px[1] as f32 / 65535.0;
                            let b = px[2] as f32 / 65535.0;
                            rg_row[x] = f32_to_sortable(r - g);
                            bg_row[x] = f32_to_sortable(b - g);
                        }
                    }
                } else if let Some(g_out) = green_row {
                    for x in 0..w {
                        let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                        let r = curve[px[0] as usize] as f32 / 65535.0;
                        let g = curve[px[1] as usize] as f32 / 65535.0;
                        let b = curve[px[2] as usize] as f32 / 65535.0;
                        g_out[x] = g;
                        rg_row[x] = f32_to_sortable(r - g);
                        bg_row[x] = f32_to_sortable(b - g);
                    }
                } else {
                    for x in 0..w {
                        let px = &raw_px[(row_base + (x as i64) * cstep) as usize];
                        let r = curve[px[0] as usize] as f32 / 65535.0;
                        let g = curve[px[1] as usize] as f32 / 65535.0;
                        let b = curve[px[2] as usize] as f32 / 65535.0;
                        rg_row[x] = f32_to_sortable(r - g);
                        bg_row[x] = f32_to_sortable(b - g);
                    }
                }
            }

            for (dy, out_row) in output.chunks_exact_mut(w * 3).enumerate() {
                let y = first + dy;
                let y0 = (y.saturating_sub(1) - top) * w;
                let y1 = (y - top) * w;
                let y2 = ((y + 1).min(h - 1) - top) * w;
                false_color_row(
                    [&diff_rg[y0..y0 + w], &diff_rg[y1..y1 + w], &diff_rg[y2..y2 + w]],
                    [&diff_bg[y0..y0 + w], &diff_bg[y1..y1 + w], &diff_bg[y2..y2 + w]],
                    &greens[dy * w..(dy + 1) * w],
                    out_row,
                    use_avx2,
                );
            }
        });
        Array3::from_shape_vec((h, w, 3), out).map_err(|e| invalid(e.to_string()))
    }
}
impl Drop for RawFile {
    fn drop(&mut self) {
        /* SAFETY: handle is owned and destroyed exactly once. */
        unsafe { gr_close(self.handle.as_ptr()) }
    }
}

/// Embedded preview payload extracted directly from a RAW container without demosaicing.
#[derive(Clone, Debug)]
pub enum EmbeddedThumb {
    /// Embedded JPEG bitstream (most DSLR/mirrorless RAWs).
    Jpeg(Vec<u8>),
    /// Uncompressed 8-bit RGB bitmap preview.
    Rgb8 { width: u32, height: u32, data: Vec<u8> },
}

/// Fast-path embedded RAW thumbnail plus camera orientation and full sensor dimensions.
#[derive(Clone, Debug)]
pub struct RawThumbnail {
    pub image: EmbeddedThumb,
    /// LibRaw orientation code (`0` normal, `3` 180°, `5` 90° CCW, `6` 90° CW).
    pub flip: i32,
    /// Oriented full-resolution dimensions `(width, height)`.
    pub full_size: (u32, u32),
}

/// Extracts the camera's embedded thumbnail/preview from a RAW file without unpacking or demosaicing
/// the sensor mosaic (`~1–3 ms` vs `~300–600 ms` full RAW decode).
pub fn extract_thumbnail(path: impl AsRef<Path>) -> Result<RawThumbnail> {
    let _timing = grainy_core::timing::Span::new("load.raw_extract_thumb");
    #[cfg(windows)]
    let encoded: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        let mut v: Vec<u16> = path.as_ref().as_os_str().encode_wide().collect();
        if v.contains(&0) {
            return Err(invalid("NUL in RAW path"));
        }
        v.push(0);
        v
    };
    #[cfg(not(windows))]
    let encoded = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(path.as_ref().as_os_str().as_bytes()).map_err(|_| invalid("NUL in RAW path"))?
    };
    let (mut is_jpeg, mut data_size, mut w, mut h, mut colors, mut bits) = (0, 0, 0, 0, 0, 0);
    let (mut flip, mut full_w, mut full_h, mut error) = (0, 0, 0, 0);
    let mut data: *const u8 = std::ptr::null();
    // SAFETY: encoded path is NUL-terminated and lives for the synchronous FFI call; returned
    // LibRaw buffer is freed via ImageGuard below.
    let handle = unsafe {
        gr_extract_thumb(
            encoded.as_ptr().cast(),
            &mut is_jpeg,
            &mut data,
            &mut data_size,
            &mut w,
            &mut h,
            &mut colors,
            &mut bits,
            &mut flip,
            &mut full_w,
            &mut full_h,
            &mut error,
        )
    };
    if handle.is_null() {
        return Err(decoder_error(error));
    }
    struct ThumbGuard(*mut c_void);
    impl Drop for ThumbGuard {
        fn drop(&mut self) {
            /* SAFETY: unique LibRaw thumbnail allocation. */
            unsafe { gr_free_image(self.0) }
        }
    }
    let _guard = ThumbGuard(handle);
    if data.is_null() || data_size == 0 || data_size > 64 * 1024 * 1024 {
        return Err(invalid("empty or oversized RAW embedded thumbnail"));
    }
    // SAFETY: LibRaw guarantees `data` holds `data_size` initialized bytes until `gr_free_image`.
    let bytes = unsafe { std::slice::from_raw_parts(data, data_size as usize) }.to_vec();
    let image = if is_jpeg != 0 {
        EmbeddedThumb::Jpeg(bytes)
    } else if bits == 8 && colors == 3 && (w as usize).saturating_mul(h as usize).saturating_mul(3) == bytes.len() {
        EmbeddedThumb::Rgb8 { width: w, height: h, data: bytes }
    } else {
        return Err(invalid("unsupported RAW embedded thumbnail format"));
    };
    Ok(RawThumbnail { image, flip, full_size: (full_w, full_h) })
}

pub(crate) fn prophoto_srgb(a: &grainy_core::Image) -> Result<grainy_core::Image> {
    use rayon::prelude::*;
    let _timing = grainy_core::timing::Span::new("raw.cms");
    let input = a.as_standard_layout();
    let slice = input.as_slice().ok_or_else(|| invalid("noncontiguous RGB"))?;
    let mut data = vec![0f32; slice.len()];
    // Every job owns its transform (LittleCMS transforms contain mutable state).
    // Independent pixels keep the same ICC round-trip and native arithmetic.
    data.par_chunks_mut(3 * 128 * 1024).zip(slice.par_chunks(3 * 128 * 1024)).try_for_each(|(dst, src)| {
        // SAFETY: nonoverlapping slices contain count*3 f32 samples each.
        let code = unsafe { gr_prophoto_srgb(src.as_ptr(), dst.as_mut_ptr(), (src.len() / 3) as u32) };
        if code != 0 {
            return Err(invalid("LittleCMS transform failed"));
        }
        Ok(())
    })?;
    Array3::from_shape_vec(a.raw_dim(), data).map_err(|e| invalid(e.to_string()))
}

#[inline(always)]
pub(crate) fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Exact order-preserving bijection between `f32` (`f32::total_cmp`) and signed `i32`.
#[inline(always)]
pub(crate) fn f32_to_sortable(v: f32) -> i32 {
    let b = v.to_bits() as i32;
    b ^ (((b >> 31) as u32) >> 1) as i32
}

#[inline(always)]
pub(crate) fn sortable_to_f32(s: i32) -> f32 {
    let b = s ^ (((s >> 31) as u32) >> 1) as i32;
    f32::from_bits(b as u32)
}

#[inline(always)]
pub(crate) fn median9_i32(mut p: [i32; 9]) -> i32 {
    #[inline(always)]
    fn mm(a: i32, b: i32) -> (i32, i32) {
        (a.min(b), a.max(b))
    }
    (p[1], p[2]) = mm(p[1], p[2]);
    (p[4], p[5]) = mm(p[4], p[5]);
    (p[7], p[8]) = mm(p[7], p[8]);
    (p[0], p[1]) = mm(p[0], p[1]);
    (p[3], p[4]) = mm(p[3], p[4]);
    (p[6], p[7]) = mm(p[6], p[7]);
    (p[1], p[2]) = mm(p[1], p[2]);
    (p[4], p[5]) = mm(p[4], p[5]);
    (p[7], p[8]) = mm(p[7], p[8]);
    p[3] = p[0].max(p[3]);
    p[5] = p[5].min(p[8]);
    (p[4], p[7]) = mm(p[4], p[7]);
    p[6] = p[3].max(p[6]);
    p[4] = p[1].max(p[4]);
    p[2] = p[2].min(p[5]);
    p[4] = p[4].min(p[7]);
    (p[4], p[2]) = mm(p[4], p[2]);
    p[4] = p[6].max(p[4]);
    p[4].min(p[2])
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn median9_8_avx2(r0: *const i32, r1: *const i32, r2: *const i32) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    macro_rules! load {
        ($p:expr, $off:expr) => {
            _mm256_loadu_si256($p.offset($off) as *const __m256i)
        };
    }
    macro_rules! cmp {
        ($a:ident, $b:ident) => {
            let lo = _mm256_min_epi32($a, $b);
            let hi = _mm256_max_epi32($a, $b);
            $a = lo;
            $b = hi;
        };
    }
    let mut v0 = load!(r0, -1);
    let mut v1 = load!(r0, 0);
    let mut v2 = load!(r0, 1);
    let mut v3 = load!(r1, -1);
    let mut v4 = load!(r1, 0);
    let mut v5 = load!(r1, 1);
    let mut v6 = load!(r2, -1);
    let mut v7 = load!(r2, 0);
    let mut v8 = load!(r2, 1);
    cmp!(v1, v2);
    cmp!(v4, v5);
    cmp!(v7, v8);
    cmp!(v0, v1);
    cmp!(v3, v4);
    cmp!(v6, v7);
    cmp!(v1, v2);
    cmp!(v4, v5);
    cmp!(v7, v8);
    v3 = _mm256_max_epi32(v0, v3);
    v5 = _mm256_min_epi32(v5, v8);
    cmp!(v4, v7);
    v6 = _mm256_max_epi32(v3, v6);
    v4 = _mm256_max_epi32(v1, v4);
    v2 = _mm256_min_epi32(v2, v5);
    v4 = _mm256_min_epi32(v4, v7);
    cmp!(v4, v2);
    v4 = _mm256_max_epi32(v6, v4);
    _mm256_min_epi32(v4, v2)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn false_color_interior_avx2(
    rg: [&[i32]; 3],
    bg: [&[i32]; 3],
    green: &[f32],
    out_row: &mut [f32],
    start: usize,
    end: usize,
) -> usize {
    use std::arch::x86_64::*;
    let mut x = start;
    let rg0 = rg[0].as_ptr();
    let rg1 = rg[1].as_ptr();
    let rg2 = rg[2].as_ptr();
    let bg0 = bg[0].as_ptr();
    let bg1 = bg[1].as_ptr();
    let bg2 = bg[2].as_ptr();
    let g_ptr = green.as_ptr();
    let mut r_buf = [0.0_f32; 8];
    let mut b_buf = [0.0_f32; 8];
    while x + 8 <= end {
        let m_rg = median9_8_avx2(rg0.add(x), rg1.add(x), rg2.add(x));
        let m_bg = median9_8_avx2(bg0.add(x), bg1.add(x), bg2.add(x));
        let f_rg = _mm256_castsi256_ps(_mm256_xor_si256(m_rg, _mm256_srli_epi32(_mm256_srai_epi32(m_rg, 31), 1)));
        let f_bg = _mm256_castsi256_ps(_mm256_xor_si256(m_bg, _mm256_srli_epi32(_mm256_srai_epi32(m_bg, 31), 1)));
        let g = _mm256_loadu_ps(g_ptr.add(x));
        _mm256_storeu_ps(r_buf.as_mut_ptr(), _mm256_add_ps(f_rg, g));
        _mm256_storeu_ps(b_buf.as_mut_ptr(), _mm256_add_ps(f_bg, g));
        let dst = &mut out_row[x * 3..(x + 8) * 3];
        let g_slice = &green[x..x + 8];
        for i in 0..8 {
            dst[i * 3] = r_buf[i];
            dst[i * 3 + 1] = g_slice[i];
            dst[i * 3 + 2] = b_buf[i];
        }
        x += 8;
    }
    x
}

pub(crate) fn false_color_row(rg: [&[i32]; 3], bg: [&[i32]; 3], green: &[f32], out_row: &mut [f32], use_avx2: bool) {
    let w = green.len();
    debug_assert!(w >= 3 && out_row.len() == w * 3);
    // Left border (x = 0, replicated x = 0).
    let g0 = green[0];
    let r0 = sortable_to_f32(median9_i32([
        rg[0][0], rg[0][0], rg[0][1], rg[1][0], rg[1][0], rg[1][1], rg[2][0], rg[2][0], rg[2][1],
    ]));
    let b0 = sortable_to_f32(median9_i32([
        bg[0][0], bg[0][0], bg[0][1], bg[1][0], bg[1][0], bg[1][1], bg[2][0], bg[2][0], bg[2][1],
    ]));
    out_row[0] = r0 + g0;
    out_row[1] = g0;
    out_row[2] = b0 + g0;

    let mut x = 1usize;
    let end = w - 1;
    #[cfg(target_arch = "x86_64")]
    if use_avx2 && x + 8 <= end {
        // SAFETY: `use_avx2` verified via `is_x86_feature_detected!("avx2")`, and `1 <= x`, `x + 8 <= w - 1`
        // ensures `x - 1 >= 0` and `(x + 7) + 1 < w` for all three row slices.
        x = unsafe { false_color_interior_avx2(rg, bg, green, out_row, x, end) };
    }
    let _ = use_avx2;
    while x < end {
        let g = green[x];
        let r = sortable_to_f32(median9_i32([
            rg[0][x - 1],
            rg[0][x],
            rg[0][x + 1],
            rg[1][x - 1],
            rg[1][x],
            rg[1][x + 1],
            rg[2][x - 1],
            rg[2][x],
            rg[2][x + 1],
        ]));
        let b = sortable_to_f32(median9_i32([
            bg[0][x - 1],
            bg[0][x],
            bg[0][x + 1],
            bg[1][x - 1],
            bg[1][x],
            bg[1][x + 1],
            bg[2][x - 1],
            bg[2][x],
            bg[2][x + 1],
        ]));
        let o = x * 3;
        out_row[o] = r + g;
        out_row[o + 1] = g;
        out_row[o + 2] = b + g;
        x += 1;
    }

    // Right border (x = w - 1, replicated x = w - 1).
    let last = w - 1;
    let gl = green[last];
    let rl = sortable_to_f32(median9_i32([
        rg[0][last - 1],
        rg[0][last],
        rg[0][last],
        rg[1][last - 1],
        rg[1][last],
        rg[1][last],
        rg[2][last - 1],
        rg[2][last],
        rg[2][last],
    ]));
    let bl = sortable_to_f32(median9_i32([
        bg[0][last - 1],
        bg[0][last],
        bg[0][last],
        bg[1][last - 1],
        bg[1][last],
        bg[1][last],
        bg[2][last - 1],
        bg[2][last],
        bg[2][last],
    ]));
    let o = last * 3;
    out_row[o] = rl + gl;
    out_row[o + 1] = gl;
    out_row[o + 2] = bl + gl;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_camera_cms_matches_serial_native_pixels() {
        let image = Array3::from_shape_fn((531, 523, 3), |(y, x, c)| {
            ((y * 701 + x * 131 + c * 17) % 65536) as f32 / 16384.0 - 0.5
        });
        let strided = image.permuted_axes([1, 0, 2]);
        let input = strided.as_standard_layout().to_owned();
        let slice = input.as_slice().unwrap();
        let mut serial = vec![0f32; slice.len()];
        // SAFETY: disjoint owned buffers each contain count*3 f32 samples.
        assert_eq!(unsafe { gr_prophoto_srgb(slice.as_ptr(), serial.as_mut_ptr(), (slice.len() / 3) as u32) }, 0);
        let expected: Vec<_> = serial.iter().map(|x| x.to_bits()).collect();
        for threads in [1, 2, 4] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let actual = pool.install(|| prophoto_srgb(&strided)).unwrap();
            assert_eq!(actual.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn avx2_false_color_row_matches_scalar_bits() {
        let vals = [f32::NEG_INFINITY, -f32::MAX, -1.5, -0.0, 0.0, 0.25, 1.0, f32::MAX, f32::INFINITY];
        for w in [3, 8, 9, 10, 11, 17, 18, 19, 64, 101] {
            let mk = |seed: usize| -> Vec<i32> {
                (0..w).map(|x| f32_to_sortable(vals[(x * 7 + seed * 13 + x * seed) % vals.len()])).collect()
            };
            let rg0 = mk(1);
            let rg1 = mk(2);
            let rg2 = mk(3);
            let bg0 = mk(4);
            let bg1 = mk(5);
            let bg2 = mk(6);
            let green: Vec<f32> = (0..w).map(|x| ((x * 37) % 100) as f32 / 100.0).collect();
            let mut scalar = vec![0.0_f32; w * 3];
            let mut simd = vec![0.0_f32; w * 3];
            false_color_row([&rg0, &rg1, &rg2], [&bg0, &bg1, &bg2], &green, &mut scalar, false);
            false_color_row([&rg0, &rg1, &rg2], [&bg0, &bg1, &bg2], &green, &mut simd, has_avx2());
            assert_eq!(
                simd.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "width {w}"
            );
        }
    }
}
