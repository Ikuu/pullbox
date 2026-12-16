use super::*;

impl PullboxApp {
    /// Reloads everything from the database and rebuilds derived views.
    pub(super) fn reload(&mut self) -> Result<()> {
        let roots = self.db.roots()?;
        if !self.roots.iter().map(|r| &r.path).eq(roots.iter().map(|r| &r.path)) {
            self.watch = None;
        }
        self.roots = roots;
        self.comics = self.db.all_comics()?;
        self.rebuild_views()
    }

    /// In-place jobs already read the final metadata. Reuse it instead of
    /// reloading every row. A rename or partial failure requires reconciliation.
    pub(super) fn apply_edits(&mut self, mut changes: HashMap<PathBuf, ComicRecord>) -> Result<()> {
        for comic in &mut self.comics {
            if let Some(mut changed) = changes.remove(&comic.path) {
                changed.added = comic.added;
                *comic = changed;
            }
        }
        if !changes.is_empty() {
            return self.reload();
        }
        self.rebuild_views()
    }

    fn rebuild_views(&mut self) -> Result<()> {
        self.recent_since = now_secs() - i64::from(self.settings.recent_days) * 86_400;
        self.tree = FolderTree::build(&self.roots, &self.comics, self.recent_since);
        self.to_tidy = self.db.to_tidy()?;
        self.tree.set_to_tidy_count(self.comics.iter().filter(|c| self.to_tidy.contains(&c.path)).count());
        self.update_pull_count()?;
        if let Some(pull_list) = &mut self.pull_list {
            pull_list.update_comics(&self.db, &self.comics, &self.roots)?;
        }
        if let Some(dialog) = &mut self.bad_pages {
            dialog.library_changed(&self.comics);
        }
        if let Some(TidyWindow { view: TidyView::BadPages(dialog), .. }) = &mut self.tidy {
            dialog.library_changed(&self.comics);
        }
        self.refresh_visible();
        Ok(())
    }

    /// Counts the pull list's new issues for the sidebar, and marks the
    /// followed series in the folders' menus.
    pub(super) fn update_pull_count(&mut self) -> Result<()> {
        let follows = self.db.follows()?;
        let count = if follows.is_empty() {
            0
        } else {
            let owned = pull_list::owned_issues(&self.comics);
            let manga = pull_list::manga_series(&self.comics, &self.roots);
            pull_list::report(&follows, &self.db.listings()?, &owned, &manga, &today()).new_count()
        };
        self.tree.set_pull_count(count);
        self.tree.set_followed(&follows.into_iter().map(|f| f.key).collect());
        Ok(())
    }

    /// Follows a series on the pull list from a folder's menu, or stops.
    pub(super) fn set_following(&mut self, ctx: &egui::Context, series: &pull_list::SeriesKey, follow: bool) {
        let result = if follow { self.db.follow(series) } else { self.db.unfollow(series) };
        if let Err(e) = result {
            return self.report_error(Err(e));
        }
        // Which MangaUpdates series a manga follows is chosen in the Pull List.
        if follow && pull_list::manga_series(&self.comics, &self.roots).contains(series) {
            self.open_pull_list(ctx);
            if let Some(view) = &mut self.pull_list {
                view.pick_manga(series.clone(), true);
            }
        }
        if let Some(view) = &mut self.pull_list {
            let changed = view.follows_changed(&self.db, ctx);
            self.report_error(changed);
        }
        let counted = self.update_pull_count();
        self.report_error(counted);
        let name = series.label();
        let text = match (follow, self.pull_list.is_some()) {
            (true, true) => format!("Following “{name}” in the Pull List"),
            (true, false) => format!("Following “{name}”. The Pull List checks it when it's next opened"),
            (false, _) => format!("No longer following “{name}”"),
        };
        self.notify(ToastKind::Info, text);
    }

    pub(super) fn refresh_visible(&mut self) {
        let needle = self.filter.search.trim().to_lowercase();
        self.visible = self
            .comics
            .iter()
            .enumerate()
            .filter(|(_, c)| self.in_selected_folder(c))
            .filter(|(_, c)| needle.is_empty() || c.matches(&needle))
            .map(|(i, _)| i)
            .collect();
        self.last_search = needle;
        self.table.sort(&self.comics, &mut self.visible);
    }

    pub(super) fn in_selected_folder(&self, comic: &ComicRecord) -> bool {
        match &self.filter.scope {
            Scope::All => true,
            Scope::Recent => comic.added >= self.recent_since,
            Scope::ToTidy => self.to_tidy.contains(&comic.path),
            Scope::Folder(folder) if self.filter.include_subfolders => comic.path.starts_with(folder),
            Scope::Folder(folder) => comic.folder() == folder,
        }
    }
}
