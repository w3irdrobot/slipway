//! Login startup is either managed externally or via a per-user KDE login entry.

use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

/// Applies to every settings window opened during this process.
pub struct Managed;

impl gpui_kit::Global for Managed {}

const HEADER: &str = "[Desktop Entry]\nType=Application\nName=Slipway\n";
const NIX_STORE_PREFIX: &str = "/nix/store";
const PER_USER_PROFILES_DIR: &str = "/etc/profiles/per-user";
const SYSTEM_PROFILE_BIN: &str = "/run/current-system/sw/bin/slipway";

struct NixProfileEnv {
    path: Option<OsString>,
    home: Option<OsString>,
    xdg_state_home: Option<OsString>,
    user: Option<OsString>,
}

impl NixProfileEnv {
    fn from_process() -> Self {
        Self {
            path: env::var_os("PATH"),
            home: env::var_os("HOME"),
            xdg_state_home: env::var_os("XDG_STATE_HOME"),
            user: env::var_os("USER").or_else(|| env::var_os("LOGNAME")),
        }
    }
}

pub fn entry() -> slipway_core::Result<PathBuf> {
    Ok(slipway_core::config::config_home()?.join("autostart/slipway.desktop"))
}

pub fn enabled(path: &Path) -> io::Result<bool> {
    match fs::read_to_string(path) {
        Ok(text) if text.starts_with(HEADER) => Ok(true),
        Ok(_) => Err(io::Error::other(
            "Another login entry already uses slipway.desktop.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn set(path: &Path, enable: bool) -> io::Result<()> {
    if enable {
        install(path, &launcher(env::current_exe()?))
    } else if enabled(path)? {
        fs::remove_file(path)
    } else {
        Ok(())
    }
}

fn launcher(exe: PathBuf) -> PathBuf {
    // Nix puts the real binary in libexec. Only the wrapper sets up Vulkan.
    if !exe.ends_with("libexec/slipway") || !exe.starts_with(NIX_STORE_PREFIX) {
        return exe;
    }
    let Some(prefix) = exe.parent().and_then(Path::parent) else {
        return exe;
    };
    let target = prefix.join("bin/slipway");
    let candidates = nix_profile_candidates(&NixProfileEnv::from_process());
    resolve_nix_launcher(target, candidates)
}

fn nix_profile_candidates(env: &NixProfileEnv) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    // Check PATH first so whichever profile is active in this session wins.
    if let Some(path) = &env.path {
        for dir in env::split_paths(path) {
            if dir.is_absolute() && !dir.starts_with(NIX_STORE_PREFIX) {
                candidates.push(dir.join("slipway"));
            }
        }
    }

    let home = env
        .home
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Some(home) = &home {
        candidates.push(home.join(".nix-profile/bin/slipway"));
    }

    let xdg_state = env
        .xdg_state_home
        .as_deref()
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    if let Some(state_dir) = xdg_state {
        candidates.push(state_dir.join("nix/profile/bin/slipway"));
    } else if let Some(home) = &home {
        candidates.push(home.join(".local/state/nix/profile/bin/slipway"));
    }

    if let Some(user) = env
        .user
        .as_deref()
        .filter(|value| is_single_path_component(value))
    {
        candidates.push(
            Path::new(PER_USER_PROFILES_DIR)
                .join(user)
                .join("bin/slipway"),
        );
    }

    candidates.push(PathBuf::from(SYSTEM_PROFILE_BIN));
    candidates
}

fn is_single_path_component(value: &std::ffi::OsStr) -> bool {
    let mut components = Path::new(value).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn resolve_nix_launcher(target: PathBuf, candidates: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    let canonical_target = target.canonicalize().unwrap_or_else(|_| target.clone());
    for candidate in candidates {
        let points_to_target = candidate
            .canonicalize()
            .is_ok_and(|resolved| resolved == canonical_target);
        if points_to_target {
            return candidate;
        }
    }
    target
}

fn install(path: &Path, exe: &Path) -> io::Result<()> {
    let name = exe
        .to_str()
        .filter(|s| !s.contains(['\n', '\r', '=']))
        .ok_or_else(|| io::Error::other("Unsupported path for a desktop entry."))?;
    // Escape the quoted Exec argument, then escape backslashes for the desktop file.
    let quoted = name
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%")
        .replace('\\', r"\\");
    fs::create_dir_all(path.parent().unwrap())?;
    let mut file = fs::File::create_new(path)?;
    if let Err(err) = writeln!(file, "{HEADER}Icon=slipway\nExec=\"{quoted}\" --minimized") {
        fs::remove_file(path)?;
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn manages_only_slipway_and_quotes_the_executable() {
        let config = tempfile::tempdir().unwrap();
        let path = config.path().join("autostart/slipway.desktop");
        assert!(!enabled(&path).unwrap());
        install(&path, Path::new("/my app/$var/\"100%\"")).unwrap();
        assert!(enabled(&path).unwrap());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains(r#"Exec="/my app/\\$var/\\"100%%\\"" --minimized"#)
        );
        let other = path.with_file_name("other.desktop");
        fs::write(&other, "other").unwrap();
        set(&path, false).unwrap();
        assert!(!enabled(&path).unwrap());
        assert_eq!(fs::read_to_string(other).unwrap(), "other");
    }

    #[test]
    fn non_nix_binary_is_returned_unchanged() {
        let rpm_bin = PathBuf::from("/usr/bin/slipway");
        assert_eq!(launcher(rpm_bin.clone()), rpm_bin);
    }

    #[test]
    fn nix_profile_candidates_skip_store_dirs_and_include_standard_profiles() {
        let env = NixProfileEnv {
            path: Some(OsString::from(
                "/nix/store/abc-slipway/bin:relative/bin:/custom/profile/bin",
            )),
            home: Some(OsString::from("/home/alex")),
            xdg_state_home: None,
            user: Some(OsString::from("alex")),
        };

        assert_eq!(
            nix_profile_candidates(&env),
            vec![
                PathBuf::from("/custom/profile/bin/slipway"),
                PathBuf::from("/home/alex/.nix-profile/bin/slipway"),
                PathBuf::from("/home/alex/.local/state/nix/profile/bin/slipway"),
                PathBuf::from("/etc/profiles/per-user/alex/bin/slipway"),
                PathBuf::from("/run/current-system/sw/bin/slipway"),
            ]
        );
    }

    #[test]
    fn nix_profile_candidates_honor_xdg_state_home_and_reject_unsafe_user() {
        let env = NixProfileEnv {
            path: None,
            home: Some(OsString::from("/home/alex")),
            xdg_state_home: Some(OsString::from("/var/state/alex")),
            user: Some(OsString::from("../root")),
        };

        assert_eq!(
            nix_profile_candidates(&env),
            vec![
                PathBuf::from("/home/alex/.nix-profile/bin/slipway"),
                PathBuf::from("/var/state/alex/nix/profile/bin/slipway"),
                PathBuf::from("/run/current-system/sw/bin/slipway"),
            ]
        );
    }

    #[test]
    fn resolve_nix_launcher_prefers_matching_profile_symlink_chain() {
        let root = tempfile::tempdir().unwrap();
        let current_target = root.path().join("store-new/bin/slipway");
        let old_target = root.path().join("store-old/bin/slipway");
        fs::create_dir_all(current_target.parent().unwrap()).unwrap();
        fs::create_dir_all(old_target.parent().unwrap()).unwrap();
        fs::write(&current_target, "#!/bin/sh\n").unwrap();
        fs::write(&old_target, "#!/bin/sh\n").unwrap();

        let hm_path = root.path().join("hm-path/bin/slipway");
        fs::create_dir_all(hm_path.parent().unwrap()).unwrap();
        symlink(&current_target, &hm_path).unwrap();

        let stale_profile = root.path().join("stale/bin/slipway");
        fs::create_dir_all(stale_profile.parent().unwrap()).unwrap();
        symlink(&old_target, &stale_profile).unwrap();

        let active_profile = root.path().join("active/bin/slipway");
        fs::create_dir_all(active_profile.parent().unwrap()).unwrap();
        symlink(&hm_path, &active_profile).unwrap();

        let resolved = resolve_nix_launcher(
            current_target,
            [
                root.path().join("missing/bin/slipway"),
                stale_profile,
                active_profile.clone(),
            ],
        );
        assert_eq!(resolved, active_profile);
    }

    #[test]
    fn resolve_nix_launcher_falls_back_to_target_when_uninstalled() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("store-ephemeral/bin/slipway");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "#!/bin/sh\n").unwrap();

        let resolved = resolve_nix_launcher(target.clone(), [root.path().join("missing/slipway")]);
        assert_eq!(resolved, target);
    }
}
