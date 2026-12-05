//! Says what Tidy Up is about to do to the picked comics, before it starts.

use std::path::PathBuf;

use egui::RichText;

use crate::settings::TidySteps;
use crate::tidy::{self, Step};

pub enum TidyOutcome {
    Start { comics: Vec<PathBuf>, steps: Vec<Step> },
    /// Change which steps are taken.
    Settings,
    Cancel,
}

pub struct TidyDialog {
    comics: Vec<PathBuf>,
    has_comics: bool,
    has_manga: bool,
}

impl TidyDialog {
    pub fn new(comics: Vec<PathBuf>, has_comics: bool, has_manga: bool) -> Self {
        Self { comics, has_comics, has_manga }
    }

    /// `settings` are read every frame, so changing them in Settings shows here straight away.
    pub fn show(&mut self, ctx: &egui::Context, settings: &TidySteps) -> Option<TidyOutcome> {
        let steps = tidy::plan(settings, self.has_comics, self.has_manga);
        let modal = egui::Modal::new(egui::Id::new("tidy_dialog")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.heading("Tidy Up");
            let count = match self.comics.len() {
                1 => "1 comic".to_owned(),
                n => format!("{n} comics"),
            };
            ui.label(RichText::new(count).weak());
            ui.separator();

            if steps.is_empty() {
                ui.label("Every step is turned off in Settings.");
            }
            for (number, step) in steps.iter().enumerate() {
                ui.label(format!("{}. {}", number + 1, step.title()));
                let detail = match step {
                    Step::Compress => compress_detail(settings),
                    _ => step.detail().to_owned(),
                };
                if !detail.is_empty() {
                    ui.indent(step.title(), |ui| ui.label(RichText::new(detail).small().weak()));
                }
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Steps that don't need doing are skipped. The comics stay on To Tidy until every step is done; \
                     stopping part way keeps what's been done so far.",
                )
                .small()
                .weak(),
            );
            ui.separator();

            let mut outcome = None;
            ui.horizontal(|ui| {
                if ui.button("Change Steps…").on_hover_text("Choose the steps in Settings").clicked() {
                    outcome = Some(TidyOutcome::Settings);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!steps.is_empty(), egui::Button::new("Start")).clicked() {
                        outcome = Some(TidyOutcome::Start { comics: self.comics.clone(), steps: steps.clone() });
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Some(TidyOutcome::Cancel);
                    }
                });
            });
            outcome
        });

        if modal.should_close() {
            return Some(TidyOutcome::Cancel);
        }
        modal.inner
    }
}

fn compress_detail(settings: &TidySteps) -> String {
    let options = settings.compress_options;
    if options.lossless { "Lossless.".to_owned() } else { format!("Quality {}.", options.quality) }
}
