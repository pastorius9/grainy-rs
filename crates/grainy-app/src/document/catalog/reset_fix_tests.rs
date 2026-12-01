use super::*;
use crate::app::GrainyApp;
use crate::render::{Frame, Preview, PreviewJob, Renderer, Reply, TestCard, Thumbnail, ThumbnailJob};
use eframe::egui;
use std::sync::{Condvar, Mutex};

/// A deterministic test renderer that can pause preview replies so tests can inspect frames while a
/// preview is in flight or just bound, through the real `GrainyApp::show` loop.
#[derive(Default)]
struct ControlledRenderer {
    paused: Arc<AtomicBool>,
    pending_previews: Vec<PreviewJob>,
    replies: Vec<Reply>,
    preview_requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl ControlledRenderer {
    fn new(paused: Arc<AtomicBool>) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Self {
                paused,
                pending_previews: Vec::new(),
                replies: Vec::new(),
                preview_requests: Arc::clone(&count),
            },
            count,
        )
    }

    fn make_frame(job: &PreviewJob) -> Frame {
        let preview = TestCard::picture();
        let bins = crate::histogram::bins(&preview.rgba, preview.width, preview.height);
        let (w, h) = TestCard::SIZE;
        Frame {
            id: job.id,
            photo: job.photo,
            resolution: job.resolution,
            preview,
            bins,
            channels: ([false; 3], [false; 3]),
            clipping: vec![0; w * h],
            scale: 1.0,
            original: (w as u32, h as u32),
            millis: 0.0,
            hits: 0,
            misses: 0,
            hdr: None,
            native_hdr: None,
            gpu: None,
            tile_uv: None,
            full_size: (w, h),
            linear_raw: None,
        }
    }
}

impl Renderer for ControlledRenderer {
    fn preview(&mut self, job: PreviewJob) {
        self.preview_requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.paused.load(std::sync::atomic::Ordering::Acquire) {
            self.pending_previews.push(job);
        } else {
            self.replies.push(Reply::Frame(Arc::new(Self::make_frame(&job))));
        }
    }

    fn thumbnail(&mut self, job: ThumbnailJob) {
        let preview = Preview { width: 4, height: 4, rgba: vec![128; 4 * 4 * 4] };
        self.replies.push(Reply::Thumbnail(Thumbnail {
            photo: job.photo,
            key: job.key,
            result: Ok(preview),
            original: Some((1500, 1000)),
            status: String::new(),
        }));
    }

    fn poll(&mut self) -> Vec<Reply> {
        if !self.paused.load(std::sync::atomic::Ordering::Acquire) {
            for job in self.pending_previews.drain(..) {
                self.replies.push(Reply::Frame(Arc::new(Self::make_frame(&job))));
            }
        }
        std::mem::take(&mut self.replies)
    }

    fn idle(&self) -> bool {
        self.pending_previews.is_empty() && self.replies.is_empty()
    }
}

fn step_app(ctx: &egui::Context, app: &mut GrainyApp) -> Duration {
    let mut input = egui::RawInput::default();
    input.screen_rect = Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 800.0)));
    let mut output = ctx.run_ui(input, |ui| app.show(ui));
    output.textures_delta.clear();
    output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
}

fn settle_app(ctx: &egui::Context, app: &mut GrainyApp, max_steps: usize) -> Duration {
    let mut last = Duration::ZERO;
    for _ in 0..max_steps {
        last = step_app(ctx, app);
        if app.cx.idle() && !app.cx.doc.origin_ready_to_poll() && last >= Duration::from_secs(5) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    last
}

/// Baseline idle repaint delay of `GrainyApp::show` on a writable library (`folders::REFRESH = 5s`).
const IDLE_LIBRARY_REPAINT: Duration = Duration::from_secs(5);

#[test]
fn p1_missing_and_unreadable_dng_stop_repainting_and_keep_preview_deferred_flush() {
    for (case_name, kind) in [("missing", origin::DngKind::Missing), ("unreadable", origin::DngKind::Unreadable)] {
        let temp = tempfile::tempdir().unwrap();
        let dng = temp.path().join(format!("{case_name}.dng"));
        if kind == origin::DngKind::Unreadable {
            std::fs::write(&dng, b"corrupt-dng").unwrap();
        }
        let catalog = Catalog::new(temp.path().join("library")).unwrap();
        let mut settings = grainy_core::defaults();
        settings.set("exposure", 1.5);
        settings.set("blacks", -30);
        settings.set("sharpen", 60);
        settings.set("noise_color", 25);
        let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
        let id = catalog.add(dng.to_str().unwrap(), Some(&settings), Some(&info), false).unwrap() as u64;

        let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
        let prober: origin::DngProber = Arc::new(move |_| kind);
        doc.set_probe_pool(origin::DngProbePool::with_prober(2, 64, origin::system_clock(), prober));
        doc.refresh_now().unwrap();

        let paused = Arc::new(AtomicBool::new(false));
        let (renderer, _) = ControlledRenderer::new(Arc::clone(&paused));
        let ctx = egui::Context::default();
        let mut app = GrainyApp::with_document(&ctx, Box::new(renderer), Box::new(doc));
        app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;

        // Wait for probe to complete, then run real frames through GrainyApp::show.
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.cx.doc.pending_origin() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let delay = settle_app(&ctx, &mut app, 25);
        assert_eq!(
            delay,
            IDLE_LIBRARY_REPAINT,
            "{case_name}: app kept repainting after {case_name} DNG probe finished (delay={delay:?})"
        );
        assert!(
            !app.cx.doc.origin_ready_to_poll(),
            "{case_name}: origin_ready_to_poll stayed true after handling {case_name} probe"
        );
        assert!(
            !app.cx.edit_state().changed().contains_key("exposure"),
            "{case_name}: exposure light must remain off while linear_raw is unknown"
        );

        // An ordinary edit must still wait for the preview render before flushing.
        paused.store(true, std::sync::atomic::Ordering::Release);
        app.cx.edit_state_mut().set("contrast", 25);
        app.cx.request_preview();
        app.cx.edit_state_mut().commit("보정 변경");
        let _ = step_app(&ctx, &mut app);
        assert!(
            app.cx.doc.edit().has_journal(),
            "{case_name}: ordinary edit flushed while preview render was still in flight!"
        );
        assert_eq!(
            app.cx.doc.metadata_catalog().unwrap().photo(id as i64).unwrap().unwrap()["settings"]["contrast"].as_f64(),
            Some(0.0)
        );

        // Release preview: first frame binds (frame_presented=true), next frame flushes, then idle stops repainting.
        paused.store(false, std::sync::atomic::Ordering::Release);
        let _ = step_app(&ctx, &mut app);
        assert!(
            app.cx.doc.edit().has_journal(),
            "{case_name}: ordinary edit flushed on the same frame the preview was newly presented!"
        );
        let _ = step_app(&ctx, &mut app);
        assert!(!app.cx.doc.edit().has_journal(), "{case_name}: edit should flush once preview is shown");
        assert_eq!(
            app.cx.doc.metadata_catalog().unwrap().photo(id as i64).unwrap().unwrap()["settings"]["contrast"].as_f64(),
            Some(25.0)
        );
        let idle_delay = step_app(&ctx, &mut app);
        assert_eq!(idle_delay, IDLE_LIBRARY_REPAINT, "{case_name}: kept repainting after ordinary edit flushed");

        // Now trigger a reset on this missing/unreadable photo; after error is reported, stop repainting.
        assert!(app.cx.run("develop.reset"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.cx.doc.pending_origin() && Instant::now() < deadline {
            let _ = step_app(&ctx, &mut app);
            std::thread::sleep(Duration::from_millis(2));
        }
        let after_err = settle_app(&ctx, &mut app, 15);
        assert_eq!(
            after_err,
            IDLE_LIBRARY_REPAINT,
            "{case_name}: kept repainting after reset reported error (delay={after_err:?}, status={})",
            app.cx.status()
        );
        assert!(!app.cx.doc.origin_ready_to_poll());
        assert!(app.cx.doc.next_reset_deadline().is_none());
    }
}

#[test]
fn p1_finished_probe_never_flushes_during_slider_drag_or_preview_render_and_stops_after_timeout() {
    let temp = tempfile::tempdir().unwrap();
    let dng1 = temp.path().join("open.dng");
    let dng2 = temp.path().join("peer.dng");
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.0);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let id1 = catalog.add(dng1.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
    let id2 = catalog.add(dng2.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;

    let clock_now = Arc::new(Mutex::new(Instant::now()));
    let clock: origin::MonoClock = {
        let c = Arc::clone(&clock_now);
        Arc::new(move || *c.lock().unwrap())
    };
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let prober: origin::DngProber = {
        let gate = Arc::clone(&gate);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    };

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_mono_clock(Arc::clone(&clock));
    doc.set_probe_pool(origin::DngProbePool::with_prober(2, 64, Arc::clone(&clock), prober));
    doc.refresh_now().unwrap();

    let paused = Arc::new(AtomicBool::new(false));
    let (renderer, _) = ControlledRenderer::new(Arc::clone(&paused));
    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(renderer), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    let _ = settle_app(&ctx, &mut app, 15);

    // 1) Request reset on open photo while probe is blocked, then advance past 10s timeout -> stops repainting.
    assert!(app.cx.run("develop.reset"));
    let wait_delay = step_app(&ctx, &mut app);
    assert!(wait_delay > Duration::from_secs(1), "must wait for deadline, not poll: {wait_delay:?}");
    *clock_now.lock().unwrap() += Duration::from_secs(11);
    let _ = step_app(&ctx, &mut app);
    let after_timeout = settle_app(&ctx, &mut app, 10);
    assert_eq!(after_timeout, IDLE_LIBRARY_REPAINT, "kept repainting after 10s timeout (delay={after_timeout:?})");
    assert!(app.cx.doc.next_reset_deadline().is_none());

    // 2) Enqueue reset on peer (id2) while open photo is dragging a slider; release probe while dragging ->
    //    must NOT flush while dragging!
    assert_eq!(app.cx.doc.reset_photo(id2, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    app.cx.edit_state_mut().set("contrast", 40); // live drag, uncommitted (dirty=true, has_journal=false)
    assert!(app.cx.doc.edit().dirty());
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.cx.doc.origin_ready_to_poll() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.cx.doc.origin_ready_to_poll());
    let _ = step_app(&ctx, &mut app);
    assert_eq!(
        app.cx.doc.metadata_catalog().unwrap().photo(id2 as i64).unwrap().unwrap()["settings"]["exposure"].as_f64(),
        Some(-1.0),
        "finished probe flushed deferred reset while user was dragging a slider!"
    );

    // 3) Commit drag while preview is paused in flight -> finished probe must STILL not force a flush while
    //    preview is rendering!
    paused.store(true, std::sync::atomic::Ordering::Release);
    app.cx.edit_state_mut().set("contrast", 45);
    app.cx.request_preview();
    app.cx.edit_state_mut().commit("보정 변경");
    let _ = step_app(&ctx, &mut app);
    assert!(
        app.cx.doc.edit().has_journal(),
        "finished probe bypassed preview_busy and flushed journal while preview was rendering!"
    );
    assert_eq!(
        app.cx.doc.metadata_catalog().unwrap().photo(id1 as i64).unwrap().unwrap()["settings"]["contrast"].as_f64(),
        Some(0.0),
        "contrast written to SQLite while preview was still rendering!"
    );
    assert_eq!(
        app.cx.doc.metadata_catalog().unwrap().photo(id2 as i64).unwrap().unwrap()["settings"]["exposure"].as_f64(),
        Some(-1.0),
        "peer reset written to SQLite while preview was still rendering!"
    );

    // Release preview: frame binds on first step, flushes on next step, then stops repainting.
    paused.store(false, std::sync::atomic::Ordering::Release);
    let _ = step_app(&ctx, &mut app);
    assert!(app.cx.doc.edit().has_journal(), "must wait until after newly presented frame");
    let _ = step_app(&ctx, &mut app);
    assert!(!app.cx.doc.edit().has_journal());
    assert_eq!(
        app.cx.doc.metadata_catalog().unwrap().photo(id1 as i64).unwrap().unwrap()["settings"]["contrast"].as_f64(),
        Some(45.0)
    );
    assert_eq!(
        app.cx.doc.metadata_catalog().unwrap().photo(id2 as i64).unwrap().unwrap()["settings"]["exposure"].as_f64(),
        Some(0.75)
    );
    let final_delay = settle_app(&ctx, &mut app, 10);
    assert_eq!(final_delay, IDLE_LIBRARY_REPAINT, "kept repainting after everything settled (delay={final_delay:?})");
}
