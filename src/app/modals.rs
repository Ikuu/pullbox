//! Dialogs that take over the window until they're closed.

use super::*;

/// These stack: a look-up opened from the editor goes on top of it, and
/// Settings on top of that if an API key is needed. Only the top one is
/// shown, so two never react to the same key.
pub(super) enum Modal {
    Editor(InfoEditor),
    /// Fills the form of an editor below it, or else saves what it finds.
    ComicVine(ComicVineDialog),
    /// Likewise, for manga.
    AniList(AniListDialog),
    MetronFill(MetronFillDialog),
    Settings(Box<SettingsDialog>),
    Compress(CompressDialog),
    PageEditor(Box<PageEditor>),
    StoryArcs(StoryArcsDialog),
    About(AboutDialog),
    AddFolder(AddFolderDialog),
    /// What the last scan or job couldn't process (`errors`).
    Errors,
    /// The user tried to quit while a job was running and is being asked.
    Quit,
}

impl PullboxApp {
    /// Whether what's behind should be left alone.
    pub(super) fn modal_open(&self) -> bool {
        !self.modals.is_empty() || self.reading.is_some()
    }

    pub(super) fn show_modal(&mut self, ctx: &egui::Context) {
        match self.modals.last_mut() {
            Some(Modal::Editor(_)) => self.show_editor(ctx),
            Some(Modal::ComicVine(_) | Modal::AniList(_)) => self.show_lookup(ctx),
            Some(Modal::MetronFill(_)) => self.show_metron_fill(ctx),
            Some(Modal::Settings(_)) => self.show_settings_dialog(ctx),
            Some(Modal::Compress(_)) => self.show_compress_dialog(ctx),
            Some(Modal::PageEditor(_)) => self.show_page_editor(ctx),
            Some(Modal::StoryArcs(_)) => self.show_story_arcs(ctx),
            Some(Modal::AddFolder(_)) => self.show_add_folder_dialog(ctx),
            Some(Modal::Errors) => self.show_errors_dialog(ctx),
            Some(Modal::Quit) => self.show_quit(ctx),
            Some(Modal::About(about)) => {
                if about.show(ctx) {
                    self.modals.pop();
                }
            }
            None => {}
        }
    }

    /// Opens Settings, with `message` saying why if it wasn't asked for.
    pub(super) fn open_settings(&mut self, message: Option<&str>) {
        let dialog = SettingsDialog::new(self.settings.clone(), message.map(str::to_owned));
        self.modals.push(Modal::Settings(Box::new(dialog)));
    }

    fn show_errors_dialog(&mut self, ctx: &egui::Context) {
        if self.errors.as_ref().is_none_or(|dialog| dialog.show(ctx)) {
            // Seen; nothing left to offer until the next scan or job.
            self.errors = None;
            self.modals.pop();
        }
    }

    /// Asks before quitting mid-job, so a comic isn't left half-rewritten.
    pub(super) fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.job.is_none() {
            self.modals.retain(|modal| !matches!(modal, Modal::Quit));
            if self.quit_when_idle {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.quit_when_idle && !matches!(self.modals.last(), Some(Modal::Quit)) {
                self.modals.push(Modal::Quit);
            }
        }
    }

    fn show_quit(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        match show_quit_dialog(ctx, job.handle.kind.title()) {
            Some(QuitOutcome::StopAndQuit) => {
                job.handle.cancel();
                self.quit_when_idle = true;
                self.modals.pop();
            }
            Some(QuitOutcome::KeepRunning) => {
                self.modals.pop();
            }
            None => {}
        }
    }
}
