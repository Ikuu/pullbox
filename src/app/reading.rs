//! Reading comics' details in the background before showing them to edit.
//! Hundreds of files, or a few on a slow drive, would freeze the window.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use super::*;
use crate::comicinfo::ComicInfo;
use crate::util::run_worker;

/// Reading a comic or two is over before a progress window would be of use.
const SHOW_PROGRESS_AFTER: Duration = Duration::from_millis(250);

/// What the details are for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadFor {
    Editor,
    TidyUp,
}

/// Dropping it stops the reading.
pub(super) struct InfoReading {
    pub(super) purpose: ReadFor,
    paths: Vec<PathBuf>,
    done: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    /// Each comic's details or why they couldn't be read, in order.
    result: Receiver<Result<Vec<Result<ComicInfo>>>>,
    started: Instant,
}

impl Drop for InfoReading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl InfoReading {
    fn start(purpose: ReadFor, paths: Vec<PathBuf>, ctx: &egui::Context) -> Self {
        let (tx, result) = channel();
        let (done, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (files, count, stopped, ctx) = (paths.clone(), Arc::clone(&done), Arc::clone(&stop), ctx.clone());
        std::thread::spawn(move || {
            let infos = run_worker(|| {
                let read = |path: &PathBuf| {
                    anyhow::ensure!(!stopped.load(Ordering::Relaxed), "stopped");
                    let info = archive::read_comic_info(path);
                    count.fetch_add(1, Ordering::Relaxed);
                    ctx.request_repaint();
                    info
                };
                Ok(files.par_iter().map(read).collect())
            });
            let _ = tx.send(infos);
            ctx.request_repaint();
        });
        Self { purpose, paths, done, stop, result, started: Instant::now() }
    }

    /// (comics read, how many there are).
    pub(super) fn progress(&self) -> (usize, usize) {
        (self.done.load(Ordering::Relaxed), self.paths.len())
    }
}

impl PullboxApp {
    pub(super) fn read_details(&mut self, ctx: &egui::Context, purpose: ReadFor, paths: Vec<PathBuf>) {
        self.reading = Some(InfoReading::start(purpose, paths, ctx));
    }

    /// Shows details to edit once they've been read, and until then, how
    /// far that's got.
    pub(super) fn poll_reading(&mut self, ctx: &egui::Context) {
        let Some(reading) = &mut self.reading else { return };
        let result = match reading.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("reading the comics' details stopped unexpectedly")),
            Err(TryRecvError::Empty) => {
                // Tidy Up shows it in its own window.
                if reading.purpose == ReadFor::Editor && show_progress(ctx, reading) {
                    self.reading = None;
                }
                return;
            }
        };
        let (purpose, paths) = (reading.purpose, std::mem::take(&mut reading.paths));
        self.reading = None;
        match (purpose, result) {
            (ReadFor::Editor, Ok(infos)) => self.edit_details(paths, infos),
            (ReadFor::Editor, Err(e)) => self.report_error(Err(e)),
            (ReadFor::TidyUp, infos) => self.review_details(ctx, paths, infos.unwrap_or_default()),
        }
    }
}

/// Returns true if the user cancels.
fn show_progress(ctx: &egui::Context, reading: &InfoReading) -> bool {
    let wait = SHOW_PROGRESS_AFTER.saturating_sub(reading.started.elapsed());
    if !wait.is_zero() {
        ctx.request_repaint_after(wait);
        return false;
    }
    let (done, total) = reading.progress();
    let modal = egui::Modal::new(egui::Id::new("reading_details")).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.heading("Reading Details");
        ui.add_space(4.0);
        progress_bar(ui, ui.available_width(), fraction(done, total), &format!("{done}/{total}"));
        ui.separator();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.button("Cancel").clicked()).inner
    });
    modal.inner || modal.should_close()
}
