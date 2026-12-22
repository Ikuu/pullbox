//! What the services' clients share: spacing requests out, waiting when
//! asked to, and saying when there's no point in going on.

use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ureq::Body;
use ureq::http::Response;

/// Some services reject requests that don't say what they're from.
const USER_AGENT: &str = concat!("pullbox/", env!("CARGO_PKG_VERSION"));

/// Why a service can't be used for now. Any other error from a client means
/// just that request failed, and others may well work.
#[derive(Debug, PartialEq, Eq)]
pub enum ServiceError {
    Unreachable { service: &'static str, reason: String },
    RateLimited { service: &'static str },
    /// The API key, or username and password, is missing or wrong.
    Login(String),
    /// It answers, but isn't working or isn't what it should be.
    Unavailable(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Unreachable { service, reason } => write!(f, "could not reach {service}: {reason}"),
            Self::RateLimited { service } => write!(f, "{service}'s rate limit was reached; try again later"),
            Self::Login(message) | Self::Unavailable(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ServiceError {}

/// Whether an error means the service it came from can't be used for now.
pub fn stops_lookups(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ServiceError>().is_some()
}

/// A web service and how it wants to be treated. There's one of each, as a
/// `static`, so everything using a service at once keeps to its limit.
pub struct Service {
    name: &'static str,
    /// Requests start at least this far apart.
    interval: Duration,
    /// Statuses that mean there have been too many requests.
    busy: &'static [u16],
    /// The longest wait it can ask for that's worth sitting out.
    max_wait: Duration,
    timeout: Duration,
    /// When the latest request starts, which may be in the future.
    latest: Mutex<Option<Instant>>,
}

impl Service {
    pub const fn new(name: &'static str, interval: Duration, busy: &'static [u16], max_wait: Duration, timeout: Duration) -> Self {
        Self { name, interval, busy, max_wait, timeout, latest: Mutex::new(None) }
    }

    /// Sleeps until it's this request's turn.
    fn wait_turn(&self) {
        let now = Instant::now();
        let start = {
            let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
            let start = latest.map_or(now, |latest| now.max(latest + self.interval));
            *latest = Some(start);
            start
        };
        // Not while holding the lock, so others can take the turns after.
        thread::sleep(start - now);
    }
}

pub struct Http {
    agent: ureq::Agent,
    service: &'static Service,
}

impl Http {
    pub fn new(service: &'static Service) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(service.timeout))
            // Clients handle error statuses, so their messages can be specific.
            .http_status_as_error(false)
            .build();
        Self { agent: ureq::Agent::new_with_config(config), service }
    }

    /// Sends a request once it's its turn, and once more if the service is
    /// busy and says when to try again.
    pub fn send(&self, request: impl Fn(&ureq::Agent) -> Result<Response<Body>, ureq::Error>) -> Result<Response<Body>> {
        let service = self.service.name;
        let mut waited = false;
        loop {
            self.service.wait_turn();
            let response = request(&self.agent).map_err(|e| ServiceError::Unreachable { service, reason: e.to_string() })?;
            if !self.service.busy.contains(&response.status().as_u16()) {
                return Ok(response);
            }
            match retry_after(&response) {
                Some(wait) if !waited && wait <= self.service.max_wait => thread::sleep(wait),
                _ => return Err(ServiceError::RateLimited { service }.into()),
            }
            waited = true;
        }
    }
}

fn retry_after(response: &Response<Body>) -> Option<Duration> {
    let seconds = response.headers().get("Retry-After")?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(seconds))
}

/// A web server on this machine, for testing clients without the internet.
#[cfg(test)]
pub mod test_server {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::Service;

    /// A service with no limit to keep to.
    pub static SERVICE: Service = Service::new("Test", Duration::ZERO, &[429], Duration::from_secs(1), Duration::from_secs(5));

    pub struct Server {
        pub url: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        /// The path and query of each request so far.
        pub fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    /// `respond` gives the status and body for a path and query. A busy
    /// status asks for another try straight away.
    pub fn serve(respond: impl Fn(&str) -> (u16, String) + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut length) = (String::new(), 0);
                reader.read_line(&mut first).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
                let (status, body) = respond(&path);
                seen.lock().unwrap().push(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nRetry-After: 0\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Server { url, requests }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::test_server::{SERVICE, serve};
    use super::*;

    #[test]
    fn tries_a_busy_service_once_more() {
        let count = AtomicUsize::new(0);
        let server = serve(move |_| if count.fetch_add(1, Ordering::Relaxed) == 0 { (429, String::new()) } else { (200, "ok".into()) });
        let mut response = Http::new(&SERVICE).send(|agent| agent.get(&server.url).call()).unwrap();
        assert_eq!(response.body_mut().read_to_string().unwrap(), "ok");
        assert_eq!(server.requests().len(), 2);

        let server = serve(|_| (429, String::new()));
        let error = Http::new(&SERVICE).send(|agent| agent.get(&server.url).call()).unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&ServiceError::RateLimited { service: "Test" }));
        assert_eq!(server.requests().len(), 2, "but not for ever");
    }

    #[test]
    fn tells_a_service_that_is_down_from_a_failed_request() {
        // Nothing listens on a port that was only just given back.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let error = Http::new(&SERVICE).send(|agent| agent.get(format!("http://127.0.0.1:{port}")).call()).unwrap_err();
        assert!(stops_lookups(&error) && error.to_string().starts_with("could not reach Test"), "{error}");
        assert!(stops_lookups(&error.context("looking up Saga")), "whatever's said around it");
        // Even if the message looks like one of those.
        assert!(!stops_lookups(&anyhow::anyhow!("no comic called “rate limit”")));
    }

    #[test]
    fn everyone_using_a_service_shares_its_limit() {
        const INTERVAL: Duration = Duration::from_millis(30);
        static SLOW: Service = Service::new("Slow", INTERVAL, &[], Duration::ZERO, Duration::from_secs(5));
        let start = Instant::now();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| SLOW.wait_turn());
            }
        });
        assert!(start.elapsed() >= INTERVAL * 3);
    }
}
