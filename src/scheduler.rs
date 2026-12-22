//! Scheduler (T3.3, spec §7/§9): real 5-field cron (the v1 bug — 5th field
//! silently dropped — fixed by construction with a real parser), partial
//! cycle counter, schedule-switch full-refresh semantics, layout
//! resolution (explicit id > per-panel override file > canonical).
//! RUNTIME LANE owns this file.
