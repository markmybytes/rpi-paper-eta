//! Reference caches (T1.2, spec §7): validated-swap writes, single writer,
//! per-provider minimum fetch intervals, route change timestamps.
//!
//! Layout: `<storage>/cache/<provider>/<name>.json`. The file is a
//! [`ReferenceCache`] envelope with an in-file `schema_version`; a mismatch,
//! corrupt file or empty entries is discarded (file removed) and the caller
//! refetches.
//!
//! Write path: parse payload → sanity-check (non-empty JSON object of
//! entries, no nulls) → temp file in the **same directory** (same
//! filesystem) → read-back validation → atomic rename. An empty, malformed
//! or partially written payload never replaces a good cache. Resumable
//! fetches must accumulate in the caller and store only the complete set —
//! this type has no partial-write API.
//!
//! Single-writer rule: exactly one provider task owns a
//! [`ReferenceCacheStore`]; it is deliberately not `Clone` and not shared.
//!
//! Route change timestamps: each entry gets a content hash (FNV-1a 64 over
//! canonical JSON — change detection only, not a security boundary); the
//! `changed_at` map records the unix second a key's hash last changed.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::CacheConfig;
use crate::contracts::eta::Transport;
use crate::provider::clock::is_expired;

/// Current envelope schema version. Mismatch → discard + refetch; first run
/// starts with an empty cache, so a schema change is a rebuild (spec §7).
pub const SCHEMA_VERSION: u32 = 1;
/// Default reference-cache TTL (spec §7: 30 days).
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_hours(30 * 24);

/// Temp-file disambiguator within one process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-provider reference cache TTL: `[cache] ttl_overrides` entry keyed by
/// lowercase provider name if present, else [`DEFAULT_CACHE_TTL`]; never
/// below the provider's minimum fetch interval (spec §7 floor).
#[must_use]
pub fn cache_ttl(provider: Transport, config: &CacheConfig) -> Duration {
    let configured = config
        .ttl_overrides
        .get(&provider.to_string())
        .map_or(DEFAULT_CACHE_TTL, |secs| Duration::from_secs(*secs));
    configured.max(provider.min_fetch_interval())
}

/// Per-provider minimum fetch interval (spec §7): floor for cache TTL and
/// the dedupe reference for ETA fetches. Delegates to the frozen contract
/// table.
#[must_use]
pub fn min_fetch_interval(provider: Transport) -> Duration {
    provider.min_fetch_interval()
}

/// Monotonic dedupe check: is a fetch due given the last fetch time?
/// `None` (nothing fetched this session) is always due.
#[must_use]
pub fn is_fetch_due(last_fetch: Option<Instant>, now: Instant, min_interval: Duration) -> bool {
    last_fetch.is_none_or(|last| now.saturating_duration_since(last) >= min_interval)
}

/// On-disk reference cache envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceCache {
    pub schema_version: u32,
    /// Wall-clock save time (display/info only; TTL math is monotonic).
    pub saved_at_unix: u64,
    /// Entry key (e.g. route id) → entry payload.
    pub entries: BTreeMap<String, Value>,
    /// Entry key → unix second its content hash last changed.
    pub changed_at: BTreeMap<String, u64>,
}

/// Outcome of [`ReferenceCacheStore::load`].
#[derive(Debug, Clone, PartialEq)]
pub enum LoadResult {
    Loaded(ReferenceCache),
    Missing,
    /// File existed but was unusable (schema mismatch, corrupt, empty); it
    /// has been removed and the caller should refetch.
    Discarded(String),
}

/// What a successful [`ReferenceCacheStore::store`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreReport {
    /// Keys that are new or whose content hash changed (now stamped `now_unix`).
    pub changed: Vec<String>,
    /// Keys that were present before and are gone now.
    pub removed: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("cache JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cache payload must be a non-empty JSON object of non-null entries")]
    BadShape,
    #[error("cache schema version {found} does not match expected {expected}")]
    SchemaMismatch { found: u32, expected: u32 },
    #[error("cache I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Single-writer reference cache for one `<provider>/<name>` pair.
pub struct ReferenceCacheStore {
    path: PathBuf,
    last: Option<ReferenceCache>,
    last_mono: Option<Instant>,
    #[cfg(test)]
    fail_next_write: bool,
}

impl ReferenceCacheStore {
    /// `path = <storage_dir>/cache/<provider>/<name>.json`.
    #[must_use]
    pub fn new(storage_dir: &Path, provider: Transport, name: &str) -> Self {
        let path = storage_dir
            .join("cache")
            .join(provider.to_string())
            .join(format!("{name}.json"));
        Self {
            path,
            last: None,
            last_mono: None,
            #[cfg(test)]
            fail_next_write: false,
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the on-disk cache. Unusable files are removed and reported as
    /// [`LoadResult::Discarded`]; a valid file starts this session's TTL
    /// clock at `now_mono`.
    pub fn load(&mut self, now_mono: Instant) -> LoadResult {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return LoadResult::Missing,
            Err(err) => {
                let _ = std::fs::remove_file(&self.path);
                self.last = None;
                self.last_mono = None;
                return LoadResult::Discarded(format!("read failed: {err}"));
            }
        };
        match parse_envelope(&bytes) {
            Ok(cache) => {
                self.last = Some(cache.clone());
                self.last_mono = Some(now_mono);
                LoadResult::Loaded(cache)
            }
            Err(err) => {
                let _ = std::fs::remove_file(&self.path);
                self.last = None;
                self.last_mono = None;
                LoadResult::Discarded(err.to_string())
            }
        }
    }

    /// Is the cache due for refresh? Monotonic only: never consults the wall
    /// clock, so an NTP step cannot make the cache due or fresh early.
    #[must_use]
    pub fn is_due(&self, now_mono: Instant, ttl: Duration) -> bool {
        self.last_mono
            .is_none_or(|last| is_expired(now_mono, last, ttl))
    }

    #[must_use]
    pub fn current(&self) -> Option<&ReferenceCache> {
        self.last.as_ref()
    }

    /// Validate and atomically store a complete raw payload (a non-empty
    /// JSON object of entries). Refuses empty, malformed or non-object
    /// payloads, leaving the previous cache untouched.
    ///
    /// # Errors
    /// Returns [`CacheError`] when the payload is invalid or the write fails.
    pub fn store(
        &mut self,
        payload: &[u8],
        now_unix: u64,
        now_mono: Instant,
    ) -> Result<StoreReport, CacheError> {
        let entries = parse_entries(payload)?;
        let (changed_at, changed, removed) =
            compute_changed_at(&entries, self.last.as_ref(), now_unix);
        let envelope = ReferenceCache {
            schema_version: SCHEMA_VERSION,
            saved_at_unix: now_unix,
            entries,
            changed_at,
        };
        #[cfg(test)]
        if self.fail_next_write {
            self.fail_next_write = false;
            return Err(CacheError::Io {
                path: self.path.clone(),
                source: std::io::Error::other("injected write failure"),
            });
        }
        self.commit(&envelope)?;
        self.last = Some(envelope);
        self.last_mono = Some(now_mono);
        Ok(StoreReport { changed, removed })
    }

    /// Convenience: serialize an in-memory entries map and [`store`](Self::store) it.
    ///
    /// # Errors
    /// Returns [`CacheError`] when the payload is invalid or the write fails.
    pub fn store_entries(
        &mut self,
        entries: &BTreeMap<String, Value>,
        now_unix: u64,
        now_mono: Instant,
    ) -> Result<StoreReport, CacheError> {
        let payload = serde_json::to_vec(entries)?;
        self.store(&payload, now_unix, now_mono)
    }

    fn commit(&self, envelope: &ReferenceCache) -> Result<(), CacheError> {
        let bytes = serde_json::to_vec(envelope)?;
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).map_err(|source| CacheError::Io {
            path: dir.to_path_buf(),
            source,
        })?;

        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cache");
        let tmp = dir.join(format!(
            ".{file_name}.tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));

        let result = (|| -> Result<(), CacheError> {
            let mut file = std::fs::File::create(&tmp).map_err(|source| CacheError::Io {
                path: tmp.clone(),
                source,
            })?;
            file.write_all(&bytes).map_err(|source| CacheError::Io {
                path: tmp.clone(),
                source,
            })?;
            file.sync_all().map_err(|source| CacheError::Io {
                path: tmp.clone(),
                source,
            })?;
            drop(file);
            // Read back before the swap: catches partial/truncated writes.
            let written = std::fs::read(&tmp).map_err(|source| CacheError::Io {
                path: tmp.clone(),
                source,
            })?;
            parse_envelope(&written)?;
            std::fs::rename(&tmp, &self.path).map_err(|source| CacheError::Io {
                path: self.path.clone(),
                source,
            })
        })();

        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

fn parse_entries(payload: &[u8]) -> Result<BTreeMap<String, Value>, CacheError> {
    let value: Value = serde_json::from_slice(payload)?;
    let Value::Object(map) = value else {
        return Err(CacheError::BadShape);
    };
    if map.is_empty() || map.values().any(Value::is_null) {
        return Err(CacheError::BadShape);
    }
    Ok(map.into_iter().collect())
}

fn parse_envelope(bytes: &[u8]) -> Result<ReferenceCache, CacheError> {
    let cache: ReferenceCache = serde_json::from_slice(bytes)?;
    if cache.schema_version != SCHEMA_VERSION {
        return Err(CacheError::SchemaMismatch {
            found: cache.schema_version,
            expected: SCHEMA_VERSION,
        });
    }
    if cache.entries.is_empty() || cache.entries.values().any(Value::is_null) {
        return Err(CacheError::BadShape);
    }
    Ok(cache)
}

/// FNV-1a 64 over canonical JSON (change detection only, not cryptographic).
fn entry_hash(value: &Value) -> u64 {
    let canonical = value.to_string();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn compute_changed_at(
    entries: &BTreeMap<String, Value>,
    previous: Option<&ReferenceCache>,
    now_unix: u64,
) -> (BTreeMap<String, u64>, Vec<String>, Vec<String>) {
    let mut changed_at = BTreeMap::new();
    let mut changed = Vec::new();
    for (key, value) in entries {
        let hash = entry_hash(value);
        let prior = previous.and_then(|prev| {
            let old = prev.entries.get(key)?;
            Some((
                entry_hash(old),
                prev.changed_at.get(key).copied().unwrap_or(now_unix),
            ))
        });
        match prior {
            Some((old_hash, old_ts)) if old_hash == hash => {
                changed_at.insert(key.clone(), old_ts);
            }
            _ => {
                changed_at.insert(key.clone(), now_unix);
                changed.push(key.clone());
            }
        }
    }
    let removed = previous.map_or_else(Vec::new, |prev| {
        prev.entries
            .keys()
            .filter(|k| !entries.contains_key(*k))
            .cloned()
            .collect()
    });
    (changed_at, changed, removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::clock::{ClockGate, ClockTick, TimeSource};
    use proptest::prelude::*;
    use std::sync::atomic::AtomicU32;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_storage() -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "paper-eta-cache-tests-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entries_json(pairs: &[(&str, u32)]) -> Vec<u8> {
        let map: BTreeMap<String, Value> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::from(*v)))
            .collect();
        serde_json::to_vec(&map).unwrap()
    }

    #[test]
    fn path_layout_is_cache_provider_name() {
        let dir = temp_storage();
        let store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
        assert_eq!(
            store.path(),
            dir.join("cache").join("kmb").join("routes.json")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_then_store_then_reload() {
        let dir = temp_storage();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Nlb, "routes");
        let t0 = Instant::now();
        assert_eq!(store.load(t0), LoadResult::Missing);
        assert!(store.is_due(t0, DEFAULT_CACHE_TTL));

        let report = store
            .store(&entries_json(&[("r1", 1), ("r2", 2)]), 1_000, t0)
            .unwrap();
        assert_eq!(report.changed, vec!["r1".to_owned(), "r2".to_owned()]);
        assert_eq!(report.removed.len(), 0);
        assert!(!store.is_due(t0 + Duration::from_secs(10), DEFAULT_CACHE_TTL));

        // fresh process: loads from disk, starts TTL clock at load
        let mut reloaded = ReferenceCacheStore::new(&dir, Transport::Nlb, "routes");
        let t1 = t0 + Duration::from_secs(500);
        let LoadResult::Loaded(cache) = reloaded.load(t1) else {
            panic!("expected Loaded");
        };
        assert_eq!(cache.schema_version, SCHEMA_VERSION);
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.changed_at.get("r1"), Some(&1_000));
        assert!(!reloaded.is_due(t1 + Duration::from_secs(100), DEFAULT_CACHE_TTL));
        assert!(reloaded.is_due(t1 + DEFAULT_CACHE_TTL, DEFAULT_CACHE_TTL));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_mismatch_and_corruption_are_discarded() {
        let dir = temp_storage();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
        let t0 = Instant::now();
        store.store(&entries_json(&[("r1", 1)]), 1_000, t0).unwrap();

        // schema version mismatch → discard + file removed
        let path = store.path().to_path_buf();
        let mut envelope: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        envelope["schema_version"] = Value::from(999);
        std::fs::write(&path, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
        assert!(matches!(store.load(t0), LoadResult::Discarded(msg) if msg.contains("999")));
        assert!(!path.exists());
        assert!(store.current().is_none());

        // corrupt bytes → discard
        std::fs::write(&path, b"{not json").unwrap();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
        assert!(matches!(store.load(t0), LoadResult::Discarded(_)));
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validated_swap_refuses_bad_payloads_and_keeps_good_cache() {
        let dir = temp_storage();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Ctb, "routes");
        let t0 = Instant::now();
        store.store(&entries_json(&[("r1", 1)]), 1_000, t0).unwrap();
        let good = std::fs::read(store.path()).unwrap();

        for bad in [
            b"".as_slice(),
            b"{}",
            b"[]",
            b"null",
            b"{\"a\":null}",
            b"{truncated",
            b"{\"a\":1} trailing",
            &[0x00, 0xff],
        ] {
            assert!(store.store(bad, 2_000, t0).is_err(), "accepted {bad:?}");
            assert_eq!(std::fs::read(store.path()).unwrap(), good);
            assert_eq!(store.current().unwrap().entries.len(), 1);
            assert_eq!(store.current().unwrap().saved_at_unix, 1_000);
        }

        // injected IO failure: old file survives, state unchanged
        store.fail_next_write = true;
        assert!(store.store(&entries_json(&[("r2", 2)]), 3_000, t0).is_err());
        assert_eq!(std::fs::read(store.path()).unwrap(), good);
        assert_eq!(store.current().unwrap().saved_at_unix, 1_000);

        // no stray temp files left behind
        let dir_entries: Vec<_> = std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(dir_entries, vec![std::ffi::OsString::from("routes.json")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_at_tracks_only_content_changes() {
        let dir = temp_storage();
        let mut store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
        let t0 = Instant::now();
        store
            .store(&entries_json(&[("r1", 1), ("r2", 2)]), 100, t0)
            .unwrap();
        // same content later: nothing changed, timestamps kept
        let report = store
            .store(&entries_json(&[("r1", 1), ("r2", 2)]), 200, t0)
            .unwrap();
        assert_eq!(report.changed.len(), 0);
        assert_eq!(report.removed.len(), 0);
        assert_eq!(store.current().unwrap().changed_at["r1"], 100);

        // r1 changes, r3 appears, r2 removed
        let report = store
            .store(&entries_json(&[("r1", 9), ("r3", 3)]), 300, t0)
            .unwrap();
        assert_eq!(report.changed, vec!["r1".to_owned(), "r3".to_owned()]);
        assert_eq!(report.removed, vec!["r2".to_owned()]);
        let cache = store.current().unwrap();
        assert_eq!(cache.changed_at.get("r1"), Some(&300));
        assert_eq!(cache.changed_at.get("r3"), Some(&300));
        assert_eq!(cache.changed_at.get("r2"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ttl_overrides_honored_with_min_interval_floor() {
        let mut config = CacheConfig::default();
        // default: 30 days
        assert_eq!(cache_ttl(Transport::Kmb, &config), DEFAULT_CACHE_TTL);
        // override above the floor is honored
        config.ttl_overrides.insert("kmb".into(), 3_600);
        assert_eq!(
            cache_ttl(Transport::Kmb, &config),
            Duration::from_secs(3_600)
        );
        // override below KMB's 300s minimum is floored
        config.ttl_overrides.insert("kmb".into(), 5);
        assert_eq!(cache_ttl(Transport::Kmb, &config), Duration::from_secs(300));
        // override for another provider does not leak
        assert_eq!(cache_ttl(Transport::Nlb, &config), DEFAULT_CACHE_TTL);
        config.ttl_overrides.insert("nlb".into(), 1);
        assert_eq!(cache_ttl(Transport::Nlb, &config), Duration::from_secs(30));
        // contract table exposed
        for provider in Transport::ALL {
            assert_eq!(min_fetch_interval(*provider), provider.min_fetch_interval());
        }
    }

    #[test]
    fn fetch_dedupe_uses_monotonic_min_interval() {
        let t0 = Instant::now();
        let interval = min_fetch_interval(Transport::Nlb);
        assert!(is_fetch_due(None, t0, interval));
        assert!(!is_fetch_due(
            Some(t0),
            t0 + Duration::from_secs(29),
            interval
        ));
        assert!(is_fetch_due(
            Some(t0),
            t0 + Duration::from_secs(30),
            interval
        ));
        // going backwards (never happens with Instant) is not due
        assert!(!is_fetch_due(
            Some(t0),
            t0.checked_sub(Duration::from_secs(10)).unwrap(),
            interval
        ));
    }

    #[test]
    fn wall_clock_jump_does_not_change_cache_due_state() {
        let t0 = Instant::now();
        let mut store = ReferenceCacheStore::new(Path::new("unused"), Transport::Kmb, "routes");
        store.last_mono = Some(t0);
        let ttl = Duration::from_secs(60);
        let clock = crate::provider::clock::ManualClock::new(
            UNIX_EPOCH + Duration::from_hours(500_000),
            t0,
        );
        let mut gate = ClockGate::new();
        let _ = gate.poll(&clock);
        assert!(!store.is_due(clock.monotonic_now(), ttl));
        // wall clock steps back to 1970; mono advances 20s: still not due
        clock.set_wall(UNIX_EPOCH + Duration::from_secs(60));
        clock.advance_mono(Duration::from_secs(20));
        assert_eq!(gate.poll(&clock), ClockTick::Unsane);
        assert!(!store.is_due(clock.monotonic_now(), ttl));
        // wall clock steps forward a year; mono advances 40s more: due by mono only
        clock.set_wall(UNIX_EPOCH + Duration::from_secs(2_000_000_000));
        clock.advance_mono(Duration::from_secs(40));
        assert_eq!(gate.poll(&clock), ClockTick::Resync);
        assert!(store.is_due(clock.monotonic_now(), ttl));
    }

    #[test]
    fn expired_manual_clock_cannot_revive_cache() {
        let clock = crate::provider::clock::ManualClock::new(
            UNIX_EPOCH + Duration::from_hours(500_000),
            Instant::now(),
        );
        let t0 = clock.monotonic_now();
        let mut store = ReferenceCacheStore::new(Path::new("unused"), Transport::Kmb, "routes");
        store.last_mono = Some(t0);
        let ttl = Duration::from_secs(60);
        clock.advance_mono(Duration::from_secs(60));
        assert!(store.is_due(clock.monotonic_now(), ttl));
        // wall clock jumps backward: still due
        clock.set_wall(UNIX_EPOCH + Duration::from_secs(1_000));
        assert!(store.is_due(clock.monotonic_now(), ttl));
        // advance monotonic further: still due
        clock.advance_mono(Duration::from_secs(10));
        assert!(store.is_due(clock.monotonic_now(), ttl));
    }

    /// One step of the cache-swap model proptest.
    #[derive(Debug, Clone)]
    enum CacheOp {
        Good(BTreeMap<String, u32>),
        Corrupt(Vec<u8>),
        Empty,
        WrongShape,
        IoError,
    }

    fn cache_op_strategy() -> impl Strategy<Value = CacheOp> {
        prop_oneof![
            5 => prop::collection::btree_map("[a-z][0-9]", 1u32..1000, 1..=4).prop_map(CacheOp::Good),
            2 => prop::collection::vec(any::<u8>(), 0..32).prop_map(|mut bytes| {
                bytes.insert(0, 0); // leading NUL is never valid JSON
                CacheOp::Corrupt(bytes)
            }),
            1 => Just(CacheOp::Empty),
            1 => Just(CacheOp::WrongShape),
            1 => Just(CacheOp::IoError),
        ]
    }

    proptest! {
        // Plan T1.2: no sequence of upstream failures/corrupt payloads ever
        // replaces a good cache.
        #[test]
        fn no_failure_sequence_replaces_good_cache(ops in prop::collection::vec(cache_op_strategy(), 1..40)) {
            let dir = temp_storage();
            let mut store = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
            let t0 = Instant::now();
            let mut model: BTreeMap<String, Value> = BTreeMap::new();
            let mut model_changed: BTreeMap<String, u64> = BTreeMap::new();
            let mut now: u64 = 1_000;
            let mut disk_snapshot: Option<Vec<u8>> = None;

            for op in ops {
                now += 10;
                let before = disk_snapshot.clone();
                match op {
                    CacheOp::Good(pairs) => {
                        let payload: BTreeMap<String, Value> = pairs
                            .iter()
                            .map(|(k, v)| (k.clone(), Value::from(*v)))
                            .collect();
                        let bytes = serde_json::to_vec(&payload).unwrap();
                        let report = store.store(&bytes, now, t0).unwrap();
                        let mut expected_changed = Vec::new();
                        let mut expected_removed = Vec::new();
                        for key in model.keys() {
                            if !payload.contains_key(key) {
                                expected_removed.push(key.clone());
                            }
                        }
                        for (key, value) in &payload {
                            let old_hash = model.get(key).map(entry_hash);
                            if old_hash != Some(entry_hash(value)) {
                                expected_changed.push(key.clone());
                                model_changed.insert(key.clone(), now);
                            }
                        }
                        prop_assert_eq!(&report.changed, &expected_changed);
                        prop_assert_eq!(&report.removed, &expected_removed);
                        for removed in &expected_removed {
                            model_changed.remove(removed);
                        }
                        model = payload;
                        let current = store.current().unwrap();
                        prop_assert_eq!(&current.entries, &model);
                        prop_assert_eq!(&current.changed_at, &model_changed);
                        disk_snapshot = Some(std::fs::read(store.path()).unwrap());
                    }
                    CacheOp::Corrupt(mut bytes) => {
                        prop_assert!(store.store(&bytes, now, t0).is_err());
                        prop_assert_eq!(&std::fs::read(store.path()).ok(), &before);
                        bytes.clear();
                    }
                    CacheOp::Empty => {
                        let empty: &[u8] = b"{}";
                        prop_assert!(store.store(empty, now, t0).is_err());
                        prop_assert_eq!(&std::fs::read(store.path()).ok(), &before);
                    }
                    CacheOp::WrongShape => {
                        prop_assert!(store.store(b"[1,2,3]", now, t0).is_err());
                        prop_assert_eq!(&std::fs::read(store.path()).ok(), &before);
                    }
                    CacheOp::IoError => {
                        store.fail_next_write = true;
                        prop_assert!(store.store(&entries_json(&[("zz", 1)]), now, t0).is_err());
                        prop_assert_eq!(&std::fs::read(store.path()).ok(), &before);
                    }
                }
                // invariant: if a good cache exists on disk, a fresh load sees exactly it
                if let Some(snapshot) = &disk_snapshot {
                    prop_assert_eq!(&std::fs::read(store.path()).unwrap(), snapshot);
                    let mut fresh = ReferenceCacheStore::new(&dir, Transport::Kmb, "routes");
                    match fresh.load(t0) {
                        LoadResult::Loaded(cache) => prop_assert_eq!(&cache.entries, &model),
                        other => prop_assert!(false, "unexpected load result {other:?}"),
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Plan T1.2: TTL/expiry computed from monotonic Instant never goes
        // backwards when the wall clock jumps arbitrarily.
        #[test]
        fn ttl_never_goes_backwards_on_wall_jumps(
            ttl_secs in 1u64..86_400,
            steps in prop::collection::vec((0u64..3_600, -10_000_000i64..10_000_000), 1..20),
        ) {
            let clock = crate::provider::clock::ManualClock::new(
                UNIX_EPOCH + Duration::from_hours(500_000),
                Instant::now(),
            );
            let fetched = clock.monotonic_now();
            let mut store = ReferenceCacheStore::new(Path::new("unused"), Transport::Ctb, "routes");
            store.last_mono = Some(fetched);
            let ttl = Duration::from_secs(ttl_secs);
            let mut ever_due = false;
            let mut wall_secs: i64 = 1_800_000_000;
            for (mono_step, wall_jump) in steps {
                clock.advance_mono(Duration::from_secs(mono_step));
                wall_secs = wall_secs.saturating_add(wall_jump);
                clock.set_wall(UNIX_EPOCH + Duration::from_secs(u64::try_from(wall_secs.max(0)).unwrap_or(0)));
                let now = clock.monotonic_now();
                let due = store.is_due(now, ttl);
                let dedupe_due = is_fetch_due(Some(fetched), now, ttl);
                prop_assert_eq!(due, dedupe_due);
                prop_assert_eq!(due, now.saturating_duration_since(fetched) >= ttl);
                if ever_due {
                    prop_assert!(due, "TTL regressed from due back to fresh");
                }
                ever_due |= due;
            }
        }
    }

    // Keep the unused import warning-free in cfg(test) builds that don't use it.
    #[test]
    fn manual_clock_is_a_time_source() {
        let clock =
            crate::provider::clock::ManualClock::new(SystemTime::UNIX_EPOCH, Instant::now());
        assert_eq!(clock.system_now(), SystemTime::UNIX_EPOCH);
    }
}
