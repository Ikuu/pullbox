//! Looking comics up on Metron for the Series Check, in the background:
//! which issues trades collect, and where finished series ended. Each
//! result is saved to the database as it comes, so a lookup that's stopped
//! carries on where it left off next time.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use anyhow::Result;

use super::pull_list::comicvine_issue_id;
use super::series_check::{Issues, Kind, MetronFacts, SeriesEnd, classify, format_issues, issue_number, normalize_series};
use super::{ComicRecord, Database};
use crate::comicinfo::ComicInfo;
use crate::util::now_secs;
use crate::{archive, metron};

/// Trades Metron didn't have, and series that hadn't ended, are looked up
/// again after this long.
const RECHECK_SECS: i64 = 30 * 86_400;
/// How many of a series' comics to read for one tagged from ComicVine or Metron.
const COMICS_TO_TRY: usize = 3;
/// Issues fetched to find where a series ended; more means the list was
/// cut short, so its last issue isn't known.
const MAX_LISTED: usize = 300;

/// Which Metron issue a comic is.
pub enum Found {
    Issue { id: u64, series: Option<u64> },
    /// Tagged from ComicVine, but Metron hasn't got it.
    NotOnMetron,
    /// Tagged from neither ComicVine nor Metron, so it can't be matched.
    Untagged,
}

/// Finds the Metron issue a comic is from its tags: Metron's own ID, or its
/// ComicVine ID, which Metron records too.
pub fn find_issue(client: &mut metron::Client, info: &ComicInfo) -> Result<Found> {
    if let Some(id) = info.get("Notes").and_then(metron::issue_id_in_notes) {
        return Ok(Found::Issue { id, series: None });
    }
    let Some(comicvine) = comicvine_issue_id(info.get("Notes"), info.get("Web")) else { return Ok(Found::Untagged) };
    Ok(match client.issue_for_comicvine(comicvine)? {
        Some(found) => Found::Issue { id: found.id, series: Some(found.series.id) },
        None => Found::NotOnMetron,
    })
}

/// Whether an error means Metron can't be used for now, rather than that
/// one comic couldn't be looked up.
pub fn stops_lookups(error: &str) -> bool {
    ["rate limit", "username and password", "could not reach"].iter().any(|s| error.contains(s))
}

/// What a lookup will do.
#[derive(Debug, Default)]
pub struct Plan {
    /// Trades to find the contents of, with their series' name.
    pub trades: Vec<(PathBuf, String)>,
    pub series: Vec<SeriesLookup>,
}

impl Plan {
    pub fn len(&self) -> usize {
        self.trades.len() + self.series.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Roughly how many requests it'll take: two for a trade, three for a series.
    pub fn requests(&self) -> usize {
        self.trades.len() * 2 + self.series.len() * 3
    }
}

/// A series to find the end of.
#[derive(Debug, PartialEq)]
pub struct SeriesLookup {
    /// Its name normalised with [`normalize_series`].
    pub key: String,
    pub name: String,
    /// Its comics, newest first, to find one tagged from ComicVine or Metron.
    pub comics: Vec<PathBuf>,
    /// Its Metron series, if the pull list knows it.
    pub metron_series: Option<u64>,
    /// The year it began, from the Volume tag, to find it by name if none
    /// of its comics are tagged.
    pub year: Option<i32>,
    /// `YYYY-MM-DD`: the newest cover date in the library. Issues from then
    /// on are fetched to find its last.
    pub since: Option<String>,
}

/// What there is to look up among `comics`: trades not looked up yet (or
/// Metron didn't have a while ago), and series not known to have ended.
/// `entered` trades are left out, as the user's word goes. `followed` holds
/// the Metron series the pull list found, by normalised name.
pub fn plan(
    comics: &[ComicRecord],
    entered: &HashMap<PathBuf, String>,
    facts: &MetronFacts,
    followed: &HashMap<String, u64>,
    now: i64,
) -> Plan {
    let stale = |checked: i64| now - checked > RECHECK_SECS;
    let mut plan = Plan::default();
    let mut groups: BTreeMap<String, Vec<&ComicRecord>> = BTreeMap::new();
    for comic in comics.iter().filter(|c| c.meta.has_info && !c.meta.series.trim().is_empty()) {
        groups.entry(normalize_series(&comic.meta.series)).or_default().push(comic);
        if entered.contains_key(&comic.path) || classify(comic, false) != Kind::Trade {
            continue;
        }
        let wanted = match facts.collects.get(&comic.path) {
            None => true,
            Some((issues, checked)) => issues.is_empty() && stale(*checked),
        };
        if wanted {
            plan.trades.push((comic.path.clone(), comic.meta.series.clone()));
        }
    }

    for (key, mut comics) in groups {
        let wanted = match facts.ends.get(&key) {
            None => true,
            Some(end) => end.ended_at().is_none() && stale(end.checked),
        };
        if !wanted {
            continue;
        }
        let date = |c: &ComicRecord| c.meta.year.map(|y| (y, c.meta.month.unwrap_or(1)));
        comics.sort_by_key(|c| std::cmp::Reverse(date(c)));
        plan.series.push(SeriesLookup {
            metron_series: followed.get(&key).copied(),
            name: comics[0].meta.series.clone(),
            year: comics.iter().filter_map(|c| c.meta.volume).find(|&v| v > 1900),
            since: comics.iter().find_map(|c| date(c)).map(|(y, m)| format!("{y:04}-{m:02}-01")),
            comics: comics.iter().map(|c| c.path.clone()).collect(),
            key,
        });
    }
    plan
}

pub enum LookupEvent {
    Progress { done: usize, total: usize, current: String },
    /// A trade's contents ("#1–6"), or empty if Metron hasn't got it.
    Collects { path: PathBuf, issues: String, checked: i64 },
    SeriesEnd { key: String, end: SeriesEnd },
    /// Done, or stopped by `error`. `untagged` trades couldn't be looked up
    /// as they weren't tagged from ComicVine or Metron.
    Finished { error: Option<String>, untagged: usize },
}

/// A lookup in progress. Dropping it stops the lookup after the current comic.
pub struct LookupHandle {
    pub events: Receiver<LookupEvent>,
    stop: Arc<AtomicBool>,
}

impl LookupHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for LookupHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn(db_path: PathBuf, login: (String, String), plan: Plan, notify: impl Fn() + Send + 'static) -> LookupHandle {
    let (tx, events) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            notify();
        };
        let mut untagged = 0;
        let error = run(&db_path, &login, &plan, &stopped, &mut untagged, &send).err();
        send(LookupEvent::Finished { error: error.map(|e| format!("{e:#}")), untagged });
    });
    LookupHandle { events, stop }
}

fn run(
    db_path: &Path,
    (user, password): &(String, String),
    plan: &Plan,
    stop: &AtomicBool,
    untagged: &mut usize,
    send: &dyn Fn(LookupEvent),
) -> Result<()> {
    let db = Database::open(db_path)?;
    let mut client = metron::Client::new(user, password);
    let total = plan.len();
    let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();

    for (i, (path, series)) in plan.trades.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        send(LookupEvent::Progress { done: i, total, current: name(path) });
        match trade_contents(&mut client, path, series) {
            Ok(Some(issues)) => {
                let checked = now_secs();
                db.set_metron_collects(path, &issues, checked)?;
                send(LookupEvent::Collects { path: path.clone(), issues, checked });
            }
            Ok(None) => *untagged += 1,
            Err(e) if stops_lookups(&format!("{e:#}")) => return Err(e),
            // An unreadable file or odd record: the rest carry on.
            Err(e) => eprintln!("Couldn't look up {} on Metron: {e:#}", path.display()),
        }
    }

    for (i, series) in plan.series.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        send(LookupEvent::Progress { done: plan.trades.len() + i, total, current: series.name.clone() });
        match series_end(&mut client, series) {
            Ok(end) => {
                db.set_metron_series_end(&series.key, &end)?;
                send(LookupEvent::SeriesEnd { key: series.key.clone(), end });
            }
            Err(e) if stops_lookups(&format!("{e:#}")) => return Err(e),
            Err(e) => eprintln!("Couldn't look up {} on Metron: {e:#}", series.name),
        }
    }
    send(LookupEvent::Progress { done: total, total, current: String::new() });
    Ok(())
}

/// The issues of `series` a trade collects, as Metron lists its reprints:
/// empty if Metron hasn't got it (or doesn't say), `None` if it can't be
/// matched.
fn trade_contents(client: &mut metron::Client, path: &Path, series: &str) -> Result<Option<String>> {
    let info = archive::read_comic_info(path)?;
    let id = match find_issue(client, &info)? {
        Found::Issue { id, .. } => id,
        Found::NotOnMetron => return Ok(Some(String::new())),
        Found::Untagged => return Ok(None),
    };
    let issues: Issues = client.issue(id)?.reprinted_numbers(series, normalize_series).into_iter().collect();
    Ok(Some(if issues.is_empty() { String::new() } else { format_issues(&issues) }))
}

/// What Metron says about a series: its status and, if it's ended, its
/// last issue number.
fn series_end(client: &mut metron::Client, lookup: &SeriesLookup) -> Result<SeriesEnd> {
    let checked = now_secs();
    let Some(id) = metron_series(client, lookup)? else {
        return Ok(SeriesEnd { metron_series: 0, checked, ..SeriesEnd::default() });
    };
    let series = client.series(id)?;
    let mut end = SeriesEnd { metron_series: id, status: series.status.clone(), last_number: None, checked };
    if series.ended() {
        let since = lookup.since.as_deref().unwrap_or("1900-01-01");
        let issues = client.issues_since(id, since)?;
        if issues.len() < MAX_LISTED {
            end.last_number = issues.iter().filter_map(|i| issue_number(&i.number)).max();
        }
    }
    Ok(end)
}

/// Which Metron series a library series is: the pull list's, or that of a
/// tagged comic in it, or else the one with its name that began in the
/// year its Volume tag gives.
fn metron_series(client: &mut metron::Client, lookup: &SeriesLookup) -> Result<Option<u64>> {
    if let Some(id) = lookup.metron_series.filter(|&id| id != 0) {
        return Ok(Some(id));
    }
    for path in lookup.comics.iter().take(COMICS_TO_TRY) {
        let Ok(info) = archive::read_comic_info(path) else { continue };
        match find_issue(client, &info)? {
            Found::Issue { series: Some(series), .. } => return Ok(Some(series)),
            Found::Issue { id, series: None } => return Ok(Some(client.issue(id)?.series.id)),
            // Others in the series may be, though it's unlikely.
            Found::NotOnMetron => break,
            Found::Untagged => {}
        }
    }
    match lookup.year {
        Some(year) => client.find_series(&lookup.name, year, normalize_series),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{Format, Summary};

    fn comic(path: &str, series: &str, number: &str, title: &str, date: (i32, i32)) -> ComicRecord {
        let pages = if number.is_empty() { 160 } else { 28 };
        let summary = Summary { format: Format::Cbz, page_count: pages, recompressible_pages: 0, comic_info: None };
        let mut comic = ComicRecord::from_summary(PathBuf::from(path), 1, 1, 1, summary);
        comic.meta.has_info = true;
        comic.meta.series = series.into();
        comic.meta.number = number.into();
        comic.meta.title = title.into();
        comic.meta.volume = Some(2012);
        comic.meta.year = Some(date.0);
        comic.meta.month = Some(date.1);
        comic
    }

    #[test]
    fn plans_what_isnt_known_yet() {
        let comics = vec![
            comic("/saga/v1", "Saga", "", "Vol. 1", (2012, 10)),
            comic("/saga/v2", "Saga", "", "Vol. 2", (2013, 7)),
            comic("/saga/13", "Saga", "13", "", (2013, 8)),
            comic("/saga/14", "Saga", "14", "", (2013, 9)),
            comic("/paper/1", "Paper Girls", "1", "", (2015, 10)),
        ];
        let now = 100 * 86_400;
        let facts = MetronFacts {
            // Known; and looked up lately but not found.
            collects: HashMap::from([
                (PathBuf::from("/saga/v1"), ("#1–6".to_owned(), now)),
                (PathBuf::from("/saga/v2"), (String::new(), now - 86_400)),
            ]),
            // Ended, so it's done with.
            ends: HashMap::from([(
                "paper girls".to_owned(),
                SeriesEnd { metron_series: 3, status: "Completed".into(), last_number: Some(30), checked: 0 },
            )]),
        };
        let followed = HashMap::from([("saga".to_owned(), 916)]);
        let plan = plan(&comics, &HashMap::new(), &facts, &followed, now);
        assert!(plan.trades.is_empty());
        assert_eq!(
            plan.series,
            [SeriesLookup {
                key: "saga".into(),
                name: "Saga".into(),
                comics: ["/saga/14", "/saga/13", "/saga/v2", "/saga/v1"].map(PathBuf::from).to_vec(),
                metron_series: Some(916),
                year: Some(2012),
                since: Some("2013-09-01".into()),
            }]
        );

        // A month on, the trade Metron didn't have is tried again; one the
        // user entered contents for never is.
        let entered = HashMap::from([(PathBuf::from("/saga/v1"), "1-6".to_owned())]);
        let later = plan_trades(&comics, &entered, &MetronFacts::default(), now);
        assert_eq!(later, ["/saga/v2"]);
        let plan = super::plan(&comics, &HashMap::new(), &facts, &followed, now + RECHECK_SECS);
        assert_eq!(plan.trades, [(PathBuf::from("/saga/v2"), "Saga".to_owned())]);
    }

    fn plan_trades(comics: &[ComicRecord], entered: &HashMap<PathBuf, String>, facts: &MetronFacts, now: i64) -> Vec<String> {
        plan(comics, entered, facts, &HashMap::new(), now).trades.iter().map(|(p, _)| p.display().to_string()).collect()
    }
}
