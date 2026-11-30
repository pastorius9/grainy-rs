//! Input-path protection and exclusive publication of exported files.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::user_paths::{self, Environment, System};
use unicode_normalization::UnicodeNormalization;

/// Reason why replacing an existing destination file was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverwriteRefusal {
    /// Destination matches an original photo (catalog original, batch source, or RAW file on rendered export).
    OriginalProtected,
    /// Destination matches an original photo's `.xmp` sidecar.
    SidecarProtected,
    /// Destination matches an active auxiliary input (such as the watermark PNG).
    AuxiliaryInputProtected,
    /// Overwrite was not enabled for this write.
    OverwriteNotAllowed,
    /// Accompanying `.xmp` sidecar is a symlink, hard link, directory or path alias.
    SidecarUnsafeTarget,
    /// Filesystem verification check failed; fail closed on any doubt.
    CheckFailed,
}

impl OverwriteRefusal {
    /// Stable English message for MCP protocol, CLI and logs.
    pub fn english_message(&self) -> &'static str {
        match self {
            Self::OriginalProtected => "cannot overwrite an original photo",
            Self::SidecarProtected => "cannot overwrite an original photo's .xmp sidecar",
            Self::AuxiliaryInputProtected => "cannot overwrite an input file used by this export",
            Self::OverwriteNotAllowed => "cannot overwrite existing file",
            Self::SidecarUnsafeTarget => "cannot overwrite: .xmp sidecar is not a safe regular file",
            Self::CheckFailed => "cannot overwrite: could not verify destination file",
        }
    }

    /// Korean source message matching `grainy-app/src/text.rs` translation keys.
    pub fn korean_message(&self) -> &'static str {
        match self {
            Self::OriginalProtected => "원본 사진에는 덮어쓸 수 없습니다.",
            Self::SidecarProtected => "원본 사진의 XMP 파일에는 덮어쓸 수 없습니다.",
            Self::AuxiliaryInputProtected => "내보내기에 사용하는 입력 파일에는 덮어쓸 수 없습니다.",
            Self::OverwriteNotAllowed => "기존 파일에는 덮어쓸 수 없습니다.",
            Self::SidecarUnsafeTarget => "함께 있는 XMP 파일이 안전한 일반 파일이 아니어서 덮어쓰지 않았습니다.",
            Self::CheckFailed => "대상 파일을 확인할 수 없어 덮어쓰지 않았습니다.",
        }
    }

    pub fn message(&self, english: bool) -> &'static str {
        if english {
            self.english_message()
        } else {
            self.korean_message()
        }
    }
}

impl std::fmt::Display for OverwriteRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.english_message())
    }
}

/// Errors returned by [`write_export_bytes`] and [`write_original_and_sidecar`].
#[derive(Debug, thiserror::Error)]
pub enum ExportWriteError {
    #[error("{0}")]
    Refused(OverwriteRefusal),
    #[error("export cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Inputs reserved by a job, including missing catalog originals and their sidecars.
#[derive(Clone, Default, Debug)]
pub struct OverwriteGuard {
    pub protected_originals: Arc<HashSet<String>>,
    pub protected_sidecars: Arc<HashSet<String>>,
    pub protected_auxiliary: Arc<HashSet<String>>,
}

impl OverwriteGuard {
    /// Returns true if `path` (as written, resolved, or canonicalized) matches a protected original.
    pub fn is_protected_original(&self, path: &Path) -> bool {
        matches_path_set(&self.protected_originals, path)
    }

    /// Returns true if `path` matches a protected original sidecar.
    pub fn is_protected_sidecar(&self, path: &Path) -> bool {
        matches_path_set(&self.protected_sidecars, path)
    }

    /// Returns true if `path` matches a protected auxiliary input (such as a watermark PNG).
    pub fn is_protected_auxiliary(&self, path: &Path) -> bool {
        matches_path_set(&self.protected_auxiliary, path)
    }
}

// ---- Path normalization & comparison ------------------------------------------------------------

/// Strip Windows verbatim `\\?\` / `\\?\UNC\` prefixes so stored paths are readable and consistent.
pub fn strip_verbatim_prefix(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
    }
}

/// Platform path key matching `grainy_catalog::folders::Platform::native().path_key`.
pub fn platform_path_key(path: &str) -> String {
    let system = System::current();
    let sep = if system == System::Windows { "\\" } else { "/" };
    let owned = if system == System::Windows { path.replace('/', "\\") } else { path.to_owned() };
    let mut rest = owned.as_str();
    let mut anchor = String::new();
    if system == System::Windows && rest.starts_with(r"\\") {
        let bits: Vec<&str> = rest[2..].splitn(3, '\\').collect();
        if bits.len() >= 2 {
            anchor = format!("\\\\{}\\{}\\", bits[0], bits[1]);
            rest = bits.get(2).copied().unwrap_or("");
        }
    } else if system == System::Windows && rest.as_bytes().get(1) == Some(&b':') && rest.is_char_boundary(2) {
        anchor = rest[..2].to_owned();
        rest = &rest[2..];
        if rest.starts_with(sep) {
            anchor.push_str(sep);
            rest = rest.trim_start_matches(sep);
        }
    } else if rest.starts_with(sep) {
        anchor = if system != System::Windows && rest.starts_with("//") && !rest.starts_with("///") {
            "//".to_owned()
        } else {
            sep.to_owned()
        };
        rest = rest.trim_start_matches(sep);
    }
    let mut parts: Vec<String> = Vec::new();
    for part in rest.split(sep).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            if parts.last().is_some_and(|x| x != "..") {
                parts.pop();
            } else if !anchor.ends_with(sep) {
                parts.push(part.to_owned());
            }
        } else {
            parts.push(part.to_owned());
        }
    }
    let joined = format!("{anchor}{}", parts.join(sep));
    let normalized = if joined.is_empty() { ".".to_owned() } else { joined };
    match system {
        System::Windows => normalized.to_lowercase(),
        System::MacOs => normalized.nfc().collect::<String>().to_lowercase(),
        System::Other => normalized,
    }
}

/// Resolve the deepest existing ancestor via `canonicalize` and append any missing tail lexically.
pub fn resolved_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(found) => {
                let mut result = PathBuf::from(strip_verbatim_prefix(&found));
                for part in tail.into_iter().rev() {
                    result.push(part);
                }
                return Ok(normalize_lexical(&result));
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
                let (Some(name), Some(parent)) = (ancestor.file_name(), ancestor.parent()) else {
                    return Ok(normalize_lexical(&absolute));
                };
                tail.push(name.to_owned());
                ancestor = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonical path key of `path` (resolving existing symlinks/junctions/8.3 names when possible).
pub fn resolved_path_key(path: &Path) -> String {
    let real = resolved_path(path).unwrap_or_else(|_| path.to_path_buf());
    platform_path_key(&strip_verbatim_prefix(&real))
}

/// Sidecar `.xmp` path key corresponding to `path`.
pub fn sidecar_path_key(path: &Path) -> String {
    let real = resolved_path(path).unwrap_or_else(|_| path.to_path_buf());
    let side = with_xmp_extension(&real);
    platform_path_key(&strip_verbatim_prefix(&side))
}

/// Replace the final extension of `path` with `.xmp` (matching `Path.with_suffix('.xmp')`).
pub fn with_xmp_extension(path: &Path) -> PathBuf {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return path.with_extension("xmp");
    };
    let stem_len = match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => i,
        _ => name.len(),
    };
    let side_name = format!("{}.xmp", &name[..stem_len]);
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(side_name),
        _ => PathBuf::from(side_name),
    }
}

/// Add both as-written and resolved keys for `path` into `set`.
pub fn insert_protected_path(set: &mut HashSet<String>, path: &Path) {
    let raw = strip_verbatim_prefix(path);
    if !raw.is_empty() {
        set.insert(platform_path_key(&raw));
        set.insert(resolved_path_key(path));
        if let Ok(canon) = fs::canonicalize(path) {
            set.insert(platform_path_key(&strip_verbatim_prefix(&canon)));
        }
    }
}

/// Whether two paths refer to the same file (platform-aware case/Unicode folding + canonicalization).
pub fn same_target_path(a: &Path, b: &Path) -> bool {
    let raw_a = strip_verbatim_prefix(a);
    let raw_b = strip_verbatim_prefix(b);
    if raw_a.is_empty() || raw_b.is_empty() {
        return false;
    }
    if platform_path_key(&raw_a) == platform_path_key(&raw_b) {
        return true;
    }
    if resolved_path_key(a) == resolved_path_key(b) {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        if platform_path_key(&strip_verbatim_prefix(&ca)) == platform_path_key(&strip_verbatim_prefix(&cb)) {
            return true;
        }
    }
    false
}

fn matches_path_set(set: &HashSet<String>, path: &Path) -> bool {
    if set.is_empty() {
        return false;
    }
    let raw = strip_verbatim_prefix(path);
    if set.contains(&platform_path_key(&raw)) || set.contains(&resolved_path_key(path)) {
        return true;
    }
    if let Ok(canon) = fs::canonicalize(path) {
        if set.contains(&platform_path_key(&strip_verbatim_prefix(&canon))) {
            return true;
        }
    }
    false
}

fn is_windows_reserved_device(name: &str) -> bool {
    let base: String = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| match c {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            other => other,
        })
        .collect();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
}

/// Validate that `subfolder` resolves to a direct non-symlink child directory inside `base`
/// and does not point into Grainy's protected folders.
pub fn resolve_safe_subfolder(base: &Path, subfolder: &str) -> Result<PathBuf, String> {
    if subfolder.is_empty() {
        return Ok(base.to_path_buf());
    }
    let bad = subfolder.chars().count() > 80
        || subfolder == "."
        || subfolder == ".."
        || subfolder.ends_with(['.', ' '])
        || subfolder.starts_with(' ')
        || subfolder.chars().any(|c| "<>:\"/\\|?*".contains(c) || c.is_control())
        || is_windows_reserved_device(subfolder);
    if bad {
        return Err("subfolder must be one valid folder name without path separators".into());
    }
    let child = base.join(subfolder);
    if let Ok(meta) = fs::symlink_metadata(&child) {
        if meta.file_type().is_symlink() {
            return Err("subfolder must not be a symbolic link or junction".into());
        }
        if !meta.file_type().is_dir() {
            return Err("subfolder path already exists as a file".into());
        }
    }
    let resolved_base = resolved_path(base).map_err(|e| format!("cannot resolve export folder: {e}"))?;
    let resolved_child = resolved_path(&child).map_err(|e| format!("cannot resolve subfolder: {e}"))?;
    let child_parent = resolved_child.parent().map(strip_verbatim_prefix).unwrap_or_default();
    if platform_path_key(&child_parent) != platform_path_key(&strip_verbatim_prefix(&resolved_base)) {
        return Err("subfolder must stay directly inside the chosen export folder".into());
    }
    let resolved_name = resolved_child.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name_matches = match System::current() {
        System::Windows => resolved_name.to_lowercase() == subfolder.to_lowercase(),
        System::MacOs => {
            resolved_name.nfc().collect::<String>().to_lowercase() == subfolder.nfc().collect::<String>().to_lowercase()
        }
        System::Other => resolved_name == subfolder,
    };
    if !name_matches {
        return Err("subfolder must not be a symbolic link or junction".into());
    }
    if user_paths::is_oracle_folder(&resolved_child, &Environment::current()) {
        return Err("the Python Grainy folder is read-only".into());
    }
    Ok(child)
}

fn check_protected(
    target: &Path,
    source: Option<&Path>,
    guard: &OverwriteGuard,
    for_sidecar: bool,
) -> Result<(), OverwriteRefusal> {
    if let Some(src) = source.filter(|s| !s.as_os_str().is_empty()) {
        if same_target_path(src, target) {
            return Err(OverwriteRefusal::OriginalProtected);
        }
        if for_sidecar {
            let src_sidecar = with_xmp_extension(src);
            if same_target_path(&src_sidecar, target) {
                return Err(OverwriteRefusal::SidecarProtected);
            }
        }
    }
    if guard.is_protected_original(target) {
        return Err(OverwriteRefusal::OriginalProtected);
    }
    if for_sidecar && guard.is_protected_sidecar(target) {
        return Err(OverwriteRefusal::SidecarProtected);
    }
    if guard.is_protected_auxiliary(target) {
        return Err(OverwriteRefusal::AuxiliaryInputProtected);
    }
    Ok(())
}

/// Check the proposed name early. Publication also uses an atomic no-replace operation.
pub fn preflight_file(target: &Path, source: Option<&Path>, guard: &OverwriteGuard) -> Result<(), OverwriteRefusal> {
    check_protected(target, source, guard, false)?;
    require_unused(target)
}

fn require_unused(target: &Path) -> Result<(), OverwriteRefusal> {
    match fs::symlink_metadata(target) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(OverwriteRefusal::CheckFailed),
        Ok(_) => Err(OverwriteRefusal::OverwriteNotAllowed),
    }
}

pub fn preflight_original_pair(
    photo: &Path,
    sidecar: &Path,
    source: &Path,
    guard: &OverwriteGuard,
) -> Result<(), OverwriteRefusal> {
    if same_target_path(photo, sidecar) {
        return Err(OverwriteRefusal::SidecarUnsafeTarget);
    }
    preflight_file(photo, Some(source), guard)?;
    check_protected(sidecar, Some(source), guard, true)?;
    require_unused(sidecar)
}

// ---- Shared atomic writers ----------------------------------------------------------------------

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::SeqCst))
}

fn create_stage_in(parent: &Path) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".grainy-export-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o644));
    }
    builder.tempfile_in(parent)
}

fn parent_of(file: &Path) -> &Path {
    file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), ExportWriteError> {
    if is_cancelled(cancel) {
        Err(ExportWriteError::Cancelled)
    } else {
        Ok(())
    }
}

fn publish(stage: tempfile::NamedTempFile, destination: &Path) -> Result<(), ExportWriteError> {
    stage.into_temp_path().persist_noclobber(destination).map_err(|err| {
        if err.error.kind() == io::ErrorKind::AlreadyExists {
            ExportWriteError::Refused(OverwriteRefusal::OverwriteNotAllowed)
        } else {
            ExportWriteError::Io(err.error)
        }
    })
}

pub fn write_export_bytes(
    output: &Path,
    source: Option<&Path>,
    bytes: &[u8],
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportWriteError> {
    check_cancel(cancel)?;
    preflight_file(output, source, guard).map_err(ExportWriteError::Refused)?;
    let parent = parent_of(output);
    fs::create_dir_all(parent)?;
    let mut stage = create_stage_in(parent)?;
    stage.write_all(bytes)?;
    stage.flush()?;
    check_cancel(cancel)?;
    publish(stage, output)
}

/// Stage the photo before publishing either name. Existing files are never renamed or removed.
/// Publishing the XMP first ensures a failed sidecar write cannot leave a newly visible photo.
pub fn write_original_and_sidecar(
    source_original: &Path,
    dest_original: &Path,
    dest_sidecar: &Path,
    xmp_bytes: &[u8],
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportWriteError> {
    check_cancel(cancel)?;
    preflight_original_pair(dest_original, dest_sidecar, source_original, guard).map_err(ExportWriteError::Refused)?;
    let mut incoming = File::open(source_original)?;
    if !incoming.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file").into());
    }
    fs::create_dir_all(parent_of(dest_original))?;
    fs::create_dir_all(parent_of(dest_sidecar))?;
    let mut photo = create_stage_in(parent_of(dest_original))?;
    let mut buf = vec![0; 256 * 1024];
    loop {
        check_cancel(cancel)?;
        let count = incoming.read(&mut buf)?;
        if count == 0 {
            break;
        }
        photo.write_all(&buf[..count])?;
    }
    photo.as_file().sync_all()?;
    check_cancel(cancel)?;
    publish_pair(dest_sidecar, xmp_bytes, || {
        check_cancel(cancel)?;
        publish(photo, dest_original)
    })
}

#[cfg(windows)]
fn publish_pair(
    sidecar: &Path,
    bytes: &[u8],
    photo: impl FnOnce() -> Result<(), ExportWriteError>,
) -> Result<(), ExportWriteError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO, FILE_GENERIC_WRITE,
    };
    // Deny sharing until both names are committed. Cleanup is attached to this exact file object.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(FILE_GENERIC_WRITE | DELETE)
        .share_mode(0)
        .open(sidecar)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        photo()
    })();
    if result.is_err() {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the exclusive live handle has DELETE access and disposition has the API's required layout.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    result
}

#[cfg(not(windows))]
fn publish_pair(
    sidecar: &Path,
    bytes: &[u8],
    photo: impl FnOnce() -> Result<(), ExportWriteError>,
) -> Result<(), ExportWriteError> {
    let mut stage = create_stage_in(parent_of(sidecar))?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    publish(stage, sidecar)?;
    // POSIX unlink is path-based. After publication another program can replace or edit this XMP.
    // Preserve it if the final exclusive photo publication fails.
    photo()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_pair_commit_preserves_a_concurrent_edit() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("copy.raw");
        let sidecar = dir.path().join("copy.xmp");
        let result = publish_pair(&sidecar, b"xmp", || {
            fs::write(&photo, b"another program's file")?;
            Err(io::Error::other("cannot publish photo").into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&photo).unwrap(), b"another program's file");
        #[cfg(windows)]
        assert!(!sidecar.exists());
        #[cfg(not(windows))]
        assert_eq!(fs::read(sidecar).unwrap(), b"xmp");
    }

    #[test]
    fn simultaneous_writers_publish_only_one_complete_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.jpg");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let write = |byte| {
                barrier.wait();
                write_export_bytes(&path, None, &[byte; 4096], &OverwriteGuard::default(), None).is_ok()
            };
            let a = scope.spawn(move || write(1));
            let b = scope.spawn(move || write(2));
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
        let bytes = fs::read(path).unwrap();
        assert!(bytes == [1; 4096] || bytes == [2; 4096]);
    }
}
