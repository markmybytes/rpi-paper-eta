//! T2.3 golden render matrix: template × panel geometry × channel set.
//!
//! Goldens live under `tests/goldens/<arch>/` (arch-named because layout is
//! f32 and the integer-px raster boundary must be proven stable per arch).
//! A missing golden is a hard failure, never a skip. Regenerate for the
//! running arch with `PAPER_ETA_UPDATE_GOLDENS=1 cargo test --test render_goldens`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use paper_eta::contracts::eta::{EtaError, EtaFormat, Transport};
use paper_eta::contracts::frame::Channel;
use paper_eta::contracts::model::{
    Bilingual, EtaRow, Health, Locale, RenderModel, StatusStrip, TruncationPolicy,
};
use paper_eta::render::{PanelGeometry, RenderOutput, RenderWarning, Template, render, templates};
use std::path::{Path, PathBuf};

const ARCH: &str = std::env::consts::ARCH;
const UPDATE_ENV: &str = "PAPER_ETA_UPDATE_GOLDENS";

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("goldens")
        .join(ARCH)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

fn channels_label(channels: &[Channel]) -> &'static str {
    if channels.contains(&Channel::Red) {
        "black_red"
    } else {
        "black"
    }
}

fn warning_label(warning: &RenderWarning) -> String {
    match warning {
        RenderWarning::LayoutOverflow { axis, overhang_px } => {
            format!("LayoutOverflow(axis={axis},overhang_px={overhang_px})")
        }
        RenderWarning::RowTruncated { index, policy } => {
            format!("RowTruncated(index={index},policy={policy:?})")
        }
        RenderWarning::StripDropped => "StripDropped".to_string(),
        other => format!("{other:?}"),
    }
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Sidecar {
    arch: String,
    template: String,
    width: u16,
    height: u16,
    panel_channels: Vec<String>,
    model: String,
    model_fnv1a_64: String,
    content_hash: String,
    warnings: Vec<String>,
    plane_files: Vec<String>,
}

struct Cell {
    template: Template,
    model: RenderModel,
    model_id: String,
    width: u16,
    height: u16,
    panel_channels: Vec<Channel>,
    key: String,
}

fn row(route: &str, en: &str, zh: &str) -> EtaRow {
    EtaRow {
        route_label: route.into(),
        destination: Bilingual {
            en: en.into(),
            zh_hant: zh.into(),
        },
        transport: Transport::Kmb,
        stop_label: None,
        minutes: Some(4),
        clock: Some("14:06".into()),
        extras: None,
        is_scheduled: false,
        is_arriving: false,
        error: None,
    }
}

fn status() -> StatusStrip {
    StatusStrip {
        stale: true,
        data_age_secs: Some(180),
        health: Health::Degraded,
    }
}

fn square_model(format: EtaFormat) -> RenderModel {
    let mut rows = vec![
        row("1A", "Central (Macau Ferry)", "中環（港澳碼頭）"),
        row("荃灣綫", "Central", "中環"),
        row("3M", "Tung Chung", "東涌"),
        row("27", "Mong Kok", "旺角"),
    ];
    rows[0].stop_label = Some(Bilingual {
        en: "Sai Yeung Choi Street".into(),
        zh_hant: "西洋菜南街".into(),
    });
    rows[1].transport = Transport::MtrHeavy;
    rows[1].is_arriving = true;
    rows[1].minutes = Some(0);
    rows[1].clock = Some("14:02".into());
    rows[2].transport = Transport::Nlb;
    rows[2].is_scheduled = true;
    rows[2].minutes = Some(18);
    rows[2].clock = Some("14:20".into());
    rows[3].minutes = None;
    rows[3].clock = None;
    rows[3].error = Some(EtaError::Empty);
    RenderModel::new(
        Locale::ZhHantHk,
        Some("返工路線".into()),
        format,
        rows,
        Some(status()),
        4,
        TruncationPolicy::Ellipsis,
    )
    .unwrap()
}

fn tall_model(format: EtaFormat) -> RenderModel {
    let mut rows = vec![
        row("1A", "Central (Macau Ferry)", "中環（港澳碼頭）"),
        row("荃灣綫", "Central", "中環"),
        row("101", "Kennedy Town", "堅尼地城"),
        row("3M", "Tung Chung", "東涌"),
    ];
    rows[0].stop_label = Some(Bilingual {
        en: "Sai Yeung Choi Street".into(),
        zh_hant: "西洋菜南街".into(),
    });
    rows[1].transport = Transport::MtrHeavy;
    rows[1].is_arriving = true;
    rows[1].minutes = Some(0);
    rows[1].clock = Some("14:02".into());
    rows[2].minutes = None;
    rows[2].clock = None;
    rows[2].error = Some(EtaError::Empty);
    rows[3].transport = Transport::Nlb;
    rows[3].is_scheduled = true;
    rows[3].minutes = Some(18);
    rows[3].clock = Some("14:20".into());
    // DropRow truncation happens here in the constructor (4th row dropped).
    RenderModel::new(
        Locale::ZhHantHk,
        Some("返工路線".into()),
        format,
        rows,
        Some(status()),
        3,
        TruncationPolicy::DropRow,
    )
    .unwrap()
}

fn format_of(template_id: &str) -> EtaFormat {
    match template_id
        .split_once('.')
        .expect("canonical id is class.format")
        .1
    {
        "absolute" => EtaFormat::Absolute,
        "relative" => EtaFormat::Relative,
        "mixed" => EtaFormat::Mixed,
        other => panic!("unknown format {other}"),
    }
}

fn class_geometry(template_id: &str) -> (u16, u16) {
    match template_id
        .split_once('.')
        .expect("canonical id is class.format")
        .0
    {
        "wide" => (480, 280),
        "square" => (400, 300),
        "tall" => (80, 128),
        other => panic!("unknown aspect class {other}"),
    }
}

fn matrix_cells() -> Vec<Cell> {
    let fixture: RenderModel =
        serde_json::from_str(include_str!("fixtures/render/wide_mixed.json"))
            .expect("wide_mixed.json is a valid RenderModel");
    let fixture_id = "tests/fixtures/render/wide_mixed.json";
    let mut cells = Vec::new();
    for template in templates::canonical() {
        let (width, height) = class_geometry(template.id);
        let (model, model_id) = match template.id.split_once('.').unwrap().0 {
            "wide" => (fixture.clone(), fixture_id.to_string()),
            "square" => (
                square_model(format_of(template.id)),
                format!("builtin:{}", template.id),
            ),
            _ => (
                tall_model(format_of(template.id)),
                format!("builtin:{}", template.id),
            ),
        };
        let mut channel_sets = vec![vec![Channel::Black]];
        if template.channels.contains(&Channel::Red) {
            channel_sets.push(vec![Channel::Black, Channel::Red]);
        }
        for panel_channels in channel_sets {
            let key = format!(
                "{}_{}x{}_{}",
                template.id,
                width,
                height,
                channels_label(&panel_channels)
            );
            cells.push(Cell {
                template: template.clone(),
                model: model.clone(),
                model_id: model_id.clone(),
                width,
                height,
                panel_channels,
                key,
            });
        }
    }
    // Error template is full-screen and classless: cover all three seed panel classes.
    for (width, height) in [(480u16, 280u16), (400, 300), (80, 128)] {
        let template = templates::error_template();
        let key = format!("error_{width}x{height}_black");
        cells.push(Cell {
            template,
            model: fixture.clone(),
            model_id: fixture_id.to_string(),
            width,
            height,
            panel_channels: vec![Channel::Black],
            key,
        });
    }
    cells
}

fn render_cell(cell: &Cell) -> RenderOutput {
    render(
        &cell.model,
        &cell.template,
        PanelGeometry {
            width: cell.width,
            height: cell.height,
            rotation: 0,
            channels: cell.panel_channels.clone(),
        },
    )
    .unwrap_or_else(|e| panic!("{} failed to render: {e}", cell.key))
}

fn check_golden(cell: &Cell, output: &RenderOutput) {
    let dir = golden_dir();
    assert_eq!(
        dir.file_name().and_then(|n| n.to_str()),
        Some(ARCH),
        "golden directory must be named by the running arch"
    );
    let update = std::env::var(UPDATE_ENV).is_ok_and(|v| v == "1");
    if update {
        std::fs::create_dir_all(&dir).unwrap();
    } else {
        assert!(
            dir.is_dir(),
            "missing golden dir {} for arch {ARCH}; regenerate with {UPDATE_ENV}=1",
            dir.display()
        );
    }

    let frame = &output.frame;
    assert_eq!(frame.width(), cell.width);
    assert_eq!(frame.height(), cell.height);
    let mut plane_files = Vec::new();
    for channel in frame.channels() {
        let bits = frame.packed(channel).unwrap();
        let file_name = format!("{}_{channel}.bin", cell.key);
        let path = dir.join(&file_name);
        plane_files.push(file_name);
        if update {
            std::fs::write(&path, bits).unwrap();
        } else {
            let stored = std::fs::read(&path).unwrap_or_else(|e| {
                panic!(
                    "missing golden plane {} for arch {ARCH}: {e}; regenerate with {UPDATE_ENV}=1",
                    path.display()
                )
            });
            assert_eq!(
                stored.len(),
                bits.len(),
                "golden plane length mismatch {}",
                path.display()
            );
            assert_eq!(
                stored.as_slice(),
                bits,
                "golden plane bytes mismatch {}",
                path.display()
            );
        }
    }

    let sidecar = Sidecar {
        arch: ARCH.to_string(),
        template: cell.template.id.to_string(),
        width: cell.width,
        height: cell.height,
        panel_channels: cell
            .panel_channels
            .iter()
            .map(ToString::to_string)
            .collect(),
        model: cell.model_id.clone(),
        model_fnv1a_64: format!(
            "{:016x}",
            fnv1a64(serde_json::to_string(&cell.model).unwrap().as_bytes())
        ),
        content_hash: format!("{:016x}", frame.content_hash()),
        warnings: output.warnings.iter().map(warning_label).collect(),
        plane_files,
    };
    let sidecar_path = dir.join(format!("{}.json", cell.key));
    let json = serde_json::to_string_pretty(&sidecar).unwrap() + "\n";
    if update {
        std::fs::write(&sidecar_path, json).unwrap();
    } else {
        let text = std::fs::read_to_string(&sidecar_path).unwrap_or_else(|e| {
            panic!(
                "missing golden sidecar {} for arch {ARCH}: {e}; regenerate with {UPDATE_ENV}=1",
                sidecar_path.display()
            )
        });
        let stored: Sidecar = serde_json::from_str(&text).unwrap();
        assert_eq!(
            stored,
            sidecar,
            "golden sidecar mismatch {}",
            sidecar_path.display()
        );
    }
}

#[test]
fn golden_matrix_matches_byte_for_byte() {
    let cells = matrix_cells();
    assert_eq!(cells.len(), 14, "11 canonical cells + 3 error geometries");
    for cell in &cells {
        let output = render_cell(cell);
        check_golden(cell, &output);
    }
}

#[test]
fn canonical_renders_have_no_layout_overflow_or_row_truncation() {
    let mut violations = Vec::new();
    for cell in &matrix_cells() {
        if cell.template.id == "error" {
            continue;
        }
        let output = render_cell(cell);
        for warning in &output.warnings {
            if matches!(
                warning,
                RenderWarning::LayoutOverflow { .. } | RenderWarning::RowTruncated { .. }
            ) {
                violations.push(format!("{}: {}", cell.key, warning_label(warning)));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "canonical renders must be warning-clean:\n{}",
        violations.join("\n")
    );
}

#[test]
fn canonical_renders_keep_strip_and_small_tall_drops_it() {
    let mut violations = Vec::new();
    for cell in &matrix_cells() {
        if cell.template.id == "error" {
            continue;
        }
        let output = render_cell(cell);
        if output
            .warnings
            .iter()
            .any(|w| matches!(w, RenderWarning::StripDropped))
        {
            violations.push(format!("{}: unexpected StripDropped", cell.key));
        }
    }
    assert!(
        violations.is_empty(),
        "canonical renders must keep the strip:\n{}",
        violations.join("\n")
    );

    // Smaller tall panel: title + 3 rows fit, the strip does not, so the
    // engine drops it (genuine StripDropped path).
    let template = templates::canonical()
        .into_iter()
        .find(|t| t.id == "tall.mixed")
        .unwrap();
    let cell = Cell {
        template,
        model: tall_model(EtaFormat::Mixed),
        model_id: "builtin:tall.mixed".to_string(),
        width: 80,
        height: 112,
        panel_channels: vec![Channel::Black],
        key: "tall.mixed_80x112_black".to_string(),
    };
    let output = render_cell(&cell);
    assert!(
        output
            .warnings
            .iter()
            .any(|w| matches!(w, RenderWarning::StripDropped)),
        "80x112 tall panel must drop the strip, got {:?}",
        output.warnings
    );
    assert!(
        !output
            .warnings
            .iter()
            .any(|w| matches!(w, RenderWarning::LayoutOverflow { .. })),
        "main content fits 80x112 without the strip, got {:?}",
        output.warnings
    );
}

#[test]
fn cjk_destination_ellipsis_truncation_golden() {
    let mut r = row(
        "1A",
        "Central (Macau Ferry)",
        "中環站出口中環站出口中環站出口中環站出口中環站出口中環站出口中環站出口中環站出口中環站出口中環站出口",
    );
    r.minutes = Some(3);
    r.clock = Some("14:05".into());
    let model = RenderModel::new(
        Locale::ZhHantHk,
        None,
        EtaFormat::Mixed,
        vec![r],
        Some(status()),
        6,
        TruncationPolicy::Ellipsis,
    )
    .unwrap();
    let template = templates::canonical()
        .into_iter()
        .find(|t| t.id == "wide.mixed")
        .unwrap();
    let cell = Cell {
        template,
        model,
        model_id: "builtin:cjk-truncation".to_string(),
        width: 480,
        height: 280,
        panel_channels: vec![Channel::Black],
        key: "wide.mixed_480x280_black_cjk".to_string(),
    };
    let output = render_cell(&cell);
    assert!(
        output.warnings.iter().any(|w| matches!(
            w,
            RenderWarning::RowTruncated {
                index: 0,
                policy: TruncationPolicy::Ellipsis
            }
        )),
        "long CJK destination must warn RowTruncated/Ellipsis, got {:?}",
        output.warnings
    );
    assert!(
        !output
            .warnings
            .iter()
            .any(|w| matches!(w, RenderWarning::LayoutOverflow { .. })),
        "ellipsis must keep layout in bounds, got {:?}",
        output.warnings
    );
    assert!(
        output
            .frame
            .packed(Channel::Black)
            .unwrap()
            .iter()
            .any(|b| *b != 0),
        "truncated render still paints ink"
    );
    check_golden(&cell, &output);
}
