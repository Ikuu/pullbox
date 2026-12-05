//! Checking the pull list on a background thread: finding which ComicVine
//! series each followed series is, then fetching its newest issues. Results
//! go straight into the database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Result, bail};

use super::Database;
use super::pull_list::{Follow, MetronSeries, SeriesKey, comicvine_issue_id};
use crate::archive;
use crate::comicvine::{Client, normalize_name};
use crate::metron;
use crate::util::now_secs;

/// A followed series to check.
pub struct Target {
    pub follow: Follow,
    /// Tagged comics in the series, newest first: their ComicVine IDs say
    /// which ComicVine series it is.
    pub comics: Vec<PathBuf>,
    /// The newest cover year in the series, to pick the current run when
    /// several ComicVine series share its name.
    pub newest_year: Option<i32>,
}

pub enum CheckEvent {
    Progress { done: usize, total: usize, current: String },
    /// One series couldn't be checked; the others carry on.
    Failed { key: SeriesKey, error: String },
    /// Something went wrong with Metron. ComicVine's part of the check
    /// carries on, without Metron if `stopped`.
    MetronFailed { error: String, stopped: bool },
    /// Every series was checked, or `error` stopped the check part way.
    Finished { error: Option<String> },
}

/// A check in progress. Dropping it stops the check after the current series.
pub struct CheckHandle {
    pub events: Receiver<CheckEvent>,
    stop: Arc<AtomicBool>,
}

impl CheckHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for CheckHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn(
    db_path: PathBuf,
    api_key: String,
    metron_login: Option<(String, String)>,
    ignored_publishers: Vec<String>,
    targets: Vec<Target>,
    notify: impl Fn() + Send + 'static,
) -> CheckHandle {
    let (tx, events) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            notify();
        };
        let metron = metron_login.map(|(user, password)| metron::Client::new(&user, &password));
        let error = run(&db_path, api_key, metron, &ignored_publishers, &targets, &stopped, &send).err();
        send(CheckEvent::Finished { error: error.map(|e| format!("{e:#}")) });
    });
    CheckHandle { events, stop }
}

fn run(
    db_path: &Path,
    api_key: String,
    mut metron: Option<metron::Client>,
    ignored: &[String],
    targets: &[Target],
    stop: &AtomicBool,
    send: &dyn Fn(CheckEvent),
) -> Result<()> {
    let mut db = Database::open(db_path)?;
    let mut client = Client::new(api_key);
    // Two followed series can turn out to be the same ComicVine series.
    let mut fetched = HashSet::new();

    for (i, target) in targets.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let key = &target.follow.key;
        send(CheckEvent::Progress { done: i, total: targets.len(), current: key.label() });
        let result = (|| -> Result<u64> {
            let volume = match target.follow.cv_volume {
                Some(id) => id,
                None => {
                    let (id, name) = find_volume(&mut client, target, ignored)?;
                    db.set_follow_volume(key, id, &name)?;
                    id
                }
            };
            if fetched.insert(volume) {
                let issues = client.latest_issues(volume)?;
                db.save_pull_issues(volume, &issues, now_secs())?;
            }
            Ok(volume)
        })();
        if let (Ok(volume), Some(client)) = (&result, metron.as_mut())
            && let Err(e) = check_metron(client, &mut db, &target.follow, *volume)
        {
            let error = format!("{e:#}");
            let stopped = ["rate limit", "username and password", "could not reach"].iter().any(|s| error.contains(s));
            if stopped {
                metron = None;
            }
            send(CheckEvent::MetronFailed { error, stopped });
        }
        if let Err(e) = result {
            let error = format!("{e:#}");
            // No point trying the rest.
            if ["rate limit", "API key", "could not reach"].iter().any(|s| error.contains(s)) {
                return Err(e);
            }
            send(CheckEvent::Failed { key: key.clone(), error });
        }
    }
    send(CheckEvent::Progress { done: targets.len(), total: targets.len(), current: String::new() });
    Ok(())
}

/// Metron's status for a series is looked up again after this long.
const METRON_STATUS_REFRESH_SECS: i64 = 7 * 86_400;
/// Metron issues are fetched from this long before today, so recent ones
/// ComicVine hasn't listed yet are included as well as announced ones.
const METRON_ISSUES_SINCE_DAYS: i64 = 183;

/// Brings what Metron says about a followed series up to date: which
/// Metron series it is (matched by its ComicVine ID), its status (weekly),
/// and its recent and announced issues.
fn check_metron(client: &mut metron::Client, db: &mut Database, follow: &Follow, cv_volume: u64) -> Result<()> {
    let now = now_secs();
    let mut info = follow.metron.clone();
    if info.checked.is_none_or(|checked| now - checked > METRON_STATUS_REFRESH_SECS) {
        let id = match info.id {
            Some(id) if id != 0 => id,
            _ => client.series_for_comicvine(cv_volume)?.unwrap_or(0),
        };
        info = if id == 0 {
            MetronSeries { id: Some(0), checked: Some(now), ..MetronSeries::default() }
        } else {
            let series = client.series(id)?;
            MetronSeries { id: Some(id), status: series.status, series_type: series.series_type, checked: Some(now) }
        };
        db.set_follow_metron(&follow.key, &info)?;
    }
    if let Some(id) = info.id.filter(|&id| id != 0) {
        let since = (chrono::Local::now() - chrono::Duration::days(METRON_ISSUES_SINCE_DAYS)).format("%Y-%m-%d").to_string();
        let issues = client.issues_since(id, &since)?;
        db.save_metron_issues(id, &issues)?;
    }
    Ok(())
}

/// Which ComicVine series a followed series is: the one a tagged comic in
/// it was matched to, or else the newest with its name that started by the
/// newest comic in the library.
fn find_volume(client: &mut Client, target: &Target, ignored: &[String]) -> Result<(u64, String)> {
    for path in target.comics.iter().take(3) {
        let Ok(info) = archive::read_comic_info(path) else { continue };
        if let Some(issue) = comicvine_issue_id(info.get("Notes"), info.get("Web")) {
            let volume = client.issue_volume(issue)?;
            return Ok((volume.id, volume.name));
        }
    }

    let key = &target.follow.key;
    let name = normalize_name(&key.series);
    let found = client.search_volumes(&key.series)?;
    let candidates: Vec<_> = found
        .iter()
        .filter(|v| normalize_name(&v.name) == name && !v.publisher_ignored(ignored))
        .filter(|v| target.newest_year.is_none_or(|year| v.start_year().is_some_and(|start| start <= year)))
        .collect();
    match candidates.as_slice() {
        [only] => Ok((only.id, only.name.clone())),
        [] => bail!("not found on ComicVine. Look up one of its comics there first"),
        many if target.newest_year.is_some() => {
            let newest = many.iter().max_by_key(|v| v.start_year()).expect("not empty");
            Ok((newest.id, newest.name.clone()))
        }
        many => bail!("{} ComicVine series have this name. Look up one of its comics there first", many.len()),
    }
}
