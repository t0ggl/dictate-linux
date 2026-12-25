use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::controller::{DictateController, StatusSnapshot};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum IpcRequest {
    Start,
    Stop,
    Toggle,
    Cancel,
    PasteLast,
    Status,
    ReloadConfig,
    ReloadVocab,
    Quit,
}

impl IpcRequest {
    pub fn should_auto_spawn(&self) -> bool {
        !matches!(
            self,
            IpcRequest::Status | IpcRequest::ReloadConfig | IpcRequest::Quit
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<serde_json::Value>,
}

impl IpcResponse {
    pub fn ok_msg(msg: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: Some(msg.into()),
            text: None,
            status: None,
        }
    }

    pub fn ok_text(text: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: None,
            text: Some(text.into()),
            status: None,
        }
    }

    pub fn ok_status(status: &StatusSnapshot) -> Self {
        Self {
            ok: true,
            message: None,
            text: None,
            status: serde_json::to_value(status).ok(),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(msg.into()),
            text: None,
            status: None,
        }
    }
}

/// Runs the Unix socket control server until `shutdown` is notified or `Quit` is received.
pub async fn serve_ipc(
    socket_path: &Path,
    controller: DictateController,
    shutdown: std::sync::Arc<Notify>,
) -> anyhow::Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if socket_path.exists() {
        // Remove stale socket file if no live listener is behind it.
        if UnixStream::connect(socket_path).await.is_err() {
            let _ = std::fs::remove_file(socket_path);
        } else {
            return Err(anyhow::anyhow!(
                "another dictate daemon is already listening on {}",
                socket_path.display()
            ));
        }
    }

    let listener = UnixListener::bind(socket_path)?;
    // Restrict socket access to the owning user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    }
    info!(socket = %socket_path.display(), "IPC socket listening");

    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _)) => {
                        let ctrl = controller.clone();
                        let stop = shutdown.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_client(stream, ctrl, stop).await {
                                debug!(error = %err, "IPC client error");
                            }
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "IPC accept failed");
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_file(socket_path);
    Ok(())
}

async fn handle_client(
    stream: UnixStream,
    controller: DictateController,
    shutdown: std::sync::Arc<Notify>,
) -> anyhow::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(());
    }

    let resp = match serde_json::from_str::<IpcRequest>(line.trim()) {
        Ok(req) => dispatch_request(req, &controller, &shutdown).await,
        Err(err) => IpcResponse::err(format!("invalid request: {err}")),
    };

    let mut payload = serde_json::to_vec(&resp)?;
    payload.push(b'\n');
    write_half.write_all(&payload).await?;
    write_half.flush().await?;
    Ok(())
}

async fn dispatch_request(
    req: IpcRequest,
    controller: &DictateController,
    shutdown: &std::sync::Arc<Notify>,
) -> IpcResponse {
    match req {
        IpcRequest::Start => match controller.start_command().await {
            Ok(()) => IpcResponse::ok_msg("recording"),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::Stop => match controller.stop_recording().await {
            Some(text) => IpcResponse::ok_text(text),
            None => IpcResponse::ok_msg("idle"),
        },
        IpcRequest::Toggle => match controller.toggle_command().await {
            Ok(out) if out == "recording" => IpcResponse::ok_msg("recording"),
            Ok(text) => IpcResponse::ok_text(text),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::Cancel => {
            controller.cancel_recording(false).await;
            IpcResponse::ok_msg("cancelled")
        }
        IpcRequest::PasteLast => match controller.paste_last().await {
            Ok(()) => IpcResponse::ok_msg("pasted"),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::Status => {
            let status = controller.status().await;
            IpcResponse::ok_status(&status)
        }
        IpcRequest::ReloadConfig => match controller.reload_config() {
            Ok(false) => IpcResponse::ok_msg("applied settings"),
            Ok(true) => IpcResponse::ok_msg(
                "applied live settings; restart daemon for model/hotkey/backend changes",
            ),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::ReloadVocab => match controller.reload_vocab() {
            Ok(count) => IpcResponse::ok_msg(format!("reloaded {count} vocabulary entries")),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::Quit => {
            shutdown.notify_waiters();
            IpcResponse::ok_msg("quitting")
        }
    }
}

/// Sends a single request to the running daemon over the Unix socket.
pub async fn send_request(socket_path: &Path, req: &IpcRequest) -> anyhow::Result<IpcResponse> {
    let stream = UnixStream::connect(socket_path).await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut payload = serde_json::to_vec(req)?;
    payload.push(b'\n');
    write_half.write_all(&payload).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(30), reader.read_line(&mut line)).await??;
    if n == 0 {
        return Err(anyhow::anyhow!("daemon closed socket without replying"));
    }
    let resp: IpcResponse = serde_json::from_str(line.trim())?;
    Ok(resp)
}

/// Sends a single request synchronously over the Unix socket (used by the settings GUI).
#[cfg(unix)]
pub fn send_request_blocking(socket_path: &Path, req: &IpcRequest) -> anyhow::Result<IpcResponse> {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixStream as StdUnixStream;

    let mut stream = StdUnixStream::connect(socket_path)?;
    let timeout = Some(Duration::from_secs(5));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let mut payload = serde_json::to_vec(req)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(anyhow::anyhow!("daemon closed socket without replying"));
    }
    let resp: IpcResponse = serde_json::from_str(line.trim())?;
    Ok(resp)
}

/// Spawns `dictate daemon` detached in the background and waits until the socket accepts connections.
pub async fn spawn_daemon_and_wait(socket_path: &Path, timeout: Duration) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    cmd.spawn()?;

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if UnixStream::connect(socket_path).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Err(anyhow::anyhow!(
        "timed out waiting for dictate daemon socket at {}",
        socket_path.display()
    ))
}
