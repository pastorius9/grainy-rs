//! Offline, windowless library benchmark. Run the release example with the ten-RAW sample folder
//! and optionally "photos", "photos-cold", "verify-auto", "import", "menu-import", "import-lanes" or "grid", followed by the number of runs (default 3).
//! The "packet-reads" mode compares nine warm reads of the same 40 validated packets per strategy.
//! Input files are only copied. All catalogues and settings
//! are disposable. The MCP calls use the application's host and job queue without an HTTP server.
#[path = "library_bench/packet_reads.rs"]
mod packet_reads;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use grainy_app::ai::host::{self, AppHost};
use grainy_app::document::{catalog::CatalogDocument, Query, ThumbCache};
use grainy_app::render::{Renderer, Reply, TestCard, ThumbnailJob};
use grainy_app::{AppContext, GrainyApp, Mode};
use grainy_catalog::Catalog;
use grainy_mcp::gui::GuiQueue;
use grainy_mcp::{service::Config, GrainyTools, McpService, Tools};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LIMIT: Duration = Duration::from_secs(900);

#[derive(Default)]
struct Results(BTreeMap<&'static str, Vec<f64>>);

impl Results {
    fn record(&mut self, name: &'static str, start: Instant) {
        let ms = start.elapsed().as_secs_f64() * 1000.;
        if !matches!(name, "grid-scroll-frame" | "query-pending-frame") {
            println!("sample {name} {ms:.3} ms");
        }
        self.0.entry(name).or_default().push(ms);
    }

    fn report(self) {
        for (name, mut times) in self.0 {
            times.sort_by(f64::total_cmp);
            println!(
                "median {name} {:.3} ms (p95 {:.3}, max {:.3}, n={})",
                (times[(times.len() - 1) / 2] + times[times.len() / 2]) * 0.5,
                times[(times.len() * 95).div_ceil(100) - 1],
                times.last().unwrap(),
                times.len()
            );
        }
    }
}

fn document(dir: &Path) -> CatalogDocument {
    let mut doc = CatalogDocument::open(dir).unwrap();
    doc.refresh_now().unwrap();
    doc
}

fn app(doc: CatalogDocument) -> GrainyApp {
    let mut app = GrainyApp::with_document(&Default::default(), Box::<TestCard>::default(), Box::new(doc));
    app.set_mode(Mode::Library);
    app
}

fn tick(cx: &mut AppContext) {
    for done in cx.jobs.poll() {
        done(cx);
    }
    host::pump(cx);
}

fn mcp(cx: &mut AppContext, name: &str, args: Value, dir: &Path) -> Value {
    let service = McpService::new(Config::new(dir.to_owned(), dir.join("private")));
    service.start();
    let queue = Arc::new(GuiQueue::new(Box::new(|| {})));
    let tools = GrainyTools::new(service.clone(), Some(queue.clone()));
    let deadline = Instant::now() + LIMIT;
    let reply = thread::scope(|scope| {
        let call = scope.spawn(move || tools.call(name, &args, true, deadline).unwrap());
        loop {
            queue.pump(&mut AppHost::new(cx).unwrap());
            tick(cx);
            if call.is_finished() && service.jobs().iter().all(|job| !job.running()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{name}: {:?}, {:?}",
                cx.jobs.status(),
                service.jobs().iter().map(|j| j.view()).collect::<Vec<_>>()
            );
            thread::sleep(Duration::from_millis(1));
        }
        call.join().unwrap()
    });
    assert_ne!(reply["isError"], true, "{reply}");
    for job in service.jobs() {
        let view = job.view();
        assert_eq!(view["state"], "done", "{view}");
        assert!(view["errors"].as_array().is_none_or(Vec::is_empty), "{view}");
    }
    reply
}

fn thumbnails(files: &[PathBuf], cache: Option<&Path>) -> String {
    let mut worker = grainy_app::worker::Worker::new();
    for (i, path) in files.iter().enumerate() {
        let photo = i as u64 + 1;
        worker.thumbnail(ThumbnailJob {
            photo,
            path: path.clone(),
            key: 1,
            settings: grainy_core::defaults(),
            cache: cache.map(|dir| ThumbCache {
                directory: dir.into(),
                id: photo as i64,
                writable: true,
                snapshot: None,
            }),
        });
    }
    let ctx = egui::Context::default();
    let mut textures = Vec::with_capacity(files.len());
    let mut digests = BTreeMap::new();
    let start = Instant::now();
    while digests.len() < files.len() {
        for result in worker.poll() {
            if let Reply::Thumbnail(t) = result {
                let p = t.result.unwrap();
                let image = egui::ColorImage::from_rgba_unmultiplied([p.width, p.height], &p.rgba);
                textures.push(ctx.load_texture(format!("thumb-{}", t.photo), image, egui::TextureOptions::LINEAR));
                digests.insert(t.photo, Sha256::digest(&p.rgba));
            }
        }
        assert!(start.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(1));
    }
    let mut digest = Sha256::new();
    for bytes in digests.into_values() {
        digest.update(bytes);
    }
    format!("{:x}", digest.finalize())
}

fn private_import_folder(source: &Path, dest: &Path) {
    for entry in fs::read_dir(source).unwrap() {
        let group = entry.unwrap();
        let target = dest.join(group.file_name());
        fs::create_dir_all(&target).unwrap();
        for file in fs::read_dir(group.path()).unwrap() {
            let file = file.unwrap();
            let path = target.join(file.file_name());
            if fs::hard_link(file.path(), &path).is_err() {
                fs::copy(file.path(), path).unwrap();
            }
        }
    }
}

fn menu_import(root: &Path, photo_dir: &Path, r: &mut Results) -> String {
    let dir = root.join("menu-library");
    let mut cx = app(document(&dir));
    let start = Instant::now();
    grainy_app::commands::file::import_paths(&mut cx, vec![photo_dir.to_owned()]);
    while !cx.jobs.jobs_idle() {
        tick(&mut cx);
        assert!(start.elapsed() < LIMIT, "{}", cx.status());
        thread::sleep(Duration::from_millis(1));
    }
    r.record("menu-import-40", start);
    let mut listed = document_after_refresh(&mut cx);
    listed.sort_by_key(|(id, _)| *id);
    assert_eq!(listed.len(), 40);
    let paths: Vec<_> = listed.into_iter().map(|(_, path)| path).collect();
    let hash = thumbnails(&paths, Some(&dir));
    r.record("menu-import-through-40-textures", start);
    println!("sha256 menu-import {hash}");
    hash
}

fn photo_run(root: &Path, inputs: &[PathBuf], photo_dir: &Path, r: &mut Results, mode: &str) {
    if mode == "photos-cold" {
        let seed = Catalog::new(root.join("auto-settings")).unwrap();
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for path in inputs {
            let (_, info, settings) = grainy_app::document::catalog::import::preview(path, &[]).unwrap();
            let id = seed.add(path.to_str().unwrap(), settings.as_ref(), Some(&info), false).unwrap();
            ids.push(id);
            rows.push(seed.photo(id).unwrap().unwrap());
        }
        run_autos(root, &rows, &ids, r, mode);
        return;
    }
    let menu_sources = root.join("menu-sources");
    private_import_folder(photo_dir, &menu_sources);
    let menu_hash = menu_import(root, &menu_sources, r);
    if mode == "packet-reads" {
        packet_reads::measure(&root.join("menu-library"), r);
        return;
    }
    if mode == "menu-import" {
        return;
    }
    let mcp_sources = root.join("mcp-sources");
    private_import_folder(photo_dir, &mcp_sources);
    let inputs: Vec<_> = inputs.iter().map(|p| mcp_sources.join(p.strip_prefix(photo_dir).unwrap())).collect();
    let inputs = inputs.as_slice();
    let photo_dir = mcp_sources.as_path();
    let dir = root.join("library");
    let mut cx = app(document(&dir));
    let start = Instant::now();
    mcp(&mut cx, "import_folder", json!({"path":photo_dir,"recursive":true}), &dir);
    r.record("mcp-import-40", start);
    let mut doc = document_after_refresh(&mut cx);
    doc.sort_by_key(|(id, _)| *id);
    assert_eq!(doc.len(), 40);
    let paths: Vec<_> = doc.into_iter().map(|(_, p)| p).collect();
    let thumb_start = Instant::now();
    let hash = thumbnails(&paths, Some(&dir));
    r.record("cached-40-textures", thumb_start);
    r.record("import-through-40-textures", start);
    println!("sha256 import {hash}");
    assert_eq!(hash, menu_hash, "MCP and menu default thumbnails differ");
    let start = Instant::now();
    let embedded = thumbnails(inputs, None);
    r.record("embedded-eligible-10", start);
    println!("sha256 embedded {embedded}");
    if mode == "import" {
        return;
    }

    if mode == "verify-auto" {
        let developed = thumbnails(inputs, Some(&dir));
        println!(
            "ten imported-default texture hash {developed}; ten neutral/embedded-eligible texture hash {embedded}"
        );
    }
    let db = Catalog::open_live_reader(&dir).unwrap();
    let ids: Vec<i64> = (1..=10).collect();
    let rows: Vec<_> = ids.iter().map(|&id| db.photo(id).unwrap().unwrap()).collect();
    assert_eq!(
        rows.iter().map(|row| row["name"].as_str().unwrap()).collect::<std::collections::BTreeSet<_>>().len(),
        10
    );
    assert!(rows.iter().all(|row| row["settings"]["sharpen"].as_f64().unwrap() > 0.
        && row["settings"]["noise_color"].as_f64().unwrap() > 0.));
    for (tool, args, metric) in [
        ("get_preview", json!({"ids":[1],"size":1024}), "mcp-preview-1024"),
        ("contact_sheet", json!({"ids":ids,"cell":160}), "mcp-sheet-10"),
    ] {
        let start = Instant::now();
        let reply = mcp(&mut cx, tool, args, &dir);
        r.record(metric, start);
        let blocks = reply["content"].as_array().unwrap();
        let summary: Value = serde_json::from_str(blocks.iter().find_map(|b| b["text"].as_str()).unwrap()).unwrap();
        assert!(summary.get("errors").is_none() && summary.get("not_ready").is_none(), "{summary}");
        let image = blocks.iter().find(|v| v["type"] == "image").unwrap();
        println!("sha256 {metric} {:x}", Sha256::digest(image["data"].as_str().unwrap()));
    }
    run_autos(root, &rows, &ids, r, mode);
}

fn run_autos(root: &Path, rows: &[Value], ids: &[i64], r: &mut Results, mode: &str) {
    let sources: Vec<PathBuf> = rows.iter().map(|row| row["path"].as_str().unwrap().into()).collect();
    if mode == "verify-auto" {
        for (row, path) in rows.iter().zip(&sources) {
            let settings = grainy_core::Settings(row["settings"].as_object().unwrap().clone());
            let expected = grainy_engine::files::load_photo(path, Some(720), &settings).unwrap().photo;
            let actual = grainy_engine::files::library::auto_source(path, &settings).unwrap();
            assert_eq!(actual.pixels().dim(), expected.pixels().dim());
            assert!(actual.pixels().iter().zip(expected.pixels()).all(|(a, b)| a.to_bits() == b.to_bits()));
            use grainy_engine::files::Photo;
            match (actual, expected) {
                (Photo::Camera(a), Photo::Camera(b)) => {
                    assert_eq!(
                        serde_json::to_value(a.raw_info()).unwrap(),
                        serde_json::to_value(b.raw_info()).unwrap()
                    );
                }
                (Photo::Linear(_), Photo::Linear(_)) => (),
                _ => panic!("analysis source kind differs"),
            }
        }
        println!("verified 10 original 720px RAW sources, including calibration and every float bit");
    }
    for (tool, metric) in
        [("auto_tone", "mcp-tone-10"), ("workflow.auto_color", "app-color-10"), ("workflow.auto_tone", "app-tone-10")]
    {
        // A new catalogue per action keeps all ten RAWs at their genuine import settings.
        let mut sources = sources.clone();
        if mode == "photos-cold" {
            // Each timed command receives originals that no cached action has opened.
            let cold = root.join(format!("cold-{metric}"));
            fs::create_dir(&cold).unwrap();
            for path in &mut sources {
                let copy = cold.join(path.file_name().unwrap());
                fs::copy(&*path, &copy).unwrap();
                *path = copy;
            }
        }
        let target = root.join(metric);
        let cat = Catalog::new(&target).unwrap();
        for (row, path) in rows.iter().zip(&sources) {
            let settings = grainy_core::Settings(row["settings"].as_object().unwrap().clone());
            let mut info = row["info"].clone();
            if mode == "photos-cold" {
                info["file_fingerprint"] = grainy_catalog::preview::signature(path).unwrap();
            }
            cat.add(path.to_str().unwrap(), Some(&settings), Some(&info), false).unwrap();
        }
        let mut action = app(document(&target));
        action.document_mut().select_all();
        let start = Instant::now();
        if tool == "auto_tone" {
            mcp(&mut action, tool, json!({"ids":ids}), &target);
        } else {
            assert!(action.run(tool));
            while !action.jobs.jobs_idle() {
                tick(&mut action);
                assert!(start.elapsed() < LIMIT);
                thread::sleep(Duration::from_millis(1));
            }
            assert!(!action.status().is_empty());
        }
        r.record(metric, start);
        let mut digest = Sha256::new();
        let mut changed = 0;
        for (index, &id) in ids.iter().enumerate() {
            let s = cat.photo(id).unwrap().unwrap()["settings"].clone();
            changed += usize::from(s != rows[index]["settings"]);
            digest.update(serde_json::to_vec(&s).unwrap());
        }
        assert!(changed > 0, "{tool} produced no changes");
        println!("sha256 {metric} {:x}", digest.finalize());
    }
}

/// Profile the canonical fresh-RAW preview step independently of SQLite and JPEG publication.
fn import_lanes(folder: &Path, rounds: usize, r: &mut Results) {
    use grainy_app::document::catalog::import;
    use rayon::prelude::*;
    let (paths, _) = import::scan(&[folder.to_owned()], &Default::default());
    assert_eq!(paths.len(), 40);
    let mut expected = None;
    let lanes = [("preview-lanes-2", 2), ("preview-lanes-4", 4), ("preview-lanes-6", 6), ("preview-lanes-8", 8)];
    for round in 0..rounds {
        for offset in 0..lanes.len() {
            let (metric, count) = lanes[(round + offset) % lanes.len()];
            let start = Instant::now();
            let mut images = Vec::with_capacity(paths.len());
            for batch in paths.chunks(count) {
                images.extend(batch.par_iter().map(|p| import::preview(p, &[]).unwrap().0).collect::<Vec<_>>());
            }
            r.record(metric, start);
            let mut digest = Sha256::new();
            for image in images {
                digest.update(image.as_slice().unwrap());
            }
            let hash = format!("{:x}", digest.finalize());
            assert_eq!(expected.get_or_insert_with(|| hash.clone()), &hash);
            println!("sha256 import-sources {hash}");
        }
    }
}

fn document_after_refresh(app: &mut GrainyApp) -> Vec<(u64, PathBuf)> {
    if let Some(job) = app.document_mut().listing_job() {
        let listing = job().unwrap();
        app.document_mut().apply_listing(listing);
    }
    app.document().photos().iter().map(|p| (p.id, p.path.clone())).collect()
}

fn grid_fixture(dir: &Path, files: &[PathBuf]) {
    let db = Catalog::new(dir).unwrap();
    for p in files {
        let (_, info, settings) = grainy_app::document::catalog::import::preview(p, &[]).unwrap();
        db.add(p.to_str().unwrap(), settings.as_ref(), Some(&info), false).unwrap();
    }
    db.register_folder(files[0].parent().unwrap().to_str().unwrap(), false).unwrap();
    let photos = dir.with_file_name("grid-photos");
    let seeds = dir.with_file_name("grid-seeds");
    fs::create_dir(&photos).unwrap();
    fs::create_dir(&seeds).unwrap();
    db.register_folder(photos.to_str().unwrap(), false).unwrap();
    // Every catalogue entry points to a readable file at a distinct path. Link only private
    // copies, splitting the seeds to stay below NTFS's 1024-hard-link limit.
    db.connection().execute_batch("BEGIN").unwrap();
    {
        let mut insert = db.connection().prepare("INSERT INTO photos(id,path,name,rating,flag,keywords,edits,metadata,imported)
            SELECT ?1,?2,?3,?1%6,?1%2,'sample',edits,json_set(metadata,'$.filename',?3,'$.file_fingerprint.path',?2),imported
            FROM photos WHERE id=?4").unwrap();
        for group in 0..100 {
            let folder = photos.join(format!("roll-{group:03}"));
            fs::create_dir(&folder).unwrap();
            for (camera, original) in files.iter().enumerate() {
                let template = seeds.join(format!("{}-{camera}", group / 10));
                if group % 10 == 0 {
                    fs::copy(original, &template).unwrap();
                }
                for shot in 0..50 {
                    let id = 1 + group * 500 + shot * 10 + camera;
                    if id <= 10 {
                        continue;
                    }
                    let name = format!("{id:05}-{}", original.file_name().unwrap().to_str().unwrap());
                    let path = folder.join(&name);
                    fs::hard_link(&template, &path).unwrap();
                    insert
                        .execute(rusqlite::params![id as i64, path.to_str().unwrap(), name, (camera + 1) as i64])
                        .unwrap();
                }
            }
        }
    }
    db.connection()
        .execute_batch(
            "INSERT INTO collections(id,name) VALUES(1,'Selection');
        INSERT INTO collection_members SELECT 1,id FROM photos WHERE id%31=0; COMMIT;",
        )
        .unwrap();
    db.close().unwrap();
}

fn frame(ctx: &egui::Context, app: &mut GrainyApp, events: Vec<egui::Event>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 1000.))),
        events,
        ..Default::default()
    };
    let output = ctx.run_ui(input, |ui| app.show(ui));
    std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
    let _ = std::hint::black_box(output.textures_delta);
}

// GetThreadTimes accounts for the calling thread only. Average over frames because Windows
// accounts CPU time in ticks; wall time is also reported, including scheduling and disk waits.
#[cfg(windows)]
#[allow(unsafe_code)]
fn thread_ms() -> f64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn GetThreadTimes(thread: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    }
    let (mut created, mut exited, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: the pseudo-handle belongs to this thread and all four FILETIME outputs are
    // writable 8-byte values, aligned at least as strictly as the Windows structure.
    assert_ne!(unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) }, 0);
    (kernel + user) as f64 / 10_000.
}

fn grid_run(root: &Path, files: &[PathBuf], r: &mut Results, rounds: usize) {
    let template = root.join("large");
    grid_fixture(&template, files);
    for iteration in 0..rounds {
        let dir = root.join(format!("large-{iteration}"));
        fs::create_dir(&dir).unwrap();
        fs::copy(template.join("catalog.sqlite"), dir.join("catalog.sqlite")).unwrap();
        let first = Instant::now();
        let initial = document(&dir);
        assert_eq!(
            initial
                .catalog()
                .connection()
                .query_row("SELECT count(*) FROM photos", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            50_000
        );
        r.record("first-list-and-browser-index", first);
        let mut sync = grainy_library::folder_sync::FolderSync::new(initial.catalog(), || 0.0).unwrap();
        let start = Instant::now();
        let scan = sync.scan(initial.catalog(), &Default::default()).unwrap().unwrap();
        r.record("folder-watch-scan-prepare", start);
        drop(scan);
        let start = Instant::now();
        sync.shutdown(initial.catalog()).unwrap();
        r.record("folder-watch-shutdown", start);
        let mut watch = app(initial);
        let start = Instant::now();
        assert!(grainy_app::folder_watch::scan_now(&mut watch));
        r.record("folder-watch-window-prepare", start);
        let wait = Instant::now();
        while !watch.jobs.jobs_idle() {
            tick(&mut watch);
            assert!(wait.elapsed() < LIMIT);
            thread::sleep(Duration::from_millis(2));
        }
        drop(watch);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--startup-child", &iteration.to_string()])
            .arg(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let [before, through]: [f64; 2] = serde_json::from_slice(&output.stdout).unwrap();
        r.0.entry("startup-before-first-frame").or_default().push(before);
        r.0.entry("startup-through-first-frame").or_default().push(through);

        let ctx = egui::Context::default();
        let mut app = GrainyApp::with_document(
            &ctx,
            Box::new(grainy_app::worker::Worker::new()),
            Box::new(document(&root.join("empty"))),
        );
        let start = Instant::now();
        grainy_app::commands::file::open_library(&mut app, &dir);
        loop {
            frame(&ctx, &mut app, Vec::new());
            if app.document().len() == 50_000 && !app.document().listing_pending() {
                break;
            }
            assert!(start.elapsed() < LIMIT, "{}", app.status());
            thread::sleep(Duration::from_millis(4));
        }
        r.record("switch-through-listed-frame", start);
        #[cfg(windows)]
        let (mut pending, mut n, mut delivery_cpu) = (0., 0usize, 0.);
        for (metric, q) in [
            ("list-50k", Query::default()),
            ("search-5k", Query { search: "Nikon_Z".into(), ..Default::default() }),
            ("filter-picked", Query { mode: "picked".into(), ..Default::default() }),
            ("collection", Query { collection: Some(1), ..Default::default() }),
        ] {
            let start = Instant::now();
            app.document_mut().set_query(q).unwrap();
            app.document_mut().request_refresh(false);
            // This is the complete list request. The application runs the SQLite work on a
            // background thread; time the foreground frames and result delivery separately.
            loop {
                #[cfg(windows)]
                let cpu = thread_ms();
                let start_frame = Instant::now();
                frame(&ctx, &mut app, Vec::new());
                if !app.document().listing_pending() {
                    #[cfg(windows)]
                    {
                        let cost = thread_ms() - cpu;
                        delivery_cpu += cost;
                        r.0.entry("query-delivery-single-cpu").or_default().push(cost);
                    }
                    r.record("query-delivery-frame", start_frame);
                    break;
                }
                #[cfg(windows)]
                {
                    pending += thread_ms() - cpu;
                    n += 1;
                }
                r.record("query-pending-frame", start_frame);
                assert!(start.elapsed() < LIMIT, "{}", app.status());
                thread::sleep(Duration::from_millis(4));
            }
            assert!(!app.document().is_empty());
            r.record(metric, start);
        }
        app.document_mut().set_query(Query::default()).unwrap();
        document_after_refresh(&mut app);
        assert_eq!(app.document().len(), 50000);
        for _ in 0..3 {
            frame(&ctx, &mut app, Vec::new());
        }
        #[cfg(windows)]
        let cpu = thread_ms();
        for _ in 0..31 {
            let events = vec![
                egui::Event::PointerMoved(egui::pos2(800., 450.)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0., -198.),
                    source: egui::MouseWheelSource::Wheel,
                    phase: egui::TouchPhase::Move,
                    modifiers: Default::default(),
                },
            ];
            let start = Instant::now();
            frame(&ctx, &mut app, events);
            r.record("grid-scroll-frame", start);
        }
        #[cfg(windows)]
        {
            r.0.entry("grid-scroll-thread-cpu").or_default().push((thread_ms() - cpu) / 31.);
            r.0.entry("query-delivery-thread-cpu").or_default().push(delivery_cpu / 4.);
            if n > 0 {
                r.0.entry("query-pending-thread-cpu").or_default().push(pending / n as f64);
            }
        }
        let start = Instant::now();
        grainy_app::commands::file::open_library(&mut app, &root.join("empty"));
        loop {
            frame(&ctx, &mut app, Vec::new());
            if app.document().is_empty()
                && !app.document().listing_pending()
                && app.document().library_folder().is_some_and(|p| p.ends_with("empty"))
            {
                break;
            }
            assert!(start.elapsed() < LIMIT, "{}", app.status());
            thread::sleep(Duration::from_millis(4));
        }
        r.record("switch-from-50k-to-empty", start);
    }
}

fn startup_child() {
    let round: usize = std::env::args().nth(2).unwrap().parse().unwrap();
    let root = PathBuf::from(std::env::args_os().nth(3).unwrap()).canonicalize().unwrap();
    assert_eq!(root.parent(), Some(std::env::temp_dir().canonicalize().unwrap().as_path()));
    let home = root.join("private");
    assert_eq!(std::env::var_os("GRAINY_RS_HOME").map(PathBuf::from).unwrap().canonicalize().unwrap(), home);
    let config: Value = serde_json::from_slice(&fs::read(home.join("settings.json")).unwrap()).unwrap();
    assert_eq!(config["mcp_enabled"], false);
    let dir = root.join(format!("large-{round}"));
    assert!(dir.join("catalog.sqlite").is_file());
    let start = Instant::now();
    let ctx = egui::Context::default();
    let args = grainy_app::paths::Arguments { library: Some(dir), offline: true, ..Default::default() };
    grainy_app::hdr::enable();
    grainy_app::session_state::lock_library(&args).unwrap();
    let _viewport = grainy_app::window_state::viewport(grainy_app::window_state::default_viewport(), &home);
    let mut app = GrainyApp::from_arguments(&ctx, args);
    let before = start.elapsed().as_secs_f64() * 1000.;
    frame(&ctx, &mut app, Vec::new());
    let through = start.elapsed().as_secs_f64() * 1000.;
    grainy_app::startup::shutdown(&mut app);
    println!("{}", json!([before, through]));
}

fn main() {
    if std::env::args_os().nth(1).is_some_and(|s| s == "--startup-child") {
        startup_child();
        return;
    }
    let input = PathBuf::from(std::env::args_os().nth(1).expect("ten-RAW sample folder"));
    let mode = std::env::args().nth(2).unwrap_or_else(|| "all".into());
    assert!(matches!(
        mode.as_str(),
        "all"
            | "photos"
            | "photos-cold"
            | "verify-auto"
            | "import"
            | "menu-import"
            | "import-lanes"
            | "packet-reads"
            | "grid"
    ));
    if mode == "verify-auto" {
        // The stage log records which compared inputs actually came from the import cache.
        std::env::set_var("GRAINY_TIMING", "1");
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let home = root.join("private");
    fs::create_dir(&home).unwrap();
    for key in ["LOCALAPPDATA", "APPDATA", "GRAINY_RS_HOME", "HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"]
    {
        std::env::set_var(key, &home);
    }
    std::env::set_var("GRAINY_OFFLINE", "1");
    fs::write(home.join("settings.json"), br#"{"mcp_enabled":false}"#).unwrap();
    let mut files: Vec<_> = fs::read_dir(input)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| grainy_app::commands::raw::is_raw_path(p))
        .collect();
    files.sort();
    assert_eq!(files.len(), 10);
    let photos = root.join("photos");
    let mut first = Vec::new();
    let sets = if matches!(mode.as_str(), "grid" | "photos-cold") { 1 } else { 4 };
    for set in 0..sets {
        let dir = photos.join(set.to_string());
        fs::create_dir_all(&dir).unwrap();
        for p in &files {
            let dst = dir.join(p.file_name().unwrap());
            fs::copy(p, &dst).unwrap();
            if set == 0 {
                first.push(dst);
            }
        }
    }
    let rounds = std::env::args().nth(3).map_or(3, |n| n.parse::<usize>().expect("round count"));
    assert!(rounds > 0);
    let mut results = Results::default();
    if mode == "import-lanes" {
        import_lanes(&photos, rounds, &mut results);
    } else if mode != "grid" {
        for n in 0..rounds {
            photo_run(&root.join(format!("round-{n}")), &first, &photos, &mut results, &mode);
        }
    }
    if mode == "all" || mode == "grid" {
        grid_run(root, &first, &mut results, rounds);
    }
    results.report();
}
