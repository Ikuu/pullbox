//! Minimal blocking client for the MangaUpdates API
//! (<https://api.mangaupdates.com>): which series a manga is, and its recent
//! chapter releases. It's free and needs no account; its terms ask for
//! requests to be spaced out and for MangaUpdates to be credited.
//!
//! Its releases are those of scanlation groups and official English
//! publishers, so a series no group is translating any more can be well
//! behind the chapters out in Japan.

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::comicvine::normalize_name;

const BASE_URL: &str = "https://api.mangaupdates.com/v1";
const USER_AGENT: &str = concat!("pullbox/", env!("CARGO_PKG_VERSION"));
/// MangaUpdates doesn't publish a rate limit, only asks for spacing.
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(1000);
/// Longest `Retry-After` worth waiting for.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);
/// A range of chapters released together ("87-88") longer than this is
/// counted as its last chapter alone: it's a batch of old ones.
const MAX_RANGE: u32 = 30;

/// A series on MangaUpdates.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub cover: Option<String>,
    /// The year it started, as MangaUpdates has it; maybe empty.
    pub year: String,
    /// "Manga", "Manhwa", "Novel", …
    pub kind: String,
}

/// A chapter released by a group.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// As MangaUpdates has it: "1200", "112.5", "830-831" or "Omake 46".
    pub chapter: String,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    pub groups: Vec<String>,
}

impl Release {
    /// The chapter numbers released, or none if it isn't numbered (an
    /// extra). A short range is each chapter in it.
    pub fn numbers(&self) -> Vec<String> {
        let chapter = self.chapter.trim();
        let is_number = |s: &str| !s.is_empty() && s.parse::<f64>().is_ok_and(|n| n >= 0.0);
        if is_number(chapter) {
            return vec![chapter.to_owned()];
        }
        let Some((first, last)) = chapter.split_once('-').map(|(a, b)| (a.trim(), b.trim())) else { return Vec::new() };
        match (first.parse::<u32>(), last.parse::<u32>()) {
            (Ok(first), Ok(last)) if first <= last && last - first <= MAX_RANGE => (first..=last).map(|n| n.to_string()).collect(),
            _ if is_number(last) => vec![last.to_owned()],
            _ => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchResult>,
}

#[derive(Deserialize)]
struct SearchResult {
    record: SeriesRecord,
    /// The title the search matched: maybe an English or other name.
    #[serde(default)]
    hit_title: String,
}

#[derive(Deserialize)]
struct SeriesRecord {
    series_id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    image: Option<ImageModel>,
    /// "Manga", "Manhwa", "Novel", …
    #[serde(default, rename = "type")]
    kind: String,
    /// Sometimes null.
    #[serde(default)]
    year: Option<String>,
}

#[derive(Deserialize)]
struct ImageModel {
    url: Option<ImageUrls>,
}

#[derive(Deserialize)]
struct ImageUrls {
    original: Option<String>,
}

#[derive(Deserialize)]
struct ReleasesResponse {
    #[serde(default)]
    results: Vec<ReleaseResult>,
}

#[derive(Deserialize)]
struct ReleaseResult {
    record: ReleaseRecord,
}

#[derive(Deserialize)]
struct ReleaseRecord {
    #[serde(default)]
    chapter: String,
    release_date: Option<String>,
    #[serde(default)]
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(default)]
    name: String,
}

pub struct Client {
    agent: ureq::Agent,
    last_request: Option<Instant>,
}

impl Client {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        Self { agent: ureq::Agent::new_with_config(config), last_request: None }
    }

    /// The series with one of these names, trying each in turn, if
    /// MangaUpdates has one: one with the name itself, or failing that, one
    /// whose title has every word of a name (see [`close_match`]).
    pub fn find_series(&mut self, names: &[String]) -> Result<Option<Series>> {
        let mut results = Vec::new();
        for name in names {
            let found: SearchResponse = self.post("/series/search", serde_json::json!({ "search": name, "perpage": 25 }))?;
            if let Some(series) = best_match(&found.results, name) {
                return Ok(Some(series));
            }
            results.extend(found.results);
        }
        Ok(close_match(&results, names))
    }

    /// The series MangaUpdates finds for `name`, most relevant first, for
    /// choosing one by hand.
    pub fn search(&mut self, name: &str) -> Result<Vec<Series>> {
        let found: SearchResponse = self.post("/series/search", serde_json::json!({ "search": name, "perpage": 25 }))?;
        Ok(found.results.iter().map(series).collect())
    }

    /// A series' newest releases, newest first.
    pub fn releases(&mut self, series_id: u64) -> Result<Vec<Release>> {
        let body = serde_json::json!({
            "search": series_id.to_string(),
            "search_type": "series",
            "orderby": "date",
            "asc": "desc",
            "perpage": 50,
        });
        let found: ReleasesResponse = self.post("/releases/search", body)?;
        Ok(found
            .results
            .into_iter()
            .map(|r| Release {
                chapter: r.record.chapter,
                date: r.record.release_date.filter(|d| !d.is_empty()),
                groups: r.record.groups.into_iter().map(|g| g.name).filter(|n| !n.is_empty()).collect(),
            })
            .collect())
    }

    fn post<T: DeserializeOwned>(&mut self, path: &str, body: serde_json::Value) -> Result<T> {
        for attempt in 0..2 {
            self.throttle();
            let mut response = self
                .agent
                .post(format!("{BASE_URL}{path}"))
                .header("Accept", "application/json")
                .send_json(&body)
                .context("could not reach MangaUpdates")?;
            match response.status().as_u16() {
                200 => return response.body_mut().read_json().context("unexpected response from MangaUpdates"),
                429 | 503 => {
                    let wait = response
                        .headers()
                        .get("Retry-After")
                        .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    match wait {
                        Some(wait) if attempt == 0 && wait <= MAX_RETRY_WAIT => thread::sleep(wait),
                        _ => bail!("MangaUpdates is busy (rate limit); try again later"),
                    }
                }
                status => bail!("MangaUpdates returned HTTP {status}"),
            }
        }
        bail!("MangaUpdates is busy (rate limit); try again later")
    }

    /// Sleeps so requests are at least `MIN_REQUEST_INTERVAL` apart.
    fn throttle(&mut self) {
        if let Some(last) = self.last_request
            && last.elapsed() < MIN_REQUEST_INTERVAL
        {
            thread::sleep(MIN_REQUEST_INTERVAL - last.elapsed());
        }
        self.last_request = Some(Instant::now());
    }
}

/// The result whose title, or the name it matched, is `name`: a manga (or
/// manhwa or manhua) over a novel of the same name. MangaUpdates ranks
/// results by relevance, so the first of equals wins.
fn best_match(results: &[SearchResult], name: &str) -> Option<Series> {
    let wanted = normalize_name(name);
    let matches = |r: &&SearchResult| normalize_name(&r.hit_title) == wanted || normalize_name(&r.record.title) == wanted;
    let is_comic = |r: &&SearchResult| matches!(r.record.kind.as_str(), "Manga" | "Manhwa" | "Manhua" | "OEL");
    let found = results.iter().filter(matches).find(is_comic).or_else(|| results.iter().find(matches))?;
    Some(series(found))
}

/// The first manga whose title has every word of one of `names`, at least
/// three of them: AniList's "JoJo no Kimyou na Bouken: The JOJOLands" is
/// MangaUpdates' "JoJo no Kimyou na Bouken Part 9: The JOJOLands". A
/// shorter name ("Kingdom") must match exactly, or it'd match any title
/// with that word in it.
fn close_match(results: &[SearchResult], names: &[String]) -> Option<Series> {
    let words = |text: &str| normalize_name(text).split(' ').map(str::to_owned).collect::<HashSet<String>>();
    let names: Vec<HashSet<String>> = names.iter().map(|n| words(n)).filter(|w| w.len() >= 3).collect();
    let is_comic = |r: &&SearchResult| matches!(r.record.kind.as_str(), "Manga" | "Manhwa" | "Manhua" | "OEL");
    let found = results.iter().filter(is_comic).find(|r| {
        let title = words(&r.record.title);
        names.iter().any(|name| name.is_subset(&title))
    })?;
    Some(series(found))
}

fn series(found: &SearchResult) -> Series {
    let record = &found.record;
    Series {
        id: record.series_id,
        title: record.title.clone(),
        url: record.url.clone(),
        cover: record.image.as_ref().and_then(|i| i.url.as_ref()?.original.clone()).filter(|u| !u.is_empty()),
        year: record.year.clone().unwrap_or_default(),
        kind: record.kind.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(chapter: &str) -> Release {
        Release { chapter: chapter.into(), date: None, groups: Vec::new() }
    }

    #[test]
    fn reads_chapter_numbers() {
        assert_eq!(release("1200").numbers(), ["1200"]);
        assert_eq!(release("112.5").numbers(), ["112.5"]);
        assert_eq!(release("830-831").numbers(), ["830", "831"]);
        assert_eq!(release("43-48").numbers().len(), 6);
        assert_eq!(release("1-200").numbers(), ["200"], "a batch of old chapters");
        assert!(release("Omake 46").numbers().is_empty());
        assert!(release("").numbers().is_empty());
    }

    #[test]
    fn matches_series_by_title_or_the_name_found() {
        let json = r#"{"total_hits": 3, "results": [
            {"hit_title": "Kingdom (Novel)", "record": {"series_id": 9, "title": "Kingdom", "url": "", "type": "Novel"}},
            {"hit_title": "Kingdom", "record": {"series_id": 4324727424, "title": "Kingdom",
                "url": "https://www.mangaupdates.com/series/1zitx1c/kingdom",
                "image": {"url": {"original": "https://cdn.mangaupdates.com/image/i535934.jpg", "thumb": ""}},
                "type": "Manga", "year": "2006"}},
            {"hit_title": "Gold Kingdom and Water Kingdom", "record": {"series_id": 5, "title": "Kin no Kuni Mizu no Kuni", "type": "Manga"}}
        ]}"#;
        let found: SearchResponse = serde_json::from_str(json).unwrap();
        let series = best_match(&found.results, "Kingdom").unwrap();
        assert_eq!(series.id, 4324727424, "the manga, not the novel");
        assert_eq!(series.cover.as_deref(), Some("https://cdn.mangaupdates.com/image/i535934.jpg"));
        assert_eq!((series.year.as_str(), series.kind.as_str()), ("2006", "Manga"));
        // An English name finds the series under its Japanese title.
        assert_eq!(best_match(&found.results, "Gold Kingdom & Water Kingdom").map(|s| s.id), Some(5));
        assert_eq!(best_match(&found.results, "Kingdom Hearts"), None);
    }

    #[test]
    fn matches_a_title_with_every_word_of_a_longer_name() {
        let json = r#"{"results": [
            {"hit_title": "Jojo's Bizarre Adventure dj - STC!!!", "record": {"series_id": 1, "title": "Jojo's Bizarre Adventure dj - STC!!!", "type": "Doujinshi"}},
            {"hit_title": "The JOJOLands", "record": {"series_id": 39475021878, "title": "JoJo no Kimyou na Bouken Part 9: The JOJOLands", "type": "Manga"}},
            {"hit_title": "Kingdom Hearts", "record": {"series_id": 3, "title": "Kingdom Hearts", "type": "Manga"}}
        ]}"#;
        let found: SearchResponse = serde_json::from_str(json).unwrap();
        let names = ["JoJo's Bizarre Adventure - Part 9 - The JOJOLands".to_owned(), "JoJo no Kimyou na Bouken: The JOJOLands".to_owned()];
        assert_eq!(best_match(&found.results, &names[0]), None);
        assert_eq!(close_match(&found.results, &names).map(|s| s.id), Some(39475021878));
        // One word isn't enough to go on.
        assert_eq!(close_match(&found.results, &["Kingdom".to_owned()]), None);
    }

    #[test]
    fn reads_releases() {
        let json = r#"{"results": [{"record": {"id": 1, "title": "One Piece", "volume": null, "chapter": "1200",
            "groups": [{"name": "Viz", "group_id": 1, "url": ""}, {"name": "MANGA Plus"}],
            "release_date": "2026-11-29", "time_added": {"timestamp": 1}}}]}"#;
        let found: ReleasesResponse = serde_json::from_str(json).unwrap();
        let record = &found.results[0].record;
        assert_eq!((record.chapter.as_str(), record.release_date.as_deref()), ("1200", Some("2026-11-29")));
        assert_eq!(record.groups.len(), 2);
    }
}
