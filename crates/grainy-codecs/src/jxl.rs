//! Static libjxl encoder. The C shim owns the encoder and runner for one frame.
use crate::{codec, invalid, ExportOptions, Result};
use grainy_core::Image;
use std::ffi::c_void;

unsafe extern "C" {
    fn grainy_jxl_encode(
        pixels: *const c_void,
        len: usize,
        width: u32,
        height: u32,
        bits: i32,
        distance: f32,
        threads: usize,
        icc: *const u8,
        icc_len: usize,
        exif: *const u8,
        exif_len: usize,
        xmp: *const u8,
        xmp_len: usize,
        write_chunk: extern "C" fn(*mut c_void, *const u8, usize) -> i32,
        out: *mut c_void,
    ) -> i32;
}

extern "C" fn append(out: *mut c_void, chunk: *const u8, len: usize) -> i32 {
    // The encoder calls synchronously, on the calling thread, with a live output vector and buffer.
    let bytes = unsafe { &mut *out.cast::<Vec<u8>>() };
    if bytes.try_reserve(len).is_err() {
        return 0;
    }
    bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(chunk, len) });
    1
}

pub(crate) fn encode(
    image: &Image,
    options: &ExportOptions,
    icc: &[u8],
    exif: Option<&[u8]>,
    xmp: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let (height, width, _) = image.dim();
    let width = u32::try_from(width).map_err(codec)?;
    let height = u32::try_from(height).map_err(codec)?;
    let exif =
        exif.map(|value| [&[0; 4][..], value.strip_prefix(b"Exif\0\0").unwrap_or(value)].concat()).unwrap_or_default();
    let xmp = xmp.unwrap_or_default();
    let distance = if options.jxl_lossless { 0. } else { crate::jxl_distance(options.quality)? as f32 };
    let p8;
    let p16;
    let (pixels, len, bits) = if options.jxl_8bit {
        p8 = if options.dither { crate::quantize8_dithered(image)? } else { crate::quantize8(image)? };
        let slice = p8.as_slice().ok_or_else(|| invalid("noncontiguous JXL pixels"))?;
        (slice.as_ptr().cast(), std::mem::size_of_val(slice), 8)
    } else {
        p16 = crate::quantize16(image)?;
        let slice = p16.as_slice().ok_or_else(|| invalid("noncontiguous JXL pixels"))?;
        (slice.as_ptr().cast(), std::mem::size_of_val(slice), 16)
    };
    let mut out = Vec::new();
    // All pointers borrow live, correctly sized buffers for this synchronous call.
    let status = unsafe {
        grainy_jxl_encode(
            pixels,
            len,
            width,
            height,
            bits,
            distance,
            rayon::current_num_threads().min(8),
            icc.as_ptr(),
            icc.len(),
            exif.as_ptr(),
            exif.len(),
            xmp.as_ptr(),
            xmp.len(),
            append,
            (&mut out as *mut Vec<u8>).cast(),
        )
    };
    if status != 0 {
        return Err(codec(format!("libjxl encoder error {status}")));
    }
    Ok(out)
}
