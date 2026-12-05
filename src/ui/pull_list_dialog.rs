//! The Pull List window: new and upcoming issues of followed series, from
//! ComicVine, and choosing which series to follow. It isn't modal, so the
//! library stays usable while a check runs.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use egui::{RichText, Sense, Vec2, vec2};

use super::widgets::{loading, paint_badge, search_field, section, window_header};
use crate::comicvine::ListedIssue;
use crate::library::pull_check::{self, CheckEvent, CheckHandle, Target};
use crate::metron;
use crate::library::pull_list::{self, Follow, Following, Owned, Report, SeriesKey, Suggestion};
use crate::library::{ComicRecord, Database, Root};
use crate::theme;
use crate::thumbnails::Thumbnails;
use crate::util::{format_day, format_month, natural_cmp, now_secs, today};

/// The size of a followed series' cover, and the space between them.
const CARD_COVER: Vec2 = vec2(120.0, 180.0);
const CARD_GAP: f32 = 14.0;

/// Checked longer ago than this, the list is checked again when opened.
const STALE_AFTER_SECS: i64 = 12 * 3600;
/// Series with an issue cover-dated this recently are suggested.
const SUGGEST_MONTHS: i32 = 6;

pub enum PullListOutcome {
    Close,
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

pub struct PullListDialog {
    db_path: PathBuf,
    api_key: String,
    metron_login: Option<(String, String)>,
    ignored_publishers: Vec<String>,
    comics: Vec<ComicRecord>,
    /// Every series in comic folders, recent ones first.
    series: Vec<Suggestion>,
    owned: HashMap<SeriesKey, Owned>,
    /// The comics in each series, as indices into `comics`.
    by_series: HashMap<SeriesKey, Vec<usize>>,
    follows: Vec<Follow>,
    issues: HashMap<u64, Vec<ListedIssue>>,
    metron_issues: HashMap<u64, Vec<metron::Issue>>,
    /// The last thing that went wrong with Metron in a check.
    metron_error: Option<String>,
    report: Report,
    today: String,
    check: Option<CheckHandle>,
    progress: Option<(usize, usize, String)>,
    failures: HashMap<SeriesKey, String>,
    error: Option<String>,
    choosing: Option<Choosing>,
}

impl PullListDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: &Database,
        db_path: PathBuf,
        comics: Vec<ComicRecord>,
        roots: &[Root],
        api_key: String,
        metron_login: Option<(String, String)>,
        ignored_publishers: Vec<String>,
        ctx: &egui::Context,
    ) -> anyhow::Result<Self> {
        let mut series = pull_list::suggestions(&comics, roots, &HashSet::new(), (0, 0));
        // Those still coming out first, as suggestions are, then the rest;
        // each by name.
        let since = recent_since();
        let split = series.iter().position(|s| s.latest < since).unwrap_or(series.len());
        let by_name = |a: &Suggestion, b: &Suggestion| {
            natural_cmp(&a.key.series.to_lowercase(), &b.key.series.to_lowercase())
        };
        series[..split].sort_by(by_name);
        series[split..].sort_by(by_name);

        let mut dialog = Self {
            db_path,
            api_key,
            metron_login,
            ignored_publishers,
            owned: pull_list::owned_issues(&comics),
            by_series: comics_by_series(&comics),
            comics,
            series,
            follows: Vec::new(),
            issues: HashMap::new(),
            metron_issues: HashMap::new(),
            metron_error: None,
            report: Report::default(),
            today: today(),
            check: None,
            progress: None,
            failures: HashMap::new(),
            error: None,
            choosing: None,
        };
        dialog.reload(db)?;

        if dialog.follows.is_empty() {
            // First time: offer the series still coming out, ticked.
            let picked = dialog.series.iter().take(split).map(|s| s.key.clone()).collect();
            dialog.choosing = Some(Choosing { picked, filter: String::new() });
        } else {
            let stale = dialog.follows.iter().any(|f| f.checked.is_none_or(|t| now_secs() - t > STALE_AFTER_SECS))
                // A Metron account was added since the last check.
                || dialog.metron_login.is_some() && dialog.follows.iter().any(|f| f.metron.checked.is_none());
            if stale && !dialog.api_key.is_empty() {
                dialog.start_check(ctx, false);
            }
        }
        Ok(dialog)
    }

    /// After the API key was changed in Settings.
    pub fn set_logins(&mut self, api_key: String, metron_login: Option<(String, String)>) {
        self.api_key = api_key;
        self.metron_login = metron_login;
    }

    /// After the library changed, e.g. a scan found new issues.
    pub fn update_comics(&mut self, db: &Database, comics: &[ComicRecord]) -> anyhow::Result<()> {
        self.comics = comics.to_vec();
        self.owned = pull_list::owned_issues(comics);
        self.by_series = comics_by_series(comics);
        self.reload(db)
    }

    fn reload(&mut self, db: &Database) -> anyhow::Result<()> {
        self.follows = db.follows()?;
        self.issues = db.pull_issues()?;
        self.metron_issues = db.metron_issues()?;
        self.report = pull_list::report(&self.follows, &self.issues, &self.metron_issues, &self.owned, &self.today);
        Ok(())
    }

    /// Checks every followed series, or only those never checked.
    fn start_check(&mut self, ctx: &egui::Context, only_unchecked: bool) {
        let targets: Vec<Target> = self
            .follows
            .iter()
            .filter(|f| !only_unchecked || f.checked.is_none())
            .map(|follow| Target {
                follow: follow.clone(),
                comics: self.tagged_comics(&follow.key),
                newest_year: self.comics.iter().filter(|c| SeriesKey::of(c).as_ref() == Some(&follow.key)).filter_map(|c| c.meta.year).max(),
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.failures.clear();
        self.error = None;
        self.metron_error = None;
        let ctx = ctx.clone();
        self.check = Some(pull_check::spawn(
            self.db_path.clone(),
            self.api_key.clone(),
            self.metron_login.clone(),
            self.ignored_publishers.clone(),
            targets,
            move || ctx.request_repaint(),
        ));
    }

    /// Tagged comics in a series, newest first.
    fn tagged_comics(&self, key: &SeriesKey) -> Vec<PathBuf> {
        let mut comics: Vec<&ComicRecord> =
            self.comics.iter().filter(|c| c.meta.has_info && SeriesKey::of(c).as_ref() == Some(key)).collect();
        comics.sort_by_key(|c| std::cmp::Reverse((c.meta.year, c.meta.month)));
        comics.into_iter().map(|c| c.path.clone()).collect()
    }

    fn poll(&mut self, db: &Database) -> bool {
        let Some(check) = &self.check else { return false };
        let mut changed = false;
        let mut finished = false;
        while let Ok(event) = check.events.try_recv() {
            match event {
                CheckEvent::Progress { done, total, current } => {
                    self.progress = Some((done, total, current));
                    changed = true;
                }
                CheckEvent::MetronFailed { error, stopped } => {
                    let note = if stopped { " Skipped Metron for the rest of this check." } else { "" };
                    self.metron_error = Some(format!("{error}.{note}"));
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

    pub fn show(&mut self, ctx: &egui::Context, db: &Database, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        let mut outcome = self.poll(db).then_some(PullListOutcome::Changed);
        let mut open = true;
        egui::Window::new("Pull List")
            .title_bar(false)
            .default_size([620.0, 600.0])
            .show(ctx, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                open = !window_header(ui, "Pull List");
                let result = if self.choosing.is_some() { self.choose(ui, db) } else { self.list(ui, thumbnails) };
                if result.is_some() {
                    outcome = result;
                }
            });
        if !open {
            outcome = Some(PullListOutcome::Close);
        }
        outcome
    }

    // ----- the list -----

    fn list(&mut self, ui: &mut egui::Ui, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        let mut outcome = None;
        ui.horizontal(|ui| {
            let checked = self.follows.iter().filter_map(|f| f.checked).min();
            let mut text = format!("Following {} series.", self.follows.len());
            if let Some(checked) = checked.filter(|_| self.report.unchecked.is_empty()) {
                text += &format!(" Checked {}.", ago(now_secs() - checked));
            }
            ui.label(text);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Choose Series…").clicked() {
                    let picked = self.follows.iter().map(|f| f.key.clone()).collect();
                    self.choosing = Some(Choosing { picked, filter: String::new() });
                }
                if self.check.is_none() && ui.button("Check Now").clicked() {
                    if self.api_key.is_empty() {
                        outcome = Some(PullListOutcome::OpenSettings);
                    } else {
                        self.start_check(ui.ctx(), false);
                    }
                }
            });
        });
        if let Some(check) = &self.check {
            ui.horizontal(|ui| {
                let text = match &self.progress {
                    Some((done, total, current)) if !current.is_empty() => format!("Checking {current}… {} of {total}", done + 1),
                    _ => "Checking ComicVine…".to_owned(),
                };
                loading(ui, &text);
                if ui.small_button("Stop").clicked() {
                    check.stop();
                }
            });
        }
        if self.api_key.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(theme::palette().neutral, "The pull list comes from ComicVine, which needs an API key.");
                if ui.button("Settings…").clicked() {
                    outcome = Some(PullListOutcome::OpenSettings);
                }
            });
        }
        if let Some(error) = &self.metron_error {
            ui.colored_label(theme::palette().neutral, format!("Metron: {error}"));
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("The check stopped: {error}"));
        }
        ui.separator();
        let shown = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.list_body(ui, thumbnails));
        outcome.or(shown.inner)
    }

    fn list_body(&self, ui: &mut egui::Ui, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        let mut outcome = None;
        let palette = theme::palette();
        let report = &self.report;

        let with_new: Vec<_> = report.series.iter().filter(|s| !s.new.is_empty()).collect();
        if !with_new.is_empty() {
            section(ui, "New issues");
            for series in with_new {
                ui.add_space(4.0);
                ui.label(RichText::new(series.key.label()).family(theme::bold()));
                ui.indent(&series.key, |ui| {
                    for issue in &series.new {
                        issue_row(ui, None, issue);
                    }
                    if !series.missing.is_empty() {
                        ui.weak(format!("Also missing {}", numbers(&series.missing)));
                    }
                });
            }
        }

        if !report.upcoming.is_empty() {
            section(ui, "Coming soon");
            for (key, issue) in &report.upcoming {
                issue_row(ui, Some(key), issue);
            }
        }

        let gaps: Vec<_> = report.series.iter().filter(|s| s.new.is_empty()).collect();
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
            // Top-aligned: a name on two lines makes its card taller.
            let rows = egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true);
            ui.with_layout(rows, |ui| {
                ui.spacing_mut().item_spacing = vec2(CARD_GAP, CARD_GAP);
                for following in &report.following {
                    if let Some(o) = self.card(ui, following, thumbnails) {
                        outcome = Some(o);
                    }
                }
            });
        }
        if self.follows.is_empty() {
            ui.label("You're not following any series yet. Choose Series… to pick some.");
        }
        outcome
    }

    /// The newest comic the library has of a followed series: the one that
    /// is the newest issue on ComicVine it has, else the latest dated.
    fn newest_comic(&self, following: &Following) -> Option<&ComicRecord> {
        let comics = self.by_series.get(&following.key)?.iter().map(|&i| &self.comics[i]);
        if let Some(issue) = &following.newest_owned
            && let Some(comic) = comics.clone().find(|c| pull_list::is_issue(c, issue))
        {
            return Some(comic);
        }
        let number = |c: &ComicRecord| c.meta.number.trim().parse::<f64>().ok().map(|n| (n * 1000.0) as i64);
        comics.max_by_key(|c| (c.meta.year, c.meta.month, number(c)))
    }

    /// A followed series as its cover, name and where the library is up to.
    /// The cover is of the newest issue out: from the library if it's
    /// there, else from ComicVine.
    fn card(&self, ui: &mut egui::Ui, following: &Following, thumbnails: &mut Thumbnails) -> Option<PullListOutcome> {
        let newest_comic = self.newest_comic(following);
        let missing_newest = following.newest_out.as_ref().filter(|out| following.newest_owned.as_ref().is_none_or(|o| o.id != out.id));
        let failed = self.failures.contains_key(&following.key);
        let (headline, color, details) = following_status(following, failed, &self.today);

        let mut outcome = None;
        ui.allocate_ui_with_layout(vec2(CARD_COVER.x, CARD_COVER.y + 64.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(CARD_COVER.x);
            let (rect, response) = ui.allocate_exact_size(CARD_COVER, Sense::click());
            if response.hovered() && newest_comic.is_some() {
                ui.painter().rect_filled(rect.expand(4.0), 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            let image = match (missing_newest.and_then(ListedIssue::cover_url), newest_comic) {
                (Some(url), _) => Some(egui::Image::new(url.to_owned())),
                (None, Some(comic)) => thumbnails.get(comic).map(egui::Image::from_texture),
                (None, None) => None,
            };
            // Sitting on the bottom of the box, like the library's covers.
            // Fitted inside the box whatever size the picture is.
            let image = image.map(|image| image.fit_to_exact_size(CARD_COVER).maintain_aspect_ratio(true));
            let size = image.as_ref().and_then(|image| image.load_and_calc_size(ui, CARD_COVER));
            let cover = match image.zip(size) {
                Some((image, size)) => {
                    let cover = egui::Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, rect.bottom() - size.y), size);
                    image.corner_radius(3.0).paint_at(ui, cover);
                    cover
                }
                None => {
                    ui.painter().rect_filled(rect.shrink(6.0), 3.0, ui.visuals().faint_bg_color);
                    rect.shrink(6.0)
                }
            };
            if following.new > 0 {
                let palette = theme::palette();
                let font = egui::TextStyle::Small.resolve(ui.style());
                let text = format!("{} new", following.new);
                paint_badge(ui.painter(), cover.left_top() + vec2(5.0, 5.0), egui::Align2::LEFT_TOP, &text, font, palette.selection_fg, palette.selection_bg);
            }

            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(following.key.label()).family(theme::bold())).wrap());
            let headline = RichText::new(headline).small();
            match color {
                Some(color) => ui.label(headline.color(color)),
                None => ui.label(headline.weak()),
            };
            for detail in details {
                ui.add(egui::Label::new(RichText::new(detail).small().weak()).truncate());
            }

            let mut hover = following.key.label();
            if let Some(newest) = missing_newest.filter(|i| i.cover_url().is_some()) {
                hover += &format!("\nCover of #{}, which you don't have yet", newest.issue_number);
            }
            if let Some(comic) = newest_comic {
                hover += "\nClick to show its newest comic in the library";
                if response.on_hover_text(hover).clicked() {
                    outcome = Some(PullListOutcome::Show(comic.path.clone()));
                }
            } else {
                response.on_hover_text(hover);
            }
        });
        outcome
    }

    // ----- choosing series -----

    fn choose(&mut self, ui: &mut egui::Ui, db: &Database) -> Option<PullListOutcome> {
        let Some(choosing) = &mut self.choosing else { return None };
        let first_time = self.follows.is_empty();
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
        let shown: Vec<&Suggestion> =
            self.series.iter().filter(|s| needle.is_empty() || s.key.series.to_lowercase().contains(&needle)).collect();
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

        // The two groups, each under a heading.
        let recent = shown.iter().filter(|s| s.latest >= since).count();
        let mut rows: Vec<Row> = Vec::with_capacity(shown.len() + 2);
        if recent > 0 {
            rows.push(Row::Heading(format!("Issue in the last six months ({recent})")));
        }
        rows.extend(shown[..recent].iter().map(|s| Row::Series(s)));
        if recent < shown.len() {
            rows.push(Row::Heading(format!("Older ({})", shown.len() - recent)));
        }
        rows.extend(shown[recent..].iter().map(|s| Row::Series(s)));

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
            if !self.api_key.is_empty() {
                self.start_check(ui.ctx(), true);
            }
            outcome = Some(PullListOutcome::Changed);
        }
        outcome
    }

    fn save_follows(&mut self, db: &Database, picked: &HashSet<SeriesKey>) -> anyhow::Result<()> {
        let followed: HashSet<SeriesKey> = self.follows.iter().map(|f| f.key.clone()).collect();
        for key in picked.difference(&followed) {
            db.follow(key)?;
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

/// An issue as a link to its ComicVine page, with its release date.
fn issue_row(ui: &mut egui::Ui, series: Option<&SeriesKey>, issue: &ListedIssue) {
    ui.horizontal_wrapped(|ui| {
        let release = issue.store_date.as_deref().or(issue.cover_date.as_deref()).map(format_day);
        if series.is_some() {
            ui.label(RichText::new(release.clone().unwrap_or_else(|| "Date unknown".into())).family(theme::bold()));
        }
        let mut text = match series {
            Some(key) => format!("{} #{}", key.label(), issue.issue_number),
            None => format!("#{}", issue.issue_number),
        };
        if let Some(name) = issue.name.as_deref().filter(|n| !n.trim().is_empty()) {
            text += &format!(": {}", name.trim());
        }
        if issue.site_detail_url.is_empty() {
            ui.label(text);
        } else {
            ui.hyperlink_to(text, &issue.site_detail_url).on_hover_text("Open on ComicVine");
        }
        if series.is_none()
            && let Some(release) = release
        {
            ui.weak(format!("out {release}"));
        }
    });
}

/// Where the library is up to with a followed series: a headline, its
/// colour if it needs attention, and lines of detail: the newest issue out,
/// the next one announced, or how long it's been since the last.
fn following_status(following: &Following, failed: bool, today: &str) -> (String, Option<egui::Color32>, Vec<String>) {
    let palette = theme::palette();
    if failed {
        return ("Couldn't be checked".to_owned(), Some(palette.negative), Vec::new());
    }
    if !following.checked {
        return ("Not checked yet".to_owned(), None, Vec::new());
    }
    let release = |issue: &ListedIssue| issue.store_date.clone().or(issue.cover_date.clone());
    let numbered = |issue: &ListedIssue| match release(issue).as_deref().map(format_day) {
        Some(date) => format!("#{}, {date}", issue.issue_number),
        None => format!("#{}", issue.issue_number),
    };
    let next = following.next.as_ref().map(|issue| format!("Next: {}", numbered(issue)));
    let ended = matches!(following.metron.status.as_str(), "Completed" | "Cancelled");

    let Some(newest) = &following.newest_out else {
        return ("Nothing out yet".to_owned(), None, next.into_iter().collect());
    };
    let (headline, color) = match (following.new, &following.newest_owned) {
        (0, _) if ended => (following.metron.status.clone(), None),
        (0, _) if following.metron.status == "Hiatus" => ("On hiatus".to_owned(), None),
        (0, Some(_)) => ("Up to date".to_owned(), Some(palette.positive)),
        (0, None) => ("None of its recent issues".to_owned(), None),
        (1, _) => ("1 new issue".to_owned(), Some(palette.neutral)),
        (n, _) => (format!("{n} new issues"), Some(palette.neutral)),
    };

    let mut details = vec![numbered(newest)];
    if let Some(next) = next {
        details.push(next);
    } else if !ended && release(newest).is_some_and(|date| overdue(&date, today)) {
        // Nothing announced, and longer than a monthly series takes.
        let since = release(newest).and_then(|date| {
            let mut parts = date.split('-');
            Some(format_month(parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        });
        details.push(format!("Nothing new since {}", since.unwrap_or_default()));
        if following.metron.status.is_empty() {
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
        }
    }

    fn following(newest: &str, status: &str, next: Option<ListedIssue>) -> Following {
        Following {
            key: SeriesKey { series: "X".into() },
            checked: true,
            newest_owned: Some(listed("5", newest)),
            newest_out: Some(listed("5", newest)),
            next,
            new: 0,
            metron: pull_list::MetronSeries { status: status.into(), ..Default::default() },
        }
    }

    #[test]
    fn describes_where_a_series_is_up_to() {
        let today = "2026-12-05";
        let (headline, _, details) = following_status(&following("2026-11-04", "", None), false, today);
        assert_eq!((headline.as_str(), details.len()), ("Up to date", 1));

        let next = Some(listed("6", "2026-12-30"));
        let (_, _, details) = following_status(&following("2026-11-04", "Ongoing", next), false, today);
        assert!(details[1].starts_with("Next: #6"), "{details:?}");

        // Months without an issue: without Metron, it may have ended.
        let (_, _, details) = following_status(&following("2026-07-01", "", None), false, today);
        assert!(details[1].starts_with("Nothing new since"), "{details:?}");
        assert_eq!(details[2], "May have ended");
        let (_, _, details) = following_status(&following("2026-07-01", "Ongoing", None), false, today);
        assert_eq!(details.len(), 2, "Metron says it's still going: {details:?}");

        let (headline, color, details) = following_status(&following("2026-07-01", "Completed", None), false, today);
        assert_eq!((headline.as_str(), color, details.len()), ("Completed", None, 1));
        let (headline, ..) = following_status(&following("2026-07-01", "Hiatus", None), false, today);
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
