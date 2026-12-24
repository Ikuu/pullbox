//! The ComicVine dialog: auto-matches the selected comics, lets the user
//! review and correct each match, then applies the metadata.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{RichText, Ui};

use super::lookup_dialog::{FieldValues, Frame, LookupDialog, Progress, Row, Sizes, match_preview};
use super::widgets;
use crate::comicvine::{self, Event, Issue, ListedIssue, Lookup, Request, Session, Volume};

/// A comic to look up.
pub struct Target {
    pub path: PathBuf,
    pub file_name: String,
    pub lookup: Lookup,
}

enum Status {
    Searching,
    Matched {
        volume: Volume,
        issue: Box<Issue>,
        values: FieldValues,
    },
    NoMatch,
    Failed(String),
}

/// The issues of the series picked, for the user to pick from.
struct IssueList {
    volume_id: u64,
    /// `None` until they've been listed.
    issues: Option<Result<Vec<ListedIssue>, String>>,
}

struct Item {
    path: PathBuf,
    file_name: String,
    /// Series search text, editable by the user.
    query: String,
    number: String,
    status: Status,
    /// Series found by the last search, for the user to pick from.
    volumes: Vec<Volume>,
    searching_volumes: bool,
    /// The series matched, or the one the user clicked.
    picked: Option<Volume>,
    /// Only listed once they're needed, as it takes another request.
    issue_list: Option<IssueList>,
    /// Narrow the series found to one start year or publisher.
    year_filter: Option<i32>,
    publisher_filter: Option<String>,
    /// Whether to apply this item's match.
    apply: bool,
}

impl Item {
    /// The issues of the series picked, if they've been asked for.
    fn issues(&self) -> Option<&IssueList> {
        let picked = self.picked.as_ref()?;
        self.issue_list.as_ref().filter(|list| list.volume_id == picked.id)
    }

    /// Clears filters that no series found matches any more.
    fn drop_stale_filters(&mut self) {
        if let Some(year) = self.year_filter
            && !self.volumes.iter().any(|v| v.start_year() == Some(year))
        {
            self.year_filter = None;
        }
        if let Some(publisher) = &self.publisher_filter
            && !self.volumes.iter().any(|v| v.publisher_name() == publisher)
        {
            self.publisher_filter = None;
        }
    }
}

pub struct ComicVineDialog {
    session: Session,
    items: Vec<Item>,
    frame: Frame,
    /// Publishers whose series are hidden and skipped by auto-matching.
    ignored_publishers: Vec<String>,
    /// Whether `ignored_publishers` changed since the app last saved it.
    ignored_changed: bool,
}

/// Fields shown in the match preview, with their labels.
const PREVIEW_FIELDS: [(&str, &str); 8] = [
    ("Series", "Series"),
    ("Volume", "Volume"),
    ("Number", "Number"),
    ("Title", "Title"),
    ("Year", "Year"),
    ("Publisher", "Publisher"),
    ("Writer", "Writer"),
    ("Penciller", "Penciller"),
];

impl ComicVineDialog {
    pub fn new(
        targets: Vec<Target>,
        api_key: String,
        ignored_publishers: Vec<String>,
        apply_label: &'static str,
        ctx: &egui::Context,
    ) -> Self {
        let ctx = ctx.clone();
        let session = Session::start(api_key, ignored_publishers.clone(), move || ctx.request_repaint());
        Self::with_session(session, targets, ignored_publishers, apply_label)
    }

    fn with_session(session: Session, targets: Vec<Target>, ignored_publishers: Vec<String>, apply_label: &'static str) -> Self {
        let items = targets
            .into_iter()
            .enumerate()
            .map(|(target, Target { path, file_name, lookup })| {
                let item = Item {
                    path,
                    file_name,
                    query: lookup.series.clone(),
                    number: lookup.number.clone(),
                    status: Status::Searching,
                    volumes: Vec::new(),
                    searching_volumes: true,
                    picked: None,
                    issue_list: None,
                    year_filter: None,
                    publisher_filter: None,
                    apply: false,
                };
                session.send(Request::AutoMatch { target, lookup });
                item
            })
            .collect();

        Self { session, items, frame: Frame::new(apply_label), ignored_publishers, ignored_changed: false }
    }

    /// The ignored publishers, if the user changed them since the last call.
    pub fn take_ignored_publishers(&mut self) -> Option<Vec<String>> {
        std::mem::take(&mut self.ignored_changed).then(|| self.ignored_publishers.clone())
    }

    fn toggle_ignored(&mut self, publisher: String) {
        if self.ignored_publishers.contains(&publisher) {
            self.ignored_publishers.retain(|p| *p != publisher);
        } else {
            for item in &mut self.items {
                if item.publisher_filter.as_ref() == Some(&publisher) {
                    item.publisher_filter = None;
                }
            }
            self.ignored_publishers.push(publisher);
            self.ignored_publishers.sort_by_key(|p| p.to_lowercase());
        }
        self.session.set_ignored_publishers(self.ignored_publishers.clone());
        self.ignored_changed = true;
    }

    fn set_unmatched(&mut self, target: usize, status: Status) {
        let item = &mut self.items[target];
        item.status = status;
        item.apply = false;
    }

}

impl LookupDialog for ComicVineDialog {
    const SOURCE: &'static str = "ComicVine";

    fn frame(&mut self) -> &mut Frame {
        &mut self.frame
    }

    fn receive_events(&mut self) {
        while let Ok(event) = self.session.events.try_recv() {
            match event {
                Event::Volumes { target, volumes } => {
                    let item = &mut self.items[target];
                    item.volumes = volumes;
                    item.searching_volumes = false;
                    item.drop_stale_filters();
                }
                Event::Matched { target, volume, issue } => {
                    let item = &mut self.items[target];
                    // The user has since clicked another series.
                    if item.picked.as_ref().is_some_and(|picked| picked.id != volume.id) {
                        continue;
                    }
                    item.picked = Some(volume.clone());
                    let values = comicvine::comicinfo_values(&volume, &issue);
                    item.status = Status::Matched { volume, issue, values };
                    item.apply = true;
                }
                Event::Issues { target, volume_id, issues } => {
                    self.items[target].issue_list = Some(IssueList { volume_id, issues: Some(issues) });
                }
                Event::NoMatch { target } => self.set_unmatched(target, Status::NoMatch),
                Event::Failed { target, error } => {
                    self.items[target].searching_volumes = false;
                    self.set_unmatched(target, Status::Failed(error));
                }
            }
        }
    }

    fn rows(&mut self) -> Vec<Row<'_>> {
        let progress = |item: &Item| {
            match &item.status {
                Status::Searching => Progress::Searching,
                Status::Matched { volume, issue, .. } => {
                    Progress::Matched(format!("{} #{}", volume_name(volume), issue.issue_number))
                }
                Status::NoMatch => Progress::NoMatch,
                Status::Failed(_) => Progress::Failed,
            }
        };
        self.items
            .iter_mut()
            .map(|item| Row { progress: progress(item), file_name: &item.file_name, apply: &mut item.apply })
            .collect()
    }

    fn item_details(&mut self, ui: &mut Ui, sizes: Sizes) {
        let target = self.frame.selected;
        let Some(item) = self.items.get_mut(target) else { return };
        let top = ui.cursor().top();

        ui.horizontal(|ui| {
            ui.label("Series");
            let query = ui.add(egui::TextEdit::singleline(&mut item.query).desired_width(300.0));
            ui.label("#");
            ui.add(egui::TextEdit::singleline(&mut item.number).desired_width(50.0));
            let enter = query.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Search").clicked() || enter) && !item.query.trim().is_empty() {
                item.searching_volumes = true;
                self.session.send(Request::Search { target, query: item.query.trim().to_owned() });
            }
        });

        let ignored = &self.ignored_publishers;
        let mut visible: Vec<&Volume> = item.volumes.iter().filter(|v| !v.publisher_ignored(ignored)).collect();
        // Newest first; series without a start year last. Stable, so ties keep
        // ComicVine's relevance order.
        visible.sort_by_key(|v| std::cmp::Reverse(v.start_year()));
        let hidden = item.volumes.len() - visible.len();
        let years = counts(visible.iter().filter_map(|v| v.start_year()));
        let publishers = counts(visible.iter().map(|v| v.publisher_name()).filter(|p| !p.is_empty()));
        let mut ignore_choices: Vec<&str> = item.volumes.iter().map(|v| v.publisher_name()).filter(|p| !p.is_empty()).collect();
        ignore_choices.extend(ignored.iter().map(String::as_str));
        ignore_choices.sort_by_key(|p| p.to_lowercase());
        ignore_choices.dedup();
        let mut toggle_ignored = None;

        ui.horizontal(|ui| {
            ui.label("Year");
            egui::ComboBox::from_id_salt("comicvine_year_filter")
                .width(90.0)
                .selected_text(item.year_filter.map_or("Any".to_owned(), |y| y.to_string()))
                .show_ui(ui, |ui| {
                    widgets::selectable_value(ui, &mut item.year_filter, None, "Any");
                    for &(year, count) in years.iter().rev() {
                        widgets::selectable_value(ui, &mut item.year_filter, Some(year), format!("{year} ({count})"));
                    }
                });
            ui.add_space(8.0);
            ui.label("Publisher");
            egui::ComboBox::from_id_salt("comicvine_publisher_filter")
                .width(180.0)
                .selected_text(item.publisher_filter.as_deref().unwrap_or("Any"))
                .show_ui(ui, |ui| {
                    widgets::selectable_value(ui, &mut item.publisher_filter, None, "Any");
                    for &(publisher, count) in &publishers {
                        let value = Some(publisher.to_owned());
                        widgets::selectable_value(ui, &mut item.publisher_filter, value, format!("{publisher} ({count})"));
                    }
                });
            ui.add_space(8.0);
            let ignore_label = match ignored.len() {
                0 => "Ignore Publishers".to_owned(),
                n => format!("Ignored Publishers ({n})"),
            };
            ui.add_enabled_ui(!ignore_choices.is_empty(), |ui| {
                // Stays open, so several publishers can be toggled in one go.
                let config = egui::containers::menu::MenuConfig::new()
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                egui::containers::menu::MenuButton::new(ignore_label).config(config).ui(ui, |ui| {
                    ui.label(RichText::new("Hidden from results and auto-matching:").small().weak());
                    for publisher in &ignore_choices {
                        let mut is_ignored = ignored.iter().any(|p| p == publisher);
                        if ui.checkbox(&mut is_ignored, *publisher).changed() {
                            toggle_ignored = Some(publisher.to_string());
                        }
                    }
                });
            });
        });

        ui.add_space(4.0);
        let mut hint = "Series found — hover for a cover, click to use, right-click to ignore its publisher".to_owned();
        if hidden > 0 {
            hint += &format!(" ({hidden} from ignored publishers hidden)");
        }
        ui.label(RichText::new(hint + ":").small().weak());
        let above = ui.cursor().top() - top;
        egui::ScrollArea::vertical()
            .id_salt("comicvine_volumes")
            .max_height(sizes.results_height(above, self.frame.preview_height(sizes)))
            // A fixed height, so the preview below doesn't jump as results change.
            .auto_shrink(false)
            .show(ui, |ui| {
                // Old results would look like the new ones until they arrive.
                if item.searching_volumes {
                    widgets::loading(ui, "Searching series…");
                    return;
                }
                let current = item.picked.as_ref().map(|v| v.id);
                let shown = visible.iter().filter(|v| {
                    item.year_filter.is_none_or(|year| v.start_year() == Some(year))
                        && item.publisher_filter.as_ref().is_none_or(|p| v.publisher_name() == p)
                });
                let mut any_shown = false;
                for volume in shown {
                    any_shown = true;
                    let response = ui
                        .add(widgets::selectable(current == Some(volume.id), volume_label(volume)))
                        .on_hover_ui(|ui| {
                            if let Some(image) = &volume.image {
                                ui.add(egui::Image::new(&image.small_url).max_height(260.0));
                            }
                        });
                    if !volume.publisher_name().is_empty() {
                        response.context_menu(|ui| {
                            if ui.button(format!("Ignore {}", volume.publisher_name())).clicked() {
                                toggle_ignored = Some(volume.publisher_name().to_owned());
                            }
                        });
                    }
                    if response.clicked() {
                        item.status = Status::Searching;
                        item.picked = Some((*volume).clone());
                        self.session.send(Request::MatchInVolume {
                            target,
                            volume: (*volume).clone(),
                            number: item.number.trim().to_owned(),
                        });
                    }
                }
                if !any_shown && !item.volumes.is_empty() {
                    ui.label(RichText::new("No series match the filters.").weak());
                }
            });

        ui.separator();
        let preview_top = ui.cursor().top();
        issue_picker(ui, &self.session, target, item);
        match &item.status {
            Status::Searching if item.number.trim().is_empty() => widgets::loading(ui, "Finding its issues…"),
            Status::Searching => widgets::loading(ui, &format!("Finding issue #{}…", item.number.trim())),
            Status::Matched { issue, values, .. } => {
                let cover = issue.image.as_ref().map(|image| image.small_url.as_str());
                match_preview(ui, Self::SOURCE, cover, &issue.site_detail_url, &PREVIEW_FIELDS, values, sizes.cover_height());
            }
            Status::NoMatch => {
                ui.label(no_match_text(item.number.trim(), item.picked.as_ref()));
            }
            Status::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }

        let matched = matches!(item.status, Status::Matched { .. });
        self.frame.settle_preview(ui, preview_top, matched, sizes);

        if let Some(publisher) = toggle_ignored {
            self.toggle_ignored(publisher);
        }
    }

    fn to_apply(&self) -> Vec<(PathBuf, FieldValues)> {
        self.items
            .iter()
            .filter(|item| item.apply)
            .filter_map(|item| match &item.status {
                Status::Matched { values, .. } => Some((item.path.clone(), values.clone())),
                _ => None,
            })
            .collect()
    }
}

/// Distinct values with how often each occurs, in ascending order.
fn counts<T: Ord>(values: impl Iterator<Item = T>) -> Vec<(T, usize)> {
    let mut counts = BTreeMap::new();
    for value in values {
        *counts.entry(value).or_insert(0) += 1;
    }
    counts.into_iter().collect()
}

const ISSUE_MENU_HEIGHT: f32 = 320.0;

/// The issue matched, and a menu of the series' others to choose instead.
fn issue_picker(ui: &mut Ui, session: &Session, target: usize, item: &mut Item) {
    let Some(volume) = item.picked.clone() else { return };
    let (current, text) = match &item.status {
        Status::Matched { issue, .. } => {
            (Some(issue.id), issue_label(&issue.issue_number, issue.name.as_deref(), issue.cover_date.as_deref()))
        }
        _ => (None, "Choose an issue…".to_owned()),
    };
    let mut clicked = None;
    let mut open = false;
    ui.horizontal(|ui| {
        ui.label("Issue");
        let width = (ui.available_width() - 20.0).min(420.0);
        egui::ComboBox::from_id_salt("comicvine_issue")
            .width(width)
            .height(ISSUE_MENU_HEIGHT)
            .truncate()
            .selected_text(text)
            .show_ui(ui, |ui| {
                open = true;
                match item.issues().and_then(|list| list.issues.as_ref()) {
                    None => {
                        // An open menu can shrink to fit its list, but not grow.
                        ui.set_min_height(ISSUE_MENU_HEIGHT);
                        widgets::loading(ui, "Finding its issues…");
                    }
                    Some(Err(error)) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    Some(Ok(issues)) if issues.is_empty() => {
                        ui.label(RichText::new("ComicVine has no issues for this series.").weak());
                    }
                    Some(Ok(issues)) => {
                        for issue in issues {
                            let label = issue_label(&issue.issue_number, issue.name.as_deref(), issue.cover_date.as_deref());
                            let response = ui.add(widgets::selectable(current == Some(issue.id), label)).on_hover_ui(|ui| {
                                if let Some(url) = issue.cover_url() {
                                    ui.add(egui::Image::new(url).max_height(260.0));
                                }
                            });
                            if response.clicked() {
                                clicked = Some((issue.id, issue.issue_number.clone()));
                            }
                        }
                    }
                }
            });
    });
    ui.add_space(4.0);

    if open && item.issues().is_none() {
        item.issue_list = Some(IssueList { volume_id: volume.id, issues: None });
        session.send(Request::ListIssues { target, volume_id: volume.id });
    }
    if let Some((issue_id, number)) = clicked
        && current != Some(issue_id)
    {
        item.number = number;
        item.status = Status::Searching;
        session.send(Request::PickIssue { target, volume, issue_id });
    }
}

/// "#3 — Vol. 3: Season of the Witch (2026)".
fn issue_label(number: &str, name: Option<&str>, cover_date: Option<&str>) -> String {
    let name = name.filter(|n| !n.trim().is_empty()).map(|n| format!(" — {n}")).unwrap_or_default();
    let year = cover_date.and_then(|d| d.split('-').next()).filter(|y| !y.is_empty()).map(|y| format!(" ({y})")).unwrap_or_default();
    format!("#{number}{name}{year}")
}

fn no_match_text(number: &str, picked: Option<&Volume>) -> String {
    match (number, picked) {
        ("", None) => "There's no issue number to look for. Pick the series above, then choose the issue.".to_owned(),
        ("", Some(volume)) => format!("Choose which issue of {} this is.", volume_name(volume)),
        (_, None) => format!("No issue #{number} found. Pick a series above, or change the search."),
        (_, Some(volume)) => {
            format!("{} has no issue #{number}. Choose one of its issues, or pick a different series above.", volume_name(volume))
        }
    }
}

/// "Saga (2012)".
fn volume_name(volume: &Volume) -> String {
    let year = volume.start_year().map(|y| format!(" ({y})")).unwrap_or_default();
    format!("{}{year}", volume.name)
}

fn volume_label(volume: &Volume) -> String {
    let publisher = match volume.publisher_name() {
        "" => String::new(),
        name => format!(" — {name}"),
    };
    let issues = if volume.count_of_issues == 1 { "issue" } else { "issues" };
    format!("{}{publisher} — {} {issues}", volume_name(volume), volume.count_of_issues)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender};

    use super::*;

    fn volume() -> Volume {
        serde_json::from_str(r#"{"id": 5, "name": "Absolute Wonder Woman", "start_year": "2025", "count_of_issues": 3}"#).unwrap()
    }

    fn issue(number: u64) -> Box<Issue> {
        serde_json::from_str(&format!(r#"{{"id": {number}, "issue_number": "{number}", "name": "Vol. {number}"}}"#)).unwrap()
    }

    fn listed() -> Vec<ListedIssue> {
        let json = |n| format!(r#"{{"id": {n}, "issue_number": "{n}", "name": "Vol. {n}", "cover_date": "2026-01-01"}}"#);
        (1..=3).map(|n| serde_json::from_str(&json(n)).unwrap()).collect()
    }

    /// A dialog for one comic, past its auto-match request.
    fn dialog(number: &str) -> (ComicVineDialog, Receiver<Request>, Sender<Event>) {
        let (session, requests, events) = Session::for_test();
        let lookup = Lookup { series: "Absolute Wonder Woman".into(), number: number.into(), year: None };
        let target = Target { path: "/a.cbz".into(), file_name: "a.cbz".into(), lookup };
        let dialog = ComicVineDialog::with_session(session, vec![target], Vec::new(), "Apply");
        assert!(matches!(requests.try_recv(), Ok(Request::AutoMatch { .. })));
        events.send(Event::Volumes { target: 0, volumes: vec![volume()] }).unwrap();
        (dialog, requests, events)
    }

    /// Draws the dialog until it settles. Returns the texts shown, and where.
    fn draw(dialog: &mut ComicVineDialog, ctx: &egui::Context, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
        fn texts(shape: &egui::Shape, found: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => found.push((text.galley.text().to_owned(), text.visual_bounding_rect())),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, found)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        for events in std::iter::once(events).chain(vec![Vec::new(); 3]) {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0)));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                let ctx = ui.ctx().clone();
                dialog.show(&ctx);
            });
            output.textures_delta.clear();
            found.clear();
            output.shapes.iter().for_each(|clipped| texts(&clipped.shape, &mut found));
        }
        found
    }

    fn click(dialog: &mut ComicVineDialog, ctx: &egui::Context, text: &str) {
        let shown = draw(dialog, ctx, Vec::new());
        let Some((_, rect)) = shown.iter().find(|(t, _)| t.starts_with(text)) else { panic!("no “{text}” in {shown:?}") };
        let pos = rect.center();
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        draw(dialog, ctx, vec![egui::Event::PointerMoved(pos)]);
        draw(dialog, ctx, vec![button(true), button(false)]);
    }

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::apply_for_test(&ctx);
        ctx
    }

    #[test]
    fn another_issue_can_be_chosen_from_the_menu() {
        let ctx = context();
        let (mut dialog, requests, events) = dialog("1");
        events.send(Event::Matched { target: 0, volume: volume(), issue: issue(1) }).unwrap();
        draw(&mut dialog, &ctx, Vec::new());
        assert!(requests.try_recv().is_err(), "the issues aren't listed until they're wanted");

        click(&mut dialog, &ctx, "#1 — Vol. 1");
        assert!(matches!(requests.try_recv(), Ok(Request::ListIssues { target: 0, volume_id: 5 })));
        assert!(requests.try_recv().is_err(), "and only once");
        events.send(Event::Issues { target: 0, volume_id: 5, issues: Ok(listed()) }).unwrap();

        click(&mut dialog, &ctx, "#3 — Vol. 3 (2026)");
        assert!(matches!(requests.try_recv(), Ok(Request::PickIssue { target: 0, issue_id: 3, .. })));
        assert_eq!(dialog.items[0].number, "3");
        events.send(Event::Matched { target: 0, volume: volume(), issue: issue(3) }).unwrap();
        draw(&mut dialog, &ctx, Vec::new());
        let applied = dialog.to_apply();
        assert!(applied[0].1.contains(&("Title", "Vol. 3".to_owned())), "{applied:?}");
    }

    #[test]
    fn a_series_picked_without_a_number_asks_which_issue() {
        let ctx = context();
        let (mut dialog, requests, events) = dialog("");
        events.send(Event::NoMatch { target: 0 }).unwrap();
        click(&mut dialog, &ctx, "Absolute Wonder Woman (2025) — 3 issues");
        assert!(matches!(requests.try_recv(), Ok(Request::MatchInVolume { number, .. }) if number.is_empty()));
        events.send(Event::Issues { target: 0, volume_id: 5, issues: Ok(listed()) }).unwrap();
        events.send(Event::NoMatch { target: 0 }).unwrap();

        let shown = draw(&mut dialog, &ctx, Vec::new());
        assert!(shown.iter().any(|(t, _)| t == "Choose which issue of Absolute Wonder Woman (2025) this is."), "{shown:?}");
        assert!(dialog.to_apply().is_empty(), "nothing is guessed");
        click(&mut dialog, &ctx, "Choose an issue…");
        click(&mut dialog, &ctx, "#2 — Vol. 2 (2026)");
        assert!(matches!(requests.try_recv(), Ok(Request::PickIssue { issue_id: 2, .. })));
    }

    #[test]
    fn fills_tidy_ups_window() {
        for matched in [true, false] {
            let ctx = context();
            let (mut dialog, _requests, events) = dialog("1");
            let event = if matched { Event::Matched { target: 0, volume: volume(), issue: issue(1) } } else { Event::NoMatch { target: 0 } };
            events.send(event).unwrap();
            for size in [egui::vec2(1100.0, 830.0), egui::vec2(700.0, 420.0)] {
                let mut left = 0.0;
                // The preview's height is measured as it's drawn.
                for _ in 0..4 {
                    let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0)));
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                        let top = ui.cursor().top();
                        ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_width(size.x);
                            dialog.contents(ui, size);
                            left = size.y - (ui.min_rect().bottom() - top);
                        });
                    });
                    output.textures_delta.clear();
                }
                assert!((0.0..10.0).contains(&left), "{left} points left below the buttons, matched: {matched}, {size:?}");
            }
        }
    }
}
