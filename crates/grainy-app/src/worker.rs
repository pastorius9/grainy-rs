//! The render worker: background threads that load photos and develop them with the engine
//! (`grainy_engine::develop_cached`, the oracle's preview path with its `DevelopmentCache`), so the window never
//! waits. One thread develops the open photo's preview (the newest request wins: a slider drag never queues
//! stale renders); another makes thumbnails with each photo's own settings.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use grainy_codecs::ColorManager;
use grainy_core::Settings;
use grainy_engine::files::{load_photo, AnalysisSeed, Photo, PreparedFull, VerifiedFull};
use grainy_engine::{develop, develop_cached, Crop, DevelopmentCache, Options, Output};
use serde_json::{Map, Value};

use crate::commands::auto_source::LoadSettings;
use crate::document::ThumbCache;
use crate::histogram;
use crate::render::{
    Frame, PrefetchJob, Preview, PreviewJob, Renderer, Reply, Resolution, SideFrame, SideJob, Thumbnail, ThumbnailJob,
    Waker,
};

/// Long side of the preview source in pixels (about a large view's long side in device pixels).
pub const PREVIEW_SIZE: usize = 2048;
/// Long side of a thumbnail (the oracle's stored previews are 320 pixels).
pub const THUMB_SIZE: usize = 320;
/// How many thumbnail sources stay loaded.
const THUMB_SOURCES: usize = 48;
/// How many preview sources stay loaded (the fit and full sources of the open photo, and the previous one).
const PREVIEW_SOURCES: usize = 3;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct WarmTile {
    photo: u64,
    path: PathBuf,
    key: LoadSettings,
    crop: Crop,
    roi: [f32; 4],
    source: std::sync::Weak<Photo>,
    token: u64,
    cache: grainy_engine::gpu::GpuCache,
}

impl WarmTile {
    fn matches_original(&self, photo: u64, path: &Path, key: &LoadSettings) -> bool {
        self.photo == photo && self.path == path && self.key == *key
    }

    fn covers(&self, roi: [f32; 4]) -> bool {
        self.roi[0] <= roi[0] && self.roi[1] <= roi[1] && self.roi[2] >= roi[2] && self.roi[3] >= roi[3]
    }

    fn fits(
        &self,
        job: &PreviewJob,
        source: &Source,
        effective: &Settings,
        soft_proof: &crate::render::SoftProof,
        has_stats: bool,
        tile_roi: Option<[f32; 4]>,
    ) -> bool {
        let Some(roi) = tile_roi else {
            return false;
        };
        if !self.source.ptr_eq(&Arc::downgrade(&source.photo))
            || !self.matches_original(job.photo, &job.path, &source.load_settings)
            || self.crop != job.crop
            || !self.covers(roi)
            || !has_stats
            || (soft_proof.enabled && soft_proof.gamut_warning)
        {
            return false;
        }
        let defaults = grainy_core::defaults();
        !effective.bool("hdr")
            && !effective.bool("negative")
            && !effective.bool("grain")
            && !effective.bool("noise_luma")
            && !effective.bool("ai_denoise")
            && !(effective.bool("clarity") && effective.f64("detail_version") >= 4.0)
            && effective.str("working_space") == "sRGB"
            && effective.value("masks").as_array().is_none_or(Vec::is_empty)
            && grainy_engine::GEOMETRY_KEYS.iter().all(|k| effective.value(k) == defaults.value(k))
    }
}

// Only the preview worker advances this state. The UI reads it to pause or promote.
const WAITING: u8 = 0;
const PREPARING: u8 = 1;
const READY: u8 = 2;
const SKIPPED: u8 = 3;

struct IdleTile {
    hint: crate::render::ActualHint,
    fit: PreviewJob,
    deadline: Instant,
    work: Arc<grainy_gpu::IdleWork>,
    phase: AtomicU8,
}

impl IdleTile {
    fn matches(&self, job: &PreviewJob, roi: Option<[f32; 4]>) -> bool {
        job.resolution == Resolution::Full
            && job.photo == self.fit.photo
            && job.id == self.fit.id + 1
            && job.path == self.fit.path
            && job.crop == self.fit.crop
            && job.settings == self.fit.settings
            && Some(self.hint.roi) == roi
            && !self.work.cancelled()
    }
}

struct QueuedPreview {
    warm: Option<Arc<IdleTile>>,
    job: PreviewJob,
    view: Option<usize>,
    tile_roi: Option<[f32; 4]>,
}

#[derive(Default)]
struct Queues {
    idle_tile: Option<Arc<IdleTile>>,
    allow_tile: bool,
    preview: Option<QueuedPreview>,
    /// Neighbours of the open photo to read ahead (the preview thread does it when it has nothing else to do).
    prefetch: Vec<PrefetchJob>,
    thumbnails: Vec<ThumbnailJob>,
    /// The second preview lane's requests, the newest per slot.
    side: Vec<SideJob>,
    /// Jobs taken and not answered yet.
    running: usize,
}

impl Queues {
    fn eligible_tile(&self, decoded: bool) -> Option<&Arc<IdleTile>> {
        self.idle_tile.as_ref().filter(|p| {
            decoded
                && self.allow_tile
                && p.phase.load(Ordering::Acquire) == WAITING
                && self.running == 0
                && self.side.is_empty()
                && self.thumbnails.is_empty()
        })
    }

    fn cancel_tiles(&self) {
        if let Some(plan) = &self.idle_tile {
            plan.work.cancel();
        }
        if let Some(plan) = self.preview.as_ref().and_then(|p| p.warm.as_ref()) {
            plan.work.cancel();
        }
    }
}

struct Shared {
    library: Option<PathBuf>,
    analysis_seed: Mutex<Option<(PathBuf, LoadSettings, AnalysisSeed)>>,
    queues: Mutex<Queues>,
    preview_ready: Condvar,
    thumbnail_ready: Condvar,
    side_ready: Condvar,
    side_replies: Mutex<Vec<SideFrame>>,
    replies: Mutex<Vec<Reply>>,
    waker: Mutex<Option<Waker>>,
    shutdown: AtomicBool,
    renders: AtomicU64,
    thumbnails: AtomicUsize,
    prefetched: AtomicUsize,
    gpu: Option<Arc<crate::gpu_worker::Control>>,
    shared_wgpu: Option<crate::gpu_worker::SharedWgpu>,
    /// The monitor's profile (`Renderer::set_monitor`), read when a job starts.
    monitor: Mutex<Option<grainy_cms::Profile>>,
    /// Soft-proofing state (`Renderer::set_soft_proof`), read when a job starts.
    soft_proof: Mutex<crate::render::SoftProof>,
    /// The HDR viewing choices (`Renderer::set_hdr_view`), read when a job starts.
    hdr_view: Mutex<crate::hdr::View>,
    /// The fitted photo's long side on screen (`Renderer::set_view_size`), read when a job starts.
    view: Mutex<Option<usize>>,
    /// Normalized `[u0, v0, u1, v1]` viewport region for true 1:1 tile rendering (`Renderer::set_tile_roi`).
    tile_roi: Mutex<Option<[f32; 4]>>,
    #[cfg(test)]
    test_ops: Arc<TestOps>,
    #[cfg(test)]
    test_gpu: Mutex<Option<Arc<grainy_gpu::Gpu>>>,
}

#[cfg(test)]
type BgDecodeHook = Arc<dyn Fn(&Path, &Settings) -> Option<PreparedFull> + Send + Sync>;
#[cfg(test)]
type VerifyHook = Arc<dyn Fn(&PreparedFull, &Path, &Settings, &dyn Fn() -> bool) -> Option<VerifiedFull> + Send + Sync>;
#[cfg(test)]
type LoadFitHook =
    Arc<dyn Fn(&Path, &Settings) -> Result<(grainy_engine::files::Loaded, Option<AnalysisSeed>), String> + Send + Sync>;
#[cfg(test)]
type LoadFullHook = Arc<dyn Fn(&Path, &Settings, u64, Resolution) -> Result<Source, String> + Send + Sync>;
#[cfg(test)]
type SpawnVerifyHook =
    Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<std::thread::JoinHandle<()>> + Send + Sync>;
#[cfg(test)]
type PathHook = Arc<dyn Fn(&Path) + Send + Sync>;
#[cfg(test)]
type WaitHook = Arc<dyn Fn() + Send + Sync>;
#[cfg(test)]
type IdHook = Arc<dyn Fn(u64) + Send + Sync>;

#[cfg(test)]
struct TestOps {
    bg_decode: Option<BgDecodeHook>,
    verify: Option<VerifyHook>,
    load_fit: Option<LoadFitHook>,
    load_full: Option<LoadFullHook>,
    spawn_verify: Option<SpawnVerifyHook>,
    on_publish: Option<PathHook>,
    on_wait_enter: Option<WaitHook>,
    on_verify_accept: Option<PathHook>,
    on_idle_tile_ready: Option<IdHook>,
    on_idle_tile_hit: Option<IdHook>,
    on_preview_exit: Option<WaitHook>,
    zoom_delay: Duration,
    tile_delay: Duration,
    allow_cpu_zoom: bool,
    decode_busy: Option<Arc<AtomicBool>>,
    verify_gate: Option<Arc<VerifierGate>>,
}

#[cfg(test)]
impl Default for TestOps {
    fn default() -> Self {
        Self {
            bg_decode: None,
            verify: None,
            load_fit: None,
            load_full: None,
            spawn_verify: None,
            on_publish: None,
            on_wait_enter: None,
            on_verify_accept: None,
            on_idle_tile_ready: None,
            on_idle_tile_hit: None,
            on_preview_exit: None,
            zoom_delay: Duration::from_millis(750),
            tile_delay: Duration::from_millis(2250),
            allow_cpu_zoom: false,
            decode_busy: None,
            verify_gate: None,
        }
    }
}

impl Shared {
    fn stop(&self) {
        self.shutdown.store(true, Ordering::Release);
        let queues = lock(&self.queues);
        queues.cancel_tiles();
        self.preview_ready.notify_all();
        self.thumbnail_ready.notify_all();
        self.side_ready.notify_all();
    }

    fn answer(&self, reply: Reply) {
        lock(&self.replies).push(reply);
        lock(&self.queues).running -= 1;
        self.preview_ready.notify_one();
        if let Some(waker) = lock(&self.waker).clone() {
            waker();
        }
    }
}

/// The render worker. Dropping it stops its threads after their current job.
pub struct Worker {
    shared: Arc<Shared>,
    last_preview: Option<PreviewJob>,
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    /// Starts the preview and thumbnail threads.
    pub fn new() -> Self {
        Self::start(None, None, None)
    }

    /// Port of the oracle's preview worker with GPU warm-up and CPU retry on device failure.
    /// The ordinary constructor remains the CPU reference for tests and deterministic clients.
    pub fn with_gpu(enabled: bool) -> Self {
        Self::start(Some(crate::gpu_worker::Control::new(enabled)), None, None)
    }

    /// Preview worker sharing `eframe`'s `wgpu::Device` for zero-copy GPU texture presentation.
    pub fn with_gpu_shared(enabled: bool, shared_wgpu: Option<crate::gpu_worker::SharedWgpu>) -> Self {
        Self::start(Some(crate::gpu_worker::Control::new(enabled)), shared_wgpu, None)
    }

    fn start(
        gpu: Option<Arc<crate::gpu_worker::Control>>,
        shared_wgpu: Option<crate::gpu_worker::SharedWgpu>,
        library: Option<PathBuf>,
    ) -> Self {
        #[cfg(test)]
        {
            Self::start_with_ops(gpu, shared_wgpu, library, Arc::new(TestOps::default()))
        }
        #[cfg(not(test))]
        {
            Self::start_inner(gpu, shared_wgpu, library)
        }
    }

    #[cfg(test)]
    fn start_with_ops(
        gpu: Option<Arc<crate::gpu_worker::Control>>,
        shared_wgpu: Option<crate::gpu_worker::SharedWgpu>,
        library: Option<PathBuf>,
        test_ops: Arc<TestOps>,
    ) -> Self {
        let shared = Arc::new(Shared {
            library,
            analysis_seed: Mutex::default(),
            queues: Mutex::new(Queues::default()),
            preview_ready: Condvar::new(),
            thumbnail_ready: Condvar::new(),
            side_ready: Condvar::new(),
            side_replies: Mutex::new(Vec::new()),
            replies: Mutex::new(Vec::new()),
            waker: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            renders: AtomicU64::new(0),
            thumbnails: AtomicUsize::new(0),
            prefetched: AtomicUsize::new(0),
            gpu,
            shared_wgpu,
            monitor: Mutex::new(None),
            soft_proof: Mutex::new(crate::render::SoftProof::default()),
            hdr_view: Mutex::new(crate::hdr::View::default()),
            view: Mutex::new(None),
            tile_roi: Mutex::new(None),
            test_ops,
            test_gpu: Mutex::new(None),
        });
        Self::spawn_threads(shared)
    }

    #[cfg(not(test))]
    fn start_inner(
        gpu: Option<Arc<crate::gpu_worker::Control>>,
        shared_wgpu: Option<crate::gpu_worker::SharedWgpu>,
        library: Option<PathBuf>,
    ) -> Self {
        let shared = Arc::new(Shared {
            library,
            analysis_seed: Mutex::default(),
            queues: Mutex::new(Queues::default()),
            preview_ready: Condvar::new(),
            thumbnail_ready: Condvar::new(),
            side_ready: Condvar::new(),
            side_replies: Mutex::new(Vec::new()),
            replies: Mutex::new(Vec::new()),
            waker: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            renders: AtomicU64::new(0),
            thumbnails: AtomicUsize::new(0),
            prefetched: AtomicUsize::new(0),
            gpu,
            shared_wgpu,
            monitor: Mutex::new(None),
            soft_proof: Mutex::new(crate::render::SoftProof::default()),
            hdr_view: Mutex::new(crate::hdr::View::default()),
            view: Mutex::new(None),
            tile_roi: Mutex::new(None),
        });
        Self::spawn_threads(shared)
    }

    fn spawn_threads(shared: Arc<Shared>) -> Self {
        let preview = shared.clone();
        let spawned = std::thread::Builder::new().name("grainy-preview".into()).spawn(move || preview_loop(&preview));
        if let Err(error) = spawned {
            log::error!("cannot start the preview thread: {error}");
        }
        let thumb_workers = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) / 2).clamp(2, 4);
        for index in 0..thumb_workers {
            let thumbs = shared.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("grainy-thumbnails-{index}"))
                .spawn(move || thumbnail_loop(&thumbs));
            if let Err(error) = spawned {
                log::error!("cannot start thumbnail thread {index}: {error}");
            }
        }
        let side = shared.clone();
        let spawned = std::thread::Builder::new().name("grainy-side".into()).spawn(move || side_loop(&side));
        if let Err(error) = spawned {
            log::error!("cannot start the second preview thread: {error}");
        }
        Self { shared, last_preview: None }
    }

    /// How many previews were developed (requests replaced while waiting are not).
    pub fn preview_renders(&self) -> u64 {
        self.shared.renders.load(Ordering::SeqCst)
    }

    /// How many thumbnails were made.
    pub fn thumbnails_made(&self) -> usize {
        self.shared.thumbnails.load(Ordering::SeqCst)
    }

    /// How many neighbour sources were read ahead.
    pub fn prefetched(&self) -> usize {
        self.shared.prefetched.load(Ordering::SeqCst)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Renderer for Worker {
    fn set_library(&mut self, library: Option<PathBuf>) {
        if self.shared.library != library {
            self.replace_document(library);
        }
    }

    fn replace_document(&mut self, library: Option<PathBuf>) {
        self.shared.stop();
        let gpu = self.shared.gpu.as_ref().map(|c| crate::gpu_worker::Control::new(c.requested()));
        #[cfg(test)]
        let next = Self::start_with_ops(gpu, self.shared.shared_wgpu.clone(), library, self.shared.test_ops.clone());
        #[cfg(not(test))]
        let next = Self::start(gpu, self.shared.shared_wgpu.clone(), library);
        *lock(&next.shared.monitor) = lock(&self.shared.monitor).clone();
        *lock(&next.shared.soft_proof) = lock(&self.shared.soft_proof).clone();
        *lock(&next.shared.hdr_view) = *lock(&self.shared.hdr_view);
        *lock(&next.shared.view) = *lock(&self.shared.view);
        *lock(&next.shared.tile_roi) = *lock(&self.shared.tile_roi);
        *lock(&next.shared.waker) = lock(&self.shared.waker).clone();
        *self = next;
    }

    fn prepares_analysis(&self) -> bool {
        true
    }

    fn take_analysis_seed(&mut self, path: &Path, settings: &Settings) -> Option<AnalysisSeed> {
        let mut slot = lock(&self.shared.analysis_seed);
        let key = LoadSettings::new(path, settings);
        if slot.as_ref().is_some_and(|(p, s, _)| p == path && *s == key) {
            slot.take().map(|(_, _, seed)| seed)
        } else {
            None
        }
    }

    fn preview(&mut self, job: PreviewJob) {
        self.last_preview = Some(job.clone());
        let mut queues = lock(&self.shared.queues);
        if let Some(old) = &queues.preview {
            if let Some(plan) = &old.warm {
                plan.work.cancel();
            }
            log::debug!("preview request {} replaced by {}", old.job.id, job.id);
        }
        let tile_roi = *lock(&self.shared.tile_roi);
        let warm = queues.idle_tile.take().and_then(|plan| {
            let phase = plan.phase.load(Ordering::Acquire);
            if matches!(phase, PREPARING | READY) && plan.matches(&job, tile_roi) {
                let stage = if phase == READY { "idle_tile_promote_ready" } else { "idle_tile_join" };
                grainy_core::timing::preview_event(stage, job.id);
                plan.work.promote();
                Some(plan)
            } else {
                grainy_core::timing::preview_event("idle_tile_superseded", job.id);
                plan.work.cancel();
                None
            }
        });
        queues.preview = Some(QueuedPreview { job, view: *lock(&self.shared.view), tile_roi, warm });
        self.shared.preview_ready.notify_one();
    }

    fn hint_actual(&mut self, hint: Option<crate::render::ActualHint>, allow_start: bool) {
        let mut queues = lock(&self.shared.queues);
        let permission_changed = queues.allow_tile != allow_start;
        queues.allow_tile = allow_start;
        #[cfg(feature = "zoom-diagnostics")]
        if permission_changed {
            let event = if allow_start { "idle_tile_resume" } else { "idle_tile_pause" };
            grainy_core::timing::preview_event(event, hint.map_or(0, |h| h.fit_id));
        }
        let retiring = queues.idle_tile.is_some();
        if let Some(old) = &queues.idle_tile {
            let same = hint == Some(old.hint);
            let in_flight = old.phase.load(Ordering::Acquire) == PREPARING;
            if same && (allow_start || !in_flight) {
                if permission_changed {
                    self.shared.preview_ready.notify_one();
                }
                return;
            }
            grainy_core::timing::preview_event("idle_tile_disarmed", old.fit.id);
            old.work.cancel();
            queues.idle_tile = None;
        }
        if let (Some(hint), Some(fit)) = (hint, self.last_preview.as_ref()) {
            if fit.id == hint.fit_id && fit.resolution == Resolution::Fit {
                grainy_core::timing::preview_event("idle_tile_armed", fit.id);
                #[cfg(test)]
                let tile_delay = self.shared.test_ops.tile_delay;
                #[cfg(not(test))]
                let tile_delay = Duration::from_millis(2250);
                queues.idle_tile = Some(Arc::new(IdleTile {
                    hint,
                    fit: fit.clone(),
                    deadline: Instant::now() + tile_delay,
                    work: Arc::default(),
                    phase: AtomicU8::new(WAITING),
                }));
            }
        }
        if retiring || hint.is_some() || permission_changed {
            self.shared.preview_ready.notify_one();
        }
    }

    fn prefetch(&mut self, jobs: Vec<PrefetchJob>) {
        let mut queues = lock(&self.shared.queues);
        queues.prefetch = jobs;
        self.shared.preview_ready.notify_one();
    }

    fn thumbnail(&mut self, job: ThumbnailJob) {
        let mut queues = lock(&self.shared.queues);
        match queues.thumbnails.iter_mut().find(|j| j.photo == job.photo) {
            Some(waiting) => *waiting = job,
            None => queues.thumbnails.push(job),
        }
        self.shared.thumbnail_ready.notify_one();
    }

    fn poll(&mut self) -> Vec<Reply> {
        std::mem::take(&mut *lock(&self.shared.replies))
    }

    fn idle(&self) -> bool {
        let queues = lock(&self.shared.queues);
        queues.preview.is_none()
            && queues.prefetch.is_empty()
            && queues.thumbnails.is_empty()
            && queues.side.is_empty()
            && queues.running == 0
            && lock(&self.shared.replies).is_empty()
            && lock(&self.shared.side_replies).is_empty()
    }

    fn set_waker(&mut self, waker: Waker) {
        *lock(&self.shared.waker) = Some(waker);
    }

    fn set_monitor(&mut self, profile: Option<grainy_cms::Profile>) {
        if *lock(&self.shared.monitor) == profile {
            return;
        }
        self.hint_actual(None, false);
        *lock(&self.shared.monitor) = profile;
    }

    fn set_soft_proof(&mut self, proof: crate::render::SoftProof) {
        if *lock(&self.shared.soft_proof) == proof {
            return;
        }
        self.hint_actual(None, false);
        *lock(&self.shared.soft_proof) = proof;
        if let Some(job) = self.last_preview.clone() {
            self.preview(job);
        }
    }

    fn set_hdr_view(&mut self, view: crate::hdr::View) {
        if *lock(&self.shared.hdr_view) == view {
            return;
        }
        self.hint_actual(None, false);
        *lock(&self.shared.hdr_view) = view;
    }

    fn set_view_size(&mut self, long: Option<usize>) {
        *lock(&self.shared.view) = long;
    }

    fn set_tile_roi(&mut self, roi: Option<[f32; 4]>) {
        *lock(&self.shared.tile_roi) = roi;
    }

    fn side(&mut self, job: SideJob) {
        let mut queues = lock(&self.shared.queues);
        match queues.side.iter_mut().find(|j| j.slot == job.slot) {
            Some(waiting) => *waiting = job,
            None => queues.side.push(job),
        }
        self.shared.side_ready.notify_one();
    }

    fn poll_side(&mut self) -> Vec<SideFrame> {
        std::mem::take(&mut *lock(&self.shared.side_replies))
    }

    fn gpu_status(&self) -> Option<crate::gpu_worker::Status> {
        self.shared.gpu.as_ref().map(|control| control.status())
    }

    fn set_gpu_enabled(&mut self, enabled: bool) {
        if let Some(control) = self.shared.gpu.as_ref().filter(|c| c.requested() != enabled) {
            control.set_enabled(enabled);
            self.hint_actual(None, false);
            if let Some(job) = self.last_preview.clone() {
                self.preview(job);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn side_replies_keep_the_renderer_busy_until_consumed() {
    let mut worker = Worker::new();
    lock(&worker.shared.side_replies).push(SideFrame {
        slot: 1,
        id: 1,
        result: Err("generated failure".into()),
        scale: 1.0,
    });
    assert!(!worker.idle());
    assert_eq!(worker.poll_side().len(), 1);
    assert!(worker.idle());
}

#[cfg(test)]
mod idle_tile_tests {
    use super::*;
    use crate::render::ActualHint;

    fn fit() -> PreviewJob {
        PreviewJob {
            id: 5,
            photo: 7,
            path: "one.dng".into(),
            settings: grainy_core::defaults(),
            resolution: Resolution::Fit,
            crop: Crop::Cropped,
        }
    }

    fn hint() -> ActualHint {
        ActualHint { fit_id: 5, window: None, roi: [0.3, 0.3, 0.7, 0.7], viewport: [1000., 700., 1.] }
    }

    #[test]
    fn only_the_next_matching_foreground_request_can_join_a_preparation() {
        let mut worker = Worker::new();
        worker.last_preview = Some(fit());
        worker.hint_actual(Some(hint()), true);
        let plan = lock(&worker.shared.queues).idle_tile.clone().unwrap();
        let job = PreviewJob { resolution: Resolution::Full, id: 6, ..fit() };
        assert!(plan.matches(&job, Some(hint().roi)));
        for (key, value) in [
            ("exposure", serde_json::json!(1)),
            ("crop", serde_json::json!([0., 0., 0.8, 0.9])),
            ("rotation", serde_json::json!(1)),
            ("masks", serde_json::json!([{"enabled":true}])),
            ("raw_mode", serde_json::json!("as_shot")),
        ] {
            let mut edit = job.clone();
            edit.settings.set(key, value);
            assert!(!plan.matches(&edit, Some(hint().roi)), "{key}");
        }
        for changed in [
            PreviewJob { id: 8, ..job.clone() },
            PreviewJob { photo: 8, ..job.clone() },
            PreviewJob { path: "replacement.dng".into(), ..job.clone() },
            PreviewJob { crop: Crop::All, ..job.clone() },
        ] {
            assert!(!plan.matches(&changed, Some(hint().roi)));
        }
        assert!(!plan.matches(&job, Some([0., 0., 0.4, 0.4])));
        worker.hint_actual(None, false);
        assert!(!plan.matches(&job, Some(hint().roi)));
    }

    #[test]
    fn pointer_press_preserves_only_a_finished_matching_tile() {
        let mut worker = Worker::new();
        worker.last_preview = Some(fit());
        worker.hint_actual(Some(hint()), true);
        let first = lock(&worker.shared.queues).idle_tile.clone().unwrap();
        worker.hint_actual(Some(hint()), false);
        assert!(!first.work.cancelled(), "a paused deadline survives");
        {
            let mut q = lock(&worker.shared.queues);
            assert!(q.eligible_tile(true).is_none());
            q.allow_tile = true;
            assert!(q.eligible_tile(false).is_none());
            q.running = 1;
            assert!(q.eligible_tile(true).is_none());
            q.running = 0;
            assert!(q.eligible_tile(true).is_some());
            first.phase.store(PREPARING, Ordering::Release);
        }
        worker.hint_actual(Some(hint()), false);
        assert!(first.work.cancelled(), "unfinished dispatches yield");
        worker.hint_actual(Some(hint()), true);
        let ready = lock(&worker.shared.queues).idle_tile.clone().unwrap();
        ready.phase.store(READY, Ordering::Release);
        worker.hint_actual(Some(hint()), false);
        assert!(!ready.work.cancelled());
        worker.hint_actual(None, false);
        assert!(ready.work.cancelled());
        assert!(lock(&worker.shared.queues).idle_tile.is_none());
    }

    #[test]
    fn shutdown_releases_a_preview_waiting_on_an_unanswered_file_read() {
        let worker = Worker::new();
        let shared = worker.shared.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let job = fit();
            let cancelled = Arc::new(AtomicBool::new(false));
            let verifying = Verifying {
                path: job.path.clone(),
                key: LoadSettings::new(&job.path, &job.settings),
                cancelled: cancelled.clone(),
                outcome: Arc::new(OnceLock::new()),
                handle: None,
            };
            let answer = wait_for_verify_step(&shared, &verifying);
            drop(verifying);
            tx.send(matches!(answer, VerifyWait::SupersededOther) && cancelled.load(Ordering::Acquire)).unwrap();
        });
        drop(worker);
        assert!(rx.recv_timeout(Duration::from_secs(3)).unwrap());
    }

    #[test]
    fn superseding_validation_wakes_cleanly_and_blocks_reader_pileup() {
        let shared = Arc::new(Shared {
            library: None,
            analysis_seed: Default::default(),
            queues: Default::default(),
            preview_ready: Condvar::new(),
            thumbnail_ready: Condvar::new(),
            side_ready: Condvar::new(),
            side_replies: Default::default(),
            replies: Default::default(),
            waker: Default::default(),
            shutdown: AtomicBool::new(false),
            renders: AtomicU64::new(0),
            thumbnails: AtomicUsize::new(0),
            prefetched: AtomicUsize::new(0),
            gpu: None,
            shared_wgpu: None,
            monitor: Default::default(),
            soft_proof: Default::default(),
            hdr_view: Default::default(),
            view: Default::default(),
            tile_roi: Default::default(),
            test_ops: Arc::new(TestOps::default()),
            test_gpu: Default::default(),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let wait_shared = shared.clone();
        let waiter = std::thread::spawn(move || {
            let other_path = PathBuf::from("other.dng");
            let cancelled = Arc::new(AtomicBool::new(false));
            let verifying = Verifying {
                path: other_path.clone(),
                key: LoadSettings::new(&other_path, &grainy_core::defaults()),
                cancelled: cancelled.clone(),
                outcome: Arc::new(OnceLock::new()),
                handle: None,
            };
            let answer = wait_for_verify_step(&wait_shared, &verifying);
            drop(verifying);
            tx.send((matches!(answer, VerifyWait::SupersededOther), cancelled.load(Ordering::Acquire))).unwrap();
        });
        {
            let mut q = lock(&shared.queues);
            q.preview = Some(QueuedPreview { job: fit(), view: None, tile_roi: None, warm: None });
            shared.preview_ready.notify_all();
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), (true, true));
        waiter.join().unwrap();
        assert!(lock(&shared.replies).is_empty(), "superseded validation must not emit Reply::Failed");

        // While a previous OS read still holds the single verifier slot, another request waits
        // briefly and then falls back to Reload instead of spawning a second reader thread.
        lock(&shared.queues).preview = None;
        let stalled_gate = Arc::new(VerifierGate::new());
        assert!(stalled_gate.try_acquire());
        let gate_ref = GateRef::Shared(stalled_gate.clone());
        let path = PathBuf::from("stalled.nef");
        let key = LoadSettings::new(&path, &grainy_core::defaults());
        let answer = acquire_verifier_gate(&shared, &path, &key, &gate_ref);
        assert!(matches!(answer, GateWait::TimedOut));
        assert!(!stalled_gate.try_acquire());
        stalled_gate.release();
    }

    #[test]
    fn original_validation_joins_on_normal_finish_and_rejects_modified_files() {
        let gate = Arc::new(VerifierGate::new());
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("verify.dng");
        std::fs::copy(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng"), &path).unwrap();
        let settings = grainy_core::defaults();
        let prepared = PreparedFull::load(&path, &settings).unwrap();
        let ops = Arc::new(TestOps { verify_gate: Some(gate.clone()), ..Default::default() });
        let worker = Worker::start_with_ops(None, None, None, ops.clone());
        let job = PreviewJob {
            id: 2,
            photo: 1,
            path: path.clone(),
            settings: settings.clone(),
            resolution: Resolution::Full,
            crop: Crop::Cropped,
        };
        let key = LoadSettings::new(&path, &settings);
        let mut state = PreviewState::new(None, None);
        state.worker = Arc::downgrade(&worker.shared);
        state.zoom_source = Some(Arc::new(ZoomSource {
            path: path.clone(),
            settings: settings.clone(),
            key: key.clone(),
            started: AtomicBool::new(true),
            done: AtomicBool::new(true),
            decoded: OnceLock::from(Some(prepared.clone())),
            test_ops: ops.clone(),
        }));
        assert!(matches!(state.resolve_prepared_full(&worker.shared, &job, &key), PreparedDecision::Ready { .. }));
        assert!(gate.try_acquire(), "normal completion must join and release the verifier slot");
        gate.release();

        let mtime = path.metadata().unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        let key = LoadSettings::new(&path, &settings);
        state.zoom_source = Some(Arc::new(ZoomSource {
            path: path.clone(),
            settings: settings.clone(),
            key: key.clone(),
            started: AtomicBool::new(true),
            done: AtomicBool::new(true),
            decoded: OnceLock::from(Some(prepared)),
            test_ops: ops,
        }));
        assert!(matches!(state.resolve_prepared_full(&worker.shared, &job, &key), PreparedDecision::Reload));
        assert!(gate.try_acquire());
        gate.release();
    }

    #[test]
    fn stopping_cancels_a_tile_already_transferred_to_the_foreground_queue() {
        let plan = Arc::new(IdleTile {
            hint: hint(),
            fit: fit(),
            deadline: Instant::now(),
            work: Arc::default(),
            phase: AtomicU8::new(PREPARING),
        });
        let queues = Queues {
            preview: Some(QueuedPreview { job: fit(), view: None, tile_roi: None, warm: Some(plan.clone()) }),
            ..Default::default()
        };
        queues.cancel_tiles();
        assert!(plan.work.cancelled());
    }

    #[test]
    fn unchanged_renderer_settings_preserve_an_armed_deadline() {
        let mut worker = Worker::with_gpu(true);
        worker.last_preview = Some(fit());
        worker.hint_actual(Some(hint()), true);
        let plan = lock(&worker.shared.queues).idle_tile.clone().unwrap();
        worker.set_library(None);
        worker.set_hdr_view(Default::default());
        worker.set_monitor(None);
        worker.set_soft_proof(Default::default());
        worker.set_gpu_enabled(true);
        worker.set_view_size(None);
        worker.set_tile_roi(None);
        assert!(Arc::ptr_eq(&plan, lock(&worker.shared.queues).idle_tile.as_ref().unwrap()));
        assert!(!plan.work.cancelled());
    }

    #[test]
    fn reopening_the_same_document_retires_its_worker_and_pending_replies() {
        let mut worker = Worker::new();
        let old = worker.shared.clone();
        worker.replace_document(None);
        assert!(old.shutdown.load(Ordering::Acquire));
        assert!(!Arc::ptr_eq(&old, &worker.shared));
    }

    #[test]
    fn repeated_views_arm_once_and_display_changes_cancel_in_flight_work() {
        let mut worker = Worker::with_gpu(true);
        worker.last_preview = Some(fit());
        for change in 0..7 {
            worker.hint_actual(Some(hint()), true);
            let plan = lock(&worker.shared.queues).idle_tile.clone().unwrap();
            worker.hint_actual(Some(hint()), true);
            assert!(Arc::ptr_eq(&plan, lock(&worker.shared.queues).idle_tile.as_ref().unwrap()));
            match change {
                0 => worker.hint_actual(Some(ActualHint { viewport: [999., 700., 1.], ..hint() }), true),
                1 => worker.hint_actual(Some(ActualHint { viewport: [1000., 700., 2.], ..hint() }), true),
                2 => worker.set_monitor(Some(grainy_cms::profile("sRGB").unwrap())),
                3 => worker.set_soft_proof(crate::render::SoftProof { enabled: true, ..Default::default() }),
                4 => worker.set_hdr_view(crate::hdr::View { visualize: true, ..Default::default() }),
                5 => worker.hint_actual(Some(ActualHint { window: Some(123), ..hint() }), true),
                _ => worker.set_gpu_enabled(false),
            }
            assert!(plan.work.cancelled());
        }
    }
}

/// A neighbour's fitted pixels. A foreground request may use a completed exact-size result.
struct PrefetchedView {
    long: usize,
    ready: OnceLock<Arc<Photo>>,
}

/// A loaded source and what a develop needs to know about it.
struct Source {
    path: PathBuf,
    resolution: Resolution,
    load_settings: LoadSettings,
    photo: Arc<Photo>,
    token: u64,
    /// The file's oriented, uncropped (width, height).
    original: (u32, u32),
    /// The source size requested on load. An offline or reduced-resolution file can supply fewer pixels.
    load_limit: usize,
    /// A completed neighbour resize, tied to this decoded source and exact fitted long side.
    prefetched_view: Option<Arc<PrefetchedView>>,
    /// Linear-DNG classification read from the original file during background decode.
    linear_raw: Option<bool>,
}

impl Source {
    fn resize_fit(photo: &Photo, long: usize) -> Result<Photo, String> {
        let _timing = grainy_core::timing::Span::new("preview.reduce_fit");
        let resize = |image: &grainy_core::Image| grainy_codecs::resize_float(image, long).map_err(|e| e.to_string());
        Ok(match photo {
            Photo::Linear(pixels) => Photo::Linear(resize(pixels)?),
            Photo::Camera(camera) => Photo::Camera(Box::new(
                grainy_engine::CameraSource::new(resize(camera.pixels())?, camera.raw_info().clone())
                    .map_err(|e| e.to_string())?,
            )),
        })
    }

    fn would_reduce(&self, long: usize) -> bool {
        (long as f64) < self.long_side() as f64 * REDUCE_BELOW
    }

    fn long_side(&self) -> usize {
        let (h, w, _) = self.photo.pixels().dim();
        h.max(w)
    }

    /// Original pixels per source pixel.
    fn scale(&self) -> f64 {
        let original = self.original.0.max(self.original.1) as f64;
        (original / self.long_side().max(1) as f64).max(1.0)
    }

    fn options(&self) -> Options<'static> {
        Options {
            use_crop: Crop::Cropped,
            output: Output::Named("sRGB"),
            original_size: Some((f64::from(self.original.0), f64::from(self.original.1))),
            ..Options::default()
        }
    }

    fn fit_source_long(&self, shown: usize, crop: Crop, settings: &Settings) -> Result<usize, String> {
        let (w, h) = (self.original.0 as usize, self.original.1 as usize);
        let long = w.max(h).max(1);
        let bounds = settings.value("crop");
        if crop != Crop::Cropped || !grainy_core::settings::truthy(bounds) {
            return Ok(shown.clamp(1, long));
        }
        let (w, h) = if settings.i64("rotation").rem_euclid(2) == 0 { (w, h) } else { (h, w) };
        let [l, t, r, b] = grainy_geometry::crop_bounds(bounds, w, h).map_err(|e| e.to_string())?;
        let cropped = (r - l).max(b - t);
        Ok((shown.clamp(1, cropped) as u64 * long as u64).div_ceil(cropped as u64) as usize)
    }
}

fn load(
    path: &Path,
    max_size: Option<usize>,
    settings: &Settings,
    token: u64,
    resolution: Resolution,
    offline: Option<(PathBuf, i64)>,
) -> Result<Source, String> {
    // Associate pixels with the file observed before decode, even if an editor saves mid-read.
    let key = LoadSettings::new(path, settings);
    let load_limit = if offline.is_some() { usize::MAX } else { max_size.unwrap_or(usize::MAX) };
    let from_original = offline.is_none();
    let loaded = match offline {
        Some((directory, id)) => offline_photo(&directory, id, settings)?,
        None if max_size.is_none() => {
            let (photo, metadata) =
                grainy_engine::files::load_full_preview(path, settings).map_err(|e| e.to_string())?;
            return Ok(loaded_source(path, key, token, resolution, load_limit, photo, metadata, true));
        }
        None => load_photo(path, max_size, settings).map_err(|e| e.to_string())?,
    };
    Ok(loaded_source(path, key, token, resolution, load_limit, Arc::new(loaded.photo), loaded.metadata, from_original))
}

#[allow(clippy::too_many_arguments)]
fn loaded_source(
    path: &Path,
    load_settings: LoadSettings,
    token: u64,
    resolution: Resolution,
    load_limit: usize,
    photo: Arc<Photo>,
    metadata: grainy_codecs::Metadata,
    from_original: bool,
) -> Source {
    let (h, w, _) = photo.pixels().dim();
    let size = |key: &str, fallback: usize| {
        metadata.get(key).and_then(serde_json::Value::as_u64).map_or(fallback as u32, |v| v as u32)
    };
    let original = (size("width", w), size("height", h));
    let is_offline = metadata.get("offline_preview").is_some_and(grainy_core::settings::truthy);
    let linear_raw = if from_original && !is_offline && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
    {
        let fp = crate::document::catalog::origin::fingerprint_of_map(&metadata);
        crate::document::catalog::origin::cached_dng_linear(path, fp).or_else(|| {
            let kind = grainy_raw::raw_defaults::dng_linear_kind(path);
            if let Some(linear) = kind {
                crate::document::catalog::origin::remember_dng_linear(path, fp, linear);
            }
            kind
        })
    } else {
        None
    };
    Source {
        path: path.to_path_buf(),
        resolution,
        load_settings,
        photo,
        token,
        original,
        load_limit,
        prefetched_view: None,
        linear_raw,
    }
}

struct WholeStats {
    photo: u64,
    settings: Settings,
    crop: Crop,
    bins: crate::histogram::Bins,
    channels: crate::histogram::Channels,
}

/// One speculative original. A foreground zoom can join the decode on `preview_ready`.
/// Changing photos or load settings drops the slot so queued old work is skipped.
struct ZoomSource {
    path: PathBuf,
    settings: Settings,
    key: LoadSettings,
    started: AtomicBool,
    done: AtomicBool,
    decoded: OnceLock<Option<PreparedFull>>,
    #[cfg(test)]
    test_ops: Arc<TestOps>,
}

enum DecodeBusyRef {
    Static(&'static AtomicBool),
    #[cfg(test)]
    Shared(Arc<AtomicBool>),
}

impl DecodeBusyRef {
    fn clear(&self) {
        match self {
            Self::Static(b) => b.store(false, Ordering::Release),
            #[cfg(test)]
            Self::Shared(b) => b.store(false, Ordering::Release),
        }
    }
}

struct DecodeGuard {
    slot: std::sync::Weak<ZoomSource>,
    worker: std::sync::Weak<Shared>,
    busy: DecodeBusyRef,
}

impl Drop for DecodeGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.upgrade() {
            let _ = slot.decoded.set(None);
            slot.done.store(true, Ordering::Release);
        }
        self.busy.clear();
        if let Some(worker) = self.worker.upgrade() {
            let _queues = lock(&worker.queues);
            worker.preview_ready.notify_all();
        }
    }
}

impl ZoomSource {
    const PIXEL_BUDGET: usize = 512 * 1024 * 1024;

    fn run_decode(&self) {
        let _span = grainy_core::timing::Span::new("preview.zoom_source");
        let result = caught(|| {
            #[cfg(test)]
            if let Some(hook) = &self.test_ops.bg_decode {
                return Ok(hook(&self.path, &self.settings));
            }
            Ok(PreparedFull::load(&self.path, &self.settings).ok().filter(|p| p.fits_read_ahead(Self::PIXEL_BUDGET)))
        })
        .ok()
        .flatten();
        let _ = self.decoded.set(result);
        self.done.store(true, Ordering::Release);
    }

    fn start(slot: &Arc<Self>, shared: &Arc<Shared>) -> bool {
        if slot.started.load(Ordering::Acquire) {
            return true;
        }
        // A RAW unpack cannot be cancelled. Limit all open libraries to one speculative decode.
        static BUSY: AtomicBool = AtomicBool::new(false);
        static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
        let pool = POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new().num_threads(3).thread_name(|i| format!("grainy-zoom-{i}")).build().ok()
        });
        if let Some(pool) = pool {
            #[cfg(test)]
            let busy = match &shared.test_ops.decode_busy {
                Some(b) => {
                    if b.swap(true, Ordering::AcqRel) {
                        return false;
                    }
                    DecodeBusyRef::Shared(Arc::clone(b))
                }
                None => {
                    if BUSY.swap(true, Ordering::AcqRel) {
                        return false;
                    }
                    DecodeBusyRef::Static(&BUSY)
                }
            };
            #[cfg(not(test))]
            let busy = {
                if BUSY.swap(true, Ordering::AcqRel) {
                    return false;
                }
                DecodeBusyRef::Static(&BUSY)
            };
            slot.started.store(true, Ordering::Release);
            let weak = Arc::downgrade(slot);
            let worker = Arc::downgrade(shared);
            pool.spawn(move || {
                let _guard = DecodeGuard { slot: weak.clone(), worker, busy };
                if let Some(slot) = weak.upgrade() {
                    slot.run_decode();
                }
            });
        }
        true
    }
}

/// Process-wide slot limiting original-content verification to at most one thread across all
/// open libraries, with interruptible wakeup for workers waiting on another original's check.
struct GateState {
    busy: bool,
    waiters: Vec<std::sync::Weak<Shared>>,
}

struct VerifierGate {
    state: Mutex<GateState>,
}

impl VerifierGate {
    const fn new() -> Self {
        Self { state: Mutex::new(GateState { busy: false, waiters: Vec::new() }) }
    }

    fn try_acquire(&self) -> bool {
        let mut s = lock(&self.state);
        if s.busy {
            return false;
        }
        s.busy = true;
        true
    }

    /// Try to acquire while the caller holds `shared.queues`; if busy, register `shared` so
    /// `release` wakes it under its own `queues` lock without losing a notification.
    fn try_acquire_or_register(&self, shared: &Arc<Shared>) -> bool {
        let mut s = lock(&self.state);
        if !s.busy {
            s.busy = true;
            return true;
        }
        let me = Arc::downgrade(shared);
        s.waiters.retain(|w| w.strong_count() > 0 && !w.ptr_eq(&me));
        s.waiters.push(me);
        false
    }

    fn release(&self) {
        let waiters = {
            let mut s = lock(&self.state);
            s.busy = false;
            std::mem::take(&mut s.waiters)
        };
        for weak in waiters {
            if let Some(worker) = weak.upgrade() {
                let _q = lock(&worker.queues);
                worker.preview_ready.notify_all();
            }
        }
    }
}

static VERIFIER_GATE: VerifierGate = VerifierGate::new();

const VERIFIER_BUSY_WAIT: Duration = Duration::from_millis(250);

enum GateRef {
    Static(&'static VerifierGate),
    #[cfg(test)]
    Shared(Arc<VerifierGate>),
}

impl GateRef {
    fn try_acquire(&self) -> bool {
        match self {
            Self::Static(g) => g.try_acquire(),
            #[cfg(test)]
            Self::Shared(g) => g.try_acquire(),
        }
    }

    fn try_acquire_or_register(&self, shared: &Arc<Shared>) -> bool {
        match self {
            Self::Static(g) => g.try_acquire_or_register(shared),
            #[cfg(test)]
            Self::Shared(g) => g.try_acquire_or_register(shared),
        }
    }

    fn release(&self) {
        match self {
            Self::Static(g) => g.release(),
            #[cfg(test)]
            Self::Shared(g) => g.release(),
        }
    }

    fn clone_ref(&self) -> Self {
        match self {
            Self::Static(g) => Self::Static(g),
            #[cfg(test)]
            Self::Shared(g) => Self::Shared(Arc::clone(g)),
        }
    }
}

fn verifier_gate(shared: &Shared) -> GateRef {
    #[cfg(test)]
    if let Some(gate) = &shared.test_ops.verify_gate {
        return GateRef::Shared(Arc::clone(gate));
    }
    #[cfg(not(test))]
    let _ = shared;
    GateRef::Static(&VERIFIER_GATE)
}

#[derive(Clone)]
enum VerifyOutcome {
    Ready(Box<VerifiedFull>),
    Rejected,
}

/// Active or completed verification of the current `zoom_source` for `(path, key)`.
/// Kept across compatible requests (including Fit) so the check is never restarted or repeated.
struct Verifying {
    path: PathBuf,
    key: LoadSettings,
    cancelled: Arc<AtomicBool>,
    outcome: Arc<OnceLock<VerifyOutcome>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Verifying {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // Only join after the verifier finished its OS read and recorded an outcome.
        if self.outcome.get().is_some() {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

struct VerifierGuard {
    gate: GateRef,
    worker: std::sync::Weak<Shared>,
    outcome: Arc<OnceLock<VerifyOutcome>>,
    pending: Option<VerifyOutcome>,
}

impl Drop for VerifierGuard {
    fn drop(&mut self) {
        let outcome = self.pending.take().unwrap_or(VerifyOutcome::Rejected);
        if let Some(worker) = self.worker.upgrade() {
            let _queues = lock(&worker.queues);
            let _ = self.outcome.set(outcome);
            worker.preview_ready.notify_all();
        } else {
            let _ = self.outcome.set(outcome);
        }
        self.gate.release();
    }
}

fn same_original_in_memory(path: &Path, key: &LoadSettings, next: &PreviewJob) -> bool {
    next.path == path && key.matches_settings(&next.path, &next.settings)
}

enum DecodeWait {
    Done,
    SupersededSame,
    SupersededOther,
}

fn wait_for_decode_step(shared: &Shared, slot: &ZoomSource) -> DecodeWait {
    let mut q = lock(&shared.queues);
    #[cfg(test)]
    let mut notified = false;
    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            return DecodeWait::SupersededOther;
        }
        if let Some(next) = &q.preview {
            return if same_original_in_memory(&slot.path, &slot.key, &next.job) {
                DecodeWait::SupersededSame
            } else {
                DecodeWait::SupersededOther
            };
        }
        if slot.done.load(Ordering::Acquire) {
            return DecodeWait::Done;
        }
        #[cfg(test)]
        if !notified {
            notified = true;
            if let Some(hook) = &shared.test_ops.on_wait_enter {
                hook();
            }
        }
        q = shared.preview_ready.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

enum GateWait {
    Acquired,
    SupersededSame,
    SupersededOther,
    TimedOut,
}

fn acquire_verifier_gate(shared: &Arc<Shared>, path: &Path, key: &LoadSettings, gate: &GateRef) -> GateWait {
    if gate.try_acquire() {
        return GateWait::Acquired;
    }
    let deadline = Instant::now() + VERIFIER_BUSY_WAIT;
    let mut q = lock(&shared.queues);
    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            return GateWait::SupersededOther;
        }
        if let Some(next) = &q.preview {
            return if same_original_in_memory(path, key, &next.job) {
                GateWait::SupersededSame
            } else {
                GateWait::SupersededOther
            };
        }
        if gate.try_acquire_or_register(shared) {
            return GateWait::Acquired;
        }
        let now = Instant::now();
        if now >= deadline {
            return GateWait::TimedOut;
        }
        q = shared
            .preview_ready
            .wait_timeout(q, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

enum VerifyWait {
    Done,
    SupersededSame,
    SupersededOther,
}

fn wait_for_verify_step(shared: &Shared, v: &Verifying) -> VerifyWait {
    let mut q = lock(&shared.queues);
    #[cfg(test)]
    let mut notified = false;
    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            return VerifyWait::SupersededOther;
        }
        if let Some(next) = &q.preview {
            if !same_original_in_memory(&v.path, &v.key, &next.job) {
                return VerifyWait::SupersededOther;
            }
        }
        if let Some(outcome) = v.outcome.get() {
            if matches!(outcome, VerifyOutcome::Ready(_))
                && q.preview.as_ref().is_some_and(|n| n.job.resolution == Resolution::Fit)
            {
                return VerifyWait::SupersededSame;
            }
            return VerifyWait::Done;
        }
        if q.preview.is_some() {
            return VerifyWait::SupersededSame;
        }
        #[cfg(test)]
        if !notified {
            notified = true;
            if let Some(hook) = &shared.test_ops.on_wait_enter {
                hook();
            }
        }
        q = shared.preview_ready.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

fn spawn_verifier(
    shared: &Arc<Shared>,
    gate: GateRef,
    prepared: PreparedFull,
    job: &PreviewJob,
    key: &LoadSettings,
) -> Option<Verifying> {
    let outcome = Arc::new(OnceLock::new());
    let output = Arc::clone(&outcome);
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancelled);
    let worker = Arc::downgrade(shared);
    let path = job.path.clone();
    let settings = job.settings.clone();
    let guard_gate = gate.clone_ref();
    #[cfg(test)]
    let test_ops = Arc::clone(&shared.test_ops);
    let body = move || {
        let mut guard = VerifierGuard { gate: guard_gate, worker, outcome: output, pending: None };
        let verified = caught(|| {
            if stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            #[cfg(test)]
            if let Some(hook) = &test_ops.verify {
                let is_cancelled = || stop.load(Ordering::Acquire);
                return Ok(hook(&prepared, &path, &settings, &is_cancelled));
            }
            Ok(prepared.verify_while(&path, &settings, || stop.load(Ordering::Acquire)))
        })
        .ok()
        .flatten();
        guard.pending = Some(match verified {
            Some(v) => VerifyOutcome::Ready(Box::new(v)),
            None => VerifyOutcome::Rejected,
        });
    };
    #[cfg(test)]
    let spawned = match &shared.test_ops.spawn_verify {
        Some(hook) => hook(Box::new(body)),
        None => std::thread::Builder::new().name("grainy-verify-original".into()).spawn(body),
    };
    #[cfg(not(test))]
    let spawned = std::thread::Builder::new().name("grainy-verify-original".into()).spawn(body);
    let Ok(handle) = spawned else {
        gate.release();
        return None;
    };
    Some(Verifying { path: job.path.clone(), key: key.clone(), cancelled, outcome, handle: Some(handle) })
}

enum PreparedDecision {
    Ready { photo: Arc<Photo>, metadata: grainy_codecs::Metadata, newer_full_waiting: bool },
    Reload,
    Superseded,
}

impl WholeStats {
    fn new(job: &PreviewJob, bins: crate::histogram::Bins, channels: crate::histogram::Channels) -> Self {
        Self { photo: job.photo, settings: job.settings.clone(), crop: job.crop, bins, channels }
    }
    fn matches(&self, job: &PreviewJob) -> bool {
        self.photo == job.photo && self.crop == job.crop && self.settings == job.settings
    }
}

/// The preview thread's state: the development cache and the loaded sources.
struct PreviewState {
    library: Option<PathBuf>,
    worker: std::sync::Weak<Shared>,
    analysis_seed: Option<(PathBuf, LoadSettings, AnalysisSeed)>,
    cache: [DevelopmentCache; 2],
    monitor: crate::monitor_preview::MonitorPreview,
    sources: Vec<Source>,
    /// The fit source reduced to the fitted view's size: (the fit source's token, long side, the reduced source).
    reduced: Option<(u64, usize, Source)>,
    tokens: u64,
    gpu: Option<crate::gpu_worker::PreviewGpu>,
    /// Whole-frame histogram and clipping channels of the open photo, retained across 1:1 viewport tiles.
    last_stats: Option<WholeStats>,
    zoom_source: Option<Arc<ZoomSource>>,
    verifying: Option<Verifying>,
    /// A prepared tile whose full-resolution request yielded to a newer request for the same original.
    kept_tile: Option<WarmTile>,
}

/// A fit source is reduced to the view only when that saves at least this share of its long side.
const REDUCE_BELOW: f64 = 0.85;

struct RenderInputs<'a> {
    monitor: Option<&'a grainy_cms::Profile>,
    soft_proof: &'a crate::render::SoftProof,
    hdr_view: crate::hdr::View,
    view: Option<usize>,
    tile_roi: Option<[f32; 4]>,
    promotion: Option<WarmTile>,
}

impl PreviewState {
    fn new(gpu: Option<Arc<crate::gpu_worker::Control>>, shared_wgpu: Option<crate::gpu_worker::SharedWgpu>) -> Self {
        // Grows to a few copies of the source (a full-size frame), at most 1.5 GB.
        Self {
            library: None,
            worker: Default::default(),
            analysis_seed: None,
            cache: std::array::from_fn(|_| DevelopmentCache::growing(256 << 20, 4.0, Some(1536 << 20))),
            monitor: Default::default(),
            sources: Vec::new(),
            reduced: None,
            tokens: 0,
            gpu: gpu.map(|c| crate::gpu_worker::PreviewGpu::with_shared(c, shared_wgpu)),
            last_stats: None,
            zoom_source: None,
            verifying: None,
            kept_tile: None,
        }
    }

    fn drop_kept_tile(&mut self) {
        if self.kept_tile.take().is_some() {
            if let Some(gpu) = &self.gpu {
                gpu.poll_device();
            }
            grainy_core::timing::preview_event("idle_tile_released", 0);
        }
    }

    fn replace_kept_tile(&mut self, tile: WarmTile) {
        self.drop_kept_tile();
        self.kept_tile = Some(tile);
    }

    fn reap_finished_verifying(&mut self) {
        if self.verifying.as_ref().is_some_and(|v| matches!(v.outcome.get(), Some(VerifyOutcome::Rejected))) {
            self.verifying = None;
            self.zoom_source = None;
            self.drop_kept_tile();
        } else if let Some(v) = &mut self.verifying {
            if v.outcome.get().is_some() {
                if let Some(handle) = v.handle.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    fn resolve_prepared_full(
        &mut self,
        shared: &Arc<Shared>,
        job: &PreviewJob,
        key: &LoadSettings,
    ) -> PreparedDecision {
        loop {
            if self.verifying.as_ref().is_some_and(|v| v.path == job.path && v.key == *key) {
                let wait = {
                    let v = self.verifying.as_ref().expect("checked above");
                    wait_for_verify_step(shared, v)
                };
                match wait {
                    VerifyWait::Done => {
                        let Some(v) = self.verifying.take() else {
                            self.drop_kept_tile();
                            return PreparedDecision::Reload;
                        };
                        self.zoom_source = None;
                        let outcome = v.outcome.get().cloned();
                        drop(v);
                        match outcome {
                            Some(VerifyOutcome::Ready(verified)) => {
                                #[cfg(test)]
                                if let Some(hook) = &shared.test_ops.on_verify_accept {
                                    hook(&job.path);
                                }
                                if LoadSettings::new(&job.path, &job.settings) != *key {
                                    self.drop_kept_tile();
                                    let superseded = {
                                        let q = lock(&shared.queues);
                                        shared.shutdown.load(Ordering::Acquire) || q.preview.is_some()
                                    };
                                    return if superseded {
                                        PreparedDecision::Superseded
                                    } else {
                                        PreparedDecision::Reload
                                    };
                                }
                                let newer_full_waiting = {
                                    let q = lock(&shared.queues);
                                    if shared.shutdown.load(Ordering::Acquire)
                                        || q.preview
                                            .as_ref()
                                            .is_some_and(|n| !same_original_in_memory(&job.path, key, &n.job))
                                    {
                                        drop(q);
                                        self.drop_kept_tile();
                                        return PreparedDecision::Superseded;
                                    }
                                    q.preview.as_ref().is_some_and(|n| n.job.resolution == Resolution::Full)
                                };
                                #[cfg(test)]
                                if let Some(hook) = &shared.test_ops.on_publish {
                                    hook(&job.path);
                                }
                                let (photo, metadata) = (*verified).publish();
                                return PreparedDecision::Ready { photo, metadata, newer_full_waiting };
                            }
                            Some(VerifyOutcome::Rejected) | None => {
                                self.drop_kept_tile();
                                let superseded = {
                                    let q = lock(&shared.queues);
                                    shared.shutdown.load(Ordering::Acquire) || q.preview.is_some()
                                };
                                return if superseded {
                                    PreparedDecision::Superseded
                                } else {
                                    PreparedDecision::Reload
                                };
                            }
                        }
                    }
                    VerifyWait::SupersededSame => return PreparedDecision::Superseded,
                    VerifyWait::SupersededOther => {
                        self.verifying = None;
                        self.zoom_source = None;
                        self.drop_kept_tile();
                        return PreparedDecision::Superseded;
                    }
                }
            }

            let Some(slot) = self.zoom_source.as_ref().filter(|s| s.path == job.path && s.key == *key).cloned() else {
                return PreparedDecision::Reload;
            };
            if !slot.started.load(Ordering::Acquire) {
                self.zoom_source = None;
                self.drop_kept_tile();
                return PreparedDecision::Reload;
            }
            if !slot.done.load(Ordering::Acquire) {
                match wait_for_decode_step(shared, &slot) {
                    DecodeWait::Done => {}
                    DecodeWait::SupersededSame => return PreparedDecision::Superseded,
                    DecodeWait::SupersededOther => {
                        self.zoom_source = None;
                        self.drop_kept_tile();
                        return PreparedDecision::Superseded;
                    }
                }
            }
            let Some(prepared) = slot.decoded.get().and_then(Option::as_ref).cloned() else {
                self.zoom_source = None;
                self.drop_kept_tile();
                return PreparedDecision::Reload;
            };
            if LoadSettings::new(&job.path, &job.settings) != *key {
                self.zoom_source = None;
                self.drop_kept_tile();
                return PreparedDecision::Reload;
            }
            let gate = verifier_gate(shared);
            match acquire_verifier_gate(shared, &slot.path, &slot.key, &gate) {
                GateWait::Acquired => {}
                GateWait::SupersededSame => return PreparedDecision::Superseded,
                GateWait::SupersededOther => {
                    self.zoom_source = None;
                    self.drop_kept_tile();
                    return PreparedDecision::Superseded;
                }
                GateWait::TimedOut => {
                    self.zoom_source = None;
                    self.drop_kept_tile();
                    return PreparedDecision::Reload;
                }
            }
            let Some(verifying) = spawn_verifier(shared, gate, prepared, job, key) else {
                self.zoom_source = None;
                self.drop_kept_tile();
                return PreparedDecision::Reload;
            };
            self.verifying = Some(verifying);
        }
    }

    /// The fit source `at` reduced to `long` pixels on its long side with the preview loader's filter, kept
    /// until the source or the size changes. The develop's spatial operations scale with the source
    /// (`original_size`), so the reduced picture is the full one seen at the screen's size.
    fn reduce(&mut self, at: usize, long: usize) -> Result<(), String> {
        let parent = &mut self.sources[at];
        if self.reduced.as_ref().is_some_and(|(token, size, _)| *token == parent.token && *size == long) {
            return Ok(());
        }
        let ready = parent.prefetched_view.take().filter(|hint| hint.long == long);
        let photo = match ready.and_then(|hint| hint.ready.get().cloned()) {
            Some(photo) => {
                let _hit = grainy_core::timing::Span::new("preview.prefetched_fit_hit");
                photo
            }
            None => Arc::new(Source::resize_fit(&parent.photo, long)?),
        };
        self.tokens += 1;
        let source = Source {
            path: parent.path.clone(),
            resolution: parent.resolution,
            load_settings: parent.load_settings.clone(),
            photo,
            token: self.tokens,
            original: parent.original,
            load_limit: long,
            prefetched_view: None,
            linear_raw: parent.linear_raw,
        };
        self.reduced = Some((parent.token, long, source));
        Ok(())
    }

    fn source(&mut self, job: &PreviewJob) -> Result<Option<usize>, String> {
        let key = {
            let _span = grainy_core::timing::Span::new("preview.source_key");
            LoadSettings::new(&job.path, &job.settings)
        };
        if self.verifying.as_ref().is_some_and(|v| v.path != job.path || v.key != key) {
            self.verifying = None;
        }
        if self.zoom_source.as_ref().is_some_and(|slot| slot.path != job.path || slot.key != key) {
            self.zoom_source = None;
        }
        if self.kept_tile.as_ref().is_some_and(|tile| !tile.matches_original(job.photo, &job.path, &key)) {
            self.drop_kept_tile();
        }

        if let Some(at) = self
            .sources
            .iter()
            .position(|s| s.path == job.path && s.resolution == job.resolution && s.load_settings == key)
        {
            // Most recently used last.
            let source = self.sources.remove(at);
            self.sources.push(source);
            grainy_core::timing::preview_event("source_hit", job.id);
            return Ok(Some(self.sources.len() - 1));
        }
        let max = match job.resolution {
            Resolution::Fit => Some(PREVIEW_SIZE),
            Resolution::Full => None,
        };
        self.tokens += 1;
        let offline = {
            let _span = grainy_core::timing::Span::new("preview.source_location");
            offline_for(&job.path, self.library.as_deref(), Some(job.photo as i64))
        };
        let source = if job.resolution == Resolution::Fit && offline.is_none() {
            #[cfg(test)]
            let (loaded, seed) = if let Some(hook) = self.worker.upgrade().and_then(|s| s.test_ops.load_fit.clone()) {
                hook(&job.path, &job.settings)?
            } else {
                grainy_engine::files::load_preview(
                    &job.path,
                    PREVIEW_SIZE,
                    crate::commands::auto_source::SIZE,
                    &job.settings,
                )
                .map_err(|e| e.to_string())?
            };
            #[cfg(not(test))]
            let (loaded, seed) = grainy_engine::files::load_preview(
                &job.path,
                PREVIEW_SIZE,
                crate::commands::auto_source::SIZE,
                &job.settings,
            )
            .map_err(|e| e.to_string())?;
            self.analysis_seed = seed.map(|seed| (job.path.clone(), key.clone(), seed));
            loaded_source(
                &job.path,
                key,
                self.tokens,
                job.resolution,
                PREVIEW_SIZE,
                Arc::new(loaded.photo),
                loaded.metadata,
                true,
            )
        } else if job.resolution == Resolution::Full && offline.is_none() {
            let mut yield_to_newer_full = false;
            let prepared = match self.worker.upgrade() {
                Some(shared) => match self.resolve_prepared_full(&shared, job, &key) {
                    PreparedDecision::Ready { photo, metadata, newer_full_waiting } => {
                        yield_to_newer_full = newer_full_waiting;
                        Some((photo, metadata))
                    }
                    PreparedDecision::Reload => None,
                    PreparedDecision::Superseded => return Ok(None),
                },
                None => self
                    .zoom_source
                    .take()
                    .and_then(|slot| slot.decoded.get().and_then(Option::as_ref).cloned())
                    .and_then(|d| d.take_matching(&job.path, &job.settings)),
            };
            match prepared {
                Some((photo, metadata)) => {
                    grainy_core::timing::preview_event("prepared_hit", job.id);
                    let source =
                        loaded_source(&job.path, key, self.tokens, job.resolution, usize::MAX, photo, metadata, true);
                    if self.sources.len() >= PREVIEW_SOURCES {
                        self.sources.remove(0);
                    }
                    self.sources.push(source);
                    return Ok((!yield_to_newer_full).then(|| self.sources.len() - 1));
                }
                None => {
                    grainy_core::timing::preview_event("foreground_decode", job.id);
                    #[cfg(test)]
                    if let Some(hook) = self.worker.upgrade().and_then(|s| s.test_ops.load_full.clone()) {
                        hook(&job.path, &job.settings, self.tokens, job.resolution)?
                    } else {
                        load(&job.path, None, &job.settings, self.tokens, job.resolution, None)?
                    }
                    #[cfg(not(test))]
                    load(&job.path, None, &job.settings, self.tokens, job.resolution, None)?
                }
            }
        } else {
            load(&job.path, max, &job.settings, self.tokens, job.resolution, offline)?
        };
        if self.sources.len() >= PREVIEW_SOURCES {
            self.sources.remove(0);
        }
        self.sources.push(source);
        Ok(Some(self.sources.len() - 1))
    }

    fn warm_tile(&mut self, plan: &IdleTile) -> Option<WarmTile> {
        let job = &plan.fit;
        if job.crop != Crop::Cropped {
            return None;
        }
        let key = LoadSettings::new(&job.path, &job.settings);
        // Only stage an original the foreground will still validate by content digest.
        // An already zoomed original keeps its normal resident cache.
        let slot = self.zoom_source.as_ref().filter(|s| s.path == job.path && s.key == key)?;
        let photo = slot.decoded.get()?.as_ref()?.pixels_for_preview().clone();
        let Photo::Linear(image) = photo.as_ref() else { return None };
        let Some(gpu) = self.gpu.as_ref()?.idle_device(plan.hint.window) else {
            #[cfg(feature = "zoom-diagnostics")]
            grainy_core::timing::preview_event("idle_tile_budget_denied", job.id);
            return None;
        };
        if plan.work.cancelled() {
            return None;
        }
        self.tokens += 1;
        let token = self.tokens;
        let options = self.sources.iter().find(|s| s.path == job.path && s.load_settings == key)?.options();
        let tile = grainy_engine::gpu::TileRequest { roi: plan.hint.roi, halo: 96 };
        grainy_core::timing::preview_event("idle_tile_begin", job.id);
        let cache = gpu.while_idle(plan.work.clone(), || {
            grainy_engine::gpu::GpuCache::prepare_tile(image, &job.settings.0, &options, gpu, token, tile)
        })?;
        (!plan.work.cancelled()).then(|| WarmTile {
            photo: job.photo,
            path: job.path.clone(),
            key,
            crop: job.crop,
            roi: plan.hint.roi,
            source: Arc::downgrade(&photo),
            token,
            cache,
        })
    }

    fn prepare_zoom(&mut self, job: &PreviewJob, original: (u32, u32)) -> bool {
        if let Some(slot) = &self.zoom_source {
            return job.resolution == Resolution::Fit && !slot.started.load(Ordering::Acquire);
        }
        // Bound speculative RGB-float storage. Larger and offline sources still load on demand.
        let pixels = u64::from(original.0) * u64::from(original.1);
        if job.resolution != Resolution::Fit
            || original.0.max(original.1) as usize <= PREVIEW_SIZE
            || pixels > ZoomSource::PIXEL_BUDGET as u64 / 12
            || !crate::commands::raw::is_raw_path(&job.path)
            || self.sources.iter().any(|s| {
                (s.resolution == Resolution::Full || s.photo.has_spatial_gain_map())
                    && s.path == job.path
                    && s.load_settings == LoadSettings::new(&job.path, &job.settings)
            })
            || !grainy_library::file_access::present(&job.path)
        {
            return false;
        }
        self.zoom_source = Some(Arc::new(ZoomSource {
            path: job.path.clone(),
            settings: job.settings.clone(),
            key: LoadSettings::new(&job.path, &job.settings),
            started: AtomicBool::new(false),
            done: AtomicBool::new(false),
            decoded: OnceLock::new(),
            #[cfg(test)]
            test_ops: self.worker.upgrade().map(|s| s.test_ops.clone()).unwrap_or_default(),
        }));
        true
    }

    /// `_prefetch`: loads the fit source of a neighbour into the sources (as the least recently used one, so the
    /// open photo's source stays). Errors are left for the real load to report.
    fn prefetch(&mut self, job: &PrefetchJob) -> bool {
        let key = LoadSettings::new(&job.path, &job.settings);
        if self.sources.iter().any(|s| s.path == job.path && s.resolution == Resolution::Fit && s.load_settings == key)
            || !grainy_library::file_access::present(&job.path)
        {
            return false;
        }
        self.tokens += 1;
        let Ok(source) = load(&job.path, Some(PREVIEW_SIZE), &job.settings, self.tokens, Resolution::Fit, None) else {
            return false;
        };
        if self.sources.len() >= PREVIEW_SOURCES {
            self.sources.remove(0);
        }
        self.sources.insert(0, source);
        true
    }

    /// A selected neighbour can reuse this exact resize after the layout confirms its size.
    /// The prefetch just inserted it at the front. A different layout or crop uses the usual resize.
    fn prepare_neighbour_view(&mut self, shown: usize, settings: &Settings) -> Result<(), String> {
        let source = &mut self.sources[0];
        let effective = grainy_engine::working_settings(&settings.0);
        let long = source.fit_source_long(shown, Crop::Cropped, &effective)?;
        if long <= PREVIEW_SIZE && source.would_reduce(long) {
            let hint = Arc::new(PrefetchedView { long, ready: OnceLock::new() });
            let slot = Arc::downgrade(&hint);
            let original = Arc::downgrade(&source.photo);
            source.prefetched_view = Some(hint);
            rayon::spawn(move || {
                let (Some(slot), Some(original)) = (slot.upgrade(), original.upgrade()) else { return };
                let _timing = grainy_core::timing::Span::new("preview.prefetch_fit");
                if let Ok(photo) = caught(|| Source::resize_fit(&original, long)) {
                    let _ = slot.ready.set(Arc::new(photo));
                }
            });
        }
        Ok(())
    }

    fn render(&mut self, job: &PreviewJob, inputs: RenderInputs<'_>) -> Result<Option<Frame>, String> {
        let RenderInputs { monitor, soft_proof, hdr_view, view, mut tile_roi, promotion } = inputs;
        if let Some(warm) = promotion {
            self.replace_kept_tile(warm);
        }
        let started = Instant::now();
        let zero_copy_gpu = self.gpu.as_ref().is_some_and(|g| g.has_shared_device());
        // A new monitor's LittleCMS bounds depend only on its profile. Build them alongside
        // the cold RAW decode when CPU monitor conversion will be needed.
        let at = match if let Some(profile) = monitor.filter(|p| {
            !zero_copy_gpu
                && !self.monitor.is_cached(p)
                && !job.settings.bool("hdr")
                && job.settings.str("working_space") != "ProPhoto"
        }) {
            let mut cache = std::mem::take(&mut self.monitor);
            let (source, bounds) = rayon::join(|| self.source(job), || cache.table(profile).map(|_| ()));
            self.monitor = cache;
            bounds.and(source)
        } else {
            self.source(job)
        } {
            Ok(Some(at)) => at,
            Ok(None) => return Ok(None),
            Err(err) => {
                self.drop_kept_tile();
                return Err(err);
            }
        };
        let effective = grainy_engine::working_settings(&job.settings.0);
        let fit_long = view
            .filter(|_| job.resolution == Resolution::Fit)
            .map(|shown| self.sources[at].fit_source_long(shown, job.crop, &effective))
            .transpose()?;
        if let Some(needed) = fit_long.filter(|&n| n > self.sources[at].load_limit && n > self.sources[at].long_side())
        {
            // A tight crop or a large monitor can outresolve the default fit decode. Keep the larger source
            // available for later edits. The offline packet, when used, is already the best available source.
            let limit = needed.div_ceil(256) * 256;
            self.tokens += 1;
            self.sources[at] = load(
                &job.path,
                Some(limit),
                &job.settings,
                self.tokens,
                Resolution::Fit,
                offline_for(&job.path, self.library.as_deref(), Some(job.photo as i64)),
            )?;
        }
        let reduce = fit_long.filter(|&long| self.sources[at].would_reduce(long));
        if let Some(long) = reduce {
            self.reduce(at, long)?;
        }
        if job.resolution == Resolution::Full {
            let has_stats = self.last_stats.as_ref().is_some_and(|s| s.matches(job));
            if let Some(warm) = self.kept_tile.take() {
                let adopted = if warm.fits(job, &self.sources[at], &effective, soft_proof, has_stats, tile_roi) {
                    let token = warm.token;
                    let roi = warm.roi;
                    if self.gpu.as_mut().is_some_and(|gpu| gpu.accept_full_cache(warm.cache)) {
                        self.sources[at].token = token;
                        tile_roi = Some(roi);
                        grainy_core::timing::preview_event("idle_tile_hit", job.id);
                        #[cfg(test)]
                        if let Some(hook) = self.worker.upgrade().and_then(|s| s.test_ops.on_idle_tile_hit.clone()) {
                            hook(job.id);
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    drop(warm);
                    false
                };
                if !adopted {
                    if let Some(gpu) = &self.gpu {
                        gpu.poll_device();
                    }
                    grainy_core::timing::preview_event("idle_tile_released", job.id);
                }
            }
        }
        let source = match (&self.reduced, reduce) {
            (Some((_, _, reduced)), Some(_)) => reduced,
            _ => &self.sources[at],
        };
        let mut options = source.options();
        options.use_crop = job.crop;
        let cache = &mut self.cache[usize::from(job.resolution == Resolution::Full)];
        if crate::hdr::enabled() && job.settings.bool("hdr") {
            // The HDR branch of the oracle's `render` (CPU only, as the oracle's GPU preview skips HDR photos):
            // the limited working pixels, then the display, histogram and clipping of `crate::hdr::present`.
            let working = Options { output: Output::Working, ..options };
            let image = develop_cached(source.photo.source(), &job.settings.0, &working, cache, source.token)
                .map_err(|e| e.to_string())?;
            let shown = crate::hdr::present(&image, &job.settings, hdr_view, monitor)?;
            self.last_stats = Some(WholeStats::new(job, shown.bins, shown.channels));
            return Ok(Some(Frame {
                id: job.id,
                photo: job.photo,
                resolution: job.resolution,
                preview: Preview { width: shown.width, height: shown.height, rgba: shown.rgba },
                bins: shown.bins,
                channels: shown.channels,
                clipping: shown.mask,
                scale: source.scale(),
                original: source.original,
                millis: started.elapsed().as_secs_f64() * 1000.0,
                hits: cache.hits(),
                misses: cache.misses(),
                hdr: Some(shown.info),
                native_hdr: shown.native_hdr,
                gpu: None,
                tile_uv: None,
                full_size: (shown.width, shown.height),
                linear_raw: source.linear_raw,
            }));
        }
        options.output = Output::Working;
        if !zero_copy_gpu && !soft_proof.enabled {
            if let Photo::Linear(pixels) = &*source.photo {
                if let Some(frame) = crate::basic_preview::render(pixels, &effective, monitor, &mut self.monitor)? {
                    let (height, width, _) = pixels.dim();
                    self.last_stats = Some(WholeStats::new(job, frame.bins, frame.channels));
                    return Ok(Some(Frame {
                        id: job.id,
                        photo: job.photo,
                        resolution: job.resolution,
                        preview: Preview { width, height, rgba: frame.rgba },
                        bins: frame.bins,
                        channels: frame.channels,
                        clipping: frame.mask,
                        scale: source.scale(),
                        original: source.original,
                        millis: started.elapsed().as_secs_f64() * 1000.,
                        hits: cache.hits(),
                        misses: cache.misses(),
                        hdr: None,
                        native_hdr: None,
                        gpu: None,
                        tile_uv: None,
                        full_size: (width, height),
                        linear_raw: source.linear_raw,
                    }));
                }
            }
        }
        let space = effective.str("working_space");
        let stats = self.last_stats.as_ref().filter(|s| s.matches(job));
        let tile = tile_roi
            .filter(|_| stats.is_some())
            .filter(|_| job.resolution == Resolution::Full)
            .map(|roi| grainy_engine::gpu::TileRequest { roi, halo: 96 });
        let accelerated = self.gpu.as_mut().and_then(|gpu| {
            gpu.render(
                source.photo.source(),
                &job.settings.0,
                &options,
                source.token,
                job.resolution,
                space,
                monitor,
                soft_proof,
                tile,
            )
        });
        let (working, hits, misses) = match accelerated {
            Some(Ok(crate::gpu_worker::PreviewGpuOutput::ZeroCopy { preview, bins, channels, tile_uv, full_size })) => {
                let bins = *bins;
                let (hits, misses) = self.gpu.as_ref().map_or((0, 0), |gpu| gpu.counters(job.resolution));
                let (bins, channels) = if tile_uv.is_some() {
                    stats.map_or((bins, channels), |s| (s.bins, s.channels))
                } else {
                    self.last_stats = Some(WholeStats::new(job, bins, channels));
                    (bins, channels)
                };
                let (width, height) = (preview.presented.width, preview.presented.height);
                return Ok(Some(Frame {
                    id: job.id,
                    photo: job.photo,
                    resolution: job.resolution,
                    preview: Preview { width, height, rgba: Vec::new() },
                    bins,
                    channels,
                    clipping: Vec::new(),
                    scale: source.scale(),
                    original: source.original,
                    millis: started.elapsed().as_secs_f64() * 1000.0,
                    hits,
                    misses,
                    hdr: None,
                    native_hdr: None,
                    gpu: Some(preview),
                    tile_uv,
                    full_size,
                    linear_raw: source.linear_raw,
                }));
            }
            Some(Ok(crate::gpu_worker::PreviewGpuOutput::Host(image))) => {
                let (hits, misses) = self.gpu.as_ref().map_or((0, 0), |gpu| gpu.counters(job.resolution));
                (Arc::new(image), hits, misses)
            }
            Some(Err(err)) => return Err(err),
            None => {
                grainy_core::timing::preview_event("cpu_develop", job.id);
                let image = grainy_engine::preview_working(
                    source.photo.source(),
                    &job.settings.0,
                    &options,
                    cache,
                    source.token,
                )
                .map_err(|e| e.to_string())?;
                (image, cache.hits(), cache.misses())
            }
        };
        let srgb = if space == "ProPhoto" {
            Some(
                grainy_cms::output_rgb(&working, space, grainy_cms::Destination::Named("sRGB"))
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let converted = histogram::convert(srgb.as_ref().unwrap_or(&working));
        let bins = histogram::bins(&converted.rgba, converted.width, converted.height);
        let rgba = if soft_proof.enabled {
            let src_name = if space == "ProPhoto" { "Luma Wide" } else { space };
            let src_prof = grainy_cms::profile(src_name).map_err(|e| e.to_string())?;
            let proof_prof = grainy_cms::profile(&soft_proof.target).map_err(|e| e.to_string())?;
            let srgb_prof = grainy_cms::profile("sRGB").map_err(|e| e.to_string())?;
            let disp_prof = monitor.unwrap_or(&srgb_prof);
            let layout = working.as_standard_layout();
            let samples = layout.as_slice().ok_or_else(|| "non-contiguous image".to_owned())?;
            let proofed = grainy_cms::soft_proof(
                samples,
                &src_prof,
                &proof_prof,
                disp_prof,
                grainy_cms::ProofOptions {
                    intent: grainy_cms::RenderingIntent::RelativeColorimetric,
                    black_point_compensation: soft_proof.bpc,
                    gamut_warning: soft_proof.gamut_warning,
                },
            )
            .map_err(|e| e.to_string())?;
            let img = ndarray::Array3::from_shape_vec(working.raw_dim(), proofed).map_err(|e| e.to_string())?;
            histogram::convert(&img).rgba
        } else {
            match monitor {
                Some(profile) => self.monitor.rgba(&working, space, profile)?,
                None => converted.rgba,
            }
        };
        self.last_stats = Some(WholeStats::new(job, bins, converted.channels));
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        Ok(Some(Frame {
            id: job.id,
            photo: job.photo,
            resolution: job.resolution,
            preview: Preview { width: converted.width, height: converted.height, rgba },
            bins,
            channels: converted.channels,
            clipping: converted.mask,
            scale: source.scale(),
            original: source.original,
            millis,
            hits,
            misses,
            hdr: None,
            native_hdr: None,
            gpu: None,
            tile_uv: None,
            full_size: (converted.width, converted.height),
            linear_raw: source.linear_raw,
        }))
    }
}

impl Drop for PreviewState {
    fn drop(&mut self) {
        self.drop_kept_tile();
    }
}

fn caught<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("internal error".to_owned()))
}

#[cfg(test)]
#[test]
fn a_neighbours_prepared_fit_matches_only_its_exact_view_size() {
    let path = Path::new("generated.png");
    let settings = grainy_core::defaults();
    let mut state = PreviewState::new(None, None);
    let original = Arc::new(Photo::Linear(grainy_testkit::input("garden")));
    let target = Arc::new(Source::resize_fit(&original, 96).unwrap());
    let hint = Arc::new(PrefetchedView { long: 96, ready: OnceLock::from(target.clone()) });
    state.sources.push(loaded_source(
        path,
        LoadSettings::new(path, &settings),
        1,
        Resolution::Fit,
        PREVIEW_SIZE,
        original.clone(),
        Default::default(),
        false,
    ));
    state.tokens = 1;
    state.sources[0].prefetched_view = Some(hint.clone());
    state.reduce(0, 64).unwrap();
    let actual = &state.reduced.as_ref().unwrap().2.photo;
    let expected = Source::resize_fit(&original, 64).unwrap();
    assert_eq!(actual.pixels(), expected.pixels());

    state.sources[0].prefetched_view = Some(hint);
    state.reduce(0, 96).unwrap();
    assert!(Arc::ptr_eq(&state.reduced.as_ref().unwrap().2.photo, &target));
}

#[cfg(test)]
#[test]
fn monitor_and_histogram_share_one_develop_and_zoom_keeps_the_fit_stages() {
    let path = PathBuf::from("generated.png");
    let settings = grainy_core::defaults();
    let mut job =
        PreviewJob { id: 1, photo: 1, path: path.clone(), settings, resolution: Resolution::Fit, crop: Crop::Cropped };
    let mut state = PreviewState::new(None, None);
    for (token, resolution) in [(1, Resolution::Fit), (2, Resolution::Full)] {
        state.sources.push(Source {
            path: path.clone(),
            resolution,
            load_settings: LoadSettings::new(&path, &job.settings),
            photo: Arc::new(Photo::Linear(grainy_testkit::input("garden"))),
            token,
            original: (257, 193),
            load_limit: PREVIEW_SIZE,
            prefetched_view: None,
            linear_raw: None,
        });
    }
    let profile = grainy_cms::profile("Display P3").unwrap();
    let proof = crate::render::SoftProof::default();
    let inputs = |monitor| RenderInputs {
        monitor,
        soft_proof: &proof,
        hdr_view: Default::default(),
        view: None,
        tile_roi: None,
        promotion: None,
    };
    let first = state.render(&job, inputs(Some(&profile))).unwrap().unwrap();
    assert_eq!((first.hits, first.misses), (0, 1), "one tone operation in the cold neutral frame");
    job.resolution = Resolution::Full;
    state.render(&job, inputs(None)).unwrap().unwrap();
    job.resolution = Resolution::Fit;
    let plain = state.render(&job, inputs(None)).unwrap().unwrap();
    assert_eq!((plain.hits, plain.misses), (1, 1));
    assert_eq!(plain.bins, first.bins);
    assert_eq!(plain.clipping, first.clipping);
}

fn preview_loop(shared: &Arc<Shared>) {
    #[cfg(test)]
    struct ExitNotify(Option<WaitHook>);
    #[cfg(test)]
    impl Drop for ExitNotify {
        fn drop(&mut self) {
            if let Some(hook) = self.0.take() {
                hook();
            }
        }
    }
    #[cfg(test)]
    let _exit_notify = ExitNotify(shared.test_ops.on_preview_exit.clone());

    let mut state = PreviewState::new(shared.gpu.clone(), shared.shared_wgpu.clone());
    state.library.clone_from(&shared.library);
    state.worker = Arc::downgrade(shared);
    if let Some(waker) = lock(&shared.waker).clone() {
        waker();
    }
    let mut prepare_at = None;
    // The UI only cancels a signal. Keep GPU buffers and their destruction on this
    // worker, and answer any waiting foreground request before retiring a stale tile.
    let mut prepared: Option<(Arc<IdleTile>, WarmTile)> = None;
    loop {
        let mut queued = {
            let mut queues = lock(&shared.queues);
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    drop(queues);
                    if prepared.take().is_some() {
                        if let Some(gpu) = &state.gpu {
                            gpu.poll_device();
                        }
                    }
                    state.drop_kept_tile();
                    return;
                }
                if let Some(job) = queues.preview.take() {
                    queues.running += 1;
                    break job;
                }
                if prepared.as_ref().is_some_and(|(p, _)| {
                    p.work.cancelled() || queues.idle_tile.as_ref().is_none_or(|cur| !Arc::ptr_eq(cur, p))
                }) {
                    drop(queues);
                    prepared = None;
                    if let Some(gpu) = &state.gpu {
                        gpu.poll_device();
                    }
                    grainy_core::timing::preview_event("idle_tile_released", 0);
                    queues = lock(&shared.queues);
                    continue;
                }
                if state.kept_tile.is_some() && state.gpu.as_ref().is_none_or(|g| !g.can_accept_full_cache()) {
                    drop(queues);
                    state.drop_kept_tile();
                    queues = lock(&shared.queues);
                    continue;
                }
                if state.verifying.as_ref().is_some_and(|v| {
                    v.outcome.get().is_some()
                        && (v.handle.is_some() || matches!(v.outcome.get(), Some(VerifyOutcome::Rejected)))
                }) {
                    drop(queues);
                    state.reap_finished_verifying();
                    queues = lock(&shared.queues);
                    continue;
                }
                if !queues.prefetch.is_empty() {
                    // Nothing newer is waiting: read one neighbour ahead, then look again.
                    let ahead = queues.prefetch.remove(0);
                    queues.running += 1;
                    drop(queues);
                    if caught(|| Ok(state.prefetch(&ahead))).unwrap_or(false) {
                        shared.prefetched.fetch_add(1, Ordering::SeqCst);
                        let view = *lock(&shared.view);
                        if let Some(shown) = view.filter(|_| lock(&shared.queues).preview.is_none()) {
                            let _ = caught(|| state.prepare_neighbour_view(shown, &ahead.settings));
                        }
                    }
                    {
                        let mut q = lock(&shared.queues);
                        q.running -= 1;
                    }
                    if let Some(waker) = lock(&shared.waker).clone() {
                        waker();
                    }
                    queues = lock(&shared.queues);
                    continue;
                }
                let now = Instant::now();
                if prepare_at.is_some_and(|at| at <= now) {
                    prepare_at = None;
                    if state.zoom_source.as_ref().is_some_and(|slot| !ZoomSource::start(slot, shared)) {
                        prepare_at = Some(now + Duration::from_millis(250));
                    }
                    continue;
                }
                // A decoder or a competing worker signals completion. An expired tile
                // deadline must neither consume the attempt nor spin while blocked.
                let decoded = state
                    .zoom_source
                    .as_ref()
                    .is_some_and(|s| s.done.load(Ordering::Acquire) && s.decoded.get().is_some_and(Option::is_some));
                let tile = queues.eligible_tile(decoded);
                let tile_at = tile.map(|p| p.deadline);
                if let Some(plan) = tile.filter(|p| p.deadline <= now).cloned() {
                    plan.phase.store(PREPARING, Ordering::Release);
                    #[cfg(feature = "zoom-diagnostics")]
                    grainy_core::timing::preview_event("idle_tile_attempt", plan.fit.id);
                    drop(queues);
                    if let Ok(Some(tile)) = caught(|| Ok(state.warm_tile(&plan))) {
                        plan.phase.store(READY, Ordering::Release);
                        grainy_core::timing::preview_event("idle_tile_ready", plan.fit.id);
                        state.drop_kept_tile();
                        prepared = Some((plan.clone(), tile));
                        #[cfg(test)]
                        {
                            if let Some(gpu) = state.gpu.as_ref().and_then(|g| g.gpu_arc()) {
                                *lock(&shared.test_gpu) = Some(gpu);
                            }
                            if let Some(hook) = &shared.test_ops.on_idle_tile_ready {
                                hook(plan.fit.id);
                            }
                        }
                    } else {
                        plan.phase.store(SKIPPED, Ordering::Release);
                    }
                    queues = lock(&shared.queues);
                    continue;
                }
                if let Some(deadline) = prepare_at.into_iter().chain(tile_at).min() {
                    queues = shared
                        .preview_ready
                        .wait_timeout(queues, deadline.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                } else {
                    queues = shared.preview_ready.wait(queues).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        shared.renders.fetch_add(1, Ordering::SeqCst);
        // The first RAW decode can span several layout and monitor-profile updates.
        // Use the newest compatible Fit request before allocating any GPU stage buffers.
        let opening = caught(|| {
            if state.sources.is_empty()
                && queued.job.resolution == Resolution::Fit
                && state.gpu.as_ref().is_some_and(|gpu| gpu.has_shared_device())
            {
                state.source(&queued.job)?;
                if let Some(latest) = lock(&shared.queues).preview.take_if(|p| {
                    p.job.resolution == Resolution::Fit
                        && p.job.photo == queued.job.photo
                        && p.job.path == queued.job.path
                }) {
                    queued = latest;
                    grainy_core::timing::preview_event("opening_fit_coalesced", queued.job.id);
                }
            }
            Ok(())
        });
        let QueuedPreview { job, view, tile_roi, warm } = queued;
        let promotion = match warm {
            Some(plan) => prepared.take_if(|(owner, _)| Arc::ptr_eq(owner, &plan)).map(|(_, tile)| tile),
            None => {
                if let Some((_, tile)) = prepared.take_if(|(owner, _)| owner.work.promoted()) {
                    state.replace_kept_tile(tile);
                }
                None
            }
        };
        let monitor = lock(&shared.monitor).clone();
        let soft_proof = lock(&shared.soft_proof).clone();
        let hdr_view = *lock(&shared.hdr_view);
        {
            let mut seed = lock(&shared.analysis_seed);
            if seed
                .as_ref()
                .is_some_and(|(p, s, _)| *p != job.path || *s != LoadSettings::new(&job.path, &job.settings))
            {
                *seed = None;
            }
        }
        let mut zoom_candidate = None;
        grainy_core::timing::preview_event(if tile_roi.is_some() { "worker_tile" } else { "worker_whole" }, job.id);
        let reply = match opening.and_then(|()| {
            caught(|| {
                state.render(
                    &job,
                    RenderInputs {
                        monitor: monitor.as_ref(),
                        soft_proof: &soft_proof,
                        hdr_view,
                        view,
                        tile_roi,
                        promotion,
                    },
                )
            })
        }) {
            Ok(Some(mut frame)) => {
                #[cfg(test)]
                if let Some(gpu) = state.gpu.as_ref().and_then(|g| g.gpu_arc()) {
                    *lock(&shared.test_gpu) = Some(gpu);
                }
                #[cfg(test)]
                let allow_zoom = frame.gpu.is_some() || shared.test_ops.allow_cpu_zoom;
                #[cfg(not(test))]
                let allow_zoom = frame.gpu.is_some();
                if view.is_some() && allow_zoom {
                    zoom_candidate = Some(frame.original);
                }
                // A failed shared device leaves the worker on CPU. A viewport request arriving
                // during the full CPU develop would develop and present this same whole image again.
                if frame.resolution == Resolution::Full
                    && frame.gpu.is_none()
                    && state.gpu.as_ref().is_some_and(|gpu| gpu.failed())
                    && !crate::basic_preview::eligible(&grainy_engine::working_settings(&job.settings.0))
                {
                    let mut queues = lock(&shared.queues);
                    if let Some(next) = queues.preview.take_if(|next| {
                        let next = &next.job;
                        next.photo == job.photo
                            && next.path == job.path
                            && next.settings == job.settings
                            && next.crop == job.crop
                            && next.resolution == job.resolution
                            && *lock(&shared.monitor) == monitor
                            && *lock(&shared.soft_proof) == soft_proof
                            && *lock(&shared.hdr_view) == hdr_view
                    }) {
                        frame.id = next.job.id;
                    }
                }
                log::info!(
                    "render {}x{} ({:?}) in {:.0} ms, cache hits {} misses {}",
                    frame.preview.width,
                    frame.preview.height,
                    frame.resolution,
                    frame.millis,
                    frame.hits,
                    frame.misses
                );
                Reply::Frame(Arc::new(frame))
            }
            Ok(None) => {
                // Superseded by a newer preview or shutdown during source verification.
                lock(&shared.queues).running -= 1;
                shared.preview_ready.notify_one();
                continue;
            }
            Err(message) => {
                state.drop_kept_tile();
                log::warn!("render of {} failed: {message}", job.path.display());
                Reply::Failed { id: job.id, photo: job.photo, message }
            }
        };
        if let Some(seed) = state.analysis_seed.take() {
            *lock(&shared.analysis_seed) = Some(seed);
        }
        grainy_core::timing::preview_event("answer", job.id);
        shared.answer(reply);
        if zoom_candidate.is_some_and(|original| state.prepare_zoom(&job, original)) {
            #[cfg(test)]
            let delay = shared.test_ops.zoom_delay;
            #[cfg(not(test))]
            let delay = Duration::from_millis(750);
            prepare_at = Some(Instant::now() + delay);
        }
    }
}

/// The thumbnail thread's loaded sources, most recently used last.
struct ThumbnailState {
    library: Option<PathBuf>,
    sources: Vec<Source>,
}

impl ThumbnailState {
    fn source(&mut self, path: &Path, settings: &Settings) -> Result<usize, String> {
        let key = LoadSettings::new(path, settings);
        if let Some(at) = self.sources.iter().position(|s| s.path == path && s.load_settings == key) {
            let source = self.sources.remove(at);
            self.sources.push(source);
            return Ok(self.sources.len() - 1);
        }
        let source = load(
            path,
            Some(THUMB_SIZE),
            settings,
            0,
            Resolution::Fit,
            offline_for(path, self.library.as_deref(), None),
        )?;
        if self.sources.len() >= THUMB_SOURCES {
            self.sources.remove(0);
        }
        self.sources.push(source);
        Ok(self.sources.len() - 1)
    }

    /// Develops `path` with `settings` at the thumbnail size.
    /// For unedited RAW files, extracts the camera's embedded JPEG/RGB preview (~1–3 ms vs ~400 ms)
    /// and falls back to full LibRaw develop whenever any edit is applied or no usable preview exists.
    fn render(&mut self, path: &Path, settings: &Settings) -> (Result<Preview, String>, Option<(u32, u32)>) {
        if let Some((preview, original)) = try_fast_raw_thumbnail(path, settings) {
            return (Ok(preview), original);
        }
        let at = match self.source(path, settings) {
            Ok(at) => at,
            Err(message) => return (Err(message), None),
        };
        let source = &self.sources[at];
        let result = develop(source.photo.source(), &settings.0, &source.options()).map_err(|e| e.to_string());
        let preview = result.map(|image| {
            let converted = histogram::convert(&image);
            Preview { width: converted.width, height: converted.height, rgba: converted.rgba }
        });
        (preview, Some(source.original))
    }

    fn make(&mut self, job: &ThumbnailJob) -> (Result<Preview, String>, Option<(u32, u32)>, String) {
        match &job.cache {
            None => {
                let (preview, original) = self.render(&job.path, &job.settings);
                (preview, original, String::new())
            }
            Some(cache) => self.cached(cache),
        }
    }

    /// The library's thumbnail (`PhotoModel.thumbnail` and `preview_store.rebuild`): the stored one when it is
    /// current; otherwise a render with the stored settings, published when the library is writable. The
    /// snapshot is taken before rendering, so a render made stale by a newer edit is not stored.
    fn cached(&mut self, cache: &ThumbCache) -> (Result<Preview, String>, Option<(u32, u32)>, String) {
        // Hold the publication lock only around cache inspection and final publish, never across RAW decode,
        // so the parallel thumbnail worker pool runs at full multi-core throughput.
        let mut decoded = None;
        let inspection = {
            let _publication = crate::thumbjpeg::inspection();
            let snapshot = match grainy_catalog::preview::snapshot_from(
                cache.snapshot.as_deref().unwrap_or(&cache.directory),
                &cache.directory,
                cache.id,
                true,
            ) {
                Ok(snapshot) => snapshot,
                Err(error) => return (Err(error.to_string()), None, "읽기 오류".into()),
            };
            match grainy_catalog::preview::inspect_snapshot_with_image(&cache.directory, cache.id, snapshot, |image| {
                decoded = Some(image)
            }) {
                Ok(inspection) => inspection,
                Err(error) => return (Err(error.to_string()), None, "읽기 오류".into()),
            }
        };
        let status = inspection.state["status"].as_str().unwrap_or("").to_owned();
        let rebuild = inspection.state["rebuild"].as_bool().unwrap_or(false);
        let stored = || -> Option<Preview> {
            let rgba = decoded?.into_rgba8();
            Some(Preview { width: rgba.width() as usize, height: rgba.height() as usize, rgba: rgba.into_raw() })
        };
        if !rebuild {
            return match stored() {
                Some(preview) => (Ok(preview), None, status),
                None => (Err(status.clone()), None, status),
            };
        }
        let snapshot = &inspection.state["snapshot"];
        let Some(path) = snapshot["path"].as_str().map(PathBuf::from) else {
            return (Err(status.clone()), None, status);
        };
        let settings = match &snapshot["settings"] {
            Value::Object(map) => grainy_core::normalized(map),
            _ => grainy_core::normalized(&Map::new()),
        };
        if snapshot["source"].is_null() && !snapshot["offline"].is_null() {
            register_offline(&path, &cache.directory, cache.id);
        }
        let (mut preview, original) = self.render(&path, &settings);
        let mut stored_copy = None;
        if let (Ok(rendered), true) = (&preview, cache.writable) {
            let preview = rendered;
            let icc = grainy_engine::files::Cms::for_loading()
                .profile_bytes(&grainy_codecs::Profile::Named("sRGB".into()))
                .ok();
            match crate::thumbjpeg::encode_rgba(&preview.rgba, preview.width, preview.height, icc) {
                Ok(jpeg) => {
                    let published = {
                        let _publication = crate::thumbjpeg::publication();
                        grainy_catalog::preview::publish(&cache.directory, snapshot, &jpeg, None, "sRGB")
                    };
                    match published {
                        // What is shown is what is stored, as on the next start: whether a thumbnail was just
                        // rendered or read back must not change its pixels (the JPEG rounds them).
                        Ok(_) => {
                            if let Ok((width, height, rgba)) = crate::thumbjpeg::decode(&jpeg) {
                                stored_copy = Some(Preview { width, height, rgba });
                            }
                        }
                        Err(error) => log::warn!("thumbnail of photo {} not stored: {error}", cache.id),
                    }
                }
                Err(error) => log::warn!("thumbnail of photo {} not encoded: {error}", cache.id),
            }
        }
        if let Some(copy) = stored_copy {
            preview = Ok(copy);
        }
        match preview {
            Ok(preview) => (Ok(preview), original, String::new()),
            // A failed render keeps the stored picture with its status (`원본 없음 · 이전 미리보기`).
            Err(message) => match stored() {
                Some(old) => (Ok(old), None, status),
                None => (Err(message), None, status),
            },
        }
    }
}

fn is_unedited_raw_for_thumb(settings: &Settings) -> bool {
    let defaults = grainy_core::defaults();
    let current = grainy_core::normalized(&settings.0);
    for (key, value) in &current.0 {
        if matches!(key.as_str(), "tone_version" | "detail_version") {
            continue;
        }
        if defaults.0.get(key) != Some(value) {
            return false;
        }
    }
    true
}

fn try_fast_raw_thumbnail(path: &Path, settings: &Settings) -> Option<(Preview, Option<(u32, u32)>)> {
    if !crate::commands::raw::is_raw_path(path) || !is_unedited_raw_for_thumb(settings) {
        return None;
    }
    let extracted = grainy_raw::extract_thumbnail(path).ok()?;
    let (dyn_img, jpeg_exif_orient) = match extracted.image {
        grainy_raw::EmbeddedThumb::Jpeg(bytes) => {
            let orient = parse_jpeg_exif_orientation(&bytes);
            let img =
                image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg).decode().ok()?;
            (img, orient)
        }
        grainy_raw::EmbeddedThumb::Rgb8 { width, height, data } => {
            let rgb = image::RgbImage::from_raw(width, height, data)?;
            (image::DynamicImage::ImageRgb8(rgb), None)
        }
    };
    if dyn_img.width().max(dyn_img.height()) < 160 {
        return None;
    }
    let (fw, fh) = extracted.full_size;
    let already_oriented = fw > 0
        && fh > 0
        && fw != fh
        && dyn_img.width() != dyn_img.height()
        && (dyn_img.width() > dyn_img.height()) == (fw > fh);
    let oriented = if let Some(orient) = jpeg_exif_orient.filter(|&o| o > 1 && o <= 8) {
        apply_exif_orientation(dyn_img, orient)
    } else if (extracted.flip & 4) != 0 && already_oriented {
        // Embedded preview was already rotated by the camera (e.g. Apple ProRAW / Leica / Canon).
        dyn_img
    } else {
        apply_exif_orientation(dyn_img, grainy_raw::exif_orientation(extracted.flip))
    };
    let (w, h) = (oriented.width() as usize, oriented.height() as usize);
    let long = w.max(h);
    let resized = if long > THUMB_SIZE {
        let scale = THUMB_SIZE as f64 / long as f64;
        let nw = ((w as f64 * scale).round() as u32).max(1);
        let nh = ((h as f64 * scale).round() as u32).max(1);
        oriented.resize_exact(nw, nh, image::imageops::FilterType::Triangle)
    } else {
        oriented
    };
    let rgba = resized.to_rgba8();
    let full = (fw > 0 && fh > 0).then_some((fw, fh));
    Some((Preview { width: rgba.width() as usize, height: rgba.height() as usize, rgba: rgba.into_raw() }, full))
}

fn apply_exif_orientation(img: image::DynamicImage, orient: u16) -> image::DynamicImage {
    match orient {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// Lightweight parser for JPEG APP1 EXIF orientation (tag 0x0112) in embedded RAW previews.
fn parse_jpeg_exif_orientation(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 12 || &bytes[0..2] != b"\xff\xd8" {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= bytes.len() && bytes[i] == 0xff {
        let marker = bytes[i + 1];
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if seg_len < 2 || i + 2 + seg_len > bytes.len() {
            break;
        }
        if marker == 0xe1 && seg_len >= 16 && bytes.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            let tiff = &bytes[i + 10..i + 2 + seg_len];
            let le = match tiff.get(0..2) {
                Some(b"II") => true,
                Some(b"MM") => false,
                _ => return None,
            };
            let u16_at = |off: usize| -> Option<u16> {
                let s = tiff.get(off..off + 2)?;
                Some(if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
            };
            let u32_at = |off: usize| -> Option<u32> {
                let s = tiff.get(off..off + 4)?;
                Some(if le {
                    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
                } else {
                    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
                })
            };
            let ifd = u32_at(4)? as usize;
            let count = u16_at(ifd)? as usize;
            for entry in 0..count {
                let at = ifd.checked_add(2)?.checked_add(entry * 12)?;
                if u16_at(at)? == 0x0112 {
                    return u16_at(at + 8);
                }
            }
            return None;
        }
        i += 2 + seg_len;
    }
    None
}

fn thumbnail_loop(shared: &Shared) {
    let mut state = ThumbnailState { sources: Vec::new(), library: shared.library.clone() };
    loop {
        let job = {
            let mut queues = lock(&shared.queues);
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if !queues.thumbnails.is_empty() {
                    queues.running += 1;
                    break queues.thumbnails.remove(0);
                }
                queues = shared.thumbnail_ready.wait(queues).unwrap_or_else(|e| e.into_inner());
            }
        };
        let monitor = lock(&shared.monitor).clone();
        let (result, original, status) = catch_unwind(AssertUnwindSafe(|| state.make(&job)))
            .unwrap_or_else(|_| (Err("internal error".into()), None, String::new()));
        // Stored thumbnails are sRGB; the screen shows them through the monitor profile (`PhotoModel.thumbnail`).
        let result = match (result, &monitor) {
            (Ok(preview), Some(profile)) => crate::display::monitor_preview(preview, profile),
            (result, _) => result,
        };
        shared.thumbnails.fetch_add(1, Ordering::SeqCst);
        shared.answer(Reply::Thumbnail(Thumbnail { photo: job.photo, key: job.key, result, original, status }));
    }
}

/// How many sources the second preview lane keeps (the compare view's, a reference window's, a few survey cells).
const SIDE_SOURCES: usize = 6;

/// The second preview lane (`render_photo` in the oracle's worker threads): loads at the asked size and develops
/// on the CPU path, so it never waits for or disturbs the open photo's preview lane.
fn side_loop(shared: &Shared) {
    let mut sources: Vec<(Option<usize>, Source)> = Vec::new();
    loop {
        let job = {
            let mut queues = lock(&shared.queues);
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if !queues.side.is_empty() {
                    queues.running += 1;
                    break queues.side.remove(0);
                }
                queues = shared.side_ready.wait(queues).unwrap_or_else(|e| e.into_inner());
            }
        };
        let monitor = lock(&shared.monitor).clone();
        let result = caught(|| {
            let key = LoadSettings::new(&job.path, &job.settings);
            let at = match sources
                .iter()
                .position(|(size, s)| *size == job.max_size && s.path == job.path && s.load_settings == key)
            {
                Some(at) => at,
                None => {
                    let source = load(
                        &job.path,
                        job.max_size,
                        &job.settings,
                        0,
                        Resolution::Fit,
                        offline_for(&job.path, shared.library.as_deref(), None),
                    )?;
                    if sources.len() >= SIDE_SOURCES {
                        sources.remove(0);
                    }
                    sources.push((job.max_size, source));
                    sources.len() - 1
                }
            };
            let entry = sources.remove(at);
            sources.push(entry);
            let source = &sources[sources.len() - 1].1;
            let options = match &monitor {
                Some(profile) => Options { output: Output::Icc(profile), ..source.options() },
                None => source.options(),
            };
            let image = develop(source.photo.source(), &job.settings.0, &options).map_err(|e| e.to_string())?;
            let converted = histogram::convert(&image);
            Ok((Preview { width: converted.width, height: converted.height, rgba: converted.rgba }, source.scale()))
        });
        let frame = match result {
            Ok((preview, scale)) => SideFrame { slot: job.slot, id: job.id, result: Ok(preview), scale },
            Err(message) => {
                log::warn!("second picture of {} failed: {message}", job.path.display());
                SideFrame { slot: job.slot, id: job.id, result: Err(message), scale: 1.0 }
            }
        };
        lock(&shared.side_replies).push(frame);
        lock(&shared.queues).running -= 1;
        shared.preview_ready.notify_one();
        if let Some(waker) = lock(&shared.waker).clone() {
            waker();
        }
    }
}

// ---- offline editing (work package 22) -------------------------------------------------------------------------

/// Originals that are missing but have an offline packet (`previews/<id>.npz`): (original, library, id).
static OFFLINE: Mutex<Vec<(PathBuf, PathBuf, i64)>> = Mutex::new(Vec::new());

/// Notes that photo `id` of the library in `directory` has an offline packet for `original`
/// (`activate`'s `offline=` and `preview_store.rebuild`'s `state['offline']`): while `original` is missing, the
/// workers develop the packet instead (`preview_store.load_offline`).
pub fn register_offline(original: &Path, directory: &Path, id: i64) {
    let mut list = lock(&OFFLINE);
    list.retain(|(path, lib, _)| path != original || lib != directory);
    list.push((original.to_path_buf(), directory.to_path_buf(), id));
    if list.len() > 256 {
        list.remove(0);
    }
}

/// The packet to load for `path`: when the original is not there and a packet was noted for it.
fn offline_for(path: &Path, library: Option<&Path>, id: Option<i64>) -> Option<(PathBuf, i64)> {
    let directory = library?;
    let id =
        id.or_else(|| lock(&OFFLINE).iter().rev().find(|(p, lib, _)| p == path && lib == directory).map(|v| v.2))?;
    if grainy_library::file_access::present(path) {
        return None;
    }
    directory.join("previews").join(format!("{id}.npz")).is_file().then(|| (directory.to_owned(), id))
}

/// Port of `preview_store.load_offline`: the packet's pixels as a develop source (`rawcolor.CameraSource` for a
/// native RAW packet), converted to the settings' working space, with its info (`offline_preview`,
/// `offline_fingerprint`).
pub fn offline_photo(directory: &Path, id: i64, settings: &Settings) -> Result<grainy_engine::files::Loaded, String> {
    use grainy_catalog::preview::{load_offline, Pixels};
    fn image(p: Pixels) -> Result<grainy_core::Image, String> {
        ndarray::Array3::from_shape_vec((p.shape[0], p.shape[1], p.shape[2]), p.values).map_err(|e| e.to_string())
    }
    let mut failure = None;
    let convert = |p: Pixels, from: &str, to: &str| -> grainy_catalog::Result<Pixels> {
        let converted = image(p).and_then(|source| {
            let profile = |name: &str| grainy_cms::profile(name).map_err(|e| e.to_string());
            grainy_cms::convert(&source, &profile(from)?, &profile(to)?).map_err(|e| e.to_string())
        });
        match converted {
            Ok(out) => {
                let (h, w, c) = out.dim();
                Ok(Pixels { shape: [h, w, c], values: out.into_raw_vec_and_offset().0, half: false })
            }
            Err(message) => {
                failure = Some(message);
                Ok(Pixels { shape: [0, 0, 3], values: Vec::new(), half: false })
            }
        }
    };
    let (pixels, info) = load_offline(directory, id, settings, convert).map_err(|e| e.to_string())?;
    if let Some(message) = failure {
        return Err(message);
    }
    let pixels = image(pixels)?;
    let photo = if grainy_core::settings::truthy(&info["raw_native"]) {
        let raw = grainy_raw::rawcolor::CameraInfo::from_offline(
            info["raw_info"].clone(),
            info["source_orientation"].as_u64(),
        )
        .map_err(|e| e.to_string())?;
        Photo::Camera(Box::new(grainy_engine::CameraSource::new(pixels, raw).map_err(|e| e.to_string())?))
    } else {
        Photo::Linear(pixels)
    };
    let metadata = match info {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    Ok(grainy_engine::files::Loaded { photo, metadata })
}

/// Port of `preview_store.rebuild(directory, ident, cancel, force)` (선택 사진 미리보기 다시 만들기): the stored
/// thumbnail of one photo made again from its original (or its offline packet), and published. Returns the oracle's
/// status (`갱신 완료`, `최신`, `원본 없음`, `중단`…).
pub fn rebuild_preview(cache: &ThumbCache, force: bool, cancel: &AtomicBool) -> String {
    if cancel.load(Ordering::SeqCst) {
        return "중단".into();
    }
    let snapshot = {
        let _publication = crate::thumbjpeg::publication();
        let inspection = match grainy_catalog::preview::inspect(&cache.directory, cache.id) {
            Ok(inspection) => inspection,
            Err(error) => return format!("오류: {error}"),
        };
        let status = inspection.state["status"].as_str().unwrap_or("").to_owned();
        if !force && inspection.state["rebuild"] != true {
            return if status.is_empty() { "최신".into() } else { status };
        }
        match grainy_catalog::preview::snapshot(&cache.directory, cache.id, true) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return "제거됨".into(),
            Err(error) => return format!("오류: {error}"),
        }
    };
    let path = PathBuf::from(snapshot["path"].as_str().unwrap_or(""));
    if snapshot["source"].is_null() {
        if snapshot["offline"].is_null() {
            return if snapshot["denied"] == true { "접근 권한 필요" } else { "원본 없음" }.into();
        }
        register_offline(&path, &cache.directory, cache.id);
    }
    let settings = match &snapshot["settings"] {
        Value::Object(map) => grainy_core::normalized(map),
        _ => grainy_core::normalized(&Map::new()),
    };
    let mut state = ThumbnailState { sources: Vec::new(), library: Some(cache.directory.clone()) };
    let (preview, _) = state.render(&path, &settings);
    let preview = match preview {
        Ok(preview) => preview,
        Err(message) => return format!("오류: {message}"),
    };
    if cancel.load(Ordering::SeqCst) {
        return "중단".into();
    }
    let icc =
        grainy_engine::files::Cms::for_loading().profile_bytes(&grainy_codecs::Profile::Named("sRGB".into())).ok();
    let jpeg = match crate::thumbjpeg::encode_rgba(&preview.rgba, preview.width, preview.height, icc) {
        Ok(jpeg) => jpeg,
        Err(error) => return format!("오류: {error}"),
    };
    let _publication = crate::thumbjpeg::publication();
    match grainy_catalog::preview::publish(&cache.directory, &snapshot, &jpeg, None, "sRGB") {
        Ok(true) => "갱신 완료".into(),
        Ok(false) => "변경됨 · 다시 확인".into(),
        Err(error) => format!("오류: {error}"),
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_worker_waits_for_the_import_thumbnail_before_reading_the_new_row() {
        let root = std::env::temp_dir().join(format!("grainy-review-thumbnail-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("generated.png");
        image::RgbImage::from_pixel(8, 6, image::Rgb([50, 100, 150])).save(&source).unwrap();
        let catalog = grainy_catalog::Catalog::new(root.join("library")).unwrap();
        let publication = crate::thumbjpeg::publication();
        let id = catalog.add(source.to_str().unwrap(), None, None, true).unwrap();
        let cache = ThumbCache { snapshot: None, directory: catalog.directory().to_path_buf(), id, writable: true };
        let (begun, start) = mpsc::channel();
        let (send, answer) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            begun.send(()).unwrap();
            let mut state = ThumbnailState { sources: Vec::new(), library: None };
            send.send(state.cached(&cache)).unwrap();
        });
        start.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(answer.recv_timeout(Duration::from_millis(250)), Err(mpsc::RecvTimeoutError::Timeout)));
        // Distinct dimensions make an early worker rebuild distinguishable from the import's packet.
        let jpeg = crate::thumbjpeg::encode(&ndarray::Array3::from_elem((5, 7, 3), 80), None).unwrap();
        let snapshot = grainy_catalog::preview::snapshot(catalog.directory(), id, true).unwrap().unwrap();
        assert!(grainy_catalog::preview::publish(catalog.directory(), &snapshot, &jpeg, None, "sRGB").unwrap());
        drop(publication);
        let (preview, _, _) = answer.recv_timeout(Duration::from_secs(10)).unwrap();
        let preview = preview.unwrap();
        assert_eq!((preview.width, preview.height, preview.rgba), crate::thumbjpeg::decode(&jpeg).unwrap());
        worker.join().unwrap();
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
#[test]
fn offline_sources_are_scoped_to_the_requesting_library() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("missing.png");
    let a = root.path().join("a");
    let b = root.path().join("b");
    for (dir, id) in [(&a, 7), (&b, 9)] {
        std::fs::create_dir_all(dir.join("previews")).unwrap();
        std::fs::write(dir.join("previews").join(format!("{id}.npz")), b"marker").unwrap();
        register_offline(&source, dir, id);
    }
    assert_eq!(offline_for(&source, Some(&a), None), Some((a.clone(), 7)));
    assert_eq!(offline_for(&source, Some(&b), Some(9)), Some((b, 9)));
    assert_eq!(offline_for(&source, None, None), None);
}

#[cfg(test)]
#[path = "worker_verify_tests.rs"]
mod zoom_verify_tests;
