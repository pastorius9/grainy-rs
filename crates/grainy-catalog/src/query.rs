//! Port of `luma/library_query.py` and the predicates it calls in `library.matches`.
use crate::{folders::Platform, integer, invalid, json, object, row_value, string, workflow, Result};
use chrono::{Datelike, Duration as Delta, NaiveDate, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use unicode_casefold::UnicodeCaseFold;

pub(crate) fn fold(s: &str) -> String {
    s.case_fold().collect()
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(crate::Error::Cancelled)
    } else {
        Ok(())
    }
}
/// Opens a tuned SQLite connection for catalog listing and search queries.
pub fn open_connection(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    crate::catalog::tune_connection(&db, true)?;
    Ok(db)
}
fn connect(path: &Path) -> Result<Connection> {
    open_connection(path)
}
fn info(p: &Value) -> Result<Value> {
    let mut out = serde_json::Map::new();
    for key in ["metadata", "extras"] {
        let raw = p[key].as_str().unwrap_or("");
        if raw.is_empty() || raw == "{}" {
            continue;
        }
        let v: Value = serde_json::from_str(raw)?;
        out.extend(object(&v)?.clone());
    }
    Ok(out.into())
}
fn capture_date(metadata: &str, extras: &str) -> Result<String> {
    if (metadata.is_empty() || metadata == "{}") && (extras.is_empty() || extras == "{}") {
        return Ok(String::new());
    }
    let mut out = serde_json::Map::new();
    for raw in [metadata, extras] {
        if raw.is_empty() || raw == "{}" {
            continue;
        }
        let v: Value = serde_json::from_str(raw)?;
        out.extend(object(&v)?.clone());
    }
    Ok(json::text(out.get("DateTimeOriginal").or_else(|| out.get("date")).unwrap_or(&json!(""))).replacen(':', "-", 2))
}

/// Port of `library_query.sync_index`; each batch is one IMMEDIATE transaction.
pub fn sync_index(db: &Connection, cancel: &AtomicBool) -> Result<()> {
    sync_index_on(Platform::native(), db, cancel)
}

/// [`sync_index`] with the path rules of `platform`.
pub fn sync_index_on(platform: Platform, db: &Connection, cancel: &AtomicBool) -> Result<()> {
    cancelled(cancel)?;
    // Fast read-only check: avoid acquiring a BEGIN IMMEDIATE write lock when already clean.
    let has_dirty: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM browser_dirty)", [], |r| r.get(0))?;
    let need_totals = !has_dirty && has_folder_totals(db)? && !folder_totals_ready(db)?;
    if !has_dirty && !need_totals {
        return Ok(());
    }
    loop {
        cancelled(cancel)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        let work = (|| {
            upgrade_search_triggers(db)?;
            let batch: Vec<(i64, String, String, String, String, String)> = {
                let mut select = db.prepare_cached(
                    "SELECT p.id,p.path,p.name,p.keywords,p.metadata,p.extras
                     FROM browser_dirty d JOIN photos p ON p.id=d.id LIMIT 2048",
                )?;
                let rows = select
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                rows
            };
            if !batch.is_empty() {
                let mut upsert = db.prepare_cached(
                    "INSERT INTO browser_index(id,folder,folder_key,name_key,keywords_key,capture_key)
                     VALUES(?,?,?,?,?,?)
                     ON CONFLICT(id) DO UPDATE SET
                         folder=excluded.folder,
                         folder_key=excluded.folder_key,
                         name_key=excluded.name_key,
                         keywords_key=excluded.keywords_key,
                         capture_key=excluded.capture_key",
                )?;
                let mut clear_dirty = db.prepare_cached("DELETE FROM browser_dirty WHERE id=?")?;
                for (idx, (id, path, name, keywords, metadata, extras)) in batch.iter().enumerate() {
                    if (idx & 255) == 255 {
                        cancelled(cancel)?;
                    }
                    let folder = platform.parent(path);
                    let date = capture_date(metadata, extras).unwrap_or_default();
                    upsert.execute(params![
                        id,
                        folder,
                        platform.path_key(&folder),
                        fold(name),
                        fold(keywords),
                        date
                    ])?;
                    clear_dirty.execute([id])?;
                }
            }
            if batch.is_empty() && has_folder_totals(db)? && !folder_totals_ready(db)? {
                // Rebuild once after an import or folder change when totals were cleared.
                db.execute_batch(
                    "INSERT INTO browser_folder_totals
                    SELECT folder_key,MIN(folder),COUNT(*) FROM browser_index GROUP BY folder_key",
                )?;
            }
            Ok::<_, crate::Error>(batch.is_empty())
        })();
        match work {
            Ok(empty) => {
                db.execute_batch("COMMIT")?;
                if empty {
                    return Ok(());
                }
            }
            Err(e) => {
                let _ = db.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }
}

fn has_folder_totals(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='browser_folder_totals' AND type='table')",
        [],
        |row| row.get(0),
    )?)
}

fn folder_totals_ready(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM browser_folder_totals)", [], |row| row.get(0))?)
}

/// Upgrade legacy `browser_search.sql` triggers (`INSERT OR REPLACE` into FTS5 + full folder-total wipes)
/// to incremental folder-total triggers and FTS5 DELETE+INSERT updates.
fn upgrade_search_triggers(db: &Connection) -> Result<()> {
    let legacy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='browser_text_changed' AND sql LIKE '%INSERT OR REPLACE%')",
        [],
        |row| row.get(0),
    )?;
    if !legacy {
        return Ok(());
    }
    let full = include_str!("../assets/browser_search.sql");
    if let Some(pos) = full.find("CREATE TRIGGER browser_text_added") {
        db.execute_batch(
            "DROP TRIGGER IF EXISTS browser_text_added;
             DROP TRIGGER IF EXISTS browser_text_changed;
             DROP TRIGGER IF EXISTS browser_text_removed;
             DROP TRIGGER IF EXISTS browser_folder_changed;",
        )?;
        db.execute_batch(&full[pos..])?;
    }
    Ok(())
}

/// Install the trigram index when a library first needs substring search at scale.
fn search_index(db: &Connection) -> Result<bool> {
    const EXISTS: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='browser_text' AND type='table')";
    if db.query_row(EXISTS, [], |row| row.get::<_, bool>(0))? {
        return Ok(true);
    }
    let large: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM browser_index LIMIT 1 OFFSET 511)", [], |row| row.get(0))?;
    if large {
        crate::transaction::run(db, true, || -> Result<()> {
            if !db.query_row(EXISTS, [], |row| row.get::<_, bool>(0))? {
                db.execute_batch(include_str!("../assets/browser_search.sql"))?;
            }
            Ok(())
        })?;
    }
    Ok(large)
}

/// Typed result of a browser catalog query, avoiding intermediate JSON serialization of large ID lists.
pub struct QueryListing {
    pub ids: Vec<i64>,
    pub folders: Vec<Value>,
    pub roots: Vec<String>,
    pub total: i64,
}

/// Port of `library_query.query`; the caller owns cancellation and the query's local clock.
pub fn query(path: impl AsRef<Path>, options: &Value, cancel: &Arc<AtomicBool>, now: NaiveDateTime) -> Result<Value> {
    query_on(Platform::native(), path, options, cancel, now)
}

/// [`query`] with the path rules of `platform` (parity tests of a session the oracle ran on Windows).
pub fn query_on(
    platform: Platform,
    path: impl AsRef<Path>,
    options: &Value,
    cancel: &Arc<AtomicBool>,
    now: NaiveDateTime,
) -> Result<Value> {
    let result = (|| {
        let db = connect(path.as_ref())?;
        let listing = query_listing_on(platform, &db, options, cancel, now)?;
        Ok(json!({
            "ids": listing.ids,
            "folders": listing.folders,
            "roots": listing.roots,
            "total": listing.total,
        }))
    })();
    if cancel.load(Ordering::Relaxed) {
        Err(crate::Error::Cancelled)
    } else {
        result
    }
}

/// Typed browser query running on an existing SQLite connection (eliminates extra connection opens
/// and per-row JSON value allocations on 100K-500K photo libraries).
pub fn query_listing_on(
    platform: Platform,
    db: &Connection,
    options: &Value,
    cancel: &Arc<AtomicBool>,
    now: NaiveDateTime,
) -> Result<QueryListing> {
    let result = query_listing_inner(platform, db, options, cancel, now);
    if cancel.load(Ordering::Relaxed) {
        Err(crate::Error::Cancelled)
    } else {
        result
    }
}

fn query_listing_inner(
    platform: Platform,
    db: &Connection,
    options: &Value,
    cancel: &Arc<AtomicBool>,
    now: NaiveDateTime,
) -> Result<QueryListing> {
    object(options)?;
    sync_index_on(platform, db, cancel)?;
    let progress_cancel = Arc::clone(cancel);
    db.progress_handler(1000, Some(move || progress_cancel.load(Ordering::Relaxed)))?;
    struct QueryGuard<'a>(&'a Connection, bool);
    impl Drop for QueryGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                let _ = self.0.execute_batch("COMMIT");
            }
            let _ = self.0.progress_handler(0, None::<fn() -> bool>);
        }
    }
    let mut guard = QueryGuard(db, false);
    let search = fold(options["search"].as_str().unwrap_or(""));
    let indexed_search = search.chars().take(3).count() == 3 && !search.contains('\0') && search_index(db)?;
    db.execute_batch("BEGIN")?;
    guard.1 = true;
    let mut filters = Vec::new();
    let mut bindings: Vec<rusqlite::types::Value> = Vec::new();
    let mut rules = Vec::new();
    if let Some(rule) = options.get("rules").filter(|v| !v.is_null()) {
        rules.push(rule.clone());
    }
    if let Some(id) = options["collection"].as_i64() {
        let saved: Option<Option<String>> =
            db.query_row("SELECT rules FROM collections WHERE id=?", [id], |row| row.get(0)).optional()?;
        match saved {
            None => filters.push("0"),
            Some(Some(text)) => rules.push(serde_json::from_str(&text)?),
            Some(None) => {
                filters.push("p.id IN (SELECT photo_id FROM collection_members WHERE collection_id=?)");
                bindings.push(id.into());
            }
        }
    }
    if indexed_search {
        // MATCH finds literal substrings in the pre-folded keys. SQLite FTS stops at NUL;
        // check the partial NUL index first so the common (zero NUL rows) case avoids UNION ALL.
        let has_nul: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM browser_index WHERE instr(name_key,char(0)) OR instr(keywords_key,char(0)))",
            [],
            |row| row.get(0),
        )?;
        if has_nul {
            filters.push(
                "i.id IN (SELECT rowid FROM browser_text WHERE browser_text MATCH ? UNION ALL
                SELECT id FROM browser_index WHERE instr(name_key,char(0)) OR instr(keywords_key,char(0)))",
            );
        } else {
            filters.push("i.id IN (SELECT rowid FROM browser_text WHERE browser_text MATCH ?)");
        }
        bindings.push(format!("\"{}\"", search.replace('"', "\"\"")).into());
    }
    if !search.is_empty() {
        filters.push("(instr(i.name_key, ?) OR instr(i.keywords_key, ?))");
        bindings.push(search.clone().into());
        bindings.push(search.into());
    }
    if let Some(folder) = options["folder"].as_str().filter(|s| !s.is_empty()) {
        let key = platform.path_key(folder);
        if options["recursive"].as_bool().unwrap_or(true) {
            // Exact folder equality is binary. Descendants follow SQLite's ASCII-only
            // NOCASE even on POSIX, using an index range with a literal path separator.
            let base = key.trim_end_matches(['\\', '/']);
            let prefix = format!("{base}{}", platform.sep());
            let end = format!("{base}{}", if platform.sep() == "/" { '0' } else { ']' });
            filters.push("(i.folder_key=? OR (i.folder_key COLLATE NOCASE >= ? AND i.folder_key COLLATE NOCASE < ?))");
            bindings.extend([key.into(), prefix.into(), end.into()]);
        } else {
            filters.push("i.folder_key=?");
            bindings.push(key.into());
        }
    }
    match options["mode"].as_str() {
        Some("picked") => filters.push("p.flag=1"),
        Some("rejected") => filters.push("p.flag=-1"),
        Some("rated") => filters.push("p.rating>=4"),
        _ => {}
    }
    let sort = match options["sort"].as_str() {
        Some("name") => "i.name_key",
        Some("capture") => "i.capture_key",
        Some("rating") => "p.rating",
        _ => "p.id",
    };
    let direction = if grainy_core::settings::truthy(&options["descending"]) { "DESC" } else { "ASC" };
    rules.retain(|rule| !rule.as_object().is_some_and(|object| object.is_empty()));
    let columns = if rules.is_empty() {
        "p.id,p.stack_id"
    } else {
        "p.id,p.stack_id,p.path,p.name,p.keywords,p.rating,p.flag,p.label,p.virtual_source,p.metadata,p.extras,
         p.imported,i.folder_key,i.name_key,i.keywords_key"
    };
    let where_clause = if filters.is_empty() { String::new() } else { format!("WHERE {}", filters.join(" AND ")) };
    let sql = format!(
        "SELECT {columns} FROM photos p JOIN browser_index i ON i.id=p.id {where_clause}
                       ORDER BY {sort} {direction},p.id {direction}"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut cursor = statement.query(rusqlite::params_from_iter(bindings))?;
    let mut selected: Vec<(i64, Option<i64>)> = Vec::new();
    while let Some(row) = cursor.next()? {
        cancelled(cancel)?;
        if !rules.is_empty() {
            let photo = row_value(row)?;
            let mut valid = true;
            for rule in &rules {
                if !matches(&photo, rule, now, platform)? {
                    valid = false;
                    break;
                }
            }
            if !valid {
                continue;
            }
        }
        selected.push((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?));
    }
    drop(cursor);
    drop(statement);
    let ids = workflow::arrange_stack_pairs(
        &selected,
        options.get("stack_orders").unwrap_or(&json!({})),
        grainy_core::settings::truthy(&options["collapsed"]),
    )?;
    let totals = if has_folder_totals(db)? && folder_totals_ready(db)? {
        "SELECT folder,count FROM browser_folder_totals ORDER BY folder_key"
    } else {
        "SELECT MIN(folder) folder,COUNT(*) count FROM browser_index GROUP BY folder_key"
    };
    let mut total = 0i64;
    let folders = db
        .prepare_cached(totals)?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .map(|row| {
            let (folder, count) = row?;
            total += count;
            Ok(json!({"path": platform.join(&folder, "__count__"), "count": count}))
        })
        .collect::<Result<Vec<_>>>()?;
    let roots = db
        .prepare_cached("SELECT path FROM folder_roots ORDER BY path COLLATE NOCASE")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    cancelled(cancel)?;
    drop(guard);
    Ok(QueryListing { ids, folders, roots, total })
}
/// Port of `library_query.read_page`; keys are decimal photo ids in JSON.
pub fn read_page(path: impl AsRef<Path>, ids: &[i64]) -> Result<Value> {
    if ids.is_empty() {
        return Ok(json!({}));
    }
    let db = connect(path.as_ref())?;
    let mut result = serde_json::Map::new();
    for part in ids.chunks(500) {
        let sql = format!(
            "SELECT id,path,name,rating,flag,label FROM photos WHERE id IN ({})",
            vec!["?"; part.len()].join(",")
        );
        for r in db.prepare(&sql)?.query_map(rusqlite::params_from_iter(part), row_value)? {
            let r = r?;
            result.insert(integer(&r["id"])?.to_string(), r);
        }
    }
    Ok(result.into())
}
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}
fn compare<T: PartialOrd>(a: T, op: &str, b: T, c: Option<T>) -> bool {
    match op {
        "==" => a == b,
        "!=" => a != b,
        ">" => a > b,
        "<" => a < b,
        ">=" => a >= b,
        "<=" => a <= b,
        "in" => a >= b && c.is_some_and(|c| a <= c),
        _ => false,
    }
}
fn extension(platform: Platform, path: &str) -> String {
    let name = platform.name(path);
    name.rsplit_once('.')
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .map(|(_, b)| b.to_lowercase())
        .unwrap_or_default()
}

/// Port of `library.matches`, including nested rules and saved Adobe smart descriptors.
pub fn matches(photo: &Value, rules: &Value, now: NaiveDateTime, platform: Platform) -> Result<bool> {
    matches_depth(photo, rules, now, platform, 0)
}

fn matches_depth(photo: &Value, rules: &Value, now: NaiveDateTime, platform: Platform, depth: usize) -> Result<bool> {
    if depth > 64 {
        return Err(invalid("rule nesting exceeds limit"));
    }
    let i = info(photo)?;
    let mut values = object(photo)?.clone();
    values.extend(object(&i)?.clone());
    let path = string(&photo["path"])?;
    values.insert("extension".into(), extension(platform, path).into());
    values.insert("folder".into(), platform.parent(path).into());
    values.insert("date".into(), i.get("DateTimeOriginal").or_else(|| i.get("date")).cloned().unwrap_or(json!("")));
    for (key, expected) in object(rules)? {
        if expected.is_null() || expected == "" || expected == &json!([]) || expected == &json!({}) {
            continue;
        }
        let valid = match key.as_str() {
            "_adobe_smart" => smart(expected, photo, &i, now, platform, 0)?,
            "any" | "all" => {
                let a = expected.as_array().ok_or_else(|| invalid("compound rules must be an array"))?;
                let mut hits = Vec::new();
                for r in a {
                    hits.push(matches_depth(photo, r, now, platform, depth + 1)?);
                }
                if key == "any" {
                    hits.iter().any(|v| *v)
                } else {
                    hits.iter().all(|v| *v)
                }
            }
            "missing" => {
                // `file_access.access(path) == MISSING`: a stat that fails for any reason but a denied permission
                // (macOS privacy settings), or anything but a regular file. A name too long for the file system
                // is missing on macOS (ENAMETOOLONG) as on Windows.
                let missing = match std::fs::metadata(path) {
                    Err(e) => e.kind() != std::io::ErrorKind::PermissionDenied,
                    Ok(meta) => !meta.is_file(),
                };
                missing == grainy_core::settings::truthy(expected)
            }
            "virtual" => (!photo["virtual_source"].is_null()) == grainy_core::settings::truthy(expected),
            "date_from" | "date_to" => {
                let actual = json::text(&values["date"]).replacen(':', "-", 2).chars().take(10).collect::<String>();
                !actual.is_empty()
                    && if key == "date_from" {
                        actual.as_str() >= string(expected)?
                    } else {
                        actual.as_str() <= string(expected)?
                    }
            }
            "orientation" => {
                let w = number(&i["width"]).unwrap_or(0.0);
                let h = number(&i["height"]).unwrap_or(0.0);
                w != 0.0
                    && h != 0.0
                    && match expected.as_str() {
                        Some("portrait") => w < h,
                        Some("landscape") => w > h,
                        Some("square") => w == h,
                        _ => true,
                    }
            }
            "rating" | "flag" | "label" => values.get(key).is_some_and(|v| json::equivalent(v, expected)),
            k if k.ends_with("_min") || k.ends_with("_max") => {
                let a = number(values.get(&k[..k.len() - 4]).unwrap_or(&json!(0)));
                let b = number(expected);
                match (a, b) {
                    (Some(a), Some(b)) => {
                        if k.ends_with("_min") {
                            a >= b
                        } else {
                            a <= b
                        }
                    }
                    _ => false,
                }
            }
            _ => fold(&json::text(values.get(key).unwrap_or(&json!("")))).contains(&fold(&json::text(expected))),
        };
        if !valid {
            return Ok(false);
        }
    }
    Ok(true)
}
fn parse_date(v: &Value) -> Option<NaiveDateTime> {
    let text = json::text(v);
    let text = if text.as_bytes().get(4) == Some(&b':') { text.replacen(':', "-", 2) } else { text };
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&text) {
        return Some(d.with_timezone(&chrono::Local).naive_local());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(&text, fmt) {
            return Some(d);
        }
    }
    NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0)
}
fn date_match(node: &Value, actual: NaiveDateTime, now: NaiveDateTime) -> Result<bool> {
    let op = string(&node["operation"])?;
    if ["==", "!=", ">", "<", "in"].contains(&op) {
        let a = actual.date().to_string();
        return Ok(compare(a.as_str(), op, string(&node["value"])?, node["value2"].as_str()));
    }
    let today = now.date();
    let n = node["value"].as_i64().unwrap_or(0);
    if !(0..=10000).contains(&n) {
        return Err(invalid("invalid relative date window"));
    }
    let unit = node["value_units"].as_str().unwrap_or("");
    if unit == "hours" {
        let start = now.checked_sub_signed(Delta::hours(n)).ok_or_else(|| invalid("date out of range"))?;
        let found = start <= actual && actual <= now;
        return Ok(if op == "notInLast" { !found } else { found });
    }
    let sub_days = |d: i64| -> Result<NaiveDate> {
        today.checked_sub_signed(Delta::days(d)).ok_or_else(|| invalid("date out of range"))
    };
    let start = match op {
        "today" => today,
        "yesterday" => sub_days(1)?,
        "thisWeek" => sub_days(i64::from(today.weekday().num_days_from_monday()))?,
        "thisMonth" => today.with_day(1).ok_or_else(|| invalid("invalid date"))?,
        "thisYear" => today.with_ordinal(1).ok_or_else(|| invalid("invalid date"))?,
        "inLast" | "notInLast" => match unit {
            "days" => sub_days(n)?,
            "weeks" => today.checked_sub_signed(Delta::weeks(n)).ok_or_else(|| invalid("date out of range"))?,
            "months" | "years" => {
                let months = n * if unit == "years" { 12 } else { 1 };
                today
                    .checked_sub_months(chrono::Months::new(months as u32))
                    .filter(|d| d.year() >= 1)
                    .unwrap_or(NaiveDate::from_ymd_opt(1, 1, 1).ok_or_else(|| invalid("invalid date"))?)
            }
            _ => return Err(invalid("invalid date units")),
        },
        _ => return Err(invalid("invalid date operation")),
    };
    let end = if op == "yesterday" { start } else { today };
    let found = start <= actual.date() && actual.date() <= end;
    Ok(if op == "notInLast" { !found } else { found })
}
fn smart(node: &Value, p: &Value, i: &Value, now: NaiveDateTime, platform: Platform, depth: usize) -> Result<bool> {
    if depth > 24 {
        return Err(invalid("smart rule nesting exceeds 24"));
    }
    if let Some(mode) = node["combine"].as_str() {
        let children = node["children"].as_array().ok_or_else(|| invalid("missing smart children"))?;
        let mut hits = Vec::new();
        for n in children {
            hits.push(smart(n, p, i, now, platform, depth + 1)?);
        }
        return Ok(match mode {
            "union" => hits.iter().any(|v| *v),
            "exclude" => !hits.iter().any(|v| *v),
            _ => hits.iter().all(|v| *v),
        });
    }
    let field = string(&node["criteria"])?;
    let op = string(&node["operation"])?;
    let expected = &node["value"];
    let path = string(&p["path"])?;
    let mut values = object(i)?.clone();
    values.extend(object(p)?.clone());
    values.insert("filename".into(), platform.name(path).into());
    values.insert("folder".into(), platform.parent(path).into());
    values.insert("copyname".into(), i.get("_copy_name").cloned().unwrap_or(json!("")));
    let numeric = match field {
        "rating" => Some("rating"),
        "pick" => Some("flag"),
        "isoSpeedRating" => Some("iso"),
        _ => None,
    };
    if let Some(key) = numeric {
        return Ok(match (values.get(key).and_then(number), number(expected)) {
            (Some(a), Some(b)) => a.is_finite() && compare(a, op, b, number(&node["value2"])),
            _ => false,
        });
    }
    let text_key = match field {
        "filename" | "copyname" | "folder" | "title" | "caption" | "keywords" | "camera" | "lens" | "country"
        | "state" | "city" | "location" | "creator" => Some(field),
        "labelText" => Some("label"),
        "cameraSN" => Some("serial"),
        "jobIdentifier" => Some("job"),
        _ => None,
    };
    if let Some(key) = text_key {
        let actual =
            fold(&values.get(key).filter(|v| grainy_core::settings::truthy(v)).map(json::text).unwrap_or_default());
        if op == "empty" {
            return Ok(actual.trim().is_empty());
        }
        if op == "notEmpty" {
            return Ok(!actual.trim().is_empty());
        }
        let mut expected = fold(string(expected)?);
        if field == "labelText" {
            expected = match expected.as_str() {
                "red" => "빨강",
                "yellow" => "노랑",
                "green" => "초록",
                "blue" => "파랑",
                "purple" => "보라",
                _ => &expected,
            }
            .into();
        }
        if op == "==" || op == "!=" {
            return Ok(compare(actual.as_str(), op, expected.as_str(), None));
        }
        if op == "beginsWith" {
            return Ok(actual.starts_with(&expected));
        }
        if op == "endsWith" {
            return Ok(actual.ends_with(&expected));
        }
        let words =
            expected.split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty()).collect::<Vec<_>>();
        if words.is_empty() {
            return Ok(false);
        }
        let hits = words
            .iter()
            .map(|word| {
                if op == "words" {
                    actual.match_indices(word).any(|(idx, matched)| {
                        let before = actual[..idx].chars().next_back();
                        let after = actual[idx + matched.len()..].chars().next();
                        !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                            && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
                    })
                } else {
                    actual.contains(word)
                }
            })
            .collect::<Vec<_>>();
        return Ok(match op {
            "words" | "all" => hits.iter().all(|v| *v),
            "noneOf" => !hits.iter().any(|v| *v),
            _ => hits.iter().any(|v| *v),
        });
    }
    if field == "captureTime" || field == "touchTime" {
        let date = if field == "captureTime" {
            i.get("DateTimeOriginal").or_else(|| i.get("date"))
        } else {
            i.get("_last_edit_time")
        };
        return date.and_then(parse_date).map(|d| date_match(node, d, now)).unwrap_or(Ok(false));
    }
    if field == "labelColor" {
        let labels = ["", "빨강", "노랑", "초록", "파랑", "보라"];
        let label = p["label"].as_str().unwrap_or("");
        let found = if expected == "custom" {
            !labels.contains(&label)
        } else {
            let index = expected.as_u64().unwrap_or(0) as usize;
            label == *labels.get(index).ok_or_else(|| invalid("invalid label color"))?
        };
        return Ok(if op == "==" { found } else { !found });
    }
    if field == "hasGPSData" {
        let found = number(&i["latitude"]).is_some_and(|v| (-90.0..=90.0).contains(&v))
            && number(&i["longitude"]).is_some_and(|v| (-180.0..=180.0).contains(&v));
        return Ok(if op == "isTrue" { found } else { !found });
    }
    if field == "fileFormat" {
        let ext = extension(platform, path);
        let actual = if ext == "dng" {
            "DNG".into()
        } else if ["arw", "cr2", "cr3", "nef", "nrw", "raf", "rw2", "orf", "pef", "srw", "3fr", "iiq", "kdc", "mos"]
            .contains(&ext.as_str())
        {
            "RAW".into()
        } else if ["mp4", "mov", "avi", "mkv", "m4v"].contains(&ext.as_str()) {
            "VIDEO".into()
        } else {
            match ext.as_str() {
                "jpg" | "jpeg" => "JPG".into(),
                "tif" | "tiff" => "TIFF".into(),
                _ => ext.to_uppercase(),
            }
        };
        return Ok(compare(actual.as_str(), op, string(expected)?, None));
    }
    Ok(false)
}
