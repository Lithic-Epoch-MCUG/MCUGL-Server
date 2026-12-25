use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use mcugs_core::paths::McugsPaths;
use mcugs_protocol::{
    BackupCreateParams, BackupPruneParams, BackupRestoreParams, DaemonEvent, DaemonInfo, ErrorCode,
    IpcError, Request, Response, ServerAttachParams, ServerExecParams, ServerLogsParams,
    ServerLogsResult, ServerNameParams, ServerStartParams, ServerStdinParams, ServerStopParams,
};
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{error, info, warn};

use crate::scheduler::spawn_backup_scheduler;
use crate::supervisor::DaemonManager;

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub auto_start: bool,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self { auto_start: true }
    }
}

/// Start the daemon Unix Domain Socket server and block until SIGINT/SIGTERM or `daemon.shutdown`.
pub async fn run_daemon(paths: McugsPaths, options: DaemonOptions) -> anyhow::Result<()> {
    paths.ensure_base_dirs()?;
    prepare_socket_path(&paths.socket).await?;

    let listener = UnixListener::bind(&paths.socket)?;
    fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;

    let (manager, mut shutdown_rx) = DaemonManager::new(paths.clone());
    let scheduler_handle = spawn_backup_scheduler(Arc::clone(&manager), shutdown_rx.clone());

    info!(
        socket = %paths.socket.display(),
        home = %paths.home.display(),
        pid = std::process::id(),
        "mcugs daemon 已启动"
    );

    if options.auto_start {
        manager.start_autostart_servers().await;
    }

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let mgr = Arc::clone(&manager);
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, mgr).await {
                                warn!(error = %err, "IPC 连接处理异常结束");
                            }
                        });
                    }
                    Err(err) => {
                        error!(error = %err, "接受 Unix Socket 连接失败");
                    }
                }
            }
            _ = sigterm.recv() => {
                info!("收到 SIGTERM，开始优雅关闭所有服务器...");
                break;
            }
            _ = sigint.recv() => {
                info!("收到 SIGINT，开始优雅关闭所有服务器...");
                break;
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("收到 daemon.shutdown 请求，开始优雅关闭所有服务器...");
                    break;
                }
            }
        }
    }

    scheduler_handle.abort();
    manager.shutdown_all().await;
    let _ = fs::remove_file(&paths.socket);
    info!("mcugs daemon 已安全退出");
    Ok(())
}

async fn prepare_socket_path(socket: &Path) -> anyhow::Result<()> {
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    if socket.exists() {
        // Check if another daemon is already listening.
        if UnixStream::connect(socket).await.is_ok() {
            anyhow::bail!(
                "Daemon 已经在运行 (socket: {})，无需重复启动",
                socket.display()
            );
        }
        fs::remove_file(socket)?;
    }
    Ok(())
}

async fn handle_connection(stream: UnixStream, manager: Arc<DaemonManager>) -> anyhow::Result<()> {
    let (read_half, write_half) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(512);

    // Dedicated writer task to serialize all outgoing NDJSON frames cleanly.
    let writer_task = tokio::spawn(async move {
        let mut writer = write_half;
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    // Track spawned streaming tasks on this connection so they abort on disconnect.
    let stream_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(Vec::new()));

    let mut reader = BufReader::new(read_half).lines();
    while let Ok(Some(raw_line)) = reader.next_line().await {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp = Response::err(
                    0,
                    IpcError::new(ErrorCode::InvalidRequest, format!("JSON 解析失败: {err}")),
                );
                let _ = send_json(&out_tx, &resp).await;
                continue;
            }
        };

        let (resp, post_send_notify) =
            dispatch_request(&req, &manager, &out_tx, &stream_tasks).await;
        if send_json(&out_tx, &resp).await.is_err() {
            break;
        }
        if let Some(trigger) = post_send_notify {
            let _ = trigger.send(());
        }
    }

    // Abort any active log/attach streaming tasks when client disconnects.
    let handles = stream_tasks.lock().await;
    for h in handles.iter() {
        h.abort();
    }
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn send_json<T: serde::Serialize>(tx: &mpsc::Sender<String>, value: &T) -> Result<(), ()> {
    let text = serde_json::to_string(value).map_err(|_| ())?;
    tx.send(text).await.map_err(|_| ())
}

async fn dispatch_request(
    req: &Request,
    manager: &Arc<DaemonManager>,
    out_tx: &mpsc::Sender<String>,
    stream_tasks: &Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
) -> (Response, Option<oneshot::Sender<()>>) {
    match handle_method(req, manager, out_tx, stream_tasks).await {
        Ok((val, trigger)) => (Response::ok(req.id, val), trigger),
        Err(err) => (Response::err(req.id, err), None),
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, IpcError> {
    serde_json::from_value(params.clone())
        .map_err(|e| IpcError::new(ErrorCode::InvalidRequest, format!("参数错误: {e}")))
}

async fn handle_method(
    req: &Request,
    manager: &Arc<DaemonManager>,
    out_tx: &mpsc::Sender<String>,
    stream_tasks: &Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
) -> Result<(Value, Option<oneshot::Sender<()>>), IpcError> {
    match req.method.as_str() {
        "daemon.ping" => Ok((json!({ "pong": true, "pid": std::process::id() }), None)),

        "daemon.info" => {
            let (managed_servers, running_servers) = manager.counts().await;
            let info = DaemonInfo {
                version: env!("CARGO_PKG_VERSION").to_string(),
                pid: std::process::id(),
                uptime_secs: manager.uptime_secs(),
                socket_path: manager.paths().socket.display().to_string(),
                home_dir: manager.paths().home.display().to_string(),
                managed_servers,
                running_servers,
            };
            Ok((serde_json::to_value(info).unwrap(), None))
        }

        "daemon.shutdown" => {
            manager.request_shutdown();
            Ok((json!({ "shutting_down": true }), None))
        }

        "server.list" => {
            let list = manager.list_servers().await?;
            Ok((serde_json::to_value(list).unwrap(), None))
        }

        "server.status" => {
            let p: ServerNameParams = parse_params(&req.params)?;
            let info = manager.server_status(&p.name).await?;
            Ok((serde_json::to_value(info).unwrap(), None))
        }

        "server.start" => {
            let p: ServerStartParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let (status, pid) = sup.start(p.wait_ready, p.wait_timeout_secs).await?;
            Ok((
                json!({
                    "name": p.name,
                    "status": status,
                    "pid": pid,
                }),
                None,
            ))
        }

        "server.stop" => {
            let p: ServerStopParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            sup.stop(p.force).await?;
            Ok((json!({ "name": p.name, "status": "stopped" }), None))
        }

        "server.restart" => {
            let p: ServerStartParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            if sup.is_active().await {
                sup.stop(false).await?;
            }
            let (status, pid) = sup.start(p.wait_ready, p.wait_timeout_secs).await?;
            Ok((
                json!({
                    "name": p.name,
                    "status": status,
                    "pid": pid,
                }),
                None,
            ))
        }

        "server.kill" => {
            let p: ServerNameParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            sup.kill().await?;
            Ok((json!({ "name": p.name, "status": "stopped" }), None))
        }

        "server.exec" => {
            let p: ServerExecParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let result = sup.exec_command(&p.command, p.wait_ms).await?;
            Ok((serde_json::to_value(result).unwrap(), None))
        }

        "server.stdin" => {
            let p: ServerStdinParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            sup.send_stdin(&p.line).await?;
            Ok((json!({ "name": p.name, "sent": true }), None))
        }

        "server.logs" => {
            let p: ServerLogsParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let grep = match p.grep.as_deref() {
                Some(pat) if !pat.is_empty() => Some(Regex::new(pat).map_err(|e| {
                    IpcError::new(ErrorCode::InvalidRequest, format!("无效的正则表达式: {e}"))
                })?),
                _ => None,
            };

            let hub = sup.log_hub();
            let mut log_rx = if p.follow {
                Some(hub.subscribe_logs())
            } else {
                None
            };
            let history = hub.recent(p.lines, grep.as_ref());
            let last_seq = history.last().map(|e| e.seq).unwrap_or(0);

            let trigger = if let Some(mut rx) = log_rx.take() {
                let (ready_tx, ready_rx) = oneshot::channel();
                let tx = out_tx.clone();
                let name = p.name.clone();
                let handle = tokio::spawn(async move {
                    let _ = ready_rx.await;
                    loop {
                        match rx.recv().await {
                            Ok(entry) => {
                                if entry.seq <= last_seq {
                                    continue;
                                }
                                if let Some(ref re) = grep
                                    && !re.is_match(&entry.line)
                                {
                                    continue;
                                }
                                let evt = DaemonEvent::Log {
                                    name: name.clone(),
                                    seq: entry.seq,
                                    ts: entry.ts,
                                    stream: entry.stream,
                                    line: entry.line,
                                };
                                if send_json(&tx, &evt).await.is_err() {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
                stream_tasks.lock().await.push(handle);
                Some(ready_tx)
            } else {
                None
            };

            let res = ServerLogsResult {
                name: p.name,
                entries: history,
                following: p.follow,
            };
            Ok((serde_json::to_value(res).unwrap(), trigger))
        }

        "server.attach" => {
            let p: ServerAttachParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let (status, pid) = sup.current_status().await;
            let hub = sup.log_hub();

            let mut log_rx = hub.subscribe_logs();
            let mut status_rx = hub.subscribe_status();
            let history = hub.recent(p.history_lines, None);
            let last_seq = history.last().map(|e| e.seq).unwrap_or(0);

            let (ready_tx, ready_rx) = oneshot::channel();
            let tx = out_tx.clone();
            let name = p.name.clone();
            let handle = tokio::spawn(async move {
                let _ = ready_rx.await;
                for entry in history {
                    let evt = DaemonEvent::Log {
                        name: name.clone(),
                        seq: entry.seq,
                        ts: entry.ts,
                        stream: entry.stream,
                        line: entry.line,
                    };
                    if send_json(&tx, &evt).await.is_err() {
                        return;
                    }
                }
                loop {
                    tokio::select! {
                        log_res = log_rx.recv() => {
                            match log_res {
                                Ok(entry) => {
                                    if entry.seq <= last_seq {
                                        continue;
                                    }
                                    let evt = DaemonEvent::Log {
                                        name: name.clone(),
                                        seq: entry.seq,
                                        ts: entry.ts,
                                        stream: entry.stream,
                                        line: entry.line,
                                    };
                                    if send_json(&tx, &evt).await.is_err() {
                                        break;
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            }
                        }
                        st_res = status_rx.recv() => {
                            match st_res {
                                Ok(upd) => {
                                    let evt = DaemonEvent::Status {
                                        name: name.clone(),
                                        status: upd.status,
                                        pid: upd.pid,
                                    };
                                    if send_json(&tx, &evt).await.is_err() {
                                        break;
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }
                }
            });
            stream_tasks.lock().await.push(handle);

            Ok((
                json!({
                    "name": p.name,
                    "status": status,
                    "pid": pid,
                    "attached": true,
                }),
                Some(ready_tx),
            ))
        }

        "backup.create" => {
            let p: BackupCreateParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let info = sup.create_backup(p.tag).await?;
            Ok((serde_json::to_value(info).unwrap(), None))
        }

        "backup.list" => {
            let p: ServerNameParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let list = sup.list_backups().await?;
            Ok((serde_json::to_value(list).unwrap(), None))
        }

        "backup.prune" => {
            let p: BackupPruneParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let res = sup.prune_backups(p.keep_last).await?;
            Ok((serde_json::to_value(res).unwrap(), None))
        }

        "backup.restore" => {
            let p: BackupRestoreParams = parse_params(&req.params)?;
            let sup = manager.get_supervisor(&p.name).await?;
            let snapshot = sup.restore_backup(&p.archive).await?;
            Ok((
                json!({
                    "name": p.name,
                    "restored": p.archive,
                    "safety_snapshot": snapshot,
                }),
                None,
            ))
        }

        other => Err(IpcError::new(
            ErrorCode::UnknownMethod,
            format!("未知的 IPC 方法: '{other}'"),
        )),
    }
}
