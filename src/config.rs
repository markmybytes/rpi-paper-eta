//! `config.toml` loader (plan T0.5, spec §8).
//!
//! Every section has a `Default` so a minimal file with just `[panel] id`
//! loads. Parsing is strict (`deny_unknown_fields`) and validation fails at
//! boot, never at first render: unknown panel ids and invalid rotations are
//! rejected by [`Config::load`]. The session secret is generated on first run
//! and written back atomically (temp file in the same directory + rename).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contracts::panel::{find_panel, seed_registry};

/// Run profile (spec §4): systemd service or local dev (panel emulator).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Service,
    Dev,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub paths: PathsConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub web: WebConfig,
    #[serde(default)]
    pub panel: PanelConfig,
    #[serde(default)]
    pub locale: LocaleConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub log: LogConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathsConfig {
    #[serde(default = "default_storage_dir")]
    pub storage_dir: String,
    #[serde(default = "default_log_dir")]
    pub log_dir: String,
    #[serde(default = "default_screen_dump_dir")]
    pub screen_dump_dir: String,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            storage_dir: default_storage_dir(),
            log_dir: default_log_dir(),
            screen_dump_dir: default_screen_dump_dir(),
        }
    }
}

fn default_storage_dir() -> String {
    "storage".into()
}
fn default_log_dir() -> String {
    "logs".into()
}
fn default_screen_dump_dir() -> String {
    "screen_dumps".into()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Hex-encoded 32-byte secret; empty means first run (generated at load).
    #[serde(default)]
    pub session_secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    #[serde(default = "default_bind_address")]
    pub bind_address: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            bind_address: default_bind_address(),
            port: default_port(),
        }
    }
}

fn default_bind_address() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    8192
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelConfig {
    #[serde(default = "default_panel_id")]
    pub id: String,
    #[serde(default)]
    pub rotation: u16,
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            id: default_panel_id(),
            rotation: 0,
            dry_run: false,
        }
    }
}

fn default_panel_id() -> String {
    "epd3in7".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocaleConfig {
    #[serde(default = "default_ui_locale")]
    pub ui_locale: String,
    #[serde(default = "default_eta_locale")]
    pub eta_locale: String,
}

impl Default for LocaleConfig {
    fn default() -> Self {
        Self {
            ui_locale: default_ui_locale(),
            eta_locale: default_eta_locale(),
        }
    }
}

fn default_ui_locale() -> String {
    "en".into()
}
fn default_eta_locale() -> String {
    "zh_Hant_HK".into()
}

/// Per-provider TTL overrides keyed by lowercase provider name (e.g. `kmb`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    #[serde(default)]
    pub ttl_overrides: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default = "default_log_rotation")]
    pub rotation: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: default_log_level(),
            rotation: default_log_rotation(),
        }
    }
}

fn default_log_level() -> String {
    "info".into()
}
fn default_log_rotation() -> String {
    "daily".into()
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("unknown panel id {id:?} in [panel]; valid ids: {valid}")]
    UnknownPanelId { id: String, valid: String },
    #[error("invalid [panel] rotation {0}: must be 0, 90, 180 or 270")]
    InvalidRotation(u16),
    #[error("failed to serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("failed to generate session secret: {0}")]
    Secret(#[from] getrandom::Error),
    #[error("failed to write config {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl Config {
    /// Load and validate a `config.toml`. Generates and writes back a session
    /// secret when missing/empty.
    ///
    /// # Errors
    /// Returns [`ConfigError`] when the file cannot be read, parsed
    /// (including unknown fields), fails validation, or cannot be rewritten.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        if config.security.session_secret.trim().is_empty() {
            config.security.session_secret = generate_session_secret()?;
            config.write_atomic(path)?;
        }
        Ok(config)
    }

    /// Validate invariants that must fail at boot, not at first render.
    ///
    /// # Errors
    /// Returns [`ConfigError::UnknownPanelId`] or
    /// [`ConfigError::InvalidRotation`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        if find_panel(&self.panel.id).is_none() {
            let valid = seed_registry()
                .iter()
                .map(|d| d.id.0.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ConfigError::UnknownPanelId {
                id: self.panel.id.clone(),
                valid,
            });
        }
        if !matches!(self.panel.rotation, 0 | 90 | 180 | 270) {
            return Err(ConfigError::InvalidRotation(self.panel.rotation));
        }
        Ok(())
    }

    fn write_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        let body = toml::to_string_pretty(self)?;
        let mut tmp_os = path.as_os_str().to_owned();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        std::fs::write(&tmp, body).map_err(|source| ConfigError::Write {
            path: tmp.clone(),
            source,
        })?;
        std::fs::rename(&tmp, path).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Resolve config path: CLI flag, then `PAPER_ETA_CONFIG`, then `config.toml`.
#[must_use]
pub fn resolve_config_path(cli_flag: Option<&str>) -> PathBuf {
    if let Some(flag) = cli_flag {
        return PathBuf::from(flag);
    }
    match std::env::var("PAPER_ETA_CONFIG") {
        Ok(env_path) if !env_path.trim().is_empty() => PathBuf::from(env_path),
        _ => PathBuf::from("config.toml"),
    }
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn generate_session_secret() -> Result<String, ConfigError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    Ok(out)
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Profile::Service => "service",
            Profile::Dev => "dev",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_path(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("paper-eta-config-tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!(
            "{name}-{}-{}.toml",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn minimal_toml_loads_and_generates_secret() {
        let path = temp_path("minimal");
        std::fs::write(&path, "[panel]\nid = \"epd3in7\"\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.panel.id, "epd3in7");
        assert_eq!(cfg.panel.rotation, 0);
        assert!(!cfg.panel.dry_run);
        assert_eq!(cfg.profile, Profile::Service);
        assert_eq!(cfg.security.session_secret.len(), 64);
        assert!(
            cfg.security
                .session_secret
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        // written back: reload keeps the same secret
        let reloaded = Config::load(&path).unwrap();
        assert_eq!(
            reloaded.security.session_secret,
            cfg.security.session_secret
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_key_is_rejected() {
        let path = temp_path("unknown-key");
        std::fs::write(&path, "[panel]\nid = \"epd3in7\"\nunknown_key = 1\n").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }), "{err}");
        assert!(err.to_string().contains("unknown_key"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_panel_id_is_rejected_with_valid_ids() {
        let path = temp_path("unknown-panel");
        std::fs::write(&path, "[panel]\nid = \"epd42wowlol\"\n").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(matches!(err, ConfigError::UnknownPanelId { .. }), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("epd42wowlol"), "{msg}");
        assert!(msg.contains("epd1in54"), "{msg}");
        assert!(msg.contains("epd3in7"), "{msg}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_rotation_is_rejected() {
        let path = temp_path("bad-rotation");
        std::fs::write(&path, "[panel]\nid = \"epd3in7\"\nrotation = 45\n").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidRotation(45)), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn full_config_roundtrips() {
        let path = temp_path("roundtrip-a");
        std::fs::write(
            &path,
            r#"
profile = "dev"

[paths]
storage_dir = "data"
log_dir = "logs"
screen_dump_dir = "dumps"

[web]
bind_address = "127.0.0.1"
port = 9000

[panel]
id = "epd1in54_V2"
rotation = 180
dry_run = true

[locale]
ui_locale = "en"
eta_locale = "zh_Hant_HK"

[cache.ttl_overrides]
kmb = 120

[log]
level = "debug"
rotation = "hourly"
"#,
        )
        .unwrap();
        let first = Config::load(&path).unwrap();
        assert_eq!(first.profile, Profile::Dev);
        assert_eq!(first.web.port, 9000);
        assert_eq!(first.panel.rotation, 180);
        assert_eq!(first.cache.ttl_overrides.get("kmb"), Some(&120));

        let serialized = toml::to_string_pretty(&first).unwrap();
        let second_path = temp_path("roundtrip-b");
        std::fs::write(&second_path, serialized).unwrap();
        let second = Config::load(&second_path).unwrap();
        assert_eq!(first, second);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&second_path);
    }

    #[test]
    fn resolve_config_path_prefers_cli_flag() {
        assert_eq!(
            resolve_config_path(Some("/tmp/custom.toml")),
            PathBuf::from("/tmp/custom.toml")
        );
    }
}
