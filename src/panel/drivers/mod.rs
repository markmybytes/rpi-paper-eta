//! Driver registry (T3.1): the 5 seed drivers ported from v1's `epd_lib`
//! (command sequences + waveform/LUT tables as data where possible,
//! `RefreshStrategy` code hooks for epd1in02 and epd3in7 per the T0.2
//! spike report in `contracts/panel.rs`). DRIVERS LANE owns this tree.
//!
//! Porting sources (v1): `paper_eta/src/libs/epdcon/waveshare/epd_lib/`
//! files `epd1in02.py`, `epd1in54.py`, `epd1in54_V2.py`, `epd3in7.py`,
//! `epd4in2b_V2.py` — command-for-command parity with the Python.

pub mod epd1in02;
pub mod epd1in54;
pub mod epd1in54_v2;
pub mod epd3in7;
pub mod epd4in2b_v2;
