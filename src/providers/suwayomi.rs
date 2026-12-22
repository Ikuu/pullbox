//! Minimal blocking client for a Suwayomi server's GraphQL API
//! (<https://github.com/Suwayomi/Suwayomi-Server>): the manga in its library
//! and their chapters on its sources, for the pull list.

use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::http::{Http, Service, ServiceError};

/// The user's own server, so there's no limit to keep to. It can be slow
/// when it has to ask a source for chapters.
static SERVICE: Service =
    Service::new("the Suwayomi server", Duration::ZERO, &[], Duration::ZERO, Duration::from_secs(60));
/// Chapters fetched per manga, highest numbered first: plenty to cover
/// what's new since the library's newest.
const CHAPTERS: usize = 60;

const LOGIN: &str = "mutation ($username: String!, $password: String!) {
  login(input: {username: $username, password: $password}) { accessToken }
}";
const LIBRARY: &str = "{
  mangas(condition: {inLibrary: true}) { nodes { id title status chaptersLastFetchedAt source { displayName } } }
}";
const CHAPTERS_QUERY: &str = "query ($id: Int!, $first: Int!) {
  chapters(condition: {mangaId: $id}, order: [{by: CHAPTER_NUMBER, byType: DESC}], first: $first) {
    nodes { chapterNumber name uploadDate }
  }
}";
const FETCH_CHAPTERS: &str = "mutation ($id: Int!) { fetchChapters(input: {mangaId: $id}) { clientMutationId } }";

/// Where the server is and how to log in to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    /// E.g. `https://manga.example.com` or `http://192.168.0.10:4567`.
    pub url: String,
    pub username: String,
    pub password: String,
}

/// A manga in the server's library.
#[derive(Clone, Debug, PartialEq)]
pub struct Manga {
    pub id: u64,
    pub title: String,
    /// `ONGOING`, `COMPLETED`, `ON_HIATUS`, …, as the source has it.
    pub status: String,
    /// When its chapters were last fetched from its source, in seconds
    /// since the Unix epoch.
    pub chapters_fetched: Option<i64>,
    /// The source's name, e.g. "Weeb Central (EN)".
    pub source: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub number: f64,
    pub name: String,
    /// When the source says it came out, `YYYY-MM-DD`.
    pub uploaded: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginData {
    login: LoginPayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginPayload {
    access_token: String,
}

#[derive(Deserialize)]
struct LibraryData {
    mangas: Nodes<MangaNode>,
}

#[derive(Deserialize)]
struct ChaptersData {
    chapters: Nodes<ChapterNode>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MangaNode {
    id: u64,
    title: String,
    status: String,
    /// Seconds since the epoch, as a string.
    chapters_last_fetched_at: Option<String>,
    source: Option<SourceNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceNode {
    display_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChapterNode {
    chapter_number: f64,
    name: String,
    /// Milliseconds since the epoch, as a string; "0" if unknown.
    upload_date: String,
}

#[derive(Deserialize)]
struct Response<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
}

pub struct Client {
    http: Http,
    login: Login,
    /// Once logged in.
    token: Option<String>,
}

impl Client {
    pub fn new(login: Login) -> Self {
        let login = Login { url: login.url.trim().trim_end_matches('/').to_owned(), ..login };
        Self { http: Http::new(&SERVICE), login, token: None }
    }

    /// The manga in the library.
    pub fn library(&mut self) -> Result<Vec<Manga>> {
        let data: LibraryData = self.query(LIBRARY, serde_json::json!({}))?;
        Ok(data
            .mangas
            .nodes
            .into_iter()
            .map(|m| Manga {
                id: m.id,
                title: m.title,
                status: m.status,
                chapters_fetched: m.chapters_last_fetched_at.and_then(|s| s.parse().ok()).filter(|&t| t > 0),
                source: m.source.map(|s| s.display_name).unwrap_or_default(),
            })
            .collect())
    }

    /// Has the server fetch a manga's chapters from its source again.
    pub fn refresh_chapters(&mut self, manga: u64) -> Result<()> {
        let _: serde_json::Value = self.query(FETCH_CHAPTERS, serde_json::json!({ "id": manga }))?;
        Ok(())
    }

    /// A manga's highest numbered chapters, highest first. Chapters without
    /// a number are left out.
    pub fn chapters(&mut self, manga: u64) -> Result<Vec<Chapter>> {
        let data: ChaptersData = self.query(CHAPTERS_QUERY, serde_json::json!({ "id": manga, "first": CHAPTERS }))?;
        Ok(data
            .chapters
            .nodes
            .into_iter()
            .filter(|c| c.chapter_number >= 0.0)
            .map(|c| Chapter { number: c.chapter_number, name: c.name, uploaded: day_of_millis(&c.upload_date) })
            .collect())
    }

    /// The manga's page in the server's web interface.
    pub fn manga_url(&self, manga: u64) -> String {
        format!("{}/manga/{manga}", self.login.url)
    }

    fn query<T: DeserializeOwned>(&mut self, query: &str, variables: serde_json::Value) -> Result<T> {
        if self.token.is_none() && !self.login.username.is_empty() {
            let variables = serde_json::json!({ "username": self.login.username, "password": self.login.password });
            // A wrong password comes back as a GraphQL error.
            let data: LoginData = self.send(LOGIN, variables)?.map_err(|message| {
                ServiceError::Login(format!("Suwayomi didn't accept the username and password: {message}"))
            })?;
            self.token = Some(data.login.access_token);
        }
        self.send(query, variables)?.map_err(|message| anyhow::anyhow!("Suwayomi error: {message}"))
    }

    /// The inner error is one the server gave for this query.
    fn send<T: DeserializeOwned>(&self, query: &str, variables: serde_json::Value) -> Result<Result<T, String>> {
        if self.login.url.is_empty() {
            return Err(ServiceError::Unavailable("no Suwayomi server address in Settings".to_owned()).into());
        }
        let body = serde_json::json!({ "query": query, "variables": variables });
        let mut response = self.http.send(|agent| {
            let mut request = agent.post(format!("{}/api/graphql", self.login.url)).header("Accept", "application/json");
            if let Some(token) = &self.token {
                request = request.header("Authorization", &format!("Bearer {token}"));
            }
            request.send_json(&body)
        })?;
        let status = response.status().as_u16();
        let parsed: Option<Response<T>> = response.body_mut().read_json().ok();
        // Its messages carry a Java stack trace after the first line.
        let message = parsed.as_ref().and_then(|r| r.errors.first()).map(|e| e.message.lines().next().unwrap_or_default().to_owned());
        let login = || ServiceError::Login("Suwayomi needs a username and password (Settings), or didn't accept them".to_owned());
        Err(match (status, parsed, message) {
            (200, Some(Response { data: Some(data), .. }), None) => return Ok(Ok(data)),
            (_, _, Some(message)) if message.contains("Unauthorized") => login(),
            (_, _, Some(message)) => return Ok(Err(message)),
            (401 | 403, ..) => login(),
            (200, ..) => ServiceError::Unavailable("unexpected response from Suwayomi; is the address right?".to_owned()),
            (status, ..) => ServiceError::Unavailable(format!("Suwayomi returned HTTP {status}")),
        }
        .into())
    }
}

/// `YYYY-MM-DD` of a time in milliseconds since the epoch, as text.
fn day_of_millis(millis: &str) -> Option<String> {
    let millis: i64 = millis.trim().parse().ok().filter(|&m| m > 0)?;
    let time = chrono::DateTime::from_timestamp_millis(millis)?;
    Some(time.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_library_and_chapters() {
        let json = r#"{"data": {"mangas": {"nodes": [{"id": 12, "title": "Kingdom", "status": "ONGOING",
            "chaptersLastFetchedAt": "1796466000", "source": {"displayName": "Weeb Central (EN)"}}]}}}"#;
        let library: Response<LibraryData> = serde_json::from_str(json).unwrap();
        let manga = &library.data.unwrap().mangas.nodes[0];
        assert_eq!((manga.id, manga.title.as_str()), (12, "Kingdom"));

        let json = r#"{"data": {"chapters": {"nodes": [
            {"chapterNumber": 876.0, "name": "Chapter 876", "uploadDate": "1796428800000"},
            {"chapterNumber": -1.0, "name": "Extra", "uploadDate": "0"}]}}}"#;
        let chapters: Response<ChaptersData> = serde_json::from_str(json).unwrap();
        let nodes = &chapters.data.unwrap().chapters.nodes;
        assert_eq!(nodes[0].chapter_number, 876.0);
        assert!(day_of_millis(&nodes[0].upload_date).is_some_and(|d| d.starts_with("2026-")));
        assert_eq!(day_of_millis("0"), None);
    }
}
