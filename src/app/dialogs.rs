use super::*;

impl PullboxApp {
    pub(super) fn show_editor(&mut self, ctx: &egui::Context) {
        let Some(Modal::Editor(editor)) = self.modals.last_mut() else { return };
        match editor.show(ctx) {
            Some(EditorOutcome::Save { targets, changes }) => {
                self.modals.pop();
                let edits = targets.into_iter().map(|path| (path, changes.clone())).collect();
                self.save_info(ctx, edits);
            }
            Some(EditorOutcome::LookUp) => self.look_up_from_editor(ctx),
            Some(EditorOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    // ----- series check -----

    /// Checks the comics in `folder` (and its subfolders), or the whole library.
    pub(super) fn open_series_check(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let entered = match self.db.all_collects() {
            Ok(entered) => entered,
            Err(e) => return self.report_error(Err(e)),
        };
        let metron = match self.metron_facts() {
            Ok(metron) => metron,
            Err(e) => return self.report_error(Err(e)),
        };
        let access = MetronAccess {
            login: self.settings.metron_login(),
            db_path: self.db_path.clone(),
            followed: self.followed_metron_series(),
        };
        let comics = self.comics_under(folder.as_deref());
        self.series_check = Some(SeriesCheckDialog::new(scope_label(folder.as_deref()), comics, entered, metron, access, ctx));
    }

    /// What's been looked up on Metron for the Series Check.
    pub(super) fn metron_facts(&self) -> Result<MetronFacts> {
        Ok(MetronFacts { collects: self.db.metron_collects()?, ends: self.db.metron_series_ends()? })
    }

    /// The Metron series the pull list found, by normalised series name.
    pub(super) fn followed_metron_series(&self) -> HashMap<String, u64> {
        let follows = self.db.follows().unwrap_or_default();
        follows
            .into_iter()
            .filter_map(|f| Some((series_check::normalize_series(&f.key.series), f.metron.id.filter(|&id| id != 0)?)))
            .collect()
    }

    /// Opens Library Stats for `folder` (and its subfolders), or the whole library.
    pub(super) fn open_stats(&mut self, folder: Option<PathBuf>) {
        let original_sizes = match self.db.original_sizes() {
            Ok(sizes) => sizes,
            Err(e) => return self.report_error(Err(e)),
        };
        let comics = self.comics_under(folder.as_deref());
        let stats = stats::compute(&comics, &original_sizes, self.recent_since);
        self.stats = Some(StatsDialog::new(scope_label(folder.as_deref()), stats, self.settings.recent_days));
    }

    pub(super) fn open_story_arcs(&mut self, folder: &Path) {
        if self.job_running() {
            return;
        }
        let comics = self.comics_under(Some(folder));
        self.modals.push(Modal::StoryArcs(StoryArcsDialog::new(scope_label(Some(folder)), &comics)));
    }

    pub(super) fn show_story_arcs(&mut self, ctx: &egui::Context) {
        let Some(Modal::StoryArcs(dialog)) = self.modals.last_mut() else { return };
        match dialog.show(ctx) {
            Some(ArcsOutcome::Apply(edits)) => {
                self.modals.pop();
                self.save_info(ctx, edits);
            }
            Some(ArcsOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    pub(super) fn comics_under(&self, folder: Option<&Path>) -> Vec<ComicRecord> {
        self.comics
            .iter()
            .filter(|c| folder.is_none_or(|f| c.path.starts_with(f)))
            .cloned()
            .collect()
    }

    pub(super) fn show_series_check(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.series_check else { return };
        match dialog.show(ctx) {
            Some(SeriesCheckOutcome::SetCollects(path, issues)) => {
                let saved = self.db.set_collects(&path, &issues);
                if saved.is_ok() {
                    dialog.set_entered(path, issues);
                }
                self.report_error(saved);
            }
            Some(SeriesCheckOutcome::Show(path)) => self.show_comic(&path),
            Some(SeriesCheckOutcome::Close) => self.series_check = None,
            None => {}
        }
    }

    /// Selects a comic in the library and scrolls to it, showing its folder.
    pub(super) fn show_comic(&mut self, path: &Path) {
        self.pull_list_open = false;
        let Some(comic) = self.comics.iter().find(|c| c.path == path) else {
            return self.notify(ToastKind::Info, "That comic is no longer in the library");
        };
        self.filter.scope = Scope::Folder(comic.folder().to_path_buf());
        self.table.sort_for_scope(&self.filter.scope);
        self.filter.search.clear();
        // The folder filter could hide the folder being revealed.
        self.tree_filter.clear();
        self.tree_reveal = Some(comic.folder().to_path_buf());
        self.refresh_visible();
        if let Some(position) = self.visible.iter().position(|&i| self.comics[i].path == path) {
            self.selection.select_only(position, path);
            self.scroll_to = Some(path.to_path_buf());
        }
    }
}
