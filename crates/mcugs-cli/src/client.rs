use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use mcugs_protocol::{DaemonEvent, Request, Response, ServerFrame, exit_code};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::{CliError, CliResult};

static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

pub struct DaemonClient {
    reader: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
}

impl DaemonClient {
    pub async fn connect(socket: &Path) -> CliResult<Self> {
        let stream = UnixStream::connect(socket).await.map_err(|e| {
            CliError::new(
                exit_code::DAEMON_UNAVAILABLE,
                format!(
                    "无法连接到 mcugs daemon ({}): {e}\n请先运行 `mcugs daemon --foreground` 或 `mcugs service install` 启动守护进程。",
                    socket.display()
                ),
            )
        })?;
        let (read_half, write_half) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read_half).lines(),
            writer: write_half,
        })
    }

    pub async fn send_request(&mut self, method: &str, params: Value) -> CliResult<u64> {
        let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        let req = Request::new(id, method, params);
        let mut line = serde_json::to_string(&req)
            .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))?;
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.map_err(|e| {
            CliError::new(
                exit_code::DAEMON_UNAVAILABLE,
                format!("写入 Daemon 失败: {e}"),
            )
        })?;
        self.writer.flush().await.map_err(|e| {
            CliError::new(
                exit_code::DAEMON_UNAVAILABLE,
                format!("刷新 Daemon 流失败: {e}"),
            )
        })?;
        Ok(id)
    }

    pub async fn read_frame(&mut self) -> CliResult<Option<ServerFrame>> {
        match self.reader.next_line().await {
            Ok(Some(line)) => {
                let frame: ServerFrame = serde_json::from_str(&line).map_err(|e| {
                    CliError::new(
                        exit_code::GENERAL_ERROR,
                        format!("解析 Daemon 响应失败: {e} (原文: {line})"),
                    )
                })?;
                Ok(Some(frame))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(CliError::new(
                exit_code::DAEMON_UNAVAILABLE,
                format!("读取 Daemon 响应失败: {e}"),
            )),
        }
    }

    /// Perform a standard request/response RPC call, ignoring any interleaved push events.
    pub async fn call_raw(&mut self, method: &str, params: Value) -> CliResult<Value> {
        let id = self.send_request(method, params).await?;
        loop {
            let Some(frame) = self.read_frame().await? else {
                return Err(CliError::new(
                    exit_code::DAEMON_UNAVAILABLE,
                    "与 Daemon 的连接意外关闭",
                ));
            };
            if let ServerFrame::Response(resp) = frame
                && resp.id == id
            {
                return unwrap_response(resp);
            }
        }
    }

    pub async fn call<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> CliResult<T> {
        let val = self.call_raw(method, params).await?;
        serde_json::from_value(val).map_err(|e| {
            CliError::new(
                exit_code::GENERAL_ERROR,
                format!("反序列化 RPC 结果失败: {e}"),
            )
        })
    }

    /// Split into independent reader/writer halves for bidirectional streaming (e.g. `attach`).
    pub fn into_parts(self) -> (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf) {
        (self.reader, self.writer)
    }
}

pub fn unwrap_response(resp: Response) -> CliResult<Value> {
    if resp.ok {
        Ok(resp.result.unwrap_or(Value::Null))
    } else if let Some(err) = resp.error {
        Err(CliError::new(err.code.to_exit_code(), err.message))
    } else {
        Err(CliError::new(
            exit_code::GENERAL_ERROR,
            "未知的 Daemon 错误",
        ))
    }
}

pub async fn write_request_to_half(
    writer: &mut OwnedWriteHalf,
    method: &str,
    params: Value,
) -> CliResult<u64> {
    let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
    let req = Request::new(id, method, params);
    let mut line = serde_json::to_string(&req)
        .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| CliError::new(exit_code::DAEMON_UNAVAILABLE, format!("发送请求失败: {e}")))?;
    writer
        .flush()
        .await
        .map_err(|e| CliError::new(exit_code::DAEMON_UNAVAILABLE, format!("刷新连接失败: {e}")))?;
    Ok(id)
}

#[allow(dead_code)]
pub fn format_log_event(evt: &DaemonEvent) -> Option<String> {
    match evt {
        DaemonEvent::Log { line, .. } => Some(line.clone()),
        _ => None,
    }
}
