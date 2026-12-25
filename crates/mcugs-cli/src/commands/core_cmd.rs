use std::io::IsTerminal;
use std::str::FromStr;

use clap::{Args, Subcommand};
use comfy_table::{Cell, Table, presets::UTF8_FULL_CONDENSED};
use indicatif::{ProgressBar, ProgressStyle};
use mcugs_core::config::{GlobalConfig, ServerRegistry};
use mcugs_core::cores::fastmirror::list_fastmirror_cores;
use mcugs_core::cores::{CoreDownloadSource, check_core_update, rollback_core, update_core};
use mcugs_core::http::build_http_client;
use mcugs_protocol::{ServerInfo, ServerState, exit_code};
use serde_json::json;

use crate::client::DaemonClient;
use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct CoreArgs {
    #[command(subcommand)]
    pub action: CoreAction,
}

#[derive(Debug, Subcommand)]
pub enum CoreAction {
    /// 列出 FastMirror 镜像站提供的所有 Minecraft 服务端核心
    List,
    /// 检查服务端核心是否有新构建可用
    Check {
        /// 服务器名称
        name: String,
        /// 可选：检查目标 MC 版本（默认当前版本）
        #[arg(long = "mc")]
        mc_version: Option<String>,
        /// 可选：指定下载源 (fastmirror | official)
        #[arg(long)]
        source: Option<String>,
    },
    /// 下载并升级服务端核心（自动校验哈希并将旧 jar 备份至 .core-backups/）
    Update {
        /// 服务器名称
        name: String,
        /// 可选：升级到指定 MC 版本
        #[arg(long = "mc")]
        mc_version: Option<String>,
        /// 可选：指定目标构建号（默认 latest）
        #[arg(long)]
        build: Option<String>,
        /// 可选：指定下载源 (fastmirror | official)
        #[arg(long)]
        source: Option<String>,
    },
    /// 将服务端核心一键回滚到 .core-backups/ 中的历史版本
    Rollback {
        /// 服务器名称
        name: String,
        /// 可选：指定要回滚的历史 jar 文件名（默认回滚到最近一次备份）
        #[arg(long)]
        file: Option<String>,
    },
}

pub async fn run(ctx: &AppContext, args: CoreArgs) -> CliResult<()> {
    match args.action {
        CoreAction::List => list_cores(ctx).await,
        CoreAction::Check {
            name,
            mc_version,
            source,
        } => check(ctx, &name, mc_version.as_deref(), source.as_deref()).await,
        CoreAction::Update {
            name,
            mc_version,
            build,
            source,
        } => {
            update(
                ctx,
                &name,
                mc_version.as_deref(),
                build.as_deref(),
                source.as_deref(),
            )
            .await
        }
        CoreAction::Rollback { name, file } => rollback(ctx, &name, file.as_deref()).await,
    }
}

async fn list_cores(ctx: &AppContext) -> CliResult<()> {
    let global_cfg = GlobalConfig::load(&ctx.paths)?;
    let client = build_http_client(&global_cfg)?;
    let cores = list_fastmirror_cores(&client, &global_cfg).await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&cores).unwrap());
        return Ok(());
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(vec!["核心名称", "分类", "推荐", "支持版本数", "主页"]);
    for c in cores {
        table.add_row(vec![
            Cell::new(c.name),
            Cell::new(c.tag),
            Cell::new(if c.recommend { "是" } else { "-" }),
            Cell::new(c.mc_versions.len()),
            Cell::new(c.homepage),
        ]);
    }
    println!("{table}");
    Ok(())
}

async fn ensure_server_stopped_if_daemon_running(ctx: &AppContext, name: &str) -> CliResult<()> {
    if let Ok(mut client) = DaemonClient::connect(&ctx.paths.socket).await
        && let Ok(info) = client
            .call::<ServerInfo>("server.status", json!({ "name": name }))
            .await
        && matches!(
            info.status,
            ServerState::Starting | ServerState::Running | ServerState::Stopping
        )
    {
        return Err(CliError::new(
            exit_code::SERVER_STATE_ERROR,
            format!("服务器 '{name}' 正在运行中，请先运行 `mcugs stop {name}` 后再更换核心 jar。"),
        ));
    }
    Ok(())
}

async fn check(
    ctx: &AppContext,
    name: &str,
    mc_version: Option<&str>,
    source: Option<&str>,
) -> CliResult<()> {
    let record = ServerRegistry::get(&ctx.paths, name)?;
    let global_cfg = GlobalConfig::load(&ctx.paths)?;
    let source_override = match source {
        Some(s) => Some(CoreDownloadSource::from_str(s)?),
        None => None,
    };
    let res = check_core_update(&record, mc_version, &global_cfg, source_override).await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
        return Ok(());
    }

    println!("核心更新检查 ({name}, 来源: {}):", res.source);
    println!(
        "  当前版本: {} {} (build: {})",
        res.kind, res.current_mc_version, res.current_build
    );
    println!(
        "  最新版本: {} {} (build: {})",
        res.kind, res.latest_mc_version, res.latest_build
    );
    if res.update_available {
        println!("  状态: 有新版本可用，可运行 `mcugs core update {name}` 升级。");
    } else {
        println!("  状态: 已是最新版本。");
    }
    Ok(())
}

async fn update(
    ctx: &AppContext,
    name: &str,
    mc_version: Option<&str>,
    build: Option<&str>,
    source: Option<&str>,
) -> CliResult<()> {
    ensure_server_stopped_if_daemon_running(ctx, name).await?;
    let mut record = ServerRegistry::get(&ctx.paths, name)?;
    let global_cfg = GlobalConfig::load(&ctx.paths)?;
    let source_override = match source {
        Some(s) => Some(CoreDownloadSource::from_str(s)?),
        None => None,
    };

    let pb = if !ctx.json && std::io::stderr().is_terminal() {
        let bar = ProgressBar::new(0);
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} 下载核心更新 [{bar:30.cyan/blue}] {bytes}/{total_bytes} ({eta})",
            )
            .unwrap()
            .progress_chars("#>-"),
        );
        Some(bar)
    } else {
        None
    };

    let mut progress_cb = |downloaded: u64, total: Option<u64>| {
        if let Some(ref bar) = pb {
            if let Some(t) = total {
                bar.set_length(t);
            }
            bar.set_position(downloaded);
        }
    };

    let res = update_core(
        &mut record,
        mc_version,
        build,
        &global_cfg,
        source_override,
        Some(&mut progress_cb),
    )
    .await?;

    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "服务器 '{name}' 核心已升级 ({}): {} -> {} (MC {}, SHA256: {})",
            res.source,
            res.previous_build,
            res.new_build,
            res.new_mc_version,
            &res.new_sha256[..12.min(res.new_sha256.len())]
        );
        if let Some(ref bak) = res.backup_jar {
            println!(
                "  旧核心已备份至 .core-backups/{bak}（可使用 `mcugs core rollback {name}` 回滚）"
            );
        }
    }
    Ok(())
}

async fn rollback(ctx: &AppContext, name: &str, file: Option<&str>) -> CliResult<()> {
    ensure_server_stopped_if_daemon_running(ctx, name).await?;
    let mut record = ServerRegistry::get(&ctx.paths, name)?;
    let res = rollback_core(&mut record, file)?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "已将服务器 '{name}' 核心回滚至 {} (MC {}, build {})。",
            res.restored_from, res.mc_version, res.build
        );
    }
    Ok(())
}
