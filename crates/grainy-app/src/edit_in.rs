//! Edit In external editor (Photoshop, Affinity Photo, GIMP, and others):
//!
//! 1. Settings persist one or more [`ExternalEditor`] definitions in `settings.json` (`external_editors`),
//!    each with a TIFF format ([`EditFormat::Tiff16`] or [`EditFormat::Tiff8`]) and output colour space
//!    ([`EditColorSpace::ProPhoto`], [`EditColorSpace::AdobeRgb`], or [`EditColorSpace::Srgb`]).
//! 2. Running [`run_edit_in`] (or command `photo.edit_in`) exports a rendered TIFF copy beside the original
//!    (`{stem}-Edit.tif`, `{stem}-Edit_2.tif`, …) using the existing export pipeline, launches the editor,
//!    and registers a watcher.
//! 3. [`poll`] (invoked every frame from [`crate::folder_watch::poll`]) waits for the file to be saved and
//!    settled, imports it through the existing catalog import pipeline, stacks it with the original using
//!    the existing stacks code (placing the edited copy on top), and invalidates thumbnails/previews on
//!    subsequent saves.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use grainy_catalog::Catalog;
use grainy_engine::files::{export_photo_with_gpu, parse_format, ExportRequest};
use grainy_platform::System;
use serde_json::{json, Value};

use crate::commands::{self, always, Command, Invocation};
use crate::context::AppContext;
use crate::dialogs::edit_in::ExternalEditorsDialog;
use crate::document::catalog::files::FileOp;
use crate::document::catalog::import;
use crate::document::ThumbCache;
use crate::text::{tr, tr_with};

/// Preference key for external editors in `settings.json`.
pub const PREF_KEY: &str = "external_editors";

/// Background job kind for exporting a copy to an external editor.
pub const EXPORT_JOB: &str = "edit_in";

/// Background job kind for importing a saved external edit and stacking it with the original.
pub const IMPORT_JOB: &str = "edit_in_import";

/// Background job kind for rebuilding the thumbnail after a subsequent save in the external editor.
pub const RELOAD_JOB: &str = "edit_in_reload";

/// Default debounce wait after the file stops changing before importing/reloading.
const DEFAULT_SETTLE: Duration = Duration::from_millis(500);

/// Maximum lifetime of an active external-editor watch entry (24 hours).
const MAX_WATCH_AGE: Duration = Duration::from_secs(24 * 60 * 60);

pub const COMMANDS: &[Command] = &[
    Command { id: "photo.edit_in", label: "외부 편집기로 편집", enabled: can_edit_in, run: edit_in_command },
    Command { id: "edit_in.settings", label: "외부 편집기 설정…", enabled: always, run: open_settings_command },
];

fn can_edit_in(cx: &AppContext) -> bool {
    !cx.read_only_library() && !cx.jobs.running(EXPORT_JOB) && cx.doc.current().is_some()
}

/// TIFF bit depth exported for an external editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditFormat {
    #[default]
    Tiff16,
    Tiff8,
}

impl EditFormat {
    pub const ALL: [Self; 2] = [Self::Tiff16, Self::Tiff8];

    /// Export format string understood by [`grainy_engine::files::parse_format`].
    pub const fn as_export_format(self) -> &'static str {
        match self {
            Self::Tiff16 => "TIFF 16-bit",
            Self::Tiff8 => "TIFF 8-bit",
        }
    }

    /// Stable serialized code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Tiff16 => "tiff16",
            Self::Tiff8 => "tiff8",
        }
    }

    /// User-visible label.
    pub const fn label(self) -> &'static str {
        self.as_export_format()
    }

    pub fn from_code(value: &str) -> Self {
        match value.trim() {
            "tiff8" | "TIFF 8-bit" => Self::Tiff8,
            _ => Self::Tiff16,
        }
    }
}

/// Output ICC colour space exported for an external editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditColorSpace {
    #[default]
    ProPhoto,
    AdobeRgb,
    Srgb,
}

impl EditColorSpace {
    pub const ALL: [Self; 3] = [Self::ProPhoto, Self::AdobeRgb, Self::Srgb];

    /// Colour space string understood by [`ExportRequest::color_space`].
    pub const fn as_export_space(self) -> &'static str {
        match self {
            Self::ProPhoto => "ProPhoto RGB",
            Self::AdobeRgb => "Adobe RGB",
            Self::Srgb => "sRGB",
        }
    }

    /// Stable serialized code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ProPhoto => "prophoto",
            Self::AdobeRgb => "adobergb",
            Self::Srgb => "srgb",
        }
    }

    /// User-visible label.
    pub const fn label(self) -> &'static str {
        self.as_export_space()
    }

    pub fn from_code(value: &str) -> Self {
        match value.trim() {
            "adobergb" | "Adobe RGB" => Self::AdobeRgb,
            "srgb" | "sRGB" => Self::Srgb,
            _ => Self::ProPhoto,
        }
    }
}

/// One configured external editor entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalEditor {
    pub name: String,
    pub path: String,
    pub format: EditFormat,
    pub color_space: EditColorSpace,
}

impl Default for ExternalEditor {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: String::new(),
            format: EditFormat::Tiff16,
            color_space: EditColorSpace::ProPhoto,
        }
    }
}

impl ExternalEditor {
    /// Display name for menus and status text (falls back to the executable file stem).
    pub fn display_name(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
        Path::new(self.path.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("External Editor")
            .to_owned()
    }

    /// Menu label including format and colour space.
    pub fn menu_label(&self) -> String {
        format!("{} ({} · {})", self.display_name(), self.format.label(), self.color_space.label())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "path": self.path,
            "format": self.format.code(),
            "color_space": self.color_space.code(),
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let path = obj.get("path").and_then(Value::as_str)?.trim().to_owned();
        if path.is_empty() {
            return None;
        }
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let format = obj.get("format").and_then(Value::as_str).map(EditFormat::from_code).unwrap_or_default();
        let color_space =
            obj.get("color_space").and_then(Value::as_str).map(EditColorSpace::from_code).unwrap_or_default();
        Some(Self { name, path, format, color_space })
    }
}

/// Launches an external editor on a prepared image file (injectable in tests).
pub trait EditorLauncher: Send + Sync {
    fn launch(&self, editor: &ExternalEditor, file: &Path) -> Result<(), String>;
}

/// Computes the platform program and arguments used to launch `editor` on `file`.
pub fn launch_command(system: System, editor: &ExternalEditor, file: &Path) -> (String, Vec<String>) {
    let target = file.to_string_lossy().into_owned();
    let app = editor.path.trim();
    if system == System::MacOs && (app.to_ascii_lowercase().ends_with(".app") || Path::new(app).is_dir()) {
        ("/usr/bin/open".to_owned(), vec!["-a".to_owned(), app.to_owned(), target])
    } else {
        (app.to_owned(), vec![target])
    }
}

/// Default system launcher using [`crate::system_open::run`].
pub struct SystemLauncher;

impl EditorLauncher for SystemLauncher {
    fn launch(&self, editor: &ExternalEditor, file: &Path) -> Result<(), String> {
        let (program, args) = launch_command(System::current(), editor, file);
        crate::system_open::run(&program, &args).map_err(|e| e.to_string())
    }
}

/// File modification stamp `(mtime, byte_len)` for detecting external editor saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(FileStamp { modified: meta.modified().ok(), len: meta.len() })
}

#[derive(Debug, Clone)]
struct PendingWatch {
    id: u64,
    document_generation: u64,
    source_id: u64,
    path: PathBuf,
    library: Option<PathBuf>,
    last_stamp: Option<FileStamp>,
    pending_stamp: Option<(FileStamp, Instant)>,
    imported_id: Option<u64>,
    busy: bool,
    started_at: Instant,
}

/// Per-window state for external editors and active round-trip watches.
pub struct EditInState {
    editors: Vec<ExternalEditor>,
    loaded: bool,
    synced_folder: Option<PathBuf>,
    launcher: Option<Arc<dyn EditorLauncher>>,
    settle: Duration,
    next_watch_id: u64,
    watches: Vec<PendingWatch>,
    /// Executable path picked from the native file chooser for the open settings dialog.
    pub(crate) picked_path: Option<PathBuf>,
}

impl Default for EditInState {
    fn default() -> Self {
        Self {
            editors: Vec::new(),
            loaded: false,
            synced_folder: None,
            launcher: None,
            settle: DEFAULT_SETTLE,
            next_watch_id: 1,
            watches: Vec::new(),
            picked_path: None,
        }
    }
}

/// Replaces the external editor launcher (for tests so no external GUI process is spawned).
pub fn set_launcher(cx: &mut AppContext, launcher: Arc<dyn EditorLauncher>) {
    cx.state::<EditInState>().launcher = Some(launcher);
}

/// Overrides the post-save settle debounce duration (for fast deterministic tests).
pub fn set_settle_duration(cx: &mut AppContext, settle: Duration) {
    cx.state::<EditInState>().settle = settle;
}

/// Number of files currently watched for external editor saves.
pub fn active_watch_count(cx: &AppContext) -> usize {
    cx.state_ref::<EditInState>().map_or(0, |s| s.watches.len())
}

/// Reads the configured external editors (lazy-loaded from `settings.json` when a data folder is set).
pub fn editors(cx: &mut AppContext) -> Vec<ExternalEditor> {
    let folder = cx.data_folder().map(PathBuf::from);
    let need_load = {
        let state = cx.state::<EditInState>();
        !state.loaded || state.synced_folder != folder
    };
    if need_load {
        let loaded = commands::settings::preferences(cx)
            .and_then(|p| p.values.get(PREF_KEY).map(commands::settings::to_json))
            .and_then(|v| v.as_array().cloned())
            .map(|items| items.iter().filter_map(ExternalEditor::from_json).collect())
            .unwrap_or_default();
        let state = cx.state::<EditInState>();
        state.editors = loaded;
        state.loaded = true;
        state.synced_folder = folder;
    }
    cx.state::<EditInState>().editors.clone()
}

/// Saves the external editor list in memory and to `settings.json` (when a data folder is configured).
pub fn save_editors(cx: &mut AppContext, list: Vec<ExternalEditor>) -> Result<(), String> {
    let clean: Vec<ExternalEditor> = list
        .into_iter()
        .filter(|e| !e.path.trim().is_empty())
        .map(|mut e| {
            e.name = e.name.trim().to_owned();
            e.path = e.path.trim().to_owned();
            e
        })
        .collect();
    let folder = cx.data_folder().map(PathBuf::from);
    {
        let state = cx.state::<EditInState>();
        state.editors = clean.clone();
        state.loaded = true;
        state.synced_folder = folder;
    }
    if let Some(mut prefs) = commands::settings::preferences(cx) {
        let json_list = Value::Array(clean.iter().map(ExternalEditor::to_json).collect());
        prefs.save(PREF_KEY, commands::settings::from_json(&json_list)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Picks a collision-free `{stem}-Edit.tif` / `{stem}-Edit_2.tif` path beside `original`.
pub fn next_edit_path(original: &Path, reserved: &[PathBuf]) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("photo");
    let taken = |candidate: &Path| candidate.exists() || reserved.iter().any(|p| p == candidate);
    let first = parent.join(format!("{stem}-Edit.tif"));
    if !taken(&first) {
        return first;
    }
    for n in 2..=9999u32 {
        let candidate = parent.join(format!("{stem}-Edit_{n}.tif"));
        if !taken(&candidate) {
            return candidate;
        }
    }
    parent.join(format!("{stem}-Edit_{}.tif", std::process::id()))
}

fn open_settings_command(cx: &mut AppContext, _: &Invocation) {
    let list = editors(cx);
    cx.open_dialog(Box::new(ExternalEditorsDialog::new(list)));
}

fn edit_in_command(cx: &mut AppContext, invocation: &Invocation) {
    let index = invocation.value.as_ref().and_then(Value::as_u64).unwrap_or(0) as usize;
    run_edit_in(cx, index);
}

struct ExportedCopy {
    source_id: u64,
    output: PathBuf,
    editor: ExternalEditor,
    library: Option<PathBuf>,
    initial_stamp: Option<FileStamp>,
}

/// Exports the current photo as a TIFF beside the original, launches the chosen external editor,
/// and starts watching the exported file for saves.
pub fn run_edit_in(cx: &mut AppContext, editor_index: usize) {
    if !can_edit_in(cx) {
        return;
    }
    let list = editors(cx);
    let Some(editor) = list.get(editor_index).or_else(|| list.first()).cloned() else {
        cx.status = tr("외부 편집기가 설정되어 있지 않습니다.");
        cx.open_dialog(Box::new(ExternalEditorsDialog::new(Vec::new())));
        return;
    };
    if editor.path.trim().is_empty() {
        cx.status = tr("외부 편집기 경로를 설정해 주세요.");
        cx.open_dialog(Box::new(ExternalEditorsDialog::new(list)));
        return;
    }
    cx.doc.edit_mut().commit("보정 변경");
    if let Err(message) = cx.doc.flush() {
        cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
        return;
    }
    let Some(photo) = cx.doc.current() else { return };
    let source_id = photo.id;
    let source_path = photo.path.clone();
    let settings = cx.settings().clone();
    let reserved: Vec<PathBuf> = cx.state::<EditInState>().watches.iter().map(|w| w.path.clone()).collect();
    let output = next_edit_path(&source_path, &reserved);
    if let Err(error) = crate::paths::writable(&output) {
        cx.status = tr_with("처리하지 못했습니다: {0}", &[&error.to_string()]);
        return;
    }
    let library = cx.doc.library_folder();
    let catalog_folder = cx.doc.metadata_catalog().map(|c| c.directory().to_path_buf());
    let gpu_enabled = cx.renderer.gpu_status().is_some_and(|s| s.enabled && s.usable);
    let editor_name = editor.display_name();
    cx.status = tr_with("{0}용 파일 준비 중…", &[&editor_name]);

    cx.spawn_document_job(
        EXPORT_JOB,
        tr("외부 편집기로 편집"),
        move |_| {
            grainy_library::folder_sync::note_output(
                grainy_library::Platform::native(),
                &grainy_library::pathx::text(&output),
            );
            let (user_metadata, keywords) = match &catalog_folder {
                Some(folder) => Catalog::open_reader(folder)
                    .ok()
                    .and_then(|reader| reader.photo(source_id as i64).ok().flatten())
                    .map(|row| {
                        let user = row.get("user_metadata").and_then(Value::as_object).cloned().unwrap_or_default();
                        let kw = row.get("keywords").and_then(Value::as_str).unwrap_or("").to_owned();
                        (user, kw)
                    })
                    .unwrap_or_default(),
                None => (serde_json::Map::new(), String::new()),
            };
            let format = parse_format(editor.format.as_export_format())
                .ok_or_else(|| format!("unknown format {}", editor.format.as_export_format()))?;
            let request = ExportRequest {
                format,
                quality: 100.0,
                longest: None,
                color_space: editor.color_space.as_export_space().to_owned(),
                keep_metadata: true,
                user_metadata,
                keywords,
                grayscale: false,
                dither: true,
                jxl_lossless: false,
            };
            let use_gpu = gpu_enabled
                && std::env::var("GRAINY_GPU").as_deref() != Ok("0")
                && !crate::context::FROZEN_TIMING.load(std::sync::atomic::Ordering::Relaxed);
            let gpu = if use_gpu {
                grainy_gpu::Gpu::with_adapter(grainy_gpu::AdapterKind::Hardware).ok().flatten()
            } else {
                None
            };
            let gpu_slot = std::sync::Mutex::new(gpu);
            export_photo_with_gpu(&source_path, &output, &settings.0, &request, Some(&gpu_slot))
                .map_err(|e| e.to_string())?;
            let initial_stamp = file_stamp(&output);
            Ok(ExportedCopy { source_id, output, editor, library, initial_stamp })
        },
        move |cx, result| match result {
            Err(message) => {
                cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
            }
            Ok(copy) => finish_launch(cx, copy),
        },
    );
}

fn finish_launch(cx: &mut AppContext, copy: ExportedCopy) {
    let launcher: Arc<dyn EditorLauncher> =
        cx.state::<EditInState>().launcher.clone().unwrap_or_else(|| Arc::new(SystemLauncher));
    if let Err(message) = launcher.launch(&copy.editor, &copy.output) {
        cx.status = tr_with("외부 편집기를 실행하지 못했습니다: {0}", &[&message]);
        return;
    }
    let file_name = copy.output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let editor_name = copy.editor.display_name();
    let generation = cx.document_generation;
    let state = cx.state::<EditInState>();
    let watch_id = state.next_watch_id;
    state.next_watch_id += 1;
    state.watches.push(PendingWatch {
        id: watch_id,
        document_generation: generation,
        source_id: copy.source_id,
        path: copy.output,
        library: copy.library,
        last_stamp: copy.initial_stamp,
        pending_stamp: None,
        imported_id: None,
        busy: false,
        started_at: Instant::now(),
    });
    cx.status = tr_with("{0}에서 여는 중… ({1})", &[&editor_name, &file_name]);
    cx.egui.request_repaint_after(Duration::from_millis(500));
}

/// Polled once per frame (from [`crate::folder_watch::poll`]) to detect saves by external editors,
/// import new copies, stack them with the original, and invalidate previews on subsequent saves.
pub fn poll(cx: &mut AppContext) {
    let generation = cx.document_generation;
    let (settle, ready) = {
        let Some(state) = cx.state_ref::<EditInState>() else { return };
        if state.watches.is_empty() {
            return;
        }
        let state = cx.state::<EditInState>();
        state.watches.retain(|w| w.document_generation == generation && w.started_at.elapsed() < MAX_WATCH_AGE);
        if state.watches.is_empty() {
            return;
        }
        let settle = state.settle;
        let mut ready = Vec::new();
        for watch in &mut state.watches {
            if watch.busy {
                continue;
            }
            let Some(current) = file_stamp(&watch.path) else { continue };
            if Some(current) == watch.last_stamp {
                watch.pending_stamp = None;
                continue;
            }
            let settled = match watch.pending_stamp {
                Some((seen, since)) if seen == current => since.elapsed() >= settle,
                _ => {
                    watch.pending_stamp = Some((current, Instant::now()));
                    settle.is_zero()
                }
            };
            if settled {
                watch.last_stamp = Some(current);
                watch.pending_stamp = None;
                watch.busy = true;
                ready.push((watch.id, watch.source_id, watch.path.clone(), watch.library.clone(), watch.imported_id));
            }
        }
        (settle, ready)
    };

    for (watch_id, source_id, path, library, imported_id) in ready {
        match imported_id {
            None => import_and_stack(cx, watch_id, source_id, path, library),
            Some(photo_id) => reload_saved_edit(cx, watch_id, photo_id, path, library),
        }
    }

    if active_watch_count(cx) > 0 {
        let interval = settle.clamp(Duration::from_millis(200), Duration::from_millis(500));
        cx.egui.request_repaint_after(interval);
    }
}

fn find_photo_id_by_path(catalog: &Catalog, path: &Path) -> Result<Option<i64>, String> {
    let platform = catalog.platform();
    let stored = platform.stored_path(&path.to_string_lossy());
    let rows = catalog
        .rows("SELECT id FROM photos WHERE path=? COLLATE NOCASE AND virtual_source IS NULL", [stored])
        .map_err(|e| e.to_string())?;
    Ok(rows.first().and_then(|row| row["id"].as_i64()))
}

fn import_and_stack_in_catalog(library: &Path, source_id: u64, output: &Path) -> Result<u64, String> {
    let catalog = Catalog::new(library).map_err(|e| e.to_string())?;
    let mut new_id = find_photo_id_by_path(&catalog, output)?;
    if new_id.is_none() {
        let roots: Vec<PathBuf> = output.parent().map(Path::to_path_buf).into_iter().collect();
        let file = output.to_path_buf();
        let report =
            import::import_files(&catalog, std::slice::from_ref(&file), &roots, &AtomicBool::new(false), &|_, _, _| {
            })?;
        if !report.errors.is_empty() {
            return Err(report.errors.join("\n"));
        }
        new_id = report.added.first().copied().or(find_photo_id_by_path(&catalog, output)?);
    }
    let Some(new_id) = new_id else {
        return Err("imported photo not found in catalog".to_owned());
    };
    let mut members = grainy_catalog::workflow::stack_members(&catalog, source_id as i64).map_err(|e| e.to_string())?;
    if members.is_empty() {
        members.push(source_id as i64);
    }
    if !members.contains(&new_id) {
        members.push(new_id);
    }
    if members.len() >= 2 {
        catalog.stack(&members).map_err(|e| e.to_string())?;
        grainy_catalog::workflow::stack_order(&catalog, new_id, Some(0)).map_err(|e| e.to_string())?;
    }
    Ok(new_id as u64)
}

fn import_and_stack(cx: &mut AppContext, watch_id: u64, source_id: u64, path: PathBuf, library: Option<PathBuf>) {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(library) = library.filter(|lib| cx.doc.library_folder().as_ref() == Some(lib)) {
        cx.spawn_document_job(
            IMPORT_JOB,
            tr("외부 편집본 가져오는 중…"),
            move |_| import_and_stack_in_catalog(&library, source_id, &path),
            move |cx, result| {
                if let Some(watch) = cx.state::<EditInState>().watches.iter_mut().find(|w| w.id == watch_id) {
                    watch.busy = false;
                    if let Ok(new_id) = result {
                        watch.imported_id = Some(new_id);
                    }
                }
                match result {
                    Ok(new_id) => {
                        cx.doc.request_refresh(false);
                        cx.invalidate_photo_display(new_id);
                        cx.status = tr_with("외부 편집본을 가져와 원본과 스택으로 묶었습니다: {0}", &[&file_name]);
                    }
                    Err(message) => {
                        cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
                    }
                }
            },
        );
        return;
    }

    // Session mode (no catalog on disk): add the file to the session list.
    let added = cx.doc.add_files(vec![path.clone()], &[]);
    let imported_id = cx.doc.photos().iter().find(|p| p.path == path).map(|p| p.id);
    if let Some(watch) = cx.state::<EditInState>().watches.iter_mut().find(|w| w.id == watch_id) {
        watch.busy = false;
        watch.imported_id = imported_id;
    }
    match added {
        Ok(_) => {
            if let Some(id) = imported_id {
                cx.invalidate_photo_display(id);
            }
            cx.status = tr_with("외부 편집본을 가져왔습니다: {0}", &[&file_name]);
        }
        Err(message) => {
            cx.status = tr_with("처리하지 못했습니다: {0}", &[&message]);
        }
    }
}

fn reload_saved_edit(cx: &mut AppContext, watch_id: u64, photo_id: u64, path: PathBuf, library: Option<PathBuf>) {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(library) = library.filter(|lib| cx.doc.library_folder().as_ref() == Some(lib)) {
        let cache = ThumbCache { snapshot: None, directory: library, id: photo_id as i64, writable: true };
        cx.spawn_document_job(
            RELOAD_JOB,
            "",
            move |handle| Ok(crate::worker::rebuild_preview(&cache, true, handle.cancel_flag())),
            move |cx, _result| {
                if let Some(watch) = cx.state::<EditInState>().watches.iter_mut().find(|w| w.id == watch_id) {
                    watch.busy = false;
                }
                let _ = cx.doc.file_op(FileOp::Invalidate { ids: vec![photo_id] });
                cx.invalidate_photo_display(photo_id);
                cx.status = tr_with("외부 편집본 변경을 반영했습니다: {0}", &[&file_name]);
            },
        );
        return;
    }

    if let Some(watch) = cx.state::<EditInState>().watches.iter_mut().find(|w| w.id == watch_id) {
        watch.busy = false;
    }
    cx.invalidate_photo_display(photo_id);
    cx.status = tr_with("외부 편집본 변경을 반영했습니다: {0}", &[&file_name]);
}

/// Draws the "Edit In" submenu items (used in the top menu bar and photo context menu).
pub(crate) fn draw_submenu(ui: &mut eframe::egui::Ui, cx: &mut AppContext) {
    let list = editors(cx);
    let can = can_edit_in(cx);
    let shortcut_hint = crate::shortcuts::key_hint("Ctrl+Alt+E", grainy_i18n::Platform::current()).unwrap_or_default();
    if list.is_empty() {
        let mut button = eframe::egui::Button::new(tr("외부 편집기 설정…"));
        if !shortcut_hint.is_empty() {
            button = button.shortcut_text(shortcut_hint);
        }
        if ui.add(button).clicked() {
            cx.run("edit_in.settings");
            ui.close();
        }
        return;
    }
    for (index, editor) in list.iter().enumerate() {
        let mut button = eframe::egui::Button::new(editor.menu_label());
        if index == 0 && !shortcut_hint.is_empty() {
            button = button.shortcut_text(shortcut_hint.clone());
        }
        if ui.add_enabled(can, button).clicked() {
            cx.run_with("photo.edit_in", &Invocation::value(index as u64));
            ui.close();
        }
    }
    ui.separator();
    if ui.add(eframe::egui::Button::new(tr("외부 편집기 설정…"))).clicked() {
        cx.run("edit_in.settings");
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_command_uses_open_a_for_macos_app_bundles() {
        let ps = ExternalEditor {
            name: "Photoshop".into(),
            path: "/Applications/Adobe Photoshop 2025/Adobe Photoshop 2025.app".into(),
            format: EditFormat::Tiff16,
            color_space: EditColorSpace::ProPhoto,
        };
        let file = Path::new("/tmp/photo-Edit.tif");
        assert_eq!(
            launch_command(System::MacOs, &ps, file),
            (
                "/usr/bin/open".to_owned(),
                vec!["-a".to_owned(), ps.path.clone(), "/tmp/photo-Edit.tif".to_owned()],
            )
        );
        let gimp = ExternalEditor {
            name: "GIMP".into(),
            path: r"C:\Program Files\GIMP 2\bin\gimp-2.10.exe".into(),
            format: EditFormat::Tiff8,
            color_space: EditColorSpace::Srgb,
        };
        assert_eq!(
            launch_command(System::Windows, &gimp, Path::new(r"D:\Photos\a-Edit.tif")),
            (gimp.path.clone(), vec![r"D:\Photos\a-Edit.tif".to_owned()])
        );
    }

    #[test]
    fn next_edit_path_avoids_existing_and_reserved_names() {
        let dir = std::env::temp_dir().join(format!("grainy-edit-in-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("DSC0001.ARW");
        let first = next_edit_path(&orig, &[]);
        assert_eq!(first, dir.join("DSC0001-Edit.tif"));
        std::fs::write(&first, b"1").unwrap();
        let second = next_edit_path(&orig, &[]);
        assert_eq!(second, dir.join("DSC0001-Edit_2.tif"));
        let third = next_edit_path(&orig, std::slice::from_ref(&second));
        assert_eq!(third, dir.join("DSC0001-Edit_3.tif"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
