//! A library folder on disk: the oracle's SQLite catalogue (`grainy-catalog`), listed through
//! `grainy_catalog::query` (filters, search, folders, collections, sort, stacks), with the oracle's commit and undo
//! semantics (luma/app.py `activate`, `commit`, `save_undo`, `undo`, `redo`, `apply_restored`, `restore_history`,
//! `paste_edits` with `manager.edit_photo`, `set_rating`, `set_flag`, `manager.set_label`, `manager.remove`) and the
//! import of `import_paths` / `import_next` (add in place).
//!
//! A library opened read-only is read and listed from a private snapshot in the Rust app's data folder: nothing of the original folder is ever written, and edits,
//! ratings and labels stay in memory.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use grainy_catalog::folders::Platform;
use grainy_catalog::rusqlite::{self, types::ValueRef};
use grainy_catalog::{query, Catalog};
use grainy_core::{normalized, Settings};
use serde_json::{json, Map, Value};

use super::{
    Collection, Document, FolderInputs, FolderNode, HistoryEntry, Kind, LabelField, Listing, ListingJob, PhotoEntry,
    Query, ResetBatchReport, ResetOutcome, ThumbCache,
};
use crate::state::{Change, Commit, EditState};

pub mod collections;
pub mod files;
pub(crate) mod origin;
pub mod stacks;

/// `adobe_history.HISTORY_PREFIX`: history rows imported from Lightroom keep their own label.
const HISTORY_PREFIX: &str = "Lightroom 상태 · ";

/// The clock of smart rules ("last 7 days"): the local time.
pub type Clock = Arc<dyn Fn() -> NaiveDateTime + Send + Sync>;

fn local_now() -> NaiveDateTime {
    chrono::Local::now().naive_local()
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Settings as the oracle stores them (`engine.normalized`, keys in the defaults' order).
fn stored(settings: &Settings) -> Value {
    grainy_catalog::settings(&Value::Object(settings.0.clone()))
        .map(|s| Value::Object(s.0))
        .unwrap_or_else(|_| Value::Object(settings.0.clone()))
}

fn settings_value(value: &Value) -> Settings {
    match value {
        Value::Object(map) => normalized(map),
        _ => normalized(&Map::new()),
    }
}

fn dim_u32(r: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<u32>> {
    Ok(match r.get_ref(index)? {
        ValueRef::Integer(v) if v >= 0 => u32::try_from(v).ok(),
        _ => None,
    })
}

fn photo_entry_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PhotoEntry> {
    let id: i64 = r.get(0)?;
    let source: Option<i64> = r.get(6)?;
    let width = dim_u32(r, 8)?;
    let height = dim_u32(r, 9)?;
    Ok(PhotoEntry {
        id: id as u64,
        path: PathBuf::from(r.get::<_, String>(1)?),
        name: r.get(2)?,
        rating: r.get(3)?,
        flag: r.get(4)?,
        label: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        virtual_source: source.filter(|s| *s != 0).map(|s| s as u64),
        stack: r.get(7)?,
        original: width.zip(height),
    })
}

/// The photo rows of `ids` on an open catalogue connection, in the order of `ids`.
/// Extracts `width`/`height` inside SQLite (`json_extract`) instead of deserializing the full EXIF JSON
/// blob per photo, and uses a single sequential table scan for large unfiltered views.
fn photo_rows_on(connection: &rusqlite::Connection, ids: &[i64], total: usize) -> Result<Vec<PhotoEntry>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    const COLS: &str = "id,path,name,rating,flag,label,virtual_source,stack_id,\
        CASE WHEN metadata!='{}' AND json_valid(metadata) THEN json_extract(metadata,'$.width') END,\
        CASE WHEN metadata!='{}' AND json_valid(metadata) THEN json_extract(metadata,'$.height') END";
    // A large catalogue's photos table also holds edit and EXIF blobs. Store just the grid
    // projection in an index so subsequent lists need neither the blobs nor JSON parsing.
    // SQLite keeps expressions current on edits, moves and deletes. Older catalogues build it
    // on their listing worker; a read-only database can still use the original table query.
    let table = if total >= 4096
        && connection.execute_batch(&format!("CREATE INDEX IF NOT EXISTS photos_grid_v1 ON photos({COLS})")).is_ok()
    {
        "photos INDEXED BY photos_grid_v1"
    } else {
        "photos"
    };
    // Large listing (e.g. All Photos / big folder): one sequential scan beats hundreds of IN(...) B-tree probes.
    if ids.len() > 1000 && ids.len().saturating_mul(4) >= total {
        let mut positions: HashMap<i64, usize> = HashMap::with_capacity(ids.len());
        for (pos, &id) in ids.iter().enumerate() {
            positions.entry(id).or_insert(pos);
        }
        let mut slots: Vec<Option<PhotoEntry>> = vec![None; ids.len()];
        let mut statement = connection.prepare_cached(&format!("SELECT {COLS} FROM {table}")).map_err(err)?;
        let mut cursor = statement.query([]).map_err(err)?;
        while let Some(row) = cursor.next().map_err(err)? {
            let id: i64 = row.get(0).map_err(err)?;
            if let Some(&pos) = positions.get(&id) {
                slots[pos] = Some(photo_entry_from_row(row).map_err(err)?);
            }
        }
        return Ok(slots.into_iter().flatten().collect());
    }
    let mut rows: HashMap<i64, PhotoEntry> = HashMap::with_capacity(ids.len());
    for part in ids.chunks(900) {
        let marks = vec!["?"; part.len()].join(",");
        let sql = format!("SELECT {COLS} FROM {table} WHERE id IN ({marks})");
        let mut statement = connection.prepare_cached(&sql).map_err(err)?;
        let mapped = statement.query_map(rusqlite::params_from_iter(part), photo_entry_from_row).map_err(err)?;
        for row in mapped {
            let entry = row.map_err(err)?;
            rows.insert(entry.id as i64, entry);
        }
    }
    Ok(ids.iter().filter_map(|id| rows.remove(id)).collect())
}

fn collections_of(connection: &rusqlite::Connection) -> Result<Vec<Collection>, String> {
    let mut statement =
        connection.prepare_cached("SELECT id,name,parent_id,rules FROM collections ORDER BY name").map_err(err)?;
    let rows = statement
        .query_map([], |r| {
            Ok(Collection {
                id: r.get(0)?,
                name: r.get(1)?,
                parent: r.get(2)?,
                smart: r.get::<_, Option<String>>(3)?.is_some(),
            })
        })
        .map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

/// `Catalog.removed_folders` read from the catalogue connection (the listing job has no `Catalog`).
fn removed_folders_of(connection: &rusqlite::Connection) -> Vec<String> {
    let text: Option<String> =
        connection.query_row("SELECT value FROM preferences WHERE key='removed_folders'", [], |r| r.get(0)).ok();
    text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()))
        .unwrap_or_default()
}

/// The flat `folder_nodes` list as a tree in O(F) time.
fn folder_tree(nodes: &[Value]) -> Vec<FolderNode> {
    let mut by_parent: HashMap<Option<&str>, Vec<&Value>> = HashMap::with_capacity(nodes.len());
    for n in nodes {
        by_parent.entry(n["parent"].as_str()).or_default().push(n);
    }
    fn build(by_parent: &HashMap<Option<&str>, Vec<&Value>>, parent: Option<&str>) -> Vec<FolderNode> {
        let Some(children) = by_parent.get(&parent) else {
            return Vec::new();
        };
        children
            .iter()
            .map(|n| {
                let key = n["key"].as_str().unwrap_or("");
                FolderNode {
                    path: n["path"].as_str().unwrap_or("").to_owned(),
                    name: n["name"].as_str().unwrap_or("").to_owned(),
                    direct: n["direct"].as_i64().unwrap_or(0),
                    total: n["total"].as_i64().unwrap_or(0),
                    children: build(by_parent, Some(key)),
                }
            })
            .collect()
    }
    build(&by_parent, None)
}

/// Port of `refresh_lists`' work: `library_query.query`, the rows of the result, the folder tree and the
/// collections, executed on a single tuned SQLite connection.
pub fn read_listing(db: &Path, options: &Value, now: NaiveDateTime, generation: u64) -> Result<Listing, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let connection = query::open_connection(db).map_err(err)?;
    let result = query::query_listing_on(Platform::native(), &connection, options, &cancel, now).map_err(err)?;
    let total = result.total.max(0) as usize;
    let photos = photo_rows_on(&connection, &result.ids, total)?;
    let nodes = Platform::native().folder_nodes(&result.folders, &result.roots).map_err(err)?;
    Ok(Listing {
        generation,
        photos,
        total,
        folders: folder_tree(&nodes),
        collections: collections_of(&connection)?,
        folder_inputs: FolderInputs {
            rows: result.folders,
            roots: result.roots,
            removed: removed_folders_of(&connection),
        },
    })
}

/// The labels changed in memory in a read-only library.
#[derive(Debug, Clone, Default)]
struct Overlay {
    rating: Option<i64>,
    flag: Option<i64>,
    label: Option<String>,
}

enum DeferredTarget {
    Whole,
    Partial { keys: Vec<String>, panels: Vec<&'static str> },
    Slider { slider: crate::state::SliderReset, allowed: Option<BTreeSet<String>> },
}

/// A requested reset waiting for a legacy DNG header. A later edit, undo, redo, re-reset,
/// replacement, relink, timeout, or library switch cancels it.
struct DeferredReset {
    start: origin::Start,
    target: DeferredTarget,
    path: PathBuf,
    fingerprint: Option<origin::Fingerprint>,
    expected_settings: Settings,
    token: Option<String>,
    open_mutations: Option<u64>,
    requested_at: Instant,
    batch_id: u64,
    label: String,
    sync: crate::state::SyncScope,
}

struct ResetBatch {
    label: String,
    changed: BTreeSet<u64>,
    waiting: BTreeSet<u64>,
    finished: usize,
    timed_out: usize,
    not_started: usize,
    missing: usize,
    unreadable: usize,
    cancelled_external: usize,
    errors: Vec<String>,
}

enum BatchOutcome {
    Changed,
    Unchanged,
    TimedOut,
    NotStarted,
    Missing,
    Unreadable,
    Deleted,
    Cancelled,
    CancelledExternal,
    Error(String),
}

enum TimeoutState {
    PendingUntil(Instant),
    ReadTimedOut,
    NeverStartedStalled,
}

/// A library folder.
pub struct CatalogDocument {
    catalog: Catalog,
    folder: PathBuf,
    /// The catalogue file listings read: the library's own, or the snapshot of a read-only library.
    listing_db: PathBuf,
    snapshot: Option<tempfile::TempDir>,
    read_only: bool,
    listing: Listing,
    query: Query,
    clock: Clock,
    /// The newest refresh asked for and the one shown.
    requested: u64,
    applied: u64,
    pending: bool,
    /// Open the first photo when the open one is not listed (`ensure_current`).
    ensure_current: bool,
    /// Safe mode: while no photo is open and no refresh asks for one, the first photo does not open by itself.
    hold_first: bool,
    /// The photo the saved session had open: opened when a listing shows it (`restore_photo_id`).
    restore: Option<u64>,
    open: Option<PhotoEntry>,
    edit: EditState,
    probe_pool: Arc<origin::DngProbePool>,
    mono_clock: origin::MonoClock,
    origin_waker: Option<origin::OriginWaker>,
    deferred_resets: HashMap<u64, DeferredReset>,
    reset_batches: HashMap<u64, ResetBatch>,
    next_batch_id: u64,
    completed_reset_reports: VecDeque<ResetBatchReport>,
    stale_linear_raw: HashSet<u64>,
    notice: Option<String>,
    selection: BTreeSet<u64>,
    selection_anchor: Option<u64>,
    copied: Option<Settings>,
    versions: HashMap<u64, u64>,
    /// Read-only libraries: the edits of photos that are not open, in memory.
    memory: HashMap<u64, EditState>,
    overlay: HashMap<u64, Overlay>,
    history: Vec<HistoryEntry>,
    /// The open photo's commits not yet handed to Auto Sync.
    commits: Vec<(u64, Commit)>,
    _library_lock: Option<crate::session_state::LibraryLock>,
    prune_thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CatalogDocument {
    fn drop(&mut self) {
        if let Some(handle) = self.prune_thread.take() {
            let _ = handle.join();
        }
    }
}

/// A verified private copy of the catalogue in `folder` and its committed WAL, in a new temporary folder under
/// `scratch` (removed when the returned guard is dropped), with the WAL frames folded in: a self-contained
/// database at the returned path. The source is only read; a source that changes while it is copied is refused.
pub fn snapshot_catalog(folder: &Path, scratch: &Path) -> Result<(tempfile::TempDir, PathBuf), String> {
    // Validate before creating a directory or removing an old snapshot. In particular,
    // scratch == folder must never unlink the source catalogue and its WAL.
    if crate::paths::is_oracle_folder(scratch, &crate::paths::Locations::current())
        || crate::paths::is_within(scratch, folder)
    {
        return Err("the snapshot folder must be the Rust app's own".into());
    }
    // SQLite may create a shared-memory index even for a read-only live WAL connection.
    // Only open SQLite on our private copy. Reject a changing source instead of mixing generations.
    std::fs::create_dir_all(scratch).map_err(err)?;
    let snapshot = tempfile::tempdir_in(scratch).map_err(err)?;
    let db = "catalog.sqlite";
    let wal = "catalog.sqlite-wal";
    let journal = folder.join("catalog.sqlite-journal");
    if journal.try_exists().map_err(err)? {
        return Err("the source library has a rollback journal; close it before opening a snapshot".into());
    }
    let fingerprint = |name: &str| -> std::io::Result<Option<[u8; 32]>> {
        match grainy_library::fsops::digest_bytes(&folder.join(name)) {
            Ok(hash) => Ok(Some(hash)),
            Err(e) if name == wal && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    };
    let before = [fingerprint(db).map_err(err)?, fingerprint(wal).map_err(err)?];
    for (name, hash) in [db, wal].into_iter().zip(before) {
        if let Some(expected) = hash {
            let target = snapshot.path().join(name);
            let mut input = std::fs::File::open(folder.join(name)).map_err(err)?;
            std::io::copy(&mut input, &mut std::fs::File::create(&target).map_err(err)?).map_err(err)?;
            if grainy_library::fsops::digest_bytes(&target).map_err(err)? != expected {
                return Err("the source library changed while taking the snapshot; try again".into());
            }
        }
    }
    if journal.try_exists().map_err(err)? || before != [fingerprint(db).map_err(err)?, fingerprint(wal).map_err(err)?] {
        return Err("the source library changed while taking the snapshot; try again".into());
    }
    let listing = snapshot.path().join(db);
    // Recover committed WAL frames in the copy and leave a self-contained read-only database.
    let copied = rusqlite::Connection::open(&listing).map_err(err)?;
    copied.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE").map_err(err)?;
    copied.close().map_err(|(_, e)| err(e))?;
    Ok((snapshot, listing))
}

impl CatalogDocument {
    /// The writer of [`Document::edit_photos_batch`] (`retarget`: the values are fitted to each photo's file) and
    /// [`Document::edit_photos_batch_own`].
    fn write_batch(
        &mut self,
        ids: &[u64],
        settings: &[Settings],
        label: &str,
        retarget: bool,
    ) -> Result<Vec<u64>, String> {
        if ids.len() != settings.len() {
            return Err("일괄 보정 대상이 올바르지 않습니다.".into());
        }
        // `records()`: the pending change is committed and stored first.
        self.edit.commit("보정 변경");
        Document::flush(self)?;
        let mut values = Vec::new();
        for (&id, value) in ids.iter().zip(settings) {
            values.push(if retarget {
                crate::commands::sync::fitted(value, &Document::photo_info(self, id))?
            } else {
                value.clone()
            });
        }
        let open = self.open.as_ref().map(|o| o.id);
        if self.read_only {
            let mut changed = Vec::new();
            for (&id, value) in ids.iter().zip(&values) {
                if crate::state::settings_eq(&Document::stored_settings_of(self, id)?, value) {
                    continue;
                }
                if Some(id) == open {
                    self.edit.replace(value.clone(), label);
                    self.edit.take_journal();
                    self.edit.take_commits();
                    self.cancel_deferred(id);
                    self.bump(id);
                } else {
                    self.edit_photo(id, value, label)?;
                }
                changed.push(id);
            }
            return Ok(changed);
        }
        let mut records = Vec::new();
        for &id in ids {
            let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
            records.push(json!({"id": id, "path": row["path"], "settings": row["settings"]}));
        }
        let values: Vec<Value> = values.iter().map(stored).collect();
        let options = grainy_service::batch::ApplyOptions {
            label: label.to_owned(),
            remember: false,
            switch: false,
            ..Default::default()
        };
        let changed = grainy_service::batch::apply(&self.catalog, &records, &values, &options, None).map_err(err)?;
        let changed: Vec<u64> = changed.into_iter().map(|id| id as u64).collect();
        for &id in &changed {
            self.cancel_deferred(id);
            self.bump(id);
        }
        // `refresh_command_edits`: the open photo's state and stacks are read again from the catalogue.
        if let Some(id) = open.filter(|id| changed.contains(id)) {
            let version = self.edit.version();
            let mut state = self.load(id)?;
            // The picture is developed again: the version only ever grows.
            let live = state.settings().clone();
            while state.version() <= version {
                state.set_all(live.clone());
            }
            self.edit = state;
            self.refresh_history();
        }
        Ok(changed)
    }

    /// Opens (or creates) the library in `folder` for writing. Refuses the Python Grainy's folders (they open
    /// read-only, through [`CatalogDocument::open_read_only`]).
    pub fn open(folder: &Path) -> Result<Self, String> {
        if crate::paths::is_oracle_folder(folder, &crate::paths::Locations::current()) {
            return Err(format!("{} belongs to the Python Grainy: it opens read-only only", folder.display()));
        }
        for name in [
            "catalog.sqlite",
            "catalog.sqlite-wal",
            "catalog.sqlite-shm",
            "catalog.sqlite-journal",
            "backups",
            "thumbnails",
            "previews",
        ] {
            crate::paths::writable(&folder.join(name)).map_err(err)?;
        }
        std::fs::create_dir_all(folder).map_err(err)?;
        let lock = crate::session_state::document_lock(folder)?;
        let existing = folder.join("catalog.sqlite").is_file();
        let catalog = Catalog::new(folder).map_err(err)?;
        let folder = catalog.directory().to_owned();
        let listing = folder.join("catalog.sqlite");
        let mut doc = Self::build(catalog, folder.clone(), listing, false);
        doc._library_lock = Some(lock);
        let has_cache_files = ["thumbnails", "previews"]
            .iter()
            .any(|sub| std::fs::read_dir(folder.join(sub)).ok().is_some_and(|mut it| it.next().is_some()));
        if existing && has_cache_files && !crate::context::FROZEN_TIMING.load(std::sync::atomic::Ordering::Relaxed) {
            let dir = folder.to_path_buf();
            doc.prune_thread = std::thread::Builder::new()
                .name("grainy-cache-prune".into())
                .spawn(move || {
                    if let Ok(stats) =
                        grainy_catalog::preview::prune_cache(&dir, grainy_catalog::preview::DEFAULT_CACHE_LIMIT_BYTES)
                    {
                        if stats.removed_files > 0 {
                            log::info!(
                                "pruned {} stale/LRU cache files ({:.1} MiB freed)",
                                stats.removed_files,
                                stats.freed_bytes as f64 / (1024.0 * 1024.0)
                            );
                        }
                    }
                })
                .ok();
        }
        Ok(doc)
    }

    /// The document over an already opened catalogue (tests give one with deterministic clocks).
    pub fn with_catalog(catalog: Catalog) -> Result<Self, String> {
        let folder = catalog.directory().to_path_buf();
        let read_only = catalog.is_reader();
        let listing_db = folder.join("catalog.sqlite");
        let lock = if read_only { None } else { Some(crate::session_state::document_lock(&folder)?) };
        let mut doc = Self::build(catalog, folder, listing_db, read_only);
        doc._library_lock = lock;
        Ok(doc)
    }

    /// Opens a verified private copy of the catalogue and its committed WAL in `scratch`.
    pub fn open_read_only(folder: &Path, scratch: &Path) -> Result<Self, String> {
        let (snapshot, listing) = snapshot_catalog(folder, scratch)?;
        // Listing jobs update browser indexes in this private copy. A normal WAL
        // reader can coexist with them; immutable readers assume its pages never change.
        let writer = rusqlite::Connection::open(&listing).map_err(err)?;
        writer.execute_batch("PRAGMA journal_mode=WAL").map_err(err)?;
        let catalog = Catalog::open_live_reader(snapshot.path()).map_err(err)?;
        let mut doc = Self::build(catalog, folder.to_owned(), listing, true);
        doc.snapshot = Some(snapshot);
        Ok(doc)
    }

    fn build(catalog: Catalog, folder: PathBuf, listing_db: PathBuf, read_only: bool) -> Self {
        Self {
            catalog,
            folder,
            listing_db,
            snapshot: None,
            read_only,
            listing: Listing::default(),
            query: Query::default(),
            clock: Arc::new(local_now),
            requested: 1,
            applied: 0,
            pending: true,
            ensure_current: true,
            hold_first: false,
            restore: None,
            open: None,
            edit: EditState::default(),
            probe_pool: origin::DngProbePool::global(),
            mono_clock: origin::system_clock(),
            origin_waker: None,
            deferred_resets: HashMap::new(),
            reset_batches: HashMap::new(),
            next_batch_id: 1,
            completed_reset_reports: VecDeque::new(),
            stale_linear_raw: HashSet::new(),
            notice: None,
            selection: BTreeSet::new(),
            selection_anchor: None,
            copied: None,
            versions: HashMap::new(),
            memory: HashMap::new(),
            overlay: HashMap::new(),
            history: Vec::new(),
            commits: Vec::new(),
            _library_lock: None,
            prune_thread: None,
        }
    }

    /// Sets the clock of smart rules (tests).
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// The catalogue (read-only through `&`; writes go through the document).
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The library folder.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The listing job of the newest refresh, once (the window runs it in the background).
    pub fn listing_job(&mut self) -> Option<ListingJob> {
        if !self.pending {
            return None;
        }
        self.pending = false;
        let stack_orders = self.catalog.preference("stack_orders", json!({})).unwrap_or_else(|_| json!({}));
        let options = self.query.options(stack_orders);
        let db = self.listing_db.clone();
        let clock = self.clock.clone();
        let generation = self.requested;
        Some(Box::new(move || read_listing(&db, &options, clock(), generation)))
    }

    /// Whether a refresh was asked for and not answered.
    pub fn listing_pending(&self) -> bool {
        self.applied < self.requested
    }

    /// Asks for the list to be read again.
    pub fn request_refresh(&mut self, ensure_current: bool) {
        self.requested += 1;
        self.pending = true;
        self.ensure_current |= ensure_current;
    }

    /// Shows a listing (stale ones are dropped). The open photo stays open when it is listed; otherwise the first
    /// photo opens when `ensure_current` was asked for (`refresh_lists(ensure_current=True)`).
    pub fn apply_listing(&mut self, mut listing: Listing) {
        if listing.generation < self.applied || listing.generation > self.requested {
            return;
        }
        self.applied = listing.generation;
        for photo in &mut listing.photos {
            if let Some(o) = self.overlay.get(&photo.id) {
                photo.rating = o.rating.unwrap_or(photo.rating);
                photo.flag = o.flag.unwrap_or(photo.flag);
                if let Some(label) = &o.label {
                    photo.label = label.clone();
                }
            }
        }
        let previous = std::mem::replace(&mut self.listing, listing);
        // Free a large result's individually allocated paths and names off the drawing thread.
        if previous.photos.len() >= 4096 {
            rayon::spawn(move || drop(previous));
        }
        if !self.selection.is_empty() {
            let mut present: HashSet<u64> = HashSet::with_capacity(self.selection.len());
            for photo in &self.listing.photos {
                if self.selection.contains(&photo.id) {
                    present.insert(photo.id);
                    if present.len() == self.selection.len() {
                        break;
                    }
                }
            }
            self.selection.retain(|id| present.contains(id));
        }
        let ensure = std::mem::take(&mut self.ensure_current);
        if ensure || self.open.is_some() {
            self.hold_first = false;
        }
        // The saved session's photo comes first when it is listed (`desired in positions`).
        if let Some(index) = self.restore.take().and_then(|id| self.listing.photos.iter().position(|p| p.id == id)) {
            self.select(index);
            return;
        }
        let open_entry =
            self.open.as_ref().and_then(|open| self.listing.photos.iter().find(|p| p.id == open.id).cloned());
        match (self.open.as_ref().map(|p| p.id), open_entry) {
            (Some(id), Some(mut entry)) => {
                let original = self.open.as_ref().and_then(|o| o.original);
                entry.original = entry.original.or(original);
                self.open = Some(entry);
                self.selection.insert(id);
            }
            (Some(_), None) if !ensure => {}
            (None, _) if self.hold_first => {}
            _ => {
                if self.listing.photos.is_empty() {
                    if ensure || self.open.is_some() {
                        self.clear_active_photo();
                    }
                } else {
                    self.select(0);
                }
            }
        }
    }

    /// Reads the newest listing now (tests and the first frame of a small library).
    pub fn refresh_now(&mut self) -> Result<(), String> {
        self.pending = true;
        if let Some(job) = self.listing_job() {
            let listing = job()?;
            self.apply_listing(listing);
        }
        Ok(())
    }

    /// Port of `clear_active_photo`.
    fn clear_active_photo(&mut self) {
        if !self.leave_current() {
            return;
        }
        self.open = None;
        self.edit = EditState::default();
        self.history.clear();
    }

    /// Commits and stores the open photo's pending change before it is left; a read-only library keeps its
    /// state in memory.
    fn leave_current(&mut self) -> bool {
        self.edit.commit("보정 변경");
        if let Err(message) = Document::flush(self) {
            log::warn!("cannot store the edit: {message}");
            return false;
        }
        if let (true, Some(open)) = (self.read_only, &self.open) {
            self.memory.insert(open.id, std::mem::take(&mut self.edit));
        }
        true
    }

    /// Port of `activate`'s reads: the stored settings and the `undo:{id}` stacks.
    fn load(&mut self, id: u64) -> Result<EditState, String> {
        if let Some(edit) = self.memory.remove(&id) {
            return Ok(edit);
        }
        let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
        let settings = settings_value(&row["settings"]);
        let state = self.catalog.preference(&format!("undo:{id}"), json!({})).map_err(err)?;
        let stack = |key: &str| -> Vec<Settings> {
            state.get(key).and_then(Value::as_array).map(|a| a.iter().map(settings_value).collect()).unwrap_or_default()
        };
        let mut edit = EditState::with_stacks(settings, stack("undo"), stack("redo"));
        if let Some(base) = self.read_origin(&row)? {
            edit.set_origin(base.settings);
            edit.pending_exposure = base.pending;
            edit.poll_exposure();
        }
        Ok(edit)
    }

    fn now(&self) -> Instant {
        (self.mono_clock)()
    }

    fn read_origin(&self, row: &Value) -> Result<Option<origin::Start>, String> {
        self.read_origin_with(row, origin::ProbePriority::High)
    }

    fn read_origin_with(&self, row: &Value, priority: origin::ProbePriority) -> Result<Option<origin::Start>, String> {
        let id = row["id"].as_u64().unwrap_or(0);
        if id != 0 && self.stale_linear_raw.contains(&id) {
            let mut sanitized = row.clone();
            if let Some(map) = sanitized.get_mut("info").and_then(Value::as_object_mut) {
                map.shift_remove("linear_raw");
            }
            return origin::read_with(
                &self.catalog,
                &sanitized,
                &self.probe_pool,
                &self.mono_clock,
                self.origin_waker.clone(),
                priority,
            );
        }
        origin::read_with(&self.catalog, row, &self.probe_pool, &self.mono_clock, self.origin_waker.clone(), priority)
    }

    #[cfg(test)]
    pub(crate) fn set_probe_pool(&mut self, pool: Arc<origin::DngProbePool>) {
        self.probe_pool = pool;
    }

    #[cfg(test)]
    pub(crate) fn set_mono_clock(&mut self, clock: origin::MonoClock) {
        self.mono_clock = clock;
    }

    fn enqueue_deferred(
        &mut self,
        id: u64,
        start: origin::Start,
        target: DeferredTarget,
        label: &str,
    ) -> Result<(), String> {
        self.cancel_deferred(id);
        let current = self.open.as_ref().is_some_and(|p| p.id == id);
        let row = self.catalog.photo(id as i64).map_err(err)?;
        let path = row
            .as_ref()
            .and_then(|r| r["path"].as_str())
            .map(PathBuf::from)
            .or_else(|| start.pending.as_ref().map(|p| p.path().to_path_buf()))
            .unwrap_or_default();
        let fingerprint = row.as_ref().and_then(|r| origin::fingerprint_of(&r["info"]));
        let expected_settings = if current {
            self.edit.settings().clone()
        } else if let Some(edit) = self.memory.get(&id) {
            edit.settings().clone()
        } else {
            let row = row.ok_or("photo not found")?;
            settings_value(&row["settings"])
        };
        let token = self.reset_token(id)?;
        let open_mutations = current.then(|| self.edit.mutations());
        let requested_at = self.now();
        let batch_id = self.next_batch_id;
        self.next_batch_id += 1;
        self.reset_batches.insert(
            batch_id,
            ResetBatch {
                label: label.to_owned(),
                changed: BTreeSet::new(),
                waiting: BTreeSet::from([id]),
                finished: 0,
                timed_out: 0,
                not_started: 0,
                missing: 0,
                unreadable: 0,
                cancelled_external: 0,
                errors: Vec::new(),
            },
        );
        self.deferred_resets.insert(
            id,
            DeferredReset {
                start,
                target,
                path,
                fingerprint,
                expected_settings,
                token,
                open_mutations,
                requested_at,
                batch_id,
                label: label.to_owned(),
                sync: crate::state::SyncScope::Deferred(None),
            },
        );
        Ok(())
    }

    fn prune_deferred_sync(&mut self) {
        let current = self.current_id();
        if current == 0 {
            return;
        }
        if let Some(req) = self.deferred_resets.get_mut(&current) {
            if let crate::state::SyncScope::Deferred(Some(sync)) = &mut req.sync {
                sync.targets.retain(|id| self.selection.contains(id));
            }
        }
    }

    pub(super) fn cancel_deferred(&mut self, id: u64) {
        if let Some(request) = self.deferred_resets.remove(&id) {
            self.finish_batch_entry(request.batch_id, id, BatchOutcome::Cancelled);
        }
    }

    pub(super) fn cancel_deferred_external(&mut self, id: u64) {
        if let Some(request) = self.deferred_resets.remove(&id) {
            self.finish_batch_entry(request.batch_id, id, BatchOutcome::CancelledExternal);
        }
    }

    pub(super) fn cancel_deferred_external_for_path(&mut self, path: &Path) {
        let key = Platform::native().path_key(&path.to_string_lossy());
        let ids: Vec<u64> = self
            .deferred_resets
            .iter()
            .filter_map(|(&id, req)| (Platform::native().path_key(&req.path.to_string_lossy()) == key).then_some(id))
            .collect();
        for id in ids {
            self.cancel_deferred_external(id);
        }
    }

    fn set_linear_raw_impl(&mut self, id: u64, expected_path: Option<&Path>, linear: bool) {
        if expected_path.is_some_and(|p| !origin::is_dng_path(p)) {
            return;
        }
        let target_key = expected_path
            .or_else(|| self.open.as_ref().filter(|o| o.id == id).map(|o| o.path.as_path()))
            .or_else(|| self.listing.photos.iter().find(|p| p.id == id).map(|p| p.path.as_path()))
            .map(|p| Platform::native().path_key(&p.to_string_lossy()));
        let same_path = |path: &Path| {
            origin::is_dng_path(path)
                && match &target_key {
                    Some(key) => Platform::native().path_key(&path.to_string_lossy()) == *key,
                    None => expected_path.is_none_or(|exp| exp == path),
                }
        };
        if self.open.as_ref().is_some_and(|o| (o.id == id || target_key.is_some()) && same_path(&o.path)) {
            self.edit.resolve_linear_raw(linear);
        }
        for photo in &self.listing.photos {
            if (photo.id == id || target_key.is_some()) && same_path(&photo.path) {
                if let Some(edit) = self.memory.get_mut(&photo.id) {
                    edit.resolve_linear_raw(linear);
                }
            }
        }
        for (&req_id, request) in &self.deferred_resets {
            if (req_id == id || target_key.is_some()) && same_path(&request.path) {
                if let Some(pending) = &request.start.pending {
                    pending.resolve_known(linear);
                }
            }
        }
    }

    fn store_metadata_impl(&mut self, id: u64, expected_path: Option<&Path>, metadata: &Value) -> Result<(), String> {
        let Some(row) = self.catalog.photo(id as i64).map_err(err)? else {
            return Ok(());
        };
        let row_path = PathBuf::from(row["path"].as_str().unwrap_or_default());
        if expected_path.is_some_and(|p| p != row_path.as_path()) {
            return Ok(());
        }
        let is_dng = origin::is_dng_path(&row_path);
        let is_raw = crate::commands::raw::is_raw_path(&row_path);
        let mut merged = match metadata {
            Value::Object(map) => map.clone(),
            _ => Map::new(),
        };
        if !is_dng {
            merged.shift_remove("linear_raw");
        }
        let existing = row["info"].as_object();
        let same_file = existing.is_some_and(|old| origin::same_file_metadata(old, &merged));
        if let Some(old) = existing {
            if !merged.contains_key("raw_default_applied") {
                if let Some(value) = old.get("raw_default_applied") {
                    merged.insert("raw_default_applied".into(), value.clone());
                }
            }
            if same_file && is_dng && !self.stale_linear_raw.contains(&id) && !merged.contains_key("linear_raw") {
                if let Some(value) = old.get("linear_raw") {
                    merged.insert("linear_raw".into(), value.clone());
                }
            }
        }
        if !same_file {
            origin::forget_dng_path(&row_path);
            self.cancel_deferred_external_for_path(&row_path);
            self.cancel_deferred_external(id);
        }
        if is_dng {
            if let Some(linear) = merged.get("linear_raw").and_then(Value::as_bool) {
                origin::remember_dng_linear(&row_path, origin::fingerprint_of_map(&merged), linear);
            }
        }
        if !self.read_only {
            let merged_val = Value::Object(merged.clone());
            let mut fields = Map::new();
            fields
                .insert("metadata".into(), Value::String(grainy_catalog::json::dumps(&merged_val, true, false, false)));
            self.catalog.update(id as i64, &fields).map_err(err)?;
            self.stale_linear_raw.remove(&id);
        }
        if self.open.as_ref().is_some_and(|o| o.id == id && o.path == row_path) {
            if !self.read_only {
                if let Ok(Some(updated)) = self.catalog.photo(id as i64) {
                    match self.read_origin(&updated) {
                        Ok(Some(base)) => {
                            let same_origin = self
                                .edit
                                .raw_origin()
                                .is_some_and(|cur| crate::state::settings_eq(cur, &base.settings));
                            let same_pending = self.edit.pending_exposure.is_some() == base.pending.is_some();
                            if !same_file || !same_origin || !same_pending {
                                self.edit.set_origin(base.settings);
                                self.edit.pending_exposure = base.pending;
                                self.edit.poll_exposure();
                            }
                        }
                        Ok(None) => self.edit.clear_origin(),
                        Err(_) => {}
                    }
                }
            } else if !is_raw {
                self.edit.clear_origin();
            } else if is_dng {
                if let Some(linear) = merged.get("linear_raw").and_then(Value::as_bool) {
                    self.edit.resolve_linear_raw(linear);
                }
            }
        }
        if let Some(mem) = self.memory.get_mut(&id) {
            if !is_raw {
                mem.clear_origin();
            } else if is_dng {
                if let Some(linear) = merged.get("linear_raw").and_then(Value::as_bool) {
                    mem.resolve_linear_raw(linear);
                }
            }
        }
        Ok(())
    }

    pub(super) fn cancel_all_deferred_external(&mut self) {
        let ids: Vec<u64> = self.deferred_resets.keys().copied().collect();
        for id in ids {
            self.cancel_deferred_external(id);
        }
        self.reset_batches.clear();
        self.probe_pool.prune();
    }

    fn deferred_timeout_state(&self, req: &DeferredReset, now: Instant) -> TimeoutState {
        let Some(probe) = req.start.pending.as_ref() else {
            return TimeoutState::PendingUntil(now);
        };
        if let Some(finished_at) = probe.finished_at() {
            if let Some((started_at, last_finish_before)) = probe.started_info() {
                let start_limit =
                    last_finish_before.map_or(req.requested_at, |t| t.max(req.requested_at)) + origin::RESET_TIMEOUT;
                if started_at > start_limit {
                    return TimeoutState::NeverStartedStalled;
                }
                if finished_at > started_at + origin::RESET_TIMEOUT {
                    return TimeoutState::ReadTimedOut;
                }
            } else {
                let last_finish = self.probe_pool.last_finish();
                let limit = last_finish.map_or(req.requested_at, |t| t.max(req.requested_at)) + origin::RESET_TIMEOUT;
                if finished_at > limit {
                    return TimeoutState::ReadTimedOut;
                }
            }
            return TimeoutState::PendingUntil(finished_at);
        }
        if let Some((started_at, last_finish_before)) = probe.started_info() {
            let start_limit =
                last_finish_before.map_or(req.requested_at, |t| t.max(req.requested_at)) + origin::RESET_TIMEOUT;
            if started_at > start_limit {
                return TimeoutState::NeverStartedStalled;
            }
            let limit = started_at + origin::RESET_TIMEOUT;
            if now >= limit {
                TimeoutState::ReadTimedOut
            } else {
                TimeoutState::PendingUntil(limit)
            }
        } else {
            let last_finish = self.probe_pool.last_finish();
            let idle_since = last_finish.map_or(req.requested_at, |t| t.max(req.requested_at));
            let limit = idle_since + origin::RESET_TIMEOUT;
            if now >= limit {
                if probe.is_legacy_slot() {
                    TimeoutState::ReadTimedOut
                } else {
                    TimeoutState::NeverStartedStalled
                }
            } else {
                TimeoutState::PendingUntil(limit)
            }
        }
    }

    fn finish_batch_entry(&mut self, batch_id: u64, id: u64, outcome: BatchOutcome) {
        let Some(batch) = self.reset_batches.get_mut(&batch_id) else { return };
        batch.waiting.remove(&id);
        match outcome {
            BatchOutcome::Changed => {
                batch.changed.insert(id);
                batch.finished += 1;
            }
            BatchOutcome::Unchanged => {
                batch.finished += 1;
            }
            BatchOutcome::TimedOut => {
                batch.timed_out += 1;
            }
            BatchOutcome::NotStarted => {
                batch.not_started += 1;
            }
            BatchOutcome::Missing => {
                batch.missing += 1;
            }
            BatchOutcome::Unreadable => {
                batch.unreadable += 1;
            }
            BatchOutcome::Deleted | BatchOutcome::Cancelled => {}
            BatchOutcome::CancelledExternal => {
                batch.cancelled_external += 1;
            }
            BatchOutcome::Error(message) => {
                batch.errors.push(message);
            }
        }
        if batch.waiting.is_empty() {
            let Some(batch) = self.reset_batches.remove(&batch_id) else { return };
            if !batch.changed.is_empty()
                || batch.finished > 0
                || batch.timed_out > 0
                || batch.not_started > 0
                || batch.missing > 0
                || batch.unreadable > 0
                || batch.cancelled_external > 0
                || !batch.errors.is_empty()
            {
                self.completed_reset_reports.push_back(ResetBatchReport {
                    label: batch.label,
                    changed: batch.changed.into_iter().collect(),
                    finished: batch.finished,
                    timed_out: batch.timed_out,
                    not_started: batch.not_started,
                    missing: batch.missing,
                    unreadable: batch.unreadable,
                    cancelled_external: batch.cancelled_external,
                    errors: batch.errors,
                });
            }
        }
    }

    fn is_deferred_cancelled(&self, id: u64, request: &DeferredReset) -> bool {
        if self.current_id() == id {
            if self.edit.dirty() || self.edit.has_journal() {
                return true;
            }
            if request.open_mutations.is_some_and(|m| m != self.edit.mutations()) {
                return true;
            }
            if !crate::state::settings_eq(self.edit.settings(), &request.expected_settings) {
                return true;
            }
        }
        false
    }

    fn reset_token(&self, id: u64) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension;
        self.catalog
            .connection()
            .query_row("SELECT token FROM preview_state WHERE photo_id=?", [id as i64], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    fn compute_deferred_target(own: &Settings, base: Settings, target: &DeferredTarget) -> Option<Settings> {
        match target {
            DeferredTarget::Whole => {
                let next = crate::state::full_reset_settings(base);
                (!crate::state::settings_eq(own, &next)).then_some(next)
            }
            DeferredTarget::Partial { keys, panels } => {
                let base_full = crate::state::full_reset_settings(base);
                let next = super::apply_reset_keys(own, &base_full, keys, panels);
                (!crate::state::settings_eq(own, &next)).then_some(next)
            }
            DeferredTarget::Slider { slider, allowed } => {
                let mut edit = EditState::new(own.clone());
                edit.set_origin(base);
                slider.apply_allowed(&mut edit, allowed.as_ref());
                edit.dirty().then(|| edit.settings().clone())
            }
        }
    }

    fn poll_resets(&mut self, budget: Option<Duration>) {
        self.edit.poll_exposure();
        if self.deferred_resets.is_empty() || budget.is_some_and(|limit| limit.is_zero()) {
            return;
        }
        let now = self.now();
        let mut ready: Vec<u64> = self
            .deferred_resets
            .iter()
            .filter_map(|(&id, req)| {
                let cancelled = self.is_deferred_cancelled(id, req);
                let expired = !matches!(self.deferred_timeout_state(req, now), TimeoutState::PendingUntil(_));
                let done = req.start.pending.as_ref().is_none_or(|p| !p.is_pending());
                (cancelled || expired || done).then_some(id)
            })
            .collect();
        if ready.is_empty() {
            return;
        }
        ready.sort_unstable();

        const WRITE_CHUNK: usize = 25;
        let frame_start = Instant::now();
        let mut processed_any = false;
        let mut library_error: Option<String> = None;
        let mut idx = 0;

        enum OpenApply {
            Changed,
            Unchanged,
            Deleted,
            Cancelled,
            CancelledExternal,
        }

        while idx < ready.len() {
            if library_error.is_none() && processed_any && budget.is_some_and(|limit| frame_start.elapsed() >= limit) {
                break;
            }
            // Group up to WRITE_CHUNK consecutive ready non-open writable Known items into one SQLite transaction,
            // preserving one complete history row + `undo:{id}` stack per photo.
            let mut tx_batch: Vec<(u64, DeferredReset, f64)> = Vec::new();
            while idx < ready.len() && tx_batch.len() < WRITE_CHUNK {
                if library_error.is_none()
                    && processed_any
                    && tx_batch.is_empty()
                    && budget.is_some_and(|limit| frame_start.elapsed() >= limit)
                {
                    break;
                }
                let id = ready[idx];
                idx += 1;
                processed_any = true;
                let Some(request) = self.deferred_resets.remove(&id) else { continue };
                let batch_id = request.batch_id;
                if self.is_deferred_cancelled(id, &request) {
                    self.finish_batch_entry(batch_id, id, BatchOutcome::Cancelled);
                    continue;
                }
                let Some(probe) = request.start.pending.as_ref() else {
                    self.finish_batch_entry(batch_id, id, BatchOutcome::Cancelled);
                    continue;
                };
                match self.deferred_timeout_state(&request, now) {
                    TimeoutState::ReadTimedOut => {
                        self.finish_batch_entry(batch_id, id, BatchOutcome::TimedOut);
                        continue;
                    }
                    TimeoutState::NeverStartedStalled => {
                        self.finish_batch_entry(batch_id, id, BatchOutcome::NotStarted);
                        continue;
                    }
                    TimeoutState::PendingUntil(_) => {}
                }
                let state = probe.state();
                if state == origin::DngKind::Pending {
                    // Shouldn't happen if not expired, keep waiting safely.
                    self.deferred_resets.insert(id, request);
                    continue;
                }
                let Some(ev) = probe.exposure() else {
                    let outcome = match state {
                        origin::DngKind::Missing => BatchOutcome::Missing,
                        _ => BatchOutcome::Unreadable,
                    };
                    self.finish_batch_entry(batch_id, id, outcome);
                    continue;
                };
                if !self.read_only {
                    if let Some(ref error) = library_error {
                        // A library-level error already occurred in this call: stop SQLite attempts and
                        // leave remaining finished photos unchanged.
                        self.finish_batch_entry(batch_id, id, BatchOutcome::Error(error.clone()));
                        continue;
                    }
                    if self.current_id() != id {
                        tx_batch.push((id, request, ev));
                        continue;
                    }
                    // Writable open photo: compute on a clone and commit atomically inside `immediate`
                    // so a library write-lock error leaves `self.edit` unchanged and avoids retrying.
                    let observed_fp = probe.observed_fingerprint();
                    let mut base = request.start.settings;
                    base.set("exposure", ev);
                    let mut next_edit = self.edit.clone();
                    let changed = match request.target {
                        DeferredTarget::Whole => {
                            next_edit.set_origin(base.clone());
                            next_edit.pending_exposure = None;
                            next_edit.reset_to(base, &request.label)
                        }
                        DeferredTarget::Partial { keys, panels } => {
                            let base_full = crate::state::full_reset_settings(base.clone());
                            next_edit.set_origin(base);
                            next_edit.pending_exposure = None;
                            let next = super::apply_reset_keys(next_edit.settings(), &base_full, &keys, &panels);
                            if !crate::state::settings_eq(next_edit.settings(), &next) {
                                next_edit.replace(next, &request.label);
                                true
                            } else {
                                false
                            }
                        }
                        DeferredTarget::Slider { slider, allowed } => {
                            next_edit.set_origin(base);
                            next_edit.pending_exposure = None;
                            slider.apply_allowed(&mut next_edit, allowed.as_ref());
                            if next_edit.commit(&request.label) {
                                next_edit.mark_last_commit_slider(slider);
                                true
                            } else {
                                false
                            }
                        }
                    };
                    let verify_and_write = || -> grainy_catalog::Result<OpenApply> {
                        let Some(row) = self.catalog.photo(id as i64)? else {
                            return Ok(OpenApply::Deleted);
                        };
                        let row_path = Path::new(row["path"].as_str().unwrap_or_default());
                        let row_fp = origin::fingerprint_of(&row["info"]);
                        if row_path != request.path || row_fp != request.fingerprint {
                            return Ok(OpenApply::CancelledExternal);
                        }
                        if let (Some(expected_fp), Some(observed_fp)) =
                            (origin::fingerprint_for_path(&row["info"], row_path), observed_fp)
                        {
                            if observed_fp != expected_fp {
                                return Ok(OpenApply::CancelledExternal);
                            }
                        }
                        let token: Option<String> = {
                            use rusqlite::OptionalExtension;
                            self.catalog
                                .connection()
                                .query_row("SELECT token FROM preview_state WHERE photo_id=?", [id as i64], |r| {
                                    r.get(0)
                                })
                                .optional()?
                        };
                        if token != request.token {
                            return Ok(OpenApply::Cancelled);
                        }
                        if !changed || !next_edit.has_journal() {
                            return Ok(OpenApply::Unchanged);
                        }
                        for change in next_edit.journal() {
                            match change {
                                Change::Committed { label, settings } => {
                                    self.catalog.edit(id as i64, settings, label)?
                                }
                                Change::Restored { settings } => self.catalog.set_settings(id as i64, settings)?,
                            }
                        }
                        self.save_undo_for(id, &next_edit)?;
                        Ok(OpenApply::Changed)
                    };
                    let applied = if changed && next_edit.has_journal() {
                        self.catalog.immediate(verify_and_write)
                    } else {
                        verify_and_write()
                    };
                    match applied {
                        Ok(OpenApply::Changed) => {
                            next_edit.take_journal();
                            next_edit.mark_last_commit_sync(request.sync);
                            self.commits.extend(next_edit.take_commits().into_iter().map(|c| (id, c)));
                            self.edit = next_edit;
                            self.refresh_history();
                            self.bump(id);
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Changed);
                            if budget.is_some() {
                                break;
                            }
                        }
                        Ok(OpenApply::Unchanged) => {
                            self.edit = next_edit;
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Unchanged);
                        }
                        Ok(OpenApply::Deleted) => {
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Deleted);
                        }
                        Ok(OpenApply::Cancelled) => {
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Cancelled);
                        }
                        Ok(OpenApply::CancelledExternal) => {
                            self.finish_batch_entry(batch_id, id, BatchOutcome::CancelledExternal);
                        }
                        Err(error) => {
                            let message = err(error);
                            library_error = Some(message.clone());
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Error(message));
                        }
                    }
                    continue;
                }
                // Read-only library: in-memory only.
                if self.current_id() != id {
                    if let Some(mem) = self.memory.get(&id) {
                        if !crate::state::settings_eq(mem.settings(), &request.expected_settings) {
                            self.finish_batch_entry(batch_id, id, BatchOutcome::Cancelled);
                            continue;
                        }
                    }
                }
                let mut base = request.start.settings;
                base.set("exposure", ev);
                let applied: Result<bool, String> = (|| match request.target {
                    DeferredTarget::Whole => {
                        if self.current_id() == id {
                            self.edit.set_origin(base.clone());
                            self.edit.pending_exposure = None;
                            Ok(self.edit.reset_to(base, &request.label))
                        } else {
                            self.edit_photo(id, &crate::state::full_reset_settings(base), &request.label)
                        }
                    }
                    DeferredTarget::Partial { keys, panels } => {
                        let base_full = crate::state::full_reset_settings(base.clone());
                        if self.current_id() == id {
                            self.edit.set_origin(base);
                            self.edit.pending_exposure = None;
                            let next = super::apply_reset_keys(self.edit.settings(), &base_full, &keys, &panels);
                            if !crate::state::settings_eq(self.edit.settings(), &next) {
                                self.edit.replace(next, &request.label);
                                Ok(true)
                            } else {
                                Ok(false)
                            }
                        } else {
                            let own = self.stored_settings(id)?;
                            let next = super::apply_reset_keys(&own, &base_full, &keys, &panels);
                            if !crate::state::settings_eq(&own, &next) {
                                self.edit_photo(id, &next, &request.label)
                            } else {
                                Ok(false)
                            }
                        }
                    }
                    DeferredTarget::Slider { slider, allowed } => {
                        if self.current_id() == id {
                            self.edit.set_origin(base);
                            self.edit.pending_exposure = None;
                            slider.apply_allowed(&mut self.edit, allowed.as_ref());
                            if self.edit.commit(&request.label) {
                                self.edit.mark_last_commit_slider(slider);
                                Ok(true)
                            } else {
                                Ok(false)
                            }
                        } else {
                            let mut edit = EditState::new(self.stored_settings(id)?);
                            edit.set_origin(base);
                            slider.apply_allowed(&mut edit, allowed.as_ref());
                            if edit.dirty() {
                                self.edit_photo(id, edit.settings(), &request.label)
                            } else {
                                Ok(false)
                            }
                        }
                    }
                })();
                let outcome = match applied {
                    Ok(true) => {
                        if self.current_id() == id {
                            self.edit.mark_last_commit_sync(request.sync);
                        }
                        BatchOutcome::Changed
                    }
                    Ok(false) => BatchOutcome::Unchanged,
                    Err(error) if error == "photo not found" => BatchOutcome::Deleted,
                    Err(error) => BatchOutcome::Error(error),
                };
                self.finish_batch_entry(batch_id, id, outcome);
            }

            if tx_batch.is_empty() {
                continue;
            }
            if let Some(ref error) = library_error {
                for (id, request, _) in tx_batch {
                    self.finish_batch_entry(request.batch_id, id, BatchOutcome::Error(error.clone()));
                }
                continue;
            }
            // Write the chunk of non-open photos inside ONE immediate SQLite transaction while keeping each photo
            // as its own complete undo step (history row + `undo:{id}`).
            let mut outcomes: Vec<(u64, u64, BatchOutcome)> = Vec::with_capacity(tx_batch.len());
            let tx_res = self.catalog.immediate(|| {
                for &(id, ref request, ev) in &tx_batch {
                    let Some(row) = self.catalog.photo(id as i64)? else {
                        outcomes.push((request.batch_id, id, BatchOutcome::Deleted));
                        continue;
                    };
                    let row_path = Path::new(row["path"].as_str().unwrap_or_default());
                    let row_fp = origin::fingerprint_of(&row["info"]);
                    if row_path != request.path || row_fp != request.fingerprint {
                        outcomes.push((request.batch_id, id, BatchOutcome::CancelledExternal));
                        continue;
                    }
                    if let (Some(expected_fp), Some(observed_fp)) = (
                        origin::fingerprint_for_path(&row["info"], row_path),
                        request.start.pending.as_ref().and_then(origin::DngExposure::observed_fingerprint),
                    ) {
                        if observed_fp != expected_fp {
                            outcomes.push((request.batch_id, id, BatchOutcome::CancelledExternal));
                            continue;
                        }
                    }
                    let token: Option<String> = {
                        use rusqlite::OptionalExtension;
                        self.catalog
                            .connection()
                            .query_row("SELECT token FROM preview_state WHERE photo_id=?", [id as i64], |r| r.get(0))
                            .optional()?
                    };
                    if token != request.token {
                        outcomes.push((request.batch_id, id, BatchOutcome::Cancelled));
                        continue;
                    }
                    let own = settings_value(&row["settings"]);
                    if !crate::state::settings_eq(&own, &request.expected_settings) {
                        outcomes.push((request.batch_id, id, BatchOutcome::Cancelled));
                        continue;
                    }
                    let mut base = request.start.settings.clone();
                    base.set("exposure", ev);
                    let Some(next) = Self::compute_deferred_target(&own, base, &request.target) else {
                        outcomes.push((request.batch_id, id, BatchOutcome::Unchanged));
                        continue;
                    };
                    let previous = row["settings"].clone();
                    let new = stored(&next);
                    if grainy_catalog::json::equivalent(&previous, &new) {
                        outcomes.push((request.batch_id, id, BatchOutcome::Unchanged));
                        continue;
                    }
                    let mut state = self.catalog.preference(&format!("undo:{id}"), json!({"undo": [], "redo": []}))?;
                    let mut undo = state.get("undo").and_then(Value::as_array).cloned().unwrap_or_default();
                    undo.push(previous);
                    let skip = undo.len().saturating_sub(crate::state::UNDO_LIMIT);
                    state["undo"] = Value::Array(undo.split_off(skip));
                    state["redo"] = json!([]);
                    self.catalog.edit(id as i64, &next, &request.label)?;
                    self.catalog.save_preference(&format!("undo:{id}"), &state)?;
                    outcomes.push((request.batch_id, id, BatchOutcome::Changed));
                }
                Ok(())
            });
            match tx_res {
                Ok(()) => {
                    for (batch_id, id, outcome) in outcomes {
                        if matches!(outcome, BatchOutcome::Changed) {
                            self.bump(id);
                        }
                        self.finish_batch_entry(batch_id, id, outcome);
                    }
                }
                Err(error) => {
                    let message = err(error);
                    library_error = Some(message.clone());
                    for (id, request, _) in tx_batch {
                        self.finish_batch_entry(request.batch_id, id, BatchOutcome::Error(message.clone()));
                    }
                }
            }
        }
    }

    fn history_for(&self, id: u64) -> Vec<HistoryEntry> {
        match self.catalog.develop_history(id as i64) {
            Ok(rows) => rows
                .into_iter()
                .map(|row| {
                    let label = row["label"].as_str().unwrap_or("");
                    let shown =
                        if label.starts_with(HISTORY_PREFIX) { label.to_owned() } else { format!("{label} 이전") };
                    HistoryEntry {
                        label: shown,
                        created: row["created"].as_str().unwrap_or("").to_owned(),
                        settings: Some(settings_value(&row["settings"])),
                    }
                })
                .collect(),
            Err(error) => {
                log::warn!("cannot read the history: {error}");
                Vec::new()
            }
        }
    }

    fn refresh_history(&mut self) {
        self.history = self.open.as_ref().map(|p| self.history_for(p.id)).unwrap_or_default();
    }

    fn bump(&mut self, id: u64) {
        *self.versions.entry(id).or_insert(0) += 1;
    }

    /// Port of `save_undo`.
    fn save_undo(&self, id: u64) -> grainy_catalog::Result<()> {
        self.save_undo_for(id, &self.edit)
    }

    fn save_undo_for(&self, id: u64, edit: &EditState) -> grainy_catalog::Result<()> {
        let (undo, redo) = edit.stored_stacks();
        let value = json!({
            "undo": undo.iter().map(stored).collect::<Vec<_>>(),
            "redo": redo.iter().map(stored).collect::<Vec<_>>(),
        });
        self.catalog.save_preference(&format!("undo:{id}"), &value)
    }

    /// Port of `manager.edit_photo` for a photo that is not open: one stored step with its own undo stack.
    fn edit_photo(&mut self, id: u64, settings: &Settings, label: &str) -> Result<bool, String> {
        if self.read_only {
            let mut edit = match self.memory.remove(&id) {
                Some(edit) => edit,
                None => self.load(id)?,
            };
            let changed = !crate::state::settings_eq(edit.settings(), settings);
            edit.replace(settings.clone(), label);
            edit.take_journal();
            self.memory.insert(id, edit);
            self.cancel_deferred(id);
            self.bump(id);
            return Ok(changed);
        }
        let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
        let previous = row["settings"].clone();
        let new = stored(settings);
        if grainy_catalog::json::equivalent(&previous, &new) {
            return Ok(false);
        }
        let mut state = self.catalog.preference(&format!("undo:{id}"), json!({"undo": [], "redo": []})).map_err(err)?;
        let mut undo = state.get("undo").and_then(Value::as_array).cloned().unwrap_or_default();
        undo.push(previous);
        let skip = undo.len().saturating_sub(crate::state::UNDO_LIMIT);
        state["undo"] = Value::Array(undo.split_off(skip));
        state["redo"] = json!([]);
        self.catalog
            .immediate(|| {
                self.catalog.edit(id as i64, settings, label)?;
                self.catalog.save_preference(&format!("undo:{id}"), &state)
            })
            .map_err(err)?;
        self.cancel_deferred(id);
        self.bump(id);
        Ok(true)
    }

    fn selected_ids(&self) -> Vec<u64> {
        self.selected_indices().iter().map(|i| self.listing.photos[*i].id).collect()
    }

    /// The stored settings of a photo that is not open (memory first in a read-only library).
    fn stored_settings(&self, id: u64) -> Result<Settings, String> {
        if let Some(edit) = self.memory.get(&id) {
            return Ok(edit.settings().clone());
        }
        let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
        Ok(settings_value(&row["settings"]))
    }

    /// Port of `manager.virtual_copy`: a virtual copy of each selected photo.
    pub fn virtual_copies(&mut self) -> Result<usize, String> {
        if self.read_only {
            return Err("read-only".into());
        }
        self.edit.commit("보정 변경");
        Document::flush(self)?;
        let ids = self.selected_ids();
        for id in &ids {
            self.catalog.virtual_copy(*id as i64).map_err(err)?;
        }
        self.request_refresh(false);
        Ok(ids.len())
    }
}

impl Document for CatalogDocument {
    fn kind(&self) -> Kind {
        Kind::Catalog { folder: self.folder.clone(), read_only: self.read_only }
    }

    fn photos(&self) -> &[PhotoEntry] {
        &self.listing.photos
    }

    fn total(&self) -> usize {
        self.listing.total
    }

    fn current_index(&self) -> Option<usize> {
        let id = self.open.as_ref()?.id;
        self.listing.photos.iter().position(|p| p.id == id)
    }

    fn current(&self) -> Option<&PhotoEntry> {
        self.open.as_ref()
    }

    fn select(&mut self, index: usize) -> bool {
        let Some(entry) = self.listing.photos.get(index).cloned() else { return false };
        if self.open.as_ref().is_some_and(|o| o.id == entry.id) {
            self.selection = BTreeSet::from([entry.id]);
            self.selection_anchor = Some(entry.id);
            self.prune_deferred_sync();
            return false;
        }
        let leaving = self.current_id();
        if !self.leave_current() {
            return false;
        }
        if leaving != 0 {
            if let Some(req) = self.deferred_resets.get_mut(&leaving) {
                req.sync = crate::state::SyncScope::Deferred(None);
            }
        }
        self.selection = BTreeSet::from([entry.id]);
        self.selection_anchor = Some(entry.id);
        match self.load(entry.id) {
            Ok(edit) => {
                if let Some(req) = self.deferred_resets.get_mut(&entry.id) {
                    req.open_mutations = Some(edit.mutations());
                }
                self.edit = edit;
                self.open = Some(entry);
                self.refresh_history();
                true
            }
            Err(message) => {
                log::warn!("cannot open photo {}: {message}", entry.id);
                self.open = None;
                self.edit = EditState::default();
                self.history.clear();
                true
            }
        }
    }

    fn toggle_selected(&mut self, index: usize) {
        let Some(photo) = self.listing.photos.get(index) else { return };
        let id = photo.id;
        let current_id = self.current_id();
        if current_id != 0 {
            self.selection.insert(current_id);
        }
        if id == current_id {
            self.selection_anchor = Some(id);
            return;
        }
        if !self.selection.remove(&id) {
            self.selection.insert(id);
        }
        self.selection_anchor = Some(id);
        self.prune_deferred_sync();
    }

    fn select_range(&mut self, index: usize, additive: bool) {
        if index >= self.listing.photos.len() {
            return;
        }
        let anchor = self
            .selection_anchor
            .and_then(|id| self.listing.photos.iter().position(|p| p.id == id))
            .or_else(|| self.current_index())
            .unwrap_or(index);
        if self.selection_anchor.is_none() {
            self.selection_anchor = self.listing.photos.get(anchor).map(|p| p.id);
        }
        if !additive {
            self.selection.clear();
            let current_id = self.current_id();
            if current_id != 0 {
                self.selection.insert(current_id);
            }
        }
        let (lo, hi) = (anchor.min(index), anchor.max(index));
        for photo in &self.listing.photos[lo..=hi] {
            self.selection.insert(photo.id);
        }
        self.prune_deferred_sync();
    }

    fn select_all(&mut self) {
        self.selection = self.listing.photos.iter().map(|p| p.id).collect();
        self.prune_deferred_sync();
    }

    fn deselect_others(&mut self) {
        let current_id = self.current_id();
        self.selection = if current_id != 0 { BTreeSet::from([current_id]) } else { BTreeSet::new() };
        self.selection_anchor = (current_id != 0).then_some(current_id);
        self.prune_deferred_sync();
    }

    fn is_selected(&self, id: u64) -> bool {
        self.selection.contains(&id)
    }

    fn multiple_selected(&self) -> bool {
        self.selection.len() > 1
    }

    fn selected_indices(&self) -> Vec<usize> {
        if self.selection.len() <= 1 {
            return self
                .selection
                .first()
                .and_then(|id| self.index_of(*id))
                .or_else(|| self.current_index())
                .into_iter()
                .collect();
        }
        let out: Vec<usize> = self
            .listing
            .photos
            .iter()
            .enumerate()
            .filter(|(_, p)| self.selection.contains(&p.id))
            .map(|(i, _)| i)
            .collect();
        if out.is_empty() {
            return self.current_index().into_iter().collect();
        }
        out
    }

    fn edit(&self) -> &EditState {
        &self.edit
    }

    fn edit_mut(&mut self) -> &mut EditState {
        &mut self.edit
    }

    fn settings_of(&self, index: usize) -> Settings {
        let Some(photo) = self.listing.photos.get(index) else { return normalized(&Map::new()) };
        if self.open.as_ref().is_some_and(|o| o.id == photo.id) {
            return self.edit.settings().clone();
        }
        self.stored_settings(photo.id).unwrap_or_else(|_| normalized(&Map::new()))
    }

    fn version_of(&self, index: usize) -> u64 {
        let Some(photo) = self.listing.photos.get(index) else { return 0 };
        let stored = self.versions.get(&photo.id).copied().unwrap_or(0);
        if self.open.as_ref().is_some_and(|o| o.id == photo.id) && self.read_only {
            // In-memory edits: the live state's version.
            return stored.wrapping_mul(1 << 20).wrapping_add(self.edit.version());
        }
        stored
    }

    fn thumb_cache(&self, index: usize) -> Option<ThumbCache> {
        let photo = self.listing.photos.get(index)?;
        // A read-only photo edited in memory is rendered from its live settings, not the stored ones.
        if self.read_only
            && (self.memory.contains_key(&photo.id)
                || self.open.as_ref().is_some_and(|o| o.id == photo.id && self.edit.depth() != (0, 0)))
        {
            return None;
        }
        Some(ThumbCache {
            snapshot: self.snapshot.as_ref().map(|s| s.path().to_owned()),
            directory: self.folder.clone(),
            id: photo.id as i64,
            writable: !self.read_only,
        })
    }

    fn set_original(&mut self, id: u64, size: (u32, u32)) {
        if let Some(open) = self.open.as_mut().filter(|o| o.id == id) {
            open.original = Some(size);
        }
        if let Some(photo) = self.listing.photos.iter_mut().find(|p| p.id == id) {
            photo.original = Some(size);
        }
    }

    fn pending_origin(&self) -> bool {
        self.edit.pending_exposure.as_ref().is_some_and(origin::DngExposure::is_pending)
            || !self.deferred_resets.is_empty()
    }

    fn set_origin_waker(&mut self, waker: crate::render::Waker) {
        self.origin_waker = Some(waker.clone());
        if let Some(pending) = &mut self.edit.pending_exposure {
            pending.add_waker(waker.clone());
        }
        for req in self.deferred_resets.values_mut() {
            if let Some(pending) = &mut req.start.pending {
                pending.add_waker(waker.clone());
            }
        }
    }

    fn origin_ready_to_poll(&self) -> bool {
        if !self.completed_reset_reports.is_empty() || self.notice.is_some() {
            return true;
        }
        if self.edit.pending_exposure.as_ref().is_some_and(origin::DngExposure::needs_poll) {
            return true;
        }
        if self.deferred_resets.is_empty() {
            return false;
        }
        let now = self.now();
        self.deferred_resets.iter().any(|(&id, req)| {
            self.is_deferred_cancelled(id, req)
                || !matches!(self.deferred_timeout_state(req, now), TimeoutState::PendingUntil(_))
                || req.start.pending.as_ref().is_none_or(|p| !p.is_pending())
        })
    }

    fn next_reset_deadline(&self) -> Option<Duration> {
        if self.deferred_resets.is_empty() {
            return None;
        }
        let now = self.now();
        self.deferred_resets
            .values()
            .map(|req| match self.deferred_timeout_state(req, now) {
                TimeoutState::PendingUntil(limit) => limit.saturating_duration_since(now),
                TimeoutState::ReadTimedOut | TimeoutState::NeverStartedStalled => Duration::ZERO,
            })
            .min()
    }

    fn track_reset_batch(&mut self, label: &str, changed: &[u64], waiting: &[u64], errors: &[String]) {
        if waiting.is_empty() {
            return;
        }
        let batch_id = self.next_batch_id;
        self.next_batch_id += 1;
        let mut waiting_set = BTreeSet::new();
        for &id in waiting {
            if let Some(req) = self.deferred_resets.get_mut(&id) {
                let old_batch = req.batch_id;
                req.batch_id = batch_id;
                if let Some(old) = self.reset_batches.get_mut(&old_batch) {
                    old.waiting.remove(&id);
                    if old.waiting.is_empty() {
                        self.reset_batches.remove(&old_batch);
                    }
                }
                waiting_set.insert(id);
            }
        }
        if waiting_set.is_empty() {
            return;
        }
        self.reset_batches.insert(
            batch_id,
            ResetBatch {
                label: label.to_owned(),
                changed: changed.iter().copied().collect(),
                waiting: waiting_set,
                finished: 0,
                timed_out: 0,
                not_started: 0,
                missing: 0,
                unreadable: 0,
                cancelled_external: 0,
                errors: errors.to_vec(),
            },
        );
    }

    fn take_reset_report(&mut self) -> Option<ResetBatchReport> {
        self.completed_reset_reports.pop_front()
    }

    fn set_linear_raw(&mut self, id: u64, linear: bool) {
        self.set_linear_raw_impl(id, None, linear);
    }

    fn set_linear_raw_for_path(&mut self, id: u64, expected_path: &Path, linear: bool) {
        self.set_linear_raw_impl(id, Some(expected_path), linear);
    }

    fn reload_open_origin(&mut self) {
        let Some(id) = self.open.as_ref().map(|o| o.id) else { return };
        if let Ok(Some(row)) = self.catalog.photo(id as i64) {
            match self.read_origin(&row) {
                Ok(Some(base)) => {
                    self.edit.set_origin(base.settings);
                    self.edit.pending_exposure = base.pending;
                    self.edit.poll_exposure();
                }
                Ok(None) => self.edit.clear_origin(),
                Err(_) => {}
            }
        }
    }

    fn cancel_deferred_for_metadata(&mut self, ids: &[u64]) {
        for &id in ids {
            self.cancel_deferred_external(id);
        }
    }

    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn flush(&mut self) -> Result<(), String> {
        self.flush_budgeted(None)
    }

    fn flush_budgeted(&mut self, budget: Option<Duration>) -> Result<(), String> {
        self.poll_resets(budget);
        let Some(id) = self.open.as_ref().map(|o| o.id) else { return Ok(()) };
        if !self.edit.has_journal() {
            return Ok(());
        }
        if !self.read_only {
            self.catalog
                .immediate(|| {
                    for change in self.edit.journal() {
                        match change {
                            Change::Committed { label, settings } => self.catalog.edit(id as i64, settings, label)?,
                            Change::Restored { settings } => self.catalog.set_settings(id as i64, settings)?,
                        }
                    }
                    self.save_undo(id)
                })
                .map_err(err)?;
            self.refresh_history();
        }
        self.edit.take_journal();
        self.commits.extend(self.edit.take_commits().into_iter().map(|c| (id, c)));
        self.cancel_deferred(id);
        self.bump(id);
        Ok(())
    }

    fn history_rows(&self) -> std::borrow::Cow<'_, [HistoryEntry]> {
        std::borrow::Cow::Borrowed(&self.history)
    }

    fn clear_history(&mut self) -> Result<(), String> {
        if self.read_only {
            return Err("read-only".into());
        }
        self.flush()?;
        if let Some(open) = &self.open {
            self.catalog.clear_history(open.id as i64).map_err(err)?;
            self.history.clear();
        }
        Ok(())
    }

    fn stored_settings_of(&self, id: u64) -> Result<Settings, String> {
        if self.open.as_ref().is_some_and(|o| o.id == id) {
            return Ok(self.edit.settings().clone());
        }
        self.stored_settings(id)
    }

    fn set_deferred_sync(&mut self, id: u64, sync: Option<crate::state::DeferredSync>) {
        if let Some(req) = self.deferred_resets.get_mut(&id) {
            req.sync = crate::state::SyncScope::Deferred(sync);
        }
    }

    fn reset_open(&mut self) -> Result<ResetOutcome, String> {
        if self.edit.pending_exposure.is_some() {
            self.edit.commit("보정 변경");
            self.flush()?;
            self.reset_photo(self.current_id(), "보정 변경")
        } else {
            let id = self.current_id();
            if id != 0 {
                self.cancel_deferred(id);
            }
            Ok(if self.edit.reset() { ResetOutcome::Changed } else { ResetOutcome::Unchanged })
        }
    }

    fn reset_open_slider(&mut self, slider: crate::state::SliderReset, label: &str) -> Result<ResetOutcome, String> {
        let id = self.current_id();
        if id == 0 {
            return Ok(ResetOutcome::Unchanged);
        }
        self.edit.commit("보정 변경");
        self.flush()?;
        self.reset_slider(id, slider, label)
    }

    fn reset_photo(&mut self, id: u64, label: &str) -> Result<ResetOutcome, String> {
        let current = self.open.as_ref().is_some_and(|p| p.id == id);
        let live = if current { Some(&self.edit) } else { self.memory.get(&id) };
        let start = if let Some(edit) = live {
            edit.raw_origin()
                .map(|base| origin::Start { settings: base.clone(), pending: edit.pending_exposure.clone() })
        } else {
            let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
            self.read_origin_with(&row, origin::ProbePriority::Normal)?
        };
        if let Some(mut start) = start {
            if let Some(probe) = start.pending.take() {
                if let Some(ev) = probe.exposure() {
                    start.settings.set("exposure", ev);
                    if current {
                        self.edit.poll_exposure();
                    }
                } else {
                    let probe = if probe.is_pending() {
                        probe
                    } else {
                        let priority =
                            if current { origin::ProbePriority::High } else { origin::ProbePriority::Normal };
                        let fresh = probe.reprobe(priority);
                        if current {
                            self.edit.pending_exposure = Some(fresh.clone());
                        }
                        fresh
                    };
                    start.pending = Some(probe);
                    self.enqueue_deferred(id, start, DeferredTarget::Whole, label)?;
                    return Ok(ResetOutcome::Waiting);
                }
            }
            self.cancel_deferred(id);
            // Own-camera settings bypass the fit used by copy/paste.
            let changed = if current {
                let changed = self.edit.reset_to(start.settings, label);
                self.flush()?;
                changed
            } else {
                self.edit_photo(id, &crate::state::full_reset_settings(start.settings), label)?
            };
            Ok(if changed { ResetOutcome::Changed } else { ResetOutcome::Unchanged })
        } else {
            self.cancel_deferred(id);
            let changed = self.edit_photos_changed(&[id], &[grainy_core::defaults()], label)?;
            Ok(if changed.is_empty() { ResetOutcome::Unchanged } else { ResetOutcome::Changed })
        }
    }

    fn reset_photo_keys(
        &mut self,
        id: u64,
        keys: &[String],
        panels: &[&'static str],
        moved_panels: &[&'static str],
        label: &str,
    ) -> Result<ResetOutcome, String> {
        let current = self.open.as_ref().is_some_and(|p| p.id == id);
        let live = if current { Some(&self.edit) } else { self.memory.get(&id) };
        let start = if let Some(edit) = live {
            edit.raw_origin()
                .map(|base| origin::Start { settings: base.clone(), pending: edit.pending_exposure.clone() })
        } else {
            let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
            self.read_origin_with(&row, origin::ProbePriority::Normal)?
        };
        let Some(mut start) = start else {
            self.cancel_deferred(id);
            let own = self.stored_settings_of(id)?;
            let next = super::apply_reset_keys(&own, &grainy_core::defaults(), keys, panels);
            let changed = self.edit_photos_changed(&[id], &[next], label)?;
            return Ok(if changed.is_empty() { ResetOutcome::Unchanged } else { ResetOutcome::Changed });
        };
        let needs_exposure = keys.iter().any(|k| k == "exposure");
        if needs_exposure {
            if let Some(probe) = start.pending.take() {
                if let Some(ev) = probe.exposure() {
                    start.settings.set("exposure", ev);
                    if current {
                        self.edit.poll_exposure();
                    }
                } else {
                    let immediate_keys: Vec<String> =
                        keys.iter().filter(|k| k.as_str() != "exposure").cloned().collect();
                    let mut immediate_panels =
                        grainy_core::panel_keys::panels_of(immediate_keys.iter().map(String::as_str));
                    for &panel in panels {
                        if moved_panels.contains(&panel) && !immediate_panels.contains(&panel) {
                            immediate_panels.push(panel);
                        }
                    }
                    let deferred_panels = if panels.contains(&"basic") && !immediate_panels.contains(&"basic") {
                        vec!["basic"]
                    } else {
                        Vec::new()
                    };
                    let mut immediate_changed = false;
                    if !immediate_keys.is_empty() || !immediate_panels.is_empty() {
                        let base_full = crate::state::full_reset_settings(start.settings.clone());
                        let own = self.stored_settings_of(id)?;
                        let next = super::apply_reset_keys(&own, &base_full, &immediate_keys, &immediate_panels);
                        if !crate::state::settings_eq(&own, &next) {
                            immediate_changed = if current {
                                self.edit.replace(next, label);
                                self.flush()?;
                                true
                            } else {
                                self.edit_photo(id, &next, label)?
                            };
                        }
                    }
                    let probe = if probe.is_pending() {
                        probe
                    } else {
                        let priority =
                            if current { origin::ProbePriority::High } else { origin::ProbePriority::Normal };
                        let fresh = probe.reprobe(priority);
                        if current {
                            self.edit.pending_exposure = Some(fresh.clone());
                        }
                        fresh
                    };
                    start.pending = Some(probe);
                    self.enqueue_deferred(
                        id,
                        start,
                        DeferredTarget::Partial { keys: vec!["exposure".into()], panels: deferred_panels },
                        label,
                    )?;
                    return Ok(if immediate_changed { ResetOutcome::ChangedAndWaiting } else { ResetOutcome::Waiting });
                }
            }
        }
        self.cancel_deferred(id);
        let base_full = crate::state::full_reset_settings(start.settings);
        let own = self.stored_settings_of(id)?;
        let next = super::apply_reset_keys(&own, &base_full, keys, panels);
        if crate::state::settings_eq(&own, &next) {
            return Ok(ResetOutcome::Unchanged);
        }
        let changed = if current {
            self.edit.replace(next, label);
            self.flush()?;
            true
        } else {
            self.edit_photo(id, &next, label)?
        };
        Ok(if changed { ResetOutcome::Changed } else { ResetOutcome::Unchanged })
    }

    fn reset_slider_filtered(
        &mut self,
        id: u64,
        slider: crate::state::SliderReset,
        allowed: Option<&BTreeSet<String>>,
        label: &str,
    ) -> Result<ResetOutcome, String> {
        if let Some(allowed) = allowed {
            if !allowed.contains(slider.key) {
                return Ok(ResetOutcome::Unchanged);
            }
        }
        let current = self.open.as_ref().is_some_and(|p| p.id == id);
        let live = if current { Some(&self.edit) } else { self.memory.get(&id) };
        let start = if let Some(edit) = live {
            edit.raw_origin()
                .map(|base| origin::Start { settings: base.clone(), pending: edit.pending_exposure.clone() })
        } else {
            let row = self.catalog.photo(id as i64).map_err(err)?.ok_or("photo not found")?;
            self.read_origin_with(&row, origin::ProbePriority::Normal)?
        };
        if let Some(mut start) = start {
            if slider.key == "exposure" {
                if let Some(probe) = start.pending.take() {
                    if let Some(ev) = probe.exposure() {
                        start.settings.set("exposure", ev);
                        if current {
                            self.edit.poll_exposure();
                        }
                    } else {
                        let probe = if probe.is_pending() {
                            probe
                        } else {
                            let priority =
                                if current { origin::ProbePriority::High } else { origin::ProbePriority::Normal };
                            let fresh = probe.reprobe(priority);
                            if current {
                                self.edit.pending_exposure = Some(fresh.clone());
                            }
                            fresh
                        };
                        start.pending = Some(probe);
                        self.enqueue_deferred(
                            id,
                            start,
                            DeferredTarget::Slider { slider, allowed: allowed.cloned() },
                            label,
                        )?;
                        return Ok(ResetOutcome::Waiting);
                    }
                }
            }
            self.cancel_deferred(id);
            let changed = if current {
                self.edit.commit("보정 변경");
                slider.apply_allowed(&mut self.edit, allowed);
                let changed = self.edit.commit(label);
                if changed {
                    self.edit.mark_last_commit_slider(slider);
                }
                self.flush()?;
                changed
            } else {
                let mut edit = EditState::new(self.stored_settings(id)?);
                edit.set_origin(start.settings);
                slider.apply_allowed(&mut edit, allowed);
                if edit.dirty() {
                    self.edit_photo(id, edit.settings(), label)?
                } else {
                    false
                }
            };
            Ok(if changed { ResetOutcome::Changed } else { ResetOutcome::Unchanged })
        } else {
            self.cancel_deferred(id);
            let mut edit = EditState::new(self.stored_settings_of(id)?);
            slider.apply_allowed(&mut edit, allowed);
            if edit.dirty() {
                let changed = self.edit_photos_changed(&[id], &[edit.settings().clone()], label)?;
                Ok(if changed.is_empty() { ResetOutcome::Unchanged } else { ResetOutcome::Changed })
            } else {
                Ok(ResetOutcome::Unchanged)
            }
        }
    }

    fn photo_info(&self, id: u64) -> Value {
        match self.catalog.photo(id as i64) {
            Ok(Some(row)) if row["info"].is_object() => row["info"].clone(),
            _ => {
                let format = self
                    .index_of(id)
                    .and_then(|i| self.listing.photos.get(i))
                    .and_then(|p| p.path.extension().map(|e| e.to_string_lossy().to_lowercase()));
                json!({ "format": format.unwrap_or_default() })
            }
        }
    }

    fn edit_photos_changed(&mut self, ids: &[u64], settings: &[Settings], label: &str) -> Result<Vec<u64>, String> {
        if ids.len() != settings.len() {
            return Err("일괄 보정 대상이 올바르지 않습니다.".into());
        }
        let current = self.open.as_ref().map(|o| o.id);
        let mut changed = Vec::new();
        for (&id, value) in ids.iter().zip(settings) {
            let value = crate::commands::sync::fitted(value, &Document::photo_info(self, id))?;
            if Some(id) == current {
                // The window's own state: one undo step, stored by the flush.
                if !crate::state::settings_eq(self.edit.settings(), &value) {
                    changed.push(id);
                }
                self.edit.replace(value, label);
                Document::flush(self)?;
            } else if self.edit_photo(id, &value, label)? {
                changed.push(id);
            }
        }
        Ok(changed)
    }

    fn edit_photos_batch(&mut self, ids: &[u64], settings: &[Settings], label: &str) -> Result<Vec<u64>, String> {
        self.write_batch(ids, settings, label, true)
    }

    fn edit_photos_batch_own(&mut self, ids: &[u64], settings: &[Settings], label: &str) -> Result<Vec<u64>, String> {
        self.write_batch(ids, settings, label, false)
    }

    fn copied(&self) -> Option<Settings> {
        self.copied.clone()
    }

    fn take_commits(&mut self) -> Vec<(u64, Commit)> {
        std::mem::take(&mut self.commits)
    }

    fn copy(&mut self) -> bool {
        if self.open.is_none() {
            return false;
        }
        self.copied = Some(self.edit.settings().clone());
        true
    }

    fn has_copied(&self) -> bool {
        self.copied.is_some()
    }

    fn paste(&mut self, targets: &[usize]) -> Result<usize, String> {
        let Some(copied) = self.copied.clone() else { return Ok(0) };
        self.edit.commit("보정 변경");
        Document::flush(self)?;
        let mut count = 0;
        let current = self.open.as_ref().map(|o| o.id);
        for &index in targets {
            let Some(id) = self.listing.photos.get(index).map(|p| p.id) else { continue };
            count += 1;
            if Some(id) == current {
                let value = crate::session::pasted_settings(&copied, self.edit.settings())?;
                self.edit.replace(value, "보정 붙여넣기");
                Document::flush(self)?;
            } else {
                let value = crate::session::pasted_settings(&copied, &self.stored_settings(id)?)?;
                self.edit_photo(id, &value, "보정 붙여넣기")?;
            }
        }
        Ok(count)
    }

    fn set_label_field(&mut self, field: LabelField, value: Value) -> Result<(), String> {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return Ok(());
        }
        if self.read_only {
            for id in &ids {
                let overlay = self.overlay.entry(*id).or_default();
                match field {
                    LabelField::Rating => overlay.rating = value.as_i64(),
                    LabelField::Flag => overlay.flag = value.as_i64(),
                    LabelField::Label => overlay.label = value.as_str().map(str::to_owned),
                }
            }
        } else {
            let ids: Vec<i64> = ids.iter().map(|i| *i as i64).collect();
            self.catalog.update_many(&ids, field.column(), &value).map_err(err)?;
        }
        for photo in self.listing.photos.iter_mut().chain(self.open.iter_mut()) {
            if ids.contains(&photo.id) {
                match field {
                    LabelField::Rating => photo.rating = value.as_i64().unwrap_or(0),
                    LabelField::Flag => photo.flag = value.as_i64().unwrap_or(0),
                    LabelField::Label => photo.label = value.as_str().unwrap_or("").to_owned(),
                }
            }
        }
        // `refresh_lists()`: a filter may hide the photo now.
        self.request_refresh(false);
        Ok(())
    }

    fn add_files(&mut self, files: Vec<PathBuf>, roots: &[PathBuf]) -> Result<usize, String> {
        if self.read_only {
            return Err("read-only".into());
        }
        let cancel = AtomicBool::new(false);
        let report = import::import_files(&self.catalog, &files, roots, &cancel, &|_, _, _| {})?;
        self.request_refresh(self.open.is_none());
        Ok(report.added.len())
    }

    fn remove_selected(&mut self) -> Result<usize, String> {
        if self.read_only {
            return Err("read-only".into());
        }
        self.edit.commit("보정 변경");
        Document::flush(self)?;
        let ids: Vec<i64> = self.selected_ids().iter().map(|i| *i as i64).collect();
        if ids.is_empty() {
            return Ok(0);
        }
        self.clear_active_photo();
        let paths: Vec<String> = ids
            .iter()
            .filter_map(|id| self.catalog.photo(*id).ok().flatten())
            .filter_map(|row| row["path"].as_str().map(str::to_owned))
            .collect();
        self.catalog.remove_photos(&ids).map_err(err)?;
        // `manager.remove(False)`: files that stay are not brought back by the automatic folder import.
        let left: BTreeSet<String> = self.catalog.paths().map_err(err)?.into_iter().collect();
        let gone: Vec<String> = paths.into_iter().filter(|p| !left.contains(p)).collect();
        let mut sync = grainy_library::folder_sync::FolderSync::new(&self.catalog, || 0.0).map_err(err)?;
        sync.exclude(&self.catalog, &gone).map_err(err)?;
        self.listing.photos.retain(|p| !ids.contains(&(p.id as i64)));
        self.request_refresh(true);
        Ok(ids.len())
    }

    fn query(&self) -> Query {
        self.query.clone()
    }

    fn set_query(&mut self, query: Query) -> Result<(), String> {
        if query != self.query {
            self.query = query;
            self.request_refresh(true);
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), String> {
        self.refresh_now()
    }

    fn folders(&self) -> Vec<FolderNode> {
        self.listing.folders.clone()
    }

    fn collections(&self) -> Vec<Collection> {
        self.listing.collections.clone()
    }

    fn library_folder(&self) -> Option<PathBuf> {
        (!self.read_only).then(|| self.folder.clone())
    }

    fn listing_job(&mut self) -> Option<ListingJob> {
        CatalogDocument::listing_job(self)
    }

    fn apply_listing(&mut self, listing: Listing) {
        CatalogDocument::apply_listing(self, listing);
    }

    fn listing_pending(&self) -> bool {
        CatalogDocument::listing_pending(self)
    }

    fn request_refresh(&mut self, ensure_current: bool) {
        CatalogDocument::request_refresh(self, ensure_current);
    }

    fn collection_op(&mut self, op: collections::CollectionOp) -> Result<collections::CollectionReply, String> {
        collections::apply(self, op)
    }

    fn virtual_copies(&mut self) -> Result<usize, String> {
        CatalogDocument::virtual_copies(self)
    }

    fn stack_op(&mut self, op: stacks::StackOp) -> Result<stacks::StackReply, String> {
        stacks::apply(self, op)
    }

    fn file_op(&mut self, op: files::FileOp) -> Result<files::FileReply, String> {
        files::apply(self, op)
    }

    fn preference(&self, key: &str) -> Option<Value> {
        self.catalog.preference(key, Value::Null).ok().filter(|v| !v.is_null())
    }

    fn save_preference(&mut self, key: &str, value: &Value) -> Result<(), String> {
        if self.read_only {
            return Ok(());
        }
        self.catalog.save_preference(key, value).map_err(err)
    }

    fn folder_inputs(&self) -> (u64, &FolderInputs) {
        (self.applied, &self.listing.folder_inputs)
    }

    fn folder_photo_count(&self, folder: &str) -> usize {
        self.catalog.folder_photo_ids(folder).map_or(0, |ids| ids.len())
    }

    fn remove_folder(&mut self, folder: &str) -> Result<usize, String> {
        if self.read_only {
            return Err("read-only".into());
        }
        if Path::new(folder).parent().is_none() {
            return Ok(0);
        }
        self.edit.commit("보정 변경");
        Document::flush(self)?;
        let stamp = local_now().format("%Y%m%d-%H%M%S");
        let backup = self.folder.join("backups").join(format!("folder-removal-{stamp}-{}.sqlite", unique_suffix()));
        self.catalog.backup(&backup).map_err(err)?;
        let ids = self.catalog.folder_photo_ids(folder).map_err(err)?;
        if ids.contains(&(self.current_id() as i64)) {
            self.clear_active_photo();
        }
        let removed = self.catalog.remove_folder(folder).map_err(err)?;
        self.listing.photos.retain(|p| !removed.contains(&(p.id as i64)));
        self.request_refresh(true);
        Ok(removed.len())
    }

    fn register_folder(&mut self, folder: &str) -> Result<(), String> {
        if self.read_only {
            return Ok(());
        }
        self.catalog.register_folder(folder, false).map(|_| ()).map_err(err)
    }

    fn start_without_photo(&mut self) {
        self.ensure_current = false;
        self.hold_first = true;
        self.restore = None;
    }

    fn restore_photo(&mut self, id: Option<u64>) {
        self.restore = id;
    }

    fn store_metadata(&mut self, id: u64, metadata: &Value) -> Result<(), String> {
        self.store_metadata_impl(id, None, metadata)
    }

    fn store_metadata_for_path(&mut self, id: u64, expected_path: &Path, metadata: &Value) -> Result<(), String> {
        self.store_metadata_impl(id, Some(expected_path), metadata)
    }

    fn metadata_catalog(&self) -> Option<&Catalog> {
        Some(&self.catalog)
    }

    fn refresh_command_edits(&mut self, ids: &[u64]) -> Result<(), String> {
        for &id in ids {
            self.cancel_deferred(id);
            self.bump(id);
        }
        let open = self.open.as_ref().map(|o| o.id);
        if let Some(id) = open.filter(|id| ids.contains(id)) {
            let version = self.edit.version();
            let mut state = self.load(id)?;
            let live = state.settings().clone();
            while state.version() <= version {
                state.set_all(live.clone());
            }
            self.edit = state;
            self.refresh_history();
        }
        Ok(())
    }
}

/// Eight hex digits that differ between calls (`uuid4().hex[:8]` of the backup names).
fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9e37_79b9);
    let mixed = nanos ^ (u64::from(std::process::id()) << 32) ^ count;
    format!("{:08x}", (mixed ^ (mixed >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 32)
}

/// The import (`import_paths` / `import_next`, add in place): finding the photo files and adding them.
pub mod import {
    use super::*;
    use grainy_codecs::ColorManager;
    use rayon::prelude::*;

    /// What an import did.
    #[derive(Debug, Clone, Default)]
    pub struct Report {
        pub added: Vec<i64>,
        /// "name: reason" per file that could not be read (`import_errors`).
        pub errors: Vec<String>,
    }

    /// Port of `import_paths`' scan: the photo files under `paths` (folders with all their subfolders,
    /// `Path.rglob('*')`), sorted as text and without duplicates, and the folders to register (each folder
    /// resolved; a file's own folder).
    pub fn scan(paths: &[PathBuf], cancel: &AtomicBool) -> (Vec<PathBuf>, Vec<PathBuf>) {
        scan_excluding(paths, cancel, None)
    }

    /// Scans selected paths without reimporting this catalogue's generated JPEG thumbnails.
    pub(crate) fn scan_for_library(
        paths: &[PathBuf],
        cancel: &AtomicBool,
        library: &Path,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        scan_excluding(paths, cancel, Some(&resolve(&library.join("thumbnails"))))
    }

    fn scan_excluding(paths: &[PathBuf], cancel: &AtomicBool, cache: Option<&Path>) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut files = BTreeSet::new();
        let mut roots = Vec::new();
        fn walk(folder: &Path, out: &mut BTreeSet<String>, cancel: &AtomicBool, cache: Option<&Path>) {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let Ok(entries) = std::fs::read_dir(folder) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() {
                    if !cache.is_some_and(|cache| resolve(&path) == cache) {
                        walk(&path, out, cancel, cache);
                    }
                } else if super::super::has_extension(&path, &grainy_service::IMAGE_EXTENSIONS) && path.is_file() {
                    out.insert(path.to_string_lossy().into_owned());
                }
            }
        }
        for path in paths {
            let resolved = resolve(path);
            if cache.is_some_and(|cache| resolved.starts_with(cache)) {
                continue;
            }
            if path.is_dir() {
                roots.push(resolved);
                walk(path, &mut files, cancel, cache);
            } else if super::super::has_extension(path, &grainy_service::IMAGE_EXTENSIONS) {
                if let Some(parent) = resolved.parent() {
                    roots.push(parent.to_path_buf());
                }
                files.insert(path.to_string_lossy().into_owned());
            }
        }
        (files.into_iter().map(PathBuf::from).collect(), roots)
    }

    fn resolve(path: &Path) -> PathBuf {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = real.to_string_lossy();
        match text.strip_prefix(r"\\?\UNC\") {
            Some(unc) => PathBuf::from(format!(r"\\{unc}")),
            None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()),
        }
    }

    /// The thumbnail and metadata of a new photo: `engine.thumbnail(path, 240, with_info=True)` for ordinary
    /// files; `raw_defaults.import_preview(path, rules)` for RAW files (the built-in RAW development and the
    /// import rules, with the settings).
    pub fn preview(path: &Path, rules: &[Value]) -> Result<(ndarray::Array3<u8>, Value, Option<Settings>), String> {
        let _timing = grainy_core::timing::Span::new("library.import.preview");
        if super::super::has_extension(path, &grainy_service::RAW_EXTENSIONS) {
            let mut info = match grainy_raw::metadata::read_metadata(path) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            let format = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
            let linear_raw = grainy_raw::raw_defaults::linear_raw(path);
            info.insert("format".into(), Value::String(format));
            info.insert("linear_raw".into(), Value::Bool(linear_raw));
            let info = Value::Object(info);
            let (settings, notes) = grainy_raw::raw_defaults::resolve(&info, rules, Some(path), None).map_err(err)?;
            let loaded = grainy_engine::files::library::import_source(path, &settings).map_err(err)?;
            let mut metadata = loaded.metadata;
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) {
                metadata.insert("linear_raw".into(), Value::Bool(linear_raw));
            }
            if !notes.is_empty() {
                metadata.insert("raw_default_applied".into(), json!(notes));
            }
            let space = if settings.str("working_space") == "ProPhoto" { "ProPhoto RGB" } else { "sRGB" };
            metadata.insert("preview_color_space".into(), json!(space));
            let size = |k: &str| metadata.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            let options = grainy_engine::Options {
                output: grainy_engine::Output::Named(space),
                original_size: Some((size("width"), size("height"))),
                ..grainy_engine::Options::default()
            };
            let image = grainy_engine::develop(loaded.photo.source(), &settings.0, &options).map_err(err)?;
            let pixels = image.mapv(|v| (v.clamp(0.0, 1.0) * 255.0) as u8);
            return Ok((pixels, Value::Object(metadata), Some(settings)));
        }
        let (pixels, metadata) =
            grainy_codecs::thumbnail(path, 240, &grainy_engine::files::Cms::for_loading()).map_err(err)?;
        Ok((pixels, Value::Object(metadata), None))
    }

    /// Runs a catalogue write again while SQLite says the database is locked. The oracle writes from one
    /// connection on the window's thread; here the import has its own connection beside the window's, and a
    /// deferred transaction that read before another connection wrote cannot be upgraded (`SQLITE_BUSY`).
    fn retrying<T>(mut write: impl FnMut() -> grainy_catalog::Result<T>) -> grainy_catalog::Result<T> {
        let mut tries = 0;
        loop {
            match write() {
                Err(error) if tries < 100 && error.to_string().contains("database is locked") => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => return other,
            }
        }
    }

    struct ImportPhoto<'a> {
        path: &'a Path,
        settings: Option<Settings>,
        info: Value,
        jpeg: Result<Vec<u8>, String>,
    }

    impl<'a> ImportPhoto<'a> {
        fn prepare(path: &'a Path, rules: &[Value], srgb: &Option<Vec<u8>>) -> Result<Self, String> {
            let (pixels, info, settings) = preview(path, rules)?;
            let space = info["preview_color_space"].as_str().unwrap_or("sRGB");
            let jpeg = crate::thumbjpeg::encode(&pixels, if space == "sRGB" { srgb.clone() } else { None });
            Ok(Self { path, settings, info, jpeg })
        }

        fn add(&self, catalog: &Catalog) -> grainy_catalog::Result<Option<i64>> {
            let path = self.path.to_string_lossy();
            catalog.immediate(|| {
                // Catalog::add performs no writes for a duplicate.
                let previous = catalog.connection().total_changes();
                let id = catalog.add(&path, self.settings.as_ref(), Some(&self.info), false)?;
                if catalog.connection().total_changes() == previous {
                    return Ok(None);
                }
                Ok(Some(id))
            })
        }

        fn store(&self, catalog: &Catalog, id: i64) {
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            let jpeg = match &self.jpeg {
                Ok(jpeg) => jpeg,
                Err(error) => {
                    log::warn!("thumbnail of {name} not encoded: {error}");
                    return;
                }
            };
            let defaults;
            let settings = match &self.settings {
                Some(settings) => settings,
                None => {
                    defaults = normalized(&Map::new());
                    &defaults
                }
            };
            if let Err(error) = grainy_catalog::preview::store_render_on(
                catalog,
                id,
                settings,
                jpeg,
                &self.info["file_fingerprint"],
                &Value::Null,
                self.info["preview_color_space"].as_str().unwrap_or("sRGB"),
            ) {
                log::warn!("thumbnail of {name} not stored: {error}");
            }
        }
    }

    // Finish only rows that have already committed. If a packet transaction fails to commit,
    // retry the validated packets individually, using the same durable publication protocol.
    fn finish_import(
        catalog: &Catalog,
        photos: &[ImportPhoto<'_>],
        ids: &[Option<i64>],
        report: &mut Report,
        sync: &mut Option<grainy_library::folder_sync::FolderSync>,
    ) {
        let added = || photos.iter().zip(ids).filter_map(|(photo, id)| Some((photo, (*id)?)));
        for (photo, id) in added() {
            report.added.push(id);
            if let Some(sync) = sync.as_mut() {
                let path = photo.path.to_string_lossy();
                if let Err(error) = sync.imported(catalog, &path, false) {
                    log::warn!("sync_excluded not updated for {path}: {error}");
                }
            }
        }
        let _store = grainy_core::timing::Span::new("library.import.store");
        let store = || {
            for (photo, id) in added() {
                photo.store(catalog, id);
            }
        };
        if catalog
            .immediate(|| {
                store();
                Ok(())
            })
            .is_err()
        {
            store();
        }
    }

    fn commit_import(
        catalog: &Catalog,
        photos: &[ImportPhoto<'_>],
        report: &mut Report,
        sync: &mut Option<grainy_library::folder_sync::FolderSync>,
    ) -> Result<(), String> {
        if photos.is_empty() {
            return Ok(());
        }
        let _publish = grainy_core::timing::Span::new("library.import.publish");
        // A worker must never rebuild a newly visible row before its import packet is stored.
        let _guard = crate::thumbjpeg::publication();
        let add = grainy_core::timing::Span::new("library.import.add");
        let ids = catalog
            .immediate(|| photos.iter().map(|photo| photo.add(catalog)).collect::<grainy_catalog::Result<Vec<_>>>());
        drop(add);
        if let Ok(ids) = ids {
            finish_import(catalog, photos, &ids, report, sync);
        } else {
            // One bad row must leave the same committed prefix as a single-file import.
            for photo in photos {
                let id = retrying(|| photo.add(catalog)).map_err(err)?;
                finish_import(catalog, std::slice::from_ref(photo), &[id], report, sync);
            }
        }
        Ok(())
    }

    /// Port of `import_paths` (after the scan) and `import_next`: registers the folders (`register_folder`,
    /// `restore_folder`), then adds every file the library does not have yet (`Catalog.add` with the import's
    /// metadata) and stores its first thumbnail (`preview_store.store_render`). `progress(done, total, name)`
    /// after each file. Original files are only read.
    pub fn import_files(
        catalog: &Catalog,
        files: &[PathBuf],
        roots: &[PathBuf],
        cancel: &AtomicBool,
        progress: &dyn Fn(usize, usize, &str),
    ) -> Result<Report, String> {
        let _timing = grainy_core::timing::Span::new("library.import.files");
        let platform = catalog.platform();
        for root in roots {
            let root = root.to_string_lossy();
            retrying(|| catalog.register_folder(&root, false)).map_err(err)?;
            retrying(|| catalog.restore_folder(&root)).map_err(err)?;
        }
        let mut known: BTreeSet<String> = catalog.paths().map_err(err)?.iter().map(|p| platform.path_key(p)).collect();
        let rules: Vec<Value> = catalog
            .preference("raw_defaults_v1", json!([]))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let queue: Vec<&PathBuf> =
            files.iter().filter(|f| known.insert(platform.path_key(&resolve(f).to_string_lossy()))).collect();
        let mut report = Report::default();
        // `folder_sync.imported(path)`: a photo brought back leaves the automatic import's excluded list.
        let mut sync = grainy_library::folder_sync::FolderSync::new(catalog, || 0.0).ok();
        let srgb =
            grainy_engine::files::Cms::for_loading().profile_bytes(&grainy_codecs::Profile::Named("sRGB".into())).ok();
        // Each RAW needs its own LibRaw unpack and develop. Bound the number of live decodes;
        // publish on the catalogue thread in scan order, retaining deterministic ids and errors.
        let cores = (rayon::current_num_threads() / 3).clamp(1, 8);
        let lanes = if cores <= 4 {
            cores
        } else {
            // Allow extra live decodes only when the system can spare a GiB per lane
            // in addition to two GiB for the foreground editor.
            let available = sysinfo::System::new().map_or(0, |mut system| {
                system.refresh_memory();
                system.available_memory()
            });
            if available == 0 {
                4
            } else {
                cores.min((available / (1 << 30)).saturating_sub(2).clamp(1, 8) as usize)
            }
        };
        const COMMIT_ROWS: usize = 16;
        // Publish the first decoded group immediately, then amortize durable commits.
        let (first, rest) = queue.split_at(lanes.min(queue.len()));
        let mut start = 0;
        for paths in std::iter::once(first).chain(rest.chunks(COMMIT_ROWS)) {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let mut photos = Vec::with_capacity(paths.len());
            let prepared = paths
                .chunks(lanes)
                .take_while(|_| !cancel.load(std::sync::atomic::Ordering::Relaxed))
                .flat_map(|batch| {
                    batch.par_iter().map(|&file| (file, ImportPhoto::prepare(file, &rules, &srgb))).collect::<Vec<_>>()
                });
            for (offset, (file, result)) in prepared.enumerate() {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                progress(start + offset, queue.len(), &name);
                match result {
                    Ok(photo) => photos.push(photo),
                    Err(reason) => {
                        report.errors.push(format!("{name}: {}", crate::session_state::import_reason(file, &reason)))
                    }
                }
            }
            commit_import(catalog, &photos, &mut report, &mut sync)?;
            start += paths.len();
        }
        progress(queue.len(), queue.len(), "");
        Ok(report)
    }
}

#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod reset_fix_tests;

#[cfg(test)]
#[test]
fn failed_import_batch_keeps_the_published_prefix() {
    let scratch = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(scratch.path().join("library")).unwrap();
    let paths: Vec<_> = ["a.png", "b.png", "c.png"].map(|name| scratch.path().join(name)).into();
    for path in &paths {
        image::RgbImage::from_pixel(8, 6, image::Rgb([71, 25, 150])).save(path).unwrap();
    }
    catalog
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON photos
        WHEN NEW.name='b.png' BEGIN SELECT RAISE(ABORT,'injected import failure'); END;",
        )
        .unwrap();
    let result = import::import_files(&catalog, &paths, &[], &AtomicBool::new(false), &|_, _, _| {});
    assert!(result.unwrap_err().contains("injected import failure"));
    assert_eq!(catalog.paths().unwrap().len(), 1);
    let packet = grainy_catalog::preview::inspect(catalog.directory(), 1).unwrap();
    assert!(packet.image.is_some());
    assert_eq!(packet.state["rebuild"], false);
}

#[cfg(test)]
#[test]
fn indexed_grid_rows_follow_edits_and_keep_query_order() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        r#"CREATE TABLE photos(id INTEGER PRIMARY KEY, path, name, rating, flag,
        label, virtual_source, stack_id, metadata);
        WITH RECURSIVE n(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM n WHERE id<1200)
        INSERT INTO photos SELECT id,'sample','name',0,0,NULL,NULL,NULL,'{"width":24,"height":18}' FROM n;
        UPDATE photos SET metadata='unreadable' WHERE id=7;"#,
    )
    .unwrap();
    let ids: Vec<_> = (1..=1200).rev().collect();
    let expected = photo_rows_on(&db, &ids, ids.len()).unwrap();
    assert_eq!(photo_rows_on(&db, &ids, 4096).unwrap(), expected);
    assert!(db.query_row("SELECT 1 FROM sqlite_schema WHERE name='photos_grid_v1'", [], |_| Ok(())).is_ok());
    db.execute_batch(
        r#"UPDATE photos SET rating=5, metadata='{"width":19,"height":31}' WHERE id=8;
        DELETE FROM photos WHERE id=9;"#,
    )
    .unwrap();
    let rows = photo_rows_on(&db, &[9, 8, 7], 4096).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id, rows[0].rating, rows[0].original), (8, 5, Some((19, 31))));
    assert_eq!((rows[1].id, rows[1].original), (7, None));
}

#[cfg(test)]
#[test]
fn failed_undo_write_retains_edit_and_rolls_back_history_before_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let mut doc = CatalogDocument::open(tmp.path()).unwrap();
    let first = doc.catalog.add("first.png", None, None, true).unwrap();
    doc.catalog.add("second.png", None, None, true).unwrap();
    doc.refresh_now().unwrap();
    doc.select(0);
    assert_eq!(doc.current_id(), first as u64);
    let mut settings = doc.edit().settings().clone();
    settings.set("exposure", json!(1.5));
    doc.edit_mut().replace(settings, "exposure");
    doc.catalog
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_undo BEFORE INSERT ON preferences WHEN NEW.key LIKE 'undo:%'
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    assert!(doc.flush().is_err());
    assert!(!doc.select(1));
    assert!(doc.edit().has_journal());
    assert!(doc.catalog.histories(first).unwrap().is_empty());
    doc.catalog.connection().execute_batch("DROP TRIGGER fail_undo").unwrap();
    doc.flush().unwrap();
    doc.flush().unwrap();
    assert_eq!(doc.catalog.histories(first).unwrap().len(), 1);
    assert_eq!(doc.catalog.photo(first).unwrap().unwrap()["settings"]["exposure"], json!(1.5));
}

#[test]
fn writable_opens_hold_lock_until_document_closes() {
    let dir = tempfile::tempdir().unwrap();
    let doc = CatalogDocument::open(dir.path()).unwrap();
    assert_eq!(CatalogDocument::open(dir.path()).err().unwrap(), crate::session_state::ALREADY_OPEN);
    drop(doc);
    assert!(CatalogDocument::open(dir.path()).is_ok());
}

#[test]
fn opening_an_ordinary_folder_preserves_numeric_user_files() {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["previews", "thumbnails"] {
        std::fs::create_dir(dir.path().join(folder)).unwrap();
        for extension in ["jpg", "json", "npz"] {
            std::fs::write(dir.path().join(format!("{folder}/2024.{extension}")), b"original").unwrap();
        }
    }
    for _ in 0..2 {
        drop(CatalogDocument::open(dir.path()).unwrap());
    }
    for folder in ["previews", "thumbnails"] {
        for extension in ["jpg", "json", "npz"] {
            assert_eq!(std::fs::read(dir.path().join(format!("{folder}/2024.{extension}"))).unwrap(), b"original");
        }
    }
}
