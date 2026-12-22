//! Watch library folders between scans. Coalesce writes in the watcher
//! callback so a large download never queues a message per write for the UI.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::archive;

const QUIET: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Pending {
    changed: Option<Instant>,
    retry: Option<Instant>,
}

pub struct LibraryWatch {
    _watcher: Option<RecommendedWatcher>,
    pending: Arc<Mutex<Pending>>,
}

impl LibraryWatch {
    /// Register recursively on the scan thread, before walking the library,
    /// so changes during that walk can trigger a follow-up scan.
    pub fn new(roots: &[PathBuf], wake: impl Fn() + Send + 'static) -> Self {
        let pending = Arc::new(Mutex::new(Pending::default()));
        let changes = Arc::clone(&pending);
        let paths = roots.to_vec();
        let result = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let retry = match event {
                Ok(event) if event.need_rescan() => true,
                Ok(event) if !relevant(&event, &paths) => return,
                // A moved or deleted root loses its native watch.
                Ok(event) => event.paths.iter().any(|path| paths.contains(path)),
                Err(error) => {
                    eprintln!("Library watch: {error}");
                    true
                }
            };
            let mut state = changes.lock().unwrap();
            let first = state.changed.replace(Instant::now()).is_none();
            if retry {
                state.retry = state.changed;
            }
            drop(state);
            if first {
                wake();
            }
        });
        let mut watcher = result.map_err(|error| eprintln!("Library watch: {error}")).ok();
        let mut failed = watcher.is_none();
        if let Some(watcher) = &mut watcher {
            for root in roots {
                if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
                    eprintln!("Cannot watch {}: {error}", root.display());
                    failed = true;
                }
            }
        }
        if failed {
            pending.lock().unwrap().retry = Some(Instant::now() + RETRY);
        }
        Self { _watcher: watcher, pending }
    }

    pub fn pending(&self) -> bool {
        self.pending.lock().unwrap().changed.is_some()
    }

    pub fn deadline(&self) -> Option<Instant> {
        let state = self.pending.lock().unwrap();
        state.changed.map(|last| last + QUIET).or(state.retry)
    }

    /// Scan again in a while, watching the folders afresh.
    pub fn retry_later(&self) {
        self.pending.lock().unwrap().retry = Some(Instant::now() + RETRY);
    }

    /// A whole-library scan covers earlier changes. Keep listening for
    /// later ones, unless the worker needs to re-register the watches.
    pub fn begin_scan(&self) -> bool {
        let mut state = self.pending.lock().unwrap();
        state.changed = None;
        state.retry.is_some()
    }
}

fn relevant(event: &Event, roots: &[PathBuf]) -> bool {
    use EventKind::*;
    match event.kind {
        Access(AccessKind::Close(AccessMode::Write)) => {}
        Access(_) | Modify(ModifyKind::Metadata(_)) | Other => return false,
        _ => {}
    }
    event.paths.iter().any(|path| {
        let visible = roots
            .iter()
            .any(|root| path.strip_prefix(root).is_ok_and(|relative| !relative.iter().any(super::scanner::is_hidden)));
        // A directory can arrive already populated, before its children
        // have watches. Rename events don't say whether it was a directory.
        visible
            && (archive::is_comic_file(path)
                || matches!(
                    event.kind,
                    Create(CreateKind::Folder | CreateKind::Any)
                        | Remove(RemoveKind::Folder | RemoveKind::Any)
                        | Modify(ModifyKind::Name(_))
                        | Any
                ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::RenameMode;

    #[test]
    fn filters_reads_and_temporary_files_but_sees_completed_downloads() {
        let roots = [PathBuf::from("/books/.library")];
        let matches = |kind, name: &str| relevant(&Event::new(kind).add_path(roots[0].join(name)), &roots);
        let create = EventKind::Create(CreateKind::File);
        let rename = EventKind::Modify(ModifyKind::Name(RenameMode::To));
        assert!(!matches(create, ".tmp/one.cbz"));
        assert!(!matches(create, "one.cbz.part"));
        assert!(!matches(rename, ".pullbox-backup.cbz"));
        assert!(!matches(EventKind::Access(AccessKind::Open(AccessMode::Read)), "one.cbz"));
        assert!(!matches(EventKind::Access(AccessKind::Close(AccessMode::Read)), "one.cbz"));
        assert!(matches(create, "series/one.CBZ"));
        assert!(matches(EventKind::Access(AccessKind::Close(AccessMode::Write)), "one.zip"));
        assert!(matches(rename, "series/two.cbr"));
        assert!(matches(rename, "whole series"));
        assert!(matches(EventKind::Create(CreateKind::Folder), "new series"));
        assert!(matches(EventKind::Remove(RemoveKind::File), "old.rar"));
    }

    #[test]
    fn missing_root_schedules_retry_without_announcing_new_comics() {
        let dir = tempfile::tempdir().unwrap();
        let watch = LibraryWatch::new(&[dir.path().join("unmounted")], || {});
        assert!(!watch.pending());
        assert!(watch.deadline().unwrap() > Instant::now());
        assert!(watch.begin_scan(), "the next scan should reinstall watches");
    }
}
