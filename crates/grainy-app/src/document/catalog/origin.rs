//! Resolve the Develop starting point of a RAW photo purely from its stored camera information,
//! recorded rule names and current RAW default rules. Never store a duplicate copy in the library,
//! and never read a RAW file on the interface thread.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::*;
use grainy_raw::raw_defaults;

/// Maximum time a read may run (or a queue may make zero progress) before a waiting reset fails.
pub(crate) const RESET_TIMEOUT: Duration = Duration::from_secs(10);
/// Small fixed worker count so one hung drive never delays other photos and stuck threads never pile up.
pub(crate) const POOL_THREADS: usize = 4;
/// Maximum concurrent reads allowed on a single drive/volume root so one hung drive always leaves
/// free reader threads for other drives.
pub(crate) const MAX_RUNNING_PER_DRIVE: usize = 2;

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

/// Returns the stored `(size, mtime_ns)` fingerprint only when its recorded `path` (if any) matches
/// `path`. After a relink, the stored `file_fingerprint` keeps the original path (as in 0.7.0 for
/// offline previews and folder recovery), so callers probing or caching the new path must not treat
/// the old path's fingerprint as belonging to `path`.
pub(crate) fn fingerprint_for_path_map(info: &Map<String, Value>, path: &Path) -> Option<Fingerprint> {
    let fp = info.get("file_fingerprint")?;
    if let Some(recorded) = fp.get("path").and_then(Value::as_str) {
        let p = grainy_catalog::folders::Platform::native();
        if p.path_key(recorded) != p.path_key(&path.to_string_lossy()) {
            return None;
        }
    }
    Some((fp.get("size")?.as_u64()?, fp.get("mtime_ns")?.as_u64()?))
}

pub(crate) fn fingerprint_for_path(info: &Value, path: &Path) -> Option<Fingerprint> {
    fingerprint_for_path_map(info.as_object()?, path)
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
    if cache.is_empty() {
        return;
    }
    let key = grainy_catalog::folders::Platform::native().path_key(&path.to_string_lossy());
    cache.retain(|(p, _), _| grainy_catalog::folders::Platform::native().path_key(&p.to_string_lossy()) != key);
}

/// Drops any cached linear/mosaic entries matching any path in `paths` under a single lock acquisition.
pub(crate) fn forget_dng_paths(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let mut cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.is_empty() {
        return;
    }
    let p = grainy_catalog::folders::Platform::native();
    let keys: std::collections::HashSet<String> = paths.iter().map(|path| p.path_key(&path.to_string_lossy())).collect();
    cache.retain(|(cached, _), _| !keys.contains(&p.path_key(&cached.to_string_lossy())));
}

/// Clears all cached linear/mosaic entries (e.g. when restoring a catalog backup).
pub(crate) fn clear_dng_cache() {
    let mut cache = dng_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.clear();
}

pub(crate) fn is_dng_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

/// Whether `incoming` metadata describes the exact same underlying file as `existing` metadata.
/// A changed `file_fingerprint` (path, size or mtime) or changed file `format` means the file was
/// replaced or relinked.
pub(crate) fn same_file_metadata(existing: &Map<String, Value>, incoming: &Map<String, Value>) -> bool {
    let old_fp = fingerprint_of_map(existing);
    let new_fp = fingerprint_of_map(incoming);
    match (old_fp, new_fp) {
        (Some(a), Some(b)) if a != b => return false,
        (Some(_), None) | (None, Some(_)) => return false,
        _ => {}
    }
    if let (Some(old_path), Some(new_path)) = (
        existing.get("file_fingerprint").and_then(|v| v.get("path")).and_then(Value::as_str),
        incoming.get("file_fingerprint").and_then(|v| v.get("path")).and_then(Value::as_str),
    ) {
        let p = grainy_catalog::folders::Platform::native();
        if p.path_key(old_path) != p.path_key(new_path) {
            return false;
        }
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

/// Lexical drive or volume root key for per-drive concurrency limiting without touching the disk.
pub(crate) fn drive_key(path: &Path) -> String {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("disk:{}", (letter as char).to_ascii_uppercase())
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                format!(
                    "unc:\\\\{}\\{}",
                    server.to_string_lossy().to_ascii_lowercase(),
                    share.to_string_lossy().to_ascii_lowercase()
                )
            }
            Prefix::DeviceNS(name) | Prefix::Verbatim(name) => {
                format!("prefix:{}", name.to_string_lossy().to_ascii_lowercase())
            }
        },
        Some(Component::RootDir) => match (components.next(), components.next(), components.next()) {
            (Some(Component::Normal(first)), Some(Component::Normal(vol)), _)
                if first.eq_ignore_ascii_case("Volumes")
                    || first.eq_ignore_ascii_case("mnt")
                    || first.eq_ignore_ascii_case("Network") =>
            {
                format!("/{}/{}", first.to_string_lossy(), vol.to_string_lossy())
            }
            (Some(Component::Normal(first)), Some(Component::Normal(user)), Some(Component::Normal(vol)))
                if first.eq_ignore_ascii_case("media") =>
            {
                format!("/media/{}/{}", user.to_string_lossy(), vol.to_string_lossy())
            }
            _ => "/".to_owned(),
        },
        _ => "relative".to_owned(),
    }
}

fn path_dedup_key(path: &Path) -> String {
    grainy_catalog::folders::Platform::native().path_key(&path.to_string_lossy())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbePriority {
    High,
    Normal,
}

struct ProbeTask {
    path: PathBuf,
    path_key: String,
    drive: String,
    fingerprint: Option<Fingerprint>,
    /// `(started_at, pool_last_finish_before_start)`, set once a worker thread begins reading this file.
    started: OnceLock<(Instant, Option<Instant>)>,
    result: OnceLock<ProbeResult>,
    wakers: Mutex<Vec<OriginWaker>>,
}

impl ProbeTask {
    fn add_waker(&self, waker: OriginWaker) {
        let mut wakers = self.wakers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !wakers.iter().any(|existing| Arc::ptr_eq(existing, &waker)) {
            wakers.push(waker);
        }
    }

    fn wake_all(&self) {
        let wakers: Vec<OriginWaker> =
            self.wakers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        for waker in wakers {
            waker();
        }
    }
}

struct PoolInner {
    high_queue: VecDeque<Weak<ProbeTask>>,
    normal_queue: VecDeque<Weak<ProbeTask>>,
    active: HashMap<String, Weak<ProbeTask>>,
    running_by_drive: HashMap<String, usize>,
    last_finish: Option<Instant>,
    dead_since_prune: usize,
    closed: bool,
}

impl PoolInner {
    fn prune_queues(&mut self) {
        let live = |w: &Weak<ProbeTask>| w.upgrade().is_some_and(|t| t.result.get().is_none() && t.started.get().is_none());
        self.high_queue.retain(live);
        self.normal_queue.retain(live);
        self.active.retain(|_, w| w.upgrade().is_some_and(|t| t.result.get().is_none()));
        self.dead_since_prune = 0;
    }

    fn pop_eligible(
        queue: &mut VecDeque<Weak<ProbeTask>>,
        running_by_drive: &HashMap<String, usize>,
        max_per_drive: usize,
    ) -> Option<Arc<ProbeTask>> {
        let mut index = 0;
        while index < queue.len() {
            let Some(task) = queue[index].upgrade() else {
                queue.remove(index);
                continue;
            };
            if task.result.get().is_some() || task.started.get().is_some() {
                queue.remove(index);
                continue;
            }
            let running = running_by_drive.get(&task.drive).copied().unwrap_or(0);
            if running < max_per_drive {
                queue.remove(index);
                return Some(task);
            }
            index += 1;
        }
        None
    }
}

struct PoolState {
    inner: Mutex<PoolInner>,
    available: Condvar,
    max_per_drive: usize,
}

/// Fixed-size worker pool for background DNG header reads.
/// Deduplicates requests for the same file, prioritizes the open photo's light ahead of batch resets,
/// limits running reads per drive/volume so one hung drive cannot block other drives, and removes
/// cancelled or dropped requests so only wanted work stays queued.
pub(crate) struct DngProbePool {
    state: Arc<PoolState>,
}

impl std::fmt::Debug for DngProbePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DngProbePool").field("max_per_drive", &self.state.max_per_drive).finish()
    }
}

impl Drop for DngProbePool {
    fn drop(&mut self) {
        {
            let mut inner = self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.closed = true;
        }
        self.state.available.notify_all();
    }
}

impl DngProbePool {
    fn spawn(
        threads: usize,
        clock: MonoClock,
        prober: Arc<dyn Fn(&Path) -> DngKind + Send + Sync>,
    ) -> Arc<Self> {
        let state = Arc::new(PoolState {
            inner: Mutex::new(PoolInner {
                high_queue: VecDeque::new(),
                normal_queue: VecDeque::new(),
                active: HashMap::new(),
                running_by_drive: HashMap::new(),
                last_finish: None,
                dead_since_prune: 0,
                closed: false,
            }),
            available: Condvar::new(),
            max_per_drive: MAX_RUNNING_PER_DRIVE,
        });
        for index in 0..threads.max(1) {
            let worker_state = Arc::clone(&state);
            let worker_prober = Arc::clone(&prober);
            let worker_clock = Arc::clone(&clock);
            let _ = std::thread::Builder::new().name(format!("raw-import-kind-{index}")).spawn(move || {
                loop {
                    let task = {
                        let mut inner = worker_state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            let guard = &mut *inner;
                            let next = PoolInner::pop_eligible(
                                &mut guard.high_queue,
                                &guard.running_by_drive,
                                worker_state.max_per_drive,
                            )
                            .or_else(|| {
                                PoolInner::pop_eligible(
                                    &mut guard.normal_queue,
                                    &guard.running_by_drive,
                                    worker_state.max_per_drive,
                                )
                            });
                            if let Some(task) = next {
                                let started_at = (worker_clock)();
                                let last_finish_before = inner.last_finish;
                                let _ = task.started.set((started_at, last_finish_before));
                                *inner.running_by_drive.entry(task.drive.clone()).or_insert(0) += 1;
                                break task;
                            }
                            if inner.closed {
                                return;
                            }
                            inner = worker_state
                                .available
                                .wait(inner)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };
                    if task.result.get().is_none() {
                        let fp_before = file_fingerprint(&task.path);
                        let kind = (worker_prober)(&task.path);
                        let fp_after =
                            if matches!(kind, DngKind::Known(_)) { file_fingerprint(&task.path) } else { None };
                        let observed_fingerprint = if fp_before == fp_after { fp_after } else { None };
                        if let DngKind::Known(is_linear) = kind {
                            // Cache under the actual observed fingerprint when stable so a replaced file
                            // never poisons the old fingerprint's entry.
                            remember_dng_linear(&task.path, observed_fingerprint.or(task.fingerprint), is_linear);
                        }
                        let finished_at = (worker_clock)();
                        let wrote =
                            task.result.set(ProbeResult { kind, finished_at, observed_fingerprint }).is_ok();
                        {
                            let mut inner =
                                worker_state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(count) = inner.running_by_drive.get_mut(&task.drive) {
                                *count = count.saturating_sub(1);
                                if *count == 0 {
                                    inner.running_by_drive.remove(&task.drive);
                                }
                            }
                            if inner.active.get(&task.path_key).is_some_and(|w| w.ptr_eq(&Arc::downgrade(&task))) {
                                inner.active.remove(&task.path_key);
                            }
                            inner.last_finish = Some(match inner.last_finish {
                                Some(prev) => prev.max(finished_at),
                                None => finished_at,
                            });
                        }
                        worker_state.available.notify_all();
                        if wrote {
                            task.wake_all();
                        }
                    } else {
                        let mut inner =
                            worker_state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(count) = inner.running_by_drive.get_mut(&task.drive) {
                            *count = count.saturating_sub(1);
                            if *count == 0 {
                                inner.running_by_drive.remove(&task.drive);
                            }
                        }
                        if inner.active.get(&task.path_key).is_some_and(|w| w.ptr_eq(&Arc::downgrade(&task))) {
                            inner.active.remove(&task.path_key);
                        }
                        worker_state.available.notify_all();
                    }
                }
            });
        }
        Arc::new(Self { state })
    }

    pub(crate) fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<DngProbePool>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Self::spawn(POOL_THREADS, system_clock(), Arc::new(probe_dng_file))))
    }

    #[cfg(test)]
    pub(crate) fn with_prober(threads: usize, _capacity: usize, clock: MonoClock, prober: DngProber) -> Arc<Self> {
        Self::spawn(threads, clock, prober)
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        let mut inner = self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.prune_queues();
        inner.high_queue.len() + inner.normal_queue.len()
    }

    pub(crate) fn last_finish(&self) -> Option<Instant> {
        self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last_finish
    }

    pub(crate) fn prune(&self) {
        let mut inner = self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.prune_queues();
    }

    fn note_dropped(&self, path_key: &str) {
        let mut inner = self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.active.get(path_key).is_some_and(|w| w.strong_count() == 0) {
            inner.active.remove(path_key);
        }
        inner.dead_since_prune += 1;
        if inner.dead_since_prune >= 32 {
            inner.prune_queues();
        }
    }

    fn enqueue(
        &self,
        path: PathBuf,
        fingerprint: Option<Fingerprint>,
        priority: ProbePriority,
        waker: Option<OriginWaker>,
    ) -> Arc<ProbeTask> {
        let path_key = path_dedup_key(&path);
        let mut inner = self.state.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = inner.active.get(&path_key).and_then(Weak::upgrade) {
            if existing.result.get().is_none() {
                if let Some(w) = waker {
                    existing.add_waker(w);
                }
                if priority == ProbePriority::High && existing.started.get().is_none() {
                    let weak = Arc::downgrade(&existing);
                    inner.normal_queue.retain(|w| !w.ptr_eq(&weak));
                    if !inner.high_queue.iter().any(|w| w.ptr_eq(&weak)) {
                        inner.high_queue.push_back(weak);
                    }
                    self.state.available.notify_one();
                }
                return existing;
            }
        }
        let wakers = waker.into_iter().collect();
        let task = Arc::new(ProbeTask {
            drive: drive_key(&path),
            path,
            path_key: path_key.clone(),
            fingerprint,
            started: OnceLock::new(),
            result: OnceLock::new(),
            wakers: Mutex::new(wakers),
        });
        let weak = Arc::downgrade(&task);
        inner.active.insert(path_key, weak.clone());
        match priority {
            ProbePriority::High => inner.high_queue.push_back(weak),
            ProbePriority::Normal => inner.normal_queue.push_back(weak),
        }
        self.state.available.notify_one();
        task
    }
}

/// Asynchronous DNG kind lookup for legacy rows that lack `linear_raw` in their stored camera info.
/// A small fixed worker pool keeps slow drives off both the UI thread and the image-processing pool.
/// Dropped requests skip queued disk reads and are removed from the pool.
pub(crate) struct DngExposure {
    path: PathBuf,
    fingerprint: Option<Fingerprint>,
    task: Option<Arc<ProbeTask>>,
    #[cfg(test)]
    legacy_slot: Option<Arc<OnceLock<DngKind>>>,
    settled: bool,
    linear: f64,
    mosaic: f64,
    pool: Arc<DngProbePool>,
    waker: Option<OriginWaker>,
    clock: MonoClock,
}

impl Clone for DngExposure {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            fingerprint: self.fingerprint,
            task: self.task.clone(),
            #[cfg(test)]
            legacy_slot: self.legacy_slot.clone(),
            settled: self.settled,
            linear: self.linear,
            mosaic: self.mosaic,
            pool: Arc::clone(&self.pool),
            waker: self.waker.clone(),
            clock: Arc::clone(&self.clock),
        }
    }
}

impl Drop for DngExposure {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let key = task.path_key.clone();
            let last = Arc::strong_count(&task) == 1 && task.result.get().is_none();
            drop(task);
            if last {
                self.pool.note_dropped(&key);
            }
        }
    }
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn probe_on(
        pool: Arc<DngProbePool>,
        clock: MonoClock,
        waker: Option<OriginWaker>,
        path: &Path,
        fingerprint: Option<Fingerprint>,
        linear: f64,
        mosaic: f64,
        priority: ProbePriority,
    ) -> Self {
        let task = pool.enqueue(path.to_owned(), fingerprint, priority, waker.clone());
        Self {
            path: path.to_owned(),
            fingerprint,
            task: Some(task),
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
            task: None,
            legacy_slot: Some(kind),
            settled: false,
            linear,
            mosaic,
            pool: DngProbePool::global(),
            waker: None,
            clock: system_clock(),
        }
    }

    pub(crate) fn add_waker(&mut self, waker: OriginWaker) {
        self.waker = Some(waker.clone());
        if let Some(task) = &self.task {
            task.add_waker(waker);
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn state(&self) -> DngKind {
        if let Some(res) = self.task.as_ref().and_then(|t| t.result.get()) {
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

    pub(crate) fn started_info(&self) -> Option<(Instant, Option<Instant>)> {
        self.task.as_ref().and_then(|t| t.started.get().copied())
    }

    pub(crate) fn is_legacy_slot(&self) -> bool {
        self.task.is_none()
    }

    pub(crate) fn finished_at(&self) -> Option<Instant> {
        self.task.as_ref().and_then(|t| t.result.get()).map(|r| r.finished_at)
    }

    pub(crate) fn observed_fingerprint(&self) -> Option<Fingerprint> {
        self.task.as_ref().and_then(|t| t.result.get()).and_then(|r| r.observed_fingerprint)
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
        if let Some(task) = &self.task {
            if task.result.set(res).is_ok() {
                task.wake_all();
            }
            return;
        }
        #[cfg(test)]
        if let Some(slot) = &self.legacy_slot {
            if slot.set(DngKind::Known(linear)).is_ok() {
                if let Some(waker) = &self.waker {
                    waker();
                }
            }
        }
    }

    pub(crate) fn reprobe(&self, priority: ProbePriority) -> Self {
        Self::probe_on(
            Arc::clone(&self.pool),
            Arc::clone(&self.clock),
            self.waker.clone(),
            &self.path,
            self.fingerprint,
            self.linear,
            self.mosaic,
            priority,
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
    read_with(catalog, row, &DngProbePool::global(), &system_clock(), None, ProbePriority::Normal)
}

pub(super) fn read_with(
    catalog: &Catalog,
    row: &Value,
    pool: &Arc<DngProbePool>,
    clock: &MonoClock,
    waker: Option<OriginWaker>,
    priority: ProbePriority,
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

    let fingerprint = fingerprint_for_path(info, path);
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
        priority,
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
