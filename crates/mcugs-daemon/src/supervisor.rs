use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mcugs_core::backup::{
    create_backup_archive, list_backups as core_list_backups, prune_backups as core_prune_backups,
    restore_backup as core_restore_backup,
};
use mcugs_core::config::{CoreKind, RestartPolicy, ServerConfig, ServerRecord, ServerRegistry};
use mcugs_core::java::resolve_java_binary;
use mcugs_core::jvm::{build_jvm_args, parse_memory_bytes};
use mcugs_core::paths::McugsPaths;
use mcugs_core::ping::ping_localhost_players;
use mcugs_core::properties::read_server_port;
use mcugs_protocol::{
    BackupInfo, BackupPruneResult, ErrorCode, IpcError, LogEntry, LogStream, ServerExecResult,
    ServerInfo, ServerState,
};
use regex::Regex;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, Notify, watch};
use tracing::{error, info, warn};

use crate::log_hub::{DEFAULT_RING_CAPACITY, LogHub};

struct RuntimeState {
    status: ServerState,
    pid: Option<u32>,
    stdin: Option<ChildStdin>,
    started_at: Option<Instant>,
    last_exit_code: Option<i32>,
    restart_timestamps: VecDeque<Instant>,
    total_restarts: u32,
    stop_requested: bool,
    /// Generation counter incremented on every start to avoid stale waiter races.
    generation: u64,
    /// Cancellation notifier for pending backoff restart sleep.
    cancel_restart: Option<Arc<Notify>>,
    /// Broadcast signal notified whenever process exits and reaches Stopped/Crashed.
    exit_notify: Arc<Notify>,
    /// Cached latest config snapshot.
    config: ServerConfig,
    /// Directory containing `mcug.toml`.
    config_dir: PathBuf,
}

pub struct ServerSupervisor {
    name: String,
    paths: McugsPaths,
    log_hub: Arc<LogHub>,
    state: Mutex<RuntimeState>,
}

impl ServerSupervisor {
    pub fn new(record: ServerRecord, paths: McugsPaths) -> Arc<Self> {
        Arc::new(Self {
            name: record.name,
            paths,
            log_hub: Arc::new(LogHub::new(DEFAULT_RING_CAPACITY)),
            state: Mutex::new(RuntimeState {
                status: ServerState::Stopped,
                pid: None,
                stdin: None,
                started_at: None,
                last_exit_code: None,
                restart_timestamps: VecDeque::new(),
                total_restarts: 0,
                stop_requested: false,
                generation: 0,
                cancel_restart: None,
                exit_notify: Arc::new(Notify::new()),
                config: record.config,
                config_dir: record.dir,
            }),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn log_hub(&self) -> Arc<LogHub> {
        Arc::clone(&self.log_hub)
    }

    /// Reload `mcug.toml` from disk if present.
    pub async fn reload_config(&self) -> Result<ServerConfig, IpcError> {
        let record = ServerRegistry::get(&self.paths, &self.name).map_err(|e| {
            IpcError::new(ErrorCode::ConfigError, format!("加载服务器配置失败: {e}"))
        })?;
        let mut st = self.state.lock().await;
        st.config = record.config.clone();
        st.config_dir = record.dir;
        Ok(record.config)
    }

    pub async fn current_status(&self) -> (ServerState, Option<u32>) {
        let st = self.state.lock().await;
        (st.status, st.pid)
    }

    pub async fn info(&self, sys: &Mutex<System>) -> ServerInfo {
        let (status, pid, cfg, workdir, started_at, total_restarts, last_exit_code) = {
            let st = self.state.lock().await;
            (
                st.status,
                st.pid,
                st.config.clone(),
                st.config.resolve_workdir(&st.config_dir),
                st.started_at,
                st.total_restarts,
                st.last_exit_code,
            )
        };

        let memory_max_bytes = parse_memory_bytes(&cfg.jvm.memory_max).unwrap_or(0);
        let uptime_secs = if matches!(status, ServerState::Starting | ServerState::Running) {
            started_at.map(|t| t.elapsed().as_secs())
        } else {
            None
        };

        let (memory_rss_bytes, cpu_percent) = if let Some(pid_num) = pid {
            let mut s = sys.lock().await;
            let spid = Pid::from_u32(pid_num);
            s.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[spid]),
                true,
                ProcessRefreshKind::nothing().with_memory().with_cpu(),
            );
            if let Some(proc_info) = s.process(spid) {
                (Some(proc_info.memory()), Some(proc_info.cpu_usage()))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let (players_online, players_max) = if status == ServerState::Running {
            let port = read_server_port(&workdir);
            match ping_localhost_players(port, Duration::from_millis(200)).await {
                Some(pc) => (Some(pc.online), Some(pc.max)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        ServerInfo {
            name: self.name.clone(),
            status,
            pid,
            core_kind: cfg.core.kind.to_string(),
            mc_version: cfg.core.mc_version,
            memory_rss_bytes,
            memory_max_bytes,
            cpu_percent,
            uptime_secs,
            players_online,
            players_max,
            workdir: workdir.display().to_string(),
            restart_count: total_restarts,
            last_exit_code,
        }
    }

    /// Start the server. If `wait_ready` is true, wait until `ready_pattern` matches or timeout.
    pub async fn start(
        self: &Arc<Self>,
        wait_ready: bool,
        wait_timeout_secs: Option<u64>,
    ) -> Result<(ServerState, Option<u32>), IpcError> {
        // Reload config before starting so edits are picked up.
        let cfg = self.reload_config().await?;

        if !cfg.server.eula_accepted {
            return Err(IpcError::new(
                ErrorCode::ConfigError,
                format!(
                    "服务器 '{}' 尚未接受 Minecraft EULA，请在 mcug.toml 设置 eula_accepted = true",
                    self.name
                ),
            ));
        }

        let mut status_rx = self.log_hub.subscribe_status();
        let pid = self.spawn_process(false).await?;

        if !wait_ready {
            return Ok((ServerState::Starting, Some(pid)));
        }

        let timeout = Duration::from_secs(wait_timeout_secs.unwrap_or(180));
        let deadline = tokio::time::Instant::now() + timeout;

        loop {
            let (cur_status, cur_pid) = self.current_status().await;
            match cur_status {
                ServerState::Running => return Ok((cur_status, cur_pid)),
                ServerState::Stopped | ServerState::Crashed => {
                    return Err(IpcError::new(
                        ErrorCode::InvalidState,
                        format!("服务器 '{}' 在就绪前已退出 (状态: {cur_status})", self.name),
                    ));
                }
                _ => {}
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::new(
                    ErrorCode::Timeout,
                    format!(
                        "等待服务器 '{}' 就绪超时 ({}s)",
                        self.name,
                        timeout.as_secs()
                    ),
                ));
            }

            match tokio::time::timeout(remaining, status_rx.recv()).await {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => continue,
                Err(_) => {
                    return Err(IpcError::new(
                        ErrorCode::Timeout,
                        format!(
                            "等待服务器 '{}' 就绪超时 ({}s)",
                            self.name,
                            timeout.as_secs()
                        ),
                    ));
                }
            }
        }
    }

    fn spawn_process<'a>(
        self: &'a Arc<Self>,
        is_restart: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, IpcError>> + Send + 'a>>
    {
        Box::pin(async move {
            let (cfg, workdir, generation) = {
                let mut st = self.state.lock().await;
                if !is_restart
                    && matches!(
                        st.status,
                        ServerState::Starting | ServerState::Running | ServerState::Stopping
                    )
                {
                    return Err(IpcError::new(
                        ErrorCode::AlreadyRunning,
                        format!("服务器 '{}' 已经在运行中 (状态: {})", self.name, st.status),
                    ));
                }

                if let Some(cancel) = st.cancel_restart.take() {
                    cancel.notify_waiters();
                }

                let cfg = st.config.clone();
                let workdir = cfg.resolve_workdir(&st.config_dir);

                if !is_restart {
                    st.restart_timestamps.clear();
                }
                st.stop_requested = false;
                st.generation += 1;
                let generation = st.generation;
                (cfg, workdir, generation)
            };

            fs::create_dir_all(&workdir).map_err(|e| {
                IpcError::new(
                    ErrorCode::IoError,
                    format!("创建工作目录 {} 失败: {e}", workdir.display()),
                )
            })?;

            // Ensure eula.txt exists when accepted.
            let eula_path = workdir.join("eula.txt");
            if cfg.server.eula_accepted && !eula_path.exists() {
                let _ = fs::write(&eula_path, "# Managed by MCUGServer (mcugs)\neula=true\n");
            }

            let java_bin = resolve_java_binary(&cfg, &self.paths)
                .map_err(|e| IpcError::new(ErrorCode::ConfigError, e.to_string()))?;

            let mut args = build_jvm_args(&cfg.jvm)
                .map_err(|e| IpcError::new(ErrorCode::ConfigError, e.to_string()))?;

            if !cfg.core.jar.trim().is_empty() {
                let jar_path = workdir.join(&cfg.core.jar);
                if !jar_path.exists() && cfg.core.kind != CoreKind::Custom {
                    return Err(IpcError::new(
                        ErrorCode::ConfigError,
                        format!("找不到服务端核心文件: {}", jar_path.display()),
                    ));
                }
                args.push("-jar".to_string());
                args.push(cfg.core.jar.clone());
                args.push("nogui".to_string());
            } else if cfg.core.kind == CoreKind::Custom {
                // For custom executable with empty jar, pass only extra_args directly.
                args = cfg.jvm.extra_args.clone();
            }

            let mut cmd = Command::new(&java_bin);
            cmd.args(&args)
                .current_dir(&workdir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(false);

            let mut child: Child = cmd.spawn().map_err(|e| {
                IpcError::new(
                    ErrorCode::IoError,
                    format!("启动进程 {} 失败: {e}", java_bin.display()),
                )
            })?;

            let pid = child
                .id()
                .ok_or_else(|| IpcError::new(ErrorCode::InternalError, "无法获取子进程 PID"))?;

            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            let ready_regex = if cfg.lifecycle.ready_pattern.trim().is_empty() {
                None
            } else {
                Regex::new(&cfg.lifecycle.ready_pattern).ok()
            };

            let initial_status = if ready_regex.is_none() {
                ServerState::Running
            } else {
                ServerState::Starting
            };

            {
                let mut st = self.state.lock().await;
                st.status = initial_status;
                st.pid = Some(pid);
                st.stdin = stdin;
                st.started_at = Some(Instant::now());
                st.last_exit_code = None;
            }

            self.log_hub.push(
                LogStream::System,
                format!(
                    "[mcugs] 启动服务器 '{}' (PID: {}, 命令: {} {})",
                    self.name,
                    pid,
                    java_bin.display(),
                    args.join(" ")
                ),
            );
            self.log_hub.emit_status(initial_status, Some(pid));

            let daemon_log_path = workdir.join("logs/mcugs-daemon.log");
            let _ = fs::create_dir_all(workdir.join("logs"));

            // Spawn stdout reader
            if let Some(out) = stdout {
                let sup = Arc::clone(self);
                let re = ready_regex.clone();
                let log_file = daemon_log_path.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(out).lines();
                    while let Ok(Some(line)) = reader.next_line().await {
                        append_disk_log(&log_file, &line);
                        sup.log_hub.push(LogStream::Stdout, line.clone());
                        if let Some(ref pattern) = re
                            && pattern.is_match(&line)
                        {
                            sup.mark_running(generation, pid).await;
                        }
                    }
                });
            }

            // Spawn stderr reader
            if let Some(err) = stderr {
                let sup = Arc::clone(self);
                let re = ready_regex;
                let log_file = daemon_log_path;
                tokio::spawn(async move {
                    let mut reader = BufReader::new(err).lines();
                    while let Ok(Some(line)) = reader.next_line().await {
                        append_disk_log(&log_file, &line);
                        sup.log_hub.push(LogStream::Stderr, line.clone());
                        if let Some(ref pattern) = re
                            && pattern.is_match(&line)
                        {
                            sup.mark_running(generation, pid).await;
                        }
                    }
                });
            }

            // Spawn process waiter & restart policy handler
            let sup = Arc::clone(self);
            tokio::spawn(async move {
                let exit_status = child.wait().await;
                let exit_code = exit_status.ok().and_then(|s| s.code());
                sup.handle_process_exit(generation, exit_code).await;
            });

            Ok(pid)
        })
    }

    async fn mark_running(&self, generation: u64, pid: u32) {
        let mut st = self.state.lock().await;
        if st.generation == generation && st.status == ServerState::Starting {
            st.status = ServerState::Running;
            drop(st);
            self.log_hub.emit_status(ServerState::Running, Some(pid));
            info!(server = %self.name, pid, "服务器已就绪");
        }
    }

    async fn handle_process_exit(self: &Arc<Self>, generation: u64, exit_code: Option<i32>) {
        let restart_plan = {
            let mut st = self.state.lock().await;
            if st.generation != generation {
                return;
            }
            st.pid = None;
            st.stdin = None;
            st.last_exit_code = exit_code;

            let was_stop_requested = st.stop_requested || st.status == ServerState::Stopping;
            if was_stop_requested {
                st.status = ServerState::Stopped;
                st.started_at = None;
                let notify = Arc::clone(&st.exit_notify);
                drop(st);
                self.log_hub.push(
                    LogStream::System,
                    format!(
                        "[mcugs] 服务器 '{}' 已停止 (exit={:?})",
                        self.name, exit_code
                    ),
                );
                self.log_hub.emit_status(ServerState::Stopped, None);
                notify.notify_waiters();
                return;
            }

            let is_failure = exit_code != Some(0);
            let policy = st.config.restart.policy;
            let should_restart = match policy {
                RestartPolicy::Never => false,
                RestartPolicy::Always => true,
                RestartPolicy::OnFailure => is_failure,
            };

            if !should_restart {
                let final_state = if is_failure {
                    ServerState::Crashed
                } else {
                    ServerState::Stopped
                };
                st.status = final_state;
                st.started_at = None;
                let notify = Arc::clone(&st.exit_notify);
                drop(st);
                self.log_hub.push(
                    LogStream::System,
                    format!(
                        "[mcugs] 服务器 '{}' 已退出 (exit={:?}, 状态={})",
                        self.name, exit_code, final_state
                    ),
                );
                self.log_hub.emit_status(final_state, None);
                notify.notify_waiters();
                return;
            }

            // Evaluate retry budget inside window_secs
            let now = Instant::now();
            let window = Duration::from_secs(st.config.restart.window_secs.max(1));
            while let Some(&front) = st.restart_timestamps.front() {
                if now.duration_since(front) > window {
                    st.restart_timestamps.pop_front();
                } else {
                    break;
                }
            }

            let max_retries = st.config.restart.max_retries;
            if (st.restart_timestamps.len() as u32) >= max_retries {
                st.status = ServerState::Crashed;
                st.started_at = None;
                let notify = Arc::clone(&st.exit_notify);
                drop(st);
                self.log_hub.push(
                    LogStream::System,
                    format!(
                        "[mcugs] 服务器 '{}' 在 {}s 内连续崩溃达到上限 ({} 次)，停止自动重启",
                        self.name,
                        window.as_secs(),
                        max_retries
                    ),
                );
                self.log_hub.emit_status(ServerState::Crashed, None);
                notify.notify_waiters();
                return;
            }

            let attempt_idx = st.restart_timestamps.len();
            st.restart_timestamps.push_back(now);
            st.total_restarts += 1;
            let delay_secs = st
                .config
                .restart
                .backoff_secs
                .get(attempt_idx)
                .or_else(|| st.config.restart.backoff_secs.last())
                .copied()
                .unwrap_or(5);

            let cancel = Arc::new(Notify::new());
            st.cancel_restart = Some(Arc::clone(&cancel));
            st.status = ServerState::Starting;
            (delay_secs, attempt_idx + 1, max_retries, cancel)
        };

        let (delay_secs, attempt_num, max_retries, cancel) = restart_plan;
        self.log_hub.push(
            LogStream::System,
            format!(
                "[mcugs] 服务器 '{}' 异常退出 (exit={:?})，将于 {}s 后执行第 {}/{} 次自动重启",
                self.name, exit_code, delay_secs, attempt_num, max_retries
            ),
        );
        self.log_hub.emit_status(ServerState::Starting, None);

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {},
            _ = cancel.notified() => {
                let mut st = self.state.lock().await;
                if st.stop_requested {
                    st.status = ServerState::Stopped;
                    st.started_at = None;
                    let notify = Arc::clone(&st.exit_notify);
                    drop(st);
                    self.log_hub.emit_status(ServerState::Stopped, None);
                    notify.notify_waiters();
                }
                return;
            }
        }

        // Check if stop was requested right before respawning
        {
            let st = self.state.lock().await;
            if st.stop_requested || st.generation != generation {
                return;
            }
        }

        if let Err(err) = self.spawn_process(true).await {
            error!(server = %self.name, error = %err, "自动重启失败");
            let mut st = self.state.lock().await;
            st.status = ServerState::Crashed;
            st.started_at = None;
            let notify = Arc::clone(&st.exit_notify);
            drop(st);
            self.log_hub
                .push(LogStream::System, format!("[mcugs] 自动重启失败: {err}"));
            self.log_hub.emit_status(ServerState::Crashed, None);
            notify.notify_waiters();
        }
    }

    /// Gracefully stop the server: send `stop_command` -> wait `stop_timeout_secs` -> SIGTERM -> SIGKILL.
    pub async fn stop(&self, force: bool) -> Result<(), IpcError> {
        let (pid, stop_cmd, stop_timeout, exit_notify) = {
            let mut st = self.state.lock().await;
            if let Some(cancel) = st.cancel_restart.take() {
                st.stop_requested = true;
                cancel.notify_waiters();
            }

            if matches!(st.status, ServerState::Stopped | ServerState::Crashed) && st.pid.is_none()
            {
                return Err(IpcError::new(
                    ErrorCode::NotRunning,
                    format!("服务器 '{}' 当前未在运行", self.name),
                ));
            }

            st.stop_requested = true;
            st.status = ServerState::Stopping;
            (
                st.pid,
                st.config.lifecycle.stop_command.clone(),
                Duration::from_secs(st.config.lifecycle.stop_timeout_secs),
                Arc::clone(&st.exit_notify),
            )
        };

        self.log_hub.emit_status(ServerState::Stopping, pid);

        let Some(pid) = pid else {
            let mut st = self.state.lock().await;
            st.status = ServerState::Stopped;
            st.started_at = None;
            drop(st);
            self.log_hub.emit_status(ServerState::Stopped, None);
            return Ok(());
        };

        if force {
            self.log_hub.push(
                LogStream::System,
                format!(
                    "[mcugs] 强制停止服务器 '{}' (SIGKILL -> PID {pid})",
                    self.name
                ),
            );
            send_signal(pid, libc::SIGKILL);
            let _ = tokio::time::timeout(Duration::from_secs(5), exit_notify.notified()).await;
            return Ok(());
        }

        // Step 1: Send graceful stop command over stdin.
        self.log_hub.push(
            LogStream::System,
            format!("[mcugs] 正在优雅停服 '{}' (发送 `{stop_cmd}`)", self.name),
        );
        let _ = self.send_stdin(&stop_cmd).await;

        // Wait until process exits or stop_timeout elapses.
        if self.wait_until_stopped(&exit_notify, stop_timeout).await {
            return Ok(());
        }

        // Step 2: Escalate to SIGTERM
        warn!(server = %self.name, pid, "优雅停服超时，发送 SIGTERM");
        self.log_hub.push(
            LogStream::System,
            format!(
                "[mcugs] 优雅停服超时 ({}s)，发送 SIGTERM 给 PID {pid}",
                stop_timeout.as_secs()
            ),
        );
        send_signal(pid, libc::SIGTERM);

        if self
            .wait_until_stopped(&exit_notify, Duration::from_secs(5))
            .await
        {
            return Ok(());
        }

        // Step 3: Escalate to SIGKILL
        warn!(server = %self.name, pid, "SIGTERM 超时，发送 SIGKILL");
        self.log_hub.push(
            LogStream::System,
            format!("[mcugs] SIGTERM 超时，发送 SIGKILL 给 PID {pid}"),
        );
        send_signal(pid, libc::SIGKILL);
        let _ = self
            .wait_until_stopped(&exit_notify, Duration::from_secs(5))
            .await;

        Ok(())
    }

    async fn wait_until_stopped(&self, notify: &Arc<Notify>, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            {
                let st = self.state.lock().await;
                if st.pid.is_none()
                    && matches!(st.status, ServerState::Stopped | ServerState::Crashed)
                {
                    return true;
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let _ =
                tokio::time::timeout(remaining.min(Duration::from_millis(200)), notify.notified())
                    .await;
        }
    }

    pub async fn kill(&self) -> Result<(), IpcError> {
        self.stop(true).await
    }

    pub async fn send_stdin(&self, line: &str) -> Result<(), IpcError> {
        let mut st = self.state.lock().await;
        let Some(ref mut stdin) = st.stdin else {
            return Err(IpcError::new(
                ErrorCode::NotRunning,
                format!("服务器 '{}' 当前未在运行，无法写入命令", self.name),
            ));
        };
        let payload = format!("{}\n", line.trim_end_matches(['\r', '\n']));
        stdin
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| IpcError::new(ErrorCode::IoError, format!("写入 stdin 失败: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| IpcError::new(ErrorCode::IoError, format!("刷新 stdin 失败: {e}")))?;
        Ok(())
    }

    /// Execute a single command via stdin and collect output lines over `wait_ms`.
    pub async fn exec_command(
        &self,
        command: &str,
        wait_ms: u64,
    ) -> Result<ServerExecResult, IpcError> {
        let mut rx = self.log_hub.subscribe_logs();
        self.send_stdin(command).await?;

        let mut output: Vec<LogEntry> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms.max(50));

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(entry)) => {
                    if entry.stream != LogStream::System {
                        output.push(entry);
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Err(_) => break,
            }
        }

        Ok(ServerExecResult {
            name: self.name.clone(),
            command: command.to_string(),
            output,
        })
    }

    pub async fn is_active(&self) -> bool {
        let st = self.state.lock().await;
        matches!(
            st.status,
            ServerState::Starting | ServerState::Running | ServerState::Stopping
        ) || st.pid.is_some()
    }

    /// Perform a safe hot backup (if running: `save-off` -> `save-all flush` -> archive -> ALWAYS `save-on`).
    pub async fn create_backup(&self, tag: Option<String>) -> Result<BackupInfo, IpcError> {
        let cfg = self.reload_config().await?;
        let (workdir, is_running) = {
            let st = self.state.lock().await;
            let wd = st.config.resolve_workdir(&st.config_dir);
            let running = matches!(st.status, ServerState::Starting | ServerState::Running)
                && st.stdin.is_some();
            (wd, running)
        };

        let backup_dir = self.paths.server_backups_dir(&self.name);
        let backup_cfg = cfg.backup.clone();
        let server_name = self.name.clone();

        if !is_running {
            return tokio::task::spawn_blocking(move || {
                create_backup_archive(
                    &workdir,
                    &backup_dir,
                    &server_name,
                    &backup_cfg,
                    tag.as_deref(),
                )
            })
            .await
            .map_err(|e| IpcError::new(ErrorCode::InternalError, format!("备份任务异常: {e}")))?
            .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()));
        }

        // Subscribe BEFORE sending save-off / save-all flush so we never miss the flush log.
        let mut rx = self.log_hub.subscribe_logs();
        self.log_hub.push(
            LogStream::System,
            format!(
                "[mcugs] 开始对运行中的服务器 '{}' 执行安全热备份",
                self.name
            ),
        );

        self.send_stdin("save-off").await?;

        // Run flush + archive inside a block so `save-on` is GUARANTEED to execute afterwards.
        let backup_result: Result<BackupInfo, IpcError> = async {
            self.send_stdin("save-all flush").await?;

            let flush_re = Regex::new(r"(?i)(Saved the game|Saved the world|Finished saving)")
                .expect("valid static regex");
            let flush_timeout = Duration::from_secs(backup_cfg.flush_timeout_secs.max(1));
            let deadline = tokio::time::Instant::now() + flush_timeout;

            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    warn!(server = %self.name, "等待 save-all flush 完成日志超时，继续执行归档");
                    break;
                }
                match tokio::time::timeout(remaining, rx.recv()).await {
                    Ok(Ok(entry)) if flush_re.is_match(&entry.line) => break,
                    Ok(Ok(_)) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    Err(_) => break,
                }
            }

            tokio::task::spawn_blocking(move || {
                create_backup_archive(
                    &workdir,
                    &backup_dir,
                    &server_name,
                    &backup_cfg,
                    tag.as_deref(),
                )
            })
            .await
            .map_err(|e| IpcError::new(ErrorCode::InternalError, format!("备份任务异常: {e}")))?
            .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()))
        }
        .await;

        // FINALLY: Always re-enable autosave regardless of backup outcome!
        if let Err(err) = self.send_stdin("save-on").await {
            warn!(server = %self.name, error = %err, "备份结束后恢复 save-on 失败");
        } else {
            self.log_hub.push(
                LogStream::System,
                format!("[mcugs] 已恢复服务器 '{}' 的自动存盘 (save-on)", self.name),
            );
        }

        backup_result
    }

    pub async fn list_backups(&self) -> Result<Vec<BackupInfo>, IpcError> {
        let backup_dir = self.paths.server_backups_dir(&self.name);
        tokio::task::spawn_blocking(move || core_list_backups(&backup_dir))
            .await
            .map_err(|e| IpcError::new(ErrorCode::InternalError, e.to_string()))?
            .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()))
    }

    pub async fn prune_backups(
        &self,
        keep_last_override: Option<usize>,
    ) -> Result<BackupPruneResult, IpcError> {
        let cfg = self.reload_config().await?;
        let keep_last = keep_last_override.unwrap_or(cfg.backup.keep_last);
        let backup_dir = self.paths.server_backups_dir(&self.name);
        tokio::task::spawn_blocking(move || core_prune_backups(&backup_dir, keep_last))
            .await
            .map_err(|e| IpcError::new(ErrorCode::InternalError, e.to_string()))?
            .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()))
    }

    pub async fn restore_backup(&self, archive: &str) -> Result<BackupInfo, IpcError> {
        if self.is_active().await {
            return Err(IpcError::new(
                ErrorCode::InvalidState,
                format!(
                    "服务器 '{}' 正在运行中，无法执行备份恢复！请先运行 `mcugs stop {}`",
                    self.name, self.name
                ),
            ));
        }

        let cfg = self.reload_config().await?;
        let workdir = {
            let st = self.state.lock().await;
            st.config.resolve_workdir(&st.config_dir)
        };
        let backup_dir = self.paths.server_backups_dir(&self.name);
        let server_name = self.name.clone();
        let archive_owned = archive.to_string();

        tokio::task::spawn_blocking(move || {
            core_restore_backup(
                &workdir,
                &backup_dir,
                &server_name,
                &cfg.backup,
                &archive_owned,
            )
        })
        .await
        .map_err(|e| IpcError::new(ErrorCode::InternalError, e.to_string()))?
        .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()))
    }
}

fn send_signal(pid: u32, sig: libc::c_int) {
    // SAFETY: libc::kill with a valid child PID and POSIX signal constant.
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

fn append_disk_log(path: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// Manages all servers inside a single daemon process.
pub struct DaemonManager {
    paths: McugsPaths,
    started_at: Instant,
    supervisors: Mutex<HashMap<String, Arc<ServerSupervisor>>>,
    sys: Mutex<System>,
    shutdown_tx: watch::Sender<bool>,
}

impl DaemonManager {
    pub fn new(paths: McugsPaths) -> (Arc<Self>, watch::Receiver<bool>) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mgr = Arc::new(Self {
            paths,
            started_at: Instant::now(),
            supervisors: Mutex::new(HashMap::new()),
            sys: Mutex::new(System::new()),
            shutdown_tx,
        });
        (mgr, shutdown_rx)
    }

    pub fn paths(&self) -> &McugsPaths {
        &self.paths
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Synchronize supervisors map with disk registry (adds newly created servers, keeps running ones).
    pub async fn sync_registry(&self) -> Result<(), IpcError> {
        let records = ServerRegistry::list(&self.paths)
            .map_err(|e| IpcError::new(ErrorCode::IoError, e.to_string()))?;

        let mut map = self.supervisors.lock().await;
        for rec in records {
            map.entry(rec.name.clone())
                .or_insert_with(|| ServerSupervisor::new(rec, self.paths.clone()));
        }
        Ok(())
    }

    pub async fn get_supervisor(&self, name: &str) -> Result<Arc<ServerSupervisor>, IpcError> {
        {
            let map = self.supervisors.lock().await;
            if let Some(sup) = map.get(name) {
                return Ok(Arc::clone(sup));
            }
        }
        // Try loading freshly initialized server from disk.
        let rec = ServerRegistry::get(&self.paths, name)
            .map_err(|_| IpcError::new(ErrorCode::NotFound, format!("服务器 '{name}' 不存在")))?;
        let mut map = self.supervisors.lock().await;
        let sup = map
            .entry(rec.name.clone())
            .or_insert_with(|| ServerSupervisor::new(rec, self.paths.clone()));
        Ok(Arc::clone(sup))
    }

    pub async fn list_servers(&self) -> Result<Vec<ServerInfo>, IpcError> {
        self.sync_registry().await?;
        let sups: Vec<Arc<ServerSupervisor>> = {
            let map = self.supervisors.lock().await;
            let mut vals: Vec<_> = map.values().cloned().collect();
            vals.sort_by(|a, b| a.name().cmp(b.name()));
            vals
        };

        let mut result = Vec::with_capacity(sups.len());
        for sup in sups {
            result.push(sup.info(&self.sys).await);
        }
        Ok(result)
    }

    pub async fn server_status(&self, name: &str) -> Result<ServerInfo, IpcError> {
        let sup = self.get_supervisor(name).await?;
        Ok(sup.info(&self.sys).await)
    }

    pub async fn counts(&self) -> (usize, usize) {
        let _ = self.sync_registry().await;
        let sups: Vec<Arc<ServerSupervisor>> = {
            let map = self.supervisors.lock().await;
            map.values().cloned().collect()
        };
        let total = sups.len();
        let mut running = 0;
        for sup in sups {
            if sup.is_active().await {
                running += 1;
            }
        }
        (total, running)
    }

    /// Start all servers configured with `auto_start = true`.
    pub async fn start_autostart_servers(&self) {
        if let Err(err) = self.sync_registry().await {
            warn!(error = %err, "启动自动拉起服务器前同步注册表失败");
            return;
        }
        let sups: Vec<Arc<ServerSupervisor>> = {
            let map = self.supervisors.lock().await;
            map.values().cloned().collect()
        };
        for sup in sups {
            if let Ok(cfg) = sup.reload_config().await
                && cfg.server.auto_start
            {
                info!(server = %sup.name(), "auto_start=true，正在自动拉起");
                if let Err(err) = sup.start(false, None).await {
                    error!(server = %sup.name(), error = %err, "自动拉起服务器失败");
                }
            }
        }
    }

    /// Gracefully stop every active server concurrently before daemon exit.
    pub async fn shutdown_all(&self) {
        let sups: Vec<Arc<ServerSupervisor>> = {
            let map = self.supervisors.lock().await;
            map.values().cloned().collect()
        };
        let mut tasks = Vec::new();
        for sup in sups {
            if sup.is_active().await {
                info!(server = %sup.name(), "守护进程退出，正在优雅关闭服务器");
                tasks.push(async move {
                    if let Err(err) = sup.stop(false).await {
                        warn!(server = %sup.name(), error = %err, "关闭服务器时出错");
                    }
                });
            }
        }
        futures_util::future::join_all(tasks).await;
    }
}
