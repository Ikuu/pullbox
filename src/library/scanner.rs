//! Background scanning of library folders into the database.
//!
//! Only new or changed files (by size and mtime) are opened, so rescans of an
//! unchanged library are close to instant. Hidden files and folders are
//! skipped, which also keeps half-written temporary files out of the library.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use anyhow::Result;
use rayon::prelude::*;
use walkdir::WalkDir;

use super::db::Database;
use super::model::{ComicRecord, added_time, file_stamp};
use super::watch::LibraryWatch;
use crate::archive;

pub enum ScanEvent {
    Watching(LibraryWatch),
    Progress { done: usize, total: usize },
    Finished(Result<ScanReport>),
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub updated: usize,
    pub removed: usize,
    /// New comics in library folders scanned before, put on the To Tidy list.
    pub to_tidy: usize,
    pub errors: Vec<(PathBuf, String)>,
    /// Library folders that couldn't be read (e.g. an unmounted drive). Their
    /// comics are kept in the library until the folder is back.
    pub unavailable: Vec<PathBuf>,
    /// Library folders that had comics and now have none. An unmounted
    /// drive's mount point looks like this, so their comics are kept too.
    pub emptied: Vec<PathBuf>,
}

/// A running scan. Drop the handle to stop listening; the scan itself runs to completion.
pub struct ScanHandle {
    pub events: Receiver<ScanEvent>,
}

/// Starts scanning `roots` on a background thread. `notify` is called whenever
/// an event is sent, so the UI can wake up and repaint.
pub fn start(
    db_path: PathBuf,
    roots: Vec<PathBuf>,
    install_watch: bool,
    notify: impl Fn() + Clone + Send + Sync + 'static,
) -> ScanHandle {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            notify();
        };
        let result = crate::util::run_worker(|| {
            if install_watch {
                send(ScanEvent::Watching(LibraryWatch::new(&roots, notify.clone())));
            }
            scan(&db_path, &roots, &send)
        });
        send(ScanEvent::Finished(result));
    });
    ScanHandle { events: rx }
}

/// A comic file found on disk.
struct Candidate {
    path: PathBuf,
    size: u64,
    modified: i64,
    added: i64,
}

fn scan(db_path: &Path, roots: &[PathBuf], send: &(dyn Fn(ScanEvent) + Sync)) -> Result<ScanReport> {
    let db = Database::open(db_path)?;
    let mut report = ScanReport::default();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    // Comics not in the library before. Those in a library folder that's
    // been scanned before are new; the rest were there when it was added.
    let mut new = HashSet::new();
    let scanned_roots = db.scanned_roots()?;
    let library_folders: HashSet<PathBuf> = db.roots()?.into_iter().map(|r| r.path).collect();

    for root in roots {
        if std::fs::read_dir(root).is_err() {
            report.unavailable.push(root.clone());
            continue;
        }
        let seen_before = scanned_roots.iter().any(|r| root.starts_with(r));
        let mut known = db.stamps_under(root)?;
        let found = find_comics(root);
        // Only for whole library folders: emptying a folder inside one is
        // an ordinary change.
        if found.comics.is_empty() && !known.is_empty() && library_folders.contains(root) {
            report.emptied.push(root.clone());
            continue;
        }
        for candidate in found.comics {
            match known.remove(&candidate.path) {
                Some(stamp) if stamp == (candidate.size, candidate.modified) => continue,
                Some(_) => {}
                None if seen_before => {
                    new.insert(candidate.path.clone());
                }
                None => {}
            }
            changed.push(candidate);
        }
        // Whatever is left in `known` no longer exists on disk, unless it's
        // in a folder that couldn't be read.
        removed.extend(
            known
                .into_keys()
                .filter(|path| !found.unreadable.iter().any(|dir| path.starts_with(dir))),
        );
    }

    // A library folder inside another is walked as part of that one too.
    removed.retain(|path| !report.unavailable.iter().chain(&report.emptied).any(|root| path.starts_with(root)));

    // Overlapping roots can enumerate the same file more than once.
    if roots.len() > 1 {
        changed.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        changed.dedup_by(|a, b| a.path == b.path);
        removed.sort_unstable();
        removed.dedup();
    }
    let total = changed.len();
    if total > 0 {
        send(ScanEvent::Progress { done: 0, total });
    }
    // Keep progress moving for small batches without waking the UI for
    // every single archive during a large import.
    let interval = (total / 100).clamp(1, 25);
    let done = AtomicUsize::new(0);
    let results: Vec<_> = changed
        .into_par_iter()
        .map(|c| {
            // The database stores paths as text. Saving one that isn't would
            // fail the whole scan.
            let result = if c.path.to_str().is_none() {
                Err((c.path, "The file or folder name isn't valid UTF-8. Rename it to add it to the library.".to_owned()))
            } else {
                archive::read_summary(&c.path)
                    .map(|summary| ComicRecord::from_summary(c.path.clone(), c.size, c.modified, c.added, summary))
                    .map_err(|e| (c.path, format!("{e:#}")))
            };
            let done = done.fetch_add(1, Ordering::Relaxed) + 1;
            if done.is_multiple_of(interval) || done == total {
                send(ScanEvent::Progress { done, total });
            }
            result
        })
        .collect();

    let mut records = Vec::with_capacity(results.len());
    for result in results {
        match result {
            Ok(record) => records.push(record),
            Err(error) => report.errors.push(error),
        }
    }

    let to_tidy: Vec<PathBuf> = records.iter().filter(|r| new.contains(&r.path)).map(|r| r.path.clone()).collect();
    let available: Vec<_> = roots.iter().filter(|r| !report.unavailable.contains(r) && !report.emptied.contains(r)).cloned().collect();
    db.save_scan(&records, &removed, &to_tidy, &available)?;
    report.updated = records.len();
    report.removed = removed.len();
    report.to_tidy = to_tidy.len();
    Ok(report)
}

/// What a walk of one library folder found.
struct Found {
    comics: Vec<Candidate>,
    /// Folders the walk couldn't read, so their contents are unknown.
    unreadable: Vec<PathBuf>,
}

fn find_comics(root: &Path) -> Found {
    let mut found = Found { comics: Vec::new(), unreadable: Vec::new() };
    let walk = WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        // The root itself may be hidden (e.g. `~/.comics`); only skip what's inside it.
        .filter_entry(|entry| entry.depth() == 0 || !is_hidden(entry.file_name()));
    for entry in walk {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if let Some(path) = error.path() {
                    found.unreadable.push(path.to_path_buf());
                }
                continue;
            }
        };
        if !entry.file_type().is_file() || !archive::is_comic_file(entry.path()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            found.unreadable.push(entry.into_path());
            continue;
        };
        let (size, modified) = file_stamp(&meta);
        found.comics.push(Candidate {
            path: entry.into_path(),
            size,
            modified,
            added: added_time(&meta),
        });
    }
    found
}

/// Dotfiles: hidden folders like `.Trash-1000`, macOS `._name.cbz` resource
/// forks, and this app's own temporary `.pullbox-*` files.
pub(super) fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scan_paths(db_path: &Path, root: &Path) -> (ScanReport, Vec<PathBuf>) {
        let report = scan(db_path, &[root.to_path_buf()], &|_| {}).unwrap();
        let mut paths: Vec<_> = Database::open(db_path).unwrap().all_comics().unwrap().into_iter().map(|c| c.path).collect();
        paths.sort();
        (report, paths)
    }

    fn write_comic(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        zip.start_file("001.jpg", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn watches_nested_downloads_and_reports_even_a_small_batch() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let root = dir.path().join("comics");
        let series = root.join("series");
        write_comic(&series.join("old.cbz"));
        let db = Database::open(&db_path).unwrap();
        db.add_root(&root, crate::library::LibraryKind::Comic).unwrap();
        let (wake, wakes) = channel();
        let handle = start(db_path.clone(), vec![root.clone()], true, move || { let _ = wake.send(()); });
        let next = || {
            wakes.recv_timeout(Duration::from_secs(5)).unwrap();
            handle.events.try_recv().unwrap()
        };
        let ScanEvent::Watching(watch) = next() else { panic!("watch before walking") };
        assert!(matches!(next(), ScanEvent::Progress { done: 0, total: 1 }));
        assert!(matches!(next(), ScanEvent::Progress { done: 1, total: 1 }));
        assert!(matches!(next(), ScanEvent::Finished(Ok(_))));
        assert!(!watch.pending(), "the scan itself must not trigger a refresh");

        let download = series.join("new.cbz");
        let temp = series.join("new.cbz.part");
        write_comic(&temp);
        fs::rename(temp, &download).unwrap();
        wakes.recv_timeout(Duration::from_secs(5)).expect("download wakes up the UI");
        assert!(watch.pending());
        assert!(watch.deadline().unwrap() > std::time::Instant::now());
        assert!(!watch.begin_scan());
        let (report, _) = scan_paths(&db_path, &root);
        assert_eq!(report.to_tidy, 1);
        assert_eq!(db.to_tidy().unwrap(), HashSet::from([download]));
    }

    #[test]
    fn overlapping_roots_visit_each_comic_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("books");
        let nested = root.join("series");
        write_comic(&nested.join("one.cbz"));
        let report = scan(&dir.path().join("library.db"), &[root, nested], &|_| {}).unwrap();
        assert_eq!(report.updated, 1);
    }

    #[test]
    fn skips_hidden_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".library");
        write_comic(&root.join("a.cbz"));
        write_comic(&root.join(".pullbox-123.cbz"));
        write_comic(&root.join(".Trash-1000/b.cbz"));

        let (_, paths) = scan_paths(&dir.path().join("library.db"), &root);
        assert_eq!(paths, [root.join("a.cbz")]);
    }

    #[test]
    fn keeps_comics_of_an_unavailable_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let root = dir.path().join("mounted");
        write_comic(&root.join("a.cbz"));
        scan_paths(&db_path, &root);

        // The drive is unmounted.
        fs::rename(&root, dir.path().join("elsewhere")).unwrap();
        let (report, paths) = scan_paths(&db_path, &root);
        assert_eq!(report.unavailable, std::slice::from_ref(&root));
        assert_eq!(report.removed, 0);
        assert_eq!(paths, [root.join("a.cbz")]);
    }

    #[test]
    fn keeps_comics_and_their_data_when_a_mount_point_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let outer = dir.path().join("comics");
        let root = outer.join("mounted");
        let comic = root.join("series/a.cbz");
        write_comic(&outer.join("local.cbz"));
        write_comic(&comic);
        let db = Database::open(&db_path).unwrap();
        // One library folder inside another: the outer one still has comics.
        let roots = [outer.clone(), root.clone()];
        for root in &roots {
            db.add_root(root, crate::library::LibraryKind::Comic).unwrap();
        }
        scan(&db_path, &roots, &|_| {}).unwrap();
        db.set_collects(&comic, "1-3").unwrap();
        db.record_original_size(&comic, 500).unwrap();

        // The drive is unmounted, leaving its empty mount point.
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(&root, &elsewhere).unwrap();
        fs::create_dir(&root).unwrap();
        let report = scan(&db_path, &roots, &|_| {}).unwrap();
        assert_eq!(report.emptied, std::slice::from_ref(&root));
        assert_eq!(report.removed, 0);
        assert_eq!(db.all_comics().unwrap().len(), 2);

        // And mounted again: nothing has changed, and nothing is new.
        fs::remove_dir(&root).unwrap();
        fs::rename(&elsewhere, &root).unwrap();
        let report = scan(&db_path, &roots, &|_| {}).unwrap();
        assert!(report.emptied.is_empty());
        assert_eq!((report.updated, report.removed, report.to_tidy), (0, 0, 0));
        assert_eq!(db.all_collects().unwrap()[&comic], "1-3");
        assert_eq!(db.original_sizes().unwrap()[&comic], 500);
    }

    #[test]
    fn deleted_comics_are_still_removed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let root = dir.path().join("comics");
        let series = root.join("series");
        write_comic(&root.join("keep.cbz"));
        write_comic(&series.join("a.cbz"));
        write_comic(&series.join("b.cbz"));
        Database::open(&db_path).unwrap().add_root(&root, crate::library::LibraryKind::Comic).unwrap();
        scan_paths(&db_path, &root);

        fs::remove_file(series.join("a.cbz")).unwrap();
        assert_eq!(scan_paths(&db_path, &root).0.removed, 1);
        // Emptying a folder inside the library folder, then refreshing it.
        fs::remove_file(series.join("b.cbz")).unwrap();
        let (report, paths) = scan_paths(&db_path, &series);
        assert_eq!((report.removed, report.emptied.len()), (1, 0));
        assert_eq!(paths, [root.join("keep.cbz")]);
    }

    // Other systems may refuse to create such a name.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_does_not_stop_the_scan() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("comics");
        let bad = root.join(OsStr::from_bytes(b"caf\xe9.cbz"));
        write_comic(&root.join("good.cbz"));
        write_comic(&bad);
        let (report, paths) = scan_paths(&dir.path().join("library.db"), &root);
        assert_eq!(paths, [root.join("good.cbz")]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].0, bad);
    }

    #[test]
    fn comics_new_since_the_first_scan_are_to_tidy() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let root = dir.path().join("comics");
        Database::open(&db_path).unwrap().add_root(&root, crate::library::LibraryKind::Comic).unwrap();
        write_comic(&root.join("old.cbz"));
        let (report, _) = scan_paths(&db_path, &root);
        assert_eq!(report.to_tidy, 0, "already there when the folder was added");

        write_comic(&root.join("Batman/new.cbz"));
        let (report, _) = scan_paths(&db_path, &root.join("Batman"));
        assert_eq!(report.to_tidy, 1, "refreshing a subfolder finds them too");
        let (report, _) = scan_paths(&db_path, &root);
        assert_eq!(report.to_tidy, 0, "only once");
        let to_tidy = Database::open(&db_path).unwrap().to_tidy().unwrap();
        assert_eq!(to_tidy, HashSet::from([root.join("Batman/new.cbz")]));
    }
}
