//! A minimal blocking client for Metron (<https://metron.cloud>), a free,
//! community-run comics database. The pull list uses it for what ComicVine
//! rarely has: whether a series is still going, and issues announced but
//! not out yet.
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
    #[serde(default, deserialize_with = "series_type_name")]
    pub series_type: String,
}

fn series_type_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<Named>::deserialize(deserializer)?.unwrap_or_default().name)
}

/// An issue as Metron lists it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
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
}
