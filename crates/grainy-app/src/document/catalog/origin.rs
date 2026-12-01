//! Resolve the Develop starting point from the photo row. Never open the original here.
use super::*;
use grainy_catalog::rusqlite::OptionalExtension;
use grainy_raw::raw_defaults;

const COLUMN: &str = "rs_import_start";

/// Add a nullable column only when an import actually needs it. Earlier versions insert
/// named columns and copy the identified source row without knowing this column exists.
pub(crate) fn store(db: &rusqlite::Connection, id: i64, recipe: &Value) -> rusqlite::Result<()> {
    if !db.column_exists(None, "photos", COLUMN)? {
        db.execute_batch(
            "ALTER TABLE photos ADD COLUMN rs_import_start TEXT;
            CREATE TRIGGER rs_copy_import_start AFTER INSERT ON photos
            WHEN NEW.virtual_source IS NOT NULL AND NEW.rs_import_start IS NULL
            BEGIN
                UPDATE photos SET rs_import_start=(
                    SELECT p.rs_import_start FROM photos p
                    WHERE p.id<>NEW.id AND p.path=NEW.path
                      AND p.name || ' · 사본'=NEW.name AND p.extras=NEW.extras AND p.metadata=NEW.metadata
                    ORDER BY (p.edits=NEW.edits) DESC,(p.id=NEW.virtual_source) DESC,p.id
                    LIMIT 1
                ) WHERE id=NEW.id;
            END;",
        )?;
    }
    db.execute("UPDATE photos SET rs_import_start=? WHERE id=?", rusqlite::params![recipe.to_string(), id])?;
    Ok(())
}

/// Preserve only the inputs the normal metadata refresh can overwrite and the differences a
/// mutable user rule introduced. Plain imports need no second settings object or preference row.
pub(super) fn recipe(info: &Value, path: &Path, initial: &Settings) -> Result<Value, String> {
    let mut recipe = json!({});
    if let Some(iso) = raw_defaults::iso_value(info) {
        recipe["iso"] = json!(iso);
    }
    if info["linear_raw"] == true {
        recipe["linear_raw"] = true.into();
    }
    let (builtin, _) = raw_defaults::resolve(&recipe, &[], Some(path), None).map_err(err)?;
    let delta: Map<_, _> = initial
        .0
        .iter()
        .filter(|(k, v)| !crate::state::py_eq(builtin.value(k), v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !delta.is_empty() {
        recipe["values"] = Value::Object(delta);
    }
    Ok(recipe)
}

fn from_recipe(recipe: &Value, path: &Path) -> Result<Settings, String> {
    let (mut base, _) = raw_defaults::resolve(recipe, &[], Some(path), None).map_err(err)?;
    if let Some(delta) = recipe["values"].as_object() {
        base.0.extend(delta.clone());
    }
    Ok(base)
}

/// The source of an old virtual copy can go away, and clearing history removes its oldest
/// before-state. Preserve the recoverable legacy differences at those two destructive boundaries.
pub(super) fn preserve(catalog: &Catalog, id: i64, start: &Settings) -> grainy_catalog::Result<()> {
    let defaults = grainy_core::defaults();
    let delta: Map<_, _> = start
        .0
        .iter()
        .filter(|(k, v)| !crate::state::py_eq(defaults.value(k), v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    store(catalog.connection(), id, &json!({"legacy":delta}))?;
    Ok(())
}

fn first_edit(catalog: &Catalog, row: &Value) -> Result<Option<Settings>, String> {
    let db = catalog.connection();
    let payload: Option<String> = db
        .query_row(
            "SELECT edits FROM history WHERE photo_id=?1 AND substr(label,1,length(?2))<>?2 ORDER BY id LIMIT 1",
            rusqlite::params![row["id"].as_i64(), HISTORY_PREFIX],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
    payload.map(|s| grainy_catalog::profiles::loads(db, &s).map(|v| settings_value(&v)).map_err(err)).transpose()
}

/// The only missing file fact in older import recipes. A single worker keeps slow drives off
/// both the UI thread and the image-processing pool. Dropped requests skip queued disk reads.
#[derive(Clone, Debug)]
pub(crate) struct DngExposure {
    kind: Arc<std::sync::OnceLock<Option<bool>>>,
    linear: f64,
    mosaic: f64,
    offline: f64,
}

impl DngExposure {
    fn probe(path: &Path, linear: f64, mosaic: f64, offline: f64) -> Self {
        type Request = (PathBuf, std::sync::Weak<std::sync::OnceLock<Option<bool>>>);
        static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Request>> = std::sync::OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (send, recv) = std::sync::mpsc::channel::<Request>();
            let _ = std::thread::Builder::new().name("raw-import-kind".into()).spawn(move || {
                for (path, request) in recv {
                    if let Some(result) = request.upgrade() {
                        let _ = result.set(raw_defaults::dng_linear_kind(&path));
                    }
                }
            });
            send
        });
        let kind = Arc::new(std::sync::OnceLock::new());
        if queue.send((path.to_owned(), Arc::downgrade(&kind))).is_err() {
            let _ = kind.set(None);
        }
        Self { kind, linear, mosaic, offline }
    }

    pub(crate) fn ready(&self) -> Option<f64> {
        self.kind.get().map(|kind| match kind {
            Some(true) => self.linear,
            Some(false) => self.mosaic,
            None => self.offline,
        })
    }
}

pub(super) struct Start {
    pub settings: Settings,
    pub pending: Option<DngExposure>,
}

pub(super) fn read(catalog: &Catalog, row: &Value) -> Result<Option<Start>, String> {
    let path = Path::new(row["path"].as_str().unwrap_or_default());
    if !crate::commands::raw::is_raw_path(path) {
        return Ok(None);
    }
    let mut pending = None;
    let mut base = recover(catalog, row, path, true, &mut pending)?;
    // Local work is always cleared by Reset, including imported third-party edits.
    base.set("masks", json!([]));
    base.set("retouch", json!([]));
    Ok(Some(Start { settings: base, pending }))
}

fn recover(
    catalog: &Catalog,
    row: &Value,
    path: &Path,
    follow_master: bool,
    pending: &mut Option<DngExposure>,
) -> Result<Settings, String> {
    if let Some(text) = row[COLUMN].as_str() {
        let recipe: Value = serde_json::from_str(text).map_err(err)?;
        if let Some(reference) = recipe.get("lightroom") {
            return crate::commands::lightroom::import::raw_start(catalog, reference);
        }
        if let Some(delta) = recipe["legacy"].as_object() {
            let mut base = grainy_core::defaults();
            base.0.extend(delta.clone());
            return Ok(base);
        }
        return from_recipe(&recipe, path);
    }
    // Lightroom's historical rows are after-states from before Grainy import. Only the
    // first Grainy edit is a before-state. The Lightroom timestamp is unrelated to Grainy edits.
    let db = catalog.connection();
    if db.table_exists(None, "lightroom_import_items").map_err(err)?
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM lightroom_import_items WHERE photo_id=?)",
                [row["id"].as_i64()],
                |r| r.get::<_, bool>(0),
            )
            .map_err(err)?
    {
        return Ok(first_edit(catalog, row)?.unwrap_or_else(|| settings_value(&row["settings"])));
    }
    if let Some(master) = row["virtual_source"].as_i64().filter(|_| follow_master) {
        if let Some(source) = catalog.photo(master).map_err(err)?.filter(|p| p["path"] == row["path"]) {
            return recover(catalog, &source, path, false, pending);
        }
    }
    let info = &row["info"];
    let notes = info["raw_default_applied"].as_array();
    // No edit timestamp on an original means the row still contains the import result.
    if row["user_metadata"]["_last_edit_time"].is_null() && row["virtual_source"].is_null() {
        return Ok(settings_value(&row["settings"]));
    }
    if let Some(first) = first_edit(catalog, row)? {
        return Ok(first);
    }
    // Clearing history does not clear undo. Its oldest surviving before-state is the next best evidence.
    let stacks = catalog.preference(&format!("undo:{}", row["id"]), Value::Null).map_err(err)?;
    if let Some(first) = stacks["undo"]
        .as_array()
        .and_then(|list| list.first())
        .filter(|_| stacks["undo"].as_array().is_some_and(|list| list.len() < crate::state::UNDO_LIMIT))
    {
        return Ok(settings_value(first));
    }
    if notes.is_none() && info["decoder"].is_null() {
        return Ok(normalized(&Map::new()));
    }
    let mut rules = Vec::new();
    if let Some(notes) = notes.filter(|n| n.len() > 1) {
        let saved = catalog.preference("raw_defaults_v1", Value::Null).map_err(err)?;
        for rule in saved.as_array().into_iter().flatten() {
            let name = format!("RAW 기본값: {}", rule["name"].as_str().unwrap_or_default());
            if notes.iter().any(|n| n.as_str() == Some(name.as_str())) {
                let mut rule = rule.clone();
                rule["enabled"] = true.into();
                rules.push(rule);
            }
        }
    }
    let resolve = |info: &Value| {
        raw_defaults::resolve(info, &rules, Some(path), None)
            .or_else(|_| raw_defaults::resolve(info, &[], Some(path), None))
            .map(|(s, _)| s)
            .map_err(err)
    };
    let mut base = resolve(info)?;
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) && info["linear_raw"].is_null() {
        let mut linear_info = info.clone();
        linear_info["linear_raw"] = true.into();
        let linear = resolve(&linear_info)?.f64("exposure");
        let mosaic = base.f64("exposure");
        if linear != mosaic {
            let offline = row["settings"]["exposure"].as_f64().unwrap_or(mosaic);
            *pending = Some(DngExposure::probe(path, linear, mosaic, offline));
            base.set("exposure", offline);
        }
    }
    Ok(base)
}
