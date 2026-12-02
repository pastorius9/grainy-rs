use super::*;
use std::sync::mpsc;

struct Gate {
    state: Mutex<(bool, usize)>,
    cv: Condvar,
}

impl Gate {
    fn closed() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new((false, 0)), cv: Condvar::new() })
    }
    fn open_already() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new((true, 0)), cv: Condvar::new() })
    }
    fn enter_and_wait(&self) {
        let mut s = lock(&self.state);
        s.1 += 1;
        self.cv.notify_all();
        while !s.0 {
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn wait_entered(&self, count: usize) {
        let mut s = lock(&self.state);
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.1 < count {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timed out waiting for gate entry {count} (got {})", s.1);
            s = self.cv.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    fn entered(&self) -> usize {
        lock(&self.state).1
    }
    fn open(&self) {
        let mut s = lock(&self.state);
        s.0 = true;
        self.cv.notify_all();
    }
}

struct OpenOnDrop(Arc<Gate>);
impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

fn copy_dng(dir: &Path, name: &str, src_name: &str, pad_to: Option<usize>) -> PathBuf {
    let dest = dir.join(name);
    let mut bytes = std::fs::read(grainy_testkit::root().join("golden/rawload/_files").join(src_name)).unwrap();
    if let Some(len) = pad_to {
        assert!(bytes.len() <= len);
        bytes.resize(len, 0);
    }
    std::fs::write(&dest, bytes).unwrap();
    dest
}

fn fake_fit_loaded(
    path: &Path,
    settings: &Settings,
) -> Result<(grainy_engine::files::Loaded, Option<AnalysisSeed>), String> {
    let mut loaded = load_photo(path, Some(PREVIEW_SIZE), settings).map_err(|e| e.to_string())?;
    // Report > PREVIEW_SIZE original dimensions so prepare_zoom treats the tiny test DNG as zoomable.
    loaded.metadata.insert("width".into(), serde_json::json!(4000));
    loaded.metadata.insert("height".into(), serde_json::json!(3000));
    Ok((loaded, None))
}

fn job(id: u64, photo: u64, path: &Path, resolution: Resolution, settings: Settings) -> PreviewJob {
    PreviewJob { id, photo, path: path.to_path_buf(), settings, resolution, crop: Crop::Cropped }
}

fn make_worker(ops: TestOps) -> (Worker, mpsc::Receiver<()>) {
    let mut worker = Worker::start_with_ops(None, None, None, Arc::new(ops));
    let (tx, rx) = mpsc::channel();
    worker.set_waker(Arc::new(move || {
        let _ = tx.send(());
    }));
    worker.set_view_size(Some(1024));
    (worker, rx)
}

fn recv_reply(worker: &mut Worker, rx: &mpsc::Receiver<()>, timeout: Duration) -> Reply {
    let deadline = Instant::now() + timeout;
    loop {
        let replies = worker.poll();
        if let Some(reply) = replies.into_iter().next() {
            return reply;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for worker reply");
        let _ = rx.recv_timeout(rem);
    }
}

fn recv_frame_id(worker: &mut Worker, rx: &mpsc::Receiver<()>, expected_id: u64) -> Arc<Frame> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    loop {
        for reply in worker.poll() {
            match reply {
                Reply::Frame(frame) => {
                    if frame.id == expected_id {
                        return frame;
                    }
                    seen.push(format!("Frame({}, photo={}, {:?})", frame.id, frame.photo, frame.resolution));
                }
                Reply::Failed { id, photo, message } => {
                    panic!("unexpected Reply::Failed(id={id}, photo={photo}): {message} (seen={seen:?})");
                }
                Reply::Thumbnail(_) => {}
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for frame id={expected_id}; seen={seen:?}");
        let _ = rx.recv_timeout(rem);
    }
}

fn wait_idle(worker: &Worker) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !worker.idle() {
        assert!(
            Instant::now() < deadline,
            "worker did not become idle (running={})",
            lock(&worker.shared.queues).running
        );
        std::thread::yield_now();
    }
}

fn wait_running_zero(worker: &Worker) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while lock(&worker.shared.queues).running != 0 {
        assert!(Instant::now() < deadline, "queues.running stayed {}", lock(&worker.shared.queues).running);
        std::thread::yield_now();
    }
}

/// Test 1: Zoom, then several full-resolution requests with other tiles during the check:
/// 0 foreground decodes, 1 check, a frame as soon as the check ends, newest request answered.
#[test]
fn t1_multiple_full_requests_during_check_use_one_check_zero_fg_decodes_and_answer_newest() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let bg_decodes = Arc::new(AtomicUsize::new(0));
    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let spawns = Arc::new(AtomicUsize::new(0));
    let bg_done = Gate::open_already();
    let verify_gate = Gate::closed();
    let _vg = OpenOnDrop(verify_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_d, bg_g) = (bg_decodes.clone(), bg_done.clone());
    let (ck, vg) = (checks.clone(), verify_gate.clone());
    let (fg_d, sp, we) = (fg_decodes.clone(), spawns.clone(), wait_enter.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            bg_d.fetch_add(1, Ordering::SeqCst);
            let out = PreparedFull::load(p, s).ok();
            bg_g.enter_and_wait();
            out
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            ck.fetch_add(1, Ordering::SeqCst);
            vg.enter_and_wait();
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        load_full: Some(Arc::new(move |p, s, tok, res| {
            fg_d.fetch_add(1, Ordering::SeqCst);
            load(p, None, s, tok, res, None)
        })),
        spawn_verify: Some(Arc::new(move |body| {
            sp.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new().name("test-verify".into()).spawn(body)
        })),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
    let fit = recv_frame_id(&mut worker, &rx, 1);
    assert_eq!(fit.resolution, Resolution::Fit);
    bg_done.wait_entered(1);

    worker.set_tile_roi(Some([0.1, 0.1, 0.4, 0.4]));
    worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
    verify_gate.wait_entered(1);
    wait_enter.wait_entered(1);

    // Send several full-resolution requests with different tiles while the check is blocked.
    for (id, roi) in [(3, [0.2, 0.2, 0.5, 0.5]), (4, [0.3, 0.3, 0.6, 0.6]), (5, [0.4, 0.4, 0.7, 0.7])] {
        worker.set_tile_roi(Some(roi));
        worker.preview(job(id, 1, &path, Resolution::Full, settings.clone()));
    }

    // Release the single check and expect the newest request (id=5) to be answered with 0 foreground decodes.
    verify_gate.open();
    let sharp = recv_frame_id(&mut worker, &rx, 5);
    assert_eq!(sharp.resolution, Resolution::Full);
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0, "must not foreground-decode after losing zoom_source");
    assert_eq!(bg_decodes.load(Ordering::SeqCst), 1, "must decode once in total");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "must verify once in total");
    assert_eq!(spawns.load(Ordering::SeqCst), 1, "must spawn one verifier");
    wait_idle(&worker);
}

/// Test 2: Zoom, then several full-resolution requests while the background decode is still running:
/// 1 decode in total, 0 foreground decodes, 1 check, newest request answered.
#[test]
fn t2_multiple_full_requests_during_background_decode_decode_only_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let bg_decodes = Arc::new(AtomicUsize::new(0));
    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let spawns = Arc::new(AtomicUsize::new(0));
    let decode_gate = Gate::closed();
    let _dg = OpenOnDrop(decode_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_d, dg) = (bg_decodes.clone(), decode_gate.clone());
    let (ck, fg_d, sp, we) = (checks.clone(), fg_decodes.clone(), spawns.clone(), wait_enter.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            bg_d.fetch_add(1, Ordering::SeqCst);
            dg.enter_and_wait();
            PreparedFull::load(p, s).ok()
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            ck.fetch_add(1, Ordering::SeqCst);
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        load_full: Some(Arc::new(move |p, s, tok, res| {
            fg_d.fetch_add(1, Ordering::SeqCst);
            load(p, None, s, tok, res, None)
        })),
        spawn_verify: Some(Arc::new(move |body| {
            sp.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new().name("test-verify".into()).spawn(body)
        })),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
    recv_frame_id(&mut worker, &rx, 1);
    decode_gate.wait_entered(1);

    // Background decode is blocked. Send Zoom, wait until preview thread is waiting, then send more tiles.
    worker.set_tile_roi(Some([0.1, 0.1, 0.4, 0.4]));
    worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
    wait_enter.wait_entered(1);

    worker.set_tile_roi(Some([0.2, 0.2, 0.5, 0.5]));
    worker.preview(job(3, 1, &path, Resolution::Full, settings.clone()));
    worker.set_tile_roi(Some([0.3, 0.3, 0.6, 0.6]));
    worker.preview(job(4, 1, &path, Resolution::Full, settings.clone()));

    // Wait until either job(4) joined the decode wait OR (pre-fix bug) triggered a 2nd concurrent decode!
    let deadline = Instant::now() + Duration::from_secs(5);
    while wait_enter.entered() < 2 && fg_decodes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        fg_decodes.load(Ordering::SeqCst),
        0,
        "must not start a second concurrent decode while background decode is still running (bg={}, fg={}, verifier_spawns={})",
        bg_decodes.load(Ordering::SeqCst),
        fg_decodes.load(Ordering::SeqCst),
        spawns.load(Ordering::SeqCst),
    );
    assert_eq!(spawns.load(Ordering::SeqCst), 0, "verifier must not spawn before background decode finishes");
    decode_gate.open();

    let sharp = recv_frame_id(&mut worker, &rx, 4);
    assert_eq!(sharp.resolution, Resolution::Full);
    assert_eq!(bg_decodes.load(Ordering::SeqCst) + fg_decodes.load(Ordering::SeqCst), 1, "1 decode in total");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "1 check in total");
    wait_idle(&worker);
}

/// Test 3: Zoom, Fit, zoom again during the check, and again during the decode.
/// Fit is answered while the check or decode is still blocked; second zoom joins; 1 decode & 1 check total.
#[test]
fn t3_zoom_fit_zoom_during_check_and_during_decode_answers_fit_and_reuses_work() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);

    // Part A: during check
    {
        let bg_decodes = Arc::new(AtomicUsize::new(0));
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let bg_done = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_d, bg_g) = (bg_decodes.clone(), bg_done.clone());
        let (ck, vg) = (checks.clone(), verify_gate.clone());
        let (fg_d, we) = (fg_decodes.clone(), wait_enter.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                bg_d.fetch_add(1, Ordering::SeqCst);
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                ck.fetch_add(1, Ordering::SeqCst);
                vg.enter_and_wait();
                d.verify_while(p, s, cancelled)
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        let settings = grainy_core::defaults();
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        // Fit arrives while check is still blocked and must be answered straight away.
        worker.preview(job(3, 1, &path, Resolution::Fit, settings.clone()));
        let fit_reply = recv_frame_id(&mut worker, &rx, 3);
        assert_eq!(fit_reply.resolution, Resolution::Fit);

        // Second zoom joins the already-running check.
        let expected_waits = wait_enter.entered() + 1;
        worker.preview(job(4, 1, &path, Resolution::Full, settings.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while wait_enter.entered() < expected_waits
            && fg_decodes.load(Ordering::SeqCst) == 0
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            fg_decodes.load(Ordering::SeqCst),
            0,
            "during-check second zoom must join running check, not foreground-decode"
        );
        wait_enter.wait_entered(expected_waits);
        verify_gate.open();

        let full_reply = recv_frame_id(&mut worker, &rx, 4);
        assert_eq!(full_reply.resolution, Resolution::Full);
        assert_eq!(bg_decodes.load(Ordering::SeqCst), 1);
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }

    // Part B: during decode
    {
        let bg_decodes = Arc::new(AtomicUsize::new(0));
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let decode_gate = Gate::closed();
        let _dg = OpenOnDrop(decode_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_d, dg) = (bg_decodes.clone(), decode_gate.clone());
        let (ck, fg_d, we) = (checks.clone(), fg_decodes.clone(), wait_enter.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                bg_d.fetch_add(1, Ordering::SeqCst);
                dg.enter_and_wait();
                PreparedFull::load(p, s).ok()
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                ck.fetch_add(1, Ordering::SeqCst);
                d.verify_while(p, s, cancelled)
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        let settings = grainy_core::defaults();
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        decode_gate.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        wait_enter.wait_entered(1);

        // Fit arrives while decode is still blocked and must be answered straight away.
        worker.preview(job(3, 1, &path, Resolution::Fit, settings.clone()));
        let fit_reply = recv_frame_id(&mut worker, &rx, 3);
        assert_eq!(fit_reply.resolution, Resolution::Fit);

        // Second zoom joins the decode (and then runs one check).
        let expected_waits = wait_enter.entered() + 1;
        worker.preview(job(4, 1, &path, Resolution::Full, settings.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while wait_enter.entered() < expected_waits
            && fg_decodes.load(Ordering::SeqCst) == 0
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            fg_decodes.load(Ordering::SeqCst),
            0,
            "during-decode second zoom must join running decode, not foreground-decode"
        );
        wait_enter.wait_entered(expected_waits);
        decode_gate.open();

        let full_reply = recv_frame_id(&mut worker, &rx, 4);
        assert_eq!(full_reply.resolution, Resolution::Full);
        assert_eq!(bg_decodes.load(Ordering::SeqCst), 1);
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }
}

/// Test 4: Steady stream of mixed Fit and full-resolution requests (slider drag at 1:1)
/// with a slow check: the sharp frame still appears after a single check.
#[test]
fn t4_mixed_fit_and_full_stream_shows_sharp_frame_after_single_check() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let bg_decodes = Arc::new(AtomicUsize::new(0));
    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let bg_done = Gate::open_already();
    let verify_gate = Gate::closed();
    let _vg = OpenOnDrop(verify_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_d, bg_g) = (bg_decodes.clone(), bg_done.clone());
    let (ck, vg) = (checks.clone(), verify_gate.clone());
    let (fg_d, we) = (fg_decodes.clone(), wait_enter.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            bg_d.fetch_add(1, Ordering::SeqCst);
            let out = PreparedFull::load(p, s).ok();
            bg_g.enter_and_wait();
            out
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            ck.fetch_add(1, Ordering::SeqCst);
            vg.enter_and_wait();
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        load_full: Some(Arc::new(move |p, s, tok, res| {
            fg_d.fetch_add(1, Ordering::SeqCst);
            load(p, None, s, tok, res, None)
        })),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let mut settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
    recv_frame_id(&mut worker, &rx, 1);
    bg_done.wait_entered(1);

    // First zoom starts the slow check.
    worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
    verify_gate.wait_entered(1);
    wait_enter.wait_entered(1);

    // Simulate slider drag at 1:1: alternating Fit and Full while check is still running.
    let mut next_id = 3u64;
    for step in 1..=5 {
        settings.set("exposure", step as f64 * 0.1);
        let fit_id = next_id;
        next_id += 1;
        worker.preview(job(fit_id, 1, &path, Resolution::Fit, settings.clone()));
        let fit = recv_frame_id(&mut worker, &rx, fit_id);
        assert_eq!(fit.resolution, Resolution::Fit);

        let full_id = next_id;
        next_id += 1;
        let expected_waits = wait_enter.entered() + 1;
        worker.preview(job(full_id, 1, &path, Resolution::Full, settings.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while wait_enter.entered() < expected_waits
            && fg_decodes.load(Ordering::SeqCst) == 0
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            fg_decodes.load(Ordering::SeqCst),
            0,
            "step {step}: Full request in mixed Fit/Full stream must join slow check, not reload"
        );
        wait_enter.wait_entered(expected_waits);
    }

    // Release the single slow check; the latest Full request must produce a sharp frame at once.
    let final_full_id = next_id - 1;
    verify_gate.open();
    let sharp = recv_frame_id(&mut worker, &rx, final_full_id);
    assert_eq!(sharp.resolution, Resolution::Full);
    assert_eq!(bg_decodes.load(Ordering::SeqCst), 1);
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    wait_idle(&worker);
}

/// Test 5: Switching to another photo during the check or the decode:
/// the other photo is shown straight away, nothing from the first is used or published, running -> 0.
#[test]
fn t5_switching_photo_during_check_or_decode_shows_new_photo_and_publishes_nothing_old() {
    let tmp = tempfile::tempdir().unwrap();
    let path_a = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let path_b = copy_dng(tmp.path(), "b.dng", "bayer1.dng", None);

    // Part A: switch during check
    {
        let bg_done = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let verify_finished = Gate::open_already();
        let wait_enter = Gate::open_already();
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let published_a = Arc::new(AtomicUsize::new(0));

        let bg_g = bg_done.clone();
        let (vg, vf, sc) = (verify_gate.clone(), verify_finished.clone(), saw_cancel.clone());
        let (pa, path_a_check, we) = (published_a.clone(), path_a.clone(), wait_enter.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                vg.enter_and_wait();
                if cancelled() {
                    sc.store(true, Ordering::SeqCst);
                }
                let res = d.verify_while(p, s, cancelled);
                vf.enter_and_wait();
                res
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            on_publish: Some(Arc::new(move |p| {
                if p == path_a_check {
                    pa.fetch_add(1, Ordering::SeqCst);
                }
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        let settings = grainy_core::defaults();
        worker.preview(job(1, 1, &path_a, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);

        worker.preview(job(2, 1, &path_a, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        // Switch to photo B while photo A's check is blocked.
        worker.preview(job(3, 2, &path_b, Resolution::Fit, settings.clone()));
        let frame_b = recv_frame_id(&mut worker, &rx, 3);
        assert_eq!(frame_b.photo, 2);
        wait_running_zero(&worker);

        verify_gate.open();
        verify_finished.wait_entered(1);
        assert!(saw_cancel.load(Ordering::SeqCst), "photo A check must be cancelled on photo switch");
        assert_eq!(published_a.load(Ordering::SeqCst), 0, "photo A must not be published");
        assert!(worker.poll().is_empty(), "no stray reply from photo A");
        wait_idle(&worker);
    }

    // Part B: switch during decode
    {
        let decode_gate = Gate::closed();
        let _dg = OpenOnDrop(decode_gate.clone());
        let checks = Arc::new(AtomicUsize::new(0));
        let published_a = Arc::new(AtomicUsize::new(0));
        let wait_enter = Gate::open_already();

        let (dg, ck) = (decode_gate.clone(), checks.clone());
        let (pa, path_a_check, we) = (published_a.clone(), path_a.clone(), wait_enter.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                dg.enter_and_wait();
                PreparedFull::load(p, s).ok()
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                ck.fetch_add(1, Ordering::SeqCst);
                d.verify_while(p, s, cancelled)
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            on_publish: Some(Arc::new(move |p| {
                if p == path_a_check {
                    pa.fetch_add(1, Ordering::SeqCst);
                }
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        let settings = grainy_core::defaults();
        worker.preview(job(1, 1, &path_a, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        decode_gate.wait_entered(1);

        worker.preview(job(2, 1, &path_a, Resolution::Full, settings.clone()));
        wait_enter.wait_entered(1);

        // Switch to photo B while photo A's decode is still blocked.
        worker.preview(job(3, 2, &path_b, Resolution::Fit, settings.clone()));
        let frame_b = recv_frame_id(&mut worker, &rx, 3);
        assert_eq!(frame_b.photo, 2);
        wait_running_zero(&worker);

        decode_gate.open();
        assert_eq!(checks.load(Ordering::SeqCst), 0, "must not verify discarded photo A after switch");
        assert_eq!(published_a.load(Ordering::SeqCst), 0);
        assert!(worker.poll().is_empty());
        wait_idle(&worker);
    }
}

/// Test 6: File replaced during check (same size & mtime, and different size & mtime)
/// and load key changed between joining the check and using its result: old pixels never shown.
#[test]
fn t6_replaced_file_and_load_key_change_never_show_old_pixels() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = grainy_core::defaults();
    let padded_a = copy_dng(tmp.path(), "ref_a.dng", "bayer0.dng", Some(16384));
    let padded_b = copy_dng(tmp.path(), "ref_b.dng", "bayer1.dng", Some(16384));
    let raw_b = copy_dng(tmp.path(), "raw_b.dng", "bayer1.dng", None);

    // Compute reference full-res RGBA for A and B to prove pixel identity.
    let render_ref = |p: &Path| {
        let mut state = PreviewState::new(None, None);
        let proof = crate::render::SoftProof::default();
        let frame = state
            .render(
                &job(1, 1, p, Resolution::Full, settings.clone()),
                RenderInputs {
                    monitor: None,
                    soft_proof: &proof,
                    hdr_view: Default::default(),
                    view: None,
                    tile_roi: None,
                    promotion: None,
                },
            )
            .unwrap()
            .unwrap();
        frame.preview.rgba
    };
    let pixels_a = render_ref(&padded_a);
    let pixels_b = render_ref(&padded_b);
    assert_ne!(pixels_a, pixels_b, "test fixtures must produce distinct pixels");

    // Part 6a (same size & mtime) and Part 6b (different size & mtime)
    for same_stamp in [true, false] {
        let path = tmp.path().join(if same_stamp { "same_stamp.dng" } else { "diff_stamp.dng" });
        std::fs::copy(&padded_a, &path).unwrap();
        let orig_mtime = path.metadata().unwrap().modified().unwrap();
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let bg_done = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());

        let bg_g = bg_done.clone();
        let vg = verify_gate.clone();
        let fg_d = fg_decodes.clone();
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                vg.enter_and_wait();
                d.verify_while(p, s, cancelled)
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);

        if same_stamp {
            std::fs::copy(&padded_b, &path).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(orig_mtime).unwrap();
            assert_eq!(path.metadata().unwrap().len(), 16384);
            assert_eq!(path.metadata().unwrap().modified().unwrap(), orig_mtime);
        } else {
            std::fs::copy(&raw_b, &path).unwrap();
            let later = orig_mtime + Duration::from_secs(5);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
        }

        verify_gate.open();
        let frame = recv_frame_id(&mut worker, &rx, 2);
        assert!(frame.preview.rgba == pixels_b, "same_stamp={same_stamp}: must show new pixels, not old");
        assert!(frame.preview.rgba != pixels_a);
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }

    // Part 6c-i: Settings load key changes between joining the check and using its result
    {
        let path = tmp.path().join("key_change_settings.dng");
        std::fs::copy(&padded_a, &path).unwrap();
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let published = Arc::new(AtomicUsize::new(0));
        let bg_done = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_g, vg, fg_d, pub_c, we) =
            (bg_done.clone(), verify_gate.clone(), fg_decodes.clone(), published.clone(), wait_enter.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                vg.enter_and_wait();
                d.verify_while(p, s, cancelled)
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_publish: Some(Arc::new(move |_| {
                pub_c.fetch_add(1, Ordering::SeqCst);
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        let mut prophoto = settings.clone();
        prophoto.set("working_space", "ProPhoto");
        worker.preview(job(3, 1, &path, Resolution::Full, prophoto));
        verify_gate.open();

        let frame = recv_frame_id(&mut worker, &rx, 3);
        assert_eq!(frame.resolution, Resolution::Full);
        assert_eq!(published.load(Ordering::SeqCst), 0, "old working_space check must not be used or published");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }

    // Part 6c-ii: File load key changes on disk AFTER check finishes reading old bytes, BEFORE accept!
    {
        let path = tmp.path().join("key_change_disk.dng");
        std::fs::copy(&padded_a, &path).unwrap();
        let orig_mtime = path.metadata().unwrap().modified().unwrap();
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let bg_done = Gate::open_already();
        let replaced = Arc::new(AtomicBool::new(false));

        let (bg_g, fg_d, rep, raw_b_path) = (bg_done.clone(), fg_decodes.clone(), replaced.clone(), raw_b.clone());
        let (mut worker, rx) = make_worker(TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_verify_accept: Some(Arc::new(move |p| {
                if !rep.swap(true, Ordering::SeqCst) {
                    std::fs::copy(&raw_b_path, p).unwrap();
                    let later = orig_mtime + Duration::from_secs(10);
                    std::fs::File::options().write(true).open(p).unwrap().set_modified(later).unwrap();
                }
            })),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        });

        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        let frame = recv_frame_id(&mut worker, &rx, 2);
        assert!(frame.preview.rgba == pixels_b, "load-key change before accept must reject old pixels");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }
}

/// Test 7: A read that never returns: Fit and other photos still work, no second verifier starts,
/// a full-resolution request for the same photo does not call `load()` while the first read waits,
/// and closing the app and changing the library still work.
#[test]
fn t7_stalled_read_keeps_fit_other_photos_same_photo_full_library_change_and_shutdown_working() {
    let tmp = tempfile::tempdir().unwrap();
    let path_a = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let path_b = copy_dng(tmp.path(), "b.dng", "bayer1.dng", None);
    let hung_gate = Gate::closed();
    let _hg = OpenOnDrop(hung_gate.clone());
    let bg_done = Gate::open_already();
    let wait_enter = Gate::open_already();
    let spawns = Arc::new(AtomicUsize::new(0));
    let fg_loads_a = Arc::new(AtomicUsize::new(0));
    let fg_loads_b = Arc::new(AtomicUsize::new(0));

    let (hg, bg_g, we) = (hung_gate.clone(), bg_done.clone(), wait_enter.clone());
    let (sp, fg_a, fg_b) = (spawns.clone(), fg_loads_a.clone(), fg_loads_b.clone());
    let (path_a_fg, path_b_fg) = (path_a.clone(), path_b.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            let out = PreparedFull::load(p, s).ok();
            bg_g.enter_and_wait();
            out
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            // Ignores `cancelled` to simulate an uninterruptible OS read on a hung drive.
            hg.enter_and_wait();
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        load_full: Some(Arc::new(move |p, s, tok, res| {
            if p == path_a_fg {
                fg_a.fetch_add(1, Ordering::SeqCst);
            } else if p == path_b_fg {
                fg_b.fetch_add(1, Ordering::SeqCst);
            }
            load(p, None, s, tok, res, None)
        })),
        spawn_verify: Some(Arc::new(move |body| {
            sp.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new().name("test-verify-hung".into()).spawn(body)
        })),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path_a, Resolution::Fit, settings.clone()));
    recv_frame_id(&mut worker, &rx, 1);
    bg_done.wait_entered(1);

    // Start hung verification on photo A.
    worker.preview(job(2, 1, &path_a, Resolution::Full, settings.clone()));
    hung_gate.wait_entered(1);
    wait_enter.wait_entered(1);
    assert_eq!(spawns.load(Ordering::SeqCst), 1);

    // 1. Fit for photo A still works straight away.
    worker.preview(job(3, 1, &path_a, Resolution::Fit, settings.clone()));
    assert_eq!(recv_frame_id(&mut worker, &rx, 3).resolution, Resolution::Fit);

    // 2. Full-resolution request for photo A must join the waiting read, NOT call load() or spawn a 2nd verifier.
    let expected_waits = wait_enter.entered() + 1;
    worker.preview(job(4, 1, &path_a, Resolution::Full, settings.clone()));
    // Give either wait_enter or an erroneous reply a chance to happen deterministically:
    // Fit for photo A next forces preview_loop to have processed job(4) if it didn't wait,
    // or interrupts job(4)'s wait if it did join cleanly!
    let wait_deadline = Instant::now() + Duration::from_secs(2);
    while wait_enter.entered() < expected_waits
        && fg_loads_a.load(Ordering::SeqCst) == 0
        && Instant::now() < wait_deadline
    {
        std::thread::yield_now();
    }
    assert_eq!(fg_loads_a.load(Ordering::SeqCst), 0, "must not call load() on photo A while its verifier read waits");
    assert_eq!(spawns.load(Ordering::SeqCst), 1, "must never spawn a second verifier");

    // 3. Other photo (B) still works (Fit and Full, with no second verifier).
    worker.preview(job(5, 2, &path_b, Resolution::Fit, settings.clone()));
    assert_eq!(recv_frame_id(&mut worker, &rx, 5).photo, 2);
    bg_done.wait_entered(2);
    worker.preview(job(6, 2, &path_b, Resolution::Full, settings.clone()));
    let frame_b_full = recv_frame_id(&mut worker, &rx, 6);
    assert_eq!(frame_b_full.photo, 2);
    assert_eq!(frame_b_full.resolution, Resolution::Full);
    assert_eq!(spawns.load(Ordering::SeqCst), 1, "still only one verifier across another original");
    assert_eq!(fg_loads_b.load(Ordering::SeqCst), 1, "another original falls back to normal load after bounded wait");

    // 4. Changing library works and still shares the single verifier slot.
    worker.set_library(Some(tmp.path().join("lib2")));
    let (tx2, rx2) = mpsc::channel();
    worker.set_waker(Arc::new(move || {
        let _ = tx2.send(());
    }));
    worker.set_view_size(Some(1024));
    worker.preview(job(7, 2, &path_b, Resolution::Fit, settings.clone()));
    assert_eq!(recv_frame_id(&mut worker, &rx2, 7).photo, 2);
    bg_done.wait_entered(3);
    worker.preview(job(8, 2, &path_b, Resolution::Full, settings.clone()));
    assert_eq!(recv_frame_id(&mut worker, &rx2, 8).resolution, Resolution::Full);
    assert_eq!(spawns.load(Ordering::SeqCst), 1, "must not spawn a second verifier after library switch");

    // 5. Closing the app (dropping worker) completes cleanly without blocking on the hung read.
    let old_shared = worker.shared.clone();
    drop(worker);
    assert!(old_shared.shutdown.load(Ordering::Acquire));
}

/// Test 8: Decode panics, verifier panics, verifier thread can't start, and empty decode result:
/// each leads to a normal load and nothing waits forever.
#[test]
fn t8_decode_panic_verifier_panic_spawn_failure_and_empty_decode_fall_back_to_normal_load() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let settings = grainy_core::defaults();

    #[derive(Clone, Copy, Debug)]
    enum Mode {
        DecodePanic,
        VerifyPanic,
        SpawnErr,
        DecodeEmpty,
    }

    for mode in [Mode::DecodePanic, Mode::VerifyPanic, Mode::SpawnErr, Mode::DecodeEmpty] {
        let bg_decodes = Arc::new(AtomicUsize::new(0));
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let bg_entered = Gate::open_already();
        let decode_busy = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(VerifierGate::new());

        let (bg_d, bg_e) = (bg_decodes.clone(), bg_entered.clone());
        let fg_d = fg_decodes.clone();
        let ops = TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                bg_d.fetch_add(1, Ordering::SeqCst);
                bg_e.enter_and_wait();
                match mode {
                    Mode::DecodePanic => panic!("simulated decode panic"),
                    Mode::DecodeEmpty => None,
                    Mode::VerifyPanic | Mode::SpawnErr => PreparedFull::load(p, s).ok(),
                }
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| match mode {
                Mode::VerifyPanic => panic!("simulated verifier panic"),
                _ => d.verify_while(p, s, cancelled),
            })),
            load_fit: Some(Arc::new(fake_fit_loaded)),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            spawn_verify: Some(Arc::new(move |body| match mode {
                Mode::SpawnErr => Err(std::io::Error::other("simulated spawn failure")),
                _ => std::thread::Builder::new().name("test-verify-err".into()).spawn(body),
            })),
            zoom_delay: Duration::ZERO,
            allow_cpu_zoom: true,
            decode_busy: Some(decode_busy.clone()),
            verify_gate: Some(gate.clone()),
            ..Default::default()
        };
        let (mut worker, rx) = make_worker(ops);
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_entered.wait_entered(1);

        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        let full = recv_frame_id(&mut worker, &rx, 2);
        assert_eq!(full.resolution, Resolution::Full, "{mode:?}");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 1, "{mode:?}: must fall back to normal load");
        assert_eq!(bg_decodes.load(Ordering::SeqCst), 1, "{mode:?}: must not re-run panicked background decode");
        wait_idle(&worker);
        assert!(!decode_busy.load(Ordering::Acquire), "{mode:?}: decode_busy must be released");
        assert!(gate.try_acquire(), "{mode:?}: verify_gate must be released");
        gate.release();
    }
}

/// Test 9: Real preview_loop receives Ok(None) from render: running returns to 0,
/// no error message appears, and the next request is answered.
#[test]
fn t9_preview_loop_ok_none_resets_running_without_error_and_answers_next_request() {
    let tmp = tempfile::tempdir().unwrap();
    let path_a = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let path_b = copy_dng(tmp.path(), "b.dng", "bayer1.dng", None);
    let bg_done = Gate::open_already();
    let verify_gate = Gate::closed();
    let _vg = OpenOnDrop(verify_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_g, vg, we) = (bg_done.clone(), verify_gate.clone(), wait_enter.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            let out = PreparedFull::load(p, s).ok();
            bg_g.enter_and_wait();
            out
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            vg.enter_and_wait();
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path_a, Resolution::Fit, settings.clone()));
    recv_frame_id(&mut worker, &rx, 1);
    bg_done.wait_entered(1);

    // Full(2) enters wait; Fit(3) for photo B forces render(2) to return Ok(None) inside real preview_loop.
    worker.preview(job(2, 1, &path_a, Resolution::Full, settings.clone()));
    verify_gate.wait_entered(1);
    wait_enter.wait_entered(1);

    worker.preview(job(3, 2, &path_b, Resolution::Fit, settings.clone()));
    let reply = recv_reply(&mut worker, &rx, Duration::from_secs(10));
    match reply {
        Reply::Frame(f) => assert_eq!((f.id, f.photo), (3, 2)),
        other => panic!("expected Reply::Frame(3, 2), got {other:?}"),
    }
    verify_gate.open();
    wait_running_zero(&worker);
    assert!(worker.poll().is_empty(), "Ok(None) must emit neither Reply::Frame nor Reply::Failed");
    assert!(worker.idle());
}

/// Finished check must win over a waiting Full request for the same original (cached into `sources`
/// so the newest waiting request gets a `source_hit` with 0 foreground decodes).
#[test]
fn t10_finished_check_wins_over_waiting_same_original_full_request() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let settings = grainy_core::defaults();
    let key = LoadSettings::new(&path, &settings);
    let prepared = PreparedFull::load(&path, &settings).unwrap();
    let verified = prepared.verify_while(&path, &settings, || false).unwrap();

    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let published = Arc::new(AtomicUsize::new(0));
    let (fg_d, pub_c) = (fg_decodes.clone(), published.clone());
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
        test_ops: Arc::new(TestOps {
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_publish: Some(Arc::new(move |_| {
                pub_c.fetch_add(1, Ordering::SeqCst);
            })),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        }),
        test_gpu: Default::default(),
    });

    let mut state = PreviewState::new(None, None);
    state.worker = Arc::downgrade(&shared);
    state.verifying = Some(Verifying {
        path: path.clone(),
        key: key.clone(),
        cancelled: Arc::new(AtomicBool::new(false)),
        outcome: Arc::new(OnceLock::from(VerifyOutcome::Ready(Box::new(verified)))),
        handle: None,
    });

    // Queue a newer Full request for the exact same original BEFORE resolving the finished check.
    let newer = job(3, 1, &path, Resolution::Full, settings.clone());
    lock(&shared.queues).preview =
        Some(QueuedPreview { job: newer.clone(), view: None, tile_roi: Some([0.2, 0.2, 0.6, 0.6]), warm: None });

    let older = job(2, 1, &path, Resolution::Full, settings);
    assert_eq!(state.source(&older).unwrap(), None, "yields to newer Full after caching verified original");
    assert_eq!(published.load(Ordering::SeqCst), 1, "finished check must be accepted, not discarded");
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);

    // Next iteration pops `newer` and hits `state.sources` with 0 foreground decodes.
    lock(&shared.queues).preview = None;
    assert!(state.source(&newer).unwrap().is_some());
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
}

/// Returning to Fit during a check keeps `zoom_source` available for tile preparation,
/// and a replaced tile plan is cancelled so it cannot block a new plan.
#[test]
fn t11_fit_during_check_keeps_zoom_source_and_replaced_tile_cannot_block_new_plan() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_dng(tmp.path(), "a.dng", "bayer0.dng", None);
    let bg_decodes = Arc::new(AtomicUsize::new(0));
    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let bg_done = Gate::open_already();
    let verify_gate = Gate::closed();
    let _vg = OpenOnDrop(verify_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_d, bg_g) = (bg_decodes.clone(), bg_done.clone());
    let (ck, vg) = (checks.clone(), verify_gate.clone());
    let (fg_d, we) = (fg_decodes.clone(), wait_enter.clone());
    let (mut worker, rx) = make_worker(TestOps {
        bg_decode: Some(Arc::new(move |p, s| {
            bg_d.fetch_add(1, Ordering::SeqCst);
            let out = PreparedFull::load(p, s).ok();
            bg_g.enter_and_wait();
            out
        })),
        verify: Some(Arc::new(move |d, p, s, cancelled| {
            ck.fetch_add(1, Ordering::SeqCst);
            vg.enter_and_wait();
            d.verify_while(p, s, cancelled)
        })),
        load_fit: Some(Arc::new(fake_fit_loaded)),
        load_full: Some(Arc::new(move |p, s, tok, res| {
            fg_d.fetch_add(1, Ordering::SeqCst);
            load(p, None, s, tok, res, None)
        })),
        on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
        zoom_delay: Duration::ZERO,
        allow_cpu_zoom: true,
        decode_busy: Some(Arc::new(AtomicBool::new(false))),
        verify_gate: Some(Arc::new(VerifierGate::new())),
        ..Default::default()
    });

    let settings = grainy_core::defaults();
    worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
    recv_frame_id(&mut worker, &rx, 1);
    bg_done.wait_entered(1);

    // Arm a tile plan for Fit(1), mark it READY, promote it on Full(2), then replace Full(2) with Fit(3).
    let hint1 = crate::render::ActualHint {
        fit_id: 1,
        window: None,
        roi: [0.25, 0.25, 0.75, 0.75],
        viewport: [1000.0, 700.0, 1.0],
    };
    worker.hint_actual(Some(hint1), true);
    let plan1 = lock(&worker.shared.queues).idle_tile.clone().unwrap();
    plan1.phase.store(READY, Ordering::Release);

    worker.set_tile_roi(Some(hint1.roi));
    worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
    verify_gate.wait_entered(1);
    wait_enter.wait_entered(1);

    // Go back to Fit during the check; Fit(3) answers immediately.
    worker.set_tile_roi(None);
    worker.preview(job(3, 1, &path, Resolution::Fit, settings.clone()));
    let fit3 = recv_frame_id(&mut worker, &rx, 3);
    assert_eq!(fit3.resolution, Resolution::Fit);

    // Arm a fresh tile plan for Fit(3) while the check is still running; old plan1 cannot block plan2.
    let hint3 = crate::render::ActualHint { fit_id: 3, ..hint1 };
    worker.hint_actual(Some(hint3), true);
    let plan2 = lock(&worker.shared.queues).idle_tile.clone().unwrap();
    assert!(!Arc::ptr_eq(&plan1, &plan2));
    assert!(!plan2.work.cancelled());
    wait_idle(&worker);
    assert!(lock(&worker.shared.queues).eligible_tile(true).is_some_and(|p| Arc::ptr_eq(p, &plan2)));

    // Also test replacing a queued Full request that still carries a promoted `warm` plan
    // (guaranteed not to be popped yet by testing while `worker.shared.shutdown` is set on a
    // separate worker instance, or directly via `Worker::preview`).
    let mut isolated = Worker::new();
    isolated.shared.stop();
    // Wait until `isolated`'s preview thread exits so `queues.preview` cannot be popped mid-test.
    let iso_plan = Arc::new(IdleTile {
        hint: hint3,
        fit: job(3, 1, &path, Resolution::Fit, settings.clone()),
        deadline: Instant::now(),
        work: Arc::default(),
        phase: AtomicU8::new(READY),
    });
    lock(&isolated.shared.queues).idle_tile = Some(iso_plan.clone());
    isolated.set_tile_roi(Some(hint3.roi));
    isolated.preview(job(4, 1, &path, Resolution::Full, settings.clone()));
    assert!(!iso_plan.work.cancelled(), "matching Full promotes the ready tile");
    assert!(lock(&isolated.shared.queues).preview.as_ref().and_then(|p| p.warm.as_ref()).is_some());
    isolated.set_tile_roi(None);
    isolated.preview(job(5, 1, &path, Resolution::Fit, settings.clone()));
    assert!(iso_plan.work.cancelled(), "replaced queued request must cancel its promoted tile");
    isolated.hint_actual(Some(crate::render::ActualHint { fit_id: 5, ..hint3 }), true);
    let iso_plan2 = lock(&isolated.shared.queues).idle_tile.clone().unwrap();
    assert!(!Arc::ptr_eq(&iso_plan, &iso_plan2));
    assert!(!iso_plan2.work.cancelled());

    // Release the single check while at Fit(3); next Full(4) uses the completed check with 0 foreground decodes.
    verify_gate.open();
    worker.preview(job(4, 1, &path, Resolution::Full, settings));
    let full4 = recv_frame_id(&mut worker, &rx, 4);
    assert_eq!(full4.resolution, Resolution::Full);
    assert_eq!(bg_decodes.load(Ordering::SeqCst), 1);
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    wait_idle(&worker);
}

fn shared_wgpu_for_test(test_name: &str) -> Option<crate::gpu_worker::SharedWgpu> {
    if grainy_gpu::gpu_tests_switched_off(test_name) {
        return None;
    }
    use grainy_gpu::wgpu;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .ok()?;
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() }),
    )
    .ok()?;
    Some(crate::gpu_worker::SharedWgpu { adapter, device, queue })
}

/// Build a valid uncompressed 16-bit Bayer DNG larger than `PREVIEW_SIZE` (2112x1408)
/// by resizing the golden `bayer0.dng` header so `PreparedFull::load`, `verify_while`,
/// and `GpuCache::prepare_tile` all exercise the real production pipeline.
fn write_large_dng(dir: &Path, name: &str, seed: u16) -> PathBuf {
    const W: usize = 2112;
    const H: usize = 1408;
    const HEADER: usize = 560;
    let src = std::fs::read(grainy_testkit::root().join("golden/rawload/_files/bayer0.dng")).unwrap();
    let mut out = Vec::with_capacity(HEADER + W * H * 2);
    out.extend_from_slice(&src[..HEADER]);
    let ifd = u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(out[ifd..ifd + 2].try_into().unwrap()) as usize;
    for i in 0..count {
        let at = ifd + 2 + i * 12;
        let tag = u16::from_le_bytes(out[at..at + 2].try_into().unwrap());
        let patch = |buf: &mut [u8], ty: u16, cnt: u32, val: u32| {
            buf[at + 2..at + 4].copy_from_slice(&ty.to_le_bytes());
            buf[at + 4..at + 8].copy_from_slice(&cnt.to_le_bytes());
            buf[at + 8..at + 12].copy_from_slice(&val.to_le_bytes());
        };
        match tag {
            0x0100 => patch(&mut out, 4, 1, W as u32),
            0x0101 => patch(&mut out, 4, 1, H as u32),
            0x0111 => patch(&mut out, 4, 1, HEADER as u32),
            0x0116 => patch(&mut out, 4, 1, H as u32),
            0x0117 => patch(&mut out, 4, 1, (W * H * 2) as u32),
            _ => {}
        }
    }
    for y in 0..H {
        let base = ((y as u32 * 23).wrapping_add(u32::from(seed) * 7919)) as u16;
        for x in 0..W {
            let v = 2048u16.wrapping_add(base.wrapping_add(((x as u32 * 17) & 0x3fff) as u16)) & 0x7fff;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    let path = dir.join(name);
    std::fs::write(&path, out).unwrap();
    path
}

fn tile_settings() -> Settings {
    let mut s = grainy_core::defaults();
    s.set("raw_mode", "legacy");
    s.set("dcp_profile", false);
    s.set("working_space", "sRGB");
    s
}

fn make_gpu_worker(shared: crate::gpu_worker::SharedWgpu, ops: TestOps) -> (Worker, mpsc::Receiver<()>) {
    let mut worker =
        Worker::start_with_ops(Some(crate::gpu_worker::Control::new(true)), Some(shared), None, Arc::new(ops));
    let (tx, rx) = mpsc::channel();
    worker.set_waker(Arc::new(move || {
        let _ = tx.send(());
    }));
    worker.set_view_size(Some(1024));
    (worker, rx)
}

fn arm_and_wait_ready(worker: &mut Worker, fit_id: u64, roi: [f32; 4], tile_ready: &Gate, expected_ready: usize) {
    worker.hint_actual(
        Some(crate::render::ActualHint { fit_id, window: None, roi, viewport: [1200.0, 800.0, 1.0] }),
        true,
    );
    tile_ready.wait_entered(expected_ready);
}

fn gpu_of(worker: &Worker) -> Arc<grainy_gpu::Gpu> {
    lock(&worker.shared.test_gpu).clone().expect("shared GPU must be initialized")
}

/// Kept-tile Test 1: A prepared tile exists, Z is pressed, Fit arrives during the check,
/// then Z again: the second Z uses the kept tile (`idle_tile_hit`), with 0 foreground decodes and 1 check.
#[test]
fn t12_kept_tile_survives_fit_during_check_and_hits_on_second_zoom() {
    let Some(shared) = shared_wgpu_for_test("t12_kept_tile_survives_fit_during_check_and_hits_on_second_zoom") else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = write_large_dng(tmp.path(), "a.dng", 1);
    let fg_decodes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
    let bg_done = Gate::open_already();
    let tile_ready = Gate::open_already();
    let verify_gate = Gate::closed();
    let _vg = OpenOnDrop(verify_gate.clone());
    let wait_enter = Gate::open_already();

    let (bg_g, tr_g, vg, we) = (bg_done.clone(), tile_ready.clone(), verify_gate.clone(), wait_enter.clone());
    let (fg_d, ck, hits) = (fg_decodes.clone(), checks.clone(), hit_ids.clone());
    let (mut worker, rx) = make_gpu_worker(
        shared,
        TestOps {
            bg_decode: Some(Arc::new(move |p, s| {
                let out = PreparedFull::load(p, s).ok();
                bg_g.enter_and_wait();
                out
            })),
            verify: Some(Arc::new(move |d, p, s, cancelled| {
                ck.fetch_add(1, Ordering::SeqCst);
                vg.enter_and_wait();
                d.verify_while(p, s, cancelled)
            })),
            load_full: Some(Arc::new(move |p, s, tok, res| {
                fg_d.fetch_add(1, Ordering::SeqCst);
                load(p, None, s, tok, res, None)
            })),
            on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
            on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
            on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
            zoom_delay: Duration::ZERO,
            tile_delay: Duration::ZERO,
            decode_busy: Some(Arc::new(AtomicBool::new(false))),
            verify_gate: Some(Arc::new(VerifierGate::new())),
            ..Default::default()
        },
    );

    let settings = tile_settings();
    let roi = [0.25, 0.25, 0.75, 0.75];
    worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
    let fit1 = recv_frame_id(&mut worker, &rx, 1);
    assert!(fit1.gpu.is_some(), "expected shared zero-copy GPU Fit");
    bg_done.wait_entered(1);
    wait_idle(&worker);

    arm_and_wait_ready(&mut worker, 1, roi, &tile_ready, 1);
    let gpu = gpu_of(&worker);
    assert!(gpu.pool_counters().idle_tile_live_buffers > 0, "prepared tile must hold live GPU buffers");

    // First Z promotes the prepared tile and blocks inside the content check.
    worker.set_tile_roi(Some(roi));
    worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
    verify_gate.wait_entered(1);
    wait_enter.wait_entered(1);

    // Fit arrives during the check and must answer straight away while the tile is kept.
    worker.set_tile_roi(None);
    worker.preview(job(3, 1, &path, Resolution::Fit, settings.clone()));
    let fit3 = recv_frame_id(&mut worker, &rx, 3);
    assert_eq!(fit3.resolution, Resolution::Fit);

    // Second Z joins the running check and must adopt the kept tile (`idle_tile_hit`).
    let expected_waits = wait_enter.entered() + 1;
    worker.set_tile_roi(Some(roi));
    worker.preview(job(4, 1, &path, Resolution::Full, settings));
    wait_enter.wait_entered(expected_waits);
    verify_gate.open();

    let sharp = recv_frame_id(&mut worker, &rx, 4);
    assert_eq!(sharp.resolution, Resolution::Full);
    assert!(sharp.gpu.is_some() && sharp.tile_uv.is_some());
    assert_eq!(*lock(&hit_ids), vec![4], "second Z must adopt the kept tile (idle_tile_hit)");
    assert_eq!(fg_decodes.load(Ordering::SeqCst), 0, "must perform 0 foreground decodes");
    assert_eq!(checks.load(Ordering::SeqCst), 1, "must perform 1 content check");
    wait_idle(&worker);
}

/// Kept-tile Test 2: A prepared tile exists, Z is pressed, and a newer full-resolution request
/// for another tile region of the same photo arrives during the check:
/// the newest request is answered, and the kept tile is used if it covers that region, or released if it doesn't.
#[test]
fn t13_kept_tile_across_newer_full_region_uses_when_covered_and_releases_when_not() {
    let Some(shared) =
        shared_wgpu_for_test("t13_kept_tile_across_newer_full_region_uses_when_covered_and_releases_when_not")
    else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = write_large_dng(tmp.path(), "a.dng", 2);
    let settings = tile_settings();

    // Part A: newer Full region IS covered by the kept tile -> uses kept tile (`idle_tile_hit`).
    {
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_g, tr_g, vg, we) = (bg_done.clone(), tile_ready.clone(), verify_gate.clone(), wait_enter.clone());
        let (fg_d, ck, hits) = (fg_decodes.clone(), checks.clone(), hit_ids.clone());
        let (mut worker, rx) = make_gpu_worker(
            shared.clone(),
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    ck.fetch_add(1, Ordering::SeqCst);
                    vg.enter_and_wait();
                    d.verify_while(p, s, cancelled)
                })),
                load_full: Some(Arc::new(move |p, s, tok, res| {
                    fg_d.fetch_add(1, Ordering::SeqCst);
                    load(p, None, s, tok, res, None)
                })),
                on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        let outer = [0.20, 0.20, 0.80, 0.80];
        let inner = [0.30, 0.30, 0.70, 0.70];
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);

        arm_and_wait_ready(&mut worker, 1, outer, &tile_ready, 1);

        worker.set_tile_roi(Some(outer));
        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        let expected_waits = wait_enter.entered() + 1;
        worker.set_tile_roi(Some(inner));
        worker.preview(job(3, 1, &path, Resolution::Full, settings.clone()));
        wait_enter.wait_entered(expected_waits);
        verify_gate.open();

        let sharp = recv_frame_id(&mut worker, &rx, 3);
        let uv = sharp.tile_uv.expect("expected GPU tile");
        assert!(
            uv[0] <= inner[0] && uv[1] <= inner[1] && uv[2] >= inner[2] && uv[3] >= inner[3],
            "returned tile {uv:?} must cover requested inner region {inner:?}"
        );
        assert_eq!(*lock(&hit_ids), vec![3], "covered sub-region must adopt the kept tile (idle_tile_hit)");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }

    // Part B: newer Full region is NOT covered by the kept tile -> kept tile is released, newest request answered.
    {
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_g, tr_g, vg, we) = (bg_done.clone(), tile_ready.clone(), verify_gate.clone(), wait_enter.clone());
        let (fg_d, ck, hits) = (fg_decodes.clone(), checks.clone(), hit_ids.clone());
        let (mut worker, rx) = make_gpu_worker(
            shared,
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    ck.fetch_add(1, Ordering::SeqCst);
                    vg.enter_and_wait();
                    d.verify_while(p, s, cancelled)
                })),
                load_full: Some(Arc::new(move |p, s, tok, res| {
                    fg_d.fetch_add(1, Ordering::SeqCst);
                    load(p, None, s, tok, res, None)
                })),
                on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        let left = [0.10, 0.10, 0.50, 0.50];
        let right = [0.45, 0.45, 0.85, 0.85];
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);

        arm_and_wait_ready(&mut worker, 1, left, &tile_ready, 1);
        let gpu = gpu_of(&worker);
        assert!(gpu.pool_counters().idle_tile_live_buffers > 0);

        worker.set_tile_roi(Some(left));
        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        let expected_waits = wait_enter.entered() + 1;
        worker.set_tile_roi(Some(right));
        worker.preview(job(3, 1, &path, Resolution::Full, settings));
        wait_enter.wait_entered(expected_waits);
        // While Full(3) is waiting on the check, the tile from Full(2) must still be kept.
        assert!(
            gpu.pool_counters().idle_tile_live_buffers > 0,
            "tile from yielded Full(2) must be kept until Full(3) checks coverage"
        );
        verify_gate.open();

        let sharp = recv_frame_id(&mut worker, &rx, 3);
        let uv = sharp.tile_uv.expect("expected GPU tile");
        assert!(
            uv[0] <= right[0] && uv[1] <= right[1] && uv[2] >= right[2] && uv[3] >= right[3],
            "returned tile {uv:?} must cover requested right region {right:?}"
        );
        assert!(lock(&hit_ids).is_empty(), "uncovered region must not adopt the kept tile");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        let c = gpu.pool_counters();
        assert_eq!(c.idle_tile_live_buffers, 0, "uncovered kept tile must be released ({c:?})");
        assert_eq!(c.idle_tile_live_bytes, 0, "uncovered kept tile bytes must return to 0 ({c:?})");
        wait_idle(&worker);
    }
}

/// Kept-tile Test 3: Switching to another photo, changing the load key, changing the library,
/// `replace_document`, and shutting down while a tile is kept:
/// the tile is released, nothing from the first photo is shown, and pool counters show memory is returned.
#[test]
fn t14_kept_tile_released_on_photo_switch_load_key_change_library_change_and_shutdown() {
    let Some(shared) =
        shared_wgpu_for_test("t14_kept_tile_released_on_photo_switch_load_key_change_library_change_and_shutdown")
    else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let path_a = write_large_dng(tmp.path(), "a.dng", 3);
    let path_b = write_large_dng(tmp.path(), "b.dng", 9);
    let settings = tile_settings();
    let roi = [0.25, 0.25, 0.75, 0.75];

    #[derive(Clone, Copy, Debug)]
    enum Trigger {
        PhotoSwitch,
        LoadKeyChange,
        LibraryChange,
        ReplaceDocument,
        Shutdown,
    }

    for trigger in [
        Trigger::PhotoSwitch,
        Trigger::LoadKeyChange,
        Trigger::LibraryChange,
        Trigger::ReplaceDocument,
        Trigger::Shutdown,
    ] {
        let published_a = Arc::new(AtomicUsize::new(0));
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let verify_finished = Gate::open_already();
        let wait_enter = Gate::open_already();
        let preview_exit = Gate::open_already();

        let (bg_g, tr_g, vg, vf, we, pe) = (
            bg_done.clone(),
            tile_ready.clone(),
            verify_gate.clone(),
            verify_finished.clone(),
            wait_enter.clone(),
            preview_exit.clone(),
        );
        let (pa, path_a_check, hits) = (published_a.clone(), path_a.clone(), hit_ids.clone());
        let (mut worker, rx) = make_gpu_worker(
            shared.clone(),
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    vg.enter_and_wait();
                    let res = d.verify_while(p, s, cancelled);
                    vf.enter_and_wait();
                    res
                })),
                on_publish: Some(Arc::new(move |p| {
                    if p == path_a_check {
                        pa.fetch_add(1, Ordering::SeqCst);
                    }
                })),
                on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                on_preview_exit: Some(Arc::new(move || pe.enter_and_wait())),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        // Prepare a tile on photo A, press Z, then answer Fit during the check so the tile is KEPT.
        worker.preview(job(1, 1, &path_a, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);
        arm_and_wait_ready(&mut worker, 1, roi, &tile_ready, 1);
        let gpu = gpu_of(&worker);

        worker.set_tile_roi(Some(roi));
        worker.preview(job(2, 1, &path_a, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        worker.set_tile_roi(None);
        worker.preview(job(3, 1, &path_a, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 3);
        wait_idle(&worker);

        let kept = gpu.pool_counters();
        assert!(
            kept.idle_tile_live_buffers > 0 && kept.idle_tile_live_bytes > 0,
            "{trigger:?}: tile must be kept while at Fit for the same original ({kept:?})"
        );

        match trigger {
            Trigger::PhotoSwitch => {
                worker.preview(job(4, 2, &path_b, Resolution::Fit, settings.clone()));
                let frame_b = recv_frame_id(&mut worker, &rx, 4);
                assert_eq!(frame_b.photo, 2);
                let after = gpu.pool_counters();
                assert_eq!(after.idle_tile_live_buffers, 0, "PhotoSwitch must release kept tile ({after:?})");
                assert_eq!(after.idle_tile_live_bytes, 0, "PhotoSwitch must return kept tile bytes ({after:?})");
                verify_gate.open();
                verify_finished.wait_entered(1);
                assert_eq!(published_a.load(Ordering::SeqCst), 0, "photo A must not be published");
                assert!(worker.poll().is_empty(), "nothing from photo A may be shown");
                wait_idle(&worker);
            }
            Trigger::LoadKeyChange => {
                let mut prophoto = settings.clone();
                prophoto.set("working_space", "ProPhoto");
                worker.preview(job(4, 1, &path_a, Resolution::Fit, prophoto.clone()));
                recv_frame_id(&mut worker, &rx, 4);
                let after = gpu.pool_counters();
                assert_eq!(after.idle_tile_live_buffers, 0, "LoadKeyChange must release kept tile ({after:?})");
                assert_eq!(after.idle_tile_live_bytes, 0, "LoadKeyChange must return kept tile bytes ({after:?})");
                verify_gate.open();
                verify_finished.wait_entered(1);
                assert_eq!(published_a.load(Ordering::SeqCst), 0, "old load key must not be published");
                assert!(lock(&hit_ids).is_empty());
                assert!(worker.poll().is_empty());
                wait_idle(&worker);
            }
            Trigger::LibraryChange => {
                worker.set_library(Some(tmp.path().join("lib2")));
                preview_exit.wait_entered(1);
                let after = gpu.pool_counters();
                assert_eq!(after.idle_tile_live_buffers, 0, "LibraryChange must release kept tile ({after:?})");
                assert_eq!(after.idle_tile_live_bytes, 0, "LibraryChange must return kept tile bytes ({after:?})");
                verify_gate.open();
                verify_finished.wait_entered(1);
                assert_eq!(published_a.load(Ordering::SeqCst), 0);
                assert!(worker.poll().is_empty());
            }
            Trigger::ReplaceDocument => {
                worker.replace_document(None);
                preview_exit.wait_entered(1);
                let after = gpu.pool_counters();
                assert_eq!(after.idle_tile_live_buffers, 0, "ReplaceDocument must release kept tile ({after:?})");
                assert_eq!(after.idle_tile_live_bytes, 0, "ReplaceDocument must return kept tile bytes ({after:?})");
                verify_gate.open();
                verify_finished.wait_entered(1);
                assert_eq!(published_a.load(Ordering::SeqCst), 0);
                assert!(worker.poll().is_empty());
            }
            Trigger::Shutdown => {
                drop(worker);
                preview_exit.wait_entered(1);
                let after = gpu.pool_counters();
                assert_eq!(after.idle_tile_live_buffers, 0, "Shutdown must release kept tile ({after:?})");
                assert_eq!(after.idle_tile_live_bytes, 0, "Shutdown must return kept tile bytes ({after:?})");
                verify_gate.open();
                verify_finished.wait_entered(1);
                assert_eq!(published_a.load(Ordering::SeqCst), 0);
            }
        }
    }
}

/// Extra test covering slider-edit reuse, `newer_full_waiting` kept-tile survival,
/// and a newer idle-tile plan preparing cleanly while a tile is kept and replacing it (at most one tile).
#[test]
fn t15_kept_tile_reused_after_slider_edit_and_replaced_by_newer_idle_tile_plan() {
    let Some(shared) =
        shared_wgpu_for_test("t15_kept_tile_reused_after_slider_edit_and_replaced_by_newer_idle_tile_plan")
    else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = write_large_dng(tmp.path(), "a.dng", 5);
    let settings = tile_settings();
    let roi = [0.25, 0.25, 0.75, 0.75];

    // Part A: Z -> Fit with exposure edit (slider drag) -> Full with new exposure adopts kept tile.
    {
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_g, tr_g, vg, we) = (bg_done.clone(), tile_ready.clone(), verify_gate.clone(), wait_enter.clone());
        let (fg_d, ck, hits) = (fg_decodes.clone(), checks.clone(), hit_ids.clone());
        let (mut worker, rx) = make_gpu_worker(
            shared.clone(),
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    ck.fetch_add(1, Ordering::SeqCst);
                    vg.enter_and_wait();
                    d.verify_while(p, s, cancelled)
                })),
                load_full: Some(Arc::new(move |p, s, tok, res| {
                    fg_d.fetch_add(1, Ordering::SeqCst);
                    load(p, None, s, tok, res, None)
                })),
                on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);
        arm_and_wait_ready(&mut worker, 1, roi, &tile_ready, 1);

        worker.set_tile_roi(Some(roi));
        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);

        let mut edited = settings.clone();
        edited.set("exposure", 1.25);
        worker.set_tile_roi(None);
        worker.preview(job(3, 1, &path, Resolution::Fit, edited.clone()));
        recv_frame_id(&mut worker, &rx, 3);

        // Allow verification to complete while at Fit (like a drag lasting > check duration).
        verify_gate.open();
        worker.set_tile_roi(Some(roi));
        worker.preview(job(4, 1, &path, Resolution::Full, edited.clone()));
        let sharp = recv_frame_id(&mut worker, &rx, 4);
        assert_eq!(sharp.resolution, Resolution::Full);
        assert!(sharp.gpu.is_some() && sharp.tile_uv.is_some());
        assert_eq!(*lock(&hit_ids), vec![4], "final Full after slider edit must adopt the kept tile");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }

    // Part B: A kept tile does not stop a new idle-tile plan from preparing and replacing it,
    // keeping at most one tile's GPU buffers live.
    {
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let verify_gate = Gate::closed();
        let _vg = OpenOnDrop(verify_gate.clone());
        let wait_enter = Gate::open_already();

        let (bg_g, tr_g, vg, we) = (bg_done.clone(), tile_ready.clone(), verify_gate.clone(), wait_enter.clone());
        let hits = hit_ids.clone();
        let (mut worker, rx) = make_gpu_worker(
            shared.clone(),
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    vg.enter_and_wait();
                    d.verify_while(p, s, cancelled)
                })),
                on_wait_enter: Some(Arc::new(move || we.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        let roi1 = [0.15, 0.15, 0.55, 0.55];
        let roi2 = [0.40, 0.40, 0.80, 0.80];
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);
        arm_and_wait_ready(&mut worker, 1, roi1, &tile_ready, 1);
        let gpu = gpu_of(&worker);
        let one_tile = gpu.pool_counters();
        assert!(one_tile.idle_tile_live_buffers > 0);

        // Z1 -> Fit(3): tile 1 is kept.
        worker.set_tile_roi(Some(roi1));
        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        verify_gate.wait_entered(1);
        wait_enter.wait_entered(1);
        worker.set_tile_roi(None);
        worker.preview(job(3, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 3);
        wait_idle(&worker);
        assert_eq!(gpu.pool_counters().idle_tile_live_buffers, one_tile.idle_tile_live_buffers);

        // Arm a fresh idle-tile plan for roi2 while roi1 is kept: it must prepare and replace roi1.
        arm_and_wait_ready(&mut worker, 3, roi2, &tile_ready, 2);
        let after_replace = gpu.pool_counters();
        assert_eq!(
            after_replace.idle_tile_live_buffers, one_tile.idle_tile_live_buffers,
            "at most one idle/kept tile may remain live after replacement ({after_replace:?})"
        );
        assert!(
            after_replace.idle_tile_releases >= one_tile.idle_tile_live_buffers,
            "replaced kept tile's buffers must have been released ({after_replace:?})"
        );

        // Next Z for roi2 adopts the newly prepared tile (`idle_tile_hit`).
        let expected_waits = wait_enter.entered() + 1;
        worker.set_tile_roi(Some(roi2));
        worker.preview(job(4, 1, &path, Resolution::Full, settings.clone()));
        wait_enter.wait_entered(expected_waits);
        verify_gate.open();
        let sharp = recv_frame_id(&mut worker, &rx, 4);
        let uv = sharp.tile_uv.expect("expected GPU tile");
        assert!(uv[0] <= roi2[0] && uv[1] <= roi2[1] && uv[2] >= roi2[2] && uv[3] >= roi2[3]);
        assert_eq!(*lock(&hit_ids), vec![4], "newer prepared tile must be adopted");
        wait_idle(&worker);
    }

    // Part C: `newer_full_waiting` path — a newer covered Full arrives right after verification
    // finishes (before publish), so Full(2) caches the source and yields; Full(3) gets `source_hit`
    // and still adopts the kept tile (`idle_tile_hit`).
    {
        let fg_decodes = Arc::new(AtomicUsize::new(0));
        let checks = Arc::new(AtomicUsize::new(0));
        let hit_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let bg_done = Gate::open_already();
        let tile_ready = Gate::open_already();
        let accept_entered = Gate::closed();
        let _ae = OpenOnDrop(accept_entered.clone());

        let (bg_g, tr_g, ae) = (bg_done.clone(), tile_ready.clone(), accept_entered.clone());
        let (fg_d, ck, hits) = (fg_decodes.clone(), checks.clone(), hit_ids.clone());
        let (mut worker, rx) = make_gpu_worker(
            shared,
            TestOps {
                bg_decode: Some(Arc::new(move |p, s| {
                    let out = PreparedFull::load(p, s).ok();
                    bg_g.enter_and_wait();
                    out
                })),
                verify: Some(Arc::new(move |d, p, s, cancelled| {
                    ck.fetch_add(1, Ordering::SeqCst);
                    d.verify_while(p, s, cancelled)
                })),
                load_full: Some(Arc::new(move |p, s, tok, res| {
                    fg_d.fetch_add(1, Ordering::SeqCst);
                    load(p, None, s, tok, res, None)
                })),
                on_verify_accept: Some(Arc::new(move |_| ae.enter_and_wait())),
                on_idle_tile_ready: Some(Arc::new(move |_| tr_g.enter_and_wait())),
                on_idle_tile_hit: Some(Arc::new(move |id| lock(&hits).push(id))),
                zoom_delay: Duration::ZERO,
                tile_delay: Duration::ZERO,
                decode_busy: Some(Arc::new(AtomicBool::new(false))),
                verify_gate: Some(Arc::new(VerifierGate::new())),
                ..Default::default()
            },
        );

        let outer = [0.20, 0.20, 0.80, 0.80];
        let inner = [0.30, 0.30, 0.70, 0.70];
        worker.preview(job(1, 1, &path, Resolution::Fit, settings.clone()));
        recv_frame_id(&mut worker, &rx, 1);
        bg_done.wait_entered(1);
        wait_idle(&worker);
        arm_and_wait_ready(&mut worker, 1, outer, &tile_ready, 1);

        // Full(2) finishes verification and pauses inside `on_verify_accept` right before checking `newer_full_waiting`.
        worker.set_tile_roi(Some(outer));
        worker.preview(job(2, 1, &path, Resolution::Full, settings.clone()));
        accept_entered.wait_entered(1);

        // Queue a newer covered Full(3) while Full(2) is about to check `newer_full_waiting`.
        worker.set_tile_roi(Some(inner));
        worker.preview(job(3, 1, &path, Resolution::Full, settings));
        accept_entered.open();

        let sharp = recv_frame_id(&mut worker, &rx, 3);
        let uv = sharp.tile_uv.expect("expected GPU tile");
        assert!(uv[0] <= inner[0] && uv[1] <= inner[1] && uv[2] >= inner[2] && uv[3] >= inner[3]);
        assert_eq!(*lock(&hit_ids), vec![3], "newer_full_waiting must preserve kept tile for Full(3)");
        assert_eq!(fg_decodes.load(Ordering::SeqCst), 0);
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        wait_idle(&worker);
    }
}
