//! Provider layer (plan M1, spec §7): transport client, reference caches,
//! per-company processors, clock/staleness rules. Everything here consumes
//! the frozen contracts; nothing under `src/contracts` may be edited by
//! provider work.
//!
//! Tests under this module never touch the network: live payloads are
//! captured once into `tests/fixtures/providers/` and replayed.

pub mod cache;
pub mod clock;
pub mod processors;
pub mod transport;
