//! Tidy Up's Check Details step: each comic's details as they are after the
//! look-ups, to check and edit by hand before going on. The comics are
//! listed on the left and the one picked is shown in the Edit Info form on
//! the right. Edits are kept while moving between comics, and nothing is
//! written until Save and Continue.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use egui::{RichText, Vec2, vec2};

use super::widgets;
use super::{FieldValues, InfoEditor};
use crate::theme;
use crate::util::natural_cmp;

const LIST_WIDTH: f32 = 240.0;

pub enum DetailsOutcome {
    /// Write these changes, per comic, then go on.
    Save(Vec<(PathBuf, FieldValues)>),
    /// Go on: nothing was changed.
    Continue,
    /// Go on without writing the changes made.
    Skip,
    /// Stop tidying.
    Stop,
}

/// A comic to check: its path and the form holding its details.
pub struct DetailsItem {
    pub path: PathBuf,
    pub editor: InfoEditor,
}

pub struct DetailsReview {
    items: Vec<DetailsItem>,
    selected: usize,
}

impl DetailsReview {
    pub fn new(mut items: Vec<DetailsItem>) -> Self {
        items.sort_by(|a, b| natural_cmp(&file_name(&a.path), &file_name(&b.path)));
        Self { items, selected: 0 }
    }

    /// Fills `size` of Tidy Up's window.
    pub fn contents(&mut self, ui: &mut egui::Ui, size: Vec2) -> Option<DetailsOutcome> {
        let top = ui.cursor().top();
        ui.horizontal(|ui| {
            ui.heading("Check Details");
            ui.weak(crate::tidy::count(self.items.len()));
        });
        ui.label(
            RichText::new(
                "Each comic's details as they are now. Edit any that are wrong or missing; \
                 nothing is written until Save and Continue.",
            )
            .small()
            .weak(),
        );
        ui.separator();
        // Room for the footer below.
        let height = (size.y - (ui.cursor().top() - top) - 44.0).max(200.0);
        ui.horizontal_top(|ui| {
            ui.set_height(height);
            let top_down = egui::Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(vec2(LIST_WIDTH, height), top_down, |ui| {
                ui.set_width(LIST_WIDTH);
                self.comic_list(ui);
            });
            ui.separator();
            let width = ui.available_width();
            ui.allocate_ui_with_layout(vec2(width, height), top_down, |ui| {
                ui.set_width(width);
                self.form(ui, height);
            });
        });
        ui.separator();
        self.footer(ui)
    }

    fn comic_list(&mut self, ui: &mut egui::Ui) {
        let palette = theme::palette();
        egui::ScrollArea::vertical().id_salt("details_comics").auto_shrink(false).show(ui, |ui| {
            for (i, item) in self.items.iter().enumerate() {
                let response = ui.add(widgets::selectable(self.selected == i, file_name(&item.path).into_owned()));
                if response.on_hover_text(item.path.display().to_string()).clicked() {
                    self.selected = i;
                }
                let (text, color) = match (item.editor.is_valid(), item.editor.changed_count()) {
                    (false, _) => ("Has a field that isn't valid".to_owned(), palette.negative),
                    (true, 0) => ("Unchanged".to_owned(), ui.visuals().weak_text_color()),
                    (true, 1) => ("1 field changed".to_owned(), ui.visuals().warn_fg_color),
                    (true, n) => (format!("{n} fields changed"), ui.visuals().warn_fg_color),
                };
                ui.indent(i, |ui| ui.label(RichText::new(text).small().color(color)));
                ui.add_space(2.0);
            }
        });
    }

    fn form(&mut self, ui: &mut egui::Ui, height: f32) {
        let Some(item) = self.items.get_mut(self.selected) else {
            ui.weak("No comics to check.");
            return;
        };
        let top = ui.cursor().top();
        item.editor.tabs(ui);
        ui.add_space(6.0);
        // Each comic's form keeps its own scroll position.
        ui.push_id(&item.path, |ui| item.editor.form(ui, height - (ui.cursor().top() - top)));
    }

    fn footer(&self, ui: &mut egui::Ui) -> Option<DetailsOutcome> {
        let changed = self.items.iter().filter(|i| i.editor.changed_count() > 0).count();
        let valid = self.items.iter().all(|i| i.editor.is_valid());
        let mut outcome = None;
        ui.horizontal(|ui| {
            let note = match changed {
                0 => "Nothing changed".to_owned(),
                n => format!("{} changed", crate::tidy::count(n)),
            };
            ui.label(RichText::new(note).small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if changed == 0 {
                    if ui.button("Continue").on_hover_text("Go on to the next step").clicked() {
                        outcome = Some(DetailsOutcome::Continue);
                    }
                } else {
                    let label = match changed {
                        1 => "Save 1 Comic and Continue".to_owned(),
                        n => format!("Save {n} Comics and Continue"),
                    };
                    let save = ui
                        .add_enabled(valid, egui::Button::new(label))
                        .on_disabled_hover_text("Fix the fields that aren't valid first");
                    if save.clicked() {
                        outcome = Some(DetailsOutcome::Save(self.to_save()));
                    }
                    if ui.button("Continue Without Saving").clicked() {
                        outcome = Some(DetailsOutcome::Skip);
                    }
                }
                if ui.button("Stop Tidying").on_hover_text("The comics stay on To Tidy").clicked() {
                    outcome = Some(DetailsOutcome::Stop);
                }
            });
        });
        outcome
    }

    /// The changes to write, for each comic that has any.
    fn to_save(&self) -> Vec<(PathBuf, FieldValues)> {
        self.items
            .iter()
            .map(|item| (item.path.clone(), item.editor.changes()))
            .filter(|(_, changes)| !changes.is_empty())
            .collect()
    }
}

fn file_name(path: &Path) -> Cow<'_, str> {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comicinfo::ComicInfo;

    fn item(path: &str, series: &str) -> DetailsItem {
        let mut info = ComicInfo::default();
        info.set("Series", series);
        DetailsItem { path: PathBuf::from(path), editor: InfoEditor::new(vec![PathBuf::from(path)], &[info], None, "ComicVine") }
    }

    #[test]
    fn saves_only_the_comics_changed() {
        let mut review = DetailsReview::new(vec![item("/b.cbz", "Sga"), item("/a.cbz", "Saga")]);
        assert_eq!(review.items[0].path, PathBuf::from("/a.cbz"), "in file name order");
        assert!(review.to_save().is_empty());
        review.items[1].editor.fill(&[("Series", "Saga".to_owned()), ("Number", "2".to_owned())]);
        let saved = review.to_save();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].0, PathBuf::from("/b.cbz"));
        let mut fields: Vec<_> = saved[0].1.clone();
        fields.sort();
        assert_eq!(fields, [("Number", "2".to_owned()), ("Series", "Saga".to_owned())]);
    }
}

