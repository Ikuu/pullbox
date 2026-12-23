#[test]
fn measure_pullbox() -> Result<()> {
    use std::{fs, time::Instant};

    fn measure(name: &str, runs: usize, mut action: impl FnMut() -> Result<()>) -> Result<()> {
        let mut times = Vec::new();
        for _ in 0..runs {
            let start = Instant::now();
            action()?;
            times.push(start.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{name}: median {:.3} ms, max {:.3} ms",
            times[runs / 2],
            times[runs - 1]
        );
        Ok(())
    }

    let dir = tempfile::tempdir()?;
    let root = dir.path().join("books");
    fs::create_dir(&root)?;
    let pages = tempfile::tempdir()?;
    crate::util::write_test_page(&pages.path().join("001.jpg"), 300, 400);
    let sample = root.join("0.cbz");
    archive::pack_directory(pages.path(), &mut fs::File::create(&sample)?)?;
    for i in 1..500 {
        fs::copy(&sample, root.join(format!("{i}.cbz")))?;
    }
    let ctx = egui::Context::default();
    let mut app = PullboxApp::new(dir.path().join("test.db"), &ctx)?;
    app.db.add_root(&root, LibraryKind::Comic)?;
    app.reload()?;
    for (name, runs) in [("Initial scan 500", 1), ("Unchanged scan 500", 7)] {
        measure(name, runs, || {
            app.start_scan(&ctx);
            while app.scan.is_some() {
                app.poll_scan();
                std::thread::yield_now();
            }
            assert_eq!(app.comics.len(), 500);
            Ok(())
        })?;
    }
    measure("Metadata batch 20", 5, || {
        app.save_info(
            &ctx,
            (0..20)
                .map(|i| {
                    (
                        root.join(format!("{i}.cbz")),
                        vec![("Title", "Example".into())],
                    )
                })
                .collect(),
        );
        while app.job.is_some() {
            app.poll_job(&ctx);
            std::thread::yield_now();
        }
        assert_eq!(
            app.comics
                .iter()
                .filter(|c| c.meta.title == "Example")
                .count(),
            20
        );
        Ok(())
    })?;
    measure("100 settings requests", 7, || {
        for _ in 0..100 {
            app.settings_writer.submit(&app.settings);
        }
        Ok(())
    })?;
    use crate::thumbnails::generate::{ThumbKey, load_or_generate};
    let key = ThumbKey::for_comic(&ComicRecord::load(&sample)?);
    let cache = tempfile::tempdir()?;
    load_or_generate(&key, cache.path())?;
    measure("Thumbnail, cached", 11, || {
        load_or_generate(&key, cache.path())?;
        Ok(())
    })?;
    measure("Thumbnail, uncached", 11, || {
        load_or_generate(&key, tempfile::tempdir()?.path())?;
        Ok(())
    })?;

    fn discard_fixture(path: &Path) -> Result<()> {
        Ok(fs::remove_file(path)?)
    }
    for i in 2..=8 {
        crate::util::write_test_page(&pages.path().join(format!("{i:03}.jpg")), 600, 900);
    }
    let fixture = dir.path().join("fixture.cbz");
    archive::pack_directory(pages.path(), &mut fs::File::create(&fixture)?)?;
    let path = dir.path().join("copy.cbz");
    let order = archive::page_names(&fixture)?.into_iter().rev().collect();
    let rewrite = Rewrite {
        pages: Some(order),
        remove_junk: false,
    };
    measure("Rewrite 8 pages", 7, || {
        fs::copy(&fixture, &path)?;
        convert::rewrite_cbz_with(&path, &rewrite, discard_fixture, &|_, _| {})?;
        assert_eq!(archive::page_names(&path)?.len(), 8);
        Ok(())
    })?;
    let sampler = EncoderSampler::start();
    measure("AVIF 8 pages", 3, || {
        fs::copy(&fixture, &path)?;
        convert::compress_avif_with(&path, CompressOptions::default(), discard_fixture, &|_, _| {})?;
        assert_eq!(archive::page_names(&path)?.len(), 8);
        assert!(fs::metadata(&path)?.len() < fs::metadata(&fixture)?.len());
        Ok(())
    })?;
    println!(
        "AVIF bytes: {} to {}",
        fs::metadata(&fixture)?.len(),
        fs::metadata(&path)?.len()
    );
    drop(sampler);
    for n in [10000, 50000] {
        let records: Vec<_> = (0..n)
            .map(|i| {
                let mut c = ComicRecord::from_summary(
                    root.join(format!("Issue {}.cbz", (i * 7919) % n)),
                    500,
                    1,
                    1,
                    archive::Summary {
                        format: Format::Cbz,
                        page_count: 1,
                        recompressible_pages: 1,
                        comic_info: None,
                    },
                );
                c.meta.series = "Example Series".into();
                c.meta.writer = "Example Writer".into();
                c
            })
            .collect();
        app.db.apply_changes(&records, &[])?;
        app.reload()?;
        measure(&format!("Search {n}"), 11, || {
            for q in ["w", "wr", "wri", "writ", "write", "writer"] {
                assert_eq!(records.iter().filter(|c| c.matches(q)).count(), n);
            }
            Ok(())
        })?;
        measure(&format!("Sort {n}"), 7, || {
            let mut indices: Vec<_> = (0..n).collect();
            app.table.sort(&records, &mut indices);
            std::hint::black_box(indices);
            Ok(())
        })?;
        measure(&format!("Refresh after one edit {n}"), 7, || {
            let comic = ComicRecord::load(&sample)?;
            let changes = HashMap::from([(sample.clone(), comic)]);
            std::hint::black_box(&changes);
            app.apply_edits(changes)
        })?;
    }
    Ok(())
}

// Sample only the encoder children of our own test process on Linux.
// Summed RSS includes shared pages once per encoder.
struct EncoderSampler {
    stop: std::sync::mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<u64>>,
}

impl EncoderSampler {
    fn start() -> Self {
        let (stop, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut peak = 0;
            while rx
                .recv_timeout(std::time::Duration::from_millis(5))
                .is_err()
            {
                let mut total = 0;
                let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
                    break;
                };
                for task in tasks.flatten() {
                    let Ok(children) = std::fs::read_to_string(task.path().join("children")) else {
                        continue;
                    };
                    for pid in children.split_whitespace() {
                        let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status"))
                        else {
                            continue;
                        };
                        if status
                            .lines()
                            .next()
                            .is_some_and(|s| s.ends_with("avifenc"))
                        {
                            total += status
                                .lines()
                                .find_map(|s| {
                                    s.strip_prefix("VmRSS:")?
                                        .split_whitespace()
                                        .next()?
                                        .parse::<u64>()
                                        .ok()
                                })
                                .unwrap_or(0);
                        }
                    }
                }
                peak = peak.max(total);
            }
            peak
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for EncoderSampler {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        let peak = self.worker.take().unwrap().join().unwrap();
        if peak > 0 {
            println!("Sampled encoder RSS: {peak} KiB");
        }
    }
}
