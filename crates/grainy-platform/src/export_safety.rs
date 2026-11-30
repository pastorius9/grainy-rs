//! Shared export overwrite safety, receipt verification and atomic file replacement.
//!
//! Every export entry point (desktop app, CLI, MCP, rendered codecs and Original + Settings)
//! routes through this module so existing files are replaced **only** when Grainy can prove:
//! 1. The destination is never an original photo (or its sidecar) or an active watermark input.
//! 2. Grainy itself wrote that exact file as an export (verified via a persistent receipt).
//! 3. The file on disk is a regular, non-symlink, single-link (`nlink == 1`) file at the exact
//!    canonical path whose size, modification time, OS file identity and SHA-256 content hash
//!    still match the receipt right before replacement.
//!
//! Any doubt (missing/unreadable receipt store, missing receipt, modified file, symlink,
//! hard link, directory, path alias, or I/O error) refuses replacement and leaves the existing
//! file untouched.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::user_paths::{self, Environment, System};
use crate::util::unique_hex;

/// Kind of exported file attested by an [`ExportReceipt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFileKind {
    /// Rendered image file written by `grainy-codecs` (JPEG, PNG, TIFF, AVIF, JPEG XL).
    Rendered,
    /// Copied original file written by Original + Settings.
    OriginalCopy,
    /// Grainy `.xmp` sidecar written alongside an Original + Settings export.
    XmpSidecar,
}

impl ExportFileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rendered => "rendered",
            Self::OriginalCopy => "original_copy",
            Self::XmpSidecar => "xmp_sidecar",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "rendered" => Some(Self::Rendered),
            "original_copy" => Some(Self::OriginalCopy),
            "xmp_sidecar" => Some(Self::XmpSidecar),
            _ => None,
        }
    }
}

/// Cryptographic and filesystem receipt proving Grainy wrote a specific exported file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportReceipt {
    /// Canonical filesystem path (verbatim `\\?\` prefix stripped on Windows).
    pub canonical_path: String,
    /// Exact byte length of the written file.
    pub size: u64,
    /// Seconds since UNIX_EPOCH (signed so pre-1970 timestamps round-trip losslessly).
    pub mtime_secs: i64,
    /// Sub-second nanoseconds (`0..1_000_000_000`).
    pub mtime_nanos: u32,
    /// Lowercase 64-character hex SHA-256 of the exact file bytes written.
    pub sha256: String,
    /// Volume serial number (Windows) or `st_dev` (Unix), when available and non-zero.
    pub volume_id: Option<u64>,
    /// File index (Windows) or `st_ino` (Unix), when available and non-zero.
    pub file_id: Option<u64>,
    /// Export file role.
    pub kind: ExportFileKind,
    /// RFC 3339 UTC timestamp when the receipt was recorded.
    pub recorded_at: String,
}

/// Storage backend for [`ExportReceipt`] records.
pub trait ReceiptStore: Send + Sync {
    /// Look up the receipt for an exact canonical path.
    /// Returns `Err` if the store exists but cannot be opened, queried or parsed.
    fn lookup(&self, canonical_path: &str) -> Result<Option<ExportReceipt>, String>;

    /// Persist a single export receipt (upsert by `canonical_path`).
    fn record(&self, receipt: &ExportReceipt) -> Result<(), String>;

    /// Persist multiple receipts atomically when supported.
    fn record_batch(&self, receipts: &[ExportReceipt]) -> Result<(), String> {
        for receipt in receipts {
            self.record(receipt)?;
        }
        Ok(())
    }

    /// Remove a stale receipt for `canonical_path` (e.g. if a case-only rename replaced it on Windows).
    fn remove(&self, canonical_path: &str) -> Result<(), String> {
        let _ = canonical_path;
        Ok(())
    }
}

/// In-memory [`ReceiptStore`] used for `--memory` sessions and tests.
#[derive(Default)]
pub struct InMemoryReceiptStore {
    entries: Mutex<HashMap<String, ExportReceipt>>,
}

impl InMemoryReceiptStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ReceiptStore for InMemoryReceiptStore {
    fn lookup(&self, canonical_path: &str) -> Result<Option<ExportReceipt>, String> {
        Ok(self.entries.lock().unwrap_or_else(|e| e.into_inner()).get(canonical_path).cloned())
    }

    fn record(&self, receipt: &ExportReceipt) -> Result<(), String> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).insert(receipt.canonical_path.clone(), receipt.clone());
        Ok(())
    }

    fn remove(&self, canonical_path: &str) -> Result<(), String> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).remove(canonical_path);
        Ok(())
    }
}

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
    /// No export receipt exists for this file (third-party file, camera JPEG, or older export).
    NoReceipt,
    /// Receipt store is unavailable, corrupted or unreadable.
    ReceiptStoreUnreadable,
    /// Destination is a directory or special non-regular file.
    NotRegularFile,
    /// Destination is a symbolic link or junction/mount point.
    Symlink,
    /// Destination has multiple hard links (`nlink != 1`).
    HardLink,
    /// Destination spelling resolves to a different file or uses an alias (8.3, trailing dot, ADS, etc.).
    PathMismatch,
    /// File size, modification time, OS file identity or SHA-256 changed since Grainy wrote it.
    FileModified,
    /// Accompanying `.xmp` sidecar for Original + Settings could not be verified.
    SidecarUnproven,
    /// Accompanying `.xmp` sidecar changed after Grainy wrote it.
    SidecarModified,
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
            Self::NoReceipt => "cannot overwrite: file has no Grainy export record",
            Self::ReceiptStoreUnreadable => "cannot overwrite: export record could not be read",
            Self::NotRegularFile => "cannot overwrite: destination is not a regular file",
            Self::Symlink => "cannot overwrite: destination is a symbolic link",
            Self::HardLink => "cannot overwrite: destination has multiple hard links",
            Self::PathMismatch => "cannot overwrite: destination path does not match the recorded export",
            Self::FileModified => "cannot overwrite: file changed after Grainy exported it",
            Self::SidecarUnproven => "cannot overwrite: .xmp sidecar has no Grainy export record",
            Self::SidecarModified => "cannot overwrite: .xmp sidecar changed after Grainy exported it",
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
            Self::NoReceipt => "Grainy가 내보낸 기록이 없는 파일이라 덮어쓰지 않았습니다.",
            Self::ReceiptStoreUnreadable => "내보내기 확인 기록을 읽을 수 없어 덮어쓰지 않았습니다.",
            Self::NotRegularFile => "대상이 일반 파일이 아니어서 덮어쓰지 않았습니다.",
            Self::Symlink => "대상이 심볼릭 링크여서 덮어쓰지 않았습니다.",
            Self::HardLink => "대상에 다른 하드 링크가 연결되어 있어 덮어쓰지 않았습니다.",
            Self::PathMismatch => "대상 경로가 기록된 내보내기 파일과 일치하지 않아 덮어쓰지 않았습니다.",
            Self::FileModified => "내보낸 뒤 파일이 변경되어 덮어쓰지 않았습니다.",
            Self::SidecarUnproven => "함께 있는 XMP 파일에 Grainy 내보내기 기록이 없어 덮어쓰지 않았습니다.",
            Self::SidecarModified => "함께 있는 XMP 파일이 내보낸 뒤 변경되어 덮어쓰지 않았습니다.",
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

    fn for_sidecar(self) -> Self {
        match self {
            Self::OriginalProtected | Self::SidecarProtected => Self::SidecarProtected,
            Self::NoReceipt => Self::SidecarUnproven,
            Self::FileModified => Self::SidecarModified,
            Self::Symlink | Self::HardLink | Self::NotRegularFile | Self::PathMismatch => Self::SidecarUnsafeTarget,
            other => other,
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

/// Result of preflighting a target destination before rendering/copying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetDisposition {
    /// Destination does not exist yet (will be created exclusively).
    CreateNew,
    /// Destination exists and passed full receipt verification (may be atomically replaced after final re-check).
    ReplaceVerified,
}

/// Shared overwrite authorization and receipt context passed down to the actual file writers.
#[derive(Clone, Default)]
pub struct OverwriteGuard {
    /// Platform path keys of original photos that must NEVER be overwritten, whatever any receipt says.
    pub protected_originals: Arc<HashSet<String>>,
    /// Platform path keys of original photos' `.xmp` sidecars that must NEVER be overwritten.
    pub protected_sidecars: Arc<HashSet<String>>,
    /// Platform path keys of auxiliary inputs (e.g. watermark PNG) that must NEVER be overwritten.
    pub protected_auxiliary: Arc<HashSet<String>>,
    /// Whether replacing a verified earlier export is permitted for this write.
    pub allow_replace: bool,
    /// Receipt store for verifying existing exports and recording newly written exports.
    pub receipts: Option<Arc<dyn ReceiptStore>>,
}

impl std::fmt::Debug for OverwriteGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverwriteGuard")
            .field("protected_originals", &self.protected_originals.len())
            .field("protected_sidecars", &self.protected_sidecars.len())
            .field("protected_auxiliary", &self.protected_auxiliary.len())
            .field("allow_replace", &self.allow_replace)
            .field("has_receipts", &self.receipts.is_some())
            .finish()
    }
}

impl OverwriteGuard {
    /// Guard that forbids overwriting any existing file (exclusive create only), while still
    /// optionally recording receipts for newly written files when `receipts` is `Some`.
    pub fn disallow(receipts: Option<Arc<dyn ReceiptStore>>) -> Self {
        Self {
            protected_originals: Arc::new(HashSet::new()),
            protected_sidecars: Arc::new(HashSet::new()),
            protected_auxiliary: Arc::new(HashSet::new()),
            allow_replace: false,
            receipts,
        }
    }

    /// Build a guard protecting all given originals (both as written and resolved) and sidecars.
    pub fn new(
        protected_originals: HashSet<String>,
        protected_sidecars: HashSet<String>,
        protected_auxiliary: HashSet<String>,
        allow_replace: bool,
        receipts: Option<Arc<dyn ReceiptStore>>,
    ) -> Self {
        Self {
            protected_originals: Arc::new(protected_originals),
            protected_sidecars: Arc::new(protected_sidecars),
            protected_auxiliary: Arc::new(protected_auxiliary),
            allow_replace,
            receipts,
        }
    }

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

fn filename_matches_canonical(requested: &Path, canonical: &Path) -> bool {
    let (Some(req_os), Some(can_os)) = (requested.file_name(), canonical.file_name()) else {
        return false;
    };
    let req = req_os.to_string_lossy();
    let can = can_os.to_string_lossy();
    if req.is_empty() || req == "." || req == ".." || req.ends_with(['.', ' ']) || req.contains([':', '/', '\\', '\0'])
    {
        return false;
    }
    let name_ok = match System::current() {
        System::Windows => req.to_lowercase() == can.to_lowercase(),
        System::MacOs => req.nfc().collect::<String>().to_lowercase() == can.nfc().collect::<String>().to_lowercase(),
        System::Other => req == can,
    };
    if !name_ok {
        return false;
    }
    // Verify the parent directory of `requested` resolves to the exact parent of `canonical`.
    let req_parent = requested.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let (Ok(canon_parent), Some(target_parent)) = (fs::canonicalize(req_parent), canonical.parent()) else {
        return false;
    };
    strip_verbatim_prefix(&canon_parent) == strip_verbatim_prefix(target_parent)
}

// ---- Low-level OS file inspection & hashing -----------------------------------------------------

/// Raw filesystem facts read from an already-open [`File`] handle.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileFacts {
    size: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    nlink: u64,
    volume_id: Option<u64>,
    file_id: Option<u64>,
    is_regular_file: bool,
}

fn system_time_to_parts(time: SystemTime) -> Option<(i64, u32)> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => Some((i64::try_from(dur.as_secs()).ok()?, dur.subsec_nanos())),
        Err(err) => {
            let before: Duration = err.duration();
            let secs = i64::try_from(before.as_secs()).ok()?;
            let nanos = before.subsec_nanos();
            if nanos == 0 {
                Some((-secs, 0))
            } else {
                Some((-secs.checked_sub(1)?, 1_000_000_000 - nanos))
            }
        }
    }
}

fn open_regular_nofollow(path: &Path) -> Result<File, OverwriteRefusal> {
    #[cfg(any(target_vendor = "apple", target_os = "linux"))]
    {
        use rustix::fs::{open, Mode, OFlags};
        match open(path, OFlags::RDONLY | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(fd) => Ok(File::from(fd)),
            Err(err) if err == rustix::io::Errno::LOOP => Err(OverwriteRefusal::Symlink),
            Err(_) => Err(OverwriteRefusal::CheckFailed),
        }
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        File::open(path).map_err(|_| OverwriteRefusal::CheckFailed)
    }
}

fn inspect_open_file(file: &File) -> io::Result<FileFacts> {
    let meta = file.metadata()?;
    let modified = meta.modified()?;
    let (mtime_secs, mtime_nanos) =
        system_time_to_parts(modified).ok_or_else(|| io::Error::other("modification time out of range"))?;

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        // SAFETY: `file` is a valid open Windows handle and `info` points to writable stack storage.
        #[allow(unsafe_code)]
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
        #[allow(unsafe_code)]
        let info = unsafe { info.assume_init() };
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        let idx = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Ok(FileFacts {
            size,
            mtime_secs,
            mtime_nanos,
            nlink: u64::from(info.nNumberOfLinks),
            volume_id: (info.dwVolumeSerialNumber != 0).then_some(u64::from(info.dwVolumeSerialNumber)),
            file_id: (idx != 0).then_some(idx),
            is_regular_file: (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 && meta.file_type().is_file(),
        })
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(FileFacts {
            size: meta.len(),
            mtime_secs,
            mtime_nanos,
            nlink: meta.nlink(),
            volume_id: Some(meta.dev()),
            file_id: (meta.ino() != 0).then_some(meta.ino()),
            is_regular_file: meta.file_type().is_file(),
        })
    }

    #[cfg(not(any(windows, unix)))]
    {
        Ok(FileFacts {
            size: meta.len(),
            mtime_secs,
            mtime_nanos,
            nlink: 0,
            volume_id: None,
            file_id: None,
            is_regular_file: false,
        })
    }
}

/// Compute lowercase hex SHA-256 of an in-memory byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hash_open_file(file: &mut File) -> io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.checked_add(n as u64).ok_or_else(|| io::Error::other("file length overflow"))?;
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Build an [`ExportReceipt`] from a file that Grainy just persisted to `path` with precomputed `sha256`.
pub fn build_receipt_for_written_file(path: &Path, sha256: String, kind: ExportFileKind) -> io::Result<ExportReceipt> {
    let canon = fs::canonicalize(path)?;
    let canonical_path = strip_verbatim_prefix(&canon);
    let file = File::open(path)?;
    let facts = inspect_open_file(&file)?;
    Ok(ExportReceipt {
        canonical_path,
        size: facts.size,
        mtime_secs: facts.mtime_secs,
        mtime_nanos: facts.mtime_nanos,
        sha256,
        volume_id: facts.volume_id,
        file_id: facts.file_id,
        kind,
        recorded_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
    })
}

/// Known camera RAW extensions (mirrors `grainy_core::formats::RAW_NAMES`).
const RAW_EXTENSIONS: [&str; 24] = [
    "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "dng", "orf", "ori", "rw2", "pef", "ptx", "srw",
    "x3f", "3fr", "fff", "iiq", "mrw", "erf", "kdc", "dcr",
];

fn has_raw_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

// ---- Core verification gate ---------------------------------------------------------------------

fn check_protected(
    target: &Path,
    source: Option<&Path>,
    guard: &OverwriteGuard,
    for_sidecar: bool,
    allow_raw_destination: bool,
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
    if !for_sidecar && !allow_raw_destination && has_raw_extension(target) {
        return Err(OverwriteRefusal::OriginalProtected);
    }
    Ok(())
}

/// Verify that an existing file at `target` is safe to replace.
/// Fails closed on ANY doubt.
pub fn verify_replaceable(
    target: &Path,
    source: Option<&Path>,
    guard: &OverwriteGuard,
    for_sidecar: bool,
    allow_raw_destination: bool,
) -> Result<(), OverwriteRefusal> {
    // 1. Originals and active inputs are NEVER replaced, whatever any receipt says.
    check_protected(target, source, guard, for_sidecar, allow_raw_destination)?;

    // 2. Overwrite must be explicitly authorized and backed by a receipt store.
    if !guard.allow_replace {
        return Err(OverwriteRefusal::OverwriteNotAllowed);
    }
    let Some(store) = &guard.receipts else {
        return Err(OverwriteRefusal::NoReceipt);
    };

    // 3. Inspect target without following symlinks.
    let sym = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(_) => return Err(OverwriteRefusal::CheckFailed),
    };
    if sym.file_type().is_symlink() {
        return Err(OverwriteRefusal::Symlink);
    }
    if !sym.file_type().is_file() {
        return Err(OverwriteRefusal::NotRegularFile);
    }

    // 4. Canonicalize and verify path spelling does not alias a different file or protected original.
    let canon_pb = fs::canonicalize(target).map_err(|_| OverwriteRefusal::CheckFailed)?;
    if !filename_matches_canonical(target, &canon_pb) {
        return Err(OverwriteRefusal::PathMismatch);
    }
    check_protected(&canon_pb, source, guard, for_sidecar, allow_raw_destination)?;
    let canon = strip_verbatim_prefix(&canon_pb);

    // 5. Look up the exact canonical path in the receipt store.
    let receipt = match store.lookup(&canon) {
        Ok(Some(r)) => r,
        Ok(None) => return Err(OverwriteRefusal::NoReceipt),
        Err(_) => return Err(OverwriteRefusal::ReceiptStoreUnreadable),
    };
    if receipt.canonical_path != canon {
        return Err(OverwriteRefusal::PathMismatch);
    }
    if !is_valid_sha256_hex(&receipt.sha256) {
        return Err(OverwriteRefusal::ReceiptStoreUnreadable);
    }

    // 6. Open handle without following symlinks and verify link count, size, mtime and file ID.
    let mut file = open_regular_nofollow(target)?;
    let facts = inspect_open_file(&file).map_err(|_| OverwriteRefusal::CheckFailed)?;
    if !facts.is_regular_file {
        return Err(OverwriteRefusal::NotRegularFile);
    }
    if facts.nlink != 1 {
        return Err(OverwriteRefusal::HardLink);
    }
    if facts.size != receipt.size || facts.mtime_secs != receipt.mtime_secs || facts.mtime_nanos != receipt.mtime_nanos
    {
        return Err(OverwriteRefusal::FileModified);
    }
    if let (Some(rv), Some(rf)) = (receipt.volume_id, receipt.file_id) {
        if facts.volume_id != Some(rv) || facts.file_id != Some(rf) {
            return Err(OverwriteRefusal::FileModified);
        }
    }

    // Re-check symlink_metadata after opening to catch pre-open symlink substitution on Windows.
    let sym_after = fs::symlink_metadata(target).map_err(|_| OverwriteRefusal::CheckFailed)?;
    if sym_after.file_type().is_symlink() {
        return Err(OverwriteRefusal::Symlink);
    }
    if !sym_after.file_type().is_file() || sym_after.len() != facts.size {
        return Err(OverwriteRefusal::FileModified);
    }
    if let Ok(mod_after) = sym_after.modified() {
        if system_time_to_parts(mod_after) != Some((facts.mtime_secs, facts.mtime_nanos)) {
            return Err(OverwriteRefusal::FileModified);
        }
    } else {
        return Err(OverwriteRefusal::CheckFailed);
    }

    // 7. Hash the exact open handle to prove the bytes have not changed (catches same-size / same-mtime edits).
    let (actual_hash, hashed_len) = hash_open_file(&mut file).map_err(|_| OverwriteRefusal::CheckFailed)?;
    if hashed_len != receipt.size || actual_hash != receipt.sha256 {
        return Err(OverwriteRefusal::FileModified);
    }

    Ok(())
}

/// Preflight check for a single destination file before spending time rendering.
pub fn preflight_file(
    target: &Path,
    source: Option<&Path>,
    guard: &OverwriteGuard,
    allow_raw_destination: bool,
) -> Result<TargetDisposition, OverwriteRefusal> {
    check_protected(target, source, guard, false, allow_raw_destination)?;
    match fs::symlink_metadata(target) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(TargetDisposition::CreateNew),
        Err(_) => Err(OverwriteRefusal::CheckFailed),
        Ok(_) => {
            verify_replaceable(target, source, guard, false, allow_raw_destination)?;
            Ok(TargetDisposition::ReplaceVerified)
        }
    }
}

/// Preflight check for an Original + Settings `(photo, .xmp)` pair.
/// BOTH files must be proven safe before either may be replaced.
pub fn preflight_original_pair(
    dest_original: &Path,
    dest_sidecar: &Path,
    source_original: &Path,
    guard: &OverwriteGuard,
) -> Result<(TargetDisposition, TargetDisposition), OverwriteRefusal> {
    if same_target_path(dest_original, dest_sidecar) {
        return Err(OverwriteRefusal::SidecarUnsafeTarget);
    }
    check_protected(dest_original, Some(source_original), guard, false, true)?;
    check_protected(dest_sidecar, Some(source_original), guard, true, true)?;

    let orig_disp = match fs::symlink_metadata(dest_original) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => TargetDisposition::CreateNew,
        Err(_) => return Err(OverwriteRefusal::CheckFailed),
        Ok(_) => {
            verify_replaceable(dest_original, Some(source_original), guard, false, true)?;
            TargetDisposition::ReplaceVerified
        }
    };
    let side_disp = match fs::symlink_metadata(dest_sidecar) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => TargetDisposition::CreateNew,
        Err(_) => return Err(OverwriteRefusal::CheckFailed),
        Ok(_) => {
            verify_replaceable(dest_sidecar, Some(source_original), guard, true, true)
                .map_err(OverwriteRefusal::for_sidecar)?;
            TargetDisposition::ReplaceVerified
        }
    };
    Ok((orig_disp, side_disp))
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

/// Atomically write rendered `bytes` to `output`, enforcing [`OverwriteGuard`] immediately before
/// replacing any existing file and recording a receipt on success.
pub fn write_export_bytes(
    output: &Path,
    source: Option<&Path>,
    bytes: &[u8],
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportWriteError> {
    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }
    check_protected(output, source, guard, false, false).map_err(ExportWriteError::Refused)?;

    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut stage = create_stage_in(parent)?;
    stage.write_all(bytes)?;
    stage.flush()?;

    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }

    // Final check as close to the actual replace as possible.
    let old_canonical = match fs::symlink_metadata(output) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            stage.into_temp_path().persist_noclobber(output).map_err(|e| {
                if e.error.kind() == io::ErrorKind::AlreadyExists {
                    ExportWriteError::Refused(OverwriteRefusal::OverwriteNotAllowed)
                } else {
                    ExportWriteError::Io(e.error)
                }
            })?;
            None
        }
        Err(_) => return Err(ExportWriteError::Refused(OverwriteRefusal::CheckFailed)),
        Ok(_) => {
            verify_replaceable(output, source, guard, false, false).map_err(ExportWriteError::Refused)?;
            let prev = fs::canonicalize(output).ok().map(|p| strip_verbatim_prefix(&p));
            if is_cancelled(cancel) {
                return Err(ExportWriteError::Cancelled);
            }
            stage.into_temp_path().persist(output).map_err(|e| ExportWriteError::Io(e.error))?;
            prev
        }
    };

    if let Some(store) = &guard.receipts {
        let digest = sha256_hex(bytes);
        if let Ok(receipt) = build_receipt_for_written_file(output, digest, ExportFileKind::Rendered) {
            if let Some(prev) = old_canonical.filter(|p| p != &receipt.canonical_path) {
                let _ = store.remove(&prev);
            }
            let _ = store.record(&receipt);
        }
    }
    Ok(())
}

/// Atomically copy `source_original` + write `xmp_bytes` for Original + Settings.
///
/// Both destinations are verified before copying, staged completely on the destination filesystem,
/// re-verified immediately before replacement, and swapped with rollback backups so a failure
/// halfway never leaves a mixed pair.
pub fn write_original_and_sidecar(
    source_original: &Path,
    dest_original: &Path,
    dest_sidecar: &Path,
    xmp_bytes: &[u8],
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportWriteError> {
    write_original_and_sidecar_inner(source_original, dest_original, dest_sidecar, xmp_bytes, guard, cancel, None)
}

#[allow(clippy::too_many_arguments)]
fn write_original_and_sidecar_inner(
    source_original: &Path,
    dest_original: &Path,
    dest_sidecar: &Path,
    xmp_bytes: &[u8],
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
    fail_before_sidecar_swap: Option<&dyn Fn() -> Option<io::Error>>,
) -> Result<(), ExportWriteError> {
    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }

    // Phase 1: Preflight BOTH destinations before copying a potentially large RAW file.
    preflight_original_pair(dest_original, dest_sidecar, source_original, guard).map_err(ExportWriteError::Refused)?;

    let mut incoming = File::open(source_original)?;
    if !incoming.metadata()?.is_file() {
        return Err(ExportWriteError::Io(io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file")));
    }

    let orig_parent = dest_original.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let side_parent = dest_sidecar.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(orig_parent)?;
    if side_parent != orig_parent {
        fs::create_dir_all(side_parent)?;
    }

    // Phase 2: Stage BOTH files completely and compute SHA-256 on the fly.
    let mut staged_orig = create_stage_in(orig_parent)?;
    let mut orig_hasher = Sha256::new();
    let mut buf = [0u8; 256 * 1024];
    loop {
        if is_cancelled(cancel) {
            return Err(ExportWriteError::Cancelled);
        }
        let n = incoming.read(&mut buf)?;
        if n == 0 {
            break;
        }
        staged_orig.write_all(&buf[..n])?;
        orig_hasher.update(&buf[..n]);
    }
    staged_orig.as_file().sync_all()?;
    let orig_sha256 = format!("{:x}", orig_hasher.finalize());

    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }

    let mut staged_side = create_stage_in(side_parent)?;
    staged_side.write_all(xmp_bytes)?;
    staged_side.as_file().sync_all()?;
    let side_sha256 = sha256_hex(xmp_bytes);

    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }

    // Phase 3: Re-verify BOTH destinations just before touching either file.
    let (orig_disp, side_disp) = preflight_original_pair(dest_original, dest_sidecar, source_original, guard)
        .map_err(ExportWriteError::Refused)?;

    let old_orig_canon = (orig_disp == TargetDisposition::ReplaceVerified)
        .then(|| fs::canonicalize(dest_original).ok().map(|p| strip_verbatim_prefix(&p)))
        .flatten();
    let old_side_canon = (side_disp == TargetDisposition::ReplaceVerified)
        .then(|| fs::canonicalize(dest_sidecar).ok().map(|p| strip_verbatim_prefix(&p)))
        .flatten();

    if is_cancelled(cancel) {
        return Err(ExportWriteError::Cancelled);
    }

    // Phase 4: Swap both files with same-directory rollback backups so a halfway failure never leaves a mixed pair.
    let backup_orig = (orig_disp == TargetDisposition::ReplaceVerified)
        .then(|| orig_parent.join(format!(".grainy-rollback-orig-{}.tmp", unique_hex())));
    let backup_side = (side_disp == TargetDisposition::ReplaceVerified)
        .then(|| side_parent.join(format!(".grainy-rollback-xmp-{}.tmp", unique_hex())));

    let staged_orig_path = staged_orig.into_temp_path();
    let staged_side_path = staged_side.into_temp_path();

    // 4a: Place dest_original (backing up existing verified file first).
    if let Some(ref bak) = backup_orig {
        crate::rename_new(dest_original, bak)?;
        if let Err(err) = staged_orig_path.persist_noclobber(dest_original) {
            let _ = crate::rename_new(bak, dest_original);
            return Err(ExportWriteError::Io(err.error));
        }
    } else if let Err(err) = staged_orig_path.persist_noclobber(dest_original) {
        if err.error.kind() == io::ErrorKind::AlreadyExists {
            return Err(ExportWriteError::Refused(OverwriteRefusal::OverwriteNotAllowed));
        }
        return Err(ExportWriteError::Io(err.error));
    }

    // Helper to restore dest_original if placing dest_sidecar fails.
    let rollback_original = || {
        if let Some(ref bak) = backup_orig {
            let discard = orig_parent.join(format!(".grainy-discard-{}.tmp", unique_hex()));
            if crate::rename_new(dest_original, &discard).is_ok() {
                if crate::rename_new(bak, dest_original).is_ok() {
                    let _ = fs::remove_file(&discard);
                } else {
                    // Best effort: put the new file back rather than leaving nothing.
                    let _ = crate::rename_new(&discard, dest_original);
                }
            }
        } else {
            let _ = fs::remove_file(dest_original);
        }
    };

    // 4b: Place dest_sidecar (rolling back dest_original on any error).
    if let Some(hook) = fail_before_sidecar_swap {
        if let Some(err) = hook() {
            rollback_original();
            return Err(ExportWriteError::Io(err));
        }
    }

    let side_result: Result<(), ExportWriteError> = (|| {
        if let Some(ref bak) = backup_side {
            crate::rename_new(dest_sidecar, bak)?;
            if let Err(err) = staged_side_path.persist_noclobber(dest_sidecar) {
                let _ = crate::rename_new(bak, dest_sidecar);
                return Err(ExportWriteError::Io(err.error));
            }
        } else if let Err(err) = staged_side_path.persist_noclobber(dest_sidecar) {
            if err.error.kind() == io::ErrorKind::AlreadyExists {
                return Err(ExportWriteError::Refused(OverwriteRefusal::SidecarUnproven));
            }
            return Err(ExportWriteError::Io(err.error));
        }
        Ok(())
    })();

    if let Err(err) = side_result {
        rollback_original();
        return Err(err);
    }

    // 4c: Commit succeeded — clean up rollback backups and record both receipts.
    if let Some(ref bak) = backup_orig {
        let _ = fs::remove_file(bak);
    }
    if let Some(ref bak) = backup_side {
        let _ = fs::remove_file(bak);
    }

    if let Some(store) = &guard.receipts {
        let mut batch = Vec::with_capacity(2);
        if let Ok(r) = build_receipt_for_written_file(dest_original, orig_sha256, ExportFileKind::OriginalCopy) {
            if let Some(prev) = old_orig_canon.filter(|p| p != &r.canonical_path) {
                let _ = store.remove(&prev);
            }
            batch.push(r);
        }
        if let Ok(r) = build_receipt_for_written_file(dest_sidecar, side_sha256, ExportFileKind::XmpSidecar) {
            if let Some(prev) = old_side_canon.filter(|p| p != &r.canonical_path) {
                let _ = store.remove(&prev);
            }
            batch.push(r);
        }
        if !batch.is_empty() {
            let _ = store.record_batch(&batch);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingStore;
    impl ReceiptStore for FailingStore {
        fn lookup(&self, _canonical_path: &str) -> Result<Option<ExportReceipt>, String> {
            Err("simulated unreadable receipt database".into())
        }
        fn record(&self, _receipt: &ExportReceipt) -> Result<(), String> {
            Err("simulated write error".into())
        }
    }

    #[test]
    fn write_records_receipt_and_allows_unchanged_overwrite_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("photo_grainy.jpg");

        // Initial export with Rename (allow_replace = false) still records receipt.
        let create_guard = OverwriteGuard::disallow(Some(store.clone()));
        write_export_bytes(&out, None, b"first-export-bytes", &create_guard, None).unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(fs::read(&out).unwrap(), b"first-export-bytes");

        // Overwrite of unchanged proven export succeeds and updates receipt.
        let replace_guard =
            OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store.clone()));
        write_export_bytes(&out, None, b"second-export-bytes!!", &replace_guard, None).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"second-export-bytes!!");

        // External edit (even same length!) is refused and left untouched.
        fs::write(&out, b"SECOND-EXPORT-BYTES!!").unwrap();
        let err = write_export_bytes(&out, None, b"third-export", &replace_guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::FileModified)));
        assert_eq!(fs::read(&out).unwrap(), b"SECOND-EXPORT-BYTES!!");
    }

    #[test]
    fn refuses_same_size_and_same_mtime_byte_modification_via_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("tampered.jpg");

        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store.clone()));
        write_export_bytes(&out, None, b"ABCDEFGH", &guard, None).unwrap();

        // Capture exact mtime and modify a single byte while restoring the exact mtime!
        let orig_mtime = fs::metadata(&out).unwrap().modified().unwrap();
        let mut f = fs::OpenOptions::new().write(true).open(&out).unwrap();
        f.write_all(b"ABCDEPGH").unwrap();
        f.set_modified(orig_mtime).unwrap();
        drop(f);

        let err = write_export_bytes(&out, None, b"NEW_DATA", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::FileModified)));
        assert_eq!(fs::read(&out).unwrap(), b"ABCDEPGH");
    }

    #[test]
    fn refuses_originals_even_with_valid_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("later_imported.jpg");

        let create_guard = OverwriteGuard::disallow(Some(store.clone()));
        write_export_bytes(&out, None, b"exported-then-imported", &create_guard, None).unwrap();

        // Now this file is imported into the catalog as an original photo!
        let mut originals = HashSet::new();
        insert_protected_path(&mut originals, &out);
        let guard = OverwriteGuard::new(originals, HashSet::new(), HashSet::new(), true, Some(store));

        let err = write_export_bytes(&out, None, b"should-not-overwrite", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::OriginalProtected)));
        assert_eq!(fs::read(&out).unwrap(), b"exported-then-imported");
    }

    #[test]
    fn refuses_unproven_unreadable_directory_and_hard_link() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store.clone()));

        // 1. Unproven file (no receipt).
        let foreign = dir.path().join("camera.jpg");
        fs::write(&foreign, b"camera-jpeg").unwrap();
        let err = write_export_bytes(&foreign, None, b"new", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::NoReceipt)));
        assert_eq!(fs::read(&foreign).unwrap(), b"camera-jpeg");

        // 2. Directory at destination.
        let as_dir = dir.path().join("subdir.jpg");
        fs::create_dir(&as_dir).unwrap();
        let err = write_export_bytes(&as_dir, None, b"new", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::NotRegularFile)));
        assert!(as_dir.is_dir());

        // 3. Unreadable receipt store fails closed.
        let exported = dir.path().join("exported.jpg");
        write_export_bytes(&exported, None, b"valid", &guard, None).unwrap();
        let bad_guard =
            OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(Arc::new(FailingStore)));
        let err = write_export_bytes(&exported, None, b"new", &bad_guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::ReceiptStoreUnreadable)));
        assert_eq!(fs::read(&exported).unwrap(), b"valid");

        // 4. Hard link (`nlink == 2`) refuses overwrite.
        let linked_alias = dir.path().join("hardlink_alias.jpg");
        fs::hard_link(&exported, &linked_alias).unwrap();
        let err = write_export_bytes(&exported, None, b"new", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::HardLink)));
        assert_eq!(fs::read(&exported).unwrap(), b"valid");
        assert_eq!(fs::read(&linked_alias).unwrap(), b"valid");
    }

    #[test]
    fn refuses_symlink_if_platform_allows_creating_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store));

        let real = dir.path().join("real.jpg");
        write_export_bytes(&real, None, b"real-export", &guard, None).unwrap();

        let link = dir.path().join("link.jpg");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&real, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&real, &link);

        if created.is_ok() {
            let err = write_export_bytes(&link, None, b"clobber", &guard, None).unwrap_err();
            assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::Symlink)));
            assert_eq!(fs::read(&real).unwrap(), b"real-export");
        }
    }

    #[test]
    fn cancel_leaves_existing_export_intact_and_cleans_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("cancellable.jpg");
        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store));

        write_export_bytes(&out, None, b"original-export", &guard, None).unwrap();
        let cancel = AtomicBool::new(true);
        let err = write_export_bytes(&out, None, b"cancelled-new", &guard, Some(&cancel)).unwrap_err();
        assert!(matches!(err, ExportWriteError::Cancelled));
        assert_eq!(fs::read(&out).unwrap(), b"original-export");
        let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temp files left behind");
    }

    #[test]
    fn original_and_sidecar_require_both_proven_and_roll_back_on_halfway_failure() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let src = src_dir.join("DSC_1234.NEF");
        fs::write(&src, b"RAW_ORIGINAL_V1").unwrap();

        let dest_orig = out_dir.join("DSC_1234.NEF");
        let dest_xmp = out_dir.join("DSC_1234.xmp");

        let store = Arc::new(InMemoryReceiptStore::new());
        let mut protected = HashSet::new();
        insert_protected_path(&mut protected, &src);
        let mut protected_side = HashSet::new();
        protected_side.insert(sidecar_path_key(&src));
        let guard = OverwriteGuard::new(protected, protected_side, HashSet::new(), true, Some(store));

        // 1. Initial write creates both and records both receipts.
        write_original_and_sidecar(&src, &dest_orig, &dest_xmp, b"<xmp>v1</xmp>", &guard, None).unwrap();
        assert_eq!(fs::read(&dest_orig).unwrap(), b"RAW_ORIGINAL_V1");
        assert_eq!(fs::read(&dest_xmp).unwrap(), b"<xmp>v1</xmp>");

        // 2. Replace succeeds when BOTH are unchanged and proven.
        fs::write(&src, b"RAW_ORIGINAL_V2").unwrap();
        write_original_and_sidecar(&src, &dest_orig, &dest_xmp, b"<xmp>v2</xmp>", &guard, None).unwrap();
        assert_eq!(fs::read(&dest_orig).unwrap(), b"RAW_ORIGINAL_V2");
        assert_eq!(fs::read(&dest_xmp).unwrap(), b"<xmp>v2</xmp>");

        // 3. Simulated halfway failure right before sidecar swap MUST roll back dest_original cleanly!
        fs::write(&src, b"RAW_ORIGINAL_V3").unwrap();
        let inject_err = || Some(io::Error::new(io::ErrorKind::PermissionDenied, "injected sidecar failure"));
        let err = write_original_and_sidecar_inner(
            &src,
            &dest_orig,
            &dest_xmp,
            b"<xmp>v3</xmp>",
            &guard,
            None,
            Some(&inject_err),
        )
        .unwrap_err();
        assert!(matches!(err, ExportWriteError::Io(_)));
        // Neither file may be mixed: BOTH must remain at V2!
        assert_eq!(fs::read(&dest_orig).unwrap(), b"RAW_ORIGINAL_V2");
        assert_eq!(fs::read(&dest_xmp).unwrap(), b"<xmp>v2</xmp>");

        // 4. If user edits the .xmp externally, BOTH files are refused and left untouched!
        fs::write(&dest_xmp, b"<xmp>user-lightroom-edit</xmp>").unwrap();
        let err = write_original_and_sidecar(&src, &dest_orig, &dest_xmp, b"<xmp>v4</xmp>", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::SidecarModified)));
        assert_eq!(fs::read(&dest_orig).unwrap(), b"RAW_ORIGINAL_V2");
        assert_eq!(fs::read(&dest_xmp).unwrap(), b"<xmp>user-lightroom-edit</xmp>");
    }

    #[test]
    fn mid_render_external_edit_is_caught_by_final_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("slow_render.jpg");
        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store));

        write_export_bytes(&out, None, b"initial-export", &guard, None).unwrap();
        // Preflight passes before the long render starts.
        assert_eq!(preflight_file(&out, None, &guard, false).unwrap(), TargetDisposition::ReplaceVerified);

        // User edits the file while the render is in progress!
        fs::write(&out, b"edited-during-render").unwrap();

        // Final write re-checks right before replacing and keeps the user's edited file intact.
        let err = write_export_bytes(&out, None, b"rendered-bytes", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::FileModified)));
        assert_eq!(fs::read(&out).unwrap(), b"edited-during-render");
    }

    #[test]
    fn refuses_auxiliary_input_and_non_canonical_path_spellings_and_bad_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryReceiptStore::new());
        let out = dir.path().join("logo.png");
        let create_guard = OverwriteGuard::disallow(Some(store.clone()));
        write_export_bytes(&out, None, b"watermark-png", &create_guard, None).unwrap();

        // Watermark PNG protected even if a receipt exists for it.
        let mut aux = HashSet::new();
        insert_protected_path(&mut aux, &out);
        let aux_guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), aux, true, Some(store.clone()));
        let err = write_export_bytes(&out, None, b"clobber", &aux_guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::AuxiliaryInputProtected)));
        assert_eq!(fs::read(&out).unwrap(), b"watermark-png");

        // Trailing-dot spelling on Windows must not match a recorded file.
        #[cfg(windows)]
        {
            let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store));
            let dotted = dir.path().join("logo.png.");
            let err = write_export_bytes(&dotted, None, b"clobber", &guard, None).unwrap_err();
            assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::PathMismatch)));
            assert_eq!(fs::read(&out).unwrap(), b"watermark-png");
        }

        // Unsafe subfolder names are rejected.
        for bad in ["..", ".", "a/b", r"a\b", "C:drive", "CON", "COM1", "COM¹", "LPT²", "sub.", "sub ", " sub"] {
            assert!(resolve_safe_subfolder(dir.path(), bad).is_err(), "expected rejection for subfolder {bad:?}");
        }
        assert!(resolve_safe_subfolder(dir.path(), "web").is_ok());

        // NTFS junction (Windows) or directory symlink (Unix) subfolder pointing outside OR to a sibling
        // inside the export folder MUST be rejected.
        let outside = tempfile::tempdir().unwrap();
        let sibling = dir.path().join("real_sibling");
        fs::create_dir_all(&sibling).unwrap();
        let j_out = dir.path().join("link_out");
        let j_sib = dir.path().join("link_sib");
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&j_out)
            .arg(outside.path())
            .output()
            .is_ok_and(|o| o.status.success())
            && std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&j_sib)
                .arg(&sibling)
                .output()
                .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.path(), &j_out).is_ok()
            && std::os::unix::fs::symlink(&sibling, &j_sib).is_ok();
        if linked {
            assert!(resolve_safe_subfolder(dir.path(), "link_out").is_err(), "escaping link subfolder must fail");
            assert!(resolve_safe_subfolder(dir.path(), "link_sib").is_err(), "sibling link subfolder must fail");
        }
    }
}
