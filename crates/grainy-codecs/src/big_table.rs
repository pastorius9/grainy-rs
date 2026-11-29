//! Adobe big tables pack little-endian base-85 digits around a size-prefixed zlib stream.
use std::io::Read;

pub fn decode(text: &str) -> Result<Vec<u8>, String> {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?`'|()[]{}@%$#";
    const MAX: usize = 32 * 1024 * 1024;
    if text.len() > MAX * 5 / 4 {
        return Err("Big table is too large".into());
    }
    let mut digits = [u8::MAX; 256];
    for (i, &ch) in ALPHABET.iter().enumerate() {
        digits[ch as usize] = i as u8;
    }
    let mut bytes = Vec::new();
    let mut acc = 0u64;
    let mut n = 0;
    for ch in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let d = digits[ch as usize];
        if d == u8::MAX {
            return Err("Invalid big table encoding".into());
        }
        acc += u64::from(d) * 85u64.pow(n);
        n += 1;
        if n == 5 {
            bytes.extend(u32::try_from(acc).map_err(|_| "Big table overflow")?.to_le_bytes());
            n = 0;
            acc = 0;
        }
    }
    if n == 1 {
        return Err("Truncated big table".into());
    }
    if n > 1 {
        bytes.extend(&acc.to_le_bytes()[..n as usize - 1]);
    }
    let (size, compressed) = bytes.split_at_checked(4).ok_or("Missing big table length")?;
    let size = u32::from_le_bytes(size.try_into().unwrap()) as usize;
    if size > MAX {
        return Err("Big table expands beyond limit".into());
    }
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(compressed)
        .take(size as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() != size {
        return Err("Big table size mismatch".into());
    }
    Ok(out)
}
