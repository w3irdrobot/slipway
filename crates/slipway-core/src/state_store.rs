//! Scheduler progress is separate from user-editable settings.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{Result, SlipwayError, config::write_atomic, tailscale::NodeId};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RotationState {
    pub paused: bool,
    /// Anchors the first interval and records skipped ticks independently of success.
    pub scheduled_from: Option<Timestamp>,
    pub last_status: Option<String>,
    pub last_failed: bool,
    pub last_rotated_at: Option<Timestamp>,
    pub last_node_id: Option<NodeId>,
    pub round_robin_index: usize,
}

pub fn default_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local/state"))
        })
        .ok_or_else(|| {
            SlipwayError::Config("Set XDG_STATE_HOME or HOME to save rotation state".into())
        })?;
    Ok(base.join("slipway/state.toml"))
}

pub fn load(path: &Path) -> Result<RotationState> {
    match fs::read_to_string(path) {
        Ok(raw) => toml::from_str(&raw)
            .map_err(|error| SlipwayError::Config(format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(RotationState::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn save(path: &Path, state: &RotationState) -> Result<()> {
    let data =
        toml::to_string_pretty(state).map_err(|error| SlipwayError::Config(error.to_string()))?;
    write_atomic(path, &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_preserves_rotation_progress_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slipway/state.toml");
        let mut state = load(&path).unwrap();
        state.last_rotated_at = Some(Timestamp::now());
        state.last_node_id = Some(NodeId::new("n1"));
        state.round_robin_index = 4;
        save(&path, &state).unwrap();
        state.paused = true;
        save(&path, &state).unwrap();
        assert_eq!(load(&path).unwrap(), state);
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains("last_node_id = \"n1\"")
        );
    }
}
