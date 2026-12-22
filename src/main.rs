//! paper-eta — Raspberry Pi e-paper HK transit ETA display daemon (v2).
//! Thin CLI over the `paper_eta` library crate.

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "paper-eta",
    version,
    about = "e-paper HK transit ETA display daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Toolchain/TLS/clock/RSS sanity check for on-device bring-up (T0.1).
    Doctor,
}

fn main() {
    // Spec §4 pins the ring provider (armv6 cross-buildability); rustls now
    // deprecates it only for lacking post-quantum KEMs — irrelevant on this
    // LAN appliance, so the pin stands until the spec changes.
    // Installs exactly once at process start; failure is unrecoverable.
    #[allow(clippy::expect_used)]
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("rustls provider installs once, before any TLS use");

    match Cli::parse().command {
        Command::Doctor => doctor(),
    }
}

/// T0.1 spike: fetch <https://data.gov.hk> over rustls, sanity-check the wall
/// clock, report idle RSS. Every check prints OK/FAIL with evidence.
fn doctor() {
    println!(
        "toolchain OK: {} {}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );
    let year = chrono_year();
    println!(
        "clock: year={year} {}",
        if year > 2025 {
            "OK"
        } else {
            "FAIL (clock gate will hold refreshes)"
        }
    );
    match fetch_data_gov() {
        Ok(status) => println!("TLS fetch OK: https://data.gov.hk -> HTTP {status}"),
        Err(e) => println!("TLS fetch FAIL: {e}"),
    }
    println!(
        "idle RSS: {} MB (ceiling 40 MB on Zero W)",
        current_rss_mb().map_or_else(|| "unknown".into(), |v| v.to_string())
    );
}

fn chrono_year() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or_default(|d| 1970 + i64::try_from(d.as_secs() / 31_557_600).unwrap_or(0))
}

fn fetch_data_gov() -> Result<u16, String> {
    ureq::get("https://data.gov.hk/")
        .call()
        .map(|r| r.status().as_u16())
        .map_err(|e| e.to_string())
}

fn current_rss_mb() -> Option<u64> {
    // Zero W number comes from /proc/self/status; other hosts print unknown.
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                    .map(|kb| kb / 1024)
            })
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}
