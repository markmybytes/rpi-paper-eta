//! Transport client (T1.1, spec §7): bounded retry + backoff, provider
//! health FSM, configurable User-Agent, record/replay proxy for offline tests.
//!
//! # Layers
//!
//! - [`Transport`] trait: one attempt at `fetch(url) -> bytes`. Two impls:
//!   [`UreqTransport`] (live HTTP over `ureq`) and [`ReplayTransport`]
//!   (fixture files, never touches the network).
//! - [`HttpClient`]: wraps a `Transport` with bounded retries, exponential
//!   backoff and the [`HealthFsm`]. The library never installs a rustls
//!   crypto provider; `main` installs `ring` once at startup (spec §4).
//!
//! # Replay envelope format (`tests/fixtures/transport/<name>.http`)
//!
//! UTF-8 header lines terminated by `\n` (written byte-for-byte, no newline
//! translation), then a blank line, then the raw response body bytes
//! verbatim:
//!
//! ```text
//! PAPER-ETA-HTTP/1
//! GET https://example.invalid/path
//! status 200
//!
//! <body bytes verbatim>
//! ```
//!
//! [`ReplayTransport::from_dir`] indexes every `*.http` file in a directory
//! by its request-line URL; [`Transport::fetch`] returns the body bytes
//! unchanged. [`record_fixture`] is the one-shot authoring helper that
//! captures a live fetch into this format; tests only replay.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

/// Sane default UA: hkbus got blocked on its library default (spec §7).
pub const DEFAULT_USER_AGENT: &str = "paper-eta/2 (github.com/markmybytes/rpi-paper-eta)";
/// Bounded retry cap (spec §7: never retry forever).
pub const MAX_ATTEMPTS: u32 = 3;
/// First backoff delay; doubles per attempt.
pub const BASE_BACKOFF: Duration = Duration::from_millis(500);
/// Per-attempt timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

const ENVELOPE_MAGIC: &str = "PAPER-ETA-HTTP/1";

/// Failure of one fetch (or of a fixture).
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("HTTP status {status} for {url}")]
    Status { url: String, status: u16 },
    #[error("network error for {url}: {message}")]
    Network { url: String, message: String },
    #[error("no replay fixture for {0}")]
    FixtureNotFound(String),
    #[error("invalid replay fixture {path}: {message}")]
    FixtureFormat { path: String, message: String },
    #[error("fixture I/O error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

impl TransportError {
    /// Retryable = transient: 5xx/429 and network errors. 4xx (other than
    /// 429) and fixture errors are permanent — retrying wastes the budget.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            TransportError::Status { status, .. } => *status == 429 || *status >= 500,
            TransportError::Network { .. } => true,
            TransportError::FixtureNotFound(_)
            | TransportError::FixtureFormat { .. }
            | TransportError::Io { .. } => false,
        }
    }
}

/// One attempt at fetching `url`. Retries live in [`HttpClient`].
pub trait Transport {
    /// # Errors
    /// Returns [`TransportError`] when this attempt fails.
    fn fetch(&self, url: &str) -> Result<Vec<u8>, TransportError>;
}

/// Live HTTP transport over `ureq` with rustls (provider installed by the
/// binary at startup, never here).
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Build an agent with the given User-Agent and per-attempt timeout.
    #[must_use]
    pub fn new(user_agent: &str, timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(user_agent)
            .timeout_global(Some(timeout))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }

    /// Wrap an already-configured agent (caller owns UA/timeout/pool).
    #[must_use]
    pub fn with_agent(agent: ureq::Agent) -> Self {
        Self { agent }
    }
}

impl Transport for UreqTransport {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, TransportError> {
        let mut response = self.agent.get(url).call().map_err(|err| match err {
            ureq::Error::StatusCode(status) => TransportError::Status {
                url: url.to_owned(),
                status,
            },
            other => TransportError::Network {
                url: url.to_owned(),
                message: other.to_string(),
            },
        })?;
        response
            .body_mut()
            .read_to_vec()
            .map_err(|err| TransportError::Network {
                url: url.to_owned(),
                message: err.to_string(),
            })
    }
}

/// One replay fixture: request URL, stored status and verbatim body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayEnvelope {
    pub url: String,
    pub status: u16,
    pub body: Vec<u8>,
}

/// Encode a replay envelope (format documented in the module docs).
#[must_use]
pub fn encode_envelope(url: &str, status: u16, body: &[u8]) -> Vec<u8> {
    let header = format!("{ENVELOPE_MAGIC}\nGET {url}\nstatus {status}\n\n");
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(body);
    out
}

/// Decode a replay envelope; body bytes are returned verbatim.
///
/// # Errors
/// Returns a message when the envelope header is malformed.
pub fn decode_envelope(bytes: &[u8]) -> Result<ReplayEnvelope, String> {
    let sep = bytes
        .windows(2)
        .position(|w| w == b"\n\n")
        .ok_or_else(|| "missing header/body separator".to_owned())?;
    let head = std::str::from_utf8(&bytes[..sep]).map_err(|_| "header is not UTF-8".to_owned())?;
    let mut lines = head.lines();
    let magic = lines.next().ok_or_else(|| "empty envelope".to_owned())?;
    if magic != ENVELOPE_MAGIC {
        return Err(format!("bad magic {magic:?}"));
    }
    let request = lines
        .next()
        .ok_or_else(|| "missing request line".to_owned())?;
    let url = request
        .strip_prefix("GET ")
        .ok_or_else(|| format!("unsupported request line {request:?}"))?;
    let status_line = lines
        .next()
        .ok_or_else(|| "missing status line".to_owned())?;
    let status_text = status_line
        .strip_prefix("status ")
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let status: u16 = status_text
        .parse()
        .map_err(|_| format!("bad status {status_text:?}"))?;
    if lines.next().is_some() {
        return Err("unexpected extra header line".to_owned());
    }
    Ok(ReplayEnvelope {
        url: url.to_owned(),
        status,
        body: bytes[sep + 2..].to_vec(),
    })
}

/// Fixture-backed transport. Never touches the network; replay is
/// byte-identical to what [`record_fixture`] stored.
#[derive(Debug, Clone, Default)]
pub struct ReplayTransport {
    fixtures: BTreeMap<String, ReplayEnvelope>,
}

impl ReplayTransport {
    /// Load every `*.http` file in `dir`, indexed by request-line URL.
    ///
    /// # Errors
    /// Returns [`TransportError::Io`] when the directory or a file cannot be
    /// read, or [`TransportError::FixtureFormat`] for a malformed or
    /// duplicate fixture.
    pub fn from_dir(dir: &Path) -> Result<Self, TransportError> {
        let entries = std::fs::read_dir(dir).map_err(|source| TransportError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        let mut transport = Self::default();
        for entry in entries {
            let entry = entry.map_err(|source| TransportError::Io {
                path: dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("http") {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|source| TransportError::Io {
                path: path.display().to_string(),
                source,
            })?;
            let envelope =
                decode_envelope(&bytes).map_err(|message| TransportError::FixtureFormat {
                    path: path.display().to_string(),
                    message,
                })?;
            if transport.fixtures.contains_key(&envelope.url) {
                return Err(TransportError::FixtureFormat {
                    path: path.display().to_string(),
                    message: format!("duplicate fixture for {}", envelope.url),
                });
            }
            transport.fixtures.insert(envelope.url.clone(), envelope);
        }
        Ok(transport)
    }

    /// Build from in-memory envelopes (tests).
    #[must_use]
    pub fn from_envelopes(envelopes: impl IntoIterator<Item = ReplayEnvelope>) -> Self {
        Self {
            fixtures: envelopes.into_iter().map(|e| (e.url.clone(), e)).collect(),
        }
    }
}

impl Transport for ReplayTransport {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, TransportError> {
        let envelope = self
            .fixtures
            .get(url)
            .ok_or_else(|| TransportError::FixtureNotFound(url.to_owned()))?;
        if !(200..300).contains(&envelope.status) {
            return Err(TransportError::Status {
                url: url.to_owned(),
                status: envelope.status,
            });
        }
        Ok(envelope.body.clone())
    }
}

/// Record one live fetch into a replay envelope file (authoring helper; tests
/// only replay). `UreqTransport` already errors on non-2xx, so the stored
/// status is always 200.
///
/// # Errors
/// Returns [`TransportError`] when the live fetch or the file write fails.
pub fn record_fixture(
    transport: &UreqTransport,
    url: &str,
    path: &Path,
) -> Result<(), TransportError> {
    let body = transport.fetch(url)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| TransportError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    std::fs::write(path, encode_envelope(url, 200, &body)).map_err(|source| TransportError::Io {
        path: path.display().to_string(),
        source,
    })
}

/// Retry budget and timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_backoff: Duration,
    pub timeout: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: MAX_ATTEMPTS,
            base_backoff: BASE_BACKOFF,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// Exponential backoff before the next attempt: `base * 2^(attempt-1)`.
#[must_use]
pub fn backoff_delay(base: Duration, attempt: u32) -> Duration {
    let factor = 1u32
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u32::MAX);
    base.saturating_mul(factor)
}

/// Provider health state (spec §7), surfaced in web + status strip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealth {
    #[default]
    Healthy,
    Degraded,
    Down,
}

impl fmt::Display for ProviderHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ProviderHealth::Healthy => "healthy",
            ProviderHealth::Degraded => "degraded",
            ProviderHealth::Down => "down",
        })
    }
}

/// Pure health state machine over fetch outcomes: no clock, no network.
///
/// Transitions: initial `Healthy`; first failure → `Degraded`; `down_after`
/// consecutive failures → `Down` (stays down while failures continue); any
/// success → `Healthy` immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthFsm {
    state: ProviderHealth,
    consecutive_failures: u32,
    down_after: u32,
}

impl HealthFsm {
    /// Consecutive failed fetches before a provider is marked down.
    pub const DEFAULT_DOWN_AFTER: u32 = 3;

    #[must_use]
    pub fn new(down_after: u32) -> Self {
        Self {
            state: ProviderHealth::Healthy,
            consecutive_failures: 0,
            down_after: down_after.max(1),
        }
    }

    pub fn record_success(&mut self) {
        self.state = ProviderHealth::Healthy;
        self.consecutive_failures = 0;
    }

    pub fn record_failure(&mut self) -> ProviderHealth {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.state = if self.consecutive_failures >= self.down_after {
            ProviderHealth::Down
        } else {
            ProviderHealth::Degraded
        };
        self.state
    }

    #[must_use]
    pub fn state(&self) -> ProviderHealth {
        self.state
    }

    #[must_use]
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

impl Default for HealthFsm {
    fn default() -> Self {
        Self::new(Self::DEFAULT_DOWN_AFTER)
    }
}

/// Bounded-retry client with health tracking. Single-owner (the provider
/// task); `fetch` takes `&mut self` because it advances the FSM.
pub struct HttpClient<T: Transport = UreqTransport> {
    transport: T,
    policy: RetryPolicy,
    health: HealthFsm,
    sleeper: Box<dyn Fn(Duration) + Send + Sync>,
}

impl<T: Transport> HttpClient<T> {
    #[must_use]
    pub fn new(transport: T, policy: RetryPolicy) -> Self {
        Self {
            transport,
            policy,
            health: HealthFsm::default(),
            sleeper: Box::new(std::thread::sleep),
        }
    }

    /// Replace the backoff sleeper (tests record delays without sleeping).
    #[must_use]
    pub fn with_sleeper(mut self, sleeper: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        self.sleeper = Box::new(sleeper);
        self
    }

    /// Fetch `url` with at most `policy.max_attempts` attempts; retryable
    /// errors back off `base * 2^(n-1)`. One call = one health outcome.
    ///
    /// # Errors
    /// Returns the last [`TransportError`] once retries are exhausted or the
    /// error is permanent.
    pub fn fetch(&mut self, url: &str) -> Result<Vec<u8>, TransportError> {
        let max = self.policy.max_attempts.max(1);
        let mut attempt = 1;
        let err = loop {
            match self.transport.fetch(url) {
                Ok(body) => {
                    self.health.record_success();
                    return Ok(body);
                }
                Err(err) => {
                    if attempt >= max || !err.is_retryable() {
                        break err;
                    }
                    (self.sleeper)(backoff_delay(self.policy.base_backoff, attempt));
                    attempt += 1;
                }
            }
        };
        self.health.record_failure();
        Err(err)
    }

    #[must_use]
    pub fn health(&self) -> ProviderHealth {
        self.health.state()
    }

    #[must_use]
    pub fn health_fsm(&self) -> &HealthFsm {
        &self.health
    }
}

impl HttpClient<UreqTransport> {
    /// Live client: `UreqTransport` built from `user_agent` + `policy.timeout`.
    #[must_use]
    pub fn live(user_agent: &str, policy: RetryPolicy) -> Self {
        Self::new(UreqTransport::new(user_agent, policy.timeout), policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[test]
    fn backoff_doubles_from_base() {
        assert_eq!(backoff_delay(BASE_BACKOFF, 1), Duration::from_millis(500));
        assert_eq!(backoff_delay(BASE_BACKOFF, 2), Duration::from_millis(1000));
        assert_eq!(backoff_delay(BASE_BACKOFF, 3), Duration::from_millis(2000));
        assert_eq!(backoff_delay(BASE_BACKOFF, 0), Duration::from_millis(500));
    }

    #[test]
    fn fsm_walks_healthy_degraded_down_healthy() {
        let mut fsm = HealthFsm::default();
        assert_eq!(fsm.state(), ProviderHealth::Healthy);
        assert_eq!(fsm.record_failure(), ProviderHealth::Degraded);
        assert_eq!(fsm.consecutive_failures(), 1);
        assert_eq!(fsm.record_failure(), ProviderHealth::Degraded);
        assert_eq!(fsm.record_failure(), ProviderHealth::Down);
        assert_eq!(fsm.record_failure(), ProviderHealth::Down);
        assert_eq!(fsm.consecutive_failures(), 4);
        // first success returns healthy and resets the streak
        fsm.record_success();
        assert_eq!(fsm.state(), ProviderHealth::Healthy);
        assert_eq!(fsm.consecutive_failures(), 0);
        // intermittent failure after recovery is degraded, not down
        assert_eq!(fsm.record_failure(), ProviderHealth::Degraded);
        fsm.record_success();
        assert_eq!(fsm.state(), ProviderHealth::Healthy);
    }

    #[test]
    fn fsm_custom_threshold_never_below_one() {
        let mut fsm = HealthFsm::new(0);
        assert_eq!(fsm.record_failure(), ProviderHealth::Down);
        let mut fsm = HealthFsm::new(5);
        for _ in 0..4 {
            assert_eq!(fsm.record_failure(), ProviderHealth::Degraded);
        }
        assert_eq!(fsm.record_failure(), ProviderHealth::Down);
    }

    #[test]
    fn provider_health_serde_and_display() {
        assert_eq!(ProviderHealth::Healthy.to_string(), "healthy");
        assert_eq!(ProviderHealth::Degraded.to_string(), "degraded");
        assert_eq!(ProviderHealth::Down.to_string(), "down");
        assert_eq!(
            serde_json::to_string(&ProviderHealth::Down).unwrap(),
            r#""down""#
        );
    }

    /// Scripted single-attempt transport: pops one response per call.
    struct ScriptedTransport {
        responses: RefCell<VecDeque<Result<Vec<u8>, TransportError>>>,
        calls: RefCell<Vec<String>>,
    }

    impl ScriptedTransport {
        fn new(responses: impl IntoIterator<Item = Result<Vec<u8>, TransportError>>) -> Self {
            Self {
                responses: RefCell::new(responses.into_iter().collect()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Transport for ScriptedTransport {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, TransportError> {
            self.calls.borrow_mut().push(url.to_owned());
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(TransportError::FixtureNotFound(url.to_owned())))
        }
    }

    fn net_err() -> TransportError {
        TransportError::Network {
            url: "https://x.invalid/".into(),
            message: "boom".into(),
        }
    }

    fn status_err(status: u16) -> TransportError {
        TransportError::Status {
            url: "https://x.invalid/".into(),
            status,
        }
    }

    #[test]
    fn client_retries_twice_then_succeeds_with_backoff() {
        let transport =
            ScriptedTransport::new([Err(net_err()), Err(status_err(503)), Ok(b"ok".to_vec())]);
        let delays = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&delays);
        let mut client = HttpClient::new(transport, RetryPolicy::default())
            .with_sleeper(move |d| recorder.lock().unwrap().push(d));
        let body = client.fetch("https://x.invalid/").unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(client.health(), ProviderHealth::Healthy);
        assert_eq!(
            *delays.lock().unwrap(),
            vec![Duration::from_millis(500), Duration::from_millis(1000)]
        );
        // 3 attempts total
        let calls = client.transport.calls.borrow().len();
        assert_eq!(calls, 3);
    }

    #[test]
    fn client_is_bounded_at_three_attempts() {
        let transport = ScriptedTransport::new([
            Err(net_err()),
            Err(net_err()),
            Err(net_err()),
            Err(net_err()),
        ]);
        let delays = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&delays);
        let mut client = HttpClient::new(transport, RetryPolicy::default())
            .with_sleeper(move |d| recorder.lock().unwrap().push(d));
        let err = client.fetch("https://x.invalid/").unwrap_err();
        assert!(matches!(err, TransportError::Network { .. }));
        assert_eq!(client.transport.calls.borrow().len(), 3);
        assert_eq!(delays.lock().unwrap().len(), 2);
        // one failed fetch = one health outcome
        assert_eq!(client.health(), ProviderHealth::Degraded);
        assert_eq!(client.health_fsm().consecutive_failures(), 1);
    }

    #[test]
    fn client_does_not_retry_permanent_4xx() {
        let transport = ScriptedTransport::new([Err(status_err(404)), Ok(b"never".to_vec())]);
        let mut client = HttpClient::new(transport, RetryPolicy::default()).with_sleeper(|_| {});
        let err = client.fetch("https://x.invalid/").unwrap_err();
        assert!(matches!(err, TransportError::Status { status: 404, .. }));
        assert_eq!(client.transport.calls.borrow().len(), 1);
    }

    #[test]
    fn client_retries_429() {
        let transport = ScriptedTransport::new([Err(status_err(429)), Ok(b"ok".to_vec())]);
        let mut client = HttpClient::new(transport, RetryPolicy::default()).with_sleeper(|_| {});
        assert_eq!(client.fetch("https://x.invalid/").unwrap(), b"ok");
        assert_eq!(client.transport.calls.borrow().len(), 2);
    }

    #[test]
    fn client_health_goes_down_after_three_failed_fetches_then_recovers() {
        let mut responses = Vec::new();
        for _ in 0..12 {
            responses.push(Err(net_err()));
        }
        responses.push(Ok(b"ok".to_vec()));
        let transport = ScriptedTransport::new(responses);
        let mut client = HttpClient::new(transport, RetryPolicy::default()).with_sleeper(|_| {});
        for expected in [
            ProviderHealth::Degraded,
            ProviderHealth::Degraded,
            ProviderHealth::Down,
            ProviderHealth::Down,
        ] {
            let _ = client.fetch("https://x.invalid/");
            assert_eq!(client.health(), expected);
        }
        assert_eq!(client.fetch("https://x.invalid/").unwrap(), b"ok");
        assert_eq!(client.health(), ProviderHealth::Healthy);
    }

    #[test]
    fn envelope_roundtrips_arbitrary_body_bytes() {
        let bodies: [&[u8]; 4] = [
            b"",
            b"{\"a\":1}",
            b"line1\r\nline2\n\nline3",
            &[0x00, 0xff, 0xfe, 0x0d, 0x0a, 0x00],
        ];
        for body in bodies {
            let encoded = encode_envelope("https://rt.data.gov.hk/v1/x?a=1&b=2", 200, body);
            let decoded = decode_envelope(&encoded).unwrap();
            assert_eq!(decoded.url, "https://rt.data.gov.hk/v1/x?a=1&b=2");
            assert_eq!(decoded.status, 200);
            assert_eq!(decoded.body, body);
            // re-encoding is byte-identical
            assert_eq!(
                encode_envelope(&decoded.url, decoded.status, &decoded.body),
                encoded
            );
        }
    }

    #[test]
    fn replay_returns_stored_bytes_unchanged() {
        let body = b"\x00\x01{\"data\":[]}\r\n\xff".to_vec();
        let transport = ReplayTransport::from_envelopes([
            ReplayEnvelope {
                url: "https://a.invalid/x".into(),
                status: 200,
                body: body.clone(),
            },
            ReplayEnvelope {
                url: "https://a.invalid/down".into(),
                status: 503,
                body: b"oops".to_vec(),
            },
        ]);
        assert_eq!(transport.fetch("https://a.invalid/x").unwrap(), body);
        assert!(matches!(
            transport.fetch("https://a.invalid/down").unwrap_err(),
            TransportError::Status { status: 503, .. }
        ));
        assert!(matches!(
            transport.fetch("https://a.invalid/missing").unwrap_err(),
            TransportError::FixtureNotFound(_)
        ));
    }

    #[test]
    fn replay_from_dir_reads_fixture_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transport");
        let transport = ReplayTransport::from_dir(&dir).unwrap();
        let body = transport
            .fetch("https://data.etabus.gov.hk/v1/transport/kmb/route/")
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["data"][0]["route"], "1");
    }

    #[test]
    fn replay_rejects_malformed_and_duplicate_fixtures() {
        assert!(decode_envelope(b"nope").is_err());
        assert!(decode_envelope(b"PAPER-ETA-HTTP/1\nPOST https://x\nstatus 200\n\nbody").is_err());
        assert!(decode_envelope(b"PAPER-ETA-HTTP/1\nGET https://x\nstatus abc\n\nbody").is_err());
        assert!(
            decode_envelope(b"PAPER-ETA-HTTP/1\nGET https://x\nstatus 200\nextra\n\nbody").is_err()
        );

        let dir =
            std::env::temp_dir().join(format!("paper-eta-replay-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env = encode_envelope("https://x.invalid/a", 200, b"one");
        std::fs::write(dir.join("a.http"), &env).unwrap();
        assert!(ReplayTransport::from_dir(&dir).is_ok());
        std::fs::write(dir.join("dup.http"), &env).unwrap();
        assert!(matches!(
            ReplayTransport::from_dir(&dir).unwrap_err(),
            TransportError::FixtureFormat { .. }
        ));
        std::fs::write(dir.join("dup.http"), b"garbage").unwrap();
        assert!(matches!(
            ReplayTransport::from_dir(&dir).unwrap_err(),
            TransportError::FixtureFormat { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ureq_transport_builds_without_network() {
        // Agent construction must not install a rustls provider or touch the
        // network; only `fetch` does I/O.
        let _ = UreqTransport::new(DEFAULT_USER_AGENT, DEFAULT_TIMEOUT);
        let _ = HttpClient::live(DEFAULT_USER_AGENT, RetryPolicy::default());
    }
}
