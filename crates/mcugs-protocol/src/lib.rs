use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Standard CLI exit codes defined in the MCUGServer specification.
pub mod exit_code {
    pub const SUCCESS: i32 = 0;
    pub const GENERAL_ERROR: i32 = 1;
    pub const USAGE_OR_CONFIG_ERROR: i32 = 2;
    pub const DAEMON_UNAVAILABLE: i32 = 3;
    pub const SERVER_STATE_ERROR: i32 = 4;
    pub const NETWORK_OR_CHECKSUM_ERROR: i32 = 5;
}

/// Server lifecycle state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Crashed,
}

impl std::fmt::Display for ServerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Crashed => "crashed",
        };
        f.write_str(s)
    }
}

/// Output stream of a captured server log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

/// Single log line stored in the daemon ring buffer and streamed to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub stream: LogStream,
    pub line: String,
}

/// IPC error codes returned by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidRequest,
    UnknownMethod,
    NotFound,
    AlreadyRunning,
    NotRunning,
    InvalidState,
    ConfigError,
    IoError,
    Timeout,
    InternalError,
}

impl ErrorCode {
    pub fn to_exit_code(&self) -> i32 {
        match self {
            Self::InvalidRequest | Self::UnknownMethod | Self::ConfigError => {
                exit_code::USAGE_OR_CONFIG_ERROR
            }
            Self::NotFound | Self::AlreadyRunning | Self::NotRunning | Self::InvalidState => {
                exit_code::SERVER_STATE_ERROR
            }
            Self::IoError | Self::Timeout | Self::InternalError => exit_code::GENERAL_ERROR,
        }
    }
}

/// Structured IPC error body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
}

impl IpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for IpcError {}

/// Request frame sent from Client -> Daemon (NDJSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }
}

/// Response frame sent from Daemon -> Client in reply to a Request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, error: IpcError) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// Asynchronous push event frame sent from Daemon -> Client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    Log {
        name: String,
        seq: u64,
        ts: DateTime<Utc>,
        stream: LogStream,
        line: String,
    },
    Status {
        name: String,
        status: ServerState,
        pid: Option<u32>,
    },
    Eof {
        name: String,
    },
}

/// Unified server-to-client frame for decoding NDJSON streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerFrame {
    Response(Response),
    Event(DaemonEvent),
}

// --- Typed RPC parameter & result structs ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub version: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub socket_path: String,
    pub home_dir: String,
    pub managed_servers: usize,
    pub running_servers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub status: ServerState,
    pub pid: Option<u32>,
    pub core_kind: String,
    pub mc_version: String,
    pub memory_rss_bytes: Option<u64>,
    pub memory_max_bytes: u64,
    pub cpu_percent: Option<f32>,
    pub uptime_secs: Option<u64>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub workdir: String,
    pub restart_count: u32,
    pub last_exit_code: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerNameParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStartParams {
    pub name: String,
    #[serde(default)]
    pub wait_ready: bool,
    #[serde(default)]
    pub wait_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStopParams {
    pub name: String,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerExecParams {
    pub name: String,
    pub command: String,
    #[serde(default = "default_exec_wait_ms")]
    pub wait_ms: u64,
}

fn default_exec_wait_ms() -> u64 {
    1500
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerExecResult {
    pub name: String,
    pub command: String,
    pub output: Vec<LogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerAttachParams {
    pub name: String,
    #[serde(default = "default_history_lines")]
    pub history_lines: usize,
}

fn default_history_lines() -> usize {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStdinParams {
    pub name: String,
    pub line: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerLogsParams {
    pub name: String,
    #[serde(default = "default_logs_lines")]
    pub lines: usize,
    #[serde(default)]
    pub follow: bool,
    #[serde(default)]
    pub grep: Option<String>,
}

fn default_logs_lines() -> usize {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerLogsResult {
    pub name: String,
    pub entries: Vec<LogEntry>,
    pub following: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupCreateParams {
    pub name: String,
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRestoreParams {
    pub name: String,
    pub archive: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupPruneParams {
    pub name: String,
    #[serde(default)]
    pub keep_last: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupInfo {
    pub filename: String,
    pub path: String,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
    pub compression: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupPruneResult {
    pub deleted: Vec<String>,
    pub kept: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_request_response_roundtrip() {
        let req = Request::new(1, "server.start", serde_json::json!({ "name": "survival" }));
        let json = serde_json::to_string(&req).unwrap();
        let parsed: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, 1);
        assert_eq!(parsed.method, "server.start");

        let resp = Response::ok(1, serde_json::json!({"status": "starting"}));
        let frame_json = serde_json::to_string(&resp).unwrap();
        let frame: ServerFrame = serde_json::from_str(&frame_json).unwrap();
        match frame {
            ServerFrame::Response(r) => {
                assert!(r.ok);
                assert_eq!(r.id, 1);
            }
            _ => panic!("expected response frame"),
        }
    }

    #[test]
    fn test_event_roundtrip() {
        let evt = DaemonEvent::Log {
            name: "survival".to_string(),
            seq: 42,
            ts: Utc::now(),
            stream: LogStream::Stdout,
            line: "Done (1.2s)!".to_string(),
        };
        let json = serde_json::to_string(&evt).unwrap();
        let frame: ServerFrame = serde_json::from_str(&json).unwrap();
        match frame {
            ServerFrame::Event(DaemonEvent::Log { seq, line, .. }) => {
                assert_eq!(seq, 42);
                assert_eq!(line, "Done (1.2s)!");
            }
            _ => panic!("expected log event"),
        }
    }
}
