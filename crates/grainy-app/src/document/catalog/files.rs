//! File management on the catalogue (work package 22: luma/manager.py `rename`, `move`, `move_selected_folder`,
//! `remove(True)`, `relink`, `backup`, `restore`, `reload_current`; luma/folder_panel.py `apply_many`), done with
//! grainy-library's ports of the oracle's own functions (`library.move_files`, `move_folder`, `relink`,
//! `restore_backup`, `folder_locations.apply_relinks`) on the document's catalogue.
//!
//! What the window does around them is the oracle's too: the open photo's pending change is stored first
//! (`w.commit()`), the open photo is left while its path changes and opened again afterwards (`reload_current`,
//! `apply_many`), and the list is read again. Original files are only ever moved by `move_files` / `move_folder`
//! (which refuse existing targets and move back on failure); nothing here deletes a file.

use std::path::{Path, PathBuf};

use grainy_library::folder_locations::Plan;
use serde_json::{json, Value};

use super::{err, local_now, unique_suffix, CatalogDocument};
use crate::document::Document;

/// One operation.
#[derive(Debug, Clone, PartialEq)]
pub enum FileOp {
    /// `w.commit()` (and `save_keywords`): the open photo's pending change is stored.
    Commit,
    /// `manager.rename` / `manager.move` after their boxes: `library.move_files(catalog, mapping)` then
    /// `reload_current`. Answers [`FileReply::Count`] (the moved files).
    MoveFiles { mapping: Vec<(String, String)> },
    /// `manager.move_selected_folder`: `library.move_folder(catalog, source, destination)` then `reload_current`.
    MoveFolder { source: String, destination: String },
    /// `manager.remove(True)` after the files went to the recycle bin: every row (virtual copies too) whose path is
    /// one of `paths` leaves the catalogue. Answers [`FileReply::Count`].
    RemovePaths { paths: Vec<String> },
    /// Refresh the listing after originals and their virtual copies have been recycled.
    Trashed { ids: Vec<i64> },
    /// `manager.relink`: `library.relink(catalog, id, path)` then `reload_current`.
    Relink { id: u64, path: String },
    /// `manager.backup`: `catalog.backup(path)` after the commit.
    Backup { path: PathBuf },
    /// `manager.restore` after its question: `library.restore_backup(catalog, path)`; the collection, the rules and
    /// the folder of the list are cleared and every thumbnail is made again.
    Restore { path: PathBuf },
    /// `FolderPanel.apply_many`: a backup `backups/folder-location-….sqlite`, then
    /// `folder_locations.apply_relinks(catalog, plans)`; the open photo is left and opened again when it moved.
    /// Answers [`FileReply::Count`].
    ApplyRelinks { plans: Vec<Plan> },
    /// `photo_model.invalidate_thumbnails(ids)`: the thumbnails of `ids` are read again (a rebuilt preview).
    Invalidate { ids: Vec<u64> },
    /// An external editor saved changes to `id`'s file on disk: forgets cached DNG metadata, cancels
    /// any waiting resets for `id` (and virtual copies sharing its file) with a brief notice, and bumps
    /// thumbnails.
    FileModified { id: u64 },
}

/// What an operation answers.
#[derive(Debug, Clone, PartialEq)]
pub enum FileReply {
    Done,
    Count(usize),
}

/// Runs `op` on the catalogue document (called by `Document::file_op`).
pub(super) fn apply(doc: &mut CatalogDocument, op: FileOp) -> Result<FileReply, String> {
    if doc.read_only {
        return Err("read-only".into());
    }
    if let FileOp::Invalidate { ids } = &op {
        for id in ids {
            doc.bump(*id);
        }
        return Ok(FileReply::Done);
    }
    if let FileOp::FileModified { id } = &op {
        let id = *id;
        if let Ok(Some(row)) = doc.catalog.photo(id as i64) {
            let path = PathBuf::from(row["path"].as_str().unwrap_or_default());
            if super::origin::is_dng_path(&path) {
                super::origin::forget_dng_path(&path);
            }
            doc.cancel_deferred_external_for_path(&path);
        }
        doc.cancel_deferred_external(id);
        doc.bump(id);
        return Ok(FileReply::Done);
    }
    if let FileOp::Trashed { ids } = &op {
        // The command flushed pending edits before it began recycling files.
        forget_removed(doc, ids);
        return Ok(FileReply::Count(ids.len()));
    }
    commit(doc)?;
    match op {
        FileOp::Invalidate { .. } | FileOp::FileModified { .. } | FileOp::Trashed { .. } => Ok(FileReply::Done),
        FileOp::Commit => Ok(FileReply::Done),
        FileOp::MoveFiles { mapping } => {
            for (src, dst) in &mapping {
                for path in [src, dst] {
                    crate::paths::writable(Path::new(path)).map_err(err)?;
                }
            }
            let (affected_ids, mut forget_paths) = move_files_targets(&doc.catalog, &mapping);
            let count = grainy_library::library::move_files(&doc.catalog, &mapping).map_err(err)?;
            for (_, dst) in &mapping {
                let p = PathBuf::from(dst);
                if super::origin::is_dng_path(&p) {
                    forget_paths.push(p);
                }
            }
            strip_linear_raw_after_move(doc, &affected_ids, &forget_paths);
            reload_current(doc);
            Ok(FileReply::Count(count))
        }
        FileOp::MoveFolder { source, destination } => {
            for path in [&source, &destination] {
                crate::paths::writable(Path::new(path)).map_err(err)?;
            }
            if grainy_platform::user_paths::contains_oracle(
                Path::new(&source),
                &grainy_platform::Environment::current(),
            ) || grainy_platform::user_paths::resolved_within(doc.catalog.directory(), Path::new(&source))
            {
                return Err("cannot move a folder containing application data".into());
            }
            let affected_ids = doc.catalog.folder_photo_ids(&source).unwrap_or_default();
            let mut forget_paths = dng_paths_of(&doc.catalog, &affected_ids);
            grainy_library::library::move_folder(&doc.catalog, &source, &destination).map_err(err)?;
            forget_paths.extend(dng_paths_of(&doc.catalog, &affected_ids));
            strip_linear_raw_after_move(doc, &affected_ids, &forget_paths);
            reload_current(doc);
            Ok(FileReply::Done)
        }
        FileOp::RemovePaths { paths } => {
            let ids: Vec<i64> = doc
                .catalog
                .photos()
                .map_err(err)?
                .iter()
                .filter(|p| p["path"].as_str().is_some_and(|path| paths.iter().any(|q| q == path)))
                .filter_map(|p| p["id"].as_i64())
                .collect();
            doc.catalog.remove_photos(&ids).map_err(err)?;
            forget_removed(doc, &ids);
            Ok(FileReply::Count(ids.len()))
        }
        FileOp::Relink { id, path } => {
            let (old_path, affected_ids) = grainy_catalog::transaction::run(
                doc.catalog.connection(),
                false,
                || -> grainy_library::Result<(Option<String>, Vec<i64>)> {
                    let old_path = doc.catalog.photo(id as i64)?.and_then(|r| r["path"].as_str().map(str::to_owned));
                    let affected_ids = match old_path.as_deref() {
                        Some(old) => ids_for_path(&doc.catalog, old)?,
                        None => vec![id as i64],
                    };
                    grainy_library::library::relink(&doc.catalog, id as i64, &path)?;
                    strip_linear_raw_in_tx(&doc.catalog, &affected_ids)?;
                    Ok((old_path, affected_ids))
                },
            )
            .map_err(err)?;
            let mut forget_paths = Vec::new();
            let new_buf = PathBuf::from(&path);
            if super::origin::is_dng_path(&new_buf) {
                forget_paths.push(new_buf);
            }
            if let Some(old) = old_path {
                let old_buf = PathBuf::from(old);
                if super::origin::is_dng_path(&old_buf) {
                    forget_paths.push(old_buf);
                }
            }
            super::origin::forget_dng_paths(&forget_paths);
            for &aid in &affected_ids {
                doc.stale_linear_raw.remove(&(aid as u64));
                doc.cancel_deferred_external(aid as u64);
            }
            reload_current(doc);
            Ok(FileReply::Done)
        }
        FileOp::Backup { path } => {
            crate::paths::writable(&path).map_err(err)?;
            doc.catalog.backup(&path).map_err(err)?;
            Ok(FileReply::Done)
        }
        FileOp::Restore { path } => restore(doc, &path),
        FileOp::ApplyRelinks { plans } => apply_relinks(doc, &plans),
    }
}

fn forget_removed(doc: &mut CatalogDocument, ids: &[i64]) {
    let removed: std::collections::HashSet<i64> = ids.iter().copied().collect();
    if doc.open.as_ref().is_some_and(|open| removed.contains(&(open.id as i64))) {
        doc.clear_active_photo();
    }
    doc.listing.photos.retain(|photo| !removed.contains(&(photo.id as i64)));
    doc.request_refresh(true);
}

/// `w.commit()`: the pending change of the open photo is stored.
fn commit(doc: &mut CatalogDocument) -> Result<(), String> {
    doc.edit.commit("보정 변경");
    Document::flush(doc)
}

/// Port of `manager.reload_current`: the open photo is left, the list is read again, and the photo opens again when
/// it is still in the catalogue. Every listed photo's thumbnail is asked for again (paths may have changed).
fn reload_current(doc: &mut CatalogDocument) {
    let id = doc.open.as_ref().map(|o| o.id);
    doc.clear_active_photo();
    let ids: Vec<u64> = doc.listing.photos.iter().map(|p| p.id).collect();
    for id in ids {
        doc.bump(id);
    }
    if let Some(id) = id.filter(|id| doc.catalog.photo(*id as i64).ok().flatten().is_some()) {
        doc.restore = Some(id);
    }
    doc.request_refresh(false);
}

/// Port of `manager.restore` after the question (`restore_backup`, then the list without collection, rules and
/// folder; `photo_model.invalidate_thumbnails()`).
fn restore(doc: &mut CatalogDocument, path: &Path) -> Result<FileReply, String> {
    // SQLite may create a WAL index even on a read-only connection to a live backup.
    crate::paths::writable(path).map_err(err)?;
    crate::paths::writable(&doc.catalog.directory().join("backups")).map_err(err)?;
    grainy_library::library::restore_backup(&doc.catalog, path).map_err(err)?;
    doc.clear_active_photo();
    doc.cancel_all_deferred_external();
    super::origin::clear_dng_cache();
    doc.stale_linear_raw.clear();
    doc.query.collection = None;
    doc.query.rules = json!({});
    doc.query.folder = None;
    doc.memory.clear();
    doc.overlay.clear();
    let ids: Vec<u64> = doc.listing.photos.iter().map(|p| p.id).chain(doc.versions.keys().copied()).collect();
    for id in ids {
        doc.bump(id);
    }
    doc.listing.photos.clear();
    doc.request_refresh(true);
    Ok(FileReply::Done)
}

/// Port of `FolderPanel.apply_many` (the catalogue part; the window's folder filter and expanded folders are
/// rebased by the caller).
fn apply_relinks(doc: &mut CatalogDocument, plans: &[Plan]) -> Result<FileReply, String> {
    let stamp = local_now().format("%Y%m%d-%H%M%S");
    let backup = doc.folder.join("backups").join(format!("folder-location-{stamp}-{}.sqlite", unique_suffix()));
    doc.catalog.backup(&backup).map_err(err)?;
    let current = doc.open.as_ref().map(|o| o.id);
    let affected: Vec<u64> = plans.iter().flat_map(|p| p.updates.iter().map(|(_, id)| *id as u64)).collect();
    let affected_i64: Vec<i64> = affected.iter().map(|id| *id as i64).collect();
    let mut forget_paths = dng_paths_of(&doc.catalog, &affected_i64);
    for plan in plans {
        for (new_path, _) in &plan.updates {
            let p = PathBuf::from(new_path);
            if super::origin::is_dng_path(&p) {
                forget_paths.push(p);
            }
        }
    }
    let reopen = current.filter(|id| affected.contains(id));
    if reopen.is_some() {
        doc.clear_active_photo();
    }
    let result =
        grainy_catalog::transaction::run(doc.catalog.connection(), false, || -> grainy_library::Result<usize> {
            let count = grainy_library::folder_locations::apply_relinks(&doc.catalog, plans)?;
            strip_linear_raw_in_tx(&doc.catalog, &affected_i64)?;
            Ok(count)
        })
        .map_err(err);
    if let Some(id) = reopen {
        doc.restore = Some(id);
    }
    let count = result?;
    super::origin::forget_dng_paths(&forget_paths);
    for id in affected {
        doc.stale_linear_raw.remove(&id);
        doc.cancel_deferred_external(id);
        doc.bump(id);
    }
    doc.request_refresh(false);
    Ok(FileReply::Count(count))
}

fn ids_for_path(catalog: &grainy_catalog::Catalog, path: &str) -> grainy_catalog::rusqlite::Result<Vec<i64>> {
    let mut stmt = catalog.connection().prepare_cached("SELECT id FROM photos WHERE path=?1 COLLATE NOCASE")?;
    let out = stmt.query_map([path], |r| r.get(0))?.collect();
    out
}

fn dng_paths_of(catalog: &grainy_catalog::Catalog, ids: &[i64]) -> Vec<PathBuf> {
    if ids.is_empty() {
        return Vec::new();
    }
    let Ok(json_ids) = serde_json::to_string(ids) else { return Vec::new() };
    let Ok(mut stmt) = catalog.connection().prepare_cached(
        "SELECT path FROM photos WHERE id IN (SELECT value FROM json_each(?1)) AND lower(path) LIKE '%.dng'",
    ) else {
        return Vec::new();
    };
    let out = stmt
        .query_map([json_ids], |r| r.get::<_, String>(0))
        .ok()
        .map(|rows| rows.filter_map(Result::ok).map(PathBuf::from).collect())
        .unwrap_or_default();
    out
}

fn move_files_targets(catalog: &grainy_catalog::Catalog, mapping: &[(String, String)]) -> (Vec<i64>, Vec<PathBuf>) {
    let p = catalog.platform();
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut paths = Vec::new();
    let Ok(mut stmt) = catalog
        .connection()
        .prepare_cached("SELECT id, path FROM photos WHERE path=?1 COLLATE NOCASE OR path=?2 COLLATE NOCASE")
    else {
        return (ids, paths);
    };
    for (src, _) in mapping {
        let supplied = p.stored_path(src);
        let src_path = PathBuf::from(src);
        if super::origin::is_dng_path(&src_path) {
            paths.push(src_path);
        }
        if let Ok(rows) = stmt.query_map(grainy_catalog::rusqlite::params![src, supplied], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        }) {
            for (id, row_path) in rows.filter_map(Result::ok) {
                if seen.insert(id) {
                    ids.push(id);
                }
                let pb = PathBuf::from(row_path);
                if super::origin::is_dng_path(&pb) {
                    paths.push(pb);
                }
            }
        }
    }
    (ids, paths)
}

/// Removes only `linear_raw` from rows in `ids` that currently store it, preserving every other
/// stored metadata key and the exact Python/catalogue JSON formatting byte for byte. Rows without
/// `linear_raw` are never touched. Runs inside the caller's active SQLite transaction.
fn strip_linear_raw_in_tx(catalog: &grainy_catalog::Catalog, ids: &[i64]) -> grainy_catalog::rusqlite::Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let db = catalog.connection();
    let json_ids = serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned());
    let mut select = db.prepare_cached(
        "SELECT id, metadata FROM photos \
         WHERE id IN (SELECT value FROM json_each(?1)) \
           AND instr(metadata, '\"linear_raw\"') > 0",
    )?;
    let rows: Vec<(i64, String)> = select
        .query_map([json_ids], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<grainy_catalog::rusqlite::Result<_>>()?;
    drop(select);
    if rows.is_empty() {
        return Ok(0);
    }
    let mut update = db.prepare_cached("UPDATE photos SET metadata=?1 WHERE id=?2")?;
    let mut updated = 0usize;
    for (id, raw) in rows {
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&raw) else { continue };
        if map.shift_remove("linear_raw").is_some() {
            let serialized = grainy_catalog::json::dumps(&Value::Object(map), true, false, false);
            update.execute(grainy_catalog::rusqlite::params![serialized, id])?;
            updated += 1;
        }
    }
    Ok(updated)
}

/// Post-move cleanup for operations (`MoveFiles`, `MoveFolder`) whose disk moves and DB path update
/// already succeeded in `grainy-library`: strips `linear_raw` in one transaction right afterwards.
/// A failure here never reports an error for an already-succeeded move, never skips reload, and
/// marks the affected ids stale in memory so an old `linear_raw` can never be used.
fn strip_linear_raw_after_move(doc: &mut CatalogDocument, ids: &[i64], forget_paths: &[PathBuf]) {
    super::origin::forget_dng_paths(forget_paths);
    for &id in ids {
        doc.cancel_deferred_external(id as u64);
    }
    if ids.is_empty() {
        return;
    }
    match grainy_catalog::transaction::run(doc.catalog.connection(), false, || {
        strip_linear_raw_in_tx(&doc.catalog, ids)
    }) {
        Ok(_) => {
            for &id in ids {
                doc.stale_linear_raw.remove(&(id as u64));
            }
        }
        Err(error) => {
            log::warn!("could not clear linear_raw after move: {error}");
            for &id in ids {
                doc.stale_linear_raw.insert(id as u64);
            }
        }
    }
}

/// The paths of the photos `ids` (as the catalogue stores them), each once, in the order of `ids`
/// (`dict.fromkeys(p['path'] for p in selected_photos())`).
pub fn paths_of(catalog: &grainy_catalog::Catalog, ids: &[u64]) -> Result<Vec<String>, String> {
    let mut statement = catalog
        .connection()
        .prepare_cached(
            "SELECT p.path FROM json_each(?1) AS selection
         JOIN photos AS p ON p.id = selection.value
         GROUP BY p.path COLLATE BINARY ORDER BY MIN(selection.key)",
        )
        .map_err(err)?;
    let selected = serde_json::to_string(ids).map_err(err)?;
    let paths = statement.query_map([selected], |row| row.get(0)).map_err(err)?;
    paths.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

/// The rows `Catalog.photos()` gives (for the duplicate search and the catalogue check).
pub fn photo_rows(catalog: &grainy_catalog::Catalog) -> Result<Vec<Value>, String> {
    catalog.photos().map_err(err)
}
