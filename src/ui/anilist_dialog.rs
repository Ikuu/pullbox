//! The AniList dialog: matches the selected manga to series on AniList, lets
//! the user review and correct each match, then applies the metadata.
//!
//! AniList only knows whole series, so each file's volume and chapter come
//! from its file name or tags, and can be corrected here.

use std::path::PathBuf;

use egui::{RichText, Ui};

use super::lookup_dialog::{FieldValues, Frame, LookupDialog, Progress, Row, Sizes, match_preview};
use super::widgets;
use crate::anilist::{self, Event, MangaLookup, Media, Request, Session};
use crate::comicvine::normalize_name;

/// A manga file to look up.
pub struct Target {
    pub path: PathBuf,
    pub file_name: String,
    pub lookup: MangaLookup,
}

enum Status {
    Searching,
    Matched(Box<Media>),
    NoMatch,
    Failed(String),
}

struct Item {
    path: PathBuf,
    file_name: String,
    /// Series search text, editable by the user.
    query: String,
    volume: String,
    chapter: String,
    year: Option<i32>,
    status: Status,
    /// Series found by the last search, for the user to pick from.
    results: Vec<Media>,
    searching: bool,
    /// Whether to apply this item's match.
    apply: bool,
}

impl Item {
    fn lookup(&self) -> MangaLookup {
        MangaLookup {
            series: self.query.trim().to_owned(),
            volume: self.volume.trim().parse().ok(),
            chapter: self.chapter.trim().to_owned(),
            year: self.year,
        }
    }

    fn values(&self) -> Option<FieldValues> {
        match &self.status {
            Status::Matched(media) => Some(anilist::comicinfo_values(media, &self.lookup())),
            _ => None,
        }
    }

    fn is_matched(&self) -> bool {
        matches!(self.status, Status::Matched(_))
    }
}

pub struct AniListDialog {
    session: Session,
    items: Vec<Item>,
    frame: Frame,
}

/// Fields shown in the match preview, with their labels.
const PREVIEW_FIELDS: [(&str, &str); 9] = [
    ("Series", "Series"),
    ("LocalizedSeries", "Also known as"),
    ("Volume", "Volume"),
    ("Number", "Chapter"),
    ("Count", "Out of"),
    ("Writer", "Story"),
    ("Penciller", "Art"),
    ("Genre", "Genre"),
    ("Tags", "Tags"),
];

impl AniListDialog {
    pub fn new(targets: Vec<Target>, apply_label: &'static str, ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        let session = Session::start(move || ctx.request_repaint());

        let items = targets
            .into_iter()
            .enumerate()
            .map(|(target, Target { path, file_name, lookup })| {
                let searching = !lookup.series.trim().is_empty();
                if searching {
                    session.send(Request { target, query: lookup.series.clone() });
                }
                Item {
                    path,
                    file_name,
                    query: lookup.series,
                    volume: lookup.volume.map(|v| v.to_string()).unwrap_or_default(),
                    chapter: lookup.chapter,
                    year: lookup.year,
                    status: if searching { Status::Searching } else { Status::NoMatch },
                    results: Vec::new(),
                    searching,
                    apply: false,
                }
            })
            .collect();

        Self { session, items, frame: Frame::new(apply_label) }
    }

    /// Uses `media` for the item at `index`, and for the other files
    /// searched for under the same name that have no match yet.
    fn pick(&mut self, index: usize, media: &Media) {
        let key = normalize_name(&self.items[index].query);
        for (i, item) in self.items.iter_mut().enumerate() {
            if i == index || (!item.is_matched() && normalize_name(&item.query) == key) {
                item.status = Status::Matched(Box::new(media.clone()));
                item.apply = true;
            }
        }
    }

}

impl LookupDialog for AniListDialog {
    const SOURCE: &'static str = "AniList";

    fn frame(&mut self) -> &mut Frame {
        &mut self.frame
    }

    fn receive_events(&mut self) {
        while let Ok(event) = self.session.events.try_recv() {
            match event {
                Event::Results { target, results } => {
                    let item = &mut self.items[target];
                    item.results = results;
                    item.searching = false;
                    // A new search doesn't undo a match the user already has.
                    if !item.is_matched() {
                        match anilist::best_match(&item.results, &item.lookup()) {
                            Some(media) => {
                                item.status = Status::Matched(Box::new(media.clone()));
                                item.apply = true;
                            }
                            None => item.status = Status::NoMatch,
                        }
                    }
                }
                Event::Failed { target, error } => {
                    let item = &mut self.items[target];
                    item.searching = false;
                    if !item.is_matched() {
                        item.status = Status::Failed(error);
                    }
                }
            }
        }
    }

    fn rows(&mut self) -> Vec<Row<'_>> {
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
            let enter = query.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Search").clicked() || enter) && !item.query.trim().is_empty() {
                item.searching = true;
                self.session.send(Request { target, query: item.query.trim().to_owned() });
            }
        });
        ui.horizontal(|ui| {
            ui.label("Volume");
            ui.add(egui::TextEdit::singleline(&mut item.volume).desired_width(50.0));
            ui.add_space(8.0);
            ui.label("Chapter");
            ui.add(egui::TextEdit::singleline(&mut item.chapter).desired_width(50.0));
            ui.label(RichText::new("Leave Chapter empty for a whole volume.").small().weak());
        });
        if !item.volume.trim().is_empty() && item.volume.trim().parse::<i32>().is_err() {
            ui.colored_label(ui.visuals().error_fg_color, "Volume must be a whole number.");
        }

        ui.add_space(4.0);
        ui.label(RichText::new("Series found — hover for a cover, click to use:").small().weak());
        let above = ui.cursor().top() - top;
        let mut picked = None;
        egui::ScrollArea::vertical()
            .id_salt("anilist_results")
            .max_height(sizes.results_height(above, self.frame.preview_height(sizes)))
            // A fixed height, so the preview below doesn't jump as results change.
            .auto_shrink(false)
            .show(ui, |ui| {
                // Old results would look like the new ones until they arrive.
                if item.searching {
                    widgets::loading(ui, "Searching series…");
                    return;
                }
                let current = match &item.status {
                    Status::Matched(media) => Some(media.id),
                    _ => None,
                };
                for media in &item.results {
                    let response = ui
                        .add(widgets::selectable(current == Some(media.id), result_label(media)))
                        .on_hover_ui(|ui| {
                            if let Some(url) = media.cover_url() {
                                ui.add(egui::Image::new(url).max_height(260.0));
                            }
                        });
                    if response.clicked() {
                        picked = Some(media.clone());
                    }
                }
            });

        ui.separator();
        let preview_top = ui.cursor().top();
        match &item.status {
            Status::Searching => widgets::loading(ui, "Finding a match…"),
            Status::Matched(media) => {
                let values = item.values().unwrap_or_default();
                match_preview(ui, Self::SOURCE, media.cover_url(), &media.site_url, &PREVIEW_FIELDS, &values, sizes.cover_height());
            }
            Status::NoMatch if item.query.trim().is_empty() => {
                ui.label("Enter the series name above and search.");
            }
            Status::NoMatch => {
                ui.label(format!("No series found for “{}”. Pick one above, or change the search.", item.query.trim()));
            }
            Status::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }

        let matched = item.is_matched();
        self.frame.settle_preview(ui, preview_top, matched, sizes);

        if let Some(media) = picked {
            self.pick(target, &media);
        }
    }

    fn to_apply(&self) -> Vec<(PathBuf, FieldValues)> {
        self.items
            .iter()
            .filter(|item| item.apply)
            .filter_map(|item| Some((item.path.clone(), item.values()?)))
            .collect()
    }
}

fn progress(item: &Item) -> Progress {
    match &item.status {
        Status::Searching => Progress::Searching,
        Status::Matched(media) => {
            let mut text = media.display_title().to_owned();
            if let Ok(volume) = item.volume.trim().parse::<i32>() {
                text += &format!(" v{volume}");
            }
            if !item.chapter.trim().is_empty() {
                text += &format!(" ch. {}", item.chapter.trim());
            }
            Progress::Matched(text)
        }
        Status::NoMatch => Progress::NoMatch,
        Status::Failed(_) => Progress::Failed,
    }
}

/// "Berserk (1989) — Manga — 41 volumes".
fn result_label(media: &Media) -> String {
    let year = media.start_date.year.map(|y| format!(" ({y})")).unwrap_or_default();
    let length = match (media.volumes, media.chapters) {
        (Some(1), _) => " — 1 volume".to_owned(),
        (Some(volumes), _) => format!(" — {volumes} volumes"),
        (None, Some(chapters)) => format!(" — {chapters} chapters"),
        (None, None) => String::new(),
    };
    format!("{}{year} — {}{length}", media.display_title(), media.kind_label())
}
