use super::*;
use crate::comicinfo::ComicInfo;

impl PullboxApp {
    // ----- tidy up -----

    /// Opens Tidy Up's window, which says what will be done before starting.
    pub(super) fn open_tidy_up(&mut self, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }
        let picked = self.comics_at(&paths);
        let needs = Needs {
            to_convert: picked.iter().filter(|c| c.needs_cbz_conversion()).count(),
            comics: picked.iter().filter(|c| self.kind_of(&c.path) == LibraryKind::Comic).count(),
            manga: picked.iter().filter(|c| self.kind_of(&c.path) == LibraryKind::Manga).count(),
            uncompressed: picked.iter().filter(|c| !c.compressed).count(),
        };
        self.tidy = Some(TidyWindow::new(paths, needs));
    }

    /// Tidy Up's bad pages step, if it's being taken.
    pub(super) fn tidy_bad_pages(&mut self) -> Option<&mut BadPagesDialog> {
        match self.tidy.as_mut().map(|t| &mut t.view) {
            Some(TidyView::BadPages(dialog)) => Some(dialog),
            _ => None,
        }
    }

    pub(super) fn show_tidy(&mut self, ctx: &egui::Context) {
        let Some(window) = &mut self.tidy else { return };
        let job = self.job.as_ref().filter(|job| job.tidy).map(|job| TidyJobStatus {
            title: job.handle.kind.title(),
            done: job.done,
            total: job.total,
            current: &job.current,
            comic: job.comic,
            cancelling: job.handle.is_cancelling(),
        });
        let reading = self.reading.as_ref().filter(|r| r.purpose == ReadFor::TidyUp).map(|reading| {
            let (done, total) = reading.progress();
            TidyJobStatus { title: "Reading details", done, total, current: "", comic: None, cancelling: false }
        });
        let action = window.show(ctx, &self.settings.tidy, job.or(reading));
        // Saved straight away: ignoring a publisher isn't undone by stopping.
        if let TidyView::ComicVine(dialog) = &mut window.view
            && let Some(ignored) = dialog.take_ignored_publishers()
        {
            self.settings.comicvine_ignored_publishers = ignored;
            self.settings_writer.submit(&self.settings);
        }
        let Some(action) = action else { return };
        match action {
            TidyAction::Start(steps) => {
                if self.job_running() {
                    return;
                }
                if let Some(window) = &mut self.tidy {
                    window.run = Some(TidyRun::new(window.comics().to_vec(), steps));
                }
                self.advance_tidy(ctx);
            }
            // Opened on top; the steps shown change once it's saved.
            TidyAction::Settings => self.open_settings(None),
            TidyAction::Close => self.tidy = None,
            TidyAction::Stop => match &self.job {
                // Stops once the job has.
                Some(job) if job.tidy => job.handle.cancel(),
                _ => self.stop_tidy(),
            },
            TidyAction::Lookup(ScrapeOutcome::Apply(edits)) | TidyAction::Metron(MetronFillOutcome::Apply(edits)) => {
                self.set_tidy_view(TidyView::Working);
                self.save_info(ctx, edits);
            }
            TidyAction::Lookup(ScrapeOutcome::Skip) | TidyAction::Metron(MetronFillOutcome::Skip) => {
                self.tidy_step_skipped("nothing written");
                self.advance_tidy(ctx);
            }
            TidyAction::Lookup(ScrapeOutcome::Cancel) | TidyAction::Metron(MetronFillOutcome::Cancel) => self.stop_tidy(),
            TidyAction::Details(outcome) => match outcome {
                DetailsOutcome::Save(edits) => {
                    self.set_tidy_view(TidyView::Working);
                    self.save_info(ctx, edits);
                }
                DetailsOutcome::Continue => {
                    if let Some(run) = self.tidy.as_mut().and_then(|t| t.run.as_mut()) {
                        run.done("Nothing changed");
                    }
                    self.advance_tidy(ctx);
                }
                DetailsOutcome::Skip => {
                    self.tidy_step_skipped("changes not saved");
                    self.advance_tidy(ctx);
                }
                DetailsOutcome::Stop => self.stop_tidy(),
            },
            TidyAction::BadPages(outcome) => match outcome {
                BadPagesOutcome::Remove(removals) => {
                    self.set_tidy_view(TidyView::Working);
                    self.remove_bad_pages(ctx, removals);
                }
                BadPagesOutcome::Continue => {
                    if let Some(run) = self.tidy.as_mut().and_then(|t| t.run.as_mut()) {
                        run.done("Nothing removed");
                    }
                    self.advance_tidy(ctx);
                }
                BadPagesOutcome::Close => self.stop_tidy(),
                BadPagesOutcome::MarkBad { pages, errors } => self.mark_bad_pages(ctx, pages, &errors),
                BadPagesOutcome::Show(path) => self.show_comic(&path),
                // Not offered in Tidy Up.
                BadPagesOutcome::EditPages(_) | BadPagesOutcome::Forget(_) => {}
            },
        }
    }

    pub(super) fn set_tidy_view(&mut self, view: TidyView) {
        if let Some(window) = &mut self.tidy {
            window.view = view;
        }
    }

    pub(super) fn tidy_step_skipped(&mut self, reason: &str) {
        if let Some(run) = self.tidy.as_mut().and_then(|t| t.run.as_mut()) {
            run.skipped(reason);
        }
    }

    /// Takes Tidy Up's next step that has something to do, or finishes.
    pub(super) fn advance_tidy(&mut self, ctx: &egui::Context) {
        loop {
            let Some(run) = self.tidy.as_mut().and_then(|t| t.run.as_mut()) else { return };
            let Some(step) = run.next_step() else { return self.finish_tidy() };
            if run.comics().is_empty() {
                run.skipped("no comics left to tidy");
                continue;
            }
            match self.start_tidy_step(ctx, step) {
                Ok(view) => return self.set_tidy_view(view),
                Err(reason) => self.tidy_step_skipped(&reason),
            }
        }
    }

    /// Starts a step of Tidy Up, returning what the window shows for it, or
    /// why it's skipped if there's nothing for it to do.
    pub(super) fn start_tidy_step(&mut self, ctx: &egui::Context, step: Step) -> Result<TidyView, String> {
        let Some(run) = self.tidy.as_ref().and_then(|t| t.run.as_ref()) else { return Err("stopped".into()) };
        let comics: Vec<ComicRecord> = self.comics_at(run.comics()).into_iter().cloned().collect();
        // Only CBZs can be written.
        let writable = |kind: LibraryKind| -> Vec<&ComicRecord> {
            comics.iter().filter(|c| c.format == Format::Cbz && self.kind_of(&c.path) == kind).collect()
        };
        let view = match step {
            Step::ConvertToCbz => {
                let targets: Vec<PathBuf> = comics.iter().filter(|c| c.needs_cbz_conversion()).map(|c| c.path.clone()).collect();
                if targets.is_empty() {
                    return Err("they're all CBZs".into());
                }
                let work = |path: &Path, progress: convert::Progress| ComicRecord::load(&convert::convert_to_cbz(path, progress)?);
                self.start_job(ctx, JobKind::ConvertToCbz, targets, work);
                TidyView::Working
            }
            Step::ComicVine => {
                let targets: Vec<ComicVineTarget> = writable(LibraryKind::Comic)
                    .into_iter()
                    .map(|c| ComicVineTarget { path: c.path.clone(), file_name: c.file_name(), lookup: Lookup::for_comic(c) })
                    .collect();
                if targets.is_empty() {
                    return Err("no CBZ comics to look up".into());
                }
                if self.settings.comicvine_api_key.is_empty() {
                    return Err("enter a ComicVine API key in Settings".into());
                }
                let (key, ignored) = (self.settings.comicvine_api_key.clone(), self.settings.comicvine_ignored_publishers.clone());
                TidyView::ComicVine(Box::new(ComicVineDialog::new(targets, key, ignored, "Apply and Continue", ctx).in_tidy_up()))
            }
            Step::AniList => {
                let targets: Vec<AniListTarget> = writable(LibraryKind::Manga)
                    .into_iter()
                    .map(|c| AniListTarget { path: c.path.clone(), file_name: c.file_name(), lookup: MangaLookup::for_comic(c) })
                    .collect();
                if targets.is_empty() {
                    return Err("no CBZ manga to look up".into());
                }
                TidyView::AniList(Box::new(AniListDialog::new(targets, "Apply and Continue", ctx).in_tidy_up()))
            }
            Step::Metron => {
                let targets: Vec<PathBuf> = writable(LibraryKind::Comic).into_iter().map(|c| c.path.clone()).collect();
                if targets.is_empty() {
                    return Err("no CBZ comics to fill in".into());
                }
                let Some(login) = self.settings.metron_login() else {
                    return Err("enter your Metron account in Settings".into());
                };
                TidyView::Metron(Box::new(MetronFillDialog::new(targets, login, ctx).in_tidy_up()))
            }
            Step::Details => {
                let targets: Vec<PathBuf> = comics.iter().filter(|c| c.format == Format::Cbz).map(|c| c.path.clone()).collect();
                if targets.is_empty() {
                    return Err("no CBZ comics, which details can be written to".into());
                }
                self.read_details(ctx, ReadFor::TidyUp, targets);
                TidyView::Working
            }
            Step::BadPages => {
                let targets: Vec<(PathBuf, Format)> = comics.iter().map(|c| (c.path.clone(), c.format)).collect();
                if !targets.iter().any(|(_, format)| *format == Format::Cbz) {
                    return Err("no CBZ comics, which pages can be removed from".into());
                }
                let known = self.db.bad_pages().map_err(|e| format!("couldn't read the bad page list: {e:#}"))?;
                TidyView::BadPages(Box::new(BadPagesDialog::new("the comics being tidied".to_owned(), targets, known, self.db_path.clone(), ctx)))
            }
            Step::Compress => {
                let targets: Vec<PathBuf> = comics.iter().filter(|c| !c.compressed).map(|c| c.path.clone()).collect();
                if targets.is_empty() {
                    return Err("they're all compressed".into());
                }
                convert::check_avifenc().map_err(|e| format!("{e:#}"))?;
                let options = self.settings.tidy.compress_options;
                let work = move |path: &Path, progress: convert::Progress| ComicRecord::load(&convert::compress_avif(path, options, progress)?);
                self.start_job(ctx, JobKind::CompressAvif, targets, work);
                TidyView::Working
            }
        };
        Ok(view)
    }

    /// Shows the details step once the comics' details have been read, or
    /// carries on if none could be.
    pub(super) fn review_details(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, infos: Vec<Result<ComicInfo>>) {
        let mut items = Vec::new();
        for (path, info) in paths.into_iter().zip(infos) {
            // A comic that can't be read is left out; writing to it would fail too.
            let Ok(info) = info else { continue };
            let kind = self.kind_of(&path);
            let untagged_manga = kind == LibraryKind::Manga && info.get("Manga").is_none();
            let mut editor = InfoEditor::new(vec![path.clone()], &[info], None, kind.lookup_source());
            if untagged_manga {
                // As Edit Info does: offered as a change, so it can be undone.
                editor.fill(&[("Manga", MANGA_DEFAULT.to_owned())]);
            }
            items.push(DetailsItem { path, editor });
        }
        if items.is_empty() {
            self.tidy_step_skipped("their details couldn't be read");
            return self.advance_tidy(ctx);
        }
        self.set_tidy_view(TidyView::Details(Box::new(DetailsReview::new(items))));
    }

    /// Takes the comics Tidy Up got through every step with off To Tidy,
    /// and shows what was done.
    pub(super) fn finish_tidy(&mut self) {
        let Some(run) = self.tidy.as_ref().and_then(|t| t.run.as_ref()) else { return };
        let (tidied, errors) = run.outcome();
        let (tidied, errors) = (tidied.to_vec(), errors.to_vec());
        self.set_tidy_view(TidyView::Finished);
        let marked = self.db.mark_tidied(&tidied);
        self.report_error(marked);
        self.set_errors("Tidy Up couldn't finish some comics", errors);
        let reloaded = self.reload();
        self.report_error(reloaded);
        self.status = format!("Tidied up {}", crate::tidy::count(tidied.len()));
    }

    /// Stops Tidy Up part way, e.g. when a step's Stop Tidying is clicked,
    /// and shows what was done. That's kept; the comics stay on To Tidy.
    pub(super) fn stop_tidy(&mut self) {
        self.reading = None;
        let Some(run) = self.tidy.as_mut().and_then(|t| t.run.as_mut()) else { return };
        run.stop();
        let errors = run.outcome().1.to_vec();
        self.set_tidy_view(TidyView::Finished);
        self.set_errors("Tidy Up couldn't finish some comics", errors);
        self.status = "Stopped tidying up. The comics stay on To Tidy".to_owned();
    }

    pub(super) fn mark_tidied(&mut self, paths: Vec<PathBuf>) {
        let marked = self.db.mark_tidied(&paths);
        self.report_error(marked);
        let reloaded = self.reload();
        self.report_error(reloaded);
    }
}
