use std::io::IsTerminal;

use clap::{Args, Subcommand};
use comfy_table::{Cell, Table, presets::UTF8_FULL_CONDENSED};
use inquire::Confirm;
use mcugs_core::backup::{
    create_backup_archive, list_backups as local_list_backups,
    prune_backups as local_prune_backups, restore_backup as local_restore_backup,
};
use mcugs_core::config::ServerRegistry;
use mcugs_core::jvm::format_bytes_human;
use mcugs_protocol::{BackupInfo, BackupPruneResult, exit_code};
use serde_json::{Value, json};

use crate::client::DaemonClient;
use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct BackupArgs {
    #[command(subcommand)]
    pub action: BackupAction,
}

#[derive(Debug, Subcommand)]
pub enum BackupAction {
    /// 创建备份（运行中自动执行 save-off -> save-all flush -> 归档 -> save-on）
    Create {
        /// 服务器名称
        name: String,
        /// 可选的自定义备份标签
        #[arg(long)]
        tag: Option<String>,
    },
    /// 列出服务器的全部备份归档
    List {
        /// 服务器名称
        name: String,
    },
    /// 从指定备份归档恢复（要求服务器已停止，恢复前自动创建安全快照）
    Restore {
        /// 服务器名称
        name: String,
        /// 备份文件名或完整路径
        archive: String,
    },
    /// 按保留策略清理过期备份
    Prune {
        /// 服务器名称
        name: String,
        /// 覆盖 mcug.toml 中的 keep_last
        #[arg(long)]
        keep_last: Option<usize>,
    },
}

pub async fn run(ctx: &AppContext, args: BackupArgs) -> CliResult<()> {
    match args.action {
        BackupAction::Create { name, tag } => create(ctx, &name, tag).await,
        BackupAction::List { name } => list(ctx, &name).await,
        BackupAction::Restore { name, archive } => restore(ctx, &name, &archive).await,
        BackupAction::Prune { name, keep_last } => prune(ctx, &name, keep_last).await,
    }
}

async fn create(ctx: &AppContext, name: &str, tag: Option<String>) -> CliResult<()> {
    let info: BackupInfo = match DaemonClient::connect(&ctx.paths.socket).await {
        Ok(mut client) => {
            client
                .call("backup.create", json!({ "name": name, "tag": tag }))
                .await?
        }
        Err(_) => {
            // Daemon not running -> perform offline cold backup directly.
            let record = ServerRegistry::get(&ctx.paths, name)?;
            let workdir = record.workdir();
            let backup_dir = ctx.paths.server_backups_dir(name);
            create_backup_archive(
                &workdir,
                &backup_dir,
                name,
                &record.config.backup,
                tag.as_deref(),
            )?
        }
    };

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
    } else {
        println!(
            "备份创建成功: {} ({}, {})",
            info.filename,
            format_bytes_human(info.size_bytes),
            info.compression
        );
        println!("  路径: {}", info.path);
    }
    Ok(())
}

async fn list(ctx: &AppContext, name: &str) -> CliResult<()> {
    let items: Vec<BackupInfo> = match DaemonClient::connect(&ctx.paths.socket).await {
        Ok(mut client) => client.call("backup.list", json!({ "name": name })).await?,
        Err(_) => {
            // Validate server exists
            let _ = ServerRegistry::get(&ctx.paths, name)?;
            local_list_backups(&ctx.paths.server_backups_dir(name))?
        }
    };

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&items).unwrap());
        return Ok(());
    }

    if items.is_empty() {
        println!(
            "服务器 '{}' 暂无备份。运行 `mcugs backup create {}` 创建备份。",
            name, name
        );
        return Ok(());
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(vec!["文件名", "大小", "压缩", "创建时间 (UTC)"]);
    for b in items {
        table.add_row(vec![
            Cell::new(b.filename),
            Cell::new(format_bytes_human(b.size_bytes)),
            Cell::new(b.compression),
            Cell::new(b.created_at.format("%Y-%m-%d %H:%M:%S").to_string()),
        ]);
    }
    println!("{table}");
    Ok(())
}

async fn restore(ctx: &AppContext, name: &str, archive: &str) -> CliResult<()> {
    if !ctx.yes && !ctx.json && std::io::stdin().is_terminal() {
        let ok = Confirm::new(&format!(
            "确定将服务器 '{}' 恢复到备份 '{}'？（恢复前会自动创建安全快照）",
            name, archive
        ))
        .with_default(false)
        .prompt()
        .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))?;
        if !ok {
            println!("已取消恢复操作。");
            return Ok(());
        }
    }

    let val: Value = match DaemonClient::connect(&ctx.paths.socket).await {
        Ok(mut client) => {
            client
                .call_raw(
                    "backup.restore",
                    json!({ "name": name, "archive": archive }),
                )
                .await?
        }
        Err(_) => {
            let record = ServerRegistry::get(&ctx.paths, name)?;
            let snapshot = local_restore_backup(
                &record.workdir(),
                &ctx.paths.server_backups_dir(name),
                name,
                &record.config.backup,
                archive,
            )?;
            json!({
                "name": name,
                "restored": archive,
                "safety_snapshot": snapshot,
            })
        }
    };

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
    } else {
        let snap = val
            .get("safety_snapshot")
            .and_then(|s| s.get("filename"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        println!("已成功将服务器 '{}' 恢复至备份 '{}'。", name, archive);
        println!("  恢复前安全快照: {snap}");
    }
    Ok(())
}

async fn prune(ctx: &AppContext, name: &str, keep_last: Option<usize>) -> CliResult<()> {
    let res: BackupPruneResult = match DaemonClient::connect(&ctx.paths.socket).await {
        Ok(mut client) => {
            client
                .call(
                    "backup.prune",
                    json!({ "name": name, "keep_last": keep_last }),
                )
                .await?
        }
        Err(_) => {
            let record = ServerRegistry::get(&ctx.paths, name)?;
            let keep = keep_last.unwrap_or(record.config.backup.keep_last);
            local_prune_backups(&ctx.paths.server_backups_dir(name), keep)?
        }
    };

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "清理完成：删除 {} 份过期备份，当前保留 {} 份。",
            res.deleted.len(),
            res.kept
        );
    }
    Ok(())
}
