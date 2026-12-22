//! The ComicVine dialog: auto-matches the selected comics, lets the user
//! review and correct each match, then applies the metadata.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{RichText, Ui};

use super::lookup_dialog::{FieldValues, Frame, LookupDialog, Progress, Row, Sizes, match_preview};
use super::widgets;
use crate::comicvine::{self, Event, Issue, Lookup, Request, Session, Volume};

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
    /// Narrow the series found to one start year or publisher.
    year_filter: Option<i32>,
    publisher_filter: Option<String>,
    /// Whether to apply this item's match.
    apply: bool,
}

impl Item {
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
                    let values = comicvine::comicinfo_values(&volume, &issue);
                    let item = &mut self.items[target];
                    item.status = Status::Matched { volume, issue, values };
                    item.apply = true;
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
                    let year = volume.start_year().map(|y| format!(" ({y})")).unwrap_or_default();
                    Progress::Matched(format!("{}{year} #{}", volume.name, issue.issue_number))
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
                let current = match &item.status {
                    Status::Matched { volume, .. } => Some(volume.id),
                    _ => None,
                };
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
        match &item.status {
            Status::Searching => widgets::loading(ui, &format!("Finding issue #{}…", item.number.trim())),
            Status::Matched { issue, values, .. } => {
                let cover = issue.image.as_ref().map(|image| image.small_url.as_str());
                match_preview(ui, Self::SOURCE, cover, &issue.site_detail_url, &PREVIEW_FIELDS, values, sizes.cover_height());
            }
            Status::NoMatch => {
                ui.label(format!(
                    "No issue #{} found. Pick a different series above, or change the search.",
                    item.number
                ));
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

fn volume_label(volume: &Volume) -> String {
    let year = volume.start_year().map(|y| format!(" ({y})")).unwrap_or_default();
    let publisher = match volume.publisher_name() {
        "" => String::new(),
        name => format!(" — {name}"),
    };
    format!("{}{year}{publisher} — {} issues", volume.name, volume.count_of_issues)
}
