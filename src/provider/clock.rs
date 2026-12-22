//! Clock sanity + staleness rules (T1.4): wall-clock gate (year > 2025),
//! monotonic `Instant` math, re-derive on NTP jump, first refresh on sync.
//! Lane A fills this in.
