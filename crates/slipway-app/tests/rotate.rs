//! Exercise the actual CLI entry point without a session bus, display or host daemon.

use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use slipway_core::{config, ipc, state_store};
use tokio::net::UnixListener;
use tokio::process::Command;

fn cli(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_slipway"));
    command
        .env("XDG_RUNTIME_DIR", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_STATE_HOME", dir)
        .env("TS_SOCKET", dir.join("mock.sock"))
        .env("USER", "operator")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn second_launch_and_rotate_forward_before_gui_or_localapi_startup() {
    let dir = tempfile::tempdir().unwrap();
    let ipc::Launch::Primary(owner) = ipc::launch_in(dir.path(), ipc::Command::OpenWindow).unwrap()
    else {
        panic!()
    };
    let listener = UnixListener::from_std(owner.listen().unwrap()).unwrap();
    for (args, command) in [
        (vec![], ipc::Command::OpenWindow),
        (vec!["rotate"], ipc::Command::RotateNow),
    ] {
        let mut child = cli(dir.path()).args(args).spawn().unwrap();
        let request =
            tokio::time::timeout(Duration::from_secs(10), ipc::Request::accept(&listener))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(request.command, command);
        request.reply(true).await.unwrap();
        assert!(child.wait().await.unwrap().success());
    }
}

async fn localapi(listener: UnixListener, writes: Arc<Mutex<Vec<Value>>>, online: bool) {
    while let Ok((stream, _)) = listener.accept().await {
        let writes = writes.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let writes = writes.clone();
                async move {
                    let body = if request.uri().path().ends_with("/status") {
                        json!({"BackendState":"Running","Peer":{
                            "a":{"ID":"a","ExitNodeOption":true,"Online":false},
                            "b":{"ID":"b","ExitNodeOption":true,"Online":online}
                        }})
                    } else {
                        if request.method() == Method::PATCH {
                            let bytes = request.into_body().collect().await.unwrap().to_bytes();
                            writes
                                .lock()
                                .unwrap()
                                .push(serde_json::from_slice(&bytes).unwrap());
                        }
                        let active = writes
                            .lock()
                            .unwrap()
                            .last()
                            .map_or(json!("a"), |write| write["ExitNodeID"].clone());
                        json!({"WantRunning":true,"ExitNodeID":active,"OperatorUser":"operator"})
                    };
                    Ok::<_, Infallible>(Response::new(Full::new(hyper::body::Bytes::from(
                        body.to_string(),
                    ))))
                }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

async fn standalone(dir: &Path, online: bool) -> (std::process::Output, Vec<Value>) {
    let mut settings = config::SlipwayConfig::default();
    settings.notifications.enabled = false;
    config::save(&dir.join("slipway/config.toml"), &settings).unwrap();
    let socket = UnixListener::bind(dir.join("mock.sock")).unwrap();
    let writes = Arc::new(Mutex::new(vec![]));
    let server = tokio::spawn(localapi(socket, writes.clone(), online));
    let output = tokio::time::timeout(Duration::from_secs(15), cli(dir).arg("rotate").output())
        .await
        .unwrap()
        .unwrap();
    server.abort();
    (output, writes.lock().unwrap().clone())
}

#[tokio::test]
async fn standalone_writes_only_exit_prefs_and_records_the_confirmed_switch() {
    let dir = tempfile::tempdir().unwrap();
    let (output, writes) = standalone(dir.path(), true).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["ExitNodeID"], "b");
    assert!(writes[0].get("WantRunningSet").is_none());
    let state = state_store::load(&dir.path().join("slipway/state.toml")).unwrap();
    assert_eq!(state.last_node_id.unwrap().as_str(), "b");
    assert!(state.last_rotated_at.is_some());
}

#[tokio::test]
async fn standalone_keeps_current_exit_when_every_candidate_is_offline() {
    let dir = tempfile::tempdir().unwrap();
    let (output, writes) = standalone(dir.path(), false).await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("No online"));
    assert!(writes.is_empty());
}

#[tokio::test]
async fn config_typos_log_key_paths_and_still_apply_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slipway/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "allow_lan_acess = true\n[notifications]\nenabled = false\n[rotation]\nenabeld = true\n",
    )
    .unwrap();
    let output = cli(dir.path())
        .env("RUST_LOG", "warn")
        .arg("rotate")
        .output()
        .await
        .unwrap();
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(warning.contains("allow_lan_acess"), "{warning}");
    assert!(warning.contains("rotation.enabeld"), "{warning}");
    assert!(!config::load(&path).unwrap().allow_lan_access);
}
