//! Tidy Up's window. It stays open from start to finish: the steps down the
//! left, with how far each has got, and the step being taken on the right.
//! First it says what's about to be done; then each step shows its
//! look-ups or pages to check, or its progress while the comics are being
//! written; last, what was done.

use std::path::PathBuf;

use egui::{Align2, RichText, Sense, Vec2, vec2};

use super::widgets::{section, window_header};
use super::{
    AniListDialog, BadPagesDialog, BadPagesOutcome, ComicVineDialog, DetailsOutcome, DetailsReview, LookupDialog, MetronFillDialog,
    MetronFillOutcome, ScrapeOutcome, progress_bar,
};
use crate::convert::Stage;
use crate::settings::TidySteps;
use crate::theme;
use crate::tidy::{self, Needs, Step, StepState, TidyRun};

const STEPS_WIDTH: f32 = 230.0;
/// How long a step ignores clicks once shown, so the second click of a
/// double-click on Start or a step's button doesn't land on the next step's.
const SETTLE_SECS: f64 = 0.4;

/// What the right of the window shows.
pub enum TidyView {
    /// What's about to be done, before starting.
    Start,
    /// A step's job is writing the comics.
    Working,
    ComicVine(Box<ComicVineDialog>),
    AniList(Box<AniListDialog>),
    Metron(Box<MetronFillDialog>),
    Details(Box<DetailsReview>),
    BadPages(Box<BadPagesDialog>),
    /// What was done, once finished or stopped.
    Finished,
}

pub enum TidyAction {
    /// Start tidying, taking these steps.
    Start(Vec<Step>),
    /// Change which steps are taken, in Settings.
    Settings,
    /// Close the window, before starting or once finished.
    Close,
    /// Stop tidying part way.
    Stop,
    Lookup(ScrapeOutcome),
    Metron(MetronFillOutcome),
    Details(DetailsOutcome),
    BadPages(BadPagesOutcome),
}

/// The job a step is running, shown in the window.
pub struct JobStatus<'a> {
    pub title: &'a str,
    pub done: usize,
    pub total: usize,
    pub current: &'a str,
    /// What's being done to the current comic, and how much of it is done.
    pub comic: Option<(Stage, f32)>,
    pub cancelling: bool,
}

pub struct TidyWindow {
    /// As picked.
    comics: Vec<PathBuf>,
    needs: Needs,
    /// Once started.
    pub run: Option<TidyRun>,
    pub view: TidyView,
    /// The kind of view last shown, and when it appeared.
    shown: Option<(std::mem::Discriminant<TidyView>, f64)>,
}

impl TidyWindow {
    pub fn new(comics: Vec<PathBuf>, needs: Needs) -> Self {
        Self { comics, needs, run: None, view: TidyView::Start, shown: None }
    }

    pub fn comics(&self) -> &[PathBuf] {
        &self.comics
    }

    /// Started and not yet finished or stopped.
    pub fn is_running(&self) -> bool {
        self.run.is_some() && !matches!(self.view, TidyView::Finished)
    }

    /// `settings` are read every frame, so changing them in Settings shows
    /// here straight away. `job` is the job the current step is running.
    pub fn show(&mut self, ctx: &egui::Context, settings: &TidySteps, job: Option<JobStatus>) -> Option<TidyAction> {
        let screen = ctx.content_rect();
        let size = vec2((screen.width() - 80.0).clamp(760.0, 1400.0), (screen.height() - 100.0).clamp(460.0, 900.0));
        let now = ctx.input(|i| i.time);
        let kind = std::mem::discriminant(&self.view);
        let since = match self.shown {
            Some((shown, since)) if shown == kind => since,
            _ => {
                self.shown = Some((kind, now));
                now
            }
        };
        let settling = now - since < SETTLE_SECS;
        if settling {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SETTLE_SECS));
        }
        let mut action = None;
        egui::Window::new("Tidy Up")
            .id(egui::Id::new("tidy_window"))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .fixed_size(size)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .show(ctx, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                if window_header(ui, "Tidy Up") {
                    action = Some(if self.is_running() { TidyAction::Stop } else { TidyAction::Close });
                }
                let height = ui.available_height();
                ui.horizontal_top(|ui| {
                    ui.set_height(height);
                    let top_down = egui::Layout::top_down(egui::Align::Min);
                    ui.allocate_ui_with_layout(vec2(STEPS_WIDTH, height), top_down, |ui| {
                        ui.set_width(STEPS_WIDTH);
                        self.step_list(ui, settings);
                    });
                    ui.separator();
                    let size = ui.available_size();
                    ui.allocate_ui_with_layout(size, top_down, |ui| {
                        ui.set_width(size.x);
                        if settling {
                            // Ignores input without looking disabled.
                            ui.visuals_mut().disabled_alpha = 1.0;
                            ui.disable();
                        }
                        if let Some(a) = self.step_view(ui, size, settings, job) {
                            action = Some(a);
                        }
                    });
                });
            });
        action
    }

    fn steps(&self, settings: &TidySteps) -> Vec<(Step, StepState)> {
        match &self.run {
            Some(run) => run.states(),
            None => tidy::plan(settings, &self.needs).into_iter().map(|step| (step, StepState::ToDo)).collect(),
        }
    }

    fn step_list(&self, ui: &mut egui::Ui, settings: &TidySteps) {
        ui.weak(tidy::count(self.comics.len()));
        ui.add_space(6.0);
        let steps = self.steps(settings);
        if steps.is_empty() {
            ui.weak("Nothing to do: every step is turned off in Settings or not needed.");
        }
        egui::ScrollArea::vertical().id_salt("tidy_steps").auto_shrink(false).show(ui, |ui| {
            for (number, (step, state)) in steps.iter().enumerate() {
                step_row(ui, number + 1, *step, state);
                ui.add_space(2.0);
            }
        });
    }

    fn step_view(&mut self, ui: &mut egui::Ui, size: Vec2, settings: &TidySteps, job: Option<JobStatus>) -> Option<TidyAction> {
        match &mut self.view {
            TidyView::Start => self.start_page(ui, settings),
            TidyView::Working => working_page(ui, self.run.as_ref().and_then(TidyRun::current_step), job),
            TidyView::ComicVine(dialog) => dialog.contents(ui, size).map(TidyAction::Lookup),
            TidyView::AniList(dialog) => dialog.contents(ui, size).map(TidyAction::Lookup),
            TidyView::Metron(dialog) => dialog.contents(ui, size).map(TidyAction::Metron),
            TidyView::Details(review) => review.contents(ui, size).map(TidyAction::Details),
            TidyView::BadPages(dialog) => dialog.review(ui, size).map(TidyAction::BadPages),
            TidyView::Finished => self.finished_page(ui),
        }
    }

    fn start_page(&self, ui: &mut egui::Ui, settings: &TidySteps) -> Option<TidyAction> {
        let steps = tidy::plan(settings, &self.needs);
        ui.heading("Before Starting");
        ui.add_space(4.0);
        if steps.is_empty() {
            ui.label("There's nothing to do. Turn steps on in Settings, or pick comics that need them.");
        }
        for (number, step) in steps.iter().enumerate() {
            ui.add_space(4.0);
            ui.label(RichText::new(format!("{}. {}", number + 1, step.title())).family(theme::bold()));
            let detail = self.detail(*step, settings);
            if !detail.is_empty() {
                ui.indent(step.title(), |ui| ui.label(RichText::new(detail).small().weak()));
            }
        }
        ui.add_space(10.0);
        ui.label(
            RichText::new(
                "Steps with nothing to do are skipped. The comics stay on To Tidy until every step is done; \
                 stopping part way keeps what's been done so far.",
            )
            .small()
            .weak(),
        );

        let mut action = None;
        footer(ui, |ui| {
            if ui.button("Change Steps…").on_hover_text("Choose the steps in Settings").clicked() {
                action = Some(TidyAction::Settings);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!steps.is_empty(), egui::Button::new("Start")).clicked() {
                    action = Some(TidyAction::Start(steps.clone()));
                }
                if ui.button("Cancel").clicked() {
                    action = Some(TidyAction::Close);
                }
            });
        });
        action
    }

    /// What a step will do to these comics.
    fn detail(&self, step: Step, settings: &TidySteps) -> String {
        let total = self.comics.len();
        match step {
            Step::ConvertToCbz => {
                let which = match (self.needs.to_convert, total) {
                    (1, 1) => "It isn't a CBZ yet.".to_owned(),
                    (n, t) if n == t => format!("None of the {t} are CBZs yet."),
                    (1, t) => format!("1 of the {t} isn't a CBZ yet."),
                    (n, t) => format!("{n} of the {t} aren't CBZs yet."),
                };
                format!("{which} {}", step.detail())
            }
            Step::Compress => {
                let options = settings.compress_options;
                let quality = if options.lossless { "Lossless.".to_owned() } else { format!("Quality {}.", options.quality) };
                match (self.needs.uncompressed, total) {
                    (n, t) if n == t => quality,
                    (n, _) => format!("{} not compressed yet. {quality}", tidy::count(n)),
                }
            }
            _ => step.detail().to_owned(),
        }
    }

    fn finished_page(&self, ui: &mut egui::Ui) -> Option<TidyAction> {
        let Some(run) = &self.run else { return Some(TidyAction::Close) };
        let (tidied, errors) = run.outcome();
        if run.is_stopped() {
            ui.heading("Stopped Tidying Up");
            ui.label("What was done so far is kept. The comics stay on To Tidy, to tidy up again.");
        } else {
            ui.heading(format!("Tidied Up {}", title_count(tidied.len())));
            ui.label(match tidied.len() {
                0 => "",
                1 => "It's been taken off To Tidy.",
                _ => "They've been taken off To Tidy.",
            });
        }
        ui.add_space(4.0);
        ui.weak("What each step did is shown on the left.");
        if !errors.is_empty() {
            section(ui, &format!("Couldn't be tidied up ({})", errors.len()));
            ui.weak("They stay on To Tidy.");
            egui::ScrollArea::vertical().id_salt("tidy_errors").max_height(ui.available_height() - 60.0).show(ui, |ui| {
                for (path, error) in errors {
                    ui.add_space(4.0);
                    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                    ui.label(RichText::new(name).family(theme::bold())).on_hover_text(path.display().to_string());
                    ui.colored_label(theme::palette().negative, error);
                }
            });
        }
        let mut action = None;
        footer(ui, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    action = Some(TidyAction::Close);
                }
            });
        });
        action
    }
}

/// A step's job running: what it's doing and how far it's got.
fn working_page(ui: &mut egui::Ui, step: Option<Step>, job: Option<JobStatus>) -> Option<TidyAction> {
    ui.heading(step.map_or("Tidy Up", Step::title));
    ui.add_space(8.0);
    let mut action = None;
    match &job {
        Some(job) => {
            let width = ui.available_width().min(520.0);
            let comic = job.comic.map(|(stage, done)| (done, comic_progress(stage, done)));
            // With only one comic, its progress is the job's.
            let text = match &comic {
                Some((_, text)) if job.total == 1 => text.clone(),
                _ => format!("{} {}/{}", job.title, job.done, job.total),
            };
            progress_bar(ui, width, job_fraction(job.done, job.total, job.comic), &text);
            ui.add_space(4.0);
            let current = if job.cancelling { "Stopping after the current comic…" } else { job.current };
            ui.add(egui::Label::new(RichText::new(current).weak()).truncate());
            if let Some((done, text)) = comic
                && job.total > 1
            {
                ui.add_space(4.0);
                progress_bar(ui, width, done, &text);
            }
        }
        None => {
            ui.spinner();
        }
    }
    let cancelling = job.as_ref().is_some_and(|j| j.cancelling);
    footer(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let stop = ui
                .add_enabled(!cancelling, egui::Button::new("Stop Tidying"))
                .on_hover_text("Stops after the current comic. What's been done is kept, and the comics stay on To Tidy");
            if stop.clicked() {
                action = Some(TidyAction::Stop);
            }
        });
    });
    action
}

/// A step in the list: its number, title and how far it's got.
fn step_row(ui: &mut egui::Ui, number: usize, step: Step, state: &StepState) {
    let palette = theme::palette();
    let visuals = ui.visuals().clone();
    let current = matches!(state, StepState::Current);
    let frame = egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(6, 5))
        .corner_radius(4.0)
        .fill(if current { visuals.faint_bg_color } else { egui::Color32::TRANSPARENT });
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            // A numbered dot, coloured by how far the step has got.
            let (fill, text) = match state {
                StepState::Done(_) => (palette.positive, palette.selection_fg),
                StepState::Current => (palette.selection_bg, palette.selection_fg),
                _ => (visuals.widgets.inactive.bg_fill, visuals.weak_text_color()),
            };
            let (rect, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 10.0, fill);
            let font = egui::TextStyle::Small.resolve(ui.style());
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, number.to_string(), font, text);

            ui.vertical(|ui| {
                let title = RichText::new(step.title());
                let title = match state {
                    StepState::Current => title.family(theme::bold()),
                    StepState::Skipped(_) | StepState::NotDone => title.weak(),
                    _ => title,
                };
                ui.label(title);
                let (text, color) = match state {
                    StepState::ToDo => return,
                    StepState::Current => ("In progress".to_owned(), palette.focus),
                    StepState::Done(summary) => (summary.clone(), visuals.weak_text_color()),
                    StepState::Skipped(reason) => (format!("Skipped: {reason}"), visuals.weak_text_color()),
                    StepState::NotDone => ("Not done".to_owned(), visuals.weak_text_color()),
                };
                ui.label(RichText::new(text).small().color(color));
            });
        });
    });
}

/// Buttons along the bottom of the step's side, below a separator.
fn footer(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        ui.horizontal(add);
        ui.separator();
    });
}

/// "1 Comic", "3 Comics".
fn title_count(n: usize) -> String {
    if n == 1 { "1 Comic".to_owned() } else { format!("{n} Comics") }
}

/// How much of a job is done, counting what's been done to the current comic.
pub fn job_fraction(done: usize, total: usize, comic: Option<(Stage, f32)>) -> f32 {
    if total == 0 { 0.0 } else { (done as f32 + comic.map_or(0.0, |(_, done)| done)) / total as f32 }
}

/// "Unpacking 23%": what's being done, and how much of the whole comic is
/// done. Only says 100% once it is.
pub fn comic_progress(stage: Stage, done: f32) -> String {
    format!("{} {}%", stage.title(), (done * 100.0) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_the_current_comic() {
        assert_eq!(job_fraction(0, 1, Some((Stage::Saving, 0.5))), 0.5);
        assert_eq!(job_fraction(1, 4, Some((Stage::Compressing, 0.5))), 0.375);
        assert_eq!(job_fraction(1, 4, None), 0.25);
        assert_eq!(job_fraction(0, 0, None), 0.0);
        assert_eq!(comic_progress(Stage::Unpacking, 0.239), "Unpacking 23%");
    }
}
