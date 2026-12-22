//! Cron picker backing logic (T4.1): the semantic selector composes a plain
//! 5-field cron string **server-side** and validates it through the
//! scheduler's real parser ([`translate_cron_5field`]) — the client is never
//! trusted with the stored value (spec §8: reject at save with a field-level
//! error). Storage is always the 5-field string, verbatim.

use crate::scheduler::{self, SchedulerError};

/// Picker modes, mirroring the redesigned selector (spec §10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CronMode {
    /// `*/N * * * *`
    #[default]
    Minutes,
    /// `M * * * *`
    Hourly,
    /// `M H * * *`
    Daily,
    /// `M H * * dow[,dow…]`
    Weekdays,
    /// Raw 5-field input, validated verbatim.
    Custom,
}

impl CronMode {
    /// Parse the form's `mode` value.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text {
            "hourly" => Self::Hourly,
            "daily" => Self::Daily,
            "weekdays" => Self::Weekdays,
            "custom" => Self::Custom,
            _ => Self::Minutes,
        }
    }
}

/// The raw picker fields as submitted by the form (mode-specific fields are
/// simply absent/empty when unused).
#[derive(Debug, Clone, Default)]
pub struct CronPicker {
    pub mode: CronMode,
    /// `every_n` for [`CronMode::Minutes`].
    pub every_n: Option<u32>,
    /// `at_minute` for [`CronMode::Hourly`].
    pub at_minute: Option<u32>,
    /// Hour for daily/weekdays.
    pub hour: Option<u32>,
    /// Minute for daily/weekdays.
    pub minute: Option<u32>,
    /// Selected weekdays (0 = Sun .. 6 = Sat) for [`CronMode::Weekdays`].
    pub weekdays: Vec<u8>,
    /// Raw expression for [`CronMode::Custom`].
    pub custom: String,
}

/// Compose the picker fields into a candidate 5-field expression.
///
/// # Errors
/// A `String` describing which field is out of range; surfaced as a
/// field-level error on the form (spec §8: validate at save).
pub fn compose(picker: &CronPicker) -> Result<String, String> {
    fn bounded_u32(text: Option<u32>, lo: u32, hi: u32, message: &str) -> Result<u32, String> {
        match text {
            Some(value) if (lo..=hi).contains(&value) => Ok(value),
            _ => Err(message.to_owned()),
        }
    }
    match picker.mode {
        CronMode::Minutes => {
            let n = bounded_u32(picker.every_n, 1, 59, "invalid-n")?;
            Ok(format!("*/{n} * * * *"))
        }
        CronMode::Hourly => {
            let m = bounded_u32(picker.at_minute, 0, 59, "invalid-minute")?;
            Ok(format!("{m} * * * *"))
        }
        CronMode::Daily => {
            let h = bounded_u32(picker.hour, 0, 23, "invalid-time")?;
            let m = bounded_u32(picker.minute, 0, 59, "invalid-time")?;
            Ok(format!("{m} {h} * * *"))
        }
        CronMode::Weekdays => {
            let h = bounded_u32(picker.hour, 0, 23, "invalid-time")?;
            let m = bounded_u32(picker.minute, 0, 59, "invalid-time")?;
            let mut days: Vec<u8> = picker.weekdays.clone();
            days.sort_unstable();
            days.dedup();
            if days.is_empty() {
                return Err(String::from("invalid-time"));
            }
            Ok(format!(
                "{m} {h} * * {}",
                days.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ))
        }
        CronMode::Custom => Ok(picker.custom.trim().to_owned()),
    }
}

/// Validate a 5-field expression through the scheduler's parser (the same
/// code path a tick takes). Returns the expression for storage, verbatim.
///
/// # Errors
/// [`SchedulerError`] message for invalid expressions — rendered with
/// `invalid-cron { $detail }`.
pub fn validate(expr: &str) -> Result<String, String> {
    scheduler::translate_cron_5field(expr).map_err(|err| match err {
        SchedulerError::InvalidDow { message, .. } => format!("day-of-week: {message}"),
        other => other.to_string(),
    })?;
    Ok(expr.to_owned())
}

/// Next fire time as a display string (`YYYY-MM-DD HH:MM`), UTC.
///
/// # Errors
/// Never errors; an invalid expression renders as `None`.
#[must_use]
pub fn next_run(expr: &str) -> Option<String> {
    let next = scheduler::next_fire(expr, std::time::SystemTime::now()).ok()?;
    let dt: chrono::DateTime<chrono::Utc> = next.into();
    Some(dt.format("%Y-%m-%d %H:%M").to_string())
}

/// Reverse-engineer a stored cron into a picker mode + fields for the edit
/// form; anything that does not match a preset stays [`CronMode::Custom`]
/// with the raw string.
#[must_use]
pub fn detect(expr: &str) -> (CronMode, CronPicker) {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let picker = CronPicker {
        mode: CronMode::Custom,
        custom: expr.to_owned(),
        ..CronPicker::default()
    };
    if fields.len() != 5 {
        return (CronMode::Custom, picker);
    }
    let stars = |slice: &[&str]| slice.iter().all(|f| *f == "*");
    let num = |text: &str, lo: u32, hi: u32| -> Option<u32> {
        text.parse::<u32>().ok().filter(|v| (lo..=hi).contains(v))
    };

    // */N * * * *
    if let Some(n) = fields[0].strip_prefix("*/")
        && stars(&fields[1..])
        && let Some(n) = num(n, 1, 59)
    {
        let mut picker = picker;
        picker.mode = CronMode::Minutes;
        picker.every_n = Some(n);
        picker.custom.clear();
        return (CronMode::Minutes, picker);
    }
    // M * * * * / M H * * * / M H * * days
    let minute = num(fields[0], 0, 59);
    let hour = num(fields[1], 0, 23);
    if stars(&fields[1..]) && minute.is_some() {
        let mut picker = picker;
        picker.mode = CronMode::Hourly;
        picker.at_minute = minute;
        picker.custom.clear();
        return (CronMode::Hourly, picker);
    }
    if stars(&fields[2..4])
        && let (Some(m), Some(h)) = (minute, hour)
    {
        if fields[4] == "*" {
            let mut picker = picker;
            picker.mode = CronMode::Daily;
            picker.minute = Some(m);
            picker.hour = Some(h);
            picker.custom.clear();
            return (CronMode::Daily, picker);
        }
        let days: Option<Vec<u8>> = fields[4]
            .split(',')
            .map(|d| d.trim().parse::<u8>().ok().filter(|v| *v <= 6))
            .collect();
        if let Some(days) = days {
            let mut picker = picker;
            picker.mode = CronMode::Weekdays;
            picker.minute = Some(m);
            picker.hour = Some(h);
            picker.weekdays = days;
            picker.custom.clear();
            return (CronMode::Weekdays, picker);
        }
    }
    (CronMode::Custom, picker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(mode: CronMode) -> CronPicker {
        CronPicker {
            mode,
            ..CronPicker::default()
        }
    }

    #[test]
    fn modes_compose_plain_5_field_strings() {
        let mut p = picker(CronMode::Minutes);
        p.every_n = Some(5);
        assert_eq!(compose(&p).unwrap(), "*/5 * * * *");

        let mut p = picker(CronMode::Hourly);
        p.at_minute = Some(30);
        assert_eq!(compose(&p).unwrap(), "30 * * * *");

        let mut p = picker(CronMode::Daily);
        p.hour = Some(7);
        p.minute = Some(15);
        assert_eq!(compose(&p).unwrap(), "15 7 * * *");

        let mut p = picker(CronMode::Weekdays);
        p.hour = Some(8);
        p.minute = Some(0);
        p.weekdays = vec![5, 1, 3];
        assert_eq!(compose(&p).unwrap(), "0 8 * * 1,3,5");

        let mut p = picker(CronMode::Custom);
        p.custom = "0 9 * * mon-fri".into();
        assert_eq!(compose(&p).unwrap(), "0 9 * * mon-fri");
    }

    #[test]
    fn out_of_range_fields_are_named_errors() {
        let mut p = picker(CronMode::Minutes);
        p.every_n = Some(0);
        assert_eq!(compose(&p).unwrap_err(), "invalid-n");

        let mut p = picker(CronMode::Hourly);
        p.at_minute = Some(60);
        assert_eq!(compose(&p).unwrap_err(), "invalid-minute");

        let mut p = picker(CronMode::Weekdays);
        p.hour = Some(8);
        p.minute = Some(0);
        assert_eq!(compose(&p).unwrap_err(), "invalid-time");
    }

    #[test]
    fn validate_uses_the_scheduler_parser() {
        assert_eq!(validate("*/2 * * * *").unwrap(), "*/2 * * * *");
        assert_eq!(validate("0 9 * * 1-5").unwrap(), "0 9 * * 1-5");
        // the v1 bug case: a 6-field expression must be rejected
        assert!(validate("0 0 0 * * *").is_err());
        assert!(validate("61 0 * * *").is_err());
        assert!(validate("0 9 * * 9").is_err());
        // named days validate through the same dow path
        assert!(validate("0 9 * * sat,sun").is_ok());
    }

    #[test]
    fn detect_roundtrips_composed_strings() {
        let cases = [
            ("*/5 * * * *", CronMode::Minutes),
            ("30 * * * *", CronMode::Hourly),
            ("15 7 * * *", CronMode::Daily),
            ("0 8 * * 1,3,5", CronMode::Weekdays),
        ];
        for (expr, want) in cases {
            let (mode, picker) = detect(expr);
            assert_eq!(mode, want);
            assert_eq!(compose(&picker).unwrap(), expr);
        }
        // non-preset stays custom and stores verbatim
        let (mode, picker) = detect("0 9 * * mon-fri");
        assert_eq!(mode, CronMode::Custom);
        assert_eq!(compose(&picker).unwrap(), "0 9 * * mon-fri");
        let (mode, _) = detect("garbage");
        assert_eq!(mode, CronMode::Custom);
    }
}
