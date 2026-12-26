//! Elect the owner before initializing GPUI or reading scheduler state.
//! The lock also serializes standalone invocations and stale socket cleanup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::{
    fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    net::{UnixListener, UnixStream},
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[repr(u8)]
pub enum Command {
    OpenWindow = 1,
    RotateNow = 2,
}

pub enum Launch {
    Primary(Instance),
    Forwarded,
}

pub struct Instance {
    _lock: File,
    socket: PathBuf,
}

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn launch(command: Command) -> io::Result<Launch> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::other("Set XDG_RUNTIME_DIR to your session runtime directory.")
        })?;
    launch_in(&runtime, command)
}

pub fn launch_in(runtime: &Path, command: Command) -> io::Result<Launch> {
    let dir = runtime.join("slipway");
    fs::create_dir_all(&dir)?;
    let socket = dir.join("ipc.sock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join("ipc.lock"))?;
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => {
                return Ok(Launch::Primary(Instance {
                    _lock: lock,
                    socket,
                }));
            }
            Err(fs::TryLockError::Error(err)) => return Err(err),
            Err(fs::TryLockError::WouldBlock) => {}
        }
        match UnixStream::connect(&socket) {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(TIMEOUT))?;
                stream.write_all(&[command as u8])?;
                let mut reply = [0];
                stream.read_exact(&mut reply)?;
                if reply[0] != 1 {
                    return Err(io::Error::other("Slipway could not complete the request."));
                }
                return Ok(Launch::Forwarded);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) && start.elapsed() < TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err),
        }
    }
}

impl Instance {
    pub fn listen(&self) -> io::Result<UnixListener> {
        // Only the lock owner may remove a crashed instance's socket.
        if let Ok(meta) = fs::symlink_metadata(&self.socket)
            && meta.file_type().is_socket()
        {
            fs::remove_file(&self.socket)?;
        }
        let listener = UnixListener::bind(&self.socket)?;
        fs::set_permissions(&self.socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    }
}

pub struct Request {
    pub command: Command,
    stream: tokio::net::UnixStream,
}

impl Request {
    pub async fn accept(listener: &tokio::net::UnixListener) -> io::Result<Self> {
        let (mut stream, _) = listener.accept().await?;
        let byte = tokio::time::timeout(Duration::from_secs(1), stream.read_u8()).await??;
        let command = match byte {
            1 => Command::OpenWindow,
            2 => Command::RotateNow,
            _ => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "Unknown Slipway command",
                ));
            }
        };
        Ok(Self { command, stream })
    }

    pub async fn reply(mut self, success: bool) -> io::Result<()> {
        self.stream.write_u8(u8::from(success)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn forwards_both_commands_after_recovering_a_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let Launch::Primary(primary) = launch_in(dir.path(), Command::OpenWindow).unwrap() else {
            panic!()
        };
        drop(primary.listen().unwrap());
        let mode = fs::metadata(&primary.socket).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        drop(primary);
        let Launch::Primary(restarted) = launch_in(dir.path(), Command::OpenWindow).unwrap() else {
            panic!()
        };
        let listener = tokio::net::UnixListener::from_std(restarted.listen().unwrap()).unwrap();
        for command in [Command::OpenWindow, Command::RotateNow] {
            let runtime = dir.path().to_owned();
            let client = tokio::task::spawn_blocking(move || launch_in(&runtime, command));
            let request = Request::accept(&listener).await.unwrap();
            assert_eq!(request.command, command);
            request.reply(true).await.unwrap();
            assert!(matches!(client.await.unwrap().unwrap(), Launch::Forwarded));
        }
    }
}
