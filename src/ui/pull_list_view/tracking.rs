use super::*;

impl PullListView {
    pub fn new(
        db: &Database,
        db_path: PathBuf,
        comics: Vec<ComicRecord>,
        roots: &[Root],
        logins: Logins,
        ctx: &egui::Context,
    ) -> anyhow::Result<Self> {
        let mut view = Self {
            db_path,
            logins,
            series: followable_series(&comics, roots, LibraryKind::Comic),
            manga_series: followable_series(&comics, roots, LibraryKind::Manga),
            manga: pull_list::manga_series(&comics, roots),
            owned: pull_list::owned_issues(&comics),
            by_series: comics_by_series(&comics),
            comics,
            roots: roots.to_vec(),
            follows: Vec::new(),
            listings: Listings::default(),
            source_errors: BTreeMap::new(),
            report: Report::default(),
            today: today(),
            check: None,
            progress: None,
            failures: HashMap::new(),
            error: None,
            choosing: None,
            to_pick: VecDeque::new(),
            picker: None,
            chosen: None,
            check_after_picking: false,
        };
        view.reload(db)?;

        if view.follows.is_empty() {
            // First time: offer the series still coming out, ticked.
            let since = recent_since();
            let picked = view.series.iter().filter(|s| s.latest >= since).map(|s| s.key.clone()).collect();
            view.choosing = Some(Choosing { picked, filter: String::new() });
        } else {
            view.check_if_stale(ctx);
        }
        Ok(view)
    }

    /// Checks again if it's been a while, as when the view is shown.
    pub fn check_if_stale(&mut self, ctx: &egui::Context) {
        if self.check.is_some() {
            return;
        }
        let stale = self.follows.iter().any(|f| f.checked.is_none_or(|t| now_secs() - t > STALE_AFTER_SECS))
            // A Metron account was added since the last check.
            || self.logins.metron.is_some()
                && self.follows.iter().any(|f| !self.manga.contains(&f.key) && f.metron.checked.is_none());
        if stale {
            self.start_check(ctx, false);
        }
    }

    /// After the logins were changed in Settings.
    pub fn set_logins(&mut self, logins: Logins) {
        self.logins = logins;
    }

    /// After the library changed, e.g. a scan found new issues.
    pub fn update_comics(&mut self, db: &Database, comics: &[ComicRecord], roots: &[Root]) -> anyhow::Result<()> {
        self.comics = comics.to_vec();
        self.roots = roots.to_vec();
        self.series = followable_series(comics, roots, LibraryKind::Comic);
        self.manga_series = followable_series(comics, roots, LibraryKind::Manga);
        self.manga = pull_list::manga_series(comics, roots);
        self.owned = pull_list::owned_issues(comics);
        self.by_series = comics_by_series(comics);
        self.reload(db)
    }

    /// After series were followed or unfollowed elsewhere, e.g. from a
    /// folder's menu: checks any new ones.
    pub fn follows_changed(&mut self, db: &Database, ctx: &egui::Context) -> anyhow::Result<()> {
        self.reload(db)?;
        if self.check.is_none() {
            self.start_check(ctx, true);
        }
        Ok(())
    }

    pub(super) fn reload(&mut self, db: &Database) -> anyhow::Result<()> {
        self.follows = db.follows()?;
        self.listings = db.listings()?;
        // The app may have been open since yesterday.
        self.today = today();
        self.report = pull_list::report(&self.follows, &self.listings, &self.owned, &self.manga, &self.today);
        Ok(())
    }

    /// Whether any followed series is a comic, which needs ComicVine.
    pub(super) fn follows_comics(&self) -> bool {
        self.follows.iter().any(|f| !self.manga.contains(&f.key))
    }

    /// Checks every followed series, or only those never checked.
    pub(super) fn start_check(&mut self, ctx: &egui::Context, only_unchecked: bool) {
        let targets: Vec<Target> = self
            .follows
            .iter()
            .filter(|f| !only_unchecked || f.checked.is_none())
            .filter(|f| !self.awaiting_pick(&f.key))
            .map(|follow| Target {
                follow: follow.clone(),
                comics: self.tagged_comics(&follow.key),
                newest_year: self.comics.iter().filter(|c| SeriesKey::of(c).as_ref() == Some(&follow.key)).filter_map(|c| c.meta.year).max(),
                manga: self.manga.contains(&follow.key),
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        if !only_unchecked {
            self.failures.clear();
        }
        self.error = None;
        self.source_errors.clear();
        let ctx = ctx.clone();
        self.check = Some(pull_check::spawn(self.db_path.clone(), self.logins.clone(), targets, move || ctx.request_repaint()));
    }

    /// Asks which MangaUpdates series a followed manga's chapters come
    /// from: one `new`ly followed, or to change the one it has.
    pub fn pick_manga(&mut self, key: SeriesKey, new: bool) {
        if !self.awaiting_pick(&key) {
            self.to_pick.push_back((key, new));
        }
    }

    /// Whether a manga's MangaUpdates series is being chosen.
    pub(super) fn awaiting_pick(&self, key: &SeriesKey) -> bool {
        self.to_pick.iter().any(|(k, _)| k == key)
            || self.picker.as_ref().is_some_and(|p| &p.key == key)
            || self.chosen.as_ref().is_some_and(|(k, _)| k == key)
    }

    /// Shows the MangaUpdates picker for the next manga waiting, saves
    /// what's chosen when no check is running, then checks what was left.
    pub(super) fn pick(&mut self, ctx: &egui::Context, db: &Database) -> Option<PullListOutcome> {
        if self.picker.is_none()
            && let Some((key, new)) = self.to_pick.pop_front()
        {
            let current = self.follows.iter().find(|f| f.key == key).and_then(|f| f.manga.mangaupdates);
            self.picker = Some(MangaPicker::new(key, current, new, ctx));
        }
        if let Some(picker) = &mut self.picker
            && let Some(done) = picker.show(ctx)
        {
            let key = picker.key.clone();
            self.picker = None;
            if let PickerOutcome::Chose(series) = done {
                self.chosen = Some((key, series));
            }
            self.check_after_picking = true;
        }
        let mut outcome = None;
        if self.check.is_none()
            && let Some((key, series)) = self.chosen.take()
        {
            let saved = db.choose_mangaupdates(&key, series.id, &series.url, &series.title).and_then(|()| self.reload(db));
            if let Err(e) = saved {
                self.error = Some(format!("{e:#}"));
            }
            outcome = Some(PullListOutcome::Changed);
        }
        if self.check_after_picking && self.check.is_none() && self.picker.is_none() && self.to_pick.is_empty() && self.chosen.is_none() {
            self.check_after_picking = false;
            self.start_check(ctx, true);
        }
        outcome
    }

    /// Tagged comics in a series, newest first.
    pub(super) fn tagged_comics(&self, key: &SeriesKey) -> Vec<PathBuf> {
        let mut comics: Vec<&ComicRecord> =
            self.comics.iter().filter(|c| c.meta.has_info && SeriesKey::of(c).as_ref() == Some(key)).collect();
        comics.sort_by_key(|c| std::cmp::Reverse((c.meta.year, c.meta.month)));
        comics.into_iter().map(|c| c.path.clone()).collect()
    }

    /// Takes in what a running check has found. Called every frame, shown
    /// or not. True if the stored issues changed.
    pub fn poll(&mut self, db: &Database) -> bool {
        let Some(check) = &self.check else { return false };
        let mut changed = false;
        let mut finished = false;
        while let Ok(event) = check.events.try_recv() {
            match event {
                CheckEvent::Progress { done, total, current } => {
                    self.progress = Some((done, total, current));
                    changed = true;
                }
                CheckEvent::SourceFailed { source, error, stopped } => {
                    let note = if stopped { format!(" Skipped {source} for the rest of this check.") } else { String::new() };
                    self.source_errors.insert(source, format!("{error}.{note}"));
                }
                CheckEvent::Failed { key, error } => {
                    self.failures.insert(key, error);
                }
                CheckEvent::Finished { error } => {
                    self.error = error;
                    finished = true;
                }
            }
        }
        if finished {
            self.check = None;
            self.progress = None;
        }
        if changed || finished {
            if let Err(e) = self.reload(db) {
                self.error = Some(format!("{e:#}"));
            }
            return true;
        }
        false
    }


}
