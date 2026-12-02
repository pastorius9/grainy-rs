use super::*;
use crate::app::GrainyApp;
use crate::context::AppContext;
use crate::render::{Frame, Preview, PreviewJob, Renderer, Reply, TestCard, Thumbnail, ThumbnailJob};
use eframe::egui;
use std::sync::{Condvar, Mutex};

fn lang_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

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
            Self { paused, pending_previews: Vec::new(), replies: Vec::new(), preview_requests: Arc::clone(&count) },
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
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 800.0))),
        ..Default::default()
    };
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
            delay, IDLE_LIBRARY_REPAINT,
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

#[test]
fn p2_300_waiting_dngs_all_reset_past_10s_and_open_light_goes_first() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});

    let mut ids = Vec::new();
    for i in 0..300 {
        let path = temp.path().join(format!("batch_{i:03}.dng"));
        let id = catalog.add(path.to_str().unwrap(), Some(&edited), Some(&info), true).unwrap() as u64;
        ids.push(id);
    }
    let open_path = temp.path().join("priority_open.dng");
    let open_id = catalog.add(open_path.to_str().unwrap(), Some(&edited), Some(&info), true).unwrap() as u64;

    let clock_now = Arc::new(Mutex::new(Instant::now()));
    let clock: origin::MonoClock = {
        let c = Arc::clone(&clock_now);
        Arc::new(move || *c.lock().unwrap())
    };
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let probed_count = Arc::new(AtomicUsize::new(0));
    let prober: origin::DngProber = {
        let gate = Arc::clone(&gate);
        let clock_now = Arc::clone(&clock_now);
        let order = Arc::clone(&order);
        let probed_count = Arc::clone(&probed_count);
        Arc::new(move |path: &Path| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            drop(open);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            order.lock().unwrap().push(name.clone());
            probed_count.fetch_add(1, Ordering::SeqCst);
            // Advance synthetic clock by 50ms per read so 300 reads take 15 seconds (>10s total)
            // while reads keep finishing continuously!
            *clock_now.lock().unwrap() += Duration::from_millis(50);
            if name == "priority_open.dng" {
                origin::DngKind::Known(true)
            } else {
                let idx: usize = name.trim_start_matches("batch_").trim_end_matches(".dng").parse().unwrap_or(0);
                origin::DngKind::Known(idx.is_multiple_of(2))
            }
        })
    };

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_mono_clock(Arc::clone(&clock));
    // One reader thread: the synthetic clock moves 50 ms per finished read, so with two concurrent reads on
    // a busy CI runner one stalled read could see the other finish 200 reads and count as a 10 s read that
    // timed out (a test artifact; a real read must really take 10 s). One thread keeps each read at 50 ms.
    doc.set_probe_pool(origin::DngProbePool::with_prober(1, 64, Arc::clone(&clock), prober));
    doc.refresh_now().unwrap();

    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(TestCard::default()), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    // Select all 300 batch photos (open photo is batch_000) and start reset while gate is closed.
    app.cx.doc.select(0);
    app.cx.doc.select_range(299, false);
    assert_eq!(crate::commands::sync::reset_photos(&mut app.cx).unwrap(), 300);
    assert!(app.cx.status().contains("300"));

    // Now switch to photo #301 (`priority_open.dng`): its open light probe MUST jump ahead of the 300 queue!
    app.cx.select_photo(300);
    assert_eq!(app.cx.doc.current_id(), open_id);

    // Release reader gate!
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }

    let wait_end = Instant::now() + Duration::from_secs(15);
    while app.cx.doc.pending_origin() && Instant::now() < wait_end {
        let _ = step_app(&ctx, &mut app);
        std::thread::sleep(Duration::from_millis(2));
    }
    let final_delay = settle_app(&ctx, &mut app, 30);
    assert!(!app.cx.doc.pending_origin(), "pending_origin must clear after all 300 finish");
    assert_eq!(final_delay, IDLE_LIBRARY_REPAINT, "app kept repainting after 300-photo batch finished");

    // Verify priority_open.dng was probed near the front (at most behind the 4 threads already started before select).
    let seen = order.lock().unwrap();
    let open_pos = seen.iter().position(|n| n == "priority_open.dng").expect("open photo light probe was dropped!");
    assert!(open_pos < 10, "open photo light waited behind large reset queue (pos={open_pos}/301)");

    // Every single one of the 300 photos must have been reset to its exact linear/mosaic exposure!
    let mut reset_ok = 0usize;
    for (i, &id) in ids.iter().enumerate() {
        let expected = if i % 2 == 0 { 0.75 } else { 1.5 };
        let actual = app.cx.doc.stored_settings_of(id).unwrap().f64("exposure");
        if (actual - expected).abs() < 1e-9 {
            reset_ok += 1;
        }
    }
    assert_eq!(reset_ok, 300, "dropped or timed out requests in 300-photo reset: only {reset_ok}/300 reset");
    assert_eq!(app.cx.status(), "보정 초기화 · 300장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요.");
}

#[test]
fn p2_stuck_drive_does_not_block_working_drive_and_never_started_message_is_true() {
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});

    let (stuck_prefix, fast_prefix) = if cfg!(windows) {
        (r"X:\stuck_drive", r"Y:\fast_drive")
    } else {
        ("/Volumes/StuckDrive", "/Volumes/FastDrive")
    };
    let mut stuck_ids = Vec::new();
    for i in 0..6 {
        let p = format!("{stuck_prefix}/hung_{i}.dng");
        stuck_ids.push(catalog.add(&p, Some(&edited), Some(&info), true).unwrap() as u64);
    }
    let mut fast_ids = Vec::new();
    for i in 0..8 {
        let p = format!("{fast_prefix}/ok_{i}.dng");
        fast_ids.push(catalog.add(&p, Some(&edited), Some(&info), true).unwrap() as u64);
    }

    let clock_now = Arc::new(Mutex::new(Instant::now()));
    let clock: origin::MonoClock = {
        let c = Arc::clone(&clock_now);
        Arc::new(move || *c.lock().unwrap())
    };
    let release_stuck = Arc::new((Mutex::new(false), Condvar::new()));
    let prober: origin::DngProber = {
        let release_stuck = Arc::clone(&release_stuck);
        Arc::new(move |path: &Path| {
            let text = path.to_string_lossy();
            if text.contains("stuck_drive") || text.contains("StuckDrive") {
                let (m, cv) = &*release_stuck;
                let mut open = m.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
                origin::DngKind::Known(true)
            } else {
                origin::DngKind::Known(false)
            }
        })
    };

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_mono_clock(Arc::clone(&clock));
    doc.set_probe_pool(origin::DngProbePool::with_prober(4, 64, Arc::clone(&clock), prober));
    doc.refresh_now().unwrap();

    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(TestCard::default()), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    app.cx.state::<crate::folders::FolderPanel>().automatic_off = true;
    let _ = settle_app(&ctx, &mut app, 15);
    app.cx.doc.select(0);
    app.cx.doc.select_all();
    assert_eq!(crate::commands::sync::reset_photos(&mut app.cx).unwrap(), 14);

    // Even with 6 stuck-drive jobs queued FIRST, the working drive's 8 photos must finish immediately!
    let wait_end = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = step_app(&ctx, &mut app);
        let fast_done = fast_ids
            .iter()
            .filter(|&&id| (app.cx.doc.stored_settings_of(id).unwrap().f64("exposure") - 1.5).abs() < 1e-9)
            .count();
        if fast_done == fast_ids.len() {
            break;
        }
        assert!(
            Instant::now() < wait_end,
            "working drive Y: was blocked by stuck drive X: (only {fast_done}/{} fast photos finished)",
            fast_ids.len()
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Advance clock past 10s: 2 started reads on X: time out as did-not-respond, and 4 never-started reads fail
    // with the truthful not-checked message!
    *clock_now.lock().unwrap() += Duration::from_secs(11);
    let _ = step_app(&ctx, &mut app);
    let after_delay = settle_app(&ctx, &mut app, 10);
    assert_eq!(after_delay, IDLE_LIBRARY_REPAINT);
    assert!(app.cx.doc.next_reset_deadline().is_none(), "all waiting resets must have timed out");
    assert!(!app.cx.doc.origin_ready_to_poll(), "must not keep polling after timeout");
    for &id in &stuck_ids {
        assert_eq!(app.cx.doc.stored_settings_of(id).unwrap().f64("exposure"), -1.5);
    }
    assert!(
        app.cx.status().contains("8장 변경") && app.cx.status().contains("응답 없음 2장"),
        "unexpected mixed status: {}",
        app.cx.status()
    );
    assert!(
        !app.cx.status().contains("응답 없음 6장"),
        "status falsely claimed 4 never-started files did not respond: {}",
        app.cx.status()
    );

    // Unblock worker threads so they exit cleanly at test end.
    {
        let (m, cv) = &*release_stuck;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}

#[test]
fn p2_all_readers_stuck_and_never_started_messages_ko_and_en() {
    use grainy_i18n::Language;
    let _lang = lang_lock();
    let prev_lang = grainy_i18n::language();
    for lang in [Language::Korean, Language::English] {
        grainy_i18n::set_language(lang);
        let temp = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(temp.path().join("library")).unwrap();
        let mut edited = grainy_core::defaults();
        edited.set("exposure", -1.5);
        let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});

        // Two drives x 2 threads = all 4 threads occupied, plus 1 single photo and 5 queued photos.
        let (d1, d2, d3) =
            if cfg!(windows) { (r"U:\d1", r"V:\d2", r"W:\d3") } else { ("/Volumes/D1", "/Volumes/D2", "/Volumes/D3") };
        let mut stuck4 = Vec::new();
        for i in 0..2 {
            stuck4.push(catalog.add(&format!("{d1}/a_{i}.dng"), Some(&edited), Some(&info), true).unwrap() as u64);
            stuck4.push(catalog.add(&format!("{d2}/b_{i}.dng"), Some(&edited), Some(&info), true).unwrap() as u64);
        }
        let single_id = catalog.add(&format!("{d3}/single.dng"), Some(&edited), Some(&info), true).unwrap() as u64;
        let mut many_ids = Vec::new();
        for i in 0..5 {
            many_ids.push(catalog.add(&format!("{d3}/many_{i}.dng"), Some(&edited), Some(&info), true).unwrap() as u64);
        }

        let clock_now = Arc::new(Mutex::new(Instant::now()));
        let clock: origin::MonoClock = {
            let c = Arc::clone(&clock_now);
            Arc::new(move || *c.lock().unwrap())
        };
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(0usize), Condvar::new()));
        let prober: origin::DngProber = {
            let release = Arc::clone(&release);
            let entered = Arc::clone(&entered);
            Arc::new(move |_| {
                {
                    let (m, cv) = &*entered;
                    *m.lock().unwrap() += 1;
                    cv.notify_all();
                }
                let (m, cv) = &*release;
                let mut open = m.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
                origin::DngKind::Known(true)
            })
        };

        let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
        doc.set_mono_clock(Arc::clone(&clock));
        doc.set_probe_pool(origin::DngProbePool::with_prober(4, 64, Arc::clone(&clock), prober));
        doc.refresh_now().unwrap();

        let ctx = egui::Context::default();
        let mut app = GrainyApp::with_document(&ctx, Box::new(TestCard::default()), Box::new(doc));
        app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
        app.cx.state::<crate::folders::FolderPanel>().automatic_off = true;
        let _ = settle_app(&ctx, &mut app, 15);

        // Occupy all 4 reader threads.
        for &id in &stuck4 {
            assert_eq!(app.cx.doc.reset_photo(id, "보정 초기화").unwrap(), ResetOutcome::Waiting);
        }
        app.cx.doc.track_reset_batch("보정 초기화", &[], &stuck4, &[]);
        {
            let (m, cv) = &*entered;
            let mut g = m.lock().unwrap();
            while *g < 4 {
                g = cv.wait(g).unwrap();
            }
        }
        // Single never-started reset:
        assert_eq!(app.cx.doc.reset_photo(single_id, "보정 초기화").unwrap(), ResetOutcome::Waiting);
        *clock_now.lock().unwrap() += Duration::from_secs(11);
        let _ = step_app(&ctx, &mut app);
        let expected_single = if lang == Language::Korean {
            "다른 원본 파일이 응답하지 않아 초기화하지 못했습니다."
        } else {
            "Could not reset because other original files did not respond."
        };
        assert_eq!(app.cx.status(), expected_single);

        // Batch of 5 never-started resets:
        for &id in &many_ids {
            assert_eq!(app.cx.doc.reset_photo(id, "보정 초기화").unwrap(), ResetOutcome::Waiting);
        }
        app.cx.doc.track_reset_batch("보정 초기화", &[], &many_ids, &[]);
        *clock_now.lock().unwrap() += Duration::from_secs(11);
        let _ = step_app(&ctx, &mut app);
        let expected_many = if lang == Language::Korean {
            "다른 원본 파일이 응답하지 않아 5장을 초기화하지 못했습니다."
        } else {
            "Could not reset 5 photos because other original files did not respond."
        };
        assert_eq!(app.cx.status(), expected_many);

        let delay = settle_app(&ctx, &mut app, 10);
        assert_eq!(delay, IDLE_LIBRARY_REPAINT);
        assert!(app.cx.doc.next_reset_deadline().is_none());
        assert!(!app.cx.doc.origin_ready_to_poll());

        {
            let (m, cv) = &*release;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
    }
    grainy_i18n::set_language(prev_lang);
}

#[test]
fn p2_cancelling_half_of_300_removes_them_from_queue_and_resets_only_remaining() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let mut ids = Vec::new();
    for i in 0..300 {
        let p = temp.path().join(format!("half_{i:03}.dng"));
        ids.push(catalog.add(p.to_str().unwrap(), Some(&edited), Some(&info), true).unwrap() as u64);
    }

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let probed = Arc::new(AtomicUsize::new(0));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        let probed = Arc::clone(&probed);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            drop(open);
            probed.fetch_add(1, Ordering::SeqCst);
            origin::DngKind::Known(true)
        })
    });

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(Arc::clone(&pool));
    doc.refresh_now().unwrap();
    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(TestCard::default()), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    app.cx.state::<crate::folders::FolderPanel>().automatic_off = true;
    let _ = settle_app(&ctx, &mut app, 15);
    app.cx.doc.select(0);
    app.cx.doc.select_all();
    assert_eq!(crate::commands::sync::reset_photos(&mut app.cx).unwrap(), 300);

    // Cancel the second half (150..300) by editing them while queued.
    let mut user_edit = edited.clone();
    user_edit.set("contrast", 33);
    for &id in &ids[150..] {
        app.cx.doc.edit_photos_changed(&[id], std::slice::from_ref(&user_edit), "보정 변경").unwrap();
    }
    assert!(pool.queue_len() <= 150, "cancelled requests remained in pool queue: queue_len={}", pool.queue_len());

    // Release gate: only the remaining 150 should be probed and reset.
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(15);
    while app.cx.doc.pending_origin() && Instant::now() < wait_end {
        let _ = step_app(&ctx, &mut app);
        std::thread::sleep(Duration::from_millis(2));
    }
    let final_delay = settle_app(&ctx, &mut app, 25);
    assert_eq!(final_delay, IDLE_LIBRARY_REPAINT);
    assert!(probed.load(Ordering::SeqCst) <= 154, "probed cancelled photos: {}", probed.load(Ordering::SeqCst));
    for &id in &ids[..150] {
        assert_eq!(app.cx.doc.stored_settings_of(id).unwrap().f64("exposure"), 0.75);
    }
    for &id in &ids[150..] {
        let s = app.cx.doc.stored_settings_of(id).unwrap();
        assert_eq!(s.f64("exposure"), -2.0);
        assert_eq!(s.i64("contrast"), 33);
    }
    assert!(app.cx.status().contains("150장 변경"), "status={}", app.cx.status());
}

#[test]
fn p2_1000_results_at_once_chunked_under_100ms_and_lifecycle_safe() {
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("blacks", -30);
    edited.set("sharpen", 60);
    edited.set("noise_color", 25);
    let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});
    let mut ids = Vec::with_capacity(1000);
    catalog
        .immediate(|| {
            for i in 0..1000 {
                let p = temp.path().join(format!("burst_{i:04}.dng"));
                ids.push(catalog.add(p.to_str().unwrap(), Some(&edited), Some(&info), true)? as u64);
            }
            Ok(())
        })
        .unwrap();

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let finished_probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        let finished_probes = Arc::clone(&finished_probes);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            drop(open);
            finished_probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            origin::DngKind::Known(true)
        })
    });

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool);
    doc.refresh_now().unwrap();
    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(TestCard::default()), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    app.cx.state::<crate::folders::FolderPanel>().automatic_off = true;
    let _ = settle_app(&ctx, &mut app, 15);
    app.cx.doc.select(0);
    app.cx.doc.select_all();
    assert_eq!(crate::commands::sync::reset_photos(&mut app.cx).unwrap(), 1000);

    // Let ALL 1,000 probes finish in the background before running frames, so all 1,000 arrive at once!
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(15);
    while finished_probes.load(std::sync::atomic::Ordering::SeqCst) < 1000 && Instant::now() < wait_end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(finished_probes.load(std::sync::atomic::Ordering::SeqCst), 1000);

    let mut frame_ms = Vec::new();
    while app.cx.doc.pending_origin() {
        let t0 = Instant::now();
        let _ = step_app(&ctx, &mut app);
        frame_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert!(frame_ms.len() < 400, "1,000 burst did not finish in 400 frames");
    }
    let mut sorted = frame_ms.clone();
    sorted.sort_by(f64::total_cmp);
    let median_ms = sorted[sorted.len() / 2];
    let max_ms = sorted[sorted.len() - 1];
    let total_ms: f64 = frame_ms.iter().sum();
    eprintln!(
        "[p2_1000_burst] frames={} median_frame_ms={median_ms:.2} max_frame_ms={max_ms:.2} total_ms={total_ms:.2}",
        frame_ms.len()
    );
    assert!(frame_ms.len() >= 10, "expected 1,000 results to spread over multiple frames, got {}", frame_ms.len());
    // Run alone, the median frame is about 17 ms and the longest 57-82 ms (i9-12900K, debug build). These bounds
    // only catch a burst written in one frame: other tests running in parallel (and slower CI runners) stretch
    // single frames past 150 ms, so the real per-frame budget is covered by the frame count above.
    assert!(median_ms < 100.0, "median frame blocked for {median_ms:.2}ms during 1,000-result burst");
    assert!(max_ms < 2000.0, "a frame blocked for {max_ms:.2}ms during 1,000-result burst");
    let final_delay = settle_app(&ctx, &mut app, 20);
    assert_eq!(final_delay, IDLE_LIBRARY_REPAINT);
    assert!(app.cx.status().contains("1,000장 변경"), "status={}", app.cx.status());

    // Spot check + full check: every single photo changed once with its own complete undo step & 1 history row.
    let cat = app.cx.doc.metadata_catalog().unwrap();
    for &id in &ids {
        assert_eq!(app.cx.doc.stored_settings_of(id).unwrap().f64("exposure"), 0.75);
    }
    for &id in &[ids[0], ids[1], ids[500], ids[999]] {
        assert_eq!(cat.histories(id as i64).unwrap().len(), 1, "photo {id} should have exactly 1 history entry");
        let undo_pref = cat.preference(&format!("undo:{id}"), json!({})).unwrap();
        assert_eq!(
            undo_pref["undo"].as_array().map(Vec::len),
            Some(1),
            "photo {id} must have its own complete undo step"
        );
        assert_eq!(undo_pref["undo"][0]["exposure"].as_f64(), Some(-1.5));
    }

    // Lifecycle check: switching photos, exporting and closing (`commit_document`) while some resets are
    // finished and others are still waiting -> never loses a finished result, never writes twice, never blocks!
    let temp2 = tempfile::tempdir().unwrap();
    let export_dir = temp2.path().join("exports");
    std::fs::create_dir_all(&export_dir).unwrap();
    let cat2 = Catalog::new(temp2.path().join("lib2")).unwrap();
    let jpg_src = temp2.path().join("real.jpg");
    image::RgbImage::from_pixel(16, 16, image::Rgb([100, 120, 140])).save(&jpg_src).unwrap();
    let done_dng = temp2.path().join("done.dng");
    let wait_dng = temp2.path().join("still_waiting.dng");
    let jpg_id = cat2.add(jpg_src.to_str().unwrap(), Some(&edited), None, true).unwrap() as u64;
    let done_id = cat2.add(done_dng.to_str().unwrap(), Some(&edited), Some(&info), true).unwrap() as u64;
    let wait_id = cat2.add(wait_dng.to_str().unwrap(), Some(&edited), Some(&info), true).unwrap() as u64;

    let hold_wait = Arc::new((Mutex::new(false), Condvar::new()));
    let pool2 = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let hold_wait = Arc::clone(&hold_wait);
        Arc::new(move |path| {
            if path.file_name().is_some_and(|n| n == "still_waiting.dng") {
                let (m, cv) = &*hold_wait;
                let mut open = m.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
            }
            origin::DngKind::Known(true)
        })
    });
    let mut doc2 = CatalogDocument::with_catalog(cat2).unwrap();
    doc2.set_probe_pool(pool2);
    doc2.refresh_now().unwrap();
    let ctx2 = egui::Context::default();
    let mut app2 = GrainyApp::with_document(&ctx2, Box::new(TestCard::default()), Box::new(doc2));
    app2.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    app2.cx.doc.select(1); // done_id
    app2.cx.doc.toggle_selected(2); // wait_id
    assert_eq!(crate::commands::sync::reset_photos(&mut app2.cx).unwrap(), 2);

    // Wait for `done.dng` probe to finish while `still_waiting.dng` stays blocked.
    let t = Instant::now() + Duration::from_secs(5);
    while !app2.cx.doc.origin_ready_to_poll() && Instant::now() < t {
        std::thread::sleep(Duration::from_millis(2));
    }
    // 1) Switch to jpg_id -> flushes finished `done_id` immediately without blocking on `wait_id`, writes once!
    app2.cx.select_photo(0);
    assert_eq!(app2.cx.doc.current_id(), jpg_id);
    assert_eq!(app2.cx.doc.stored_settings_of(done_id).unwrap().f64("exposure"), 0.75);
    assert_eq!(app2.cx.doc.metadata_catalog().unwrap().histories(done_id as i64).unwrap().len(), 1);
    assert_eq!(app2.cx.doc.stored_settings_of(wait_id).unwrap().f64("exposure"), -1.5);
    assert!(app2.cx.doc.pending_origin(), "still-waiting reset stays waiting across photo switch");

    // 2) Export selected jpg_id while `wait_id` is still waiting -> does not block and exports cleanly!
    let opts = crate::export::ExportOptions { folder: export_dir.to_string_lossy().into_owned(), ..Default::default() };
    app2.cx.start_export(opts);
    let t = Instant::now() + Duration::from_secs(10);
    while app2.cx.exporting() && Instant::now() < t {
        app2.cx.poll_background();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app2.cx.exporting());
    let exported: Vec<_> = std::fs::read_dir(&export_dir).unwrap().filter_map(Result::ok).collect();
    assert_eq!(exported.len(), 1, "export completed while unrelated reset waited: {exported:?}");

    // 3) Close app (`commit_document`) while `wait_id` is still waiting -> succeeds immediately, never double-writes `done_id`!
    app2.cx.commit_document().unwrap();
    assert_eq!(app2.cx.doc.metadata_catalog().unwrap().histories(done_id as i64).unwrap().len(), 1);
    assert_eq!(app2.cx.doc.stored_settings_of(wait_id).unwrap().f64("exposure"), -1.5);

    {
        let (m, cv) = &*hold_wait;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../golden/rawload/_files").join(name)
}

fn raw_metadata_text(catalog: &Catalog, id: u64) -> String {
    catalog.connection().query_row("SELECT metadata FROM photos WHERE id=?", [id as i64], |r| r.get(0)).unwrap()
}

/// Point 3: A linear DNG with a real offline preview (`previews/<id>.npz`) must still open its
/// offline preview after `Relink` and after `ApplyRelinks` when the original becomes unavailable.
#[test]
fn p3_relinked_linear_dng_keeps_offline_preview_working() {
    use crate::document::catalog::files::FileOp;
    use grainy_library::folder_locations::Plan;

    let temp = tempfile::tempdir().unwrap();
    let dir_a = temp.path().join("dir_a");
    let dir_b = temp.path().join("dir_b");
    let dir_c = temp.path().join("dir_c");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::create_dir_all(&dir_c).unwrap();

    let dng1_a = dir_a.join("shot1.dng");
    let dng2_a = dir_a.join("shot2.dng");
    std::fs::copy(fixture("linear.dng"), &dng1_a).unwrap();
    std::fs::copy(fixture("linear.dng"), &dng2_a).unwrap();

    let lib_dir = temp.path().join("library");
    let catalog = Catalog::new(&lib_dir).unwrap();
    let report =
        import::import_files(&catalog, &[dng1_a.clone(), dng2_a.clone()], &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap();
    assert_eq!(report.added.len(), 2);
    let id1 = report.added[0] as u64;
    let id2 = report.added[1] as u64;

    // Create real offline previews for both linear DNGs.
    let previews_dir = lib_dir.join("previews");
    std::fs::create_dir_all(&previews_dir).unwrap();
    for id in [id1, id2] {
        let row = catalog.photo(id as i64).unwrap().unwrap();
        crate::commands::files::write_packet(&previews_dir, &row).unwrap();
    }

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();

    // Relink shot1 via FileOp::Relink -> remove original -> offline preview must still open.
    let dng1_b = dir_b.join("shot1.dng");
    std::fs::rename(&dng1_a, &dng1_b).unwrap();
    doc.file_op(FileOp::Relink { id: id1, path: dng1_b.to_string_lossy().into_owned() }).unwrap();
    doc.refresh_now().unwrap();
    std::fs::remove_file(&dng1_b).unwrap();
    let settings1 = doc.stored_settings_of(id1).unwrap();
    let loaded1 = crate::worker::offline_photo(&lib_dir, id1 as i64, &settings1)
        .expect("offline preview must still open after Relink when original is unavailable");
    assert_eq!(loaded1.metadata["offline_preview"], json!(true));

    // Relink shot2 via FileOp::ApplyRelinks -> remove original -> offline preview must still open.
    let dng2_c = dir_c.join("shot2.dng");
    std::fs::rename(&dng2_a, &dng2_c).unwrap();
    let plan = Plan {
        source: dir_a.to_string_lossy().into_owned(),
        destination: dir_c.to_string_lossy().into_owned(),
        updates: vec![(dng2_c.to_string_lossy().into_owned(), id2 as i64)],
        found: 1,
        missing: 0,
    };
    doc.file_op(FileOp::ApplyRelinks { plans: vec![plan] }).unwrap();
    doc.refresh_now().unwrap();
    std::fs::remove_file(&dng2_c).unwrap();
    let settings2 = doc.stored_settings_of(id2).unwrap();
    let loaded2 = crate::worker::offline_photo(&lib_dir, id2 as i64, &settings2)
        .expect("offline preview must still open after ApplyRelinks when original is unavailable");
    assert_eq!(loaded2.metadata["offline_preview"], json!(true));
}

/// Point 3: After relinking a moved folder, moving the folder again must still recover it automatically
/// using the preserved `file_fingerprint` (as in `97f5c1cd`).
#[test]
fn p3_relinked_folder_moved_again_is_still_recovered_automatically() {
    use crate::document::catalog::files::FileOp;
    use grainy_library::folder_locations::relink_plan;
    use grainy_library::folder_recovery::recover_folders;

    let temp = super::origin_tests::canonical_tempdir();
    let v1 = temp.path().join("shoot_v1");
    let v2 = temp.path().join("shoot_v2");
    let v3 = temp.path().join("shoot_v3");
    std::fs::create_dir_all(&v1).unwrap();

    let p1 = v1.join("a.dng");
    let p2 = v1.join("b.jpg");
    let p3 = v1.join("c.jpg");
    std::fs::copy(fixture("linear.dng"), &p1).unwrap();
    image::RgbImage::from_pixel(24, 16, image::Rgb([10, 40, 80])).save(&p2).unwrap();
    image::RgbImage::from_pixel(32, 20, image::Rgb([200, 120, 60])).save(&p3).unwrap();

    let lib_dir = temp.path().join("library");
    let catalog = Catalog::new(&lib_dir).unwrap();
    let report = import::import_files(
        &catalog,
        &[p1, p2, p3],
        std::slice::from_ref(&v1),
        &AtomicBool::new(false),
        &|_, _, _| {},
    )
    .unwrap();
    assert_eq!(report.added.len(), 3);

    // Move v1 -> v2 and relink via ApplyRelinks.
    std::fs::rename(&v1, &v2).unwrap();
    let plan = relink_plan(&catalog, &v1.to_string_lossy(), &v2.to_string_lossy()).unwrap();
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    doc.file_op(FileOp::ApplyRelinks { plans: vec![plan] }).unwrap();
    doc.refresh_now().unwrap();
    // Simulate moved folder with no saved directory identity or updated thumbnails at v2.
    doc.save_preference("folder_identities", &json!({})).unwrap();
    let _ = std::fs::remove_dir_all(lib_dir.join("thumbnails"));

    // Move v2 -> v3 and run automatic folder recovery.
    std::fs::rename(&v2, &v3).unwrap();
    let recovery = recover_folders(&lib_dir, None, None, &crate::folders::AppThumbnails).unwrap();
    assert_eq!(
        recovery.plans.len(),
        1,
        "folder moved again after relink must still be recovered automatically: unresolved={:?}",
        recovery.unresolved
    );
    assert!(
        grainy_catalog::folders::Platform::native().path_key(&recovery.plans[0].plan.destination)
            == grainy_catalog::folders::Platform::native().path_key(&v3.to_string_lossy()),
        "got destination {:?}",
        recovery.plans[0].plan.destination
    );
    assert_eq!(recovery.plans[0].proof, "file_stats", "folder recovery must match via preserved file_fingerprint");
}

/// Point 3: After `Relink`, `ApplyRelinks`, `MoveFiles`, and `MoveFolder`, stored metadata JSON is
/// byte-for-byte identical to `97f5c1cd` for legacy DNG (no `linear_raw`), NEF, and JPEG, and
/// removes ONLY `linear_raw` from `.dng` rows that have it (in Python/catalog JSON formatting).
/// Also verifies a relinked DNG cannot reuse cached old `linear_raw` and still resets cleanly
/// when its mtime differs from the preserved old `file_fingerprint`.
#[test]
fn p3_relink_and_moves_match_070_metadata_bytes_and_strip_only_dng_linear_raw() {
    use crate::document::catalog::files::FileOp;
    use grainy_library::folder_locations::relink_plan;

    let temp = super::origin_tests::canonical_tempdir();
    let src_dir = temp.path().join("src");
    let dst_dir = temp.path().join("dst");
    let moved_dir = temp.path().join("moved");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let dng_path = src_dir.join("with_linear.dng");
    let legacy_dng_path = src_dir.join("legacy.dng");
    let nef_path = src_dir.join("shot.nef");
    let jpg_path = src_dir.join("shot.jpg");
    std::fs::copy(fixture("linear.dng"), &dng_path).unwrap();
    std::fs::copy(fixture("linear.dng"), &legacy_dng_path).unwrap();
    std::fs::copy(fixture("junk.nef"), &nef_path).unwrap();
    image::RgbImage::from_pixel(16, 16, image::Rgb([90, 100, 110])).save(&jpg_path).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let dng_info = json!({
        "format": "DNG",
        "make": "Leica",
        "iso": 100.0,
        "linear_raw": true,
        "preview_color_space": "Display P3",
        "raw_default_applied": ["RAW 기본 현상"],
        "file_fingerprint": {"path": dng_path.to_string_lossy(), "size": 31264, "mtime_ns": 111111}
    });
    let legacy_dng_info = json!({
        "format": "DNG",
        "make": "Leica",
        "iso": 100.0,
        "preview_color_space": "sRGB",
        "raw_default_applied": ["RAW 기본 현상"],
        "file_fingerprint": {"path": legacy_dng_path.to_string_lossy(), "size": 31264, "mtime_ns": 222222}
    });
    let nef_info = json!({
        "format": "NEF",
        "make": "NIKON CORPORATION",
        "iso": 400.0,
        "preview_color_space": "Display P3",
        "raw_default_applied": ["RAW 기본 현상"],
        "file_fingerprint": {"path": nef_path.to_string_lossy(), "size": 5120, "mtime_ns": 333333}
    });
    let jpg_info = json!({
        "format": "JPEG",
        "width": 16,
        "height": 16,
        "file_fingerprint": {"path": jpg_path.to_string_lossy(), "size": 700, "mtime_ns": 444444}
    });

    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    let dng_id = catalog.add(dng_path.to_str().unwrap(), Some(&edited), Some(&dng_info), false).unwrap() as u64;
    let legacy_id =
        catalog.add(legacy_dng_path.to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false).unwrap() as u64;
    let nef_id = catalog.add(nef_path.to_str().unwrap(), Some(&edited), Some(&nef_info), false).unwrap() as u64;
    let jpg_id = catalog.add(jpg_path.to_str().unwrap(), Some(&edited), Some(&jpg_info), false).unwrap() as u64;

    let legacy_bytes_before = raw_metadata_text(&catalog, legacy_id);
    let nef_bytes_before = raw_metadata_text(&catalog, nef_id);
    let jpg_bytes_before = raw_metadata_text(&catalog, jpg_id);
    let mut expected_dng_map = dng_info.as_object().unwrap().clone();
    expected_dng_map.shift_remove("linear_raw");
    let expected_dng_bytes = grainy_catalog::json::dumps(&Value::Object(expected_dng_map), true, false, false);

    // 1) Test ApplyRelinks across all 4 rows (relinking DNG to a real mosaic DNG with different mtime!).
    let dng_dst = dst_dir.join("with_linear.dng");
    let legacy_dst = dst_dir.join("legacy.dng");
    let nef_dst = dst_dir.join("shot.nef");
    let jpg_dst = dst_dir.join("shot.jpg");
    std::fs::copy(fixture("bayer0.dng"), &dng_dst).unwrap(); // mosaic DNG at new path!
    std::fs::copy(&legacy_dng_path, &legacy_dst).unwrap();
    std::fs::copy(&nef_path, &nef_dst).unwrap();
    std::fs::copy(&jpg_path, &jpg_dst).unwrap();

    // Poison cache for both old and new paths to make sure relink clears cached linear_raw.
    origin::remember_dng_linear(&dng_path, origin::fingerprint_of(&dng_info), true);
    origin::remember_dng_linear(&dng_dst, origin::fingerprint_of(&dng_info), true);

    let plan = relink_plan(&catalog, &src_dir.to_string_lossy(), &dst_dir.to_string_lossy()).unwrap();
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    doc.file_op(FileOp::ApplyRelinks { plans: vec![plan] }).unwrap();
    doc.refresh_now().unwrap();

    let cat = doc.metadata_catalog().unwrap();
    assert_eq!(raw_metadata_text(cat, dng_id), expected_dng_bytes, "DNG must strip ONLY linear_raw");
    assert_eq!(
        raw_metadata_text(cat, legacy_id),
        legacy_bytes_before,
        "legacy DNG without linear_raw must be byte-identical"
    );
    assert_eq!(raw_metadata_text(cat, nef_id), nef_bytes_before, "NEF metadata must be byte-identical");
    assert_eq!(raw_metadata_text(cat, jpg_id), jpg_bytes_before, "JPEG metadata must be byte-identical");
    assert_eq!(origin::cached_dng_linear(&dng_dst, origin::fingerprint_of(&dng_info)), None);

    // Resetting the relinked DNG (now pointing to bayer0.dng mosaic with different mtime than preserved
    // old file_fingerprint) must probe the new file and reset to mosaic 1.5, NOT cancel or use stale 0.75!
    let outcome = doc.reset_photo(dng_id, "보정 초기화").unwrap();
    assert_eq!(outcome, ResetOutcome::Waiting);
    let wait_end = Instant::now() + Duration::from_secs(5);
    while doc.pending_origin() && Instant::now() < wait_end {
        if doc.origin_ready_to_poll() {
            doc.flush().unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!doc.pending_origin());
    assert_eq!(
        doc.stored_settings_of(dng_id).unwrap().f64("exposure"),
        1.5,
        "relinked DNG must reset to new mosaic file's 1.5 even though old file_fingerprint was preserved"
    );

    // 2) Test FileOp::Relink on NEF, JPEG, and DNG (re-insert linear_raw first on dng_id).
    {
        let cat = doc.metadata_catalog().unwrap();
        cat.connection()
            .execute(
                "UPDATE photos SET metadata=?1 WHERE id=?2",
                grainy_catalog::rusqlite::params![
                    grainy_catalog::json::dumps(&dng_info, true, false, false),
                    dng_id as i64
                ],
            )
            .unwrap();
    }
    let relink_dng = dst_dir.join("relinked_one.dng");
    let relink_nef = dst_dir.join("relinked_one.nef");
    let relink_jpg = dst_dir.join("relinked_one.jpg");
    std::fs::copy(&dng_dst, &relink_dng).unwrap();
    std::fs::copy(&nef_dst, &relink_nef).unwrap();
    std::fs::copy(&jpg_dst, &relink_jpg).unwrap();

    doc.file_op(FileOp::Relink { id: dng_id, path: relink_dng.to_string_lossy().into_owned() }).unwrap();
    doc.file_op(FileOp::Relink { id: nef_id, path: relink_nef.to_string_lossy().into_owned() }).unwrap();
    doc.file_op(FileOp::Relink { id: jpg_id, path: relink_jpg.to_string_lossy().into_owned() }).unwrap();
    doc.refresh_now().unwrap();
    let cat = doc.metadata_catalog().unwrap();
    assert_eq!(raw_metadata_text(cat, dng_id), expected_dng_bytes, "Relink DNG must strip ONLY linear_raw");
    assert_eq!(raw_metadata_text(cat, nef_id), nef_bytes_before, "Relink NEF must be byte-identical");
    assert_eq!(raw_metadata_text(cat, jpg_id), jpg_bytes_before, "Relink JPEG must be byte-identical");

    // 3) Test FileOp::MoveFiles and FileOp::MoveFolder also strip linear_raw from DNGs and keep NEF/JPEG identical!
    {
        let cat = doc.metadata_catalog().unwrap();
        cat.connection()
            .execute(
                "UPDATE photos SET metadata=?1 WHERE id=?2",
                grainy_catalog::rusqlite::params![
                    grainy_catalog::json::dumps(&dng_info, true, false, false),
                    dng_id as i64
                ],
            )
            .unwrap();
    }
    let renamed_dng = dst_dir.join("renamed_one.dng");
    doc.file_op(FileOp::MoveFiles {
        mapping: vec![(relink_dng.to_string_lossy().into_owned(), renamed_dng.to_string_lossy().into_owned())],
    })
    .unwrap();
    doc.refresh_now().unwrap();
    assert_eq!(
        raw_metadata_text(doc.metadata_catalog().unwrap(), dng_id),
        expected_dng_bytes,
        "MoveFiles must strip ONLY linear_raw from DNG"
    );

    {
        let cat = doc.metadata_catalog().unwrap();
        cat.connection()
            .execute(
                "UPDATE photos SET metadata=?1 WHERE id=?2",
                grainy_catalog::rusqlite::params![
                    grainy_catalog::json::dumps(&dng_info, true, false, false),
                    dng_id as i64
                ],
            )
            .unwrap();
    }
    doc.file_op(FileOp::MoveFolder {
        source: dst_dir.to_string_lossy().into_owned(),
        destination: moved_dir.to_string_lossy().into_owned(),
    })
    .unwrap();
    doc.refresh_now().unwrap();
    let cat = doc.metadata_catalog().unwrap();
    assert_eq!(raw_metadata_text(cat, dng_id), expected_dng_bytes, "MoveFolder must strip ONLY linear_raw from DNG");
    assert_eq!(raw_metadata_text(cat, nef_id), nef_bytes_before, "MoveFolder NEF must be byte-identical");
    assert_eq!(raw_metadata_text(cat, jpg_id), jpg_bytes_before, "MoveFolder JPEG must be byte-identical");
}

/// Point 3: `commands/metadata.rs::refresh_rows` keeps everything 0.7.0 keeps (including
/// `preview_color_space` and `file_fingerprint`) and re-reads `linear_raw` for every DNG (removing
/// it if unreadable); `store_metadata` matches 0.7.0 by NOT keeping `preview_color_space` while
/// keeping `raw_default_applied` and same-file `linear_raw`.
#[test]
fn p3_metadata_refresh_and_store_metadata_match_070_rules() {
    let temp = tempfile::tempdir().unwrap();
    let dng_a = temp.path().join("linear_recheck.dng");
    let dng_b = temp.path().join("non_dng_header.dng");
    std::fs::copy(fixture("linear.dng"), &dng_a).unwrap();
    // Valid JPEG bytes at a `.dng` path: `read_metadata` succeeds, `dng_linear_kind` returns None.
    image::RgbImage::from_pixel(16, 16, image::Rgb([50, 60, 70]))
        .save_with_format(&dng_b, image::ImageFormat::Jpeg)
        .unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let fp_a = grainy_catalog::preview::signature(&dng_a).unwrap();
    let fp_b = grainy_catalog::preview::signature(&dng_b).unwrap();
    let info_a = json!({
        "format": "DNG",
        "linear_raw": false, // deliberately stale even though file is linear.dng!
        "preview_color_space": "Display P3",
        "raw_default_applied": ["RAW 기본 현상"],
        "file_fingerprint": fp_a
    });
    let info_b = json!({
        "format": "DNG",
        "linear_raw": true,
        "preview_color_space": "sRGB",
        "raw_default_applied": ["RAW 기본 현상"],
        "file_fingerprint": fp_b
    });
    let id_a = catalog.add(dng_a.to_str().unwrap(), None, Some(&info_a), false).unwrap() as u64;
    let id_b = catalog.add(dng_b.to_str().unwrap(), None, Some(&info_b), false).unwrap() as u64;

    // 1) refresh_rows must keep preview_color_space & file_fingerprint, re-read linear_raw for dng_a (false -> true),
    //    and remove stale linear_raw for dng_b when dng_linear_kind returns None.
    let (rows, failures) = crate::commands::metadata::refresh_rows(&catalog, &|| false).unwrap();
    assert_eq!(failures, 0);
    crate::commands::metadata::store_rows(&catalog, &rows).unwrap();
    let after_a = catalog.photo(id_a as i64).unwrap().unwrap()["info"].clone();
    let after_b = catalog.photo(id_b as i64).unwrap().unwrap()["info"].clone();
    assert_eq!(
        after_a["preview_color_space"],
        json!("Display P3"),
        "refresh_rows must keep preview_color_space: {after_a}"
    );
    assert_eq!(after_a["file_fingerprint"], fp_a, "refresh_rows must keep file_fingerprint");
    assert_eq!(after_a["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert_eq!(after_a["linear_raw"], json!(true), "refresh_rows must re-read linear_raw for every DNG");
    assert_eq!(after_b["preview_color_space"], json!("sRGB"), "refresh_rows must keep preview_color_space on dng_b");
    assert!(after_b.get("linear_raw").is_none(), "refresh_rows must remove unreadable linear_raw: {after_b}");

    // 2) store_metadata (after opening a photo) must NOT keep preview_color_space (matching 0.7.0),
    //    while still keeping raw_default_applied and same-file linear_raw.
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let incoming = json!({
        "format": "DNG",
        "make": "Leica",
        "file_fingerprint": fp_a
    });
    doc.store_metadata(id_a, &incoming).unwrap();
    let stored = doc.photo_info(id_a);
    assert!(
        stored.get("preview_color_space").is_none(),
        "store_metadata must match 0.7.0 and not keep preview_color_space: {stored}"
    );
    assert_eq!(stored["raw_default_applied"], json!(["RAW 기본 현상"]));
    assert_eq!(stored["linear_raw"], json!(true));
}

/// Point 4: A write-locked SQLite library must stop immediately on the first library error in
/// `reset_photos` and `auto_sync` (wait time must not scale with N photos), report the exact
/// `97f5c1cd` error text and dialog, and keep already-waiting resets alive with counts intact.
#[test]
fn p4_locked_library_does_not_scale_with_photo_count_and_keeps_waiting_resets() {
    let _lang = lang_lock();
    grainy_i18n::set_language(grainy_i18n::Language::Korean);

    let temp = tempfile::tempdir().unwrap();
    let lib_dir = temp.path().join("library");
    let catalog = Catalog::new(&lib_dir).unwrap();
    // Short busy_timeout (120ms) so 1 lock attempt is ~120ms while 20 attempts would be ~2,400ms.
    catalog.connection().busy_timeout(Duration::from_millis(120)).unwrap();

    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    edited.set("contrast", 10);
    let legacy_dng_info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"]});

    // Two waiting legacy DNGs followed by 20 JPEGs.
    let dng1 = temp.path().join("wait1.dng");
    let dng2 = temp.path().join("wait2.dng");
    let dng1_id = catalog.add(dng1.to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false).unwrap() as u64;
    let dng2_id = catalog.add(dng2.to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false).unwrap() as u64;
    let mut jpg_ids = Vec::new();
    for i in 0..20 {
        let p = temp.path().join(format!("pic_{i:02}.jpg"));
        let id = catalog.add(p.to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
        jpg_ids.push(id);
    }

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool);
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(2); // first JPEG open so we can also test JPEG-only Auto Sync first
    cx.doc.select_all();
    cx.flush();

    // Open a second connection holding an active SQLite write transaction.
    let locker = grainy_catalog::rusqlite::Connection::open(lib_dir.join("catalog.sqlite")).unwrap();

    // Subtest A: reset_photos on [2 waiting DNGs + 20 JPEGs] under a write lock must stop on the
    // FIRST JPEG lock error (~1 busy_timeout, NOT 20 * 120ms = 2400ms!), return Err, and keep both
    // waiting DNGs alive!
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let t0 = Instant::now();
    let res = crate::commands::sync::reset_photos(&mut cx);
    let elapsed_reset = t0.elapsed();
    locker.execute_batch("ROLLBACK").unwrap();

    assert!(res.is_err(), "reset_photos must return Err on write-locked library, got {res:?}");
    assert!(
        elapsed_reset < Duration::from_millis(900),
        "reset_photos retried across all 20 locked photos ({elapsed_reset:?}); must stop on first library error"
    );
    assert!(cx.doc.pending_origin(), "already-waiting DNGs must keep waiting after later library error");

    // Release probe gate -> the 2 waiting DNGs finish and report cleanly!
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx.doc.pending_origin() && Instant::now() < wait_end {
        if cx.doc.origin_ready_to_poll() {
            cx.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!cx.doc.pending_origin());
    assert_eq!(cx.doc.stored_settings_of(dng1_id).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(dng2_id).unwrap().f64("exposure"), 0.75);
    assert!(cx.status().contains("2장 변경"), "waiting DNGs must report final count: {}", cx.status());

    // Subtest B: Normal Auto Sync edit across 20 locked JPEGs must stop at first error (~120ms, NOT
    // 20 * 120ms), open the sync_error dialog, set 97f5c1cd error status, and clear `syncing`.
    cx.doc.select(2);
    cx.doc.select_range(21, false);
    cx.flush();
    cx.state::<crate::commands::sync::SyncState>().auto = true;
    cx.doc.edit_mut().set("contrast", 42);
    cx.doc.edit_mut().commit("보정 변경");
    // Flush the open photo while unlocked, then lock before `after_flush` runs Auto Sync on targets.
    cx.doc.flush().unwrap();
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let t1 = Instant::now();
    crate::commands::sync::after_flush(&mut cx);
    let elapsed_sync = t1.elapsed();
    locker.execute_batch("ROLLBACK").unwrap();

    assert!(
        elapsed_sync < Duration::from_millis(900),
        "auto_sync retried across all 19 locked targets ({elapsed_sync:?}); must stop on first library error"
    );
    assert!(!cx.state::<crate::commands::sync::SyncState>().syncing);
    assert!(
        cx.status().starts_with("처리하지 못했습니다:"),
        "normal Auto Sync error must match 97f5c1cd status: {}",
        cx.status()
    );
    assert!(
        cx.dialogs.iter().any(|d| d.id() == "sync_error"),
        "normal Auto Sync error must open sync_error dialog as in 97f5c1cd"
    );
    cx.dialogs.clear();

    // Subtest C: Already-changed photo + waiting DNG + error on later photo -> stops immediately,
    // reports error WITH already-changed count, and keeps already-changed count when waiting DNG finishes!
    let temp_c = tempfile::tempdir().unwrap();
    let cat_c = Catalog::new(temp_c.path().join("lib_c")).unwrap();
    let c_jpg1 = cat_c.add(temp_c.path().join("c1.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    let c_dng = cat_c
        .add(temp_c.path().join("c2.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;
    let c_bad = cat_c.add(temp_c.path().join("c3.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    let c_after = cat_c.add(temp_c.path().join("c4.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    cat_c
        .connection()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_c3 BEFORE UPDATE ON photos WHEN NEW.id = {c_bad} \
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;"
        ))
        .unwrap();
    let gate_c = Arc::new((Mutex::new(false), Condvar::new()));
    let pool_c = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate_c = Arc::clone(&gate_c);
        Arc::new(move |_| {
            let (m, cv) = &*gate_c;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });
    let mut doc_c = CatalogDocument::with_catalog(cat_c).unwrap();
    doc_c.set_probe_pool(pool_c);
    doc_c.refresh_now().unwrap();
    let mut cx_c = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc_c));
    cx_c.doc.select(0);
    cx_c.doc.select_all();
    cx_c.flush();

    let err_msg = crate::commands::sync::reset_photos(&mut cx_c).expect_err("must stop and return Err on c_bad");
    assert!(err_msg.contains("disk full") && err_msg.contains("보정 초기화 · 1장 변경"), "got: {err_msg}");
    assert_eq!(cx_c.doc.stored_settings_of(c_jpg1).unwrap().f64("exposure"), 0.0, "c1 changed before error");
    assert_eq!(cx_c.doc.stored_settings_of(c_after).unwrap().f64("exposure"), -1.5, "c4 must not be attempted");
    assert!(cx_c.doc.pending_origin(), "c2 DNG must keep waiting");

    {
        let (m, cv) = &*gate_c;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx_c.doc.pending_origin() && Instant::now() < wait_end {
        if cx_c.doc.origin_ready_to_poll() {
            cx_c.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(cx_c.doc.stored_settings_of(c_dng).unwrap().f64("exposure"), 0.75);
    assert!(
        cx_c.status().contains("보정 초기화 · 2장 변경"),
        "already-changed c1 must not be lost from final count: {}",
        cx_c.status()
    );
}

/// Point 4: Normal Auto Sync edits must behave identically to `97f5c1cd` (including stopping on a
/// deleted photo with exact error text and dialog), while JPEG-only resets skip deleted photos and
/// match `97f5c1cd` on every other error.
#[test]
fn p4_normal_auto_sync_and_jpeg_only_reset_match_97f5c1cd_exactly() {
    let _lang = lang_lock();
    grainy_i18n::set_language(grainy_i18n::Language::Korean);

    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", 1.25);
    edited.set("contrast", 15);
    let j1 = catalog.add(temp.path().join("j1.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    let j2 = catalog.add(temp.path().join("j2.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    let j3 = catalog.add(temp.path().join("j3.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;
    let j4 = catalog.add(temp.path().join("j4.jpg").to_str().unwrap(), Some(&edited), None, false).unwrap() as u64;

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.select_all();
    cx.flush();
    cx.state::<crate::commands::sync::SyncState>().auto = true;

    // Delete j3 directly in SQLite (simulating external deletion while listed).
    cx.doc.metadata_catalog().unwrap().remove_photos(&[j3 as i64]).unwrap();

    // 1) Normal Auto Sync edit MUST NOT skip deleted photo (exact 97f5c1cd behavior)!
    cx.doc.edit_mut().set("contrast", 40);
    cx.doc.edit_mut().commit("보정 변경");
    cx.flush();
    assert_eq!(cx.doc.stored_settings_of(j1).unwrap().i64("contrast"), 40);
    assert_eq!(cx.doc.stored_settings_of(j2).unwrap().i64("contrast"), 40);
    assert_eq!(
        cx.doc.stored_settings_of(j4).unwrap().i64("contrast"),
        15,
        "normal Auto Sync must stop at deleted j3 (exact 97f5c1cd behavior)"
    );
    assert_eq!(
        cx.status(),
        "처리하지 못했습니다: photo not found · Auto Sync · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );
    assert!(cx.dialogs.iter().any(|d| d.id() == "sync_error"));
    assert!(!cx.state::<crate::commands::sync::SyncState>().syncing);
    cx.dialogs.clear();

    // 2) JPEG-only reset_photos skips deleted j3 and resets j1, j2, j4 with exact 97f5c1cd status!
    let count = crate::commands::sync::reset_photos(&mut cx).unwrap();
    assert_eq!(count, 4);
    assert_eq!(cx.doc.stored_settings_of(j1).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(j2).unwrap().f64("exposure"), 0.0);
    assert_eq!(cx.doc.stored_settings_of(j4).unwrap().f64("exposure"), 0.0);
    assert_eq!(
        cx.status(),
        "보정 초기화 · 3장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );

    // 3) JPEG-only reset_photos with a non-deleted error matches 97f5c1cd text & Err return!
    let mut dirty = grainy_core::defaults();
    dirty.set("exposure", 2.0);
    cx.doc.edit_photos_changed(&[j1, j2, j4], &[dirty.clone(), dirty.clone(), dirty], "테스트").unwrap();
    cx.doc
        .metadata_catalog()
        .unwrap()
        .connection()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_j4 BEFORE UPDATE ON photos WHEN NEW.id = {j4} \
             BEGIN SELECT RAISE(ABORT, 'write denied'); END;"
        ))
        .unwrap();
    let err = crate::commands::sync::reset_photos(&mut cx).expect_err("must fail on j4");
    assert_eq!(
        err,
        "write denied · 보정 초기화 · 2장 변경 · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요."
    );
    assert_eq!(cx.doc.stored_settings_of(j4).unwrap().f64("exposure"), 2.0);
}

/// Point 4: `poll_resets` must stop SQLite attempts on the first library error in that call,
/// leave all unapplied finished photos unchanged, report the error once with exact counts, keep
/// single-photo errors (deleted/missing/unreadable) isolated, and keep `flush` working afterwards.
#[test]
fn p4_poll_resets_stops_on_library_error_reports_once_and_single_photo_errors_keep_going() {
    let _lang = lang_lock();
    grainy_i18n::set_language(grainy_i18n::Language::Korean);

    // Subtest A: 40 finished DNGs (including the open photo!) hitting a write-locked library in `flush()`.
    let temp = tempfile::tempdir().unwrap();
    let lib_dir = temp.path().join("library");
    let catalog = Catalog::new(&lib_dir).unwrap();
    catalog.connection().busy_timeout(Duration::from_millis(120)).unwrap();

    let mut edited = grainy_core::defaults();
    edited.set("exposure", -1.5);
    let legacy_dng_info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"]});
    let mut ids = Vec::new();
    for i in 0..40 {
        let p = temp.path().join(format!("locked_{i:02}.dng"));
        let id = catalog.add(p.to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false).unwrap() as u64;
        ids.push(id);
    }

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let finished = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        let finished = Arc::clone(&finished);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            drop(open);
            finished.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            origin::DngKind::Known(true)
        })
    });

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool);
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.doc.select_all();
    cx.flush();
    assert_eq!(crate::commands::sync::reset_photos(&mut cx).unwrap(), 40);

    // Let all 40 probes finish.
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while finished.load(std::sync::atomic::Ordering::SeqCst) < 40 && Instant::now() < wait_end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(finished.load(std::sync::atomic::Ordering::SeqCst), 40);

    // Lock the database for writing, then call full `cx.flush()`.
    let locker = grainy_catalog::rusqlite::Connection::open(lib_dir.join("catalog.sqlite")).unwrap();
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let t0 = Instant::now();
    cx.flush();
    let elapsed = t0.elapsed();
    locker.execute_batch("ROLLBACK").unwrap();

    assert!(
        elapsed < Duration::from_millis(900),
        "poll_resets retried SQLite across multiple chunks/photos ({elapsed:?}); must stop on first library error"
    );
    assert!(!cx.doc.pending_origin(), "finished entries must be handled and cleared without retrying");
    for &id in &ids {
        assert_eq!(
            cx.doc.stored_settings_of(id).unwrap().f64("exposure"),
            -1.5,
            "photo {id} must remain unchanged after library lock error"
        );
    }
    assert_eq!(cx.settings().f64("exposure"), -1.5, "open photo must remain unchanged on library lock error");
    assert!(
        cx.status().contains("오류 40장") && cx.status().contains("0장 변경"),
        "must report error once with exact photo counts: {}",
        cx.status()
    );

    // `flush` must still work cleanly once the lock is released!
    cx.doc.edit_mut().set("contrast", 33);
    cx.doc.edit_mut().commit("보정 변경");
    cx.flush();
    assert_eq!(cx.doc.stored_settings_of(ids[0]).unwrap().i64("contrast"), 33);

    // Subtest B: Single-photo errors (deleted, missing, unreadable) never stop the others!
    let temp_b = tempfile::tempdir().unwrap();
    let cat_b = Catalog::new(temp_b.path().join("lib_b")).unwrap();
    let g1 = cat_b
        .add(temp_b.path().join("good1.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;
    let del = cat_b
        .add(temp_b.path().join("deleted.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;
    let mis = cat_b
        .add(temp_b.path().join("missing.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;
    let bad = cat_b
        .add(temp_b.path().join("unreadable.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;
    let g2 = cat_b
        .add(temp_b.path().join("good2.dng").to_str().unwrap(), Some(&edited), Some(&legacy_dng_info), false)
        .unwrap() as u64;

    let gate_b = Arc::new((Mutex::new(false), Condvar::new()));
    let pool_b = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate_b = Arc::clone(&gate_b);
        Arc::new(move |path| {
            let (m, cv) = &*gate_b;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            match name {
                "missing.dng" => origin::DngKind::Missing,
                "unreadable.dng" => origin::DngKind::Unreadable,
                _ => origin::DngKind::Known(true),
            }
        })
    });
    let mut doc_b = CatalogDocument::with_catalog(cat_b).unwrap();
    doc_b.set_probe_pool(pool_b);
    doc_b.refresh_now().unwrap();
    let mut cx_b = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc_b));
    cx_b.doc.select(0);
    cx_b.doc.select_all();
    cx_b.flush();
    assert_eq!(crate::commands::sync::reset_photos(&mut cx_b).unwrap(), 5);
    cx_b.doc.metadata_catalog().unwrap().remove_photos(&[del as i64]).unwrap();

    {
        let (m, cv) = &*gate_b;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx_b.doc.pending_origin() && Instant::now() < wait_end {
        if cx_b.doc.origin_ready_to_poll() {
            cx_b.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(cx_b.doc.stored_settings_of(g1).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx_b.doc.stored_settings_of(g2).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx_b.doc.stored_settings_of(mis).unwrap().f64("exposure"), -1.5);
    assert_eq!(cx_b.doc.stored_settings_of(bad).unwrap().f64("exposure"), -1.5);
    assert!(
        cx_b.status().contains("2장 변경")
            && cx_b.status().contains("원본 없음 1장")
            && cx_b.status().contains("읽기 실패 1장"),
        "status={}",
        cx_b.status()
    );
}

/// Helper for Point 5 tests: runs either `develop.reset` (`초기화`) or a real `egui_kittest`
/// exposure-slider double-click through `AppContext::slider`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum P5ResetMode {
    Whole,
    SliderDoubleClick,
}

fn p5_trigger_reset(cx: &mut AppContext, mode: P5ResetMode) {
    match mode {
        P5ResetMode::Whole => {
            assert!(cx.run("develop.reset"));
        }
        P5ResetMode::SliderDoubleClick => {
            use eframe::egui::Id;
            let spec = crate::adjustments::spec("exposure").unwrap();
            let mut h = egui_kittest::Harness::builder()
                .with_size(egui::vec2(360., 80.))
                .with_step_dt(0.02)
                .with_context_setup(|ctx| {
                    crate::fonts::install(ctx);
                    crate::theme::apply(ctx);
                })
                .build_ui_state(
                    |ui, state: &mut &mut AppContext| {
                        state.slider(ui, spec, true);
                    },
                    cx,
                );
            h.run_steps(2);
            // Double-click at the current exposure handle position so click 1 does not drag the value.
            let current_ev = h.state().settings().f64("exposure");
            let slider_rect = h.ctx.read_response(Id::unique(("adjustment", "exposure")).with("slider")).unwrap().rect;
            let track = slider_rect.shrink2(egui::vec2(4.0, 0.0));
            let frac = ((current_ev - spec.low) / (spec.high - spec.low)) as f32;
            let pt = egui::pos2(track.left() + track.width() * frac, slider_rect.center().y);
            h.event(egui::Event::PointerMoved(pt));
            for _ in 0..2 {
                h.event(egui::Event::PointerButton {
                    pos: pt,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
                h.run_steps(1);
                h.event(egui::Event::PointerButton {
                    pos: pt,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                h.run_steps(1);
            }
        }
    }
}

type ProbeGate = Arc<(Mutex<bool>, Condvar)>;

/// Builds a 3-photo library `[0: legacy DNG (waiting probe), 1: NEF (known), 2: NEF (known)]` with
/// distinct edits in 빛 (`exposure`, `contrast`), 디테일 (`sharpen`), and 색상 (`saturation`).
fn p5_fixture() -> (tempfile::TempDir, AppContext, [u64; 3], ProbeGate) {
    let temp = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let dng_path = temp.path().join("open_legacy.dng");
    let nef1_path = temp.path().join("peer1.nef");
    let nef2_path = temp.path().join("peer2.nef");

    let dng_info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"]});
    let nef_info = json!({"format": "NEF", "iso": 400, "raw_default_applied": ["RAW 기본 현상"]});

    let mut dng_edits = grainy_core::defaults();
    dng_edits.set("exposure", -2.0);
    dng_edits.set("contrast", 35);
    dng_edits.set("sharpen", 85);
    dng_edits.set("saturation", 25);
    dng_edits.set("blacks", -30);
    dng_edits.set("noise_color", 25);

    let (mut nef1_edits, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef1_path), None).unwrap();
    nef1_edits.set("exposure", 2.75);
    nef1_edits.set("contrast", 40);
    nef1_edits.set("sharpen", 90);
    nef1_edits.set("saturation", 30);

    let (mut nef2_edits, _) = grainy_raw::raw_defaults::resolve(&nef_info, &[], Some(&nef2_path), None).unwrap();
    nef2_edits.set("exposure", -1.25);
    nef2_edits.set("contrast", -20);
    nef2_edits.set("sharpen", 15);
    nef2_edits.set("saturation", -15);

    let id0 = catalog.add(dng_path.to_str().unwrap(), Some(&dng_edits), Some(&dng_info), false).unwrap() as u64;
    let id1 = catalog.add(nef1_path.to_str().unwrap(), Some(&nef1_edits), Some(&nef_info), false).unwrap() as u64;
    let id2 = catalog.add(nef2_path.to_str().unwrap(), Some(&nef2_edits), Some(&nef_info), false).unwrap() as u64;

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool);
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.flush();
    (temp, cx, [id0, id1, id2], gate)
}

fn p5_release_and_flush(cx: &mut AppContext, gate: &Arc<(Mutex<bool>, Condvar)>) {
    {
        let (m, cv) = &**gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx.doc.pending_origin() && Instant::now() < wait_end {
        if cx.doc.origin_ready_to_poll() {
            cx.flush();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    cx.flush();
    assert!(!cx.doc.pending_origin());
}

fn p5_assert_open_reset(cx: &AppContext, id0: u64, before0: &Settings, mode: P5ResetMode) {
    let after0 = cx.doc.stored_settings_of(id0).unwrap();
    match mode {
        P5ResetMode::Whole => {
            assert_eq!(after0.f64("exposure"), 0.75);
            assert_eq!(after0.i64("contrast"), 0);
            assert_eq!(after0.i64("sharpen"), 60);
            assert_eq!(after0.i64("saturation"), 0);
        }
        P5ResetMode::SliderDoubleClick => {
            let mut expected = before0.clone();
            expected.set("exposure", 0.75);
            assert!(
                crate::state::settings_eq(&after0, &expected),
                "open photo slider reset changed unexpected keys: got={after0:?} expected={expected:?}"
            );
        }
    }
}

/// Point 5: A waiting open-photo reset (`초기화` and exposure slider double-click) must sync ONLY
/// to photos selected at request AND still continuously selected at finish, ONLY if Auto Sync was
/// on at both times without a break, and ONLY with the intersection of copy groups at request & end.
#[test]
fn p5_waiting_open_reset_and_slider_double_click_respect_request_time_auto_sync_scope() {
    use crate::commands::sync::SyncState;
    use crate::dialogs::copy_items::keys_of;
    use crate::state::settings_eq;

    let _lang = lang_lock();
    grainy_i18n::set_language(grainy_i18n::Language::Korean);

    for mode in [P5ResetMode::Whole, P5ResetMode::SliderDoubleClick] {
        // 1) Select other photos while waiting -> newly selected photo 2 must NOT change!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            let before2 = cx.doc.stored_settings_of(id2).unwrap();
            cx.doc.toggle_selected(1); // {0, 1}
            assert!(cx.run("sync.auto")); // Auto Sync ON
            p5_trigger_reset(&mut cx, mode);
            assert!(cx.doc.pending_origin(), "{mode:?}: reset should be waiting");
            cx.doc.toggle_selected(2); // now {0, 1, 2} while waiting!
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(!settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1), "{mode:?}: peer1 should sync");
            assert_eq!(cx.doc.stored_settings_of(id1).unwrap().f64("exposure"), 1.5);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id2).unwrap(), &before2),
                "{mode:?}: newly selected peer2 must NOT change"
            );
            assert!(cx.status().contains("Auto Sync · 2장 변경"), "{mode:?}: status={}", cx.status());
        }

        // 2) Remove one photo while waiting -> removed photo 2 must NOT change, photo 1 still syncs!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before2 = cx.doc.stored_settings_of(id2).unwrap();
            cx.doc.select_all(); // {0, 1, 2}
            assert!(cx.run("sync.auto"));
            p5_trigger_reset(&mut cx, mode);
            cx.doc.toggle_selected(2); // remove photo 2 -> {0, 1}
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert_eq!(cx.doc.stored_settings_of(id1).unwrap().f64("exposure"), 1.5);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id2).unwrap(), &before2),
                "{mode:?}: removed peer2 must NOT change"
            );
            assert!(cx.status().contains("Auto Sync · 2장 변경"), "{mode:?}: status={}", cx.status());
        }

        // 3) Remove all and select them again while waiting -> NEITHER peer1 nor peer2 changes!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            let before2 = cx.doc.stored_settings_of(id2).unwrap();
            cx.doc.select_all(); // {0, 1, 2}
            assert!(cx.run("sync.auto"));
            p5_trigger_reset(&mut cx, mode);
            cx.doc.deselect_others(); // remove all peers -> {0}
            cx.doc.select_all(); // select them again -> {0, 1, 2}
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1),
                "{mode:?}: peer1 must NOT sync after deselect_others + re-select"
            );
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id2).unwrap(), &before2),
                "{mode:?}: peer2 must NOT sync after deselect_others + re-select"
            );
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "{mode:?}: status={}", cx.status());
        }

        // 4) Turn Auto Sync ON while waiting -> must NOT sync!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            let before2 = cx.doc.stored_settings_of(id2).unwrap();
            cx.doc.select_all(); // Auto Sync is OFF
            p5_trigger_reset(&mut cx, mode);
            assert!(cx.run("sync.auto")); // turn ON while waiting!
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1), "{mode:?}: peer1 must NOT sync");
            assert!(settings_eq(&cx.doc.stored_settings_of(id2).unwrap(), &before2), "{mode:?}: peer2 must NOT sync");
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "{mode:?}: status={}", cx.status());
        }

        // 5) Turn Auto Sync OFF while waiting -> must NOT sync!
        {
            let (_t, mut cx, [id0, id1, _], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            cx.doc.toggle_selected(1);
            assert!(cx.run("sync.auto")); // ON
            p5_trigger_reset(&mut cx, mode);
            assert!(cx.run("sync.auto")); // OFF while waiting!
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1), "{mode:?}: peer1 must NOT sync");
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "{mode:?}: status={}", cx.status());
        }

        // 6) Turn Auto Sync OFF and ON again while waiting -> break in Auto Sync -> must NOT sync!
        {
            let (_t, mut cx, [id0, id1, _], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            cx.doc.toggle_selected(1);
            assert!(cx.run("sync.auto")); // ON
            p5_trigger_reset(&mut cx, mode);
            assert!(cx.run("sync.auto")); // OFF
            assert!(cx.run("sync.auto")); // ON again
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1),
                "{mode:?}: peer1 must NOT sync after Auto Sync toggled off and back on"
            );
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "{mode:?}: status={}", cx.status());
        }

        // 7) Change copy groups while waiting -> use ONLY intersection of groups selected at request and at end!
        {
            let (_t, mut cx, [id0, id1, _], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            cx.doc.toggle_selected(1);
            assert!(cx.run("sync.auto"));
            // At request: {빛, 디테일} (NOT 색상).
            cx.state::<SyncState>().copy_keys = keys_of(&[("빛", true), ("디테일", true)]);
            p5_trigger_reset(&mut cx, mode);
            // While waiting: change to {디테일, 색상} (removed 빛, added 색상). Intersection = {디테일} only!
            cx.state::<SyncState>().copy_keys = keys_of(&[("디테일", true), ("색상", true)]);
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            let after1 = cx.doc.stored_settings_of(id1).unwrap();
            match mode {
                P5ResetMode::Whole => {
                    // Only `sharpen` (in 디테일) resets to NEF's 60; 빛 (`exposure`, `contrast`) and 색상 (`saturation`) stay unchanged!
                    let mut expected1 = before1.clone();
                    expected1.set("sharpen", 60);
                    assert!(
                        settings_eq(&after1, &expected1),
                        "Whole reset copy-group intersection mismatch: got={after1:?} expected={expected1:?}"
                    );
                    assert!(cx.status().contains("Auto Sync · 2장 변경"), "status={}", cx.status());
                }
                P5ResetMode::SliderDoubleClick => {
                    // `exposure` is in 빛 (removed before finish) -> peer1 must be 100% unchanged!
                    assert!(
                        settings_eq(&after1, &before1),
                        "Slider reset must NOT sync when exposure group removed while waiting: got={after1:?}"
                    );
                    assert_eq!(cx.status(), "보정 변경 · 1장 변경", "status={}", cx.status());
                }
            }
        }
        // 7b) For SliderDoubleClick: exposure group OFF at request, turned ON while waiting -> must NOT sync!
        if mode == P5ResetMode::SliderDoubleClick {
            let (_t, mut cx, [id0, id1, _], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            cx.doc.toggle_selected(1);
            assert!(cx.run("sync.auto"));
            cx.state::<SyncState>().copy_keys = keys_of(&[("디테일", true)]);
            p5_trigger_reset(&mut cx, mode);
            cx.state::<SyncState>().copy_keys = keys_of(&[("빛", true), ("디테일", true)]);
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1),
                "Slider reset must NOT sync when exposure group was added only after request"
            );
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "status={}", cx.status());
        }

        // 8) Switch to another photo and back while waiting (with normal edit in between!) ->
        //    normal edit works normally; returning & re-selecting does NOT sync old waiting reset!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            cx.doc.toggle_selected(1); // {0, 1}
            assert!(cx.run("sync.auto"));
            p5_trigger_reset(&mut cx, mode);
            // Switch to photo 1, select {1, 2}, make a normal edit -> must sync normally to photo 2!
            cx.select_photo(1);
            cx.doc.toggle_selected(2);
            cx.doc.edit_mut().set("contrast", 55);
            cx.doc.edit_mut().commit("보정 변경");
            cx.flush();
            assert_eq!(cx.doc.stored_settings_of(id1).unwrap().i64("contrast"), 55);
            assert_eq!(cx.doc.stored_settings_of(id2).unwrap().i64("contrast"), 55);
            let snap1 = cx.doc.stored_settings_of(id1).unwrap();
            let snap2 = cx.doc.stored_settings_of(id2).unwrap();
            // Switch back to photo 0 and re-select photo 1.
            cx.select_photo(0);
            cx.doc.toggle_selected(1);
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &snap1),
                "{mode:?}: peer1 must NOT change after switching away and back"
            );
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id2).unwrap(), &snap2),
                "{mode:?}: peer2 must NOT change after switching away and back"
            );
            assert_eq!(cx.status(), "보정 변경 · 1장 변경", "{mode:?}: status={}", cx.status());
        }

        // 9) A later reset of the same photo uses its own NEW request snapshot!
        {
            let (_t, mut cx, [id0, id1, id2], gate) = p5_fixture();
            let before0 = cx.doc.stored_settings_of(id0).unwrap();
            let before1 = cx.doc.stored_settings_of(id1).unwrap();
            // First request: Auto Sync OFF, only {0, 1} selected.
            cx.doc.toggle_selected(1);
            p5_trigger_reset(&mut cx, mode);
            // Change selection to {0, 2}, turn Auto Sync ON, and request a SECOND reset on photo 0!
            cx.doc.deselect_others();
            cx.doc.toggle_selected(2);
            assert!(cx.run("sync.auto"));
            p5_trigger_reset(&mut cx, mode);
            p5_release_and_flush(&mut cx, &gate);
            p5_assert_open_reset(&cx, id0, &before0, mode);
            assert!(
                settings_eq(&cx.doc.stored_settings_of(id1).unwrap(), &before1),
                "{mode:?}: first request's peer1 must NOT change"
            );
            assert_eq!(
                cx.doc.stored_settings_of(id2).unwrap().f64("exposure"),
                1.5,
                "{mode:?}: second request's peer2 MUST sync"
            );
            assert!(cx.status().contains("Auto Sync · 2장 변경"), "{mode:?}: status={}", cx.status());
        }
    }
}

/// Point 6.1: Non-settings / non-file changes (rating, flag, colour label, keywords, stack, list
/// refresh, thumbnail rebuild, relinking another photo) must NOT cancel a waiting reset.
#[test]
fn p6_non_settings_changes_and_bump_do_not_cancel_waiting_resets() {
    use crate::document::catalog::files::FileOp;
    use crate::document::catalog::stacks::StackOp;
    use crate::document::LabelField;

    let temp = tempfile::tempdir().unwrap();
    let dng1 = temp.path().join("waiting.dng");
    let dng2 = temp.path().join("other.dng");
    let dng2_new = temp.path().join("other_relinked.dng");
    std::fs::copy(fixture("linear.dng"), &dng1).unwrap();
    std::fs::copy(fixture("linear.dng"), &dng2).unwrap();
    std::fs::copy(fixture("linear.dng"), &dng2_new).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    let legacy_info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"]});
    let id1 = catalog.add(dng1.to_str().unwrap(), Some(&edited), Some(&legacy_info), false).unwrap() as u64;
    let id2 = catalog.add(dng2.to_str().unwrap(), Some(&edited), Some(&legacy_info), false).unwrap() as u64;

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });

    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool);
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.flush();

    // Start waiting reset on id1.
    assert_eq!(cx.doc.reset_photo(id1, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    assert!(cx.doc.pending_origin());

    // Perform EVERY non-settings / non-file operation while id1 is waiting!
    cx.doc.set_label_field(LabelField::Rating, json!(5)).unwrap();
    cx.doc.set_label_field(LabelField::Flag, json!(1)).unwrap();
    cx.doc.set_label_field(LabelField::Label, json!("red")).unwrap();
    crate::commands::metadata::set_keywords(cx.doc.metadata_catalog().unwrap(), id1 as i64, "nature, landscape")
        .unwrap();
    cx.doc.select_all();
    cx.doc.stack_op(StackOp::Stack { ids: vec![id1, id2] }).unwrap();
    cx.doc.refresh().unwrap();
    cx.doc.file_op(FileOp::Invalidate { ids: vec![id1] }).unwrap();
    cx.doc.file_op(FileOp::Relink { id: id2, path: dng2_new.to_string_lossy().into_owned() }).unwrap();
    cx.doc.refresh().unwrap();

    // Release probe gate -> id1's waiting reset must NOT have been cancelled!
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx.doc.pending_origin() && Instant::now() < wait_end {
        if cx.doc.origin_ready_to_poll() {
            cx.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.flush();
    assert_eq!(
        cx.doc.stored_settings_of(id1).unwrap().f64("exposure"),
        0.75,
        "non-settings/non-file changes or relinking another photo must NOT cancel id1's waiting reset"
    );
}

/// Point 6.2: User edit/undo/redo/re-reset cancels silently (no message), whereas external/non-edit
/// cancellations (relink, new metadata, external file modification, metadata refresh) show a brief
/// KO/EN status message and stop repainting cleanly.
#[test]
fn p6_user_edits_cancel_silently_while_external_changes_report_brief_message() {
    use crate::document::catalog::files::FileOp;
    use grainy_i18n::Language;

    let _lang = lang_lock();
    let prev_lang = grainy_i18n::language();
    grainy_i18n::set_language(Language::Korean);

    let make_waiting = |temp: &tempfile::TempDir, name: &str| {
        let dng = temp.path().join(format!("{name}.dng"));
        std::fs::copy(fixture("linear.dng"), &dng).unwrap();
        let catalog = Catalog::new(temp.path().join(format!("lib_{name}"))).unwrap();
        let mut edited = grainy_core::defaults();
        edited.set("exposure", -2.0);
        let fp = grainy_catalog::preview::signature(&dng).unwrap();
        let info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"], "file_fingerprint": fp});
        let id = catalog.add(dng.to_str().unwrap(), Some(&edited), Some(&info), false).unwrap() as u64;
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let pool = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
            let gate = Arc::clone(&gate);
            Arc::new(move |_| {
                let (m, cv) = &*gate;
                let mut open = m.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
                origin::DngKind::Known(true)
            })
        });
        let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
        doc.set_probe_pool(pool);
        doc.refresh_now().unwrap();
        let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
        cx.doc.select(0);
        cx.flush();
        (dng, id, cx, gate)
    };

    // A) User edit, undo, redo cancel SILENTLY (no cancellation notice).
    let temp = tempfile::tempdir().unwrap();
    {
        let (_dng, id, mut cx, gate) = make_waiting(&temp, "user_edit");
        assert!(cx.run("develop.reset"));
        cx.status.clear();
        cx.doc.edit_mut().set("contrast", 18);
        cx.doc.edit_mut().commit("보정 변경");
        cx.flush();
        {
            let (m, cv) = &*gate;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.flush();
        assert_eq!(cx.doc.stored_settings_of(id).unwrap().f64("exposure"), -2.0);
        assert!(cx.status().is_empty(), "user edit must cancel silently, got status={:?}", cx.status());
    }
    {
        let (_dng, id, mut cx, gate) = make_waiting(&temp, "user_undo");
        cx.doc.edit_mut().set("contrast", 12);
        cx.doc.edit_mut().commit("보정 변경");
        cx.flush();
        assert!(cx.run("develop.reset"));
        cx.status.clear();
        assert!(cx.doc.edit_mut().undo());
        cx.flush();
        {
            let (m, cv) = &*gate;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.flush();
        assert_eq!(cx.doc.stored_settings_of(id).unwrap().f64("exposure"), -2.0);
        assert!(cx.status().is_empty(), "user undo must cancel silently, got status={:?}", cx.status());
    }

    // B) External cancellations (Relink & new metadata) MUST report a brief KO/EN message!
    for (lang, expected_msg) in [
        (Language::Korean, "파일이나 메타데이터가 변경되어 대기 중인 초기화를 취소했습니다."),
        (Language::English, "Cancelled the waiting reset because the file or metadata changed."),
    ] {
        grainy_i18n::set_language(lang);
        let tag = if lang == Language::Korean { "ko" } else { "en" };

        // 1) Relink cancels with brief message.
        let (_dng, id, mut cx, gate) = make_waiting(&temp, &format!("relink_{tag}"));
        let alt = temp.path().join(format!("alt_{tag}.dng"));
        std::fs::copy(fixture("bayer0.dng"), &alt).unwrap();
        assert!(cx.run("develop.reset"));
        cx.status.clear();
        cx.doc.file_op(FileOp::Relink { id, path: alt.to_string_lossy().into_owned() }).unwrap();
        cx.flush();
        assert_eq!(cx.status(), expected_msg, "Relink must show brief cancel message ({tag})");
        {
            let (m, cv) = &*gate;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }

        // 2) New metadata for changed file (`store_metadata` with `!same_file`) cancels with brief message.
        let (dng2, id2, mut cx2, gate2) = make_waiting(&temp, &format!("meta_{tag}"));
        assert!(cx2.run("develop.reset"));
        cx2.status.clear();
        let new_meta = json!({
            "format": "DNG",
            "file_fingerprint": {"path": dng2.to_string_lossy(), "size": 999999u64, "mtime_ns": 123456789u64}
        });
        cx2.doc.store_metadata(id2, &new_meta).unwrap();
        cx2.flush();
        assert_eq!(cx2.status(), expected_msg, "store_metadata (!same_file) must show brief cancel message ({tag})");
        {
            let (m, cv) = &*gate2;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }

        // 3) External editor modification (`FileOp::FileModified`) cancels with brief message.
        let (_dng3, id3, mut cx3, gate3) = make_waiting(&temp, &format!("extmod_{tag}"));
        assert!(cx3.run("develop.reset"));
        cx3.status.clear();
        cx3.doc.file_op(FileOp::FileModified { id: id3 }).unwrap();
        cx3.flush();
        assert_eq!(cx3.status(), expected_msg, "FileOp::FileModified must show brief cancel message ({tag})");
        {
            let (m, cv) = &*gate3;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }

        // 4) Metadata refresh (`cancel_deferred_for_metadata`) cancels with brief message.
        let (_dng4, id4, mut cx4, gate4) = make_waiting(&temp, &format!("metaref_{tag}"));
        assert!(cx4.run("develop.reset"));
        cx4.status.clear();
        cx4.doc.cancel_deferred_for_metadata(&[id4]);
        cx4.flush();
        assert_eq!(cx4.status(), expected_msg, "metadata refresh must show brief cancel message ({tag})");
        {
            let (m, cv) = &*gate4;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
    }
    grainy_i18n::set_language(prev_lang);
}

/// Point 6.3: A real preview decode of an offline preview / smart preview packet (`previews/<id>.npz`)
/// for a linear DNG whose original is missing must NEVER set `Frame.linear_raw` or resolve `pending_exposure`.
#[test]
fn p6_offline_preview_decode_never_counts_as_reading_original() {
    let _lang = lang_lock();
    grainy_i18n::set_language(grainy_i18n::Language::Korean);

    let temp = tempfile::tempdir().unwrap();
    let dng = temp.path().join("linear_offline.dng");
    std::fs::copy(fixture("linear.dng"), &dng).unwrap();
    let lib_dir = temp.path().join("library");
    let catalog = Catalog::new(&lib_dir).unwrap();
    let report =
        import::import_files(&catalog, std::slice::from_ref(&dng), &[], &AtomicBool::new(false), &|_, _, _| {})
            .unwrap();
    let id = report.added[0] as u64;

    // Generate a REAL offline smart preview packet while original is present.
    let previews_dir = lib_dir.join("previews");
    std::fs::create_dir_all(&previews_dir).unwrap();
    let row = catalog.photo(id as i64).unwrap().unwrap();
    crate::commands::files::write_packet(&previews_dir, &row).unwrap();

    // Strip `linear_raw` (simulating a 0.7.0 row), edit exposure, clear cache, and remove the original!
    let mut info = row["info"].as_object().unwrap().clone();
    info.shift_remove("linear_raw");
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    catalog.edit(id as i64, &edited, "테스트").unwrap();
    catalog
        .connection()
        .execute(
            "UPDATE photos SET metadata=?1 WHERE id=?2",
            grainy_catalog::rusqlite::params![
                grainy_catalog::json::dumps(&Value::Object(info), true, false, false),
                id as i64
            ],
        )
        .unwrap();
    origin::forget_dng_path(&dng);
    std::fs::remove_file(&dng).unwrap();

    // Open with the REAL background render Worker so it decodes the `.npz` offline preview!
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(crate::worker::Worker::new()), Box::new(doc));
    cx.doc.select(0);
    cx.refresh_picture();

    let wait_end = Instant::now() + Duration::from_secs(10);
    while cx.frame().is_none() && Instant::now() < wait_end {
        cx.poll_picture(false);
        std::thread::sleep(Duration::from_millis(10));
    }
    let frame = cx.frame().expect("real Worker must decode offline preview packet").clone();
    assert_eq!(frame.linear_raw, None, "offline preview decode must NEVER populate Frame.linear_raw");
    assert!(
        cx.doc.edit().pending_exposure.as_ref().and_then(|p| p.exposure()).is_none(),
        "offline preview decode must NEVER resolve pending_exposure"
    );

    // Requesting a reset must probe the missing original and fail cleanly (NOT reset to 0.75!).
    assert!(cx.run("develop.reset"));
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx.doc.pending_origin() && Instant::now() < wait_end {
        if cx.doc.origin_ready_to_poll() {
            cx.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.flush();
    assert_eq!(cx.settings().f64("exposure"), -2.0, "offline preview must not cause reset without original");
    assert_eq!(cx.status(), crate::text::tr(origin::unavailable_message(origin::DngKind::Missing)));
}

/// Point 6.4: Verify render request counts across `photo_changed()` callers (switch photo, listing
/// refresh on same photo, relink with stale frame in flight, ApplyRelinks on open & non-open folder,
/// Restore): never skips a render, never accepts a stale frame, and never double-renders.
#[test]
fn p6_photo_changed_render_counts_and_no_stale_frame_or_skipped_render() {
    use grainy_library::folder_locations::Plan;

    let temp = tempfile::tempdir().unwrap();
    let dir_a = temp.path().join("a");
    let dir_b = temp.path().join("b");
    let dir_c = temp.path().join("c");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::create_dir_all(&dir_c).unwrap();
    let p1 = dir_a.join("p1.dng");
    let p1_new = dir_b.join("p1_new.dng");
    let p2 = dir_c.join("p2.jpg");
    let p2_new = dir_b.join("p2_moved.jpg");
    std::fs::copy(fixture("linear.dng"), &p1).unwrap();
    std::fs::copy(fixture("bayer0.dng"), &p1_new).unwrap();
    image::RgbImage::from_pixel(16, 16, image::Rgb([50, 100, 150])).save(&p2).unwrap();
    image::RgbImage::from_pixel(16, 16, image::Rgb([50, 100, 150])).save(&p2_new).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let (w, h) = TestCard::SIZE;
    let info1 = json!({"format": "DNG", "width": w, "height": h, "raw_default_applied": ["RAW 기본 현상"]});
    let info2 = json!({"format": "JPEG", "width": w, "height": h});
    let id1 = catalog.add(p1.to_str().unwrap(), None, Some(&info1), false).unwrap() as u64;
    let id2 = catalog.add(p2.to_str().unwrap(), None, Some(&info2), false).unwrap() as u64;

    let paused = Arc::new(AtomicBool::new(false));
    let (renderer, render_count) = ControlledRenderer::new(Arc::clone(&paused));
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.refresh_now().unwrap();
    let ctx = egui::Context::default();
    let mut app = GrainyApp::with_document(&ctx, Box::new(renderer), Box::new(doc));
    app.cx.state::<crate::folder_watch::WatchState>().automatic_off = true;
    app.cx.state::<crate::folders::FolderPanel>().automatic_off = true;

    // 1) Initial open of photo 1 (a legacy DNG whose `after_load` calls `store_metadata` -> `set_origin`)
    //    must submit ONLY 1 render (set_origin must NOT bump edit.version() or cause a duplicate render!).
    let _ = settle_app(&ctx, &mut app, 250);
    let r_open = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r_open, 1, "initial open of DNG must submit exactly 1 render (never double-render on set_origin)");
    assert!(app.cx.frame().is_some());

    // 2) Listing refresh where open photo stays id1 -> 0 extra render requests.
    app.cx.doc.request_refresh(false);
    let _ = settle_app(&ctx, &mut app, 250);
    assert!(app.cx.idle(), "listing refresh must settle");
    assert_eq!(
        render_count.load(std::sync::atomic::Ordering::SeqCst),
        r_open,
        "same-photo listing refresh = 0 renders"
    );

    // 3) Switch photo 1 -> photo 2 -> exactly 1 render request (identical to 97f5c1cd!).
    app.cx.select_photo(1);
    let _ = settle_app(&ctx, &mut app, 250);
    let r_switch = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r_switch - r_open, 1, "select_photo switch = 1 render (matches 97f5c1cd)");
    assert_eq!(app.cx.frame().unwrap().photo, id2);

    // 4) ApplyRelinks on NON-open folder (dir_a -> dir_b, while id2 in dir_c is open) -> 0 extra renders!
    let plan_other = Plan {
        source: dir_a.to_string_lossy().into_owned(),
        destination: dir_b.to_string_lossy().into_owned(),
        updates: vec![(p1_new.to_string_lossy().into_owned(), id1 as i64)],
        found: 1,
        missing: 0,
    };
    crate::folders::apply_many(&mut app.cx, vec![plan_other]).unwrap();
    let _ = settle_app(&ctx, &mut app, 250);
    assert!(app.cx.idle(), "non-open ApplyRelinks listing refresh must settle");
    assert_eq!(
        render_count.load(std::sync::atomic::Ordering::SeqCst),
        r_switch,
        "ApplyRelinks on non-open photo must cause 0 extra renders"
    );

    // 5) Relink OPEN photo (id2 -> p2_new) while an edit render for the OLD path is still in flight:
    //    late frame from old path must be rejected, and reopened photo renders cleanly ONCE (never blank/skipped).
    paused.store(true, std::sync::atomic::Ordering::SeqCst);
    app.cx.doc.edit_mut().set("contrast", 10);
    let _ = step_app(&ctx, &mut app); // submits in-flight render for old p2
    let r_before_relink = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r_before_relink, r_switch + 1);
    let stale_id = app.cx.frame().unwrap().id + 1;
    app.cx.doc.edit_mut().commit("보정 변경");
    crate::commands::files::relink_to(&mut app.cx, &p2_new);
    // Unpause now so the stale pre-relink reply arrives alongside the reopen!
    paused.store(false, std::sync::atomic::Ordering::SeqCst);
    let _ = settle_app(&ctx, &mut app, 250);
    assert!(app.cx.idle(), "Relink listing refresh must settle");
    let r_relink = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        r_relink - r_before_relink,
        1,
        "Relink of open photo must submit exactly 1 fresh render (never skip/blank, never double-submit)"
    );
    assert!(app.cx.frame().is_some(), "open photo must have a valid frame after Relink (never blank)");
    assert_eq!(app.cx.frame().unwrap().photo, id2);
    assert!(app.cx.frame().unwrap().id > stale_id, "stale pre-relink frame must have been rejected");

    // 6) ApplyRelinks on OPEN photo (dir_b -> dir_c for id2) -> exactly 1 fresh render with valid frame!
    let plan_open = Plan {
        source: dir_b.to_string_lossy().into_owned(),
        destination: dir_c.to_string_lossy().into_owned(),
        updates: vec![(p2.to_string_lossy().into_owned(), id2 as i64)],
        found: 1,
        missing: 0,
    };
    crate::folders::apply_many(&mut app.cx, vec![plan_open]).unwrap();
    let _ = settle_app(&ctx, &mut app, 250);
    assert!(app.cx.idle(), "open ApplyRelinks listing refresh must settle");
    let r_apply_open = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r_apply_open - r_relink, 1, "ApplyRelinks of open photo = 1 fresh render");
    assert!(app.cx.frame().is_some());

    // 7) Backup + Restore -> exactly 1 fresh render once photo reopens!
    let backup = temp.path().join("backup.sqlite");
    app.cx.doc.file_op(crate::document::catalog::files::FileOp::Backup { path: backup.clone() }).unwrap();
    crate::commands::files::restore_from(&mut app.cx, &backup);
    let _ = settle_app(&ctx, &mut app, 250);
    assert!(app.cx.idle(), "Restore listing refresh must settle");
    let r_restore = render_count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r_restore - r_apply_open, 1, "Restore = 1 fresh render");
    assert!(app.cx.frame().is_some());

    // 8) Direct AppContext::refresh_picture() check (isolated from view_need): exactly 1 render per photo change,
    //    0 when open photo stays the same!
    drop(app);
    let paused2 = Arc::new(AtomicBool::new(false));
    let (renderer2, count2) = ControlledRenderer::new(paused2);
    let mut doc2 = CatalogDocument::with_catalog(Catalog::new(temp.path().join("library")).unwrap()).unwrap();
    doc2.refresh_now().unwrap();
    let mut cx2 = AppContext::new(&egui::Context::default(), Box::new(renderer2), Box::new(doc2));
    cx2.refresh_picture();
    cx2.refresh_picture();
    assert_eq!(count2.load(std::sync::atomic::Ordering::SeqCst), 1, "initial open = 1 render");
    cx2.doc.refresh().unwrap();
    cx2.refresh_picture();
    assert_eq!(count2.load(std::sync::atomic::Ordering::SeqCst), 1, "same-photo refresh = 0 renders");
    cx2.select_photo(1);
    cx2.refresh_picture();
    cx2.refresh_picture();
    assert_eq!(count2.load(std::sync::atomic::Ordering::SeqCst), 2, "switch photo = 1 render");
    cx2.select_photo(0);
    cx2.refresh_picture();
    cx2.refresh_picture();
    assert_eq!(count2.load(std::sync::atomic::Ordering::SeqCst), 3, "switch back = 1 render");
}

/// Point 6.5: Virtual copies sharing the same DNG file share one background read when both wait,
/// cancelling one keeps the other resetting, and a preview decode of one resolves the other.
#[test]
fn p6_virtual_copy_sharing_same_file_shares_probe_and_handles_cancel_and_decode() {
    let temp = super::origin_tests::canonical_tempdir();
    let shared = temp.path().join("shared_vc.dng");
    std::fs::copy(fixture("linear.dng"), &shared).unwrap();

    let catalog = Catalog::new(temp.path().join("library")).unwrap();
    let mut edited = grainy_core::defaults();
    edited.set("exposure", -2.0);
    let legacy_info = json!({"format": "DNG", "raw_default_applied": ["RAW 기본 현상"]});
    let id1 = catalog.add(shared.to_str().unwrap(), Some(&edited), Some(&legacy_info), false).unwrap() as u64;
    let id2 = catalog.virtual_copy(id1 as i64).unwrap() as u64;

    // A) Both wait -> only ONE probe read; releasing resets BOTH virtual copies!
    let gate_a = Arc::new((Mutex::new(false), Condvar::new()));
    let reads_a = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pool_a = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate_a);
        let reads = Arc::clone(&reads_a);
        Arc::new(move |_| {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });
    let mut doc = CatalogDocument::with_catalog(catalog).unwrap();
    doc.set_probe_pool(pool_a);
    doc.refresh_now().unwrap();
    let mut cx = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc));
    cx.doc.select(0);
    cx.flush();

    assert_eq!(cx.doc.reset_photo(id1, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    assert_eq!(cx.doc.reset_photo(id2, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    {
        let (m, cv) = &*gate_a;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx.doc.pending_origin() && Instant::now() < wait_end {
        if cx.doc.origin_ready_to_poll() {
            cx.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.flush();
    assert_eq!(reads_a.load(std::sync::atomic::Ordering::SeqCst), 1, "virtual copies must share ONE probe read");
    assert_eq!(cx.doc.stored_settings_of(id1).unwrap().f64("exposure"), 0.75);
    assert_eq!(cx.doc.stored_settings_of(id2).unwrap().f64("exposure"), 0.75);

    // B) Both wait -> cancel id1 via user edit -> id2 STILL resets to 0.75!
    cx.doc.edit_photos_changed(&[id1, id2], &[edited.clone(), edited.clone()], "re-dirty").unwrap();
    let gate_b = Arc::new((Mutex::new(false), Condvar::new()));
    let pool_b = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate_b);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });
    // Build a fresh doc over the same catalog to swap probe pool cleanly.
    let lib_dir = temp.path().join("library");
    drop(cx);
    let mut doc_b = CatalogDocument::with_catalog(Catalog::new(&lib_dir).unwrap()).unwrap();
    doc_b.set_probe_pool(pool_b);
    doc_b.refresh_now().unwrap();
    let mut cx_b = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc_b));
    cx_b.doc.select(0);
    cx_b.flush();

    assert_eq!(cx_b.doc.reset_photo(id1, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    assert_eq!(cx_b.doc.reset_photo(id2, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    cx_b.doc.edit_mut().set("contrast", 25);
    cx_b.doc.edit_mut().commit("보정 변경");
    cx_b.flush();
    {
        let (m, cv) = &*gate_b;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let wait_end = Instant::now() + Duration::from_secs(5);
    while cx_b.doc.pending_origin() && Instant::now() < wait_end {
        if cx_b.doc.origin_ready_to_poll() {
            cx_b.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cx_b.flush();
    assert_eq!(cx_b.doc.stored_settings_of(id1).unwrap().f64("exposure"), -2.0, "cancelled id1 stays unchanged");
    assert_eq!(cx_b.doc.stored_settings_of(id2).unwrap().f64("exposure"), 0.75, "peer virtual copy id2 still resets");

    // C) Preview decode of id1 (`set_linear_raw_for_path(id1, &shared, true)`) must also resolve
    //    waiting virtual copy id2 even while id2's probe is blocked!
    cx_b.doc.edit_photos_changed(&[id2], &[edited], "re-dirty2").unwrap();
    drop(cx_b);
    let gate_c = Arc::new((Mutex::new(false), Condvar::new()));
    let pool_c = origin::DngProbePool::with_prober(4, 64, origin::system_clock(), {
        let gate = Arc::clone(&gate_c);
        Arc::new(move |_| {
            let (m, cv) = &*gate;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            origin::DngKind::Known(true)
        })
    });
    let mut doc_c = CatalogDocument::with_catalog(Catalog::new(&lib_dir).unwrap()).unwrap();
    doc_c.set_probe_pool(pool_c);
    doc_c.refresh_now().unwrap();
    let mut cx_c = AppContext::new(&egui::Context::default(), Box::new(TestCard::default()), Box::new(doc_c));
    cx_c.doc.select(0); // id1 open
    cx_c.flush();
    // Only id2 waits for reset; id1 receives a preview decode of the same original file.
    assert_eq!(cx_c.doc.reset_photo(id2, "보정 초기화").unwrap(), ResetOutcome::Waiting);
    cx_c.doc.set_linear_raw_for_path(id1, &shared, true);
    cx_c.flush();
    assert!(
        !cx_c.doc.pending_origin(),
        "preview decode of id1 must resolve waiting virtual copy id2 sharing the same file"
    );
    assert_eq!(cx_c.doc.stored_settings_of(id2).unwrap().f64("exposure"), 0.75);
    {
        let (m, cv) = &*gate_c;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}
