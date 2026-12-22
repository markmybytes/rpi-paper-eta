//! Clock sanity + staleness rules (T1.4, spec §7).
//!
//! Zero W has no RTC: the wall clock can start in 1970 and NTP can step it at
//! any moment. Rules encoded here:
//!
//! - [`wall_clock_sane`] / [`ClockGate`]: scheduler and providers stay idle
//!   until the wall clock year is > 2025; the first sane observation (boot
//!   sync) and any detected wall-clock jump yield [`ClockTick::Resync`], so
//!   the first refresh fires on sync, not on a cron match.
//! - TTL/cadence/expiry math uses monotonic [`Instant`] ([`is_expired`]);
//!   wall clock is for display and for comparing against in-band upstream
//!   timestamps ([`in_band_age`], [`classify_age`]).
//! - [`clamp_minutes`]: negative ETA remainders mean "arriving" (0).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Wall-clock vs monotonic drift above which an observation counts as a
/// jump (NTP step). Normal slew is orders of magnitude smaller.
pub const JUMP_TOLERANCE: Duration = Duration::from_secs(2);

/// Civil year (UTC, proleptic Gregorian) of a unix timestamp.
#[must_use]
pub fn civil_year(unix_secs: i64) -> i64 {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = mp + if mp < 10 { 3 } else { -9 };
    yoe + era * 400 + i64::from(month <= 2)
}

/// Signed seconds since the unix epoch; pre-epoch times are negative.
fn unix_secs_signed(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_secs())
            .unwrap_or(i64::MAX)
            .saturating_neg(),
    }
}

/// Spec §7 clock sanity: wall clock is sane when its year is > 2025.
#[must_use]
pub fn wall_clock_sane(system_now: SystemTime) -> bool {
    civil_year(unix_secs_signed(system_now)) > 2025
}

/// Injected time source so tests can simulate NTP steps. Production uses
/// [`SystemClock`]; nothing in this module calls `SystemTime::now` directly.
pub trait TimeSource: Send + Sync {
    fn system_now(&self) -> SystemTime;
    fn monotonic_now(&self) -> Instant;
}

/// Real clocks.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl TimeSource for SystemClock {
    fn system_now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }
}

/// Decision the scheduler takes on each clock observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockTick {
    /// Wall clock not sane yet: stay idle, do not fetch, do not render.
    Unsane,
    /// Clock just became sane or jumped: refresh now, ignoring cron match.
    Resync,
    /// Clock sane and steady: normal cron matching.
    Steady,
}

/// Clock sanity gate with jump detection (spec §7).
#[derive(Debug, Clone, Default)]
pub struct ClockGate {
    sane: bool,
    last: Option<(SystemTime, Instant)>,
}

impl ClockGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the current readings and get the scheduler decision.
    pub fn observe(&mut self, system_now: SystemTime, monotonic_now: Instant) -> ClockTick {
        let sane = wall_clock_sane(system_now);
        let previous = self.last.replace((system_now, monotonic_now));
        let tick = match (self.sane, sane) {
            (_, false) => ClockTick::Unsane,
            (false, true) => ClockTick::Resync,
            (true, true) => match previous {
                Some((prev_wall, prev_mono))
                    if is_jump(prev_wall, prev_mono, system_now, monotonic_now) =>
                {
                    ClockTick::Resync
                }
                _ => ClockTick::Steady,
            },
        };
        self.sane = sane;
        tick
    }

    /// Poll an injected time source.
    pub fn poll(&mut self, clock: &dyn TimeSource) -> ClockTick {
        self.observe(clock.system_now(), clock.monotonic_now())
    }

    #[must_use]
    pub fn is_sane(&self) -> bool {
        self.sane
    }
}

fn is_jump(prev_wall: SystemTime, prev_mono: Instant, wall: SystemTime, mono: Instant) -> bool {
    let wall_delta: i128 = match wall.duration_since(prev_wall) {
        Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
    };
    let mono_delta =
        i128::try_from(mono.saturating_duration_since(prev_mono).as_nanos()).unwrap_or(i128::MAX);
    let tolerance = i128::try_from(JUMP_TOLERANCE.as_nanos()).unwrap_or(i128::MAX);
    (wall_delta - mono_delta).abs() > tolerance
}

/// Monotonic expiry check (spec §7): never consults the wall clock, so an
/// NTP jump can neither expire nor un-expire anything.
#[must_use]
pub fn is_expired(now: Instant, since: Instant, ttl: Duration) -> bool {
    now.saturating_duration_since(since) >= ttl
}

/// Age of an in-band upstream timestamp (`generated_timestamp`) relative to
/// the wall clock. Wall clock is used only because the upstream stamp is
/// wall time; a frozen stamp ages instead of erroring.
#[must_use]
pub fn in_band_age(generated_at: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(generated_at).unwrap_or_default()
}

/// Data-age class (spec §7): `Fresh` within one cadence, `Stale` up to 3×
/// cadence (`~` badge), `Expired` past 3× (full-screen-error territory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    Stale,
    Expired,
}

/// Classify data age against the provider cadence. A stale or expired
/// classification is a flag, never an error.
#[must_use]
pub fn classify_age(age: Duration, cadence: Duration) -> Freshness {
    if age > cadence.saturating_mul(3) {
        Freshness::Expired
    } else if age > cadence {
        Freshness::Stale
    } else {
        Freshness::Fresh
    }
}

/// Spec §7 clamp-negative rule: an ETA remainder below zero means "arriving".
#[must_use]
pub fn clamp_minutes(minutes: i64) -> u32 {
    u32::try_from(minutes.max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
pub(crate) struct ManualClock {
    wall: std::sync::Mutex<SystemTime>,
    mono: std::sync::Mutex<Instant>,
}

#[cfg(test)]
impl ManualClock {
    pub(crate) fn new(wall: SystemTime, mono: Instant) -> Self {
        Self {
            wall: std::sync::Mutex::new(wall),
            mono: std::sync::Mutex::new(mono),
        }
    }

    pub(crate) fn set_wall(&self, wall: SystemTime) {
        *self.wall.lock().unwrap() = wall;
    }

    pub(crate) fn advance_mono(&self, delta: Duration) {
        let mut mono = self.mono.lock().unwrap();
        *mono += delta;
    }
}

#[cfg(test)]
impl TimeSource for ManualClock {
    fn system_now(&self) -> SystemTime {
        *self.wall.lock().unwrap()
    }

    fn monotonic_now(&self) -> Instant {
        *self.mono.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn unix(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn civil_year_known_dates() {
        assert_eq!(civil_year(0), 1970);
        assert_eq!(civil_year(1_767_225_599), 2025); // 2025-12-31T23:59:59Z
        assert_eq!(civil_year(1_767_225_600), 2026); // 2026-01-01T00:00:00Z
        assert_eq!(civil_year(1_709_164_800), 2024); // 2024-02-29
        assert_eq!(civil_year(4_102_444_800), 2100); // 2100-01-01
    }

    #[test]
    fn wall_clock_sane_requires_year_above_2025() {
        assert!(!wall_clock_sane(UNIX_EPOCH));
        assert!(!wall_clock_sane(unix(1_767_225_599)));
        assert!(wall_clock_sane(unix(1_767_225_600)));
        assert!(wall_clock_sane(unix(4_102_444_800)));
        // pre-epoch time is never sane
        assert!(!wall_clock_sane(UNIX_EPOCH - Duration::from_secs(10)));
    }

    #[test]
    fn gate_idles_until_sane_then_resyncs() {
        let mut gate = ClockGate::new();
        let mono = Instant::now();
        let unsane = unix(1_000_000);
        let sane = unix(1_767_225_600);
        assert_eq!(gate.observe(unsane, mono), ClockTick::Unsane);
        assert!(!gate.is_sane());
        assert_eq!(
            gate.observe(unsane, mono + Duration::from_secs(5)),
            ClockTick::Unsane
        );
        // NTP sync: first sane observation fires a refresh immediately
        assert_eq!(
            gate.observe(sane, mono + Duration::from_secs(10)),
            ClockTick::Resync
        );
        assert!(gate.is_sane());
        // steady afterwards: cron matching decides
        assert_eq!(
            gate.observe(
                sane + Duration::from_secs(60),
                mono + Duration::from_secs(70)
            ),
            ClockTick::Steady
        );
    }

    #[test]
    fn gate_detects_forward_and_backward_jumps() {
        let mut gate = ClockGate::new();
        let mono = Instant::now();
        let t0 = unix(1_800_000_000);
        assert_eq!(gate.observe(t0, mono), ClockTick::Resync);
        // forward NTP step of one hour
        assert_eq!(
            gate.observe(
                t0 + Duration::from_secs(3600),
                mono + Duration::from_secs(5)
            ),
            ClockTick::Resync
        );
        // steady again after re-baseline
        assert_eq!(
            gate.observe(t0 + Duration::from_mins(61), mono + Duration::from_secs(65)),
            ClockTick::Steady
        );
        // backward step of ten minutes
        assert_eq!(
            gate.observe(t0 + Duration::from_mins(51), mono + Duration::from_secs(70)),
            ClockTick::Resync
        );
        // small drift within tolerance is not a jump
        assert_eq!(
            gate.observe(
                t0 + Duration::from_secs(3061),
                mono + Duration::from_secs(71)
            ),
            ClockTick::Steady
        );
    }

    #[test]
    fn gate_returns_to_idle_when_clock_steps_before_2026() {
        let mut gate = ClockGate::new();
        let mono = Instant::now();
        assert_eq!(gate.observe(unix(1_800_000_000), mono), ClockTick::Resync);
        assert_eq!(
            gate.observe(unix(1_000_000), mono + Duration::from_secs(5)),
            ClockTick::Unsane
        );
        assert!(!gate.is_sane());
        assert_eq!(
            gate.observe(unix(1_800_000_000), mono + Duration::from_secs(10)),
            ClockTick::Resync
        );
    }

    #[test]
    fn gate_polls_injected_time_source() {
        let clock = ManualClock::new(unix(1_000_000), Instant::now());
        let mut gate = ClockGate::new();
        assert_eq!(gate.poll(&clock), ClockTick::Unsane);
        clock.set_wall(unix(1_800_000_000));
        clock.advance_mono(Duration::from_secs(3));
        assert_eq!(gate.poll(&clock), ClockTick::Resync);
        clock.advance_mono(Duration::from_secs(3));
        clock.set_wall(unix(1_800_000_003));
        assert_eq!(gate.poll(&clock), ClockTick::Steady);
    }

    #[test]
    fn clamp_minutes_maps_negative_to_arriving() {
        assert_eq!(clamp_minutes(-5), 0);
        assert_eq!(clamp_minutes(-1), 0);
        assert_eq!(clamp_minutes(0), 0);
        assert_eq!(clamp_minutes(7), 7);
        assert_eq!(clamp_minutes(i64::MIN), 0);
        assert_eq!(clamp_minutes(i64::MAX), u32::MAX);
    }

    #[test]
    fn frozen_generated_timestamp_goes_stale_not_error() {
        let cadence = Duration::from_secs(60);
        let generated = unix(1_800_000_000);
        // upstream stamp frozen while the clock advances
        assert_eq!(
            classify_age(in_band_age(generated, generated), cadence),
            Freshness::Fresh
        );
        assert_eq!(
            classify_age(
                in_band_age(generated, generated + Duration::from_secs(60)),
                cadence
            ),
            Freshness::Fresh
        );
        assert_eq!(
            classify_age(
                in_band_age(generated, generated + Duration::from_secs(120)),
                cadence
            ),
            Freshness::Stale
        );
        assert_eq!(
            classify_age(
                in_band_age(generated, generated + Duration::from_secs(180)),
                cadence
            ),
            Freshness::Stale
        );
        assert_eq!(
            classify_age(
                in_band_age(generated, generated + Duration::from_secs(181)),
                cadence
            ),
            Freshness::Expired
        );
        assert_eq!(
            classify_age(
                in_band_age(generated, generated + Duration::from_secs(600)),
                cadence
            ),
            Freshness::Expired
        );
        // upstream timestamp ahead of local clock: age saturates to zero, fresh
        assert_eq!(
            in_band_age(generated + Duration::from_secs(30), generated),
            Duration::ZERO
        );
    }

    #[test]
    fn monotonic_expiry_ignores_wall_jumps() {
        let clock = ManualClock::new(unix(1_800_000_000), Instant::now());
        let mut gate = ClockGate::new();
        let _ = gate.poll(&clock);
        let fetched = clock.monotonic_now();
        let ttl = Duration::from_secs(60);
        assert!(!is_expired(clock.monotonic_now(), fetched, ttl));
        // wall clock jumps back a year, mono advances 30s: still not expired
        clock.set_wall(unix(1_000_000_000));
        clock.advance_mono(Duration::from_secs(30));
        assert!(!is_expired(clock.monotonic_now(), fetched, ttl));
        // wall clock jumps forward a year, mono advances 30s more: expired by mono only
        clock.set_wall(unix(2_000_000_000));
        clock.advance_mono(Duration::from_secs(30));
        assert!(is_expired(clock.monotonic_now(), fetched, ttl));
        // mono going backwards relative to `since` is not an expiry
        assert!(!is_expired(fetched, fetched + Duration::from_secs(10), ttl));
    }

    proptest! {
        #[test]
        fn monotonic_expiry_never_regresses_under_wall_jumps(
            ttl_secs in 1u64..86_400,
            steps in prop::collection::vec((0u64..3_600, -10_000_000i64..10_000_000), 1..20),
        ) {
            let base = Instant::now();
            let fetched = base;
            let ttl = Duration::from_secs(ttl_secs);
            let mut mono = base;
            let mut wall_secs: i64 = 1_800_000_000;
            let mut ever_expired = false;
            for (mono_step, wall_jump) in steps {
                mono += Duration::from_secs(mono_step);
                wall_secs = wall_secs.saturating_add(wall_jump);
                let _wall = UNIX_EPOCH + Duration::from_secs(u64::try_from(wall_secs.max(0)).unwrap_or(0));
                let expired = is_expired(mono, fetched, ttl);
                prop_assert_eq!(expired, mono.saturating_duration_since(fetched) >= ttl);
                if ever_expired {
                    prop_assert!(expired, "expiry regressed from true to false");
                }
                ever_expired |= expired;
            }
        }
    }
}
