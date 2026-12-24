use super::*;
use std::time::{Duration, Instant};

impl PullboxApp {
    /// Rescans every library folder.
    pub fn start_scan(&mut self, ctx: &egui::Context) {
        self.refresh(ctx, None);
    }

    /// Re-reads `folder` (or the whole library) from disk: picks up new,
    /// changed and deleted comics.
    pub(super) fn refresh(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        if self.job_running() || self.modal_open() {
            return;
        }
        self.begin_scan(ctx, folder, false);
    }

    pub(super) fn poll_watch(&mut self, ctx: &egui::Context) {
        let Some(deadline) = self.watch.as_ref().and_then(LibraryWatch::deadline) else { return };
        let wait = deadline.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
        } else if self.busy_reason().is_some() || self.modal_open() || self.tidy.is_some() || self.quit_when_idle {
            // Keep the request pending, without a "wait for the job" toast.
            ctx.request_repaint_after(Duration::from_secs(1));
        } else {
            self.begin_scan(ctx, None, true);
        }
    }

    pub(super) fn begin_scan(&mut self, ctx: &egui::Context, folder: Option<PathBuf>, automatic: bool) {
        let install_watch = folder.is_none() && self.watch.as_ref().is_none_or(LibraryWatch::begin_scan);
        let whole_library = folder.is_none();
        let (folders, label) = match folder {
            Some(folder) => {
                let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
                (vec![folder], format!("Refreshing {name}…"))
            }
            None => (self.roots.iter().map(|r| r.path.clone()).collect(), "Scanning library…".to_owned()),
        };
        if folders.is_empty() {
            return;
        }
        let ctx = ctx.clone();
        let handle = scanner::start(self.db_path.clone(), folders, install_watch, move || ctx.request_repaint());
        self.scan = Some(ScanProgress { handle, label, automatic, whole_library, done: 0, total: 0 });
    }

    pub(super) fn poll_scan(&mut self) {
        let Some(scan) = &mut self.scan else { return };
        let mut finished = None;
        loop {
            let event = match scan.handle.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    finished = Some(Err(anyhow::anyhow!("scan worker stopped unexpectedly")));
                    break;
                }
            };
            match event {
                ScanEvent::Watching(watch) => self.watch = Some(watch),
                ScanEvent::Progress { done, total } => {
                    scan.done = scan.done.max(done);
                    scan.total = total;
                }
                ScanEvent::Finished(result) => {
                    finished = Some(result);
                    break;
                }
            }
        }

        if let Some(result) = finished {
            let automatic = scan.automatic;
            let Some(scan) = self.scan.take() else { return };
            let scanned = result.is_ok();
            match result {
                Ok(report) => {
                    if !report.emptied.is_empty() && let Some(watch) = &self.watch {
                        // Mounting a drive isn't a change the watch can see.
                        watch.retry_later();
                    }
                    let problems = scan_errors(&report);
                    let new_problem = problems.iter().any(|p| !self.scan_problems.contains(p));
                    if scan.whole_library {
                        self.scan_problems = problems.iter().cloned().collect();
                    } else {
                        self.scan_problems.extend(problems.iter().cloned());
                    }
                    // Our own edits also generate file events. Leave the job
                    // summary and any problems alone if nothing changed.
                    if automatic && report.updated == 0 && report.removed == 0 && !new_problem {
                        return;
                    }
                    let mut status = describe_scan(&report);
                    if report.to_tidy > 0 {
                        status += &format!(", {} new to tidy", report.to_tidy);
                    }
                    // A routine scan that found nothing wrong, or only what an
                    // earlier one did, isn't worth interrupting for.
                    let warn = new_problem || (!automatic && !problems.is_empty());
                    if new_problem || !automatic {
                        self.set_errors("Problems found while scanning", problems);
                    }
                    if warn { self.notify(ToastKind::Warning, status) } else { self.status = status }
                }
                Err(e) => self.notify(ToastKind::Error, format!("Scan failed: {e:#}")),
            }
            let reloaded = self.reload();
            if scanned && reloaded.is_ok() {
                self.thumbnails.prune_cache(&self.comics);
            }
            self.report_error(reloaded);
        }
    }

    pub(super) fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        let mut finished = None;
        loop {
            let event = match job.handle.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    finished = Some(Err(anyhow::anyhow!("job worker stopped unexpectedly")));
                    break;
                }
            };
            match event {
                JobEvent::Progress { done, total, current } => {
                    job.done = done;
                    job.total = total;
                    job.current = current;
                    job.comic = None;
                }
                JobEvent::Comic { stage, done } => job.comic = Some((stage, done)),
                JobEvent::Finished(result) => {
                    finished = Some(result);
                    break;
                }
            }
        }

        if let Some(result) = finished {
            let kind = job.handle.kind;
            let removal = job.is_bad_page_removal();
            let mut removed = None;
            let tidy = job.tidy;
            // The report only says so if comics were left out, which they
            // aren't when stopped during the last one.
            let stopping = job.handle.is_cancelling();
            self.job = None;
            let mut carry_on = false;
            let mut changes = None;
            match result {
                Ok(mut report) => {
                    removed = Some(Removed { comics: report.succeeded, failed: report.errors.len(), stopped: report.cancelled });
                    if report.moved.is_empty() && report.errors.is_empty() {
                        changes = Some(std::mem::take(&mut report.changes));
                    }
                    let status = describe_job(kind, &report);
                    let toast = match (report.errors.is_empty(), report.cancelled) {
                        (false, _) => ToastKind::Warning,
                        (true, true) => ToastKind::Info,
                        (true, false) => ToastKind::Success,
                    };
                    match self.tidy.as_mut().and_then(|t| t.run.as_mut()) {
                        // Shown in Tidy Up's window: its errors once it's finished.
                        Some(run) if tidy => {
                            run.job_finished(&report);
                            self.status = status;
                        }
                        _ => {
                            self.set_errors(&format!("{} failed for some comics", kind.title()), report.errors);
                            self.notify(toast, status);
                        }
                    }
                    carry_on = !stopping;
                }
                Err(e) => self.notify(ToastKind::Error, format!("{} failed: {e:#}", kind.title())),
            }
            let reloaded = match changes {
                Some(changes) => self.apply_edits(changes),
                None => self.reload(),
            };
            self.report_error(reloaded);
            if removal
                && let Some(dialog) = &mut self.bad_pages
            {
                dialog.removal_ended(removed, ctx);
            }
            if tidy {
                if carry_on { self.advance_tidy(ctx) } else { self.stop_tidy() }
            }
        }
    }

    // ----- background jobs -----

    /// Why comics can't be changed right now, if they can't.
    pub(super) fn busy_reason(&self) -> Option<&'static str> {
        if self.scan.is_some() {
            Some("Wait for the scan to finish")
        } else if self.job.is_some() {
            Some("Wait for the current job to finish")
        } else if self.tidy.as_ref().is_some_and(TidyWindow::is_running) {
            Some("Wait for Tidy Up to finish")
        } else if self.reading.is_some() {
            Some("Wait for the comics' details to be read")
        } else {
            None
        }
    }

    /// True (with a status message) if a job or Tidy Up is already running.
    pub(super) fn job_running(&mut self) -> bool {
        let reason = self.busy_reason();
        if let Some(reason) = reason {
            self.notify(ToastKind::Info, reason);
        }
        reason.is_some()
    }

    pub(super) fn start_job<W>(&mut self, ctx: &egui::Context, kind: JobKind, paths: Vec<PathBuf>, work: W)
    where
        W: Fn(&Path, convert::Progress) -> Result<ComicRecord> + Send + 'static,
    {
        let ctx = ctx.clone();
        if self.scan.is_some() || self.job.is_some() {
            self.job_running();
            return;
        }
        let total = paths.len();
        let handle = jobs::spawn(kind, self.db_path.clone(), paths, work, move || ctx.request_repaint());
        // Nothing else can start a job while Tidy Up runs.
        let tidy = self.tidy.as_ref().is_some_and(TidyWindow::is_running);
        self.job = Some(JobProgress { handle, tidy, done: 0, total, current: String::new(), comic: None });
    }
}
