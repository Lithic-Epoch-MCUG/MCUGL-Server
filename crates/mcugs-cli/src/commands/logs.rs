use clap::Args;
use mcugs_protocol::{DaemonEvent, ServerFrame, ServerLogsResult};
use serde_json::json;

use crate::attach::run_attach;
use crate::client::DaemonClient;
use crate::{AppContext, CliResult};

#[derive(Debug, Args)]
pub struct AttachArgs {
    /// 服务器名称
    pub name: String,

    /// 接入时先回放的历史日志行数
    #[arg(short = 'n', long, default_value_t = 100)]
    pub history: usize,
}

#[derive(Debug, Args)]
pub struct LogsArgs {
    /// 服务器名称
    pub name: String,

    /// 显示最近 N 行日志
    #[arg(short = 'n', long, default_value_t = 100)]
    pub lines: usize,

    /// 实时追踪新增日志
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// 按正则表达式过滤日志行
    #[arg(long)]
    pub grep: Option<String>,
}

pub async fn attach(ctx: &AppContext, args: AttachArgs) -> CliResult<()> {
    run_attach(ctx, &args.name, args.history).await
}

pub async fn logs(ctx: &AppContext, args: LogsArgs) -> CliResult<()> {
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let res: ServerLogsResult = client
        .call(
            "server.logs",
            json!({
                "name": args.name,
                "lines": args.lines,
                "follow": args.follow,
                "grep": args.grep,
            }),
        )
        .await?;

    if ctx.json && !args.follow {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
        return Ok(());
    }

    for entry in &res.entries {
        if ctx.json {
            println!("{}", serde_json::to_string(entry).unwrap());
        } else {
            println!("{}", entry.line);
        }
    }

    if !args.follow {
        return Ok(());
    }

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = sigint.recv() => break,
            frame = client.read_frame() => {
                match frame? {
                    Some(ServerFrame::Event(DaemonEvent::Log { line, seq, ts, stream, name })) => {
                        if ctx.json {
                            let v = json!({
                                "event": "log",
                                "name": name,
                                "seq": seq,
                                "ts": ts,
                                "stream": stream,
                                "line": line,
                            });
                            println!("{}", serde_json::to_string(&v).unwrap());
                        } else {
                            println!("{line}");
                        }
                    }
                    Some(ServerFrame::Event(DaemonEvent::Eof { .. })) | None => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}
