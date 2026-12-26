//! Working out ahead of time whether this user may change Tailscale's
//! settings (decision D-002).
//!
//! On Linux, `tailscaled` lets anyone read its state but only root or the
//! configured operator user change it. Checking up front lets the UI start
//! read-only instead of failing on the first click. `tailscaled` still has
//! the final say: a refused request maps to the same
//! [`TailscaleError::OperatorRequired`].

use super::{PrefsSnapshot, TailscaleError};

const ROOT_UID: u32 = 0;

/// Used in the operator command when the login name is unknown; a shell
/// expands it to the right name.
const UNKNOWN_USER_PLACEHOLDER: &str = "$USER";

/// The user Slipway runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalUser {
    pub uid: u32,
    /// The login name, or `None` when the environment doesn't say (as under
    /// some cron or systemd setups).
    pub name: Option<String>,
}

impl LocalUser {
    /// The effective user, which is what `tailscaled` sees on its socket.
    ///
    /// The name comes from `$USER`, then `$LOGNAME`. It is only a hint for
    /// the pre-check and the operator command: `tailscaled` rejects a request
    /// from the wrong user no matter what the name says.
    pub fn current() -> Self {
        let uid = rustix::process::geteuid().as_raw();
        let name = login_name_from(std::env::var("USER").ok(), std::env::var("LOGNAME").ok());

        Self { uid, name }
    }

    /// The name to put in `sudo tailscale set --operator=<name>`.
    pub(super) fn name_for_command(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| UNKNOWN_USER_PLACEHOLDER.to_owned())
    }
}

/// Fails with [`TailscaleError::OperatorRequired`] unless `user` is root or
/// is the operator named in `prefs`.
///
/// When the login name is unknown there is nothing to compare, so this
/// passes and leaves the decision to `tailscaled`.
pub fn check_operator_access(
    prefs: &PrefsSnapshot,
    user: &LocalUser,
) -> Result<(), TailscaleError> {
    let is_root = user.uid == ROOT_UID;
    if is_root {
        return Ok(());
    }

    let Some(name) = user.name.as_deref() else {
        return Ok(());
    };

    let is_operator = prefs.operator_user.as_deref() == Some(name);
    if is_operator {
        Ok(())
    } else {
        Err(TailscaleError::OperatorRequired {
            user: name.to_owned(),
        })
    }
}

/// The first of `$USER` and `$LOGNAME` that is set and not empty.
fn login_name_from(user: Option<String>, logname: Option<String>) -> Option<String> {
    let is_set = |name: &String| !name.is_empty();
    user.filter(is_set).or_else(|| logname.filter(is_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs_with_operator(operator: Option<&str>) -> PrefsSnapshot {
        PrefsSnapshot {
            want_running: true,
            exit_node_id: None,
            allow_lan_access: false,
            operator_user: operator.map(str::to_owned),
        }
    }

    fn user(uid: u32, name: &str) -> LocalUser {
        LocalUser {
            uid,
            name: Some(name.to_owned()),
        }
    }

    fn unnamed_user(uid: u32) -> LocalUser {
        LocalUser { uid, name: None }
    }

    mod check_operator_access {
        use super::*;

        #[test]
        fn missing_operator_user_requires_setup() {
            let prefs = prefs_with_operator(None);

            let error = check_operator_access(&prefs, &user(1000, "alice")).unwrap_err();

            assert!(matches!(
                error,
                TailscaleError::OperatorRequired { user } if user == "alice"
            ));
        }

        #[test]
        fn a_different_operator_requires_setup() {
            let prefs = prefs_with_operator(Some("bob"));

            let result = check_operator_access(&prefs, &user(1000, "alice"));

            assert!(matches!(
                result,
                Err(TailscaleError::OperatorRequired { .. })
            ));
        }

        #[test]
        fn the_operator_may_change_settings() {
            let prefs = prefs_with_operator(Some("alice"));

            assert!(check_operator_access(&prefs, &user(1000, "alice")).is_ok());
        }

        #[test]
        fn root_may_change_settings_without_an_operator() {
            let prefs = prefs_with_operator(None);

            assert!(check_operator_access(&prefs, &user(ROOT_UID, "root")).is_ok());
        }

        #[test]
        fn unknown_login_name_leaves_the_decision_to_tailscaled() {
            let prefs = prefs_with_operator(Some("bob"));

            assert!(check_operator_access(&prefs, &unnamed_user(1000)).is_ok());
        }
    }

    mod login_name {
        use super::*;

        #[test]
        fn user_wins_over_logname() {
            let name = login_name_from(Some("alice".into()), Some("bob".into()));

            assert_eq!(name.as_deref(), Some("alice"));
        }

        #[test]
        fn empty_user_falls_back_to_logname() {
            let name = login_name_from(Some(String::new()), Some("bob".into()));

            assert_eq!(name.as_deref(), Some("bob"));
        }

        #[test]
        fn unset_user_falls_back_to_logname() {
            let name = login_name_from(None, Some("bob".into()));

            assert_eq!(name.as_deref(), Some("bob"));
        }

        #[test]
        fn neither_set_means_unknown() {
            assert_eq!(login_name_from(Some(String::new()), None), None);
        }

        #[test]
        fn unknown_name_uses_a_shell_placeholder_in_the_command() {
            assert_eq!(unnamed_user(1000).name_for_command(), "$USER");
        }
    }
}
