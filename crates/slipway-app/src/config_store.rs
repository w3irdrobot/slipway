//! App-level wrapper around `slipway_core::config`.
//!
//! Keeps the loaded `SlipwayConfig` in memory alongside any load or save error.
//! When `config.toml` failed to load (for example because of a syntax error),
//! every mutating method refuses to write so a corrupted user file is never
//! overwritten.

use std::path::PathBuf;

use log::error;
use slipway_core::config::{self, SlipwayConfig};
use slipway_core::groups::{ExitNodeGroup, PinnedNode};
use slipway_core::tailscale::NodeId;

pub struct ConfigStore {
    actions: Option<async_channel::Sender<crate::state::Action>>,
    path: Option<PathBuf>,
    config: SlipwayConfig,
    load_error: Option<String>,
    save_error: Option<String>,
}

impl ConfigStore {
    pub fn load_default() -> Self {
        match config::default_config_path() {
            Ok(path) => Self::load_from(path),
            Err(err) => {
                error!("could not resolve config path: {err}");
                Self {
                    actions: None,
                    path: None,
                    config: SlipwayConfig::default(),
                    load_error: Some(err.to_string()),
                    save_error: None,
                }
            }
        }
    }

    pub fn load_from(path: PathBuf) -> Self {
        match config::load(&path) {
            Ok(loaded) => Self {
                actions: None,
                path: Some(path),
                config: loaded,
                load_error: None,
                save_error: None,
            },
            Err(err) => {
                error!("could not load config from {}: {err}", path.display());
                Self {
                    actions: None,
                    path: Some(path),
                    config: SlipwayConfig::default(),
                    load_error: Some(err.to_string()),
                    save_error: None,
                }
            }
        }
    }

    pub fn watch_changes(&mut self, actions: async_channel::Sender<crate::state::Action>) {
        self.actions = Some(actions);
    }

    fn publish(&self) {
        if let Some(actions) = &self.actions {
            let _ = actions.try_send(crate::state::Action::Settings(Box::new(
                self.config.clone(),
            )));
        }
    }

    pub fn edit_settings(&mut self, change: impl FnOnce(&mut SlipwayConfig)) -> Result<(), String> {
        self.ensure_writable()?;
        let previous = self.config.clone();
        change(&mut self.config);
        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    pub fn reload(&mut self) {
        let Some(path) = self.path.as_ref() else {
            let actions = self.actions.take();
            *self = Self::load_default();
            self.actions = actions;
            if self.can_save() {
                self.publish();
            }
            return;
        };
        match config::load(path) {
            Ok(loaded) => {
                self.config = loaded;
                self.load_error = None;
                self.save_error = None;
                self.publish();
            }
            Err(err) => {
                self.load_error = Some(err.to_string());
            }
        }
    }

    pub fn config(&self) -> &SlipwayConfig {
        &self.config
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// True only when the config file loaded cleanly and can be written
    /// without clobbering a malformed user file.
    pub fn can_save(&self) -> bool {
        self.path.is_some() && self.load_error.is_none()
    }

    /// Initial Allow LAN Access preference to seed the Tailscale controller.
    ///
    /// Returns `Some(true)` only when the config loaded cleanly and enabled
    /// LAN access; `None` otherwise so live `tailscaled` preferences keep
    /// precedence.
    pub fn initial_allow_lan_access(&self) -> Option<bool> {
        (self.load_error.is_none() && self.config.allow_lan_access).then_some(true)
    }

    pub fn set_allow_lan_access(&mut self, allow: bool) {
        if !self.can_save() || self.config.allow_lan_access == allow {
            return;
        }
        let previous = self.config.clone();
        self.config.allow_lan_access = allow;
        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err);
        }
    }

    pub fn save_group(
        &mut self,
        original_name: Option<&str>,
        mut group: ExitNodeGroup,
    ) -> Result<(), String> {
        self.ensure_writable()?;

        let trimmed = group.name.trim().to_owned();
        if trimmed.is_empty() {
            return Err("Group name cannot be empty.".into());
        }
        group.name = trimmed;

        let target_key = group.name.to_ascii_lowercase();
        let original_key = original_name.map(|name| name.trim().to_ascii_lowercase());
        let duplicate = self.config.exit_node_groups.iter().any(|existing| {
            let existing_key = existing.name.trim().to_ascii_lowercase();
            existing_key == target_key && original_key.as_deref() != Some(existing_key.as_str())
        });
        if duplicate {
            return Err(format!("A group named \"{}\" already exists.", group.name));
        }

        let previous = self.config.clone();
        if let Some(orig_key) = original_key.as_deref() {
            let Some(existing) = self
                .config
                .exit_node_groups
                .iter_mut()
                .find(|entry| entry.name.trim().to_ascii_lowercase() == orig_key)
            else {
                return Err("The group being edited no longer exists.".into());
            };
            let renamed = existing.name != group.name;
            *existing = group.clone();
            if renamed
                && self
                    .config
                    .rotation
                    .group
                    .as_deref()
                    .is_some_and(|name| name.trim().to_ascii_lowercase() == orig_key)
            {
                self.config.rotation.group = Some(group.name);
            }
        } else {
            self.config.exit_node_groups.push(group);
        }

        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    pub fn delete_group(&mut self, name: &str) -> Result<(), String> {
        self.ensure_writable()?;

        let target_key = name.trim().to_ascii_lowercase();
        let previous = self.config.clone();
        let before = self.config.exit_node_groups.len();
        self.config
            .exit_node_groups
            .retain(|group| group.name.trim().to_ascii_lowercase() != target_key);
        if self.config.exit_node_groups.len() == before {
            return Ok(());
        }

        if self
            .config
            .rotation
            .group
            .as_deref()
            .is_some_and(|group| group.trim().to_ascii_lowercase() == target_key)
        {
            // Deleting the target must never broaden rotation to all nodes.
            self.config.rotation.enabled = false;
        }

        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    pub fn toggle_pin(&mut self, group_name: &str, pin: PinnedNode) -> Result<bool, String> {
        self.ensure_writable()?;

        let target_key = group_name.trim().to_ascii_lowercase();
        let previous = self.config.clone();
        let Some(group) = self
            .config
            .exit_node_groups
            .iter_mut()
            .find(|entry| entry.name.trim().to_ascii_lowercase() == target_key)
        else {
            return Err(format!("Group \"{group_name}\" was not found."));
        };

        let now_pinned = if let Some(index) = group
            .pinned
            .iter()
            .position(|existing| existing.node_id == pin.node_id)
        {
            group.pinned.remove(index);
            false
        } else {
            group.pinned.push(pin);
            true
        };

        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err.clone());
            return Err(err);
        }
        Ok(now_pinned)
    }

    pub fn remove_pin(&mut self, group_name: &str, node_id: &NodeId) -> Result<(), String> {
        self.ensure_writable()?;

        let target_key = group_name.trim().to_ascii_lowercase();
        let previous = self.config.clone();
        let Some(group) = self
            .config
            .exit_node_groups
            .iter_mut()
            .find(|entry| entry.name.trim().to_ascii_lowercase() == target_key)
        else {
            return Ok(());
        };
        group.pinned.retain(|pin| &pin.node_id != node_id);

        if let Err(err) = self.persist() {
            self.config = previous;
            self.save_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    fn ensure_writable(&self) -> Result<(), String> {
        if self.can_save() {
            return Ok(());
        }
        Err(
            "Config file could not be loaded cleanly. Fix config.toml and reload before saving."
                .into(),
        )
    }

    fn persist(&mut self) -> Result<(), String> {
        let Some(path) = self.path.as_ref() else {
            return Err("No config path is configured.".into());
        };
        config::save(path, &self.config).map_err(|err| err.to_string())?;
        self.save_error = None;
        self.publish();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use slipway_core::groups::{GroupRule, RuleKind};

    use super::*;

    #[test]
    fn corrupted_config_blocks_writes_and_recovers_on_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let broken = "allow_lan_access = [broken\n";
        fs::write(&path, broken).unwrap();

        let mut store = ConfigStore::load_from(path.clone());
        assert!(!store.can_save());
        assert!(store.load_error().is_some());
        assert_eq!(store.initial_allow_lan_access(), None);

        store.set_allow_lan_access(true);
        assert!(
            store
                .save_group(
                    None,
                    ExitNodeGroup {
                        name: "Swiss".into(),
                        ..ExitNodeGroup::default()
                    },
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);

        fs::write(&path, "allow_lan_access = true\n").unwrap();
        store.reload();
        assert!(store.can_save());
        assert!(store.load_error().is_none());
        assert!(store.config().allow_lan_access);
        assert_eq!(store.initial_allow_lan_access(), Some(true));
    }

    #[test]
    fn group_crud_and_pin_toggle_persist_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slipway/config.toml");

        let mut store = ConfigStore::load_from(path.clone());
        assert!(store.can_save());

        let swiss = ExitNodeGroup {
            name: "Mullvad CH".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Mullvad,
                country_code: Some("CH".into()),
                city: None,
                tags: Vec::new(),
            }],
        };
        store.save_group(None, swiss.clone()).unwrap();
        assert_eq!(store.config().exit_node_groups.len(), 1);

        // Duplicate name (case-insensitive) is rejected.
        assert!(
            store
                .save_group(
                    None,
                    ExitNodeGroup {
                        name: "mullvad ch".into(),
                        ..ExitNodeGroup::default()
                    },
                )
                .is_err()
        );

        let home_pin = PinnedNode::new(NodeId::new("nHome"), "homelab");
        assert!(store.toggle_pin("Mullvad CH", home_pin.clone()).unwrap());
        assert_eq!(
            store.config().exit_node_groups[0].pinned,
            std::slice::from_ref(&home_pin)
        );
        assert!(!store.toggle_pin("Mullvad CH", home_pin.clone()).unwrap());
        assert!(store.config().exit_node_groups[0].pinned.is_empty());

        store.toggle_pin("Mullvad CH", home_pin).unwrap();
        store
            .remove_pin("Mullvad CH", &NodeId::new("nHome"))
            .unwrap();
        assert!(store.config().exit_node_groups[0].pinned.is_empty());

        let mut renamed = swiss;
        renamed.name = "Switzerland".into();
        store.save_group(Some("Mullvad CH"), renamed).unwrap();

        let reloaded = ConfigStore::load_from(path);
        assert_eq!(reloaded.config().exit_node_groups.len(), 1);
        assert_eq!(reloaded.config().exit_node_groups[0].name, "Switzerland");

        store.delete_group("Switzerland").unwrap();
        assert!(store.config().exit_node_groups.is_empty());
    }

    #[test]
    fn deleting_the_target_disables_rotation_without_widening_manual_actions() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::load_from(dir.path().join("config.toml"));
        store
            .save_group(
                None,
                ExitNodeGroup {
                    name: "Private".into(),
                    pinned: vec![],
                    rules: vec![],
                },
            )
            .unwrap();
        store
            .edit_settings(|settings| {
                settings.rotation.enabled = true;
                settings.rotation.group = Some("Private".into());
                settings.rotation.interval = Some("1h".into());
            })
            .unwrap();
        let (actions, received) = async_channel::unbounded();
        store.watch_changes(actions);
        store.delete_group("Private").unwrap();
        let crate::state::Action::Settings(config) = received.try_recv().unwrap() else {
            panic!()
        };
        assert!(!config.rotation.enabled);
        assert_eq!(config.rotation.group.as_deref(), Some("Private"));
        assert_eq!(
            *config,
            config::load(&dir.path().join("config.toml")).unwrap()
        );
    }
}
