use clap::Args;
use comfy_table::{Cell, Color, Table, presets::UTF8_FULL_CONDENSED};
use mcugs_core::jvm::format_bytes_human;
use mcugs_protocol::{ServerInfo, ServerState};
use serde_json::json;

use crate::client::DaemonClient;
use crate::{AppContext, CliResult};

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// 可选：指定单个服务器名称
    pub name: Option<String>,
}

pub async fn ps(ctx: &AppContext) -> CliResult<()> {
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let servers: Vec<ServerInfo> = client.call("server.list", json!({})).await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&servers).unwrap());
        return Ok(());
    }

    if servers.is_empty() {
        println!("暂无受管服务器。运行 `mcugs init` 创建第一个服务器。");
        return Ok(());
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(vec![
        "名称",
        "状态",
        "PID",
        "核心/版本",
        "内存 (RSS/上限)",
        "CPU%",
        "运行时长",
        "在线",
    ]);

    for s in servers {
        let status_cell = status_cell(s.status, ctx.color);
        let pid_str = s
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string());
        let core_str = format!("{} {}", s.core_kind, s.mc_version);
        let mem_str = match s.memory_rss_bytes {
            Some(rss) => format!(
                "{} / {}",
                format_bytes_human(rss),
                format_bytes_human(s.memory_max_bytes)
            ),
            None => format!("- / {}", format_bytes_human(s.memory_max_bytes)),
        };
        let cpu_str = s
            .cpu_percent
            .map(|c| format!("{c:.1}%"))
            .unwrap_or_else(|| "-".to_string());
        let uptime_str = s
            .uptime_secs
            .map(format_duration)
            .unwrap_or_else(|| "-".to_string());
        let players_str = match (s.players_online, s.players_max) {
            (Some(on), Some(max)) => format!("{on}/{max}"),
            _ => "-".to_string(),
        };

        table.add_row(vec![
            Cell::new(s.name),
            status_cell,
            Cell::new(pid_str),
            Cell::new(core_str),
            Cell::new(mem_str),
            Cell::new(cpu_str),
            Cell::new(uptime_str),
            Cell::new(players_str),
        ]);
    }

    println!("{table}");
    Ok(())
}

pub async fn status(ctx: &AppContext, args: StatusArgs) -> CliResult<()> {
    let Some(name) = args.name else {
        return ps(ctx).await;
    };

    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let info: ServerInfo = client
        .call("server.status", json!({ "name": name }))
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
        return Ok(());
    }

    println!("服务器: {}", info.name);
    println!("  状态:   {}", info.status);
    println!(
        "  PID:    {}",
        info.pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".into())
    );
    println!("  核心:   {} {}", info.core_kind, info.mc_version);
    println!("  目录:   {}", info.workdir);
    println!(
        "  内存:   {} / {}",
        info.memory_rss_bytes
            .map(format_bytes_human)
            .unwrap_or_else(|| "-".into()),
        format_bytes_human(info.memory_max_bytes)
    );
    println!(
        "  CPU:    {}",
        info.cpu_percent
            .map(|c| format!("{c:.1}%"))
            .unwrap_or_else(|| "-".into())
    );
    println!(
        "  运行时长: {}",
        info.uptime_secs
            .map(format_duration)
            .unwrap_or_else(|| "-".into())
    );
    if let (Some(on), Some(max)) = (info.players_online, info.players_max) {
        println!("  在线玩家: {on}/{max}");
    }
    if info.restart_count > 0 {
        println!("  自动重启次数: {}", info.restart_count);
    }
    if let Some(code) = info.last_exit_code {
        println!("  上次退出码: {code}");
    }
    Ok(())
}

fn status_cell(state: ServerState, use_color: bool) -> Cell {
    let cell = Cell::new(state.to_string());
    if !use_color {
        return cell;
    }
    match state {
        ServerState::Running => cell.fg(Color::Green),
        ServerState::Starting | ServerState::Stopping => cell.fg(Color::Yellow),
        ServerState::Crashed => cell.fg(Color::Red),
        ServerState::Stopped => cell.fg(Color::DarkGrey),
    }
}

pub fn format_duration(secs: u64) -> String {
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m {rem}s")
    } else if mins > 0 {
        format!("{mins}m {rem}s")
    } else {
        format!("{rem}s")
    }
}
