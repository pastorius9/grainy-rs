//! Persistent SQLite store for [`ExportReceipt`] records (`<library>/export_receipts.sqlite`).
//!
//! Receipts are deliberately stored in a sibling SQLite database rather than inside
//! `catalog.sqlite` or the `export_history` preference:
//! - `catalog.sqlite` schema and rows stay 100% compatible with v0.6.0 in both directions
//!   (v0.6.0 catalogs open cleanly, and downgrading back to v0.6.0 ignores the sibling file).
//! - Unlike the 2000-entry `export_history` JSON array, receipts are indexed by exact
//!   canonical path (`PRIMARY KEY`), cover both rendered files and both halves of
//!   Original + Settings (`.xmp` included), and survive `export_history` resets.
//! - Restoring a `catalog.sqlite` backup from another machine/folder does not import foreign
//!   export receipts.
//! - The database file is created lazily only when recording an export for a writable library;
//!   read-only libraries and the Python Grainy's protected folders are never written.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use grainy_platform::export_safety::{ExportFileKind, ExportReceipt, ReceiptStore};
use grainy_platform::user_paths::{self, Environment};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

/// Sibling database filename inside a Grainy library folder.
pub const RECEIPTS_FILENAME: &str = "export_receipts.sqlite";

/// Maximum receipts retained (oldest rows by `recorded_at` are pruned when exceeded).
pub const MAX_RECEIPTS: usize = 100_000;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS export_receipts (
    canonical_path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime_secs INTEGER NOT NULL,
    mtime_nanos INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    volume_id INTEGER,
    file_id INTEGER,
    kind TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS export_receipts_recorded_at ON export_receipts(recorded_at);
";

struct State {
    conn: Option<Connection>,
    writable: bool,
}

/// Thread-safe SQLite [`ReceiptStore`] rooted in a catalog/library folder.
pub struct SqliteReceiptStore {
    path: PathBuf,
    read_only: bool,
    max_entries: usize,
    state: Mutex<State>,
}

impl SqliteReceiptStore {
    /// Create a lazy store pointing at `<library_dir>/export_receipts.sqlite`.
    /// Does not touch disk until a lookup (when the file already exists) or a writable record occurs.
    pub fn open_lazy(library_dir: impl AsRef<Path>, read_only: bool) -> Self {
        Self::open_lazy_with_limit(library_dir, read_only, MAX_RECEIPTS)
    }

    fn open_lazy_with_limit(library_dir: impl AsRef<Path>, read_only: bool, max_entries: usize) -> Self {
        let dir = library_dir.as_ref();
        let path = dir.join(RECEIPTS_FILENAME);
        let oracle = user_paths::is_oracle_folder(dir, &Environment::current());
        Self {
            path,
            read_only: read_only || oracle,
            max_entries: max_entries.max(1),
            state: Mutex::new(State { conn: None, writable: false }),
        }
    }

    /// Path to the sibling `export_receipts.sqlite` file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn ensure_reader<'a>(&self, state: &'a mut State) -> Result<Option<&'a Connection>, String> {
        if state.conn.is_some() {
            return Ok(state.conn.as_ref());
        }
        match fs::symlink_metadata(&self.path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("cannot inspect export receipts: {err}")),
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err("export receipts path is not a regular file".into());
                }
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn =
            Connection::open_with_flags(&self.path, flags).map_err(|e| format!("cannot open export receipts: {e}"))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("cannot configure export receipts timeout: {e}"))?;
        state.conn = Some(conn);
        state.writable = false;
        Ok(state.conn.as_ref())
    }

    fn ensure_writer<'a>(&self, state: &'a mut State) -> Result<&'a mut Connection, String> {
        if self.read_only {
            return Err("export receipt store is read-only".into());
        }
        if state.conn.is_some() && !state.writable {
            state.conn = None;
        }
        if state.conn.is_none() {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("cannot create receipt folder: {e}"))?;
            }
            if let Ok(meta) = fs::symlink_metadata(&self.path) {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err("export receipts path is not a regular file".into());
                }
            }
            let flags =
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(&self.path, flags)
                .map_err(|e| format!("cannot open export receipts for writing: {e}"))?;
            conn.busy_timeout(Duration::from_secs(5))
                .map_err(|e| format!("cannot configure export receipts timeout: {e}"))?;
            conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
                .map_err(|e| format!("cannot tune export receipts: {e}"))?;
            conn.execute_batch(SCHEMA_SQL).map_err(|e| format!("cannot initialize export receipts schema: {e}"))?;
            state.conn = Some(conn);
            state.writable = true;
        }
        Ok(state.conn.as_mut().expect("writer connection initialized"))
    }
}

fn parse_receipt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<ExportReceipt, String>> {
    let canonical_path: String = row.get(0)?;
    let size_i64: i64 = row.get(1)?;
    let mtime_secs: i64 = row.get(2)?;
    let mtime_nanos_i64: i64 = row.get(3)?;
    let sha256: String = row.get(4)?;
    let volume_id: Option<i64> = row.get(5)?;
    let file_id: Option<i64> = row.get(6)?;
    let kind_str: String = row.get(7)?;
    let recorded_at: String = row.get(8)?;

    let Ok(size) = u64::try_from(size_i64) else {
        return Ok(Err("negative receipt size".into()));
    };
    let Ok(mtime_nanos) = u32::try_from(mtime_nanos_i64) else {
        return Ok(Err("invalid receipt mtime_nanos".into()));
    };
    if mtime_nanos >= 1_000_000_000 {
        return Ok(Err("receipt mtime_nanos out of range".into()));
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Ok(Err("invalid receipt sha256".into()));
    }
    let Some(kind) = ExportFileKind::parse(&kind_str) else {
        return Ok(Err("invalid receipt kind".into()));
    };

    Ok(Ok(ExportReceipt {
        canonical_path,
        size,
        mtime_secs,
        mtime_nanos,
        sha256,
        volume_id: volume_id.map(|v| v as u64),
        file_id: file_id.map(|v| v as u64),
        kind,
        recorded_at,
    }))
}

impl ReceiptStore for SqliteReceiptStore {
    fn lookup(&self, canonical_path: &str) -> Result<Option<ExportReceipt>, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = self.ensure_reader(&mut state)? else {
            return Ok(None);
        };
        let row = conn
            .query_row(
                "SELECT canonical_path, size, mtime_secs, mtime_nanos, sha256, volume_id, file_id, kind, recorded_at \
                 FROM export_receipts WHERE canonical_path = ?1",
                [canonical_path],
                parse_receipt_row,
            )
            .optional()
            .map_err(|e| format!("cannot read export receipt: {e}"))?;
        match row {
            None => Ok(None),
            Some(Ok(receipt)) => Ok(Some(receipt)),
            Some(Err(corrupt)) => Err(corrupt),
        }
    }

    fn record(&self, receipt: &ExportReceipt) -> Result<(), String> {
        self.record_batch(std::slice::from_ref(receipt))
    }

    fn record_batch(&self, receipts: &[ExportReceipt]) -> Result<(), String> {
        if self.read_only || receipts.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let conn = self.ensure_writer(&mut state)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("cannot start receipt transaction: {e}"))?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO export_receipts \
                     (canonical_path, size, mtime_secs, mtime_nanos, sha256, volume_id, file_id, kind, recorded_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(|e| format!("cannot prepare receipt insert: {e}"))?;
            for r in receipts {
                let size_i64 = i64::try_from(r.size).map_err(|_| "export file size exceeds SQLite range")?;
                stmt.execute(params![
                    r.canonical_path,
                    size_i64,
                    r.mtime_secs,
                    i64::from(r.mtime_nanos),
                    r.sha256,
                    r.volume_id.map(|v| v as i64),
                    r.file_id.map(|v| v as i64),
                    r.kind.as_str(),
                    r.recorded_at,
                ])
                .map_err(|e| format!("cannot insert export receipt: {e}"))?;
            }
        }
        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM export_receipts", [], |r| r.get(0))
            .map_err(|e| format!("cannot count export receipts: {e}"))?;
        if count > self.max_entries as i64 {
            let excess = count - self.max_entries as i64;
            tx.execute(
                "DELETE FROM export_receipts WHERE canonical_path IN \
                 (SELECT canonical_path FROM export_receipts ORDER BY recorded_at ASC LIMIT ?1)",
                [excess],
            )
            .map_err(|e| format!("cannot prune old export receipts: {e}"))?;
        }
        tx.commit().map_err(|e| format!("cannot commit export receipts: {e}"))?;
        Ok(())
    }

    fn remove(&self, canonical_path: &str) -> Result<(), String> {
        if self.read_only {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.path.exists() {
            return Ok(());
        }
        let conn = self.ensure_writer(&mut state)?;
        conn.execute("DELETE FROM export_receipts WHERE canonical_path = ?1", [canonical_path])
            .map_err(|e| format!("cannot delete stale export receipt: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Catalog;
    use grainy_platform::export_safety::{
        build_receipt_for_written_file, sha256_hex, strip_verbatim_prefix, write_export_bytes, ExportWriteError,
        OverwriteGuard, OverwriteRefusal,
    };
    use std::collections::HashSet;
    use std::sync::Arc;

    #[test]
    fn lazy_store_does_not_touch_v060_or_readonly_catalog_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("library");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();
        let catalog = Catalog::new(&lib).unwrap();
        let tables_before: Vec<String> = catalog
            .rows("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name", [])
            .unwrap()
            .into_iter()
            .map(|r| r["name"].as_str().unwrap().to_owned())
            .collect();

        // Lookup before any export creates NO file on disk.
        let store = Arc::new(SqliteReceiptStore::open_lazy(&lib, false));
        assert!(store.lookup("nonexistent").unwrap().is_none());
        assert!(!store.path().exists(), "lookup must not create export_receipts.sqlite");

        // Recording a written export creates the sibling DB while leaving catalog.sqlite untouched.
        let out = out_dir.join("photo.jpg");
        let create_guard = OverwriteGuard::disallow(Some(store.clone()));
        write_export_bytes(&out, None, b"export-v1", &create_guard, None).unwrap();
        assert!(store.path().is_file());

        // Re-open in a brand-new store (simulating app restart) and verify overwrite succeeds!
        let store2 = Arc::new(SqliteReceiptStore::open_lazy(&lib, false));
        let replace_guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store2));
        write_export_bytes(&out, None, b"export-v2", &replace_guard, None).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"export-v2");

        // catalog.sqlite schema is 100% unchanged (safe for going back to v0.6.0).
        let tables_after: Vec<String> = catalog
            .rows("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name", [])
            .unwrap()
            .into_iter()
            .map(|r| r["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(tables_before, tables_after);
    }

    #[test]
    fn readonly_store_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("readonly_lib");
        fs::create_dir_all(&lib).unwrap();
        let file = dir.path().join("x.jpg");
        fs::write(&file, b"abc").unwrap();
        let receipt = build_receipt_for_written_file(&file, sha256_hex(b"abc"), ExportFileKind::Rendered).unwrap();

        let store = SqliteReceiptStore::open_lazy(&lib, true);
        store.record(&receipt).unwrap();
        assert!(!store.path().exists(), "read-only store must never create files");
    }

    #[test]
    fn corrupt_receipt_db_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("corrupt_lib");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(lib.join(RECEIPTS_FILENAME), b"not a sqlite database").unwrap();

        let target = out_dir.join("a.jpg");
        fs::write(&target, b"keep-me").unwrap();

        let store = Arc::new(SqliteReceiptStore::open_lazy(&lib, false));
        let guard = OverwriteGuard::new(HashSet::new(), HashSet::new(), HashSet::new(), true, Some(store));
        let err = write_export_bytes(&target, None, b"clobber", &guard, None).unwrap_err();
        assert!(matches!(err, ExportWriteError::Refused(OverwriteRefusal::ReceiptStoreUnreadable)));
        assert_eq!(fs::read(&target).unwrap(), b"keep-me");
    }

    #[test]
    fn prunes_oldest_receipts_beyond_limit() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteReceiptStore::open_lazy_with_limit(dir.path(), false, 3);
        for i in 1..=5 {
            let p = dir.path().join(format!("f{i}.jpg"));
            fs::write(&p, format!("data-{i}")).unwrap();
            let mut r = build_receipt_for_written_file(
                &p,
                sha256_hex(format!("data-{i}").as_bytes()),
                ExportFileKind::Rendered,
            )
            .unwrap();
            r.recorded_at = format!("2026-01-0{i}T00:00:00.000000Z");
            store.record(&r).unwrap();
        }
        let canon = |i: usize| strip_verbatim_prefix(&fs::canonicalize(dir.path().join(format!("f{i}.jpg"))).unwrap());
        assert!(store.lookup(&canon(1)).unwrap().is_none());
        assert!(store.lookup(&canon(2)).unwrap().is_none());
        assert!(store.lookup(&canon(3)).unwrap().is_some());
        assert!(store.lookup(&canon(4)).unwrap().is_some());
        assert!(store.lookup(&canon(5)).unwrap().is_some());
    }

    #[test]
    fn platform_path_key_matches_catalog_platform_path_key() {
        let catalog_platform = crate::folders::Platform::native();
        let samples = if cfg!(windows) {
            vec![r"C:\Photos\Sub\IMG_001.JPG", r"c:/photos/sub/../Sub/img_001.jpg", r"\\server\share\dir\file.png"]
        } else {
            vec!["/Users/test/Photos/IMG_001.JPG", "/Users/test/Photos/sub/../IMG_001.JPG"]
        };
        for sample in samples {
            assert_eq!(
                grainy_platform::export_safety::platform_path_key(sample),
                catalog_platform.path_key(sample),
                "mismatch for {sample}"
            );
        }
    }
}
