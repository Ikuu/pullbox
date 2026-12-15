use super::*;

impl PullboxApp {
    // ----- pull list -----

    /// Shows the pull list in place of the comics.
    pub(super) fn open_pull_list(&mut self, ctx: &egui::Context) {
        if let Some(view) = &mut self.pull_list {
            view.check_if_stale(ctx);
            self.pull_list_open = true;
            return;
        }
        let view = PullListView::new(
            &self.db,
            self.db_path.clone(),
            self.comics.clone(),
            &self.roots,
            self.settings.pull_logins(),
            ctx,
        );
        match view {
            Ok(view) => {
                self.pull_list = Some(view);
                self.pull_list_open = true;
            }
            Err(e) => self.report_error(Err(e)),
        }
    }

    /// Takes in what a pull list check found, shown or not.
    pub(super) fn poll_pull_list(&mut self) {
        if let Some(view) = &mut self.pull_list
            && view.poll(&self.db)
        {
            let counted = self.update_pull_count();
            self.report_error(counted);
        }
    }

    pub(super) fn show_pull_list(&mut self, ui: &mut egui::Ui) {
        let Some(view) = &mut self.pull_list else { return };
        match view.show(ui, &self.db, &mut self.thumbnails) {
            Some(PullListOutcome::Changed) => {
                let counted = self.update_pull_count();
                self.report_error(counted);
            }
            Some(PullListOutcome::OpenSettings) => {
                let message = "Enter your ComicVine API key to check the pull list.".to_owned();
                self.settings_dialog = Some(SettingsDialog::new(self.settings.clone(), Some(message)));
            }
            Some(PullListOutcome::Show(path)) => self.show_comic(&path),
            None => {}
        }
    }

    /// Checks the archives in `folder` (and its subfolders), or the whole library.
    pub(super) fn open_health(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let comics = self.comics_under(folder.as_deref()).into_iter().map(|c| (c.path, c.format)).collect();
        self.health = Some(HealthDialog::new(scope_label(folder.as_deref()), comics, ctx));
    }

    pub(super) fn show_health(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.health else { return };
        match dialog.show(ctx) {
            Some(HealthOutcome::Show(path)) => self.show_comic(&path),
            Some(HealthOutcome::EditPages(path)) => self.open_page_editor(ctx, &path, false),
            Some(HealthOutcome::Fix(paths)) => {
                if self.job_running() {
                    return;
                }
                let rewrite = Rewrite { pages: None, remove_junk: true };
                let work = move |path: &Path| ComicRecord::load(&convert::rewrite_cbz(path, &rewrite)?);
                self.start_job(ctx, JobKind::FixArchives, paths, work);
            }
            Some(HealthOutcome::Close) => self.health = None,
            None => {}
        }
    }
}
