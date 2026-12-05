//! The Pull List view: new and upcoming issues of followed series, from
//! ComicVine and Metron, and new chapters of followed manga, from
//! MangaUpdates and Suwayomi; and choosing which series to follow. It takes the
//! place of the comics while it's shown, and lives on while the library is
//! shown instead, so a check carries on in the background.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use egui::{Align2, FontId, RichText, Sense, Vec2, vec2};

use super::manga_picker::{MangaPicker, PickerOutcome};
use super::widgets::{loading, paint_badge, search_field, section};
use crate::comicvine::ListedIssue;
use crate::library::pull_check::{self, CheckEvent, CheckHandle, Logins, Target};
use crate::library::pull_list::{
    self, Follow, Following, Listings, Owned, Report, SeriesKey, SeriesReport, Suggestion, chapter_value,
};
use crate::library::{ComicRecord, Database, LibraryKind, Root};
use crate::mangaupdates;
use crate::theme;
use crate::thumbnails::Thumbnails;
use crate::util::{format_day, format_month, natural_cmp, now_secs, today};

/// An issue's cover in New Issues and Coming Soon.
const ISSUE_COVER: Vec2 = vec2(120.0, 180.0);
/// A followed series' cover, beside where the library is up to with it.
const SERIES_COVER: Vec2 = vec2(96.0, 144.0);
/// The narrowest a followed series' card gets; they widen to fill a row.
const SERIES_CARD_MIN_WIDTH: f32 = 340.0;
const CARD_GAP: f32 = 14.0;

/// Checked longer ago than this, the list is checked again when shown.
const STALE_AFTER_SECS: i64 = 12 * 3600;
/// Series with an issue cover-dated this recently are suggested.
const SUGGEST_MONTHS: i32 = 6;

pub enum PullListOutcome {
    /// There's no ComicVine API key yet.
    OpenSettings,
    /// The follows or stored issues changed, e.g. for the sidebar's count.
    Changed,
    /// Show this comic in the library.
    Show(PathBuf),
}

/// Choosing which series to follow.
struct Choosing {
    picked: HashSet<SeriesKey>,
    filter: String,
}

pub struct PullListView {
    db_path: PathBuf,
    logins: Logins,
    comics: Vec<ComicRecord>,
    roots: Vec<Root>,
    /// Every series in comic folders: those still coming out, then the rest.
    series: Vec<Suggestion>,
    /// Every series in manga folders, by name.
    manga_series: Vec<Suggestion>,
    /// The series that are manga.
    manga: HashSet<SeriesKey>,
    owned: HashMap<SeriesKey, Owned>,
    /// The comics in each series, as indices into `comics`.
    by_series: HashMap<SeriesKey, Vec<usize>>,
    follows: Vec<Follow>,
    listings: Listings,
    /// The last thing that went wrong with each source other than
    /// ComicVine in a check.
    source_errors: BTreeMap<&'static str, String>,
    report: Report,
    today: String,
    check: Option<CheckHandle>,
    progress: Option<(usize, usize, String)>,
    failures: HashMap<SeriesKey, String>,
    error: Option<String>,
    choosing: Option<Choosing>,
    /// Manga waiting to have their MangaUpdates series chosen, and whether
    /// each was just followed. They aren't checked until then.
    to_pick: VecDeque<(SeriesKey, bool)>,
    picker: Option<MangaPicker>,
    /// A MangaUpdates series chosen while a check was running, saved once
    /// it finishes so the check doesn't write over it.
    chosen: Option<(SeriesKey, mangaupdates::Series)>,
    /// Series followed while choosing were left to check afterwards.
    check_after_picking: bool,
}

impl PullListView {
    #[allow(clippy::too_many_arguments)]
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

    fn reload(&mut self, db: &Database) -> anyhow::Result<()> {
        self.follows = db.follows()?;
        self.listings = db.listings()?;
        // The app may have been open since yesterday.
        self.today = today();
        self.report = pull_list::report(&self.follows, &self.listings, &self.owned, &self.manga, &self.today);
        Ok(())
    }

    /// Whether any followed series is a comic, which needs ComicVine.
    fn follows_comics(&self) -> bool {
        self.follows.iter().any(|f| !self.manga.contains(&f.key))
    }

    /// Checks every followed series, or only those never checked.
    fn start_check(&mut self, ctx: &egui::Context, only_unchecked: bool) {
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
    fn awaiting_pick(&self, key: &SeriesKey) -> bool {
        self.to_pick.iter().any(|(k, _)| k == key)
            || self.picker.as_ref().is_some_and(|p| &p.key == key)
            || self.chosen.as_ref().is_some_and(|(k, _)| k == key)
    }

    /// Shows the MangaUpdates picker for the next manga waiting, saves
    /// what's chosen when no check is running, then checks what was left.
    fn pick(&mut self, ctx: &egui::Context, db: &Database) -> Option<PullListOutcome> {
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
    fn tagged_comics(&self, key: &SeriesKey) -> Vec<PathBuf> {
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

    /// Draws the view into the space the comics usually take.
    pub fn show(&mut self, ui: &mut egui::Ui, db: &Database, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        let picked = self.pick(&ui.ctx().clone(), db);
        let shown = if self.choosing.is_some() { self.choose(ui, db) } else { self.list(ui, thumbnails) };
        shown.or(picked)
    }

    // ----- the list -----

    fn list(&mut self, ui: &mut egui::Ui, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        let mut outcome = None;
        let checking = self.check.is_some();
        let (mut choose, mut check_now, mut stop) = (false, false, false);
        ui.horizontal(|ui| {
            ui.heading("Pull List");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                choose = ui.button("Choose Series…").on_hover_text("Pick which series to follow").clicked();
                if checking {
                    stop = ui.button("Stop").clicked();
                } else {
                    check_now = ui.button("Check Now").on_hover_text("Look for new issues and chapters of the series you follow").clicked();
                }
            });
        });
        ui.weak(self.summary());
        if choose {
            let picked = self.follows.iter().map(|f| f.key.clone()).collect();
            self.choosing = Some(Choosing { picked, filter: String::new() });
        }
        if stop && let Some(check) = &self.check {
            check.stop();
        }
        if check_now {
            self.start_check(ui.ctx(), false);
        }

        if self.check.is_some() {
            let text = match &self.progress {
                Some((done, total, current)) if !current.is_empty() => format!("Checking {current}… {} of {total}", done + 1),
                _ => "Checking…".to_owned(),
            };
            loading(ui, &text);
        }
        if self.logins.comicvine_key.is_empty() && self.follows_comics() {
            ui.horizontal(|ui| {
                ui.colored_label(theme::palette().neutral, "New comics come from ComicVine, which needs an API key.");
                if ui.button("Settings…").clicked() {
                    outcome = Some(PullListOutcome::OpenSettings);
                }
            });
        }
        for (source, error) in &self.source_errors {
            ui.colored_label(theme::palette().neutral, format!("{source}: {error}"));
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(2.0);
        ui.separator();
        let mut pick = None;
        let shown = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.list_body(ui, thumbnails, &mut pick));
        if let Some(key) = pick {
            self.pick_manga(key, false);
        }
        outcome.or(shown.inner)
    }

    /// "Following 24 series, checked 2 hours ago. 3 new issues, 12 new
    /// chapters, 5 coming soon."
    fn summary(&self) -> String {
        let mut text = format!("Following {} series", self.follows.len());
        let checked = self.follows.iter().filter_map(|f| f.checked).min();
        match checked.filter(|_| self.report.unchecked.is_empty()) {
            Some(checked) => text += &format!(", checked {}.", ago(now_secs() - checked)),
            None => text += ".",
        }
        let count = |manga: bool| self.report.series.iter().filter(|s| s.manga == manga).map(|s| s.new_count).sum::<usize>();
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        match count(false) {
            0 => {}
            n => parts.push(plural(n, "new issue", "new issues")),
        }
        match count(true) {
            0 => {}
            n => parts.push(plural(n, "new chapter", "new chapters")),
        }
        match self.report.upcoming.len() {
            0 => {}
            n => parts.push(format!("{n} coming soon")),
        }
        if !parts.is_empty() {
            text += &format!(" {}.", parts.join(", "));
        }
        text
    }

    /// `pick` is set to a manga whose MangaUpdates series is to be chosen.
    fn list_body(&self, ui: &mut egui::Ui, thumbnails: &mut Thumbnails, pick: &mut Option<SeriesKey>) -> Option<PullListOutcome> {
        let mut outcome = None;
        let palette = theme::palette();
        let report = &self.report;

        // Every new issue, each series' together, oldest first.
        let new: Vec<(&SeriesKey, &ListedIssue)> =
            report.series.iter().filter(|s| !s.manga).flat_map(|s| s.new.iter().map(move |issue| (&s.key, issue))).collect();
        if !new.is_empty() {
            section(ui, &format!("New issues ({})", new.len()));
            card_rows(ui, |ui| {
                for (key, issue) in new {
                    issue_card(ui, key, issue);
                }
            });
        }

        // A manga's new chapters together, as there can be dozens.
        let manga: Vec<_> = report.series.iter().filter(|s| s.manga && !s.new.is_empty()).collect();
        if !manga.is_empty() {
            let chapters: usize = manga.iter().map(|s| s.new_count).sum();
            section(ui, &format!("New chapters ({chapters})"));
            card_rows(ui, |ui| {
                for series in manga {
                    chapters_card(ui, series);
                }
            });
        }

        if !report.upcoming.is_empty() {
            section(ui, &format!("Coming soon ({})", report.upcoming.len()));
            card_rows(ui, |ui| {
                for (key, issue) in &report.upcoming {
                    issue_card(ui, key, issue);
                }
            });
        }

        let gaps: Vec<_> = report.series.iter().filter(|s| !s.manga && !s.missing.is_empty()).collect();
        if !gaps.is_empty() {
            section(ui, "Gaps");
            for series in gaps {
                ui.horizontal_wrapped(|ui| {
                    ui.label(series.key.label());
                    ui.weak(format!("is missing {}", numbers(&series.missing)));
                });
            }
        }

        if !self.failures.is_empty() {
            section(ui, "Couldn't check");
            let mut failures: Vec<_> = self.failures.iter().collect();
            failures.sort();
            for (key, error) in failures {
                ui.horizontal_wrapped(|ui| {
                    ui.label(key.label());
                    ui.colored_label(palette.negative, error);
                });
            }
        }

        if !report.following.is_empty() {
            section(ui, &format!("Following ({})", report.following.len()));
            ui.add_space(4.0);
            // As many columns as fit, each as wide as an equal share.
            let width = ui.available_width();
            let columns = (((width + CARD_GAP) / (SERIES_CARD_MIN_WIDTH + CARD_GAP)).floor() as usize).max(1);
            let card_width = ((width - CARD_GAP * (columns - 1) as f32) / columns as f32).floor();
            for row in report.following.chunks(columns) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = CARD_GAP;
                    for following in row {
                        if let Some(o) = self.series_card(ui, following, card_width, thumbnails, pick) {
                            outcome = Some(o);
                        }
                    }
                });
                ui.add_space(CARD_GAP);
            }
        }
        if self.follows.is_empty() {
            ui.add_space(8.0);
            ui.label("You're not following any series yet. Choose Series… to pick some.");
        }
        outcome
    }

    /// The newest comic the library has of a followed series: the one that
    /// is the newest issue on ComicVine it has, else the latest dated.
    fn newest_comic(&self, following: &Following) -> Option<&ComicRecord> {
        let comics = self.by_series.get(&following.key)?.iter().map(|&i| &self.comics[i]);
        if following.manga {
            // The highest numbered chapter: a manga's dates are when it was downloaded.
            return comics.filter_map(|c| Some((chapter_value(&c.meta.number)?, c))).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, c)| c);
        }
        if let Some(issue) = &following.newest_owned
            && let Some(comic) = comics.clone().find(|c| pull_list::is_issue(c, issue))
        {
            return Some(comic);
        }
        let number = |c: &ComicRecord| c.meta.number.trim().parse::<f64>().ok().map(|n| (n * 1000.0) as i64);
        comics.max_by_key(|c| (c.meta.year, c.meta.month, number(c)))
    }

    /// A followed series: its cover beside its name and where the library
    /// is up to, with every new, upcoming and missing issue. The cover is of
    /// the newest issue out: from the library if it's there, else from
    /// ComicVine. Clicking it shows the newest comic in the library. A
    /// manga's says which MangaUpdates series it follows, and right-clicking
    /// it sets `pick` to choose another.
    fn series_card(
        &self,
        ui: &mut egui::Ui,
        following: &Following,
        width: f32,
        thumbnails: &mut Thumbnails,
        pick: &mut Option<SeriesKey>,
    ) -> Option<PullListOutcome> {
        let newest_comic = self.newest_comic(following);
        let missing_newest = following.newest_out.as_ref().filter(|out| following.newest_owned.as_ref().is_none_or(|o| o.id != out.id));
        let failed = self.failures.contains_key(&following.key);
        let (headline, color, mut details) = following_status(following, failed, &self.today);
        let follow = self.follows.iter().find(|f| f.key == following.key);
        let manga = following.manga.then(|| follow.map(|f| &f.manga)).flatten();
        if let Some(manga) = manga {
            match (manga.mangaupdates, manga.mangaupdates_title.as_str()) {
                (Some(0), _) => details.push("Not found on MangaUpdates".to_owned()),
                (Some(_), "") | (None, _) => {}
                (Some(_), title) => details.push(format!("MangaUpdates: {title}")),
            }
        }

        let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
        let margin = 10.0;
        let frame = egui::Frame::new().stroke(stroke).corner_radius(6.0).inner_margin(margin);
        // Filled in once it's known whether the card is hovered.
        let background = ui.painter().add(egui::Shape::Noop);
        let card = frame.show(ui, |ui| {
            ui.set_width(width - 2.0 * (margin + stroke.width));
            ui.set_min_height(SERIES_COVER.y);
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(SERIES_COVER, Sense::hover());
                let image = match (missing_newest.and_then(ListedIssue::cover_url), newest_comic) {
                    (Some(url), _) => Some(egui::Image::new(url.to_owned())),
                    (None, Some(comic)) => thumbnails.get(comic).map(egui::Image::from_texture),
                    (None, None) => None,
                };
                let cover = paint_cover(ui, rect, image, "");
                if !following.new.is_empty() {
                    let palette = theme::palette();
                    let font = egui::TextStyle::Small.resolve(ui.style());
                    let text = format!("{} new", following.new.len());
                    paint_badge(ui.painter(), cover.left_top() + vec2(5.0, 5.0), Align2::LEFT_TOP, &text, font, palette.selection_fg, palette.selection_bg);
                }
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(RichText::new(following.key.label()).family(theme::bold())).selectable(false));
                    let headline = RichText::new(headline);
                    let headline = match color {
                        Some(color) => headline.color(color),
                        None => headline.weak(),
                    };
                    ui.add(egui::Label::new(headline).selectable(false));
                    ui.add_space(2.0);
                    for detail in details {
                        ui.add(egui::Label::new(RichText::new(detail).small()).selectable(false));
                    }
                });
            });
        });

        let rect = card.response.rect;
        let sense = if newest_comic.is_some() { Sense::click() } else { Sense::hover() };
        let response = ui.interact(rect, ui.id().with(("pull_card", &following.key)), sense);
        if response.hovered() && newest_comic.is_some() {
            let fill = ui.visuals().widgets.hovered.weak_bg_fill;
            ui.painter().set(background, egui::epaint::RectShape::filled(rect, 6.0, fill));
        }
        if manga.is_some() {
            response.context_menu(|ui| {
                if ui.button("Choose MangaUpdates Series…").clicked() {
                    *pick = Some(following.key.clone());
                    ui.close();
                }
            });
        }
        let mut hover = following.key.label();
        if manga.is_some() {
            hover += "\nRight-click to choose which MangaUpdates series it follows";
        }
        if let Some(newest) = missing_newest.filter(|i| i.cover_url().is_some()) {
            hover += &format!("\nCover of #{}, which you don't have yet", newest.issue_number);
        }
        match newest_comic {
            Some(comic) => {
                let what = if following.manga { "chapter" } else { "comic" };
                hover += &format!("\nClick to show its newest {what} in the library");
                response.on_hover_text(hover).clicked().then(|| PullListOutcome::Show(comic.path.clone()))
            }
            None => {
                response.on_hover_text(hover);
                None
            }
        }
    }

    // ----- choosing series -----

    fn choose(&mut self, ui: &mut egui::Ui, db: &Database) -> Option<PullListOutcome> {
        let Some(choosing) = &mut self.choosing else { return None };
        let first_time = self.follows.is_empty();
        ui.heading(if first_time { "Pull List: Choose Series to Follow" } else { "Pull List: Choose Series" });
        if first_time {
            ui.label(
                "Pick the series you're reading. Those with an issue from the last six months are ticked; \
                 untick any you've stopped reading.",
            );
        } else {
            ui.label("Tick the series to follow.");
        }
        ui.add_space(4.0);

        let needle = choosing.filter.trim().to_lowercase();
        let since = recent_since();
        let matching = |s: &&Suggestion| needle.is_empty() || s.key.series.to_lowercase().contains(&needle);
        let comics: Vec<&Suggestion> = self.series.iter().filter(matching).collect();
        let manga: Vec<&Suggestion> = self.manga_series.iter().filter(matching).collect();
        let shown: Vec<&Suggestion> = comics.iter().chain(&manga).copied().collect();
        ui.horizontal(|ui| {
            search_field(ui, &mut choosing.filter, "pull_list_filter", "Filter series…", 240.0);
            let scope = if needle.is_empty() { "every series" } else { "the series shown" };
            if ui.button("Tick All").on_hover_text(format!("Tick {scope}")).clicked() {
                choosing.picked.extend(shown.iter().map(|s| s.key.clone()));
            }
            if ui.button("Untick All").on_hover_text(format!("Untick {scope}")).clicked() {
                for series in &shown {
                    choosing.picked.remove(&series.key);
                }
            }
            ui.weak(format!("{} ticked", choosing.picked.len()));
        });
        ui.separator();

        // Comics in two groups, then manga, each under a heading.
        let recent = comics.iter().filter(|s| s.latest >= since).count();
        let mut rows: Vec<Row> = Vec::with_capacity(shown.len() + 3);
        if recent > 0 {
            rows.push(Row::Heading(format!("Issue in the last six months ({recent})")));
        }
        rows.extend(comics[..recent].iter().map(|s| Row::Series(s)));
        if recent < comics.len() {
            rows.push(Row::Heading(format!("Older ({})", comics.len() - recent)));
        }
        rows.extend(comics[recent..].iter().map(|s| Row::Series(s)));
        if !manga.is_empty() {
            rows.push(Row::Heading(format!("Manga ({})", manga.len())));
        }
        rows.extend(manga.iter().map(|s| Row::Series(s)));

        let row_height = ui.spacing().interact_size.y.max(ui.text_style_height(&egui::TextStyle::Body));
        let list_height = (ui.available_height() - 48.0).max(120.0);
        egui::ScrollArea::vertical().max_height(list_height).auto_shrink(false).show_rows(
            ui,
            row_height,
            rows.len(),
            |ui, range| {
                for row in &rows[range] {
                    let series = match row {
                        Row::Heading(text) => {
                            let left = egui::Layout::left_to_right(egui::Align::Center);
                            ui.allocate_ui_with_layout(vec2(ui.available_width(), row_height), left, |ui| {
                                ui.label(RichText::new(text.to_uppercase()).small().family(theme::bold()).weak());
                            });
                            continue;
                        }
                        Row::Series(series) => series,
                    };
                    ui.horizontal(|ui| {
                        let mut ticked = choosing.picked.contains(&series.key);
                        if ui.checkbox(&mut ticked, series.key.label()).changed() {
                            if ticked {
                                choosing.picked.insert(series.key.clone());
                            } else {
                                choosing.picked.remove(&series.key);
                            }
                        }
                        let comics = if series.comics == 1 { "1 comic".to_owned() } else { format!("{} comics", series.comics) };
                        let mut details = match series.publisher.as_str() {
                            "" => comics,
                            publisher => format!("{publisher}, {comics}"),
                        };
                        if series.latest.0 > 0 {
                            details += &format!(", newest {}", format_month(series.latest.0, series.latest.1));
                        }
                        let text = RichText::new(details).small();
                        if series.latest >= since { ui.label(text) } else { ui.weak(text) };
                    });
                }
            },
        );
        ui.separator();

        let mut outcome = None;
        let (mut done, mut cancel) = (false, false);
        let count = choosing.picked.len();
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if first_time { format!("Follow {count} Series") } else { "Save".to_owned() };
                done = ui.add_enabled(!first_time || count > 0, egui::Button::new(label)).clicked();
                cancel = !first_time && ui.button("Cancel").clicked();
            });
        });
        if cancel {
            self.choosing = None;
        }
        if done && let Some(choosing) = self.choosing.take() {
            let result = self.save_follows(db, &choosing.picked);
            if let Err(e) = result {
                self.error = Some(format!("{e:#}"));
            }
            self.start_check(ui.ctx(), true);
            outcome = Some(PullListOutcome::Changed);
        }
        outcome
    }

    fn save_follows(&mut self, db: &Database, picked: &HashSet<SeriesKey>) -> anyhow::Result<()> {
        let followed: HashSet<SeriesKey> = self.follows.iter().map(|f| f.key.clone()).collect();
        let mut added: Vec<&SeriesKey> = picked.difference(&followed).collect();
        added.sort();
        for key in added {
            db.follow(key)?;
            if self.manga.contains(key) {
                self.pick_manga(key.clone(), true);
            }
        }
        for key in followed.difference(picked) {
            db.unfollow(key)?;
            self.failures.remove(key);
        }
        self.reload(db)
    }
}

/// A line in the list of series to choose from.
enum Row<'a> {
    Heading(String),
    Series(&'a Suggestion),
}

/// Every series in folders of `kind`: those still coming out first, as
/// suggestions are, then the rest; each by name.
fn followable_series(comics: &[ComicRecord], roots: &[Root], kind: LibraryKind) -> Vec<Suggestion> {
    let mut series = pull_list::suggestions(comics, roots, kind, &HashSet::new(), (0, 0));
    let since = recent_since();
    let split = series.iter().position(|s| s.latest < since).unwrap_or(series.len());
    let by_name = |a: &Suggestion, b: &Suggestion| natural_cmp(&a.key.series.to_lowercase(), &b.key.series.to_lowercase());
    series[..split].sort_by(by_name);
    series[split..].sort_by(by_name);
    series
}

/// Cards in rows that wrap, top-aligned: a name on two lines makes its
/// card taller.
fn card_rows(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    let rows = egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true);
    ui.with_layout(rows, |ui| {
        ui.spacing_mut().item_spacing = vec2(CARD_GAP, CARD_GAP);
        add(ui);
    });
}

/// An issue as its cover, series and number, release date and (from
/// Metron) price.
/// Clicking it opens its ComicVine page.
fn issue_card(ui: &mut egui::Ui, key: &SeriesKey, issue: &ListedIssue) {
    let title = format!("{} #{}", key.label(), issue.issue_number);
    let date = match release(issue) {
        Some(date) => format!("Out {}", format_day(&date)),
        None => "Date not announced".to_owned(),
    };
    let name = issue.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let hover = match name {
        Some(name) => format!("{title}: {name}"),
        None => title.clone(),
    };
    let mut lines = vec![date];
    if let Some(price) = &issue.price {
        lines.push(price.clone());
    }
    let card = Card { title, lines, extra: name, placeholder: format!("#{}", issue.issue_number), hover };
    cover_card(ui, &card, issue.cover_url(), &issue.site_detail_url);
}

/// A manga's new chapters as one card: its cover, name, which chapters and
/// when the latest came out. Clicking it opens the manga in Suwayomi, or
/// on MangaUpdates.
fn chapters_card(ui: &mut egui::Ui, series: &SeriesReport) {
    let key = &series.key;
    let (Some(first), Some(last)) = (series.new.first(), series.new.last()) else { return };
    let range = series.new_range.clone();
    let count = if series.new_count == 1 { "1 new chapter".to_owned() } else { format!("{} new chapters", series.new_count) };
    let mut lines = vec![range.clone(), count];
    if let Some(date) = release(last) {
        lines.push(format!("Latest out {}", format_day(&date)));
    }
    let mut hover = format!("{}: {range}", key.label());
    if let Some(from) = last.name.as_deref().filter(|n| !n.is_empty()) {
        hover += &format!("\nFrom {from}");
    }
    let card = Card { title: key.label(), lines, extra: None, placeholder: format!("#{}", first.issue_number), hover };
    cover_card(ui, &card, last.cover_url(), &last.site_detail_url);
}

/// What a cover card says.
struct Card<'a> {
    /// In bold under the cover.
    title: String,
    /// Small lines under that.
    lines: Vec<String>,
    /// A last line, cut short if it's long.
    extra: Option<&'a str>,
    /// On the blank shown if there's no cover.
    placeholder: String,
    hover: String,
}

/// A cover with a title and lines under it. Clicking it opens `link`.
fn cover_card(ui: &mut egui::Ui, card: &Card<'_>, cover: Option<&str>, link: &str) {
    // Room for the title and at least three lines.
    let rows = (card.lines.len() + usize::from(card.extra.is_some())).max(3);
    let height = ISSUE_COVER.y + 30.0 + 14.0 * rows as f32;
    ui.allocate_ui_with_layout(vec2(ISSUE_COVER.x, height), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(ISSUE_COVER.x);
        let link = (!link.is_empty()).then_some(link);
        let sense = if link.is_some() { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(ISSUE_COVER, sense);
        if response.hovered() && link.is_some() {
            ui.painter().rect_filled(rect.expand(4.0), 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let image = cover.map(|url| egui::Image::new(url.to_owned()));
        paint_cover(ui, rect, image, &card.placeholder);

        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(&card.title).family(theme::bold())).selectable(false));
        for line in &card.lines {
            ui.add(egui::Label::new(RichText::new(line).small().weak()).selectable(false));
        }
        if let Some(extra) = card.extra {
            ui.add(egui::Label::new(RichText::new(extra).small().weak()).truncate());
        }

        match link {
            Some(url) => {
                let hover = format!("{}\nClick to open it {}", card.hover, site_name(url));
                if response.on_hover_text(hover).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
            }
            None => {
                response.on_hover_text(&card.hover);
            }
        }
    });
}

/// Where a link goes, for "Click to open it …".
fn site_name(url: &str) -> &'static str {
    if url.contains("comicvine.gamespot.com") {
        "on ComicVine"
    } else if url.contains("mangaupdates.com") {
        "on MangaUpdates"
    } else {
        "in Suwayomi"
    }
}

/// Paints a cover fitted inside `rect`, sitting on its bottom like the
/// library's covers, whatever size the picture is. Without a picture, a
/// blank with `placeholder` on it. Returns where it was painted.
fn paint_cover(ui: &egui::Ui, rect: egui::Rect, image: Option<egui::Image>, placeholder: &str) -> egui::Rect {
    let image = image.map(|image| image.fit_to_exact_size(rect.size()).maintain_aspect_ratio(true));
    let size = image.as_ref().and_then(|image| image.load_and_calc_size(ui, rect.size()));
    match image.zip(size) {
        Some((image, size)) => {
            let cover = egui::Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, rect.bottom() - size.y), size);
            image.corner_radius(3.0).paint_at(ui, cover);
            cover
        }
        None => {
            let cover = rect.shrink(6.0);
            ui.painter().rect_filled(cover, 3.0, ui.visuals().faint_bg_color);
            if !placeholder.is_empty() {
                let color = ui.visuals().weak_text_color();
                ui.painter().text(cover.center(), Align2::CENTER_CENTER, placeholder, FontId::proportional(18.0), color);
            }
            cover
        }
    }
}

/// When an issue goes on sale: its store date, else its cover date.
fn release(issue: &ListedIssue) -> Option<String> {
    issue.store_date.clone().or(issue.cover_date.clone())
}

/// Where the library is up to with a followed series: a headline, its
/// colour if it needs attention, and lines of detail: every new issue (or
/// the newest out), every one announced, any gaps, and how long it's been
/// since the last if nothing is announced.
fn following_status(following: &Following, failed: bool, today: &str) -> (String, Option<egui::Color32>, Vec<String>) {
    let palette = theme::palette();
    if failed {
        return ("Couldn't be checked".to_owned(), Some(palette.negative), Vec::new());
    }
    if !following.checked {
        return ("Not checked yet".to_owned(), None, Vec::new());
    }
    let dated = |issue: &ListedIssue| match release(issue).as_deref().map(format_day) {
        Some(date) => format!("#{}, {date}", issue.issue_number),
        // A manga's chapters come out without being announced first.
        None if following.manga => format!("#{}", issue.issue_number),
        None => format!("#{}, date not announced", issue.issue_number),
    };
    let ended = matches!(following.status.as_str(), "Completed" | "Cancelled");
    let mut details = Vec::new();

    let Some(newest) = &following.newest_out else {
        for (i, issue) in following.upcoming.iter().enumerate() {
            details.push(format!("{} {}", if i == 0 { "Next:" } else { "Then:" }, dated(issue)));
        }
        return ("Nothing out yet".to_owned(), None, details);
    };
    let (one, many) = if following.manga { ("chapter", "chapters") } else { ("issue", "issues") };
    let (headline, color) = match (following.new_count, &following.newest_owned) {
        (0, _) if ended => (following.status.clone(), None),
        (0, _) if following.status == "Hiatus" => ("On hiatus".to_owned(), None),
        (0, Some(_)) => ("Up to date".to_owned(), Some(palette.positive)),
        (0, None) => (format!("None of its recent {many}"), None),
        (1, _) => (format!("1 new {one}"), Some(palette.neutral)),
        (n, _) => (format!("{n} new {many}"), Some(palette.neutral)),
    };

    if following.new.is_empty() {
        details.push(format!("Latest: {}", dated(newest)));
    } else if following.manga {
        details.push(format!("New: {}", following.new_range));
    } else {
        details.push(format!("New: {}", numbers(&following.new)));
    }
    for (i, issue) in following.upcoming.iter().enumerate() {
        details.push(format!("{} {}", if i == 0 { "Next:" } else { "Then:" }, dated(issue)));
    }
    if !following.missing.is_empty() {
        details.push(format!("Missing: {}", numbers(&following.missing)));
    }
    if let Some(note) = &following.note {
        details.push(note.clone());
    }
    if following.upcoming.is_empty() && !ended && release(newest).is_some_and(|date| overdue(&date, today)) {
        // Nothing announced, and longer than a monthly series takes.
        let since = release(newest).and_then(|date| {
            let mut parts = date.split('-');
            Some(format_month(parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        });
        details.push(format!("Nothing new since {}", since.unwrap_or_default()));
        if following.status.is_empty() {
            details.push("May have ended".to_owned());
        }
    }
    (headline, color, details)
}

/// Series this long without a new issue may have ended.
const OVERDUE_DAYS: i64 = 90;

/// Whether `date` (`YYYY-MM-DD`) is more than `OVERDUE_DAYS` before `today`.
fn overdue(date: &str, today: &str) -> bool {
    let parse = |d: &str| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok();
    parse(date).zip(parse(today)).is_some_and(|(date, today)| (today - date).num_days() > OVERDUE_DAYS)
}

/// The comics in each series, as indices into `comics`.
fn comics_by_series(comics: &[ComicRecord]) -> HashMap<SeriesKey, Vec<usize>> {
    let mut by_series: HashMap<SeriesKey, Vec<usize>> = HashMap::new();
    for (i, comic) in comics.iter().enumerate() {
        if let Some(key) = SeriesKey::of(comic) {
            by_series.entry(key).or_default().push(i);
        }
    }
    by_series
}

/// "#3, #5 and #8".
fn numbers(issues: &[ListedIssue]) -> String {
    let numbers: Vec<String> = issues.iter().map(|i| format!("#{}", i.issue_number)).collect();
    match numbers.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The (year, month) from which series count as still coming out.
fn recent_since() -> (i32, i32) {
    use chrono::Datelike;
    let now = chrono::Local::now();
    pull_list::months_before((now.year(), now.month() as i32), SUGGEST_MONTHS)
}

/// "just now", "5 minutes ago", "3 hours ago", "2 days ago".
fn ago(secs: i64) -> String {
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match secs {
        ..60 => "just now".to_owned(),
        60..3600 => plural(secs / 60, "minute"),
        3600..86_400 => plural(secs / 3600, "hour"),
        _ => plural(secs / 86_400, "day"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_issue_numbers() {
        let issue = |n: &str| ListedIssue {
            id: 0,
            issue_number: n.into(),
            name: None,
            cover_date: None,
            store_date: None,
            site_detail_url: String::new(),
            image: None,
            foc_date: None,
            price: None,
        };
        assert_eq!(numbers(&[issue("3")]), "#3");
        assert_eq!(numbers(&[issue("3"), issue("5"), issue("8")]), "#3, #5 and #8");
    }

    fn listed(number: &str, store: &str) -> ListedIssue {
        ListedIssue {
            id: number.parse().unwrap(),
            issue_number: number.into(),
            name: None,
            cover_date: Some(store.into()),
            store_date: Some(store.into()),
            site_detail_url: String::new(),
            image: None,
            foc_date: None,
            price: None,
        }
    }

    fn following(newest: &str, status: &str, upcoming: Vec<ListedIssue>) -> Following {
        Following {
            key: SeriesKey { series: "X".into() },
            checked: true,
            newest_owned: Some(listed("5", newest)),
            newest_out: Some(listed("5", newest)),
            new: Vec::new(),
            new_count: 0,
            new_range: String::new(),
            upcoming,
            missing: Vec::new(),
            status: status.into(),
            manga: false,
            note: None,
        }
    }

    #[test]
    fn describes_where_a_series_is_up_to() {
        let today = "2026-12-05";
        let (headline, _, details) = following_status(&following("2026-11-04", "", vec![]), false, today);
        assert_eq!((headline.as_str(), details.len()), ("Up to date", 1));

        // Every issue announced, not just the next.
        let upcoming = vec![listed("6", "2026-12-30"), listed("7", "2027-01-27")];
        let (_, _, details) = following_status(&following("2026-11-04", "Ongoing", upcoming), false, today);
        assert!(details[1].starts_with("Next: #6"), "{details:?}");
        assert!(details[2].starts_with("Then: #7"), "{details:?}");

        // Every new issue, not just the newest, and any gaps.
        let mut behind = following("2026-11-04", "Ongoing", vec![]);
        behind.newest_owned = Some(listed("3", "2026-09-02"));
        behind.new = vec![listed("4", "2026-10-07"), listed("5", "2026-11-04")];
        behind.new_count = 2;
        behind.missing = vec![listed("2", "2026-08-05")];
        let (headline, _, details) = following_status(&behind, false, today);
        assert_eq!(headline, "2 new issues");
        assert_eq!(details, ["New: #4 and #5", "Missing: #2"]);

        // Months without an issue: without Metron, it may have ended.
        let (_, _, details) = following_status(&following("2026-07-01", "", vec![]), false, today);
        assert!(details[1].starts_with("Nothing new since"), "{details:?}");
        assert_eq!(details[2], "May have ended");
        let (_, _, details) = following_status(&following("2026-07-01", "Ongoing", vec![]), false, today);
        assert_eq!(details.len(), 2, "Metron says it's still going: {details:?}");

        let (headline, color, details) = following_status(&following("2026-07-01", "Completed", vec![]), false, today);
        assert_eq!((headline.as_str(), color, details.len()), ("Completed", None, 1));
        let (headline, ..) = following_status(&following("2026-07-01", "Hiatus", vec![]), false, today);
        assert_eq!(headline, "On hiatus");
    }

    #[test]
    fn says_how_long_ago() {
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(7200), "2 hours ago");
        assert_eq!(ago(3 * 86_400 + 5), "3 days ago");
    }
}
