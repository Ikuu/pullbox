//! The Settings dialog.

use crate::comicvine::API_KEY_URL;
use crate::metron;
use crate::settings::{Settings, ViewMode};

pub enum SettingsOutcome {
    Save(Settings),
    Cancel,
}

pub struct SettingsDialog {
    settings: Settings,
    show_key: bool,
    show_password: bool,
    show_suwayomi_password: bool,
    /// Shown above the form, e.g. why the dialog was opened.
    message: Option<String>,
}

impl SettingsDialog {
    pub fn new(settings: Settings, message: Option<String>) -> Self {
        Self { settings, show_key: false, show_password: false, show_suwayomi_password: false, message }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<SettingsOutcome> {
        let modal = egui::Modal::new(egui::Id::new("settings_dialog")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Settings");
            if let Some(message) = &self.message {
                ui.colored_label(ui.visuals().warn_fg_color, message);
            }
            ui.separator();

            ui.strong("Default view");
            ui.horizontal(|ui| {
                for mode in [ViewMode::List, ViewMode::Grid] {
                    ui.radio_value(&mut self.settings.default_view, mode, mode.label());
                }
            });
            ui.add_space(8.0);

            ui.strong("Recently Added");
            ui.horizontal(|ui| {
                ui.label("Show comics added in the last");
                ui.add(egui::DragValue::new(&mut self.settings.recent_days).range(1..=3650));
                ui.label("days");
            });
            ui.add_space(8.0);

            ui.strong("ComicVine API key");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.comicvine_api_key)
                        .password(!self.show_key)
                        .desired_width(340.0),
                );
                ui.checkbox(&mut self.show_key, "Show");
            });
            ui.hyperlink_to("Get a free API key", API_KEY_URL);
            ui.add_space(8.0);

            ui.strong("Metron account (optional)");
            ui.label(
                egui::RichText::new(
                    "Lets the pull list show whether a series is still going and issues announced before \
                     ComicVine lists them.",
                )
                .small()
                .weak(),
            );
            egui::Grid::new("metron_login").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                ui.label("Username");
                ui.add(egui::TextEdit::singleline(&mut self.settings.metron_username).desired_width(240.0));
                ui.end_row();
                ui.label("Password");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.metron_password)
                            .password(!self.show_password)
                            .desired_width(240.0),
                    );
                    ui.checkbox(&mut self.show_password, "Show");
                });
                ui.end_row();
            });
            ui.hyperlink_to("Make a free account", metron::SIGN_UP_URL);
            ui.add_space(8.0);

            ui.strong("Suwayomi server (optional)");
            ui.label(
                egui::RichText::new(
                    "Lets the pull list show new chapters of followed manga from the sources your Suwayomi \
                     server reads, alongside MangaUpdates. Leave the username empty if it has no login.",
                )
                .small()
                .weak(),
            );
            egui::Grid::new("suwayomi_login").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                ui.label("Address");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.suwayomi_url)
                        .hint_text("https://manga.example.com")
                        .desired_width(240.0),
                );
                ui.end_row();
                ui.label("Username");
                ui.add(egui::TextEdit::singleline(&mut self.settings.suwayomi_username).desired_width(240.0));
                ui.end_row();
                ui.label("Password");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.suwayomi_password)
                            .password(!self.show_suwayomi_password)
                            .desired_width(240.0),
                    );
                    ui.checkbox(&mut self.show_suwayomi_password, "Show");
                });
                ui.end_row();
            });
            ui.separator();

            let mut outcome = None;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Save").clicked() {
                    self.settings.comicvine_api_key = self.settings.comicvine_api_key.trim().to_owned();
                    self.settings.metron_username = self.settings.metron_username.trim().to_owned();
                    self.settings.suwayomi_url = self.settings.suwayomi_url.trim().trim_end_matches('/').to_owned();
                    self.settings.suwayomi_username = self.settings.suwayomi_username.trim().to_owned();
                    outcome = Some(SettingsOutcome::Save(self.settings.clone()));
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(SettingsOutcome::Cancel);
                }
            });
            outcome
        });

        if modal.should_close() {
            return Some(SettingsOutcome::Cancel);
        }
        modal.inner
    }
}
