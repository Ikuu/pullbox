//! A minimal blocking client for Metron (<https://metron.cloud>), a free,
//! community-run comics database. It's used for what ComicVine rarely has:
//! whether a series is still going, issues announced but not out yet (with
//! their order cutoff dates and prices), which issues a trade collects, and
//! ComicInfo fields such as the age rating, imprint and genre.
//!
//! Metron needs a (free) account, and allows 20 requests a minute.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

const BASE_URL: &str = "https://metron.cloud/api";
const USER_AGENT: &str = concat!("pullbox/", env!("CARGO_PKG_VERSION"));
/// Metron allows 20 requests a minute.
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(3100);
/// The longest wait Metron can ask for that's worth sitting out.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(90);
/// Pages of issues to read for one series; 100 issues each.
const MAX_PAGES: usize = 3;

/// Where to make a free account.
pub const SIGN_UP_URL: &str = "https://metron.cloud/accounts/signup/";

#[derive(Debug, Deserialize)]
struct Page<T> {
    results: Vec<T>,
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeriesId {
    id: u64,
}

#[derive(Debug, Default, Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

/// What Metron says about a series.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Series {
    pub id: u64,
    /// "Ongoing", "Completed", "Cancelled" or "Hiatus".
    #[serde(default)]
    pub status: String,
    pub year_end: Option<i32>,
    #[serde(default, deserialize_with = "name_of")]
    pub series_type: String,
    /// How many issues it has on Metron.
    pub issue_count: Option<u32>,
}

impl Series {
    /// Finished: "Completed" or "Cancelled".
    pub fn ended(&self) -> bool {
        status_ended(&self.status)
    }
}

/// Whether a Metron series status means no more issues are coming.
pub fn status_ended(status: &str) -> bool {
    matches!(status, "Completed" | "Cancelled")
}

/// A `{"id": …, "name": …}` object as its name; empty for null.
fn name_of<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<Named>::deserialize(deserializer)?.unwrap_or_default().name)
}

fn names_of<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<Named>>::deserialize(deserializer)?.unwrap_or_default().into_iter().map(|n| n.name).collect())
}

/// An issue as Metron lists it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Issue {
    pub id: u64,
    #[serde(default)]
    pub number: String,
    /// `YYYY-MM-DD`.
    pub cover_date: Option<String>,
    /// `YYYY-MM-DD`: when it's (or was) in shops.
    pub store_date: Option<String>,
    /// The cover's address.
    pub image: Option<String>,
    /// When Metron's record last changed, to tell whether its details need
    /// fetching again. Stored only once they've been fetched.
    #[serde(default)]
    pub modified: String,
    /// `YYYY-MM-DD`: the final order cutoff, the last day shops can change
    /// their orders. Not in Metron's lists: filled in from [`IssueDetail`].
    #[serde(skip)]
    pub foc_date: Option<String>,
    /// E.g. "$4.99". Likewise filled in from [`IssueDetail`].
    #[serde(skip)]
    pub price: Option<String>,
}

/// An issue in a search result: which series it's in.
#[derive(Debug, Deserialize)]
pub struct FoundIssue {
    pub id: u64,
    pub series: SeriesRef,
}

#[derive(Debug, Deserialize)]
pub struct SeriesRef {
    pub id: u64,
}

/// Everything Metron has on an issue.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct IssueDetail {
    pub id: u64,
    pub series: IssueSeries,
    #[serde(default)]
    pub number: String,
    #[serde(default, deserialize_with = "name_of")]
    pub imprint: String,
    /// "Everyone", "Teen", "Teen Plus", "Mature", "Explicit" or "Unknown".
    #[serde(default, deserialize_with = "name_of")]
    pub rating: String,
    pub foc_date: Option<String>,
    pub price: Option<String>,
    #[serde(default)]
    pub price_currency: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub upc: String,
    /// The issues a collected edition reprints.
    #[serde(default)]
    pub reprints: Vec<Reprint>,
    #[serde(default)]
    pub modified: String,
}

impl IssueDetail {
    /// Its price with the currency's sign: "$4.99", "£3.99", "12.00 CAD".
    pub fn price_label(&self) -> Option<String> {
        let price = self.price.as_deref().map(str::trim).filter(|p| !p.is_empty())?;
        Some(match self.price_currency.as_str() {
            "" | "USD" => format!("${price}"),
            "GBP" => format!("£{price}"),
            "EUR" => format!("€{price}"),
            "JPY" => format!("¥{price}"),
            other => format!("{price} {other}"),
        })
    }

    /// The barcode: its ISBN for a book, else its UPC.
    pub fn gtin(&self) -> &str {
        if self.isbn.trim().is_empty() { self.upc.trim() } else { self.isbn.trim() }
    }

    /// Whole issue numbers of `series` (normalised with `normalize`) it
    /// reprints, such as 1–6 for "Saga (2012) #1" … "#6".
    pub fn reprinted_numbers(&self, series: &str, normalize: impl Fn(&str) -> String) -> Vec<u32> {
        let own = normalize(series);
        self.reprints
            .iter()
            .filter_map(|r| reprinted_issue(&r.issue))
            .filter(|(name, _)| normalize(name) == own)
            .filter_map(|(_, number)| whole_number(number))
            .collect()
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct IssueSeries {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "name_of")]
    pub series_type: String,
    #[serde(default, deserialize_with = "names_of")]
    pub genres: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Reprint {
    #[serde(default)]
    pub issue: String,
}

/// A reprint's series and number: ("Saga (2012)", "1") for "Saga (2012) #1".
pub fn reprinted_issue(text: &str) -> Option<(&str, &str)> {
    let (series, number) = text.rsplit_once(" #")?;
    Some((series.trim(), number.trim()))
}

/// "7" or "007", but not "1.MU" or "½".
fn whole_number(number: &str) -> Option<u32> {
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then(|| number.parse().ok()).flatten()
}

/// A Metron rating as a ComicInfo `AgeRating`; `None` for "Unknown".
pub fn age_rating(rating: &str) -> Option<&'static str> {
    match rating {
        "Everyone" => Some("Everyone"),
        "Teen" => Some("Teen"),
        "Teen Plus" => Some("Teen"),
        "Mature" => Some("Mature 17+"),
        "Explicit" | "Adult" => Some("Adults Only 18+"),
        _ => None,
    }
}

/// A Metron series type as a ComicInfo `Format`. `None` for a plain
/// ongoing series ("Single Issue"), which isn't a format worth noting.
pub fn format_of(series_type: &str) -> Option<&str> {
    match series_type {
        "" | "Single Issue" => None,
        "Trade Paperback" => Some("TPB"),
        "Hardcover" => Some("Hard Cover"),
        other => Some(other),
    }
}

/// `(ComicInfo element, value)` for the fields Metron fills in that
/// ComicVine doesn't: age rating, imprint, genre, format, barcode and, for a
/// finished `series`, how many issues it has. Those Metron has no value for
/// are left out.
pub fn comicinfo_values(issue: &IssueDetail, series: Option<&Series>) -> Vec<(&'static str, String)> {
    let values = [
        ("AgeRating", age_rating(&issue.rating).unwrap_or_default().to_owned()),
        ("Imprint", issue.imprint.trim().to_owned()),
        ("Genre", issue.series.genres.join(", ")),
        ("Format", format_of(&issue.series.series_type).unwrap_or_default().to_owned()),
        ("GTIN", issue.gtin().to_owned()),
        ("Count", series.filter(|s| s.ended()).and_then(|s| s.issue_count).map(|c| c.to_string()).unwrap_or_default()),
    ];
    values.into_iter().filter(|(_, value)| !value.is_empty()).collect()
}

/// The Metron issue ID in a comic's Notes, if Metron-Tagger tagged it
/// ("… using info from Metron … [Issue ID 12345]").
pub fn issue_id_in_notes(notes: &str) -> Option<u64> {
    if !notes.contains("Metron") {
        return None;
    }
    let at = notes.find("[Issue ID ")? + "[Issue ID ".len();
    let digits: String = notes[at..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

pub struct Client {
    agent: ureq::Agent,
    authorization: String,
    last_request: Option<Instant>,
}

impl Client {
    pub fn new(username: &str, password: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            authorization: format!("Basic {}", base64(format!("{username}:{password}").as_bytes())),
            last_request: None,
        }
    }

    /// The Metron series matched to a ComicVine series, if Metron has it.
    pub fn series_for_comicvine(&mut self, comicvine_id: u64) -> Result<Option<u64>> {
        let page: Page<SeriesId> = self.get(&format!("{BASE_URL}/series/?cv_id={comicvine_id}"))?;
        Ok(page.results.first().map(|s| s.id))
    }

    pub fn series(&mut self, id: u64) -> Result<Series> {
        self.get(&format!("{BASE_URL}/series/{id}/"))
    }

    /// The Metron series with this name that began in `year`, if exactly
    /// one does. Collected editions ("Saga TPB") have names of their own,
    /// so they don't get in the way.
    pub fn find_series(&mut self, name: &str, year: i32, normalize: impl Fn(&str) -> String) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct Found {
            id: u64,
            #[serde(default)]
            series: String,
        }
        let url = format!("{BASE_URL}/series/?name={}&year_began={year}", query_value(name));
        let page: Page<Found> = self.get(&url)?;
        let wanted = normalize(name);
        let matches: Vec<u64> = page.results.iter().filter(|s| normalize(&s.series) == wanted).map(|s| s.id).collect();
        Ok(match matches.as_slice() {
            [id] => Some(*id),
            _ => None,
        })
    }

    /// The Metron issue matched to a ComicVine issue, if Metron has it.
    pub fn issue_for_comicvine(&mut self, comicvine_id: u64) -> Result<Option<FoundIssue>> {
        let page: Page<FoundIssue> = self.get(&format!("{BASE_URL}/issue/?cv_id={comicvine_id}"))?;
        Ok(page.results.into_iter().next())
    }

    pub fn issue(&mut self, id: u64) -> Result<IssueDetail> {
        self.get(&format!("{BASE_URL}/issue/{id}/"))
    }

    /// A series' issues with a cover date of `since` (`YYYY-MM-DD`) or later,
    /// including any announced but not out yet.
    pub fn issues_since(&mut self, series_id: u64, since: &str) -> Result<Vec<Issue>> {
        let mut url = Some(format!("{BASE_URL}/issue/?series_id={series_id}&cover_date_range_after={since}"));
        let mut issues = Vec::new();
        for _ in 0..MAX_PAGES {
            let Some(next) = url.take() else { break };
            let page: Page<Issue> = self.get(&next)?;
            issues.extend(page.results);
            url = page.next;
        }
        Ok(issues)
    }

    fn get<T: DeserializeOwned>(&mut self, url: &str) -> Result<T> {
        for attempt in 0..2 {
            self.throttle();
            let mut response = self
                .agent
                .get(url)
                .header("Authorization", &self.authorization)
                .call()
                .context("could not reach Metron")?;
            match response.status().as_u16() {
                200 => return response.body_mut().read_json().context("unexpected response from Metron"),
                401 | 403 => bail!("Metron didn't accept the username and password"),
                429 => {
                    let wait = response
                        .headers()
                        .get("Retry-After")
                        .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    match wait {
                        Some(wait) if attempt == 0 && wait <= MAX_RETRY_WAIT => thread::sleep(wait),
                        _ => bail!("Metron's rate limit was reached; try again later"),
                    }
                }
                404 => bail!("Metron has no such record"),
                status => bail!("Metron returned HTTP {status}"),
            }
        }
        bail!("Metron's rate limit was reached; try again later")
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

/// Percent-encodes text for a URL's query string.
fn query_value(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(b)),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Standard base64, for the Authorization header.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"user:p\xc3\xa4ss"), "dXNlcjpww6Rzcw==");
    }

    #[test]
    fn reads_series_and_issues() {
        // Shaped like Metron's series detail and issue list responses.
        let series: Series = serde_json::from_str(
            r#"{"id": 9, "name": "Absolute Batman", "status": "Completed", "year_end": 2027,
                "series_type": {"id": 2, "name": "Limited Series"}, "cv_id": 160294}"#,
        )
        .unwrap();
        assert_eq!((series.status.as_str(), series.year_end, series.series_type.as_str()), ("Completed", Some(2027), "Limited Series"));

        let page: Page<Issue> = serde_json::from_str(
            r#"{"count": 1, "next": null, "previous": null, "results": [
                {"id": 5, "series": {"id": 9, "name": "Absolute Batman", "volume": 1, "year_began": 2024},
                 "number": "26", "issue": "Absolute Batman (2024) #26", "cover_date": "2027-02-01",
                 "store_date": "2026-12-24", "image": "https://static.metron.cloud/media/issue/26.jpg",
                 "cover_hash": "x", "modified": "2026-11-01T00:00:00Z"}]}"#,
        )
        .unwrap();
        assert_eq!(page.results[0].number, "26");
        assert_eq!(page.results[0].store_date.as_deref(), Some("2026-12-24"));

        let bare: Series = serde_json::from_str(r#"{"id": 1, "series_type": null}"#).unwrap();
        assert_eq!(bare, Series { id: 1, ..Series::default() });
    }

    /// Cut down from Metron's record of Saga TPB (2012) #1.
    const SAGA_TPB: &str = r#"{"id": 52773, "publisher": {"id": 4, "name": "Image Comics"}, "imprint": null,
        "series": {"id": 3892, "name": "Saga", "sort_name": "Saga", "volume": 1, "year_began": 2012,
                   "series_type": {"id": 10, "name": "Trade Paperback"},
                   "genres": [{"id": 3, "name": "Fantasy"}, {"id": 9, "name": "Science Fiction"}], "language": "en"},
        "number": "1", "title": "Volume One", "cover_date": "2012-10-01", "store_date": "2012-10-10",
        "foc_date": null, "price": "9.99", "price_currency": "USD", "rating": {"id": 5, "name": "Mature"},
        "isbn": "9781607066019", "upc": "", "page": 160,
        "reprints": [{"id": 7997, "issue": "Saga (2012) #1"}, {"id": 7998, "issue": "Saga (2012) #2"},
                     {"id": 9000, "issue": "Saga (2012) #3"}, {"id": 9001, "issue": "Saga: The Prologue (2011) #1"},
                     {"id": 9002, "issue": "Saga (2012) #1.MU"}],
        "cv_id": 360829, "modified": "2026-10-16T16:48:10.708196-04:00"}"#;

    #[test]
    fn reads_an_issues_details() {
        let issue: IssueDetail = serde_json::from_str(SAGA_TPB).unwrap();
        assert_eq!((issue.id, issue.series.id), (52773, 3892));
        assert_eq!(issue.price_label().as_deref(), Some("$9.99"));
        assert_eq!(issue.gtin(), "9781607066019");
        let normalize = |s: &str| crate::library::series_check::normalize_series(s);
        assert_eq!(issue.reprinted_numbers("Saga", normalize), [1, 2, 3], "only Saga's whole numbers");

        let values = comicinfo_values(&issue, None);
        let get = |name| values.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str());
        assert_eq!(get("AgeRating"), Some("Mature 17+"));
        assert_eq!(get("Genre"), Some("Fantasy, Science Fiction"));
        assert_eq!(get("Format"), Some("TPB"));
        assert_eq!(get("GTIN"), Some("9781607066019"));
        assert_eq!(get("Imprint"), None, "empty values are left out");
        assert_eq!(get("Count"), None, "without the series");

        let ongoing = Series { id: 3892, status: "Ongoing".into(), issue_count: Some(12), ..Series::default() };
        assert_eq!(comicinfo_values(&issue, Some(&ongoing)).iter().find(|(n, _)| *n == "Count"), None);
        let ended = Series { status: "Completed".into(), ..ongoing };
        assert!(comicinfo_values(&issue, Some(&ended)).contains(&("Count", "12".to_owned())));
    }

    #[test]
    fn small_conversions() {
        let priced = |price: &str, currency: &str| {
            IssueDetail { price: Some(price.into()), price_currency: currency.into(), ..IssueDetail::default() }.price_label()
        };
        assert_eq!(priced("3.99", "GBP").as_deref(), Some("£3.99"));
        assert_eq!(priced("5.99", "CAD").as_deref(), Some("5.99 CAD"));
        assert_eq!(priced(" ", "USD"), None);

        assert_eq!(age_rating("Teen Plus"), Some("Teen"));
        assert_eq!(age_rating("Unknown"), None);
        assert_eq!(format_of("Single Issue"), None);
        assert_eq!(format_of("Limited Series"), Some("Limited Series"));

        let notes = "Tagged with MetronTagger-3.2 using info from Metron on 2025-01-02. [Issue ID 123456]";
        assert_eq!(issue_id_in_notes(notes), Some(123456));
        let comictagger = "Tagged with ComicTagger using info from Comic Vine on 2025-01-02. [Issue ID 999]";
        assert_eq!(issue_id_in_notes(comictagger), None, "a ComicVine ID");

        assert_eq!(query_value("Batman & Robin: Year 1"), "Batman%20%26%20Robin%3A%20Year%201");
    }
}
