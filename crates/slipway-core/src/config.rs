//! Plain XDG TOML configuration for Slipway (decisions D-005, D-006).
//!
//! Config lives at `$XDG_CONFIG_HOME/slipway/config.toml` (falling back to
//! `$HOME/.config/slipway/config.toml`). Writes are atomic (temp file in the
//! same directory -> `sync_all` -> rename), and load failures never touch or
//! overwrite the file on disk.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::error::{Result, SlipwayError};
use crate::groups::ExitNodeGroup;

const CONFIG_DIR_NAME: &str = "slipway";
const CONFIG_FILE_NAME: &str = "config.toml";
const XDG_CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";
const HOME_ENV: &str = "HOME";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// Top-level user configuration persisted in `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlipwayConfig {
    /// Preferred Allow LAN Access setting, kept in sync with Tailscale prefs.
    pub allow_lan_access: bool,
    /// Whether the desktop status-area tray icon is enabled.
    #[serde(default = "default_true")]
    pub tray_enabled: bool,
    pub theme: Appearance,
    pub compact_lists: bool,
    pub notifications: NotificationConfig,
    pub rotation: RotationConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exit_node_groups: Vec<ExitNodeGroup>,
}

impl Default for SlipwayConfig {
    fn default() -> Self {
        Self {
            allow_lan_access: false,
            tray_enabled: true,
            theme: Appearance::System,
            compact_lists: false,
            notifications: NotificationConfig::default(),
            rotation: RotationConfig::default(),
            exit_node_groups: Vec::new(),
        }
    }
}

/// Desktop notification preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Opt-in notification when an exit-node rotation succeeds.
    pub on_rotation: bool,
    #[serde(default = "default_true")]
    pub on_failure: bool,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            on_rotation: false,
            on_failure: true,
        }
    }
}

/// How the rotation scheduler picks the next candidate from a group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationStrategy {
    #[default]
    Random,
    RoundRobin,
}

/// Scheduled rotation settings stored alongside groups in `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RotationConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub strategy: RotationStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
}

impl SlipwayConfig {
    /// Checks structural invariants that TOML syntax alone cannot enforce.
    pub fn validate(&self) -> Result<()> {
        let mut seen_names = HashSet::new();
        for group in &self.exit_node_groups {
            let trimmed = group.name.trim();
            if trimmed.is_empty() {
                return Err(SlipwayError::Config(
                    "exit-node group name cannot be empty".into(),
                ));
            }
            let normalized = trimmed.to_ascii_lowercase();
            if !seen_names.insert(normalized) {
                return Err(SlipwayError::Config(format!(
                    "duplicate exit-node group name {trimmed:?}"
                )));
            }
        }
        Ok(())
    }
}

/// Resolves `$XDG_CONFIG_HOME/slipway/config.toml` from the current process
/// environment, falling back to `$HOME/.config/slipway/config.toml`.
pub fn default_config_path() -> Result<PathBuf> {
    Ok(config_home()?.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME))
}

pub fn config_home() -> Result<PathBuf> {
    config_home_from(
        std::env::var_os(XDG_CONFIG_HOME_ENV),
        std::env::var_os(HOME_ENV),
    )
}

/// Pure XDG config path resolution, separated so tests do not mutate global
/// environment variables.
pub fn config_path_from(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf> {
    Ok(config_home_from(xdg_config_home, home)?
        .join(CONFIG_DIR_NAME)
        .join(CONFIG_FILE_NAME))
}

fn config_home_from(xdg_config_home: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    if let Some(xdg) = xdg_config_home {
        let xdg_path = PathBuf::from(xdg);
        if xdg_path.is_absolute() {
            return Ok(xdg_path);
        }
    }

    if let Some(home) = home
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home).join(".config"));
    }

    Err(SlipwayError::Config(
        "could not determine config path: neither XDG_CONFIG_HOME nor HOME is set".into(),
    ))
}

/// Loads `config.toml` from `path`.
///
/// A missing file yields [`SlipwayConfig::default`]. Any read, syntax, or
/// validation error is returned directly without modifying or overwriting the
/// file on disk.
pub fn load(path: &Path) -> Result<SlipwayConfig> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(SlipwayConfig::default());
        }
        Err(error) => return Err(SlipwayError::Io(error)),
    };

    let config: SlipwayConfig = serde_ignored::deserialize(
        toml::Deserializer::parse(&raw)
            .map_err(|err| SlipwayError::Config(format!("{}: {err}", path.display())))?,
        |key| {
            log::warn!("{}: unknown config key {key}", path.display());
        },
    )
    .map_err(|error| {
        SlipwayError::Config(format!("failed to parse {}: {error}", path.display()))
    })?;
    config.validate()?;
    Ok(config)
}

/// Atomically writes `config` to `path` as pretty-printed TOML.
///
/// Creates parent directories as needed, writes to a temporary file in the
/// same directory, fsyncs it, and renames it into place.
pub fn save(path: &Path, config: &SlipwayConfig) -> Result<()> {
    config.validate()?;
    let serialized = toml::to_string_pretty(config)
        .map_err(|error| SlipwayError::Config(format!("failed to serialize config: {error}")))?;

    write_atomic(path, &serialized)
}

pub(crate) fn write_atomic(path: &Path, serialized: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        SlipwayError::Config(format!("{} has no parent directory", path.display()))
    })?;
    fs::create_dir_all(parent)?;

    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(serialized.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|error| SlipwayError::Io(error.error))?;
    Ok(())
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::{GroupRule, PinnedNode, RuleKind};
    use crate::tailscale::NodeId;

    #[test]
    fn xdg_config_home_takes_precedence_over_home() {
        let path = config_path_from(
            Some(OsString::from("/tmp/xdg-config")),
            Some(OsString::from("/home/alice")),
        )
        .unwrap();

        assert_eq!(path, PathBuf::from("/tmp/xdg-config/slipway/config.toml"));
    }

    #[test]
    fn relative_or_missing_xdg_falls_back_to_home_dot_config() {
        let from_missing = config_path_from(None, Some(OsString::from("/home/alice"))).unwrap();
        assert_eq!(
            from_missing,
            PathBuf::from("/home/alice/.config/slipway/config.toml")
        );

        let from_relative = config_path_from(
            Some(OsString::from("relative/config")),
            Some(OsString::from("/home/alice")),
        )
        .unwrap();
        assert_eq!(
            from_relative,
            PathBuf::from("/home/alice/.config/slipway/config.toml")
        );
    }

    #[test]
    fn missing_both_xdg_and_home_returns_config_error() {
        let error = config_path_from(None, None).unwrap_err();
        assert!(matches!(error, SlipwayError::Config(_)));
    }

    #[test]
    fn missing_file_loads_defaults_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slipway/config.toml");

        let config = load(&path).unwrap();

        assert_eq!(config, SlipwayConfig::default());
        assert!(config.tray_enabled);
        assert!(!config.allow_lan_access);
        assert!(config.notifications.enabled);
        assert!(!path.exists());
    }

    #[test]
    fn appearance_is_optional_and_defaults_to_comfortable_system_rows() {
        let old: SlipwayConfig = toml::from_str("tray_enabled = false").unwrap();
        assert!(!old.compact_lists);
        assert_eq!(old.theme, Appearance::System);
        let compact: SlipwayConfig =
            toml::from_str("compact_lists = true\ntheme = 'light'").unwrap();
        assert!(compact.compact_lists);
        assert_eq!(compact.theme, Appearance::Light);
    }

    #[test]
    fn atomic_save_writes_readable_toml_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/slipway/config.toml");

        let config = SlipwayConfig {
            allow_lan_access: true,
            tray_enabled: true,
            theme: Appearance::Dark,
            compact_lists: true,
            notifications: NotificationConfig {
                enabled: true,
                on_rotation: true,
                on_failure: false,
            },
            rotation: RotationConfig {
                enabled: false,
                group: Some("Swiss + Home".into()),
                strategy: RotationStrategy::RoundRobin,
                interval: Some("30m".into()),
                cron: None,
            },
            exit_node_groups: vec![ExitNodeGroup {
                name: "Swiss + Home".into(),
                pinned: vec![PinnedNode::new(NodeId::new("nHomeCNTRL"), "homelab")],
                rules: vec![GroupRule {
                    kind: RuleKind::Mullvad,
                    country_code: Some("CH".into()),
                    city: Some("Zurich".into()),
                    tags: Vec::new(),
                }],
            }],
        };

        save(&path, &config).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("allow_lan_access = true"));
        assert!(raw.contains("compact_lists = true"));
        assert!(raw.contains("theme = \"dark\""));
        assert!(raw.contains("[[exit_node_groups]]"));
        assert!(raw.contains("node_id = \"nHomeCNTRL\""));
        assert!(raw.contains("kind = \"mullvad\""));
        assert!(raw.contains("strategy = \"round_robin\""));

        let loaded = load(&path).unwrap();
        assert_eq!(loaded, config);

        // No stray temporary files remain beside config.toml.
        let entries: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, [OsString::from("config.toml")]);
    }

    #[test]
    fn malformed_toml_returns_error_and_preserves_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let corrupted = "allow_lan_access = [not valid toml\n";
        fs::write(&path, corrupted).unwrap();

        let error = load(&path).unwrap_err();

        assert!(matches!(error, SlipwayError::Config(_)));
        assert_eq!(fs::read_to_string(&path).unwrap(), corrupted);
    }

    #[test]
    fn duplicate_or_empty_group_names_are_rejected_without_touching_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let duplicate_raw = r#"
[[exit_node_groups]]
name = "Swiss"

[[exit_node_groups]]
name = "swiss"
"#;
        fs::write(&path, duplicate_raw).unwrap();

        let error = load(&path).unwrap_err();
        assert!(matches!(error, SlipwayError::Config(_)));
        assert_eq!(fs::read_to_string(&path).unwrap(), duplicate_raw);

        let empty_name = SlipwayConfig {
            exit_node_groups: vec![ExitNodeGroup {
                name: "   ".into(),
                ..ExitNodeGroup::default()
            }],
            ..SlipwayConfig::default()
        };
        assert!(matches!(
            save(&path, &empty_name),
            Err(SlipwayError::Config(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), duplicate_raw);
    }

    #[test]
    fn partial_toml_fills_missing_fields_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "allow_lan_access = true\n").unwrap();

        let config = load(&path).unwrap();

        assert!(config.allow_lan_access);
        assert!(config.tray_enabled);
        assert!(config.notifications.enabled);
        assert_eq!(config.rotation.strategy, RotationStrategy::Random);
        assert!(config.exit_node_groups.is_empty());
    }
}
