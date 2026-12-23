//! A background thread that performs ComicVine lookups one at a time (the API
//! is rate limited) and caches results, so a batch of issues from the same
//! series only searches for it once.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;

use super::api::{Client, Issue, ListedIssue, Volume};
use super::matching::{Lookup, normalize_name, normalize_number, rank_volumes};
use crate::util::run_worker;

/// How many of the best-ranked series to check for the issue number.
const CANDIDATES_TO_TRY: usize = 3;

/// `target` identifies which comic (in the caller's list) a request is for.
pub enum Request {
    /// Search for the comic's series and pick the best matching issue.
    AutoMatch { target: usize, lookup: Lookup },
    /// Search series by name, for the user to choose from.
    Search { target: usize, query: String },
    /// Find the issue in a series the user picked. Without a number, lists
    /// the series' issues to choose from, unless there's only one.
    MatchInVolume { target: usize, volume: Volume, number: String },
    /// List a series' issues, for the user to choose from.
    ListIssues { target: usize, volume_id: u64 },
    /// Get the details of an issue the user picked.
    PickIssue { target: usize, volume: Volume, issue_id: u64 },
}

pub enum Event {
    Volumes { target: usize, volumes: Vec<Volume> },
    /// A series' issues, or why they couldn't be listed.
    Issues { target: usize, volume_id: u64, issues: Result<Vec<ListedIssue>, String> },
    Matched { target: usize, volume: Volume, issue: Box<Issue> },
    NoMatch { target: usize },
    Failed { target: usize, error: String },
}

/// Connection to the worker thread. Dropping it stops the thread after its
/// current request.
pub struct Session {
    requests: Sender<Request>,
    pub events: Receiver<Event>,
    ignored_publishers: Arc<Mutex<Vec<String>>>,
}

impl Session {
    /// Auto-matching skips series from `ignored_publishers`.
    pub fn start(api_key: String, ignored_publishers: Vec<String>, notify: impl Fn() + Send + 'static) -> Self {
        let (requests, request_rx) = channel();
        let (event_tx, events) = channel();
        let ignored_publishers = Arc::new(Mutex::new(ignored_publishers));
        let worker_ignored = Arc::clone(&ignored_publishers);
        thread::spawn(move || {
            let mut worker = Worker {
                client: Client::new(api_key),
                searches: HashMap::new(),
                issues: HashMap::new(),
                listings: HashMap::new(),
                ignored_publishers: worker_ignored,
            };
            for request in request_rx {
                let event = worker.handle(request, &|e| {
                    let _ = event_tx.send(e);
                    notify();
                });
                if event_tx.send(event).is_err() {
                    return;
                }
                notify();
            }
        });
        Self { requests, events, ignored_publishers }
    }

    /// One with no worker: the requests made, and where to send events.
    #[cfg(test)]
    pub fn for_test() -> (Self, Receiver<Request>, Sender<Event>) {
        let (requests, request_rx) = channel();
        let (event_tx, events) = channel();
        (Self { requests, events, ignored_publishers: Arc::default() }, request_rx, event_tx)
    }

    /// Applies to auto-matches the worker hasn't started yet.
    pub fn set_ignored_publishers(&self, publishers: Vec<String>) {
        *self.ignored_publishers.lock().unwrap() = publishers;
    }

    pub fn send(&self, request: Request) {
        // Only fails if the worker thread has died, in which case no events
        // will arrive and the dialog simply shows the item as still searching.
        let _ = self.requests.send(request);
    }
}

struct Worker {
    client: Client,
    /// Normalised query → results.
    searches: HashMap<String, Vec<Volume>>,
    /// (volume id, issue number) → issue, if it exists.
    issues: HashMap<(u64, String), Option<Issue>>,
    /// Volume id → all its issues.
    listings: HashMap<u64, Vec<ListedIssue>>,
    ignored_publishers: Arc<Mutex<Vec<String>>>,
}

impl Worker {
    /// Handles one request. `emit` sends intermediate events; the returned
    /// event is the final one.
    fn handle(&mut self, request: Request, emit: &dyn Fn(Event)) -> Event {
        let target = match &request {
            Request::AutoMatch { target, .. }
            | Request::Search { target, .. }
            | Request::MatchInVolume { target, .. }
            | Request::ListIssues { target, .. }
            | Request::PickIssue { target, .. } => *target,
        };
        run_worker(|| self.try_handle(request, emit))
            .unwrap_or_else(|e| Event::Failed { target, error: format!("{e:#}") })
    }

    fn try_handle(&mut self, request: Request, emit: &dyn Fn(Event)) -> Result<Event> {
        Ok(match request {
            Request::Search { target, query } => Event::Volumes { target, volumes: self.search(&query)? },
            Request::ListIssues { target, volume_id } => {
                let issues = self.list_issues(volume_id).map_err(|e| format!("{e:#}"));
                Event::Issues { target, volume_id, issues }
            }
            Request::PickIssue { target, volume, issue_id } => {
                Event::Matched { target, volume, issue: Box::new(self.client.issue(issue_id)?) }
            }
            // ComicVine ignores an empty number and gives any issue, usually #1.
            Request::MatchInVolume { target, volume, number } if number.trim().is_empty() => {
                let issues = self.list_issues(volume.id)?;
                emit(Event::Issues { target, volume_id: volume.id, issues: Ok(issues.clone()) });
                match issues.as_slice() {
                    [only] => Event::Matched { target, volume, issue: Box::new(self.client.issue(only.id)?) },
                    _ => Event::NoMatch { target },
                }
            }
            Request::MatchInVolume { target, volume, number } => match self.issue(volume.id, &number)? {
                Some(issue) => Event::Matched { target, volume, issue: Box::new(issue) },
                None => Event::NoMatch { target },
            },
            Request::AutoMatch { target, lookup } => {
                let volumes = self.search(&lookup.series)?;
                emit(Event::Volumes { target, volumes: volumes.clone() });
                if lookup.number.is_empty() {
                    return Ok(Event::NoMatch { target });
                }
                let ignored = self.ignored_publishers.lock().unwrap().clone();
                let candidates: Vec<Volume> = volumes.into_iter().filter(|v| !v.publisher_ignored(&ignored)).collect();
                for volume in rank_volumes(&candidates, &lookup).into_iter().take(CANDIDATES_TO_TRY) {
                    if let Some(issue) = self.issue(volume.id, &lookup.number)? {
                        return Ok(Event::Matched { target, volume: volume.clone(), issue: Box::new(issue) });
                    }
                }
                Event::NoMatch { target }
            }
        })
    }

    fn search(&mut self, query: &str) -> Result<Vec<Volume>> {
        let key = normalize_name(query);
        if let Some(cached) = self.searches.get(&key) {
            return Ok(cached.clone());
        }
        let volumes = self.client.search_volumes(query)?;
        self.searches.insert(key, volumes.clone());
        Ok(volumes)
    }

    fn list_issues(&mut self, volume_id: u64) -> Result<Vec<ListedIssue>> {
        if let Some(cached) = self.listings.get(&volume_id) {
            return Ok(cached.clone());
        }
        let issues = self.client.all_issues(volume_id)?;
        self.listings.insert(volume_id, issues.clone());
        Ok(issues)
    }

    fn issue(&mut self, volume_id: u64, number: &str) -> Result<Option<Issue>> {
        let key = (volume_id, normalize_number(number));
        if let Some(cached) = self.issues.get(&key) {
            return Ok(cached.clone());
        }
        let issue = self.client.find_issue(volume_id, &key.1)?;
        self.issues.insert(key, issue.clone());
        Ok(issue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::http::test_server::{Server, serve};

    fn worker(server: &Server, ignored: &[&str]) -> Worker {
        Worker {
            client: Client::for_test(&server.url),
            searches: HashMap::new(),
            issues: HashMap::new(),
            listings: HashMap::new(),
            ignored_publishers: Arc::new(Mutex::new(ignored.iter().map(|&p| p.to_owned()).collect())),
        }
    }

    fn found(results: &str) -> (u16, String) {
        (200, format!(r#"{{"status_code": 1, "error": "OK", "results": {results}}}"#))
    }

    /// Two series called Saga: 1 has only issue 1, 2 has issues 1 and 2.
    fn comicvine(path: &str) -> (u16, String) {
        let path = path.replace("%3A", ":").replace("%2C", ",");
        if path.starts_with("/search/") {
            found(
                r#"[{"id": 1, "name": "Saga", "start_year": "2012", "publisher": {"name": "Image"}},
                    {"id": 2, "name": "Saga", "start_year": "2012", "publisher": {"name": "Panini"}}]"#,
            )
        } else if path.starts_with("/issue/") {
            let id = if path.starts_with("/issue/4000-11/") { 11 } else { 22 };
            found(&format!(r#"{{"id": {id}, "issue_number": "{}"}}"#, id % 10))
        } else if path.contains("volume:1,issue_number:1&") {
            found(r#"[{"id": 11}]"#)
        } else if path.contains("volume:2,issue_number:2&") {
            found(r#"[{"id": 22}]"#)
        } else {
            found("[]")
        }
    }

    fn auto_match(number: &str) -> Request {
        let lookup = Lookup { series: "Saga".into(), number: number.into(), ..Lookup::default() };
        Request::AutoMatch { target: 7, lookup }
    }

    #[test]
    fn tries_other_series_and_remembers_what_it_found() {
        let server = serve(comicvine);
        let mut worker = worker(&server, &[]);
        for _ in 0..2 {
            let Event::Matched { target: 7, volume, issue } = worker.handle(auto_match("2"), &|_| {}) else {
                panic!("issue 2 is in the second series")
            };
            assert_eq!((volume.id, issue.id), (2, 22));
        }
        // The search, issue 2 in each series, and its details: once each.
        assert_eq!(server.requests().len(), 4, "{:?}", server.requests());
    }

    #[test]
    fn auto_match_skips_ignored_publishers_but_still_lists_them() {
        let server = serve(comicvine);
        let listed = std::cell::Cell::new(0);
        let event = worker(&server, &["panini"]).handle(auto_match("2"), &|event| {
            if let Event::Volumes { volumes, .. } = event {
                listed.set(volumes.len());
            }
        });
        assert!(matches!(event, Event::NoMatch { target: 7 }));
        assert_eq!(listed.get(), 2);
    }

    fn volume(id: u64) -> Volume {
        Volume { id, name: "Saga".into(), start_year: None, publisher: None, count_of_issues: 0, image: None }
    }

    /// Series 1 has only issue 11; series 2 has 150 issues, over two pages.
    fn listings(path: &str) -> (u16, String) {
        let path = path.replace("%3A", ":").replace("%2C", ",");
        if let Some(rest) = path.strip_prefix("/issue/4000-") {
            let id = rest.split('/').next().unwrap();
            return found(&format!(r#"{{"id": {id}, "issue_number": "1"}}"#));
        }
        assert!(!path.contains("issue_number:"), "looked for a blank number: {path}");
        let ids = match (path.contains("volume:1&"), path.contains("offset=100")) {
            (true, _) => 11..12,
            (false, false) => 1..101,
            (false, true) => 101..151,
        };
        let issues: Vec<String> = ids.map(|id| format!(r#"{{"id": {id}, "issue_number": "{}"}}"#, 151 - id)).collect();
        found(&format!("[{}]", issues.join(",")))
    }

    #[test]
    fn without_a_number_the_issue_is_left_to_the_user() {
        let server = serve(listings);
        let mut worker = worker(&server, &[]);
        let listed = std::cell::RefCell::new(Vec::new());
        let pick = |id| Request::MatchInVolume { target: 7, volume: volume(id), number: " ".into() };
        let event = worker.handle(pick(2), &|event| {
            if let Event::Issues { volume_id: 2, issues: Ok(issues), .. } = event {
                *listed.borrow_mut() = issues.into_iter().map(|i| i.issue_number).collect();
            }
        });
        assert!(matches!(event, Event::NoMatch { target: 7 }));
        let numbers: Vec<String> = (1..=150).map(|n| n.to_string()).collect();
        assert_eq!(*listed.borrow(), numbers);

        // Listing them again doesn't ask again; picking one gets that one.
        assert!(matches!(worker.handle(Request::ListIssues { target: 7, volume_id: 2 }, &|_| {}), Event::Issues { issues: Ok(_), .. }));
        assert_eq!(server.requests().len(), 2);
        let event = worker.handle(Request::PickIssue { target: 7, volume: volume(2), issue_id: 42 }, &|_| {});
        assert!(matches!(event, Event::Matched { issue, .. } if issue.id == 42));

        // There's nothing to choose between in a series of one.
        assert!(matches!(worker.handle(pick(1), &|_| {}), Event::Matched { issue, .. } if issue.id == 11));
    }

    #[test]
    fn errors_name_the_comic_and_are_not_remembered() {
        let server = serve(|_| (200, r#"{"status_code": 100, "error": "Invalid API Key", "results": []}"#.into()));
        let mut worker = worker(&server, &[]);
        for _ in 0..2 {
            let Event::Failed { target: 7, error } = worker.handle(auto_match("1"), &|_| {}) else { panic!("should fail") };
            assert!(error.contains("invalid ComicVine API key"), "{error}");
        }
        assert_eq!(server.requests().len(), 2);
    }
}
