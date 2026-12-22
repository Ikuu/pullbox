//! Choosing which MangaUpdates series a followed manga's chapters come
//! from: a search there, with each result's cover, title, year and kind.

use std::sync::mpsc::{Receiver, channel};

use egui::{RichText, Sense, vec2};

use super::widgets::{loading, search_field};
use crate::library::pull_list::SeriesKey;
use crate::mangaupdates::{self, Series};
use crate::util::run_worker;

const COVER: egui::Vec2 = vec2(48.0, 72.0);

pub enum PickerOutcome {
    Chose(Series),
    /// Leave it as it is: matched by name, for a manga just followed.
    Cancel,
}

pub struct MangaPicker {
    pub key: SeriesKey,
    /// The MangaUpdates series it's following now, if any.
    current: Option<u64>,
    /// Just followed, rather than changing an existing choice.
    new: bool,
    query: String,
    searching: Option<Receiver<Result<Vec<Series>, String>>>,
    results: Vec<Series>,
    error: Option<String>,
}

impl MangaPicker {
    pub fn new(key: SeriesKey, current: Option<u64>, new: bool, ctx: &egui::Context) -> Self {
        let query = key.series.clone();
        let mut picker = Self { key, current: current.filter(|&id| id != 0), new, query, searching: None, results: Vec::new(), error: None };
        picker.search(ctx);
        picker
    }

    fn search(&mut self, ctx: &egui::Context) {
        let query = self.query.trim().to_owned();
        if query.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let found = run_worker(|| mangaupdates::Client::new().search(&query)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(found);
            ctx.request_repaint();
        });
        self.searching = Some(rx);
        self.error = None;
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<PickerOutcome> {
        if let Some(rx) = &self.searching
            && let Ok(found) = rx.try_recv()
        {
            self.searching = None;
            match found {
                Ok(results) => self.results = results,
                Err(error) => self.error = Some(error),
            }
        }

        let height = (ctx.content_rect().height() * 0.7).clamp(300.0, 640.0);
        let modal = egui::Modal::new(egui::Id::new("manga_picker")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.heading(format!("Follow “{}” on MangaUpdates", self.key.label()));
            ui.label("Pick the series its new chapters come from.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let field = search_field(ui, &mut self.query, "manga_picker_search", "Search MangaUpdates…", 360.0);
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Search").clicked() || enter) && self.searching.is_none() {
                    self.search(ui.ctx());
                }
            });
            ui.separator();

            let mut chosen = None;
            egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                if self.searching.is_some() {
                    loading(ui, "Searching MangaUpdates…");
                } else if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else if self.results.is_empty() {
                    ui.weak("Nothing found. Try another name, such as its Japanese title.");
                }
                for series in &self.results {
                    if self.result_row(ui, series) {
                        chosen = Some(series.clone());
                    }
                }
            });
            ui.separator();
            let mut cancel = false;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, hover) = if self.new {
                    ("Match by Name", "Let the pull list find it on MangaUpdates by the series' name")
                } else {
                    ("Cancel", "Keep following the series it has now")
                };
                cancel = ui.button(label).on_hover_text(hover).clicked();
            });
            match chosen {
                Some(series) => Some(PickerOutcome::Chose(series)),
                None if cancel => Some(PickerOutcome::Cancel),
                None => None,
            }
        });
        if modal.should_close() {
            return Some(PickerOutcome::Cancel);
        }
        modal.inner
    }

    /// A search result: its cover, title, year and kind, and buttons to
    /// follow it or see it on MangaUpdates. True if it was chosen.
    fn result_row(&self, ui: &mut egui::Ui, series: &Series) -> bool {
        let mut chosen = false;
        let following = self.current == Some(series.id);
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(COVER, Sense::hover());
            match &series.cover {
                Some(url) => {
                    egui::Image::new(url.clone()).fit_to_exact_size(COVER).maintain_aspect_ratio(true).corner_radius(3.0).paint_at(ui, rect);
                }
                None => {
                    ui.painter().rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
                }
            }
            ui.vertical(|ui| {
                let title = RichText::new(&series.title).family(crate::theme::bold());
                ui.add(egui::Label::new(title).selectable(false));
                let details: Vec<&str> = [series.year.as_str(), series.kind.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
                if !details.is_empty() {
                    ui.weak(details.join(", "));
                }
                ui.horizontal(|ui| {
                    if following {
                        ui.colored_label(crate::theme::palette().positive, "Following");
                    } else {
                        chosen = ui.button("Follow This").clicked();
                    }
                    if !series.url.is_empty() && ui.link("Open on MangaUpdates").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&series.url));
                    }
                });
            });
        });
        ui.add_space(6.0);
        chosen
    }
}
