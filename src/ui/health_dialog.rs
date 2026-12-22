//! The Check Archives window: comics that can't be read, pages that aren't
//! images, junk files and wrong page counts. It isn't modal, so comics it
//! lists can be opened in the library while it stays up.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::RichText;
use rayon::prelude::*;

use super::widgets::window_header;
use crate::archive::Format;
use crate::archive::health::{self, Problem};
use crate::theme;
use crate::util::run_worker;

/// Comics checked at once. The library is often on a network share, where
/// a few reads at a time help but many just queue up.
const PARALLEL_CHECKS: usize = 4;

pub enum HealthOutcome {
    Close,
    /// Select this comic in the library.
    Show(PathBuf),
    EditPages(PathBuf),
    /// Remove junk files and correct page counts in these comics.
    Fix(Vec<PathBuf>),
}

struct Finding {
    path: PathBuf,
    format: Format,
    problems: Vec<Problem>,
}

impl Finding {
    /// Fixes that rewriting the archive can make, for CBZs.
    fn can_fix(&self) -> bool {
        self.format == Format::Cbz && self.problems.iter().any(Problem::is_fixable)
    }
}

struct Run {
    results: Receiver<(usize, Vec<Problem>)>,
    stop: Arc<AtomicBool>,
}

pub struct HealthDialog {
    /// What's being checked, e.g. "the whole library".
    scope: String,
    comics: Vec<(PathBuf, Format)>,
    full: bool,
    findings: Vec<Finding>,
    checked: usize,
    run: Option<Run>,
    stopped: bool,
    /// Comics being fixed: their fixable problems are no longer listed.
    fixing: HashSet<PathBuf>,
}

impl Drop for HealthDialog {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl HealthDialog {
    pub fn new(scope: String, comics: Vec<(PathBuf, Format)>, ctx: &egui::Context) -> Self {
        let mut dialog = Self {
            scope,
            comics,
            full: false,
            findings: Vec::new(),
            checked: 0,
            run: None,
            stopped: false,
            fixing: HashSet::new(),
        };
        dialog.start(ctx);
        dialog
    }

    fn start(&mut self, ctx: &egui::Context) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
        self.findings.clear();
        self.fixing.clear();
        self.checked = 0;
        self.stopped = false;

        let (tx, results) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let paths: Vec<PathBuf> = self.comics.iter().map(|(path, _)| path.clone()).collect();
        let (full, ctx, halt) = (self.full, ctx.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(PARALLEL_CHECKS).build() else { return };
            pool.install(|| {
                paths.par_iter().enumerate().for_each_with(tx, |tx, (i, path)| {
                    if halt.load(Ordering::Relaxed) {
                        return;
                    }
                    let problems = run_worker(|| Ok(health::check(path, full)));
                    let _ = tx.send((i, problems.unwrap_or_else(|e| vec![Problem::Unreadable(format!("{e:#}"))])));
                    ctx.request_repaint();
                });
            });
        });
        self.run = Some(Run { results, stop });
    }

    fn poll(&mut self) {
        let Some(run) = &self.run else { return };
        let ended = loop {
            let (i, problems) = match run.results.try_recv() {
                Ok(result) => result,
                Err(e) => break e == TryRecvError::Disconnected,
            };
            self.checked += 1;
            if !problems.is_empty() {
                let (path, format) = self.comics[i].clone();
                self.findings.push(Finding { path, format, problems });
            }
        };
        if ended || self.checked == self.comics.len() {
            self.run = None;
            self.stopped = self.checked < self.comics.len();
            self.findings.sort_by(|a, b| crate::util::natural_cmp(&a.path.to_string_lossy(), &b.path.to_string_lossy()));
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<HealthOutcome> {
        self.poll();
        let mut outcome = None;
        let mut open = true;
        egui::Window::new("Check Archives")
            .title_bar(false)
            .default_size([680.0, 560.0])
            .show(ctx, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                open = !window_header(ui, "Check Archives");
                outcome = self.header(ui);
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    if let Some(o) = self.body(ui) {
                        outcome = Some(o);
                    }
                });
            });
        if !open {
            outcome = Some(HealthOutcome::Close);
        }
        outcome
    }

    fn header(&mut self, ui: &mut egui::Ui) -> Option<HealthOutcome> {
        let kind = if self.full { "Full check of" } else { "Checking" };
        ui.weak(format!("{kind} {}", self.scope));
        let total = self.comics.len();
        let mut outcome = None;
        ui.horizontal(|ui| {
            if self.run.is_some() {
                ui.spinner();
                ui.label(format!("{} of {total} comics checked…", self.checked));
                if ui.button("Stop").clicked() {
                    if let Some(run) = self.run.take() {
                        run.stop.store(true, Ordering::Relaxed);
                    }
                    self.stopped = true;
                }
            } else {
                let checked = if self.stopped { format!("Stopped after {} of {total} comics", self.checked) } else { format!("{total} comics checked") };
                ui.label(format!("{checked}, {} with problems.", self.visible().count()));
                if !self.full
                    && ui
                        .button("Full Check…")
                        .on_hover_text(
                            "Also reads every page in full, which finds damage anywhere in a file. \
                             This reads the whole of every comic, so it takes a while.",
                        )
                        .clicked()
                {
                    self.full = true;
                    self.start(ui.ctx());
                }
            }
        });

        let fixable: Vec<PathBuf> = self.visible().filter(|f| f.can_fix()).map(|f| f.path.clone()).collect();
        if !fixable.is_empty() {
            ui.horizontal(|ui| {
                let label = format!("Remove Junk and Fix Page Counts ({})", fixable.len());
                if ui.button(label).on_hover_text("Rewrites these comics; originals are moved to the Trash").clicked() {
                    self.fixing.extend(fixable.iter().cloned());
                    outcome = Some(HealthOutcome::Fix(fixable));
                }
            });
        }
        outcome
    }

    /// Findings with something left to show once fixes under way are left out.
    fn visible(&self) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(|f| !self.fixing.contains(&f.path) || f.problems.iter().any(|p| !p.is_fixable()))
    }

    fn body(&self, ui: &mut egui::Ui) -> Option<HealthOutcome> {
        let palette = theme::palette();
        let mut outcome = None;
        let mut shown = 0;
        for finding in self.visible() {
            shown += 1;
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(o) = comic_link(ui, &finding.path) {
                    outcome = Some(o);
                }
                let bad_pages = finding.problems.iter().any(Problem::is_bad_page);
                if bad_pages && finding.format == Format::Cbz && ui.small_button("Edit Pages…").clicked() {
                    outcome = Some(HealthOutcome::EditPages(finding.path.clone()));
                }
            });
            ui.indent(&finding.path, |ui| {
                let fixing = self.fixing.contains(&finding.path);
                for problem in finding.problems.iter().filter(|p| !(fixing && p.is_fixable())) {
                    let color = if problem.is_fixable() { palette.neutral } else { palette.negative };
                    ui.colored_label(color, problem.describe());
                }
                if finding.format == Format::Cbr && finding.problems.iter().any(Problem::is_fixable) {
                    ui.weak("Convert it to CBZ to fix this.");
                }
            });
        }
        if shown == 0 && self.run.is_none() && !self.stopped {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label("Nothing to report: every comic looks fine."));
        }
        outcome
    }
}

/// The comic's file name as a link that shows it in the library.
fn comic_link(ui: &mut egui::Ui, path: &Path) -> Option<HealthOutcome> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let response = ui.link(RichText::new(name)).on_hover_text(format!("{}\nClick to show it in the library", path.display()));
    response.clicked().then(|| HealthOutcome::Show(path.to_path_buf()))
}
