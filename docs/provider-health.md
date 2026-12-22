# Provider health

The provider layer surfaces a three-state health machine per provider
(spec §7), visible in the web status page and (aggregated) in the panel
status strip. State lives in `src/provider/transport.rs::HealthFsm`; this
page is the prose contract.

## States

| state | meaning | entered when |
|---|---|---|
| Healthy | last fetch succeeded | first success after any failure run |
| Degraded | failing but recoverable | first failed attempt after Healthy |
| Down | feed presumed broken | 3 consecutive failed attempts |

A failure is a transport error (HTTP 5xx/429/network) or an unparseable
payload. "Provider down" alone never bypasses the last-frame staleness
grace (spec §7 precedence rule) — the panel keeps stale values with the
stale badge until age > 3× cadence.

## Retry policy

- Max 3 attempts per fetch; backoff 500ms·2^(n-1) (bounded, never forever).
- Retryable: HTTP 5xx, 429, network errors.
- Permanent (fail fast): other 4xx, fixture errors.

## Minimum fetch intervals (`contracts::Transport::min_fetch_interval`)

| provider | seconds | note |
|---|---|---|
| NLB | 30 | |
| MarDep | 300 | |
| MTR heavy / LRT / bus | 10 | MTR bus upstream is known-broken; health-down surfaces it |
| KMB | 300 | |
| CTB | 45 | |
| GMB | 60 | behavior-default |

Config `[cache] ttl_overrides` may raise TTLs but never below the floor.

## Age classification (staleness UX, spec §7)

`Fresh` ≤ 1× cadence, `Stale` ≤ 3× (badge, keep last values), `Expired`
> 3× (full-screen error only when nothing was ever fetched this boot;
otherwise the schedule's error path applies). Monotonic `Instant` math
only — wall-clock jumps cannot regress it (`clock.rs`).
