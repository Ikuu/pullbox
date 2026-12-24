//! What the ComicVine and AniList dialogs share: comics down the left, the
//! selected one's search and match on the right, and buttons along the
//! bottom.

use std::path::PathBuf;

use egui::{RichText, Ui, Vec2};

use super::widgets;

pub type FieldValues = Vec<(&'static str, String)>;

pub enum ScrapeOutcome {
    /// Metadata to write, per comic.
    Apply(Vec<(PathBuf, FieldValues)>),
    /// Tidy Up: go on to the next step without applying anything.
    Skip,
    Cancel,
}

const SUMMARY_PREVIEW_CHARS: usize = 600;

/// The state both dialogs keep.
pub struct Frame {
    /// Which comic's details are shown.
    pub selected: usize,
    /// Text of the button that applies the matches.
    apply_label: &'static str,
    /// A step of Tidy Up, which can be skipped.
    tidy: bool,
    /// Height of the last match preview shown, measured so the results can
    /// take the rest.
    preview_height: Option<f32>,
}

impl Frame {
    pub fn new(apply_label: &'static str) -> Self {
        Self { selected: 0, apply_label, tidy: false, preview_height: None }
    }

    pub fn preview_height(&self, sizes: Sizes) -> f32 {
        self.preview_height.unwrap_or(sizes.cover_height())
    }

    /// Call after drawing the preview from `top` down. Anything but a match
    /// keeps the preview's space, so the dialog doesn't resize as one loads.
    pub fn settle_preview(&mut self, ui: &mut Ui, top: f32, matched: bool, sizes: Sizes) {
        if matched {
            widgets::remember_height(ui, &mut self.preview_height, top);
        } else {
            widgets::pad_to_height(ui, top, self.preview_height(sizes));
        }
    }
}

/// Sizes derived from the window, so the dialog always fits on screen.
#[derive(Clone, Copy)]
pub struct Sizes {
    width: f32,
    /// Height available between the header and footer.
    body_height: f32,
}

impl Sizes {
    /// Room for the title, separators and footer buttons, and around the dialog.
    const CHROME_HEIGHT: f32 = 150.0;
    /// Room for the separator and buttons below, in Tidy Up's window.
    const FOOTER_HEIGHT: f32 = 44.0;
    /// Tall enough for a match preview and a page of results; any taller and
    /// the results list just grows.
    const MAX_BODY_HEIGHT: f32 = 640.0;
    /// The separator between the results and the match preview, with slack
    /// so the details don't need to scroll.
    const SEPARATOR_HEIGHT: f32 = 20.0;

    fn for_screen(screen: egui::Rect) -> Self {
        Self {
            width: (screen.width() - 60.0).clamp(500.0, 1000.0),
            body_height: (screen.height() - Self::CHROME_HEIGHT).clamp(200.0, Self::MAX_BODY_HEIGHT),
        }
    }

    /// To fill `size` of Tidy Up's window, `header` of whose height is taken.
    fn for_area(size: Vec2, header: f32) -> Self {
        Self { width: size.x, body_height: (size.y - header - Self::FOOTER_HEIGHT).max(200.0) }
    }

    fn list_width(self) -> f32 {
        (self.width * 0.34).min(340.0)
    }

    /// The results get whatever the rows above them (`above`) and the match
    /// preview leave.
    pub fn results_height(self, above: f32, preview: f32) -> f32 {
        (self.body_height - above - preview - Self::SEPARATOR_HEIGHT).max(150.0)
    }

    pub fn cover_height(self) -> f32 {
        (self.body_height * 0.45).min(260.0)
    }
}

/// How far a comic's look-up has got.
pub enum Progress {
    Searching,
    /// What it was found to be.
    Matched(String),
    NoMatch,
    Failed,
}

/// A comic in the list on the left.
pub struct Row<'a> {
    pub file_name: &'a str,
    pub progress: Progress,
    /// Whether to apply its match.
    pub apply: &'a mut bool,
}

pub trait LookupDialog {
    /// Where it looks comics up.
    const SOURCE: &'static str;

    fn frame(&mut self) -> &mut Frame;
    fn receive_events(&mut self);
    fn rows(&mut self) -> Vec<Row<'_>>;
    /// The selected comic's search, results and match.
    fn item_details(&mut self, ui: &mut Ui, sizes: Sizes);
    /// The metadata of each match that's to be applied.
    fn to_apply(&self) -> Vec<(PathBuf, FieldValues)>;

    /// Makes it a step of Tidy Up: it can be skipped, and Cancel stops tidying.
    fn in_tidy_up(mut self) -> Self
    where
        Self: Sized,
    {
        self.frame().tidy = true;
        self
    }

    fn show(&mut self, ctx: &egui::Context) -> Option<ScrapeOutcome> {
        let sizes = Sizes::for_screen(ctx.content_rect());
        let modal = egui::Modal::new(egui::Id::new((Self::SOURCE, "dialog"))).show(ctx, |ui| {
            ui.set_width(sizes.width);
            self.header(ui);
            self.body(ui, sizes);
            self.footer(ui)
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(ScrapeOutcome::Cancel);
        }
        modal.inner
    }

    /// The dialog's contents, filling `size` of Tidy Up's window.
    fn contents(&mut self, ui: &mut Ui, size: Vec2) -> Option<ScrapeOutcome> {
        let top = ui.cursor().top();
        self.header(ui);
        let sizes = Sizes::for_area(size, ui.cursor().top() - top);
        ui.scope(|ui| {
            // Keeps the footer at the bottom however little there is to show.
            ui.set_min_height(sizes.body_height);
            self.body(ui, sizes);
        });
        self.footer(ui)
    }

    fn header(&mut self, ui: &mut Ui) {
        self.receive_events();
        ui.horizontal(|ui| {
            let rows = self.rows();
            ui.heading(Self::SOURCE);
            ui.label(RichText::new(progress_text(&rows)).weak());
            if rows.iter().any(|row| matches!(row.progress, Progress::Searching)) {
                ui.spinner();
            }
        });
        ui.separator();
    }

    fn body(&mut self, ui: &mut Ui, sizes: Sizes) {
        ui.horizontal_top(|ui| {
            ui.set_max_height(sizes.body_height);
            let selected = self.frame().selected;
            let mut clicked = None;
            ui.vertical(|ui| {
                ui.set_width(sizes.list_width());
                egui::ScrollArea::vertical()
                    .id_salt((Self::SOURCE, "items"))
                    .max_height(sizes.body_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| clicked = item_list(ui, &mut self.rows(), selected));
            });
            if let Some(index) = clicked {
                self.frame().selected = index;
            }
            ui.separator();
            // Scrolls if the details don't fit, e.g. on a short window.
            // The explicit vertical layout matters: a scroll area inherits
            // the surrounding (horizontal) layout otherwise.
            let details_width = ui.available_width();
            egui::ScrollArea::vertical()
                .id_salt((Self::SOURCE, "details"))
                .max_height(sizes.body_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(details_width);
                        self.item_details(ui, sizes);
                    });
                });
        });
    }

    fn footer(&mut self, ui: &mut Ui) -> Option<ScrapeOutcome> {
        ui.separator();
        let mut outcome = None;
        let count = applied(&self.rows());
        let (apply_label, tidy) = (self.frame().apply_label, self.frame().tidy);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Only fields {} has values for are changed.", Self::SOURCE)).small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let apply = egui::Button::new(match count {
                    1 => apply_label.to_owned(),
                    _ => format!("{apply_label} ({count} comics)"),
                });
                if ui.add_enabled(count > 0, apply).clicked() {
                    outcome = Some(ScrapeOutcome::Apply(self.to_apply()));
                }
                if tidy && ui.button("Skip").on_hover_text("Go on to the next step without changing these comics").clicked() {
                    outcome = Some(ScrapeOutcome::Skip);
                }
                if ui.button(if tidy { "Stop Tidying" } else { "Cancel" }).clicked() {
                    outcome = Some(ScrapeOutcome::Cancel);
                }
            });
        });
        outcome
    }
}

/// How many matches are to be applied.
fn applied(rows: &[Row]) -> usize {
    rows.iter().filter(|row| *row.apply && matches!(row.progress, Progress::Matched(_))).count()
}

fn progress_text(rows: &[Row]) -> String {
    let pending = rows.iter().filter(|row| matches!(row.progress, Progress::Searching)).count();
    let matched = rows.iter().filter(|row| matches!(row.progress, Progress::Matched(_))).count();
    let mut text = format!("{matched} of {} matched", rows.len());
    if pending > 0 {
        text += &format!(", {pending} searching…");
    }
    text
}

/// Returns the comic that was clicked on.
fn item_list(ui: &mut Ui, rows: &mut [Row], selected: usize) -> Option<usize> {
    let mut clicked = None;
    for (index, row) in rows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let matched = matches!(row.progress, Progress::Matched(_));
            ui.add_enabled(matched, egui::Checkbox::without_text(row.apply)).on_hover_text("Apply this match");
            ui.vertical(|ui| {
                if ui.add(widgets::selectable(selected == index, row.file_name)).clicked() {
                    clicked = Some(index);
                }
                let status = match &row.progress {
                    Progress::Searching => return widgets::loading_small(ui, "Searching…"),
                    Progress::Matched(what) => format!("✔ {what}"),
                    Progress::NoMatch => "✖ No match".to_owned(),
                    Progress::Failed => "⚠ Error".to_owned(),
                };
                ui.label(RichText::new(status).small());
            });
        });
        ui.add_space(2.0);
    }
    clicked
}

/// A match's cover beside its details. `fields` are the ones to show, with
/// their labels.
pub fn match_preview(
    ui: &mut Ui,
    source: &str,
    cover: Option<&str>,
    link: &str,
    fields: &[(&str, &str)],
    values: &FieldValues,
    cover_height: f32,
) {
    let value = |field: &str| values.iter().find(|(f, _)| *f == field).map_or("", |(_, v)| v.as_str());

    ui.horizontal_top(|ui| {
        if let Some(url) = cover {
            ui.add(egui::Image::new(url).max_height(cover_height).max_width(cover_height / 1.5));
        }
        ui.vertical(|ui| {
            // Long values (titles, credit lists) wrap beside the cover rather
            // than widening the dialog. Leaves room for the label column.
            let value_width = (ui.available_width() - 80.0).max(100.0);
            egui::Grid::new((source, "preview")).num_columns(2).spacing([12.0, 4.0]).max_col_width(value_width).show(ui, |ui| {
                for (field, label) in fields {
                    ui.label(RichText::new(*label).weak());
                    ui.add(egui::Label::new(value(field)).wrap());
                    ui.end_row();
                }
            });
            let summary = value("Summary");
            if !summary.is_empty() {
                ui.add_space(6.0);
                let preview: String = summary.chars().take(SUMMARY_PREVIEW_CHARS).collect();
                let ellipsis = if summary.chars().count() > SUMMARY_PREVIEW_CHARS { "…" } else { "" };
                ui.label(RichText::new(format!("{preview}{ellipsis}")).small());
            }
            if !link.is_empty() {
                ui.hyperlink_to(format!("View on {source}"), link);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_matches_that_are_ticked() {
        let mut ticks = [true, true, false];
        let progress = [Progress::Matched("Saga #1".into()), Progress::Searching, Progress::Matched("Saga #2".into())];
        let rows: Vec<Row> =
            ticks.iter_mut().zip(progress).map(|(apply, progress)| Row { file_name: "a.cbz", progress, apply }).collect();
        // One being matched again keeps its tick, but has nothing to apply yet.
        assert_eq!(applied(&rows), 1);
        assert_eq!(progress_text(&rows), "2 of 3 matched, 1 searching…");
    }
}
