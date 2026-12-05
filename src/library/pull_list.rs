//! The pull list: series the user follows, and their issues on ComicVine
//! that aren't in the library yet.

use std::collections::{HashMap, HashSet};

use super::{ComicRecord, LibraryKind, Root, kind_of};
use crate::comicvine::{Image, ListedIssue, normalize_number};
use crate::metron;

/// A series in the library, by its name as tagged.
///
/// The Volume tag isn't part of it: some tag it with the series' start
/// year, others with the collected edition an issue belongs to, which would
/// split one run into several. Different runs sharing a name are told apart
/// by cover date instead (see [`Owned`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SeriesKey {
    pub series: String,
}

impl SeriesKey {
    pub fn of(comic: &ComicRecord) -> Option<Self> {
        let series = comic.meta.series.trim();
        (!series.is_empty()).then(|| Self { series: series.to_owned() })
    }

    pub fn label(&self) -> String {
        self.series.clone()
    }
}

/// A followed series, and the ComicVine series it was found to be.
#[derive(Clone, Debug, PartialEq)]
pub struct Follow {
    pub key: SeriesKey,
    pub cv_volume: Option<u64>,
    pub cv_name: String,
    /// When its issues were last fetched, in seconds since the Unix epoch.
    pub checked: Option<i64>,
    pub metron: MetronSeries,
}

/// What Metron says about a followed series.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetronSeries {
    /// Its Metron series: `Some(0)` if Metron doesn't have it, `None` if
    /// that isn't known yet.
    pub id: Option<u64>,
    /// "Ongoing", "Completed", "Cancelled" or "Hiatus"; empty if unknown.
    pub status: String,
    /// E.g. "Ongoing Series" or "Limited Series".
    pub series_type: String,
    /// When the above was last looked up, in seconds since the Unix epoch.
    pub checked: Option<i64>,
}

/// A series worth following: one still coming out, going by its covers.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub key: SeriesKey,
    pub publisher: String,
    pub comics: usize,
    /// The newest cover date in the library, as (year, month).
    pub latest: (i32, i32),
}

/// Series in comic folders (manga aren't on ComicVine) with an issue
/// cover-dated `since` (year, month) or later, newest first. Followed series
/// are left out.
pub fn suggestions(comics: &[ComicRecord], roots: &[Root], followed: &HashSet<SeriesKey>, since: (i32, i32)) -> Vec<Suggestion> {
    let mut found: HashMap<SeriesKey, Suggestion> = HashMap::new();
    for comic in comics.iter().filter(|c| kind_of(roots, &c.path) == LibraryKind::Comic) {
        let Some(key) = SeriesKey::of(comic).filter(|k| !followed.contains(k)) else { continue };
        let date = (comic.meta.year.unwrap_or(0), comic.meta.month.unwrap_or(1));
        let entry = found.entry(key.clone()).or_insert_with(|| Suggestion {
            key,
            publisher: String::new(),
            comics: 0,
            latest: (0, 0),
        });
        entry.comics += 1;
        if date > entry.latest {
            entry.latest = date;
            entry.publisher = comic.meta.publisher.clone();
        }
    }
    let mut suggestions: Vec<Suggestion> = found.into_values().filter(|s| s.latest >= since).collect();
    suggestions.sort_by(|a, b| b.latest.cmp(&a.latest).then_with(|| a.key.cmp(&b.key)));
    suggestions
}

/// The year and month `months` before (year, month).
pub fn months_before((year, month): (i32, i32), months: i32) -> (i32, i32) {
    let index = year * 12 + (month - 1) - months;
    (index.div_euclid(12), index.rem_euclid(12) + 1)
}

/// The issues of a series in the library: the cover dates, as (year,
/// month), of the comics with each normalised number. A name can cover
/// several runs, each with its own #1.
pub type Owned = HashMap<String, Vec<Option<(i32, i32)>>>;

/// Cover dates further apart than this are different issues with the same
/// number. Some taggers use the date an issue went on sale, a month or two
/// before its cover date.
const SAME_ISSUE_MONTHS: i32 = 4;

/// The issues of each series in the library.
pub fn owned_issues(comics: &[ComicRecord]) -> HashMap<SeriesKey, Owned> {
    let mut owned: HashMap<SeriesKey, Owned> = HashMap::new();
    for comic in comics {
        if let Some(key) = SeriesKey::of(comic)
            && !comic.meta.number.trim().is_empty()
        {
            let date = comic.meta.year.map(|year| (year, comic.meta.month.unwrap_or(1)));
            owned.entry(key).or_default().entry(normalize_number(&comic.meta.number)).or_default().push(date);
        }
    }
    owned
}

/// Whether the library has this issue: one with its number and, where both
/// dates are known, a cover date within a few months of it.
fn is_owned(issue: &ListedIssue, owned: &Owned) -> bool {
    owned.get(&normalize_number(&issue.issue_number)).is_some_and(|dates| dates.iter().any(|&date| dated_near(date, issue)))
}

/// Whether a comic in the library is this issue, by the same test.
pub fn is_issue(comic: &ComicRecord, issue: &ListedIssue) -> bool {
    let number = comic.meta.number.trim();
    let date = comic.meta.year.map(|year| (year, comic.meta.month.unwrap_or(1)));
    !number.is_empty() && normalize_number(number) == normalize_number(&issue.issue_number) && dated_near(date, issue)
}

/// Whether a comic dated (year, month) can be this issue: true if either
/// date is unknown.
fn dated_near(date: Option<(i32, i32)>, issue: &ListedIssue) -> bool {
    match (date, issue.cover_date.as_deref().and_then(year_month)) {
        (Some((y1, m1)), Some((y2, m2))) => ((y1 * 12 + m1) - (y2 * 12 + m2)).abs() <= SAME_ISSUE_MONTHS,
        _ => true,
    }
}

/// (year, month) of a `YYYY-MM-DD` date.
fn year_month(date: &str) -> Option<(i32, i32)> {
    let mut parts = date.split('-');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// What a followed series has on ComicVine that the library doesn't.
#[derive(Debug, Default, PartialEq)]
pub struct SeriesStatus<'a> {
    /// Out, and newer than the newest issue in the library. Oldest first.
    pub new: Vec<&'a ListedIssue>,
    /// Not in shops yet. Soonest first.
    pub upcoming: Vec<&'a ListedIssue>,
    /// Out between the oldest and newest issues in the library: gaps.
    /// Issues from before the oldest are left out: that's where the reader
    /// started. Oldest first.
    pub missing: Vec<&'a ListedIssue>,
}

impl SeriesStatus<'_> {
    pub fn is_empty(&self) -> bool {
        self.new.is_empty() && self.upcoming.is_empty() && self.missing.is_empty()
    }
}

/// Sorts a series' issues into new, upcoming and missing. `today` is
/// `YYYY-MM-DD`, like ComicVine's dates, so they compare as text.
pub fn status<'a>(issues: &'a [ListedIssue], owned: &Owned, today: &str) -> SeriesStatus<'a> {
    let is_owned = |issue: &ListedIssue| is_owned(issue, owned);
    let owned_dates = || issues.iter().filter(|i| is_owned(i)).filter_map(|i| i.cover_date.as_deref());
    let (oldest_owned, newest_owned) = (owned_dates().min(), owned_dates().max());

    let mut status = SeriesStatus::default();
    for issue in issues.iter().filter(|i| !is_owned(i)) {
        // Without a store date, a cover date still to come means it isn't out.
        let release = issue.store_date.as_deref().or(issue.cover_date.as_deref());
        let newer = match (issue.cover_date.as_deref(), newest_owned) {
            (Some(cover), Some(newest)) => cover > newest,
            _ => true,
        };
        if release.is_none_or(|date| date > today) {
            status.upcoming.push(issue);
        } else if newer {
            status.new.push(issue);
        } else if issue.cover_date.as_deref().zip(oldest_owned).is_some_and(|(cover, oldest)| cover > oldest) {
            status.missing.push(issue);
        }
    }
    let by_date = |i: &&ListedIssue| (i.store_date.clone().or(i.cover_date.clone()), i.id);
    status.new.sort_by_key(by_date);
    status.upcoming.sort_by_key(by_date);
    status.missing.sort_by_key(|i| (i.cover_date.clone(), i.id));
    status
}

/// A followed series with issues the library doesn't have.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesReport {
    pub key: SeriesKey,
    pub new: Vec<ListedIssue>,
    pub missing: Vec<ListedIssue>,
}

/// The whole pull list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Series with new or missing issues; those with the newest releases first.
    pub series: Vec<SeriesReport>,
    /// Issues not out yet, across every series, soonest first.
    pub upcoming: Vec<(SeriesKey, ListedIssue)>,
    /// Checked series with nothing new, missing or coming.
    pub up_to_date: usize,
    /// Followed series whose issues haven't been fetched yet.
    pub unchecked: Vec<SeriesKey>,
    /// Every followed series, by name.
    pub following: Vec<Following>,
}

/// Where the library is up to with a followed series.
#[derive(Clone, Debug, PartialEq)]
pub struct Following {
    pub key: SeriesKey,
    pub checked: bool,
    /// The newest issue on ComicVine (or Metron) that the library has.
    pub newest_owned: Option<ListedIssue>,
    /// The newest issue that's out.
    pub newest_out: Option<ListedIssue>,
    /// The next issue announced, if any.
    pub next: Option<ListedIssue>,
    pub new: usize,
    /// What Metron says about it, if anything.
    pub metron: MetronSeries,
}

impl Report {
    pub fn new_count(&self) -> usize {
        self.series.iter().map(|s| s.new.len()).sum()
    }
}

pub fn report(
    follows: &[Follow],
    issues: &HashMap<u64, Vec<ListedIssue>>,
    metron_issues: &HashMap<u64, Vec<metron::Issue>>,
    owned: &HashMap<SeriesKey, Owned>,
    today: &str,
) -> Report {
    let none = Owned::new();
    let mut report = Report::default();
    for follow in follows {
        let from_comicvine = follow.cv_volume.filter(|_| follow.checked.is_some()).and_then(|v| issues.get(&v));
        let from_metron = follow.metron.id.filter(|&id| id != 0).and_then(|id| metron_issues.get(&id));
        let merged = merge_issues(from_comicvine.map(Vec::as_slice).unwrap_or_default(), from_metron.map(Vec::as_slice).unwrap_or_default());
        let listed = (from_comicvine.is_some() || from_metron.is_some()).then_some(&merged);
        let series_owned = owned.get(&follow.key).unwrap_or(&none);
        let release = |i: &&ListedIssue| i.store_date.clone().or(i.cover_date.clone());
        let all = merged.as_slice();
        let series_status = status(all, series_owned, today);
        report.following.push(Following {
            key: follow.key.clone(),
            checked: follow.checked.is_some(),
            newest_owned: all.iter().filter(|i| is_owned(i, series_owned)).max_by_key(|i| (i.cover_date.clone(), i.id)).cloned(),
            newest_out: all
                .iter()
                .filter(|i| release(i).is_some_and(|date| date.as_str() <= today))
                .max_by_key(|i| (i.cover_date.clone(), i.id))
                .cloned(),
            next: series_status.upcoming.first().map(|&i| i.clone()),
            new: series_status.new.len(),
            metron: follow.metron.clone(),
        });
        let Some(listed) = listed else {
            if follow.checked.is_none() {
                report.unchecked.push(follow.key.clone());
            } else {
                // Checked, and ComicVine lists no issues yet.
                report.up_to_date += 1;
            }
            continue;
        };
        let status = status(listed, owned.get(&follow.key).unwrap_or(&none), today);
        if status.is_empty() {
            report.up_to_date += 1;
            continue;
        }
        let cloned = |list: &[&ListedIssue]| list.iter().map(|&i| i.clone()).collect::<Vec<_>>();
        report.upcoming.extend(status.upcoming.iter().map(|&i| (follow.key.clone(), i.clone())));
        if !status.new.is_empty() || !status.missing.is_empty() {
            report.series.push(SeriesReport { key: follow.key.clone(), new: cloned(&status.new), missing: cloned(&status.missing) });
        }
    }
    report.following.sort_by(|a, b| crate::util::natural_cmp(&a.key.series.to_lowercase(), &b.key.series.to_lowercase()));
    let newest = |s: &SeriesReport| s.new.last().and_then(|i| i.store_date.clone().or(i.cover_date.clone()));
    report.series.sort_by(|a, b| newest(b).cmp(&newest(a)).then_with(|| a.key.cmp(&b.key)));
    report.upcoming.sort_by(|(_, a), (_, b)| {
        let date = |i: &ListedIssue| i.store_date.clone().or(i.cover_date.clone());
        date(a).cmp(&date(b)).then(a.id.cmp(&b.id))
    });
    report
}

/// Metron issue IDs are kept apart from ComicVine's by adding this.
const METRON_ID_BASE: u64 = 1 << 48;

/// ComicVine's issues of a series, and Metron's of any number ComicVine
/// doesn't have: ComicVine is often a few weeks behind with new issues.
pub fn merge_issues(comicvine: &[ListedIssue], metron: &[metron::Issue]) -> Vec<ListedIssue> {
    let known: HashSet<String> = comicvine.iter().map(|i| normalize_number(&i.issue_number)).collect();
    let extra = metron.iter().filter(|i| !i.number.trim().is_empty() && !known.contains(&normalize_number(&i.number)));
    let mut merged = comicvine.to_vec();
    merged.extend(extra.map(|i| ListedIssue {
        id: METRON_ID_BASE + i.id,
        issue_number: i.number.clone(),
        name: None,
        cover_date: i.cover_date.clone(),
        store_date: i.store_date.clone(),
        site_detail_url: String::new(),
        image: i.image.clone().map(|small_url| Image { small_url }),
    }));
    merged
}

/// The ComicVine issue ID a tagged comic was matched to, from its Notes
/// (`[CVDB1101426]`) or its ComicVine web address (`…/4000-1101426/`).
pub fn comicvine_issue_id(notes: Option<&str>, web: Option<&str>) -> Option<u64> {
    let digits = |text: &str| -> Option<u64> {
        let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
        text[..end].parse().ok()
    };
    let from_notes = notes.and_then(|n| n.find("[CVDB").and_then(|at| digits(&n[at + 5..])));
    let from_web = || {
        let web = web?;
        web.contains("comicvine.gamespot.com").then_some(())?;
        web.find("/4000-").and_then(|at| digits(&web[at + 6..]))
    };
    from_notes.or_else(from_web)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::archive::Format;
    use crate::library::model::ComicMeta;

    fn comic(path: &str, series: &str, volume: Option<i32>, number: &str, date: (i32, i32)) -> ComicRecord {
        ComicRecord {
            path: PathBuf::from(path),
            size: 1,
            modified: 0,
            added: 0,
            format: Format::Cbz,
            page_count: 20,
            compressed: false,
            meta: ComicMeta {
                has_info: true,
                series: series.into(),
                number: number.into(),
                volume,
                year: Some(date.0),
                month: Some(date.1),
                publisher: "DC Comics".into(),
                ..ComicMeta::default()
            },
        }
    }

    fn issue(id: u64, number: &str, cover: Option<&str>, store: Option<&str>) -> ListedIssue {
        ListedIssue {
            id,
            issue_number: number.into(),
            name: None,
            cover_date: cover.map(Into::into),
            store_date: store.map(Into::into),
            site_detail_url: String::new(),
            image: None,
        }
    }

    #[test]
    fn suggests_current_comic_series_only() {
        let roots = [
            Root { path: PathBuf::from("/c"), kind: LibraryKind::Comic },
            Root { path: PathBuf::from("/m"), kind: LibraryKind::Manga },
        ];
        // One run, whose Volume says which collected edition an issue is in.
        let comics = [
            comic("/c/a1.cbz", "Batgirl", Some(1), "1", (2025, 1)),
            comic("/c/a2.cbz", "Batgirl", Some(2), "12", (2026, 11)),
            comic("/c/a3.cbz", "Batgirl", Some(2024), "13", (2026, 10)),
            comic("/c/b.cbz", "Watchmen", Some(1986), "1", (1986, 9)),
            comic("/c/c.cbz", "Robin", None, "3", (2026, 8)),
            comic("/m/d.cbz", "Kingdom", None, "800", (2026, 11)),
        ];
        let robin = SeriesKey { series: "Robin".into() };
        let found = suggestions(&comics, &roots, &HashSet::from([robin]), (2026, 6));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].key.label(), "Batgirl");
        assert_eq!((found[0].comics, found[0].latest), (3, (2026, 11)));
    }

    #[test]
    fn counts_months_back_across_years() {
        assert_eq!(months_before((2026, 12), 6), (2026, 6));
        assert_eq!(months_before((2026, 3), 6), (2025, 9));
        assert_eq!(months_before((2026, 1), 1), (2025, 12));
    }

    #[test]
    fn sorts_issues_into_new_upcoming_and_missing() {
        let issues = [
            issue(26, "26", Some("2027-02-01"), Some("2026-12-02")),
            issue(25, "25", Some("2027-01-01"), Some("2026-11-04")),
            issue(24, "24", Some("2026-12-01"), Some("2026-10-07")),
            issue(23, "23", Some("2026-11-01"), Some("2026-09-02")),
            issue(22, "22", Some("2026-10-01"), Some("2026-08-05")),
            issue(21, "21", Some("2026-09-01"), Some("2026-07-01")),
            issue(20, "20", Some("2026-08-01"), Some("2026-06-03")),
            issue(27, "27", Some("2027-03-01"), None),
        ];
        // Reading from #21: #20 is from before then, not a gap.
        let owned = owned(&[("23", Some((2026, 11))), ("21", None)]);
        let s = status(&issues, &owned, "2026-11-20");
        let numbers = |list: &[&ListedIssue]| list.iter().map(|i| i.issue_number.clone()).collect::<Vec<_>>();
        assert_eq!(numbers(&s.new), ["24", "25"]);
        assert_eq!(numbers(&s.upcoming), ["26", "27"]);
        assert_eq!(numbers(&s.missing), ["22"]);
    }

    fn owned(issues: &[(&str, Option<(i32, i32)>)]) -> Owned {
        let mut owned = Owned::new();
        for (number, date) in issues {
            owned.entry(normalize_number(number)).or_default().push(*date);
        }
        owned
    }

    #[test]
    fn an_older_run_with_the_same_name_doesnt_count() {
        // A 2016 run's #3 isn't the new run's #3; a date a month or two off is.
        let issues = [issue(3, "3", Some("2026-03-01"), Some("2026-01-07")), issue(4, "4", Some("2026-04-01"), Some("2026-02-04"))];
        let owned = owned(&[("3", Some((2016, 9))), ("4", Some((2026, 2)))]);
        assert!(!is_owned(&issues[0], &owned), "the 2016 #3");
        assert!(is_owned(&issues[1], &owned), "dated by when it went on sale");
        // Without a date to go on, the number is enough.
        assert!(is_owned(&issues[0], &self::owned(&[("3", None)])));
    }

    fn metron_issue(id: u64, number: &str, cover: &str, store: Option<&str>) -> metron::Issue {
        metron::Issue {
            id,
            number: number.into(),
            cover_date: Some(cover.into()),
            store_date: store.map(Into::into),
            image: Some(format!("https://static.metron.cloud/{id}.jpg")),
        }
    }

    #[test]
    fn metron_fills_in_what_comicvine_lacks() {
        let comicvine = [issue(25, "25", Some("2027-01-01"), Some("2026-11-04"))];
        let metron = [
            metron_issue(1, "025", "2027-01-01", Some("2026-11-04")),
            metron_issue(2, "26", "2027-02-01", Some("2026-12-02")),
            metron_issue(3, "27", "2027-03-01", Some("2027-01-06")),
        ];
        let merged = merge_issues(&comicvine, &metron);
        let numbers: Vec<&str> = merged.iter().map(|i| i.issue_number.as_str()).collect();
        assert_eq!(numbers, ["25", "26", "27"], "#25 is ComicVine's, not twice");
        assert_eq!(merged[1].cover_url(), Some("https://static.metron.cloud/2.jpg"));

        // Through the report: #26 is new, #27 is next.
        let key = SeriesKey { series: "Absolute Batman".into() };
        let follow = Follow {
            key: key.clone(),
            cv_volume: Some(7),
            cv_name: String::new(),
            checked: Some(1),
            metron: MetronSeries { id: Some(9), status: "Ongoing".into(), ..MetronSeries::default() },
        };
        let owned = HashMap::from([(key, owned(&[("25", Some((2027, 1)))]))]);
        let r = report(
            &[follow],
            &HashMap::from([(7, comicvine.to_vec())]),
            &HashMap::from([(9, metron.to_vec())]),
            &owned,
            "2026-12-05",
        );
        let following = &r.following[0];
        assert_eq!(following.new, 1);
        assert_eq!(following.newest_out.as_ref().map(|i| i.issue_number.as_str()), Some("26"));
        assert_eq!(following.next.as_ref().map(|i| i.issue_number.as_str()), Some("27"));
        assert_eq!(r.upcoming.len(), 1);
    }

    #[test]
    fn matches_comics_to_issues() {
        let six = issue(6, "6", Some("2026-12-01"), Some("2026-10-21"));
        let undated = ComicRecord { meta: ComicMeta { year: None, month: None, ..comic("/c/6.cbz", "X", None, "006", (0, 0)).meta }, ..comic("/c/6.cbz", "X", None, "006", (0, 0)) };
        assert!(is_issue(&undated, &six), "no date to go on: the number is enough");
        assert!(is_issue(&comic("/c/a.cbz", "X", None, "6", (2026, 11)), &six));
        assert!(!is_issue(&comic("/c/b.cbz", "X", None, "6", (2014, 3)), &six), "another run's #6");
        assert!(!is_issue(&comic("/c/c.cbz", "X", None, "5", (2026, 12)), &six));
    }

    #[test]
    fn owning_the_newest_issue_leaves_nothing_new() {
        let issues = [issue(2, "2", Some("2026-10-01"), Some("2026-08-05")), issue(1, "001", Some("2026-09-01"), None)];
        let owned = owned(&[("1", Some((2026, 9))), ("2", Some((2026, 10)))]);
        assert!(status(&issues, &owned, "2026-11-20").is_empty());
    }

    #[test]
    fn reports_across_followed_series() {
        let key = |name: &str| SeriesKey { series: name.into() };
        let follow = |name: &str, cv: Option<u64>, checked: Option<i64>| Follow {
            key: key(name),
            cv_volume: cv,
            cv_name: String::new(),
            checked,
            metron: MetronSeries::default(),
        };
        let follows = [
            follow("A", Some(1), Some(1)),
            follow("B", Some(2), Some(1)),
            follow("C", Some(3), Some(1)),
            follow("D", None, None),
        ];
        let issues = HashMap::from([
            (1, vec![issue(11, "2", Some("2026-12-01"), Some("2026-10-01")), issue(12, "1", Some("2026-11-01"), None)]),
            (2, vec![issue(21, "5", Some("2027-01-01"), Some("2026-11-10")), issue(22, "6", Some("2027-02-01"), Some("2026-12-24"))]),
            (3, vec![issue(31, "1", Some("2026-01-01"), None)]),
        ]);
        let owned = HashMap::from([(key("A"), owned(&[("1", None)])), (key("C"), owned(&[("1", None)]))]);
        let r = report(&follows, &issues, &HashMap::new(), &owned, "2026-11-20");
        let names: Vec<&str> = r.series.iter().map(|s| s.key.series.as_str()).collect();
        assert_eq!(names, ["B", "A"], "the newest release first");
        assert_eq!(r.new_count(), 2);
        assert_eq!(r.upcoming.len(), 1);
        assert_eq!(r.upcoming[0].1.issue_number, "6");
        assert_eq!(r.up_to_date, 1);
        assert_eq!(r.unchecked, [key("D")]);

        // Every followed series is listed, with where the library is up to.
        let names: Vec<&str> = r.following.iter().map(|f| f.key.series.as_str()).collect();
        assert_eq!(names, ["A", "B", "C", "D"]);
        let a = &r.following[0];
        assert_eq!((a.newest_owned.as_ref().map(|i| i.id), a.newest_out.as_ref().map(|i| i.id), a.new), (Some(12), Some(11), 1));
        let c = &r.following[2];
        assert_eq!((c.newest_owned.as_ref().map(|i| i.id), c.newest_out.as_ref().map(|i| i.id), c.new), (Some(31), Some(31), 0));
        assert!(!r.following[3].checked);
    }

    #[test]
    fn reads_comicvine_issue_ids() {
        assert_eq!(comicvine_issue_id(Some("Scraped metadata from ComicVine [CVDB1101426]."), None), Some(1101426));
        let notes = "Scraped metadata from Amazon [ASINB0DZS66F3F]\r\n\r\nScraped metadata from ComicVine [CVDB781568].";
        assert_eq!(comicvine_issue_id(Some(notes), None), Some(781568));
        let web = "https://comicvine.gamespot.com/batgirl-6-mother-part-6-of-6/4000-1101426/";
        assert_eq!(comicvine_issue_id(Some("no id here"), Some(web)), Some(1101426));
        assert_eq!(comicvine_issue_id(None, Some("https://example.com/4000-12/")), None);
        assert_eq!(comicvine_issue_id(None, None), None);
    }
}
