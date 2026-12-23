use super::*;
use std::fs;
use std::time::{Duration, Instant};

use crate::comicinfo::ComicInfo;

/// An app with an empty library, keeping everything it writes in `dir`
/// rather than the user's own folders.
fn app(dir: &Path) -> (PullboxApp, egui::Context) {
    let ctx = egui::Context::default();
    let app = PullboxApp::with_settings(dir.join("library.db"), Settings::default(), dir.join("thumbnails"), &ctx).unwrap();
    (app, ctx)
}

/// Polls until `done`, as frames being drawn would.
fn wait(app: &mut PullboxApp, mut done: impl FnMut(&mut PullboxApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        assert!(Instant::now() < deadline, "still waiting");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn write_comic(path: &Path) {
    let pages = tempfile::tempdir().unwrap();
    fs::write(pages.path().join("001.jpg"), "page").unwrap();
    archive::pack_directory(pages.path(), &mut fs::File::create(path).unwrap()).unwrap();
}

fn scan(app: &mut PullboxApp, ctx: &egui::Context, automatic: bool) {
    app.begin_scan(ctx, None, automatic);
    wait(app, |app| {
        app.poll_scan();
        app.scan.is_none()
    });
}

#[test]
fn automatic_scans_report_a_problem_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    let root = dir.path().join("comics");
    fs::create_dir(&root).unwrap();
    write_comic(&root.join("good.cbz"));
    fs::write(root.join("bad.cbz"), "not a zip").unwrap();
    app.db.add_root(&root, LibraryKind::Comic).unwrap();
    app.reload().unwrap();
    scan(&mut app, &ctx, false);
    assert_eq!(app.errors.as_ref().unwrap().count(), 1);

    // A job's problems since then stay on offer, whether or not the scan
    // found anything else.
    app.set_errors("A job", vec![(root.join("a.cbz"), "a".into()), (root.join("b.cbz"), "b".into())]);
    scan(&mut app, &ctx, true);
    write_comic(&root.join("another.cbz"));
    scan(&mut app, &ctx, true);
    assert_eq!(app.comics.len(), 2);
    assert_eq!(app.errors.as_ref().unwrap().count(), 2);

    // Something new is wrong.
    fs::write(root.join("worse.cbz"), "not a zip either").unwrap();
    scan(&mut app, &ctx, true);
    assert!(app.errors.as_ref().unwrap().count() == 2 && app.scan_problems.len() == 2);
    assert!(app.scan_problems.iter().any(|(path, _)| path.ends_with("worse.cbz")));
    // Asking for a scan says what's wrong whatever's been reported.
    app.errors = None;
    scan(&mut app, &ctx, false);
    assert_eq!(app.errors.as_ref().unwrap().count(), 2);
}

#[test]
fn stopping_during_the_last_comic_stops_tidy_up() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    let comics = vec![dir.path().join("only.cbr")];
    let mut window = TidyWindow::new(comics.clone(), Needs { to_convert: 1, comics: 1, manga: 0, uncompressed: 1 });
    let mut run = TidyRun::new(comics.clone(), vec![Step::ConvertToCbz, Step::Compress]);
    run.next_step();
    window.run = Some(run);
    window.view = TidyView::Working;
    app.tidy = Some(window);

    let (started, starts) = std::sync::mpsc::channel();
    let (finish, finishes) = std::sync::mpsc::channel::<()>();
    app.start_job(&ctx, JobKind::ConvertToCbz, comics, move |path, _| {
        started.send(())?;
        finishes.recv()?;
        Ok(ComicRecord::from_summary(
            path.with_extension("cbz"),
            1,
            1,
            1,
            archive::Summary { format: Format::Cbz, page_count: 1, recompressible_pages: 1, comic_info: None },
        ))
    });
    // Stop is clicked while the only comic is being converted.
    starts.recv_timeout(Duration::from_secs(5)).unwrap();
    app.job.as_ref().unwrap().handle.cancel();
    finish.send(()).unwrap();
    wait(&mut app, |app| {
        app.poll_job(&ctx);
        app.job.is_none()
    });

    let run = app.tidy.as_ref().unwrap().run.as_ref().unwrap();
    assert!(run.is_stopped());
    let states: Vec<_> = run.states().into_iter().map(|(_, state)| state).collect();
    assert_eq!(states, [crate::tidy::StepState::Done("Converted 1 comic".into()), crate::tidy::StepState::NotDone]);
}

#[test]
fn edit_info_reads_details_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    let paths: Vec<PathBuf> = (1..=3).map(|n| dir.path().join(format!("{n}.cbz"))).collect();
    for path in &paths {
        write_comic(path);
    }
    app.open_editor(&ctx, paths.clone());
    assert!(app.modals.is_empty() && app.modal_open(), "nothing else can be started meanwhile");
    wait(&mut app, |app| {
        app.poll_reading(&ctx);
        app.reading.is_none()
    });
    let Some(Modal::Editor(editor)) = app.modals.last() else { panic!("the editor should be open") };
    assert_eq!(editor.targets(), paths);

    // One that can't be read stops them all from being edited.
    app.modals.clear();
    fs::write(&paths[1], "not a zip").unwrap();
    app.open_editor(&ctx, paths);
    wait(&mut app, |app| {
        app.poll_reading(&ctx);
        app.reading.is_none()
    });
    assert!(app.modals.is_empty());
    assert!(app.status.contains("2.cbz"), "{}", app.status);
}

#[test]
fn tidy_up_reviews_the_details_that_can_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    let root = dir.path().join("comics");
    fs::create_dir(&root).unwrap();
    for name in ["a.cbz", "b.cbz"] {
        write_comic(&root.join(name));
    }
    app.db.add_root(&root, LibraryKind::Comic).unwrap();
    app.reload().unwrap();
    scan(&mut app, &ctx, false);
    let comics = vec![root.join("a.cbz"), root.join("b.cbz")];
    let review = |app: &mut PullboxApp| {
        let mut window = TidyWindow::new(comics.clone(), Needs { to_convert: 0, comics: 2, manga: 0, uncompressed: 2 });
        window.run = Some(TidyRun::new(comics.clone(), vec![Step::Details]));
        app.tidy = Some(window);
        app.advance_tidy(&ctx);
        assert!(matches!(app.tidy.as_ref().unwrap().view, TidyView::Working));
        wait(app, |app| {
            app.poll_reading(&ctx);
            app.reading.is_none()
        });
    };

    fs::write(&comics[0], "damaged since").unwrap();
    review(&mut app);
    assert!(matches!(app.tidy.as_ref().unwrap().view, TidyView::Details(_)));
    fs::write(&comics[1], "this one too").unwrap();
    review(&mut app);
    let window = app.tidy.as_ref().unwrap();
    assert!(matches!(window.view, TidyView::Finished));
    assert!(matches!(window.run.as_ref().unwrap().states()[0].1, crate::tidy::StepState::Skipped(_)));
}

#[test]
fn closing_settings_goes_back_to_what_opened_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    let path = dir.path().join("a.cbz");
    app.edit_details(vec![path], vec![Ok(ComicInfo::default())]);
    // Looking it up needs an API key, which there isn't.
    app.look_up_from_editor(&ctx);
    assert!(matches!(app.modals.as_slice(), [Modal::Editor(_), Modal::Settings(_)]));
    app.modals.pop();
    assert!(matches!(app.modals.last(), Some(Modal::Editor(_))));
}

#[test]
fn finds_comics_in_the_order_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = app(dir.path());
    let summary = || archive::Summary { format: Format::Cbz, page_count: 1, recompressible_pages: 1, comic_info: None };
    app.comics = ["/a.cbz", "/b.cbz", "/c.cbz"].map(|p| ComicRecord::from_summary(p.into(), 1, 1, 1, summary())).to_vec();
    let found = app.comics_at(&["/c.cbz".into(), "/gone.cbz".into(), "/a.cbz".into()]);
    assert_eq!(found.iter().map(|c| c.path.as_path()).collect::<Vec<_>>(), [Path::new("/c.cbz"), Path::new("/a.cbz")]);
}

/// Draws the open dialogs once, off-screen, with these keys pressed.
fn draw(app: &mut PullboxApp, ctx: &egui::Context, key: Option<egui::Key>) {
    let press = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0)));
    let input = egui::RawInput { screen_rect, events: key.map(press).into_iter().collect(), ..Default::default() };
    let mut output = ctx.run_ui(input, |ui| {
        let ctx = ui.ctx().clone();
        app.show_modal(&ctx);
    });
    // egui insists they're dealt with, but there's no screen to draw them on.
    output.textures_delta.clear();
}

#[test]
fn escape_closes_only_the_dialog_on_top() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ctx) = app(dir.path());
    crate::theme::apply_for_test(&ctx);
    let path = dir.path().join("a.cbz");
    // No series to search for, so nothing is looked up.
    let lookup = crate::anilist::MangaLookup { series: String::new(), volume: None, chapter: String::new(), year: None };
    let target = AniListTarget { path: path.clone(), file_name: "a.cbz".into(), lookup };
    app.edit_details(vec![path], vec![Ok(ComicInfo::default())]);
    app.modals.push(Modal::AniList(AniListDialog::new(vec![target], "Use These Values", &ctx)));
    app.open_settings(None);
    app.modals.push(Modal::About(AboutDialog::new(dir.path().join("library.db"))));

    for left in (0..4).rev() {
        // Twice: egui only knows which dialog is on top once it's been drawn.
        draw(&mut app, &ctx, None);
        draw(&mut app, &ctx, None);
        assert_eq!(app.modals.len(), left + 1);
        draw(&mut app, &ctx, Some(egui::Key::Escape));
        assert_eq!(app.modals.len(), left);
    }
}
