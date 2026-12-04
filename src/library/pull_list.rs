//! The pull list: series the user follows, and their issues on ComicVine
//! that aren't in the library yet.

use std::collections::{HashMap, HashSet};

use super::{ComicRecord, LibraryKind, Root, kind_of};
use crate::comicvine::{ListedIssue, normalize_number};

/// A series in the library: its name and volume, as tagged.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SeriesKey {
    pub series: String,
    pub volume: Option<i32>,
}

impl SeriesKey {
    pub fn of(comic: &ComicRecord) -> Option<Self> {
        let series = comic.meta.series.trim();
        (!series.is_empty()).then(|| Self { series: series.to_owned(), volume: comic.meta.volume })
    }

    /// "Batgirl (2024)" for a start year, "Batgirl Vol. 5" for a volume number.
    pub fn label(&self) -> String {
        match self.volume {
            Some(year) if year >= 1900 => format!("{} ({year})", self.series),
            Some(volume) => format!("{} Vol. {volume}", self.series),
            None => self.series.clone(),
        }
    }

    /// A start year, if that's what the volume is.
    pub fn start_year(&self) -> Option<i32> {
        self.volume.filter(|&v| v >= 1900)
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

/// The issue numbers of each series in the library, normalised.
pub fn owned_issues(comics: &[ComicRecord]) -> HashMap<SeriesKey, HashSet<String>> {
    let mut owned: HashMap<SeriesKey, HashSet<String>> = HashMap::new();
    for comic in comics {
        if let Some(key) = SeriesKey::of(comic)
            && !comic.meta.number.trim().is_empty()
        {
            owned.entry(key).or_default().insert(normalize_number(&comic.meta.number));
        }
    }
    owned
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
pub fn status<'a>(issues: &'a [ListedIssue], owned: &HashSet<String>, today: &str) -> SeriesStatus<'a> {
    let is_owned = |issue: &ListedIssue| owned.contains(&normalize_number(&issue.issue_number));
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
}

impl Report {
    pub fn new_count(&self) -> usize {
        self.series.iter().map(|s| s.new.len()).sum()
    }
}

pub fn report(
    follows: &[Follow],
    issues: &HashMap<u64, Vec<ListedIssue>>,
    owned: &HashMap<SeriesKey, HashSet<String>>,
    today: &str,
) -> Report {
    let none = HashSet::new();
    let mut report = Report::default();
    for follow in follows {
        let Some(listed) = follow.cv_volume.filter(|_| follow.checked.is_some()).and_then(|v| issues.get(&v)) else {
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
    let newest = |s: &SeriesReport| s.new.last().and_then(|i| i.store_date.clone().or(i.cover_date.clone()));
    report.series.sort_by(|a, b| newest(b).cmp(&newest(a)).then_with(|| a.key.cmp(&b.key)));
    report.upcoming.sort_by(|(_, a), (_, b)| {
        let date = |i: &ListedIssue| i.store_date.clone().or(i.cover_date.clone());
        date(a).cmp(&date(b)).then(a.id.cmp(&b.id))
    });
    report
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
        }
    }

    #[test]
    fn suggests_current_comic_series_only() {
        let roots = [
            Root { path: PathBuf::from("/c"), kind: LibraryKind::Comic },
            Root { path: PathBuf::from("/m"), kind: LibraryKind::Manga },
        ];
        let comics = [
            comic("/c/a1.cbz", "Batgirl", Some(2024), "1", (2025, 1)),
            comic("/c/a2.cbz", "Batgirl", Some(2024), "12", (2026, 11)),
            comic("/c/b.cbz", "Watchmen", Some(1986), "1", (1986, 9)),
            comic("/c/c.cbz", "Robin", None, "3", (2026, 8)),
            comic("/m/d.cbz", "Kingdom", None, "800", (2026, 11)),
        ];
        let robin = SeriesKey { series: "Robin".into(), volume: None };
        let found = suggestions(&comics, &roots, &HashSet::from([robin]), (2026, 6));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key.label(), "Batgirl (2024)");
        assert_eq!((found[0].comics, found[0].latest), (2, (2026, 11)));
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
        let owned = HashSet::from(["23".to_owned(), "21".to_owned()]);
        let s = status(&issues, &owned, "2026-11-20");
        let numbers = |list: &[&ListedIssue]| list.iter().map(|i| i.issue_number.clone()).collect::<Vec<_>>();
        assert_eq!(numbers(&s.new), ["24", "25"]);
        assert_eq!(numbers(&s.upcoming), ["26", "27"]);
        assert_eq!(numbers(&s.missing), ["22"]);
    }

    #[test]
    fn owning_the_newest_issue_leaves_nothing_new() {
        let issues = [issue(2, "2", Some("2026-10-01"), Some("2026-08-05")), issue(1, "001", Some("2026-09-01"), None)];
        let owned = HashSet::from(["1".to_owned(), "2".to_owned()]);
        assert!(status(&issues, &owned, "2026-11-20").is_empty());
    }

    #[test]
    fn reports_across_followed_series() {
        let key = |name: &str| SeriesKey { series: name.into(), volume: None };
        let follow = |name: &str, cv: Option<u64>, checked: Option<i64>| Follow {
            key: key(name),
            cv_volume: cv,
            cv_name: String::new(),
            checked,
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
        let owned = HashMap::from([(key("A"), HashSet::from(["1".to_owned()])), (key("C"), HashSet::from(["1".to_owned()]))]);
        let r = report(&follows, &issues, &owned, "2026-11-20");
        let names: Vec<&str> = r.series.iter().map(|s| s.key.series.as_str()).collect();
        assert_eq!(names, ["B", "A"], "the newest release first");
        assert_eq!(r.new_count(), 2);
        assert_eq!(r.upcoming.len(), 1);
        assert_eq!(r.upcoming[0].1.issue_number, "6");
        assert_eq!(r.up_to_date, 1);
        assert_eq!(r.unchecked, [key("D")]);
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
