//! paper-eta library — contracts (frozen at M0) first, feature modules after.
//! The binary (`src/main.rs`) is a thin CLI over this library.

// Tests assert with unwrap/expect; production paths must propagate (spec §14).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod config;
pub mod contracts;
pub mod daemon;
pub mod display;
pub mod fonts;
pub mod health;
pub mod panel;
pub mod pipeline;
pub mod provider;
pub mod render;
pub mod scheduler;
pub mod storage;
pub mod web;
