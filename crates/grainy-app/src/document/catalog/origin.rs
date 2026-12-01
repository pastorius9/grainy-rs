//! Resolve the Develop starting point of a RAW photo purely from its stored camera information,
//! recorded rule names and current RAW default rules. Never store a duplicate copy in the library,
//! and never read a RAW file on the interface thread.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::*;
use grainy_raw::raw_defaults;

/// Maximum time a reset waits for an unresponsive original file before cancelling.
pub(crate) const RESET_TIMEOUT: Duration = Duration::from_secs(10);
/// Small fixed worker count so one hung drive never delays other photos and stuck threads never pile up.
pub(crate) const POOL_THREADS: usize = 4;
/// Upper bound on queued background DNG probes so stuck readers never grow the queue without limit.
pub(crate) const QUEUE_CAPACITY: usize = 64;

pub(crate) type OriginWaker = Arc<dyn Fn() + Send + Sync>;
pub(crate) type MonoClock = Arc<dyn Fn() -> Instant + Send + Sync>;
#[cfg(test)]
pub(crate) type DngProber = Arc<dyn Fn(&Path) -> DngKind + Send + Sync>;

pub(crate) fn system_clock() -> MonoClock {
    Arc::new(Instant::now)
}

/// Whether a DNG file is linear or mosaic, when not stored in `photos.metadata`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DngKind {
    /// Background read or preview decode has not reported yet.
    Pending,
    /// Identified from the DNG header (`true` = linear DNG, `false` = mosaic DNG).
    Known(bool),
    /// The original file is missing on disk.
    Missing,
    /// The original file exists on disk, but its DNG header could not be read.
    Unreadable,
}

pub(crate) type Fingerprint = (u64, u64);

#[derive(Clone, Copy, Debug)]
pub(crate) struct ProbeResult {
    pub(crate) kind: DngKind,
    pub(crate) finished_at: Instant,
    pub(crate) observed_fingerprint: Option<Fingerprint>,
}

fn dng_cache() -> &'static Mutex<HashMap<(PathBuf, Fingerprint), bool>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, Fingerprint), bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn fingerprint_of_map(info: &Map<String, Value>) -> Option<Fingerprint> {
    let fp = info.get("file_fingerprint")?;
    Some((fp.get("size")?.as_u64()?, fp.get("mtime_ns")?.as_u64()?))
}

pub(crate) fn fingerprint_of(info: &Value) -> Option<Fingerprint> {
    fingerprint_of_map(info.as_object()?)
}

/// Reads the current on-disk `(size, mtime_ns)` fingerprint. Must ONLY be called on background threads.
pub(crate) fn file_fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as u64;
    Some((meta.len(), mtime_ns))
}

pub(crate) fn remember_dng_linear(path: &Path, fingerprint: Option<Fingerprint>, linear: bool) {
    let Some(fingerprint) = fingerprint else { return };
    let mut cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 4096 {
        cache.clear();
    }
    cache.insert((path.to_path_buf(), fingerprint), linear);
}

pub(crate) fn cached_dng_linear(path: &Path, fingerprint: Option<Fingerprint>) -> Option<bool> {
    let fingerprint = fingerprint?;
    let cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.get(&(path.to_path_buf(), fingerprint)).copied()
}

/// Drops any cached linear/mosaic entries recorded for `path` (e.g. after file replacement or relink).
pub(crate) fn forget_dng_path(path: &Path) {
    let mut cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|(p, _), _| p != path);
}

pub(crate) fn is_dng_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

/// Whether `incoming` metadata describes the exact same underlying file as `existing` metadata.
/// A changed `file_fingerprint` (size or mtime) or changed file `format` means the file was replaced or relinked.
pub(crate) fn same_file_metadata(existing: &Map<String, Value>, incoming: &Map<String, Value>) -> bool {
    let old_fp = fingerprint_of_map(existing);
    let new_fp = fingerprint_of_map(incoming);
    match (old_fp, new_fp) {
        (Some(a), Some(b)) if a != b => return false,
        (Some(_), None) | (None, Some(_)) => return false,
        _ => {}
    }
    !matches!(
        (existing.get("format").and_then(Value::as_str), incoming.get("format").and_then(Value::as_str)),
        (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b)
    )
}

fn probe_dng_file(path: &Path) -> DngKind {
    match raw_defaults::dng_linear_kind(path) {
        Some(linear) => DngKind::Known(linear),
        None => match std::fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DngKind::Missing,
            _ if !path.exists() => DngKind::Missing,
            _ => DngKind::Unreadable,
        },
    }
}

struct ProbeJob {
    path: PathBuf,
    fingerprint: Option<Fingerprint>,
    slot: Weak<OnceLock<ProbeResult>>,
    waker: Option<OriginWaker>,
}

struct PoolState {
    queue: Mutex<VecDeque<ProbeJob>>,
    available: Condvar,
    closed: AtomicBool,
    capacity: usize,
}

/// Fixed-size worker pool with a bounded queue for background DNG header reads.
pub(crate) struct DngProbePool {
    state: Arc<PoolState>,
}

impl std::fmt::Debug for DngProbePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DngProbePool").field("capacity", &self.state.capacity).finish()
    }
}

impl Drop for DngProbePool {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Release);
        self.state.available.notify_all();
    }
}

impl DngProbePool {
    fn spawn(
        threads: usize,
        capacity: usize,
        clock: MonoClock,
        prober: Arc<dyn Fn(&Path) -> DngKind + Send + Sync>,
    ) -> Arc<Self> {
        let state = Arc::new(PoolState {
            queue: Mutex::new(VecDeque::with_capacity(capacity.min(64))),
            available: Condvar::new(),
            closed: AtomicBool::new(false),
            capacity: capacity.max(1),
        });
        for index in 0..threads.max(1) {
            let worker_state = Arc::clone(&state);
            let worker_prober = Arc::clone(&prober);
            let worker_clock = Arc::clone(&clock);
            let _ = std::thread::Builder::new().name(format!("raw-import-kind-{index}")).spawn(move || {
                loop {
                    let job = {
                        let mut queue = worker_state.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if let Some(job) = queue.pop_front() {
                                break job;
                            }
                            if worker_state.closed.load(Ordering::Acquire) {
                                return;
                            }
                            queue =
                                worker_state.available.wait(queue).unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };
                    let Some(result) = job.slot.upgrade() else { continue };
                    if result.get().is_some() {
                        continue;
                    }
                    let kind = (worker_prober)(&job.path);
                    let observed_fingerprint =
                        if matches!(kind, DngKind::Known(_)) { file_fingerprint(&job.path) } else { None };
                    if let DngKind::Known(is_linear) = kind {
                        // Cache under the actual observed fingerprint when available so a replaced file
                        // never poisons the old fingerprint's entry.
                        remember_dng_linear(&job.path, observed_fingerprint.or(job.fingerprint), is_linear);
                    }
                    let finished_at = (worker_clock)();
                    if result.set(ProbeResult { kind, finished_at, observed_fingerprint }).is_ok() {
                        if let Some(waker) = &job.waker {
                            waker();
                        }
                    }
                }
            });
        }
        Arc::new(Self { state })
    }

    pub(crate) fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<DngProbePool>> = OnceLock::new();
        Arc::clone(
            GLOBAL.get_or_init(|| Self::spawn(POOL_THREADS, QUEUE_CAPACITY, system_clock(), Arc::new(probe_dng_file))),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_prober(threads: usize, capacity: usize, clock: MonoClock, prober: DngProber) -> Arc<Self> {
        Self::spawn(threads, capacity, clock, prober)
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.state.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    fn enqueue(
        &self,
        path: PathBuf,
        fingerprint: Option<Fingerprint>,
        waker: Option<OriginWaker>,
    ) -> Arc<OnceLock<ProbeResult>> {
        let slot = Arc::new(OnceLock::new());
        let mut queue = self.state.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Prune dropped or already-resolved jobs so cancelled requests never occupy bounded queue space.
        queue.retain(|job| job.slot.upgrade().is_some_and(|s| s.get().is_none()));
        if queue.len() < self.state.capacity {
            queue.push_back(ProbeJob { path, fingerprint, slot: Arc::downgrade(&slot), waker });
            self.state.available.notify_one();
        }
        slot
    }
}

/// Asynchronous DNG kind lookup for legacy rows that lack `linear_raw` in their stored camera info.
/// A small fixed worker pool keeps slow drives off both the UI thread and the image-processing pool.
/// Dropped requests skip queued disk reads.
#[derive(Clone)]
pub(crate) struct DngExposure {
    path: PathBuf,
    fingerprint: Option<Fingerprint>,
    kind: Arc<OnceLock<ProbeResult>>,
    #[cfg(test)]
    legacy_slot: Option<Arc<OnceLock<DngKind>>>,
    settled: bool,
    linear: f64,
    mosaic: f64,
    pool: Arc<DngProbePool>,
    waker: Option<OriginWaker>,
    clock: MonoClock,
}

impl std::fmt::Debug for DngExposure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DngExposure")
            .field("path", &self.path)
            .field("fingerprint", &self.fingerprint)
            .field("state", &self.state())
            .field("linear", &self.linear)
            .field("mosaic", &self.mosaic)
            .finish()
    }
}

impl DngExposure {
    pub(crate) fn probe_on(
        pool: Arc<DngProbePool>,
        clock: MonoClock,
        waker: Option<OriginWaker>,
        path: &Path,
        fingerprint: Option<Fingerprint>,
        linear: f64,
        mosaic: f64,
    ) -> Self {
        let kind = pool.enqueue(path.to_owned(), fingerprint, waker.clone());
        Self {
            path: path.to_owned(),
            fingerprint,
            kind,
            #[cfg(test)]
            legacy_slot: None,
            settled: false,
            linear,
            mosaic,
            pool,
            waker,
            clock,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_slot(path: PathBuf, kind: Arc<OnceLock<DngKind>>, linear: f64, mosaic: f64) -> Self {
        Self {
            path,
            fingerprint: None,
            kind: Arc::new(OnceLock::new()),
            legacy_slot: Some(kind),
            settled: false,
            linear,
            mosaic,
            pool: DngProbePool::global(),
            waker: None,
            clock: system_clock(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn state(&self) -> DngKind {
        if let Some(res) = self.kind.get() {
            return res.kind;
        }
        #[cfg(test)]
        if let Some(slot) = &self.legacy_slot {
            if let Some(kind) = slot.get().copied() {
                return kind;
            }
        }
        DngKind::Pending
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.state() == DngKind::Pending
    }

    pub(crate) fn needs_poll(&self) -> bool {
        !self.settled && !self.is_pending()
    }

    pub(crate) fn mark_settled(&mut self) {
        self.settled = true;
    }

    pub(crate) fn exposure_for(&self, linear: bool) -> f64 {
        if linear { self.linear } else { self.mosaic }
    }

    pub(crate) fn finished_at(&self) -> Option<Instant> {
        self.kind.get().map(|r| r.finished_at)
    }

    pub(crate) fn observed_fingerprint(&self) -> Option<Fingerprint> {
        self.kind.get().and_then(|r| r.observed_fingerprint)
    }

    pub(crate) fn exposure(&self) -> Option<f64> {
        match self.state() {
            DngKind::Known(true) => Some(self.linear),
            DngKind::Known(false) => Some(self.mosaic),
            DngKind::Pending | DngKind::Missing | DngKind::Unreadable => None,
        }
    }

    pub(crate) fn resolve_known(&self, linear: bool) {
        remember_dng_linear(&self.path, self.fingerprint, linear);
        let finished_at = (self.clock)();
        let res = ProbeResult { kind: DngKind::Known(linear), finished_at, observed_fingerprint: self.fingerprint };
        if self.kind.set(res).is_ok() {
            if let Some(waker) = &self.waker {
                waker();
            }
        }
    }

    pub(crate) fn reprobe(&self) -> Self {
        Self::probe_on(
            Arc::clone(&self.pool),
            Arc::clone(&self.clock),
            self.waker.clone(),
            &self.path,
            self.fingerprint,
            self.linear,
            self.mosaic,
        )
    }
}

pub(super) struct Start {
    pub settings: Settings,
    pub pending: Option<DngExposure>,
}

const RULE_NOTE_PREFIX: &str = "RAW 기본값: ";

fn resolve_for_info(info: &Value, path: &Path, rules: &[Value], force_enabled: bool) -> Result<Settings, String> {
    let run = |rules: &[Value]| raw_defaults::resolve(info, rules, Some(path), None).map_err(err);
    if rules.is_empty() {
        return run(&[]).map(|(settings, _)| settings);
    }
    if !force_enabled {
        return run(rules).or_else(|_| run(&[])).map(|(settings, _)| settings);
    }
    // Prefer an enabled matching rule when names collide; otherwise honor the named rule
    // even if it was later turned off for future imports, because it still exists.
    if let Ok((settings, notes)) = run(rules) {
        if notes.iter().any(|note| note.starts_with(RULE_NOTE_PREFIX)) {
            return Ok(settings);
        }
    }
    let forced: Vec<Value> = rules
        .iter()
        .cloned()
        .map(|mut rule| {
            rule["enabled"] = true.into();
            rule
        })
        .collect();
    run(&forced).or_else(|_| run(&[])).map(|(settings, _)| settings)
}

#[cfg(test)]
pub(super) fn read(catalog: &Catalog, row: &Value) -> Result<Option<Start>, String> {
    read_with(catalog, row, &DngProbePool::global(), &system_clock(), None)
}

pub(super) fn read_with(
    catalog: &Catalog,
    row: &Value,
    pool: &Arc<DngProbePool>,
    clock: &MonoClock,
    waker: Option<OriginWaker>,
) -> Result<Option<Start>, String> {
    let path = Path::new(row["path"].as_str().unwrap_or_default());
    if !crate::commands::raw::is_raw_path(path) {
        return Ok(None);
    }
    let info = &row["info"];
    let notes = info["raw_default_applied"].as_array();
    let (rules, force_enabled) = match notes {
        Some(notes) => {
            let named = notes.iter().any(|n| n.as_str().is_some_and(|s| s.starts_with(RULE_NOTE_PREFIX)));
            if !named {
                (Vec::new(), false)
            } else {
                let saved = catalog.preference("raw_defaults_v1", Value::Null).map_err(err)?;
                let matched: Vec<Value> = saved
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|rule| {
                        let note = format!("{RULE_NOTE_PREFIX}{}", rule["name"].as_str().unwrap_or_default());
                        notes.iter().any(|n| n.as_str() == Some(note.as_str()))
                    })
                    .cloned()
                    .collect();
                (matched, true)
            }
        }
        None => {
            // No `raw_default_applied` record (e.g. opened by an older build whose metadata refresh
            // cleared it, or imported from Lightroom): match the import code's current enabled rules.
            let saved = catalog.preference("raw_defaults_v1", Value::Null).map_err(err)?;
            (saved.as_array().cloned().unwrap_or_default(), false)
        }
    };

    let resolve = |info: &Value| resolve_for_info(info, path, &rules, force_enabled);
    let is_dng = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"));
    if !is_dng || info.get("linear_raw").and_then(Value::as_bool).is_some() {
        return Ok(Some(Start { settings: resolve(info)?, pending: None }));
    }

    let mosaic = resolve(info)?;
    let mut linear_info = info.clone();
    linear_info["linear_raw"] = true.into();
    let linear = resolve(&linear_info)?;
    if crate::state::settings_eq(&mosaic, &linear) {
        return Ok(Some(Start { settings: mosaic, pending: None }));
    }

    let fingerprint = fingerprint_of(info);
    if let Some(is_linear) = cached_dng_linear(path, fingerprint) {
        return Ok(Some(Start { settings: if is_linear { linear } else { mosaic }, pending: None }));
    }
    let probe = DngExposure::probe_on(
        Arc::clone(pool),
        Arc::clone(clock),
        waker,
        path,
        fingerprint,
        linear.f64("exposure"),
        mosaic.f64("exposure"),
    );
    Ok(Some(Start { settings: mosaic, pending: Some(probe) }))
}

/// Plain error message when a RAW photo's unknown DNG kind cannot be read from disk.
pub(crate) fn unavailable_message(kind: DngKind) -> &'static str {
    match kind {
        DngKind::Missing => "원본 파일이 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
        _ => "원본 파일을 읽을 수 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
    }
}
