//! The Lensfun database that ships inside the program (`data/lensfun/`, unmodified; see `NOTICE`).
include!(concat!(env!("OUT_DIR"), "/builtin_files.rs"));

/// Number of embedded database files.
pub fn file_count() -> usize {
    FILES.len()
}
