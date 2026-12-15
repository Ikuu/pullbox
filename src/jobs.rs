//! Background jobs that process a batch of comics one at a time (saving
//! metadata, converting, compressing) and keep the library database in sync.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use anyhow::Result;

use crate::library::{ComicRecord, Database};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    SaveInfo,
    ConvertToCbz,
    CompressAvif,
    EditPages,
    FixArchives,
    RemoveBadPages,
}

impl JobKind {
    pub fn title(self) -> &'static str {
        match self {
            JobKind::SaveInfo => "Saving metadata",
            JobKind::ConvertToCbz => "Converting to CBZ",
            JobKind::CompressAvif => "Compressing to AVIF",
            JobKind::EditPages => "Saving pages",
            JobKind::FixArchives => "Fixing archives",
            JobKind::RemoveBadPages => "Removing bad pages",
        }
    }
}

pub enum JobEvent {
    Progress { done: usize, total: usize, current: String },
    Finished(Result<JobReport>),
}

#[derive(Debug, Default)]
pub struct JobReport {
    pub changes: std::collections::HashMap<PathBuf, ComicRecord>,
    pub succeeded: usize,
    pub errors: Vec<(PathBuf, String)>,
    /// Comics whose file was replaced by one at another path, e.g. `.cbr` →
    /// `.cbz`: the old path and the new.
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub cancelled: bool,
    /// Total size of the successfully processed comics before and after.
    pub bytes_before: u64,
    pub bytes_after: u64,
}

pub struct JobHandle {
    pub kind: JobKind,
    pub events: Receiver<JobEvent>,
    cancel: Arc<AtomicBool>,
}

impl JobHandle {
    /// Stops the job after the comic currently being processed.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Runs `work` for each path on a background thread.
///
/// `work` returns the comic as it now exists on disk. If its path changed
/// (e.g. `.cbr` → `.cbz`), the old library entry is replaced. `notify` is
/// called after each event so the UI can repaint.
pub fn spawn<W, N>(kind: JobKind, db_path: PathBuf, paths: Vec<PathBuf>, work: W, notify: N) -> JobHandle
where
    W: Fn(&Path) -> Result<ComicRecord> + Send + 'static,
    N: Fn() + Send + 'static,
{
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::clone(&cancel);

    thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            notify();
        };
        let progress = |done, current| send(JobEvent::Progress { done, total: paths.len(), current });
        let result = run_worker(|| run(kind, &db_path, &paths, &work, &cancelled, &progress));
        send(JobEvent::Finished(result));
    });

    JobHandle { kind, events: rx, cancel }
}

fn run(
    kind: JobKind,
    db_path: &Path,
    paths: &[PathBuf],
    work: &dyn Fn(&Path) -> Result<ComicRecord>,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, String),
) -> Result<JobReport> {
    let db = Database::open(db_path)?;
    let mut report = JobReport::default();

    for (i, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        progress(i, path.file_name().unwrap_or_default().to_string_lossy().into_owned());

        let size_before = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let result = work(path).and_then(|mut record| {
            let size_after = record.size;
            let original = (kind == JobKind::CompressAvif && size_before > 0).then_some(size_before);
            db.save_job(path, &mut record, original)
                .map_err(|e| anyhow::anyhow!("file saved at {}, library update failed: {e:#}", record.path.display()))?;
            let new_path = record.path.clone();
            report.changes.insert(new_path.clone(), record);
            Ok((size_after, new_path))
        });
        match result {
            Ok((size_after, new_path)) => {
                if new_path != *path {
                    report.moved.push((path.clone(), new_path));
                }
                report.succeeded += 1;
                report.bytes_before += size_before;
                report.bytes_after += size_after;
            }
            Err(e) => report.errors.push((path.clone(), format!("{e:#}"))),
        }
    }
    progress(paths.len(), String::new());
    Ok(report)
}

// A panic must wake the UI just like a normal completion.
pub fn run_worker<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("background operation stopped unexpectedly")))
}

#[test]
fn reports_worker_panics() {
    assert!(run_worker::<()>(|| panic!("interrupted")).is_err());
}

#[test]
fn cancellation_stops_before_the_next_comic() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let report = run(JobKind::EditPages, &dir.path().join("library.db"),
        &["a.cbz".into(), "b.cbz".into()], &|_| {
            cancel.store(true, Ordering::Relaxed);
            anyhow::bail!("fixture")
        }, &cancel, &|_, _| {}).unwrap();
    assert!(report.cancelled);
    assert_eq!(report.errors.len(), 1);
}
