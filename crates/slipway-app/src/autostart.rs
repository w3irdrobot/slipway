//! Per-user KDE login entry.

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const HEADER: &str = "[Desktop Entry]\nType=Application\nName=Slipway\n";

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
    if !exe.ends_with("libexec/slipway") || !exe.starts_with("/nix/store") {
        return exe;
    }
    let Some(prefix) = exe.parent().and_then(Path::parent) else {
        return exe;
    };
    let target = prefix.join("bin/slipway");
    if let Some(home) = env::var_os("HOME") {
        let profile = PathBuf::from(home).join(".nix-profile/bin/slipway");
        if profile.canonicalize().is_ok_and(|path| path == target) {
            return profile;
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
}
