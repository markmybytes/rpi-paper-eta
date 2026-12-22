//! Per-company processors (T1.3): 8 normalizers producing `contracts::eta::Eta`.
//! Lane B fills these in; each processor is a pure function over recorded
//! upstream JSON — no network, no clock, no storage.

pub mod ctb;
pub mod gmb;
pub mod kmb;
pub mod mardep;
pub mod mtr_bus;
pub mod mtr_heavy;
pub mod mtr_lrt;
pub mod nlb;
