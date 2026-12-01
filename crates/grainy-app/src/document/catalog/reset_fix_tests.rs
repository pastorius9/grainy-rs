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
                origin::DngKind::Known(idx % 2 == 0)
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
    let prev_lang = grainy_i18n::language();
    for lang in [Language::Korean, Language::English] {
        grainy_i18n::set_language(lang);
        let temp = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(temp.path().join("library")).unwrap();
        let mut edited = grainy_core::defaults();
        edited.set("exposure", -1.5);
        let info = json!({"format":"DNG","raw_default_applied":["RAW 기본 현상"]});

        // Two drives x 2 threads = all 4 threads occupied, plus 1 single photo and 5 queued photos.
        let (d1, d2, d3) = if cfg!(windows) {
            (r"U:\d1", r"V:\d2", r"W:\d3")
        } else {
            ("/Volumes/D1", "/Volumes/D2", "/Volumes/D3")
        };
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
    let pool = origin::DngProbePool::with_prober(
        4,
        64,
        origin::system_clock(),
        {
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
        },
    );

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
    assert!(
        pool.queue_len() <= 150,
        "cancelled requests remained in pool queue: queue_len={}",
        pool.queue_len()
    );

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
    let pool = origin::DngProbePool::with_prober(
        4,
        64,
        origin::system_clock(),
        {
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
        },
    );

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
    assert!(median_ms < 50.0, "median frame blocked for {median_ms:.2}ms during 1,000-result burst");
    assert!(max_ms < 150.0, "a frame blocked for {max_ms:.2}ms during 1,000-result burst");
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
    let mut opts = crate::export::ExportOptions::default();
    opts.folder = export_dir.to_string_lossy().into_owned();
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
