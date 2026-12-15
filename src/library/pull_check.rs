//! Checking the pull list on a background thread. For a comic: finding
//! which ComicVine series it is, then fetching its newest issues (and
//! Metron's). For a manga: its chapters from MangaUpdates and Suwayomi, and
//! its status from AniList. Results go straight into the database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Result, bail};

use super::{Database, metron_check};
use super::pull_list::{
    Follow, MANGAUPDATES, MangaChapter, MangaSeries, MetronSeries, SUWAYOMI, SeriesKey, comicvine_issue_id, format_chapter,
};
use crate::anilist::{self, MangaLookup};
use crate::comicvine::{Client, normalize_name};
use crate::util::now_secs;
use crate::{archive, mangaupdates, metron, suwayomi};

/// The accounts and settings a check can use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Logins {
    /// Empty if there isn't one: comics can't be checked then.
    pub comicvine_key: String,
    pub ignored_publishers: Vec<String>,
    pub metron: Option<(String, String)>,
    pub suwayomi: Option<suwayomi::Login>,
}

/// A followed series to check.
pub struct Target {
    pub follow: Follow,
    /// Tagged comics in the series, newest first: their ComicVine IDs say
    /// which ComicVine series it is.
    pub comics: Vec<PathBuf>,
    /// The newest cover year in the series, to pick the current run when
    /// several ComicVine series share its name.
    pub newest_year: Option<i32>,
    /// A manga, checked on MangaUpdates, Suwayomi and AniList instead.
    pub manga: bool,
}

pub enum CheckEvent {
    Progress { done: usize, total: usize, current: String },
    /// One series couldn't be checked; the others carry on.
    Failed { key: SeriesKey, error: String },
    /// Something went wrong with a source other than ComicVine: Metron,
    /// MangaUpdates, Suwayomi or AniList. The check carries on, without it
    /// if `stopped`.
    SourceFailed { source: &'static str, error: String, stopped: bool },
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

pub fn spawn(db_path: PathBuf, logins: Logins, targets: Vec<Target>, notify: impl Fn() + Send + 'static) -> CheckHandle {
    let (tx, events) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            notify();
        };
        let error = crate::jobs::run_worker(|| run(&db_path, &logins, &targets, &stopped, &send)).err();
        send(CheckEvent::Finished { error: error.map(|e| format!("{e:#}")) });
    });
    CheckHandle { events, stop }
}

fn run(db_path: &Path, logins: &Logins, targets: &[Target], stop: &AtomicBool, send: &dyn Fn(CheckEvent)) -> Result<()> {
    let mut db = Database::open(db_path)?;
    let mut comicvine = (!logins.comicvine_key.is_empty()).then(|| Client::new(logins.comicvine_key.clone()));
    // Why ComicVine was given up on part way, if it was.
    let mut comicvine_stopped: Option<String> = None;
    let mut metron = logins.metron.as_ref().map(|(user, password)| metron::Client::new(user, password));
    let mut manga = MangaSources::new(logins.suwayomi.clone());
    // Two followed series can turn out to be the same ComicVine series.
    let mut fetched = HashSet::new();

    for (i, target) in targets.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let key = &target.follow.key;
        send(CheckEvent::Progress { done: i, total: targets.len(), current: key.label() });
        if target.manga {
            if let Err(e) = check_manga(&mut manga, &mut db, target, send) {
                send(CheckEvent::Failed { key: key.clone(), error: format!("{e:#}") });
            }
            continue;
        }

        let Some(client) = comicvine.as_mut() else {
            let error = comicvine_stopped.clone().unwrap_or_else(|| "needs a ComicVine API key (Settings)".to_owned());
            send(CheckEvent::Failed { key: key.clone(), error });
            continue;
        };
        let result = (|| -> Result<u64> {
            let volume = match target.follow.cv_volume {
                Some(id) => id,
                None => {
                    let (id, name) = find_volume(client, target, &logins.ignored_publishers)?;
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
            let stopped = metron_check::stops_lookups(&error);
            if stopped {
                metron = None;
            }
            send(CheckEvent::SourceFailed { source: "Metron", error, stopped });
        }
        if let Err(e) = result {
            let error = format!("{e:#}");
            // No point trying the other comics; manga carry on.
            if ["rate limit", "API key", "could not reach"].iter().any(|s| error.contains(s)) {
                comicvine = None;
                comicvine_stopped = Some(error.clone());
            }
            send(CheckEvent::Failed { key: key.clone(), error });
        }
    }
    send(CheckEvent::Progress { done: targets.len(), total: targets.len(), current: String::new() });
    match comicvine_stopped {
        Some(error) => bail!("ComicVine: {error}. Comics after that weren't checked"),
        None => Ok(()),
    }
}

/// Where manga are checked. Each is dropped for the rest of a check once
/// it stops working.
struct MangaSources {
    mangaupdates: Option<mangaupdates::Client>,
    anilist: Option<anilist::Client>,
    suwayomi: Option<Suwayomi>,
}

struct Suwayomi {
    client: suwayomi::Client,
    /// Fetched the first time it's needed.
    library: Option<Vec<suwayomi::Manga>>,
}

impl MangaSources {
    fn new(suwayomi: Option<suwayomi::Login>) -> Self {
        Self {
            mangaupdates: Some(mangaupdates::Client::new()),
            anilist: Some(anilist::Client::new()),
            suwayomi: suwayomi.map(|login| Suwayomi { client: suwayomi::Client::new(login), library: None }),
        }
    }
}

/// A manga's status on AniList is looked up again after this long.
const MANGA_STATUS_REFRESH_SECS: i64 = 7 * 86_400;
/// Suwayomi is asked to fetch a manga's chapters from its source again if
/// it last did longer ago than this.
const SUWAYOMI_REFRESH_SECS: i64 = 6 * 3600;

/// Brings a followed manga's chapters (from MangaUpdates and Suwayomi) and
/// status (from AniList, else Suwayomi) up to date.
fn check_manga(sources: &mut MangaSources, db: &mut Database, target: &Target, send: &dyn Fn(CheckEvent)) -> Result<()> {
    let key = &target.follow.key;
    let now = now_secs();
    let mut info = target.follow.manga.clone();
    let mut found = Vec::new();
    let mut last_error = None;
    let mut failed = |source: &'static str, error: anyhow::Error, stops: &[&str]| -> bool {
        let error = format!("{error:#}");
        let stopped = stops.iter().any(|s| error.contains(s));
        last_error = Some(error.clone());
        send(CheckEvent::SourceFailed { source, error, stopped });
        stopped
    };

    // AniList: weekly for its status, and once for its other names, to find
    // the series on MangaUpdates if it isn't under the library's name.
    let mut names = vec![key.series.clone()];
    let weekly = info.status_checked.is_none_or(|checked| now - checked > MANGA_STATUS_REFRESH_SECS);
    if weekly {
        // Look again for one MangaUpdates didn't have: it may now.
        info.mangaupdates = info.mangaupdates.filter(|&id| id != 0);
    }
    if (weekly || info.mangaupdates.is_none())
        && let Some(client) = sources.anilist.as_mut()
    {
        match anilist_media(client, key, &mut info) {
            Ok(titles) => {
                info.status_checked = Some(now);
                for title in titles {
                    if !names.iter().any(|n| normalize_name(n) == normalize_name(&title)) {
                        names.push(title);
                    }
                }
            }
            Err(e) => {
                if failed("AniList", e, &["rate limit", "could not reach", "unavailable"]) {
                    sources.anilist = None;
                }
            }
        }
    }

    if let Some(client) = sources.mangaupdates.as_mut() {
        match mangaupdates_chapters(client, db, key, &names, &mut info) {
            Ok(true) => found.push("MangaUpdates"),
            Ok(false) => {}
            Err(e) => {
                if failed("MangaUpdates", e, &["rate limit", "could not reach"]) {
                    sources.mangaupdates = None;
                }
            }
        }
    }

    let mut suwayomi_status = String::new();
    if let Some(suwayomi) = sources.suwayomi.as_mut() {
        match suwayomi_chapters(suwayomi, db, key, now) {
            Ok(Some(status)) => {
                found.push("Suwayomi");
                suwayomi_status = status;
            }
            Ok(None) => {}
            Err(e) => {
                if failed("Suwayomi", e, &["username and password", "could not reach", "address", "HTTP"]) {
                    sources.suwayomi = None;
                }
            }
        }
    }

    if info.status.is_empty() {
        info.status = suwayomi_status;
    }
    db.set_follow_manga(key, &info)?;

    if found.is_empty() {
        match last_error {
            Some(error) => bail!(error),
            None if sources.suwayomi.is_some() => bail!("not found on MangaUpdates or in Suwayomi's library under this name"),
            None => bail!("not found on MangaUpdates under this name"),
        }
    }
    db.set_follow_checked(key, now)?;
    Ok(())
}

/// Stores a manga's latest releases on MangaUpdates, finding which series
/// it is there first, by one of `names`, if that isn't known. False if
/// MangaUpdates hasn't got it.
fn mangaupdates_chapters(
    client: &mut mangaupdates::Client,
    db: &mut Database,
    key: &SeriesKey,
    names: &[String],
    info: &mut MangaSeries,
) -> Result<bool> {
    let id = match info.mangaupdates {
        Some(id) => id,
        None => {
            // Its own name first; a few of AniList's are plenty.
            let series = client.find_series(&names[..names.len().min(4)])?;
            info.mangaupdates = Some(series.as_ref().map_or(0, |s| s.id));
            if let Some(series) = series {
                info.mangaupdates_url = series.url;
                info.mangaupdates_title = series.title;
                if info.cover.is_empty() {
                    info.cover = series.cover.unwrap_or_default();
                }
            }
            db.set_follow_manga(key, info)?;
            info.mangaupdates.unwrap_or_default()
        }
    };
    if id == 0 {
        db.save_manga_chapters(key, MANGAUPDATES, &[])?;
        return Ok(false);
    }
    let releases = client.releases(id)?;
    let chapters: Vec<MangaChapter> = releases
        .iter()
        .flat_map(|release| {
            release.numbers().into_iter().map(|number| MangaChapter {
                source: MANGAUPDATES.to_owned(),
                number,
                released: release.date.clone(),
                url: info.mangaupdates_url.clone(),
                note: release.groups.join(", "),
            })
        })
        .collect();
    db.save_manga_chapters(key, MANGAUPDATES, &chapters)?;
    Ok(true)
}

/// Stores the chapters Suwayomi has of a manga in its library, asking it to
/// fetch them from its source first if it hasn't lately. Returns the
/// source's status for it, or None if it isn't in the library.
fn suwayomi_chapters(suwayomi: &mut Suwayomi, db: &mut Database, key: &SeriesKey, now: i64) -> Result<Option<String>> {
    if suwayomi.library.is_none() {
        suwayomi.library = Some(suwayomi.client.library()?);
    }
    let wanted = normalize_name(&key.series);
    let manga = suwayomi.library.iter().flatten().find(|m| normalize_name(&m.title) == wanted).cloned();
    let Some(manga) = manga else {
        db.save_manga_chapters(key, SUWAYOMI, &[])?;
        return Ok(None);
    };
    if manga.chapters_fetched.is_none_or(|fetched| now - fetched > SUWAYOMI_REFRESH_SECS)
        && let Err(e) = suwayomi.client.refresh_chapters(manga.id)
    {
        // Its source may be down; what Suwayomi already has will do.
        eprintln!("Suwayomi couldn't fetch the chapters of {}: {e:#}", manga.title);
    }
    let url = suwayomi.client.manga_url(manga.id);
    let chapters: Vec<MangaChapter> = suwayomi
        .client
        .chapters(manga.id)?
        .into_iter()
        .map(|c| MangaChapter {
            source: SUWAYOMI.to_owned(),
            number: format_chapter(c.number),
            released: c.uploaded,
            url: url.clone(),
            note: manga.source.clone(),
        })
        .collect();
    db.save_manga_chapters(key, SUWAYOMI, &chapters)?;
    Ok(Some(status_label(&manga.status).to_owned()))
}

/// Looks up a manga's status (and a cover) on AniList, finding which entry
/// it is first if that isn't known. Returns the other names it goes by.
fn anilist_media(client: &mut anilist::Client, key: &SeriesKey, info: &mut MangaSeries) -> Result<Vec<String>> {
    let media = match info.anilist {
        Some(id) if id != 0 => Some(client.media_status(id)?),
        _ => {
            let lookup = MangaLookup { series: key.series.clone(), ..MangaLookup::default() };
            anilist::best_match(&client.search(&key.series)?, &lookup).cloned()
        }
    };
    info.anilist = Some(media.as_ref().map_or(0, |m| m.id));
    let Some(media) = media else { return Ok(Vec::new()) };
    info.status = media.status_label().to_owned();
    if let Some(cover) = media.cover_url() {
        info.cover = cover.to_owned();
    }
    Ok(media.titles().map(str::to_owned).collect())
}

/// A Suwayomi status as the pull list shows it.
fn status_label(status: &str) -> &'static str {
    match status {
        "ONGOING" => "Ongoing",
        "COMPLETED" | "PUBLISHING_FINISHED" => "Completed",
        "CANCELLED" => "Cancelled",
        "ON_HIATUS" => "Hiatus",
        _ => "",
    }
}

/// Metron's status for a series is looked up again after this long.
const METRON_STATUS_REFRESH_SECS: i64 = 7 * 86_400;
/// Metron issues are fetched from this long before today, so recent ones
/// ComicVine hasn't listed yet are included as well as announced ones.
const METRON_ISSUES_SINCE_DAYS: i64 = 183;
/// At most this many announced issues of a series have their order cutoff
/// and price fetched in one check; the rest wait for the next.
const METRON_DETAILS_PER_SERIES: usize = 4;

/// Brings what Metron says about a followed series up to date: which
/// Metron series it is (matched by its ComicVine ID), its status (weekly),
/// and its recent and announced issues, with the order cutoffs and prices
/// of those announced.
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
        let mut issues = client.issues_since(id, &since)?;
        let stored = db.metron_issues()?.remove(&id).unwrap_or_default();
        add_metron_details(client, &mut issues, &stored)?;
        db.save_metron_issues(id, &issues)?;
    }
    Ok(())
}

/// Fills in the order cutoffs and prices of announced issues: those stored
/// if Metron's record hasn't changed since, or else fetched. An issue keeps
/// its `modified` only once its details are in, so any left for the next
/// check are fetched then.
fn add_metron_details(client: &mut metron::Client, issues: &mut [metron::Issue], stored: &[metron::Issue]) -> Result<()> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut fetched = 0;
    for issue in issues.iter_mut() {
        let release = issue.store_date.as_deref().or(issue.cover_date.as_deref());
        if release.is_some_and(|date| date < today.as_str()) {
            // Out already: its order cutoff has passed.
            issue.modified.clear();
            continue;
        }
        if let Some(known) = stored.iter().find(|s| s.id == issue.id && !s.modified.is_empty() && s.modified == issue.modified) {
            issue.foc_date = known.foc_date.clone();
            issue.price = known.price.clone();
            continue;
        }
        if fetched == METRON_DETAILS_PER_SERIES {
            issue.modified.clear();
            continue;
        }
        fetched += 1;
        match client.issue(issue.id) {
            Ok(detail) => {
                issue.foc_date = detail.foc_date.clone();
                issue.price = detail.price_label();
            }
            Err(e) if metron_check::stops_lookups(&format!("{e:#}")) => return Err(e),
            Err(e) => {
                eprintln!("Couldn't fetch Metron issue {}: {e:#}", issue.id);
                issue.modified.clear();
            }
        }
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
