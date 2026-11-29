//! Compress each unmodified upstream XML file independently for lazy, bounded inflation.
use flate2::{write::ZlibEncoder, Compression};
use std::{env, fmt::Write as _, fs, io::Write as _, path::PathBuf};

fn main() -> std::io::Result<()> {
    let dir = PathBuf::from("data/lensfun");
    println!("cargo:rerun-if-changed={}", dir.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut files = fs::read_dir(dir)?.map(|entry| entry.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|p| p.extension().is_some_and(|e| e == "xml"));
    files.sort();
    let mut list = String::from("pub(crate) const FILES: &[(&str, &[u8])] = &[\n");
    for path in files {
        let name = path.file_name().unwrap().to_str().unwrap();
        let mut encoder = ZlibEncoder::new(fs::File::create(out.join(format!("{name}.z")))?, Compression::best());
        encoder.write_all(&fs::read(&path)?)?;
        encoder.finish()?;
        writeln!(list, "({name:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}.z\"))),").unwrap();
    }
    list.push_str("];\n");
    fs::write(out.join("builtin_files.rs"), list)
}
