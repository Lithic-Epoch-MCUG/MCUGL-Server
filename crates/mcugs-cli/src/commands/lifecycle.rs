use std::io::IsTerminal;

use clap::Args;
use inquire::Confirm;
use mcugs_protocol::exit_code;
use serde_json::json;

use crate::client::DaemonClient;
use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct StartArgs {
    /// 服务器名称
    pub name: String,

    /// 等待服务器输出就绪日志 (ready_pattern) 后再返回
    #[arg(long)]
    pub wait: bool,

    /// 等待就绪的超时秒数
    #[arg(long, default_value_t = 180)]
    pub timeout: u64,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    /// 服务器名称
    pub name: String,

    /// 跳过优雅停服直接强制终止 (SIGKILL)
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct RestartArgs {
    /// 服务器名称
    pub name: String,

    /// 等待重启后的服务器就绪再返回
    #[arg(long)]
    pub wait: bool,

    /// 等待就绪超时秒数
    #[arg(long, default_value_t = 180)]
    pub timeout: u64,
}

#[derive(Debug, Args)]
pub struct KillArgs {
    /// 服务器名称
    pub name: String,
}

pub async fn start(ctx: &AppContext, args: StartArgs) -> CliResult<()> {
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let val = client
        .call_raw(
            "server.start",
            json!({
                "name": args.name,
                "wait_ready": args.wait,
                "wait_timeout_secs": args.timeout,
            }),
        )
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
    } else {
        let status = val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("starting");
        let pid = val.get("pid").and_then(|v| v.as_u64());
        println!(
            "服务器 '{}' 已启动 (状态: {}, PID: {})",
            args.name,
            status,
            pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
        );
    }
    Ok(())
}

pub async fn stop(ctx: &AppContext, args: StopArgs) -> CliResult<()> {
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let val = client
        .call_raw(
            "server.stop",
            json!({ "name": args.name, "force": args.force }),
        )
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
    } else {
        println!("服务器 '{}' 已停止。", args.name);
    }
    Ok(())
}

pub async fn restart(ctx: &AppContext, args: RestartArgs) -> CliResult<()> {
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let val = client
        .call_raw(
            "server.restart",
            json!({
                "name": args.name,
                "wait_ready": args.wait,
                "wait_timeout_secs": args.timeout,
            }),
        )
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
    } else {
        let status = val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("starting");
        let pid = val.get("pid").and_then(|v| v.as_u64());
        println!(
            "服务器 '{}' 已重启 (状态: {}, PID: {})",
            args.name,
            status,
            pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
        );
    }
    Ok(())
}

pub async fn kill(ctx: &AppContext, args: KillArgs) -> CliResult<()> {
    if !ctx.yes {
        if !std::io::stdin().is_terminal() {
            return Err(CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                "`mcugs kill` 会立即发送 SIGKILL 可能导致区块丢失，非交互模式请显式加 `-y/--yes` 确认。",
            ));
        }
        let confirmed = Confirm::new(&format!(
            "确定立即强杀服务器 '{}' (SIGKILL，可能导致未保存区块丢失)?",
            args.name
        ))
        .with_default(false)
        .prompt()
        .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))?;
        if !confirmed {
            println!("已取消强杀操作。");
            return Ok(());
        }
    }

    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let val = client
        .call_raw("server.kill", json!({ "name": args.name }))
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
    } else {
        println!("已强杀服务器 '{}'。", args.name);
    }
    Ok(())
}
