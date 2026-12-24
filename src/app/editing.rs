use super::*;
use crate::comicinfo::ComicInfo;

impl PullboxApp {
    // ----- metadata editing -----

    pub(super) fn open_editor(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if !paths.is_empty() && !self.job_running() {
            self.read_details(ctx, ReadFor::Editor, paths);
        }
    }

    /// Opens the editor for comics whose details have been read.
    pub(super) fn edit_details(&mut self, paths: Vec<PathBuf>, infos: Vec<Result<ComicInfo>>) {
        let infos: Result<Vec<ComicInfo>> =
            paths.iter().zip(infos).map(|(path, info)| info.map_err(|e| e.context(path.display().to_string()))).collect();
        let infos = match infos {
            Ok(infos) => infos,
            Err(e) => return self.report_error(Err(e)),
        };

        let has_cbr = self.comics_at(&paths).iter().any(|c| c.format == Format::Cbr);
        let read_only = has_cbr.then(|| "CBR files are read-only — convert them to CBZ to edit".to_owned());

        let all_manga = paths.iter().all(|p| self.kind_of(p) == LibraryKind::Manga);
        let untagged = infos.iter().all(|info| info.get("Manga").is_none());
        let source = self.kind_of(&paths[0]).lookup_source();
        let mut editor = InfoEditor::new(paths, &infos, read_only, source);
        if all_manga && untagged {
            // Offered as an unsaved change, so it's visible and can be undone.
            editor.fill(&[("Manga", MANGA_DEFAULT.to_owned())]);
        }
        self.modals.push(Modal::Editor(editor));
    }

    /// The comics at `paths`, in that order.
    pub(super) fn comics_at(&self, paths: &[PathBuf]) -> Vec<&ComicRecord> {
        let by_path: HashMap<&Path, &ComicRecord> = self.comics.iter().map(|c| (c.path.as_path(), c)).collect();
        paths.iter().filter_map(|p| by_path.get(p.as_path()).copied()).collect()
    }

    /// Writes metadata changes, which may differ per comic, in the background.
    pub(super) fn save_info(&mut self, ctx: &egui::Context, edits: Vec<(PathBuf, FieldValues)>) {
        let targets = edits.iter().map(|(path, _)| path.clone()).collect();
        let edits: HashMap<PathBuf, FieldValues> = edits.into_iter().collect();
        let work = move |path: &Path, progress: convert::Progress| {
            let stamp = convert::version(path)?;
            let mut info = archive::read_comic_info(path)?;
            for (name, value) in edits.get(path).into_iter().flatten() {
                info.set(name, value);
            }
            convert::check_version(path, stamp)?;
            archive::write_comic_info(path, &info, &|done| progress(convert::Stage::Saving, done))?;
            ComicRecord::load(path)
        };
        self.start_job(ctx, JobKind::SaveInfo, targets, work);
    }

    // ----- ComicVine and AniList -----

    /// Looks comics up on ComicVine, or manga on AniList.
    pub(super) fn open_lookup(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }
        let manga = paths.iter().filter(|p| self.kind_of(p) == LibraryKind::Manga).count();
        match manga {
            0 => self.open_comicvine(ctx, paths),
            n if n == paths.len() => self.open_anilist(ctx, paths),
            _ => self.notify(ToastKind::Info, "Look up comics and manga separately"),
        }
    }

    /// The comics at `paths` that can be written, in the user's (display)
    /// order. CBRs can't be, so they're skipped with a warning.
    pub(super) fn writable_comics(&mut self, paths: &[PathBuf]) -> Vec<ComicRecord> {
        let comics = self.comics_at(paths);
        let writable: Vec<ComicRecord> = comics.iter().filter(|c| c.format != Format::Cbr).map(|&c| c.clone()).collect();
        let skipped = comics.len() - writable.len();
        if skipped > 0 {
            self.notify(ToastKind::Warning, format!("Skipped {skipped} CBR file(s) — convert them to CBZ first"));
        }
        writable
    }

    pub(super) fn open_comicvine(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let Some(api_key) = self.comicvine_api_key() else { return };
        let targets: Vec<ComicVineTarget> = self
            .writable_comics(&paths)
            .iter()
            .map(|c| ComicVineTarget { path: c.path.clone(), file_name: c.file_name(), lookup: Lookup::for_comic(c) })
            .collect();
        if targets.is_empty() {
            return;
        }
        let ignored = self.settings.comicvine_ignored_publishers.clone();
        self.modals.push(Modal::ComicVine(ComicVineDialog::new(targets, api_key, ignored, "Apply", ctx)));
    }

    pub(super) fn open_anilist(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let targets: Vec<AniListTarget> = self
            .writable_comics(&paths)
            .iter()
            .map(|c| AniListTarget { path: c.path.clone(), file_name: c.file_name(), lookup: MangaLookup::for_comic(c) })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.modals.push(Modal::AniList(AniListDialog::new(targets, "Apply", ctx)));
    }

    /// Looks up the comic being edited, searching with the form's current values.
    pub(super) fn look_up_from_editor(&mut self, ctx: &egui::Context) {
        let Some(Modal::Editor(editor)) = self.modals.last() else { return };
        let paths = editor.targets().to_vec();
        if paths.len() > 1 {
            // Each comic gets its own match, which one shared form can't show.
            self.modals.pop();
            return self.open_lookup(ctx, paths);
        }

        let path = paths[0].clone();
        let record = self.comics.iter().find(|c| c.path == path);
        let file_name = record.map(ComicRecord::file_name).unwrap_or_default();
        if self.kind_of(&path) == LibraryKind::Manga {
            let mut lookup = record.map(MangaLookup::for_comic).unwrap_or_default();
            if !editor.value("Series").is_empty() {
                lookup.series = editor.value("Series").to_owned();
            }
            if !editor.value("Volume").is_empty() {
                lookup.volume = editor.value("Volume").parse().ok();
            }
            if !editor.value("Number").is_empty() {
                lookup.chapter = editor.value("Number").to_owned();
            }
            lookup.year = editor.value("Year").parse().ok().or(lookup.year);
            let target = AniListTarget { path, file_name, lookup };
            self.modals.push(Modal::AniList(AniListDialog::new(vec![target], "Use These Values", ctx)));
            return;
        }

        let mut lookup = record.map(Lookup::for_comic).unwrap_or_default();
        for (field, value) in [("Series", &mut lookup.series), ("Number", &mut lookup.number)] {
            if !editor.value(field).is_empty() {
                *value = editor.value(field).to_owned();
            }
        }
        lookup.year = editor.value("Year").parse().ok().or(lookup.year);

        let Some(api_key) = self.comicvine_api_key() else { return };
        let target = ComicVineTarget { path, file_name, lookup };
        let ignored = self.settings.comicvine_ignored_publishers.clone();
        self.modals.push(Modal::ComicVine(ComicVineDialog::new(vec![target], api_key, ignored, "Use These Values", ctx)));
    }

    /// Looks comics up on Metron and shows what it would fill in that
    /// ComicVine doesn't have (age rating, imprint and so on), to accept or
    /// not. Comics are matched by the ComicVine (or Metron) ID they were
    /// tagged with.
    pub(super) fn open_metron_fill(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }
        let Some((user, password)) = self.settings.metron_login() else {
            self.open_settings(Some("Enter your Metron username and password to add details from Metron."));
            return;
        };
        let comics: Vec<PathBuf> = paths.into_iter().filter(|p| self.kind_of(p) == LibraryKind::Comic).collect();
        if comics.is_empty() {
            return self.notify(ToastKind::Info, "Metron only has comics, not manga");
        }
        let targets: Vec<PathBuf> = self.writable_comics(&comics).into_iter().map(|c| c.path).collect();
        if targets.is_empty() {
            return;
        }
        self.modals.push(Modal::MetronFill(MetronFillDialog::new(targets, (user, password), ctx)));
    }

    pub(super) fn show_metron_fill(&mut self, ctx: &egui::Context) {
        let Some(Modal::MetronFill(dialog)) = self.modals.last_mut() else { return };
        match dialog.show(ctx) {
            Some(MetronFillOutcome::Apply(edits)) => {
                self.modals.pop();
                self.save_info(ctx, edits);
            }
            // Skip is only offered in Tidy Up.
            Some(MetronFillOutcome::Skip | MetronFillOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    /// The API key, or `None` after asking the user to enter one.
    pub(super) fn comicvine_api_key(&mut self) -> Option<String> {
        if self.settings.comicvine_api_key.is_empty() {
            self.open_settings(Some("Enter your ComicVine API key to look up comics."));
            return None;
        }
        Some(self.settings.comicvine_api_key.clone())
    }

    /// Shows the ComicVine or AniList dialog.
    pub(super) fn show_lookup(&mut self, ctx: &egui::Context) {
        let outcome = match self.modals.last_mut() {
            Some(Modal::ComicVine(dialog)) => {
                let outcome = dialog.show(ctx);
                // Saved straight away: ignoring a publisher isn't undone by Cancel.
                if let Some(ignored) = dialog.take_ignored_publishers() {
                    self.settings.comicvine_ignored_publishers = ignored;
                    self.settings_writer.submit(&self.settings);
                }
                outcome
            }
            Some(Modal::AniList(dialog)) => dialog.show(ctx),
            _ => return,
        };
        let Some(outcome) = outcome else { return };
        self.modals.pop();
        // Skip is only offered in Tidy Up.
        let ScrapeOutcome::Apply(edits) = outcome else { return };
        match (self.modals.last_mut(), edits.first()) {
            (Some(Modal::Editor(editor)), Some((_, values))) => editor.fill(values),
            _ => self.save_info(ctx, edits),
        }
    }

    pub(super) fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        let Some(Modal::Settings(dialog)) = self.modals.last_mut() else { return };
        match dialog.show(ctx) {
            Some(SettingsOutcome::Save(settings)) => {
                self.modals.pop();
                if settings.default_view != self.settings.default_view {
                    self.view_mode = settings.default_view;
                }
                let recent_changed = settings.recent_days != self.settings.recent_days;
                self.settings = *settings;
                if let Some(pull_list) = &mut self.pull_list {
                    pull_list.set_logins(self.settings.pull_logins());
                }
                if let Some(series_check) = &mut self.series_check {
                    series_check.set_metron_login(self.settings.metron_login());
                }
                self.settings_writer.submit(&self.settings);
                if recent_changed {
                    let reloaded = self.reload();
                    self.report_error(reloaded);
                }
            }
            Some(SettingsOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    // ----- conversion and compression -----

    pub(super) fn convert_to_cbz(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() {
            return;
        }
        let targets: Vec<PathBuf> =
            self.comics_at(&paths).into_iter().filter(|c| c.needs_cbz_conversion()).map(|c| c.path.clone()).collect();
        if targets.is_empty() {
            self.notify(ToastKind::Info, "Selected comics are already CBZ");
            return;
        }
        let work = |path: &Path, progress: convert::Progress| ComicRecord::load(&convert::convert_to_cbz(path, progress)?);
        self.start_job(ctx, JobKind::ConvertToCbz, targets, work);
    }

    pub(super) fn open_compress_dialog(&mut self, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }

        // Compressing again would change nothing: AVIF pages are never re-encoded.
        let compressed: HashSet<&Path> = self.comics_at(&paths).into_iter().filter(|c| c.compressed).map(|c| c.path.as_path()).collect();
        let (already, targets): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| compressed.contains(path.as_path()));
        if targets.is_empty() {
            let message = match already.len() {
                1 => format!("Already compressed. {ALREADY_COMPRESSED}"),
                n => format!("All {n} comics are already compressed. {ALREADY_COMPRESSED}"),
            };
            self.notify(ToastKind::Info, message);
            return;
        }

        if let Err(e) = convert::check_avifenc() {
            return self.report_error(Err(e));
        }
        self.modals.push(Modal::Compress(CompressDialog::new(targets, already.len(), self.compress_options)));
    }

    pub(super) fn show_compress_dialog(&mut self, ctx: &egui::Context) {
        let Some(Modal::Compress(dialog)) = self.modals.last_mut() else { return };
        match dialog.show(ctx) {
            Some(CompressOutcome::Start { targets, options }) => {
                self.modals.pop();
                self.compress_options = options;
                let work = move |path: &Path, progress: convert::Progress| ComicRecord::load(&convert::compress_avif(path, options, progress)?);
                self.start_job(ctx, JobKind::CompressAvif, targets, work);
            }
            Some(CompressOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    // ----- pages and archive health -----

    /// Opens the page editor, which marks pages that look like bad pages,
    /// and removes them too if `remove_bad`.
    pub(super) fn open_page_editor(&mut self, ctx: &egui::Context, path: &Path, remove_bad: bool) {
        if self.job_running() {
            return;
        }
        let editor = self.db.bad_pages().and_then(|known| PageEditor::open(path, ctx, known, remove_bad));
        match editor {
            Ok(editor) => self.modals.push(Modal::PageEditor(Box::new(editor))),
            Err(e) => self.report_error(Err(e)),
        }
    }

    pub(super) fn show_page_editor(&mut self, ctx: &egui::Context) {
        let Some(Modal::PageEditor(editor)) = self.modals.last_mut() else { return };
        match editor.show(ctx) {
            Some(PageEditorOutcome::Save { path, stamp, pages }) => {
                self.modals.pop();
                if self.job_running() {
                    return;
                }
                let rewrite = Rewrite { pages: Some(pages), remove_junk: false };
                let work = move |path: &Path, progress: convert::Progress| {
                    convert::check_version(path, stamp)?;
                    ComicRecord::load(&convert::rewrite_cbz(path, &rewrite, progress)?)
                };
                self.start_job(ctx, JobKind::EditPages, vec![path], work);
            }
            Some(PageEditorOutcome::Cancel) => {
                self.modals.pop();
            }
            Some(PageEditorOutcome::MarkBad { pages, errors }) => self.mark_bad_pages(ctx, pages, &errors),
            None => {}
        }
    }

    // ----- bad pages -----

    /// Adds pages to the bad page list, apart from ones that look like a
    /// page already on it. Returns how many were added.
    pub(super) fn add_bad_pages(&mut self, pages: Vec<NewBadPage>) -> Result<usize> {
        let mut added = 0;
        for page in pages {
            if bad_pages::best_match(&self.db.bad_pages()?, &page.fingerprint).is_none() {
                self.db.add_bad_page(&page)?;
                added += 1;
            }
        }
        Ok(added)
    }

    /// Adds pages marked as bad to the bad page list, saying how it went,
    /// and shows the list as it now is wherever it's used.
    pub(super) fn mark_bad_pages(&mut self, ctx: &egui::Context, pages: Vec<NewBadPage>, errors: &[String]) {
        match self.add_bad_pages(pages) {
            Ok(0) => {}
            Ok(1) => self.notify(ToastKind::Success, "Added a page to the bad page list"),
            Ok(n) => self.notify(ToastKind::Success, format!("Added {n} pages to the bad page list")),
            Err(e) => self.report_error(Err(e)),
        }
        if !errors.is_empty() {
            self.notify(ToastKind::Warning, format!("Couldn't add to the bad page list: {}", errors.join("; ")));
        }
        self.bad_pages_changed(ctx);
    }

    /// Shows the bad page list as it now is wherever it's used.
    pub(super) fn bad_pages_changed(&mut self, ctx: &egui::Context) {
        match self.db.bad_pages() {
            Ok(known) => {
                for modal in &mut self.modals {
                    if let Modal::PageEditor(editor) = modal {
                        editor.set_known(known.clone());
                    }
                }
                if let Some(dialog) = &mut self.bad_pages {
                    dialog.set_known(known.clone(), ctx);
                }
                if let Some(dialog) = self.tidy_bad_pages() {
                    dialog.set_known(known, ctx);
                }
            }
            Err(e) => self.report_error(Err(e)),
        }
    }

    /// Opens the bad page list. With a `folder`, looks for bad pages in the
    /// comics in it (and its subfolders). For the whole library that can
    /// take a long time, so only what's known already is shown until it's asked for.
    pub(super) fn open_bad_pages(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let known = match self.db.bad_pages() {
            Ok(known) => known,
            Err(e) => return self.report_error(Err(e)),
        };
        let comics = self.comics_under(folder.as_deref()).into_iter().map(|c| (c.path, c.format)).collect();
        let check = if folder.is_some() { Check::All } else { Check::Known };
        let dialog = BadPagesDialog::new(scope_label(folder.as_deref()), comics, known, check, self.db_path.clone(), ctx);
        self.bad_pages = Some(dialog.following(folder));
    }

    pub(super) fn show_bad_pages(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.bad_pages else { return };
        let removing = self.job.as_ref().filter(|job| job.is_bad_page_removal());
        match dialog.show(ctx, removing.map(JobProgress::status)) {
            Some(BadPagesOutcome::StopRemoving) => {
                if let Some(job) = removing {
                    job.handle.cancel();
                }
            }
            Some(BadPagesOutcome::Show(path)) => self.show_comic(&path),
            Some(BadPagesOutcome::EditPages(path)) => self.open_page_editor(ctx, &path, true),
            Some(BadPagesOutcome::Remove(removals)) => {
                if self.job_running() {
                    if let Some(dialog) = &mut self.bad_pages {
                        dialog.removal_ended(None, ctx);
                    }
                    return;
                }
                self.remove_bad_pages(ctx, removals);
            }
            Some(BadPagesOutcome::Forget(id)) => {
                let forgotten = self.db.remove_bad_page(id);
                self.report_error(forgotten);
                self.bad_pages_changed(ctx);
            }
            Some(BadPagesOutcome::Close | BadPagesOutcome::Continue) => self.bad_pages = None,
            // Only offered in Tidy Up.
            Some(BadPagesOutcome::MarkBad { .. }) => {}
            None => {}
        }
    }

    /// Rewrites comics keeping only the pages given for each.
    pub(super) fn remove_bad_pages(&mut self, ctx: &egui::Context, removals: Vec<(PathBuf, (crate::library::FileStamp, Vec<String>))>) {
        let paths: Vec<PathBuf> = removals.iter().map(|(path, _)| path.clone()).collect();
        let kept: HashMap<_, _> = removals.into_iter().collect();
        let db = Database::open(&self.db_path).ok();
        let work = move |path: &Path, progress: convert::Progress| {
            let (stamp, names) = &kept[path];
            convert::check_version(path, *stamp)?;
            let pages = Some(names.clone());
            let record = ComicRecord::load(&convert::rewrite_cbz(path, &Rewrite { pages, remove_junk: false }, progress)?)?;
            // Otherwise the comic would have to be checked for bad pages again.
            if let Some(Err(e)) = db.as_ref().map(|db| db.keep_page_fingerprints(*stamp, &record, names)) {
                eprintln!("page fingerprints: {}: {e:#}", path.display());
            }
            Ok(record)
        };
        self.start_job(ctx, JobKind::RemoveBadPages, paths, work);
    }
}
