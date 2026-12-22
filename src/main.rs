//! paper-eta — Raspberry Pi e-paper HK transit ETA display daemon (v2).
//! Thin CLI over the `paper_eta` library crate.

use clap::{Parser, Subcommand};
use paper_eta::contracts::eta::{Eta, Transport};
use paper_eta::contracts::model::RenderModel;
use paper_eta::provider::processors::ctb::process_ctb;
use paper_eta::provider::processors::gmb::process_gmb;
use paper_eta::provider::processors::kmb::process_kmb;
use paper_eta::provider::processors::mardep::process_mardep;
use paper_eta::provider::processors::mtr_bus::process_mtr_bus;
use paper_eta::provider::processors::mtr_heavy::process_mtr_heavy;
use paper_eta::provider::processors::mtr_lrt::process_mtr_lrt;
use paper_eta::provider::processors::nlb::process_nlb;
use paper_eta::provider::processors::{Direction, EtaQuery, ProcessorError};
use paper_eta::render::{PanelGeometry, render as render_frame, templates};
use serde_json::Value;
use std::path::Path;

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
    /// Provider debugger: live fetch or `--fixture` replay, one line per Eta row (T1.5).
    Eta {
        /// Provider: kmb | ctb | nlb | gmb | mtr | lrt | mtrbus | mardep.
        provider: String,
        /// Route number/code (or `MarDep` origin filter).
        route: String,
        /// Stop id/code; 0-based stop index for KMB/GMB; berth filter for `MarDep`.
        stop: String,
        /// Opaque per-agency `service_type` (KMB default 1).
        #[arg(long)]
        service_type: Option<String>,
        /// Direction: outbound | inbound (default outbound).
        #[arg(long)]
        direction: Option<String>,
        /// Read upstream JSON from this file instead of fetching live.
        #[arg(long)]
        fixture: Option<std::path::PathBuf>,
    },
    /// M3 dev harness: one tick per schedule from a TOML file into the emu dir (T3.4).
    Dev {
        /// Schedule/bookmark TOML file.
        #[arg(long)]
        schedule: std::path::PathBuf,
        /// Panel id override (defaults to config `[panel] id`).
        #[arg(long)]
        panel: Option<String>,
        /// Config file override (default config.toml; defaults used if absent).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// Provider fixture corpus for offline replay.
        #[arg(long)]
        fixtures: Option<std::path::PathBuf>,
    },
    /// Offline render viewer: `RenderModel` fixture -> 1-bit PNG previews per channel (T2.4).
    Render {
        /// `RenderModel` fixture JSON.
        #[arg(long)]
        fixture: std::path::PathBuf,
        /// Template id: wide.mixed, square.relative, tall.absolute, error, ...
        #[arg(long)]
        template: String,
        /// Output directory for `<template>_<channel>.png` files.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Panel rotation: 0 | 90 | 180 | 270 (default 0).
        #[arg(long)]
        rotation: Option<u16>,
    },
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
        Command::Eta {
            provider,
            route,
            stop,
            service_type,
            direction,
            fixture,
        } => {
            if let Err(e) = eta(
                &provider,
                &route,
                &stop,
                service_type.as_deref(),
                direction.as_deref(),
                fixture.as_deref(),
            ) {
                eprintln!("eta: {e}");
                std::process::exit(1);
            }
        }
        Command::Dev {
            schedule,
            panel,
            config,
            fixtures,
        } => {
            if let Err(e) = dev_cmd(
                &schedule,
                panel.as_deref(),
                config.as_deref(),
                fixtures.as_deref(),
            ) {
                eprintln!("dev: {e}");
                std::process::exit(1);
            }
        }
        Command::Render {
            fixture,
            template,
            out,
            rotation,
        } => {
            if let Err(e) = render_cmd(&fixture, &template, &out, rotation.unwrap_or(0)) {
                eprintln!("render: {e}");
                std::process::exit(1);
            }
        }
    }
}

/// M3 dev harness: replay fixtures through the real pipeline into the emu
/// directory, one tick per schedule (no cron wait).
fn dev_cmd(
    schedule: &Path,
    panel: Option<&str>,
    config_path: Option<&Path>,
    fixtures: Option<&Path>,
) -> Result<(), String> {
    let path = paper_eta::config::resolve_config_path(config_path.and_then(Path::to_str));
    let config = if path.exists() {
        paper_eta::config::Config::load(&path).map_err(|e| e.to_string())?
    } else {
        // All sections carry serde defaults; empty TOML is the default config.
        toml::from_str("").map_err(|e| format!("default config: {e}"))?
    };
    let fixtures = fixtures.map_or_else(
        || std::path::PathBuf::from("tests/fixtures/providers"),
        Path::to_path_buf,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let reports = runtime
        .block_on(paper_eta::pipeline::dev_run(
            schedule, panel, &config, &fixtures,
        ))
        .map_err(|e| e.to_string())?;
    for report in &reports {
        println!(
            "schedule {}: {}",
            report.schedule_id,
            paper_eta::pipeline::describe_outcome(&report.outcome)
        );
    }
    println!("frames written under {}/emu", config.paths.storage_dir);
    Ok(())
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

fn parse_transport(s: &str) -> Result<Transport, String> {
    match s.to_ascii_lowercase().as_str() {
        "kmb" => Ok(Transport::Kmb),
        "ctb" => Ok(Transport::Ctb),
        "nlb" => Ok(Transport::Nlb),
        "gmb" => Ok(Transport::Gmb),
        "mtr" | "mtr_heavy" | "mtr-heavy" | "mtrheavy" => Ok(Transport::MtrHeavy),
        "lrt" | "mtr_lrt" | "mtr-lrt" | "mtrlrt" => Ok(Transport::MtrLrt),
        "mtrbus" | "mtr_bus" | "mtr-bus" => Ok(Transport::MtrBus),
        "mardep" | "mar_dep" => Ok(Transport::MarDep),
        other => Err(format!(
            "unknown provider '{other}' (kmb|ctb|nlb|gmb|mtr|lrt|mtrbus|mardep)"
        )),
    }
}

fn eta(
    provider: &str,
    route: &str,
    stop: &str,
    service_type: Option<&str>,
    direction: Option<&str>,
    fixture: Option<&Path>,
) -> Result<(), String> {
    let transport = parse_transport(provider)?;
    let direction = match direction {
        Some(d) => Direction::parse(d)
            .ok_or_else(|| format!("invalid direction '{d}' (outbound|inbound)"))?,
        None => Direction::Outbound,
    };
    let mut query = EtaQuery {
        route: route.to_string(),
        stop: stop.to_string(),
        direction,
        service_type: service_type.unwrap_or("").to_string(),
        stop_seq: None,
        circular: false,
    };
    // KMB/GMB fixtures are per-route payloads filtered by 0-based stop index.
    if matches!(transport, Transport::Kmb | Transport::Gmb) {
        let seq: u32 = stop
            .parse()
            .map_err(|_| format!("{provider}: stop must be a 0-based stop index"))?;
        query.stop_seq = Some(seq);
    }
    let payload = match fixture {
        Some(path) => {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            serde_json::from_str::<Value>(&text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => fetch_live(transport, &query)?,
    };
    let rows = dispatch(transport, &payload, &query).map_err(|e| e.to_string())?;
    for row in &rows {
        print_row(route, row);
    }
    Ok(())
}

fn dispatch(
    transport: Transport,
    payload: &Value,
    query: &EtaQuery,
) -> Result<Vec<Eta>, ProcessorError> {
    match transport {
        Transport::Kmb => process_kmb(payload, query),
        Transport::Ctb => process_ctb(payload, query),
        Transport::Nlb => process_nlb(payload, query),
        Transport::Gmb => process_gmb(payload, query),
        Transport::MtrHeavy => process_mtr_heavy(payload, query),
        Transport::MtrLrt => process_mtr_lrt(payload, query),
        Transport::MtrBus => process_mtr_bus(payload, query),
        Transport::MarDep => process_mardep(payload, query),
    }
}

fn fetch_live(transport: Transport, query: &EtaQuery) -> Result<Value, String> {
    let text = match transport {
        Transport::Kmb => {
            let st = if query.service_type.is_empty() {
                "1"
            } else {
                &query.service_type
            };
            read_response(
                ureq::get(&format!(
                    "https://data.etabus.gov.hk/v1/transport/kmb/route-eta/{}/{st}",
                    query.route
                ))
                .call(),
            )?
        }
        Transport::Ctb => read_response(
            ureq::get(&format!(
                "https://rt.data.gov.hk/v1.1/transport/citybus-nwfb/eta/ctb/{}/{}",
                query.stop, query.route
            ))
            .call(),
        )?,
        Transport::Nlb => read_response(
            ureq::get(&format!(
                "https://rt.data.gov.hk/v2/transport/nlb/stop.php?action=estimatedArrivals&routeId={}&stopId={}&language=en",
                query.route, query.stop
            ))
            .call(),
        )?,
        Transport::Gmb => {
            let stop_seq = query.stop_seq.map_or(1, |s| s.saturating_add(1));
            read_response(
                ureq::get(&format!(
                    "https://data.etagmb.gov.hk/eta/route-stop/{}/{}/{}",
                    query.route,
                    query.direction.gmb_route_seq(),
                    stop_seq
                ))
                .call(),
            )?
        }
        Transport::MtrHeavy => read_response(
            ureq::get(&format!(
                "https://rt.data.gov.hk/v1/transport/mtr/getSchedule.php?line={}&sta={}&lang=en",
                query.route, query.stop
            ))
            .call(),
        )?,
        Transport::MtrLrt => read_response(
            ureq::get(&format!(
                "https://rt.data.gov.hk/v1/transport/mtr/lrt/getSchedule?station_id={}",
                query.stop
            ))
            .call(),
        )?,
        Transport::MtrBus => {
            let body = serde_json::json!({
                "language": "en",
                "routeName": query.route,
            })
            .to_string();
            read_response(
                ureq::post("https://rt.data.gov.hk/v1/transport/mtr/bus/getSchedule")
                    .header("Content-Type", "application/json")
                    .send(body),
            )?
        }
        // MarDep feed is per terminal; dev CLI defaults to terminal 2
        // (HK-Macao Ferry Terminal), arrivals only.
        Transport::MarDep => read_response(
            ureq::get("https://crossboundaryferryservices.mardep.gov.hk/api/sd/?arrdep=1&terminal=2")
                .call(),
        )?,
    };
    serde_json::from_str(&text).map_err(|e| format!("invalid upstream JSON: {e}"))
}

fn read_response(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<String, String> {
    let mut response = response.map_err(|e| e.to_string())?;
    response
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())
}

fn print_row(route: &str, row: &Eta) {
    let time = match (row.minutes, row.clock.as_deref()) {
        (Some(m), Some(c)) => format!("{m} min ({c})"),
        (Some(m), None) => format!("{m} min"),
        (None, Some(c)) => c.to_string(),
        (None, None) => "-".to_string(),
    };
    let mut flags = Vec::new();
    if row.is_scheduled {
        flags.push("scheduled");
    }
    if row.is_arriving {
        flags.push("arriving");
    }
    let flags = if flags.is_empty() {
        "-".to_string()
    } else {
        flags.join(",")
    };
    let extras = row.extras.as_deref().unwrap_or("-");
    let error = row.error.as_ref().map_or_else(
        || "-".to_string(),
        |e| format!("{} / {}", e.labels().0, e.labels().1),
    );
    println!("{route} | {time} | {flags} | extras={extras} | error={error}");
}

/// T2.4 offline viewer: render one fixture through one template and write one
/// 1-bit PNG per emitted channel (`<out>/<template>_<channel>.png`).
fn render_cmd(fixture: &Path, template_id: &str, out: &Path, rotation: u16) -> Result<(), String> {
    let text =
        std::fs::read_to_string(fixture).map_err(|e| format!("{}: {e}", fixture.display()))?;
    let model: RenderModel =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", fixture.display()))?;
    let template = templates::canonical()
        .into_iter()
        .chain(std::iter::once(templates::error_template()))
        .find(|t| t.id == template_id)
        .ok_or_else(|| format!("unknown template '{template_id}'"))?;
    let class = template
        .id
        .split_once('.')
        .map_or(template.id, |(class, _)| class);
    let (width, height) = match class {
        "wide" => (480u16, 280u16),
        "tall" => (80, 128),
        // Square seed panel and the classless full-screen error template.
        _ => (400, 300),
    };
    let panel = PanelGeometry {
        width,
        height,
        rotation,
        channels: template.channels.to_vec(),
    };
    let started = std::time::Instant::now();
    let output = render_frame(&model, &template, panel).map_err(|e| e.to_string())?;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let frame = &output.frame;
    let mut written = Vec::new();
    for channel in frame.channels() {
        let bits = frame.packed(channel).map_err(|e| e.to_string())?;
        let path = out.join(format!("{}_{channel}.png", template.id));
        write_plane_png(&path, frame.width(), frame.height(), bits)?;
        written.push((channel, bits.len(), path));
    }
    println!(
        "template={} panel={}x{} rotation={rotation} render_ms={elapsed_ms:.3}",
        template.id,
        frame.width(),
        frame.height()
    );
    for (channel, bytes, path) in written {
        println!("{channel}: {bytes} bytes -> {}", path.display());
    }
    for warning in &output.warnings {
        println!("warning: {warning}");
    }
    Ok(())
}

/// Write one packed MSB-first plane as a 1-bit grayscale PNG. Plane bits are
/// 1 = ink, PNG 1-bit grayscale is 0 = black / 1 = white, so invert each byte
/// (pad bits invert from 0 to 1 = white, which is what the margin should be).
fn write_plane_png(path: &Path, width: u16, height: u16, bits: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        u32::from(width),
        u32::from(height),
    );
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let inverted: Vec<u8> = bits.iter().map(|b| !b).collect();
    writer
        .write_image_data(&inverted)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}
