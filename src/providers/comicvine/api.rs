//! Minimal blocking client for the ComicVine REST API.
//! See <https://comicvine.gamespot.com/api/documentation>.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::providers::http::{Http, Service, ServiceError};
use crate::util::natural_cmp;

const BASE_URL: &str = "https://comicvine.gamespot.com/api";
/// ComicVine throttles clients making more than about one request per second.
static SERVICE: Service =
    Service::new("ComicVine", Duration::from_millis(1100), &[420, 429], Duration::from_secs(60), Duration::from_secs(30));

const VOLUME_FIELDS: &str = "id,name,start_year,publisher,count_of_issues,image";
const ISSUE_LIST_FIELDS: &str = "id";
const LISTED_ISSUE_FIELDS: &str = "id,issue_number,name,cover_date,store_date,site_detail_url,image";
/// The most issues ComicVine lists at once.
const PAGE_SIZE: usize = 100;
const ISSUE_DETAIL_FIELDS: &str = "id,name,issue_number,cover_date,description,site_detail_url,image,volume,\
     person_credits,character_credits,team_credits,location_credits,story_arc_credits";

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Named {
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Image {
    #[serde(default)]
    pub small_url: String,
}

/// A series ("volume" in ComicVine terms).
#[derive(Clone, Debug, Deserialize)]
pub struct Volume {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    pub start_year: Option<String>,
    pub publisher: Option<Named>,
    #[serde(default)]
    pub count_of_issues: u32,
    pub image: Option<Image>,
}

impl Volume {
    pub fn start_year(&self) -> Option<i32> {
        self.start_year.as_deref()?.trim().parse().ok()
    }

    pub fn publisher_name(&self) -> &str {
        self.publisher.as_ref().map_or("", |p| p.name.as_str())
    }

    /// Whether the series' publisher is one of `ignored` (ignoring case).
    pub fn publisher_ignored(&self, ignored: &[String]) -> bool {
        let name = self.publisher_name();
        !name.is_empty() && ignored.iter().any(|i| i.to_lowercase() == name.to_lowercase())
    }
}

#[derive(Clone, Debug, Deserialize)]
struct IssueSummary {
    id: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Credit {
    #[serde(default)]
    pub name: String,
    /// Comma-separated, e.g. `"writer, cover"`. Only present on person credits.
    #[serde(default)]
    pub role: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Issue {
    pub id: u64,
    pub name: Option<String>,
    #[serde(default)]
    pub issue_number: String,
    /// `YYYY-MM-DD`.
    pub cover_date: Option<String>,
    /// HTML.
    pub description: Option<String>,
    #[serde(default)]
    pub site_detail_url: String,
    pub image: Option<Image>,
    #[serde(default)]
    pub person_credits: Vec<Credit>,
    #[serde(default)]
    pub character_credits: Vec<Credit>,
    #[serde(default)]
    pub team_credits: Vec<Credit>,
    #[serde(default)]
    pub location_credits: Vec<Credit>,
    #[serde(default)]
    pub story_arc_credits: Vec<Credit>,
}

/// The series an issue belongs to.
#[derive(Clone, Debug, Deserialize)]
pub struct VolumeRef {
    pub id: u64,
    #[serde(default)]
    pub name: String,
}

#[derive(Deserialize)]
struct IssueVolume {
    volume: VolumeRef,
}

/// An issue as listed for a series, for the pull list and for picking one
/// in a look-up.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ListedIssue {
    pub id: u64,
    #[serde(default)]
    pub issue_number: String,
    pub name: Option<String>,
    /// `YYYY-MM-DD`; usually a month or two after the issue is out.
    pub cover_date: Option<String>,
    /// `YYYY-MM-DD`: when the issue is (or was) in shops.
    pub store_date: Option<String>,
    #[serde(default)]
    pub site_detail_url: String,
    pub image: Option<Image>,
    /// `YYYY-MM-DD`: the final order cutoff for an announced issue, from
    /// Metron. ComicVine doesn't have it.
    #[serde(skip)]
    pub foc_date: Option<String>,
    /// E.g. "$4.99", from Metron likewise.
    #[serde(skip)]
    pub price: Option<String>,
}

impl ListedIssue {
    /// A small picture of the cover, if ComicVine has one.
    pub fn cover_url(&self) -> Option<&str> {
        self.image.as_ref().map(|i| i.small_url.as_str()).filter(|url| !url.is_empty())
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    status_code: u32,
    error: String,
    results: Option<T>,
}

pub struct Client {
    http: Http,
    base_url: String,
    api_key: String,
}

impl Client {
    pub fn new(api_key: String) -> Self {
        Self { http: Http::new(&SERVICE), base_url: BASE_URL.to_owned(), api_key }
    }

    /// Asks a server on this machine instead.
    #[cfg(test)]
    pub fn for_test(base_url: &str) -> Self {
        Self { http: Http::new(&crate::providers::http::test_server::SERVICE), base_url: base_url.to_owned(), api_key: "key".into() }
    }

    /// Searches series by name, best matches first (as ranked by ComicVine).
    ///
    /// Asks for the largest page ComicVine allows: long-running names have
    /// dozens of same-named series, ranked in no useful order by date, so a
    /// smaller page can miss the current run (`Batman` (2025) ranks 42nd).
    pub fn search_volumes(&self, query: &str) -> Result<Vec<Volume>> {
        self.get(
            "/search/",
            &[
                ("query", query),
                ("resources", "volume"),
                ("field_list", VOLUME_FIELDS),
                ("limit", "100"),
            ],
        )
    }

    /// Finds an issue by number within a volume and returns its full details.
    pub fn find_issue(&self, volume_id: u64, issue_number: &str) -> Result<Option<Issue>> {
        let filter = format!("volume:{volume_id},issue_number:{issue_number}");
        let found: Vec<IssueSummary> =
            self.get("/issues/", &[("filter", &filter), ("field_list", ISSUE_LIST_FIELDS)])?;
        match found.first() {
            Some(summary) => self.issue(summary.id).map(Some),
            None => Ok(None),
        }
    }

    pub fn issue(&self, id: u64) -> Result<Issue> {
        self.get(&format!("/issue/4000-{id}/"), &[("field_list", ISSUE_DETAIL_FIELDS)])
    }

    /// The series an issue belongs to.
    pub fn issue_volume(&self, issue_id: u64) -> Result<VolumeRef> {
        let found: IssueVolume = self.get(&format!("/issue/4000-{issue_id}/"), &[("field_list", "volume")])?;
        Ok(found.volume)
    }

    /// A series' newest issues, newest first: up to 100, which covers
    /// years of a monthly series.
    pub fn latest_issues(&self, volume_id: u64) -> Result<Vec<ListedIssue>> {
        let filter = format!("volume:{volume_id}");
        self.get(
            "/issues/",
            &[
                ("filter", &filter),
                ("field_list", LISTED_ISSUE_FIELDS),
                ("sort", "cover_date:desc"),
                ("limit", "100"),
            ],
        )
    }

    /// Every issue of a series, by number.
    pub fn all_issues(&self, volume_id: u64) -> Result<Vec<ListedIssue>> {
        let filter = format!("volume:{volume_id}");
        let mut issues: Vec<ListedIssue> = Vec::new();
        loop {
            let offset = issues.len().to_string();
            let page: Vec<ListedIssue> = self.get(
                "/issues/",
                &[
                    ("filter", &filter),
                    ("field_list", LISTED_ISSUE_FIELDS),
                    ("sort", "id:asc"),
                    ("limit", &PAGE_SIZE.to_string()),
                    ("offset", &offset),
                ],
            )?;
            let last = page.len() < PAGE_SIZE;
            issues.extend(page);
            if last {
                break;
            }
        }
        issues.sort_by(|a, b| natural_cmp(&a.issue_number, &b.issue_number));
        Ok(issues)
    }

    fn get<T: DeserializeOwned>(&self, path: &str, params: &[(&str, &str)]) -> Result<T> {
        let mut response = self.http.send(|agent| {
            let request = agent.get(format!("{}{path}", self.base_url)).query("api_key", &self.api_key).query("format", "json");
            params.iter().fold(request, |request, (key, value)| request.query(*key, *value)).call()
        })?;
        match response.status().as_u16() {
            200 => {}
            401 => return Err(invalid_key()),
            status => bail!("ComicVine returned HTTP {status}"),
        }
        let envelope: Envelope<T> = response
            .body_mut()
            .read_json()
            .context("unexpected response from ComicVine")?;

        match envelope.status_code {
            1 => envelope.results.context("ComicVine returned no results"),
            100 => Err(invalid_key()),
            107 => Err(ServiceError::RateLimited { service: "ComicVine" }.into()),
            _ => bail!("ComicVine error: {}", envelope.error),
        }
    }
}

fn invalid_key() -> anyhow::Error {
    ServiceError::Login("invalid ComicVine API key".to_owned()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "contacts comicvine.gamespot.com; run with --ignored"]
    fn invalid_key_is_reported() {
        let error = Client::new("not-a-real-key".into()).search_volumes("Saga").unwrap_err();
        assert!(format!("{error:#}").contains("invalid ComicVine API key"), "{error:#}");
    }
}
