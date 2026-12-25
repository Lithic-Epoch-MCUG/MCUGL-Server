use std::io::IsTerminal;
use std::str::FromStr;

use clap::{Args, Subcommand};
use comfy_table::{Cell, Table, presets::UTF8_FULL_CONDENSED};
use indicatif::{ProgressBar, ProgressStyle};
use mcugs_core::config::{CoreKind, GlobalConfig, ServerRegistry};
use mcugs_core::mods::{add_mod_to_server, remove_mod_from_server, search_mods, update_all_mods};

use crate::{AppContext, CliResult};

#[derive(Debug, Args)]
pub struct ModArgs {
    #[command(subcommand)]
    pub action: ModAction,
}

#[derive(Debug, Subcommand)]
pub enum ModAction {
    /// 在 Modrinth 上搜索插件/Mod
    Search {
        /// 搜索关键词
        query: String,
        /// 可选：按某服务器的 core 与 MC 版本自动过滤兼容项
        #[arg(long)]
        server: Option<String>,
        /// 可选：手动指定核心类型过滤 (paper | purpur | fabric | neoforge)
        #[arg(long)]
        core: Option<String>,
        /// 可选：手动指定 MC 版本过滤
        #[arg(long = "mc")]
        mc_version: Option<String>,
        /// 返回条数上限
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// 为指定服务器下载并安装兼容的插件/Mod，同步写入 mcug.toml
    Add {
        /// 服务器名称
        server: String,
        /// Modrinth 项目 slug 或 project_id（如 spark, lithium）
        project: String,
        /// 可选：锁定具体 version_id
        #[arg(long)]
        version_id: Option<String>,
    },
    /// 从服务器移除指定插件/Mod 及其文件，并更新 mcug.toml
    Remove {
        /// 服务器名称
        server: String,
        /// 项目 slug 或文件名
        project: String,
    },
    /// 检查并更新服务器 mcug.toml 中声明的全部 Modrinth 插件/Mod
    Update {
        /// 服务器名称
        server: String,
    },
    /// 列出服务器 mcug.toml 中已托管的全部插件/Mod
    List {
        /// 服务器名称
        server: String,
    },
}

pub async fn run(ctx: &AppContext, args: ModArgs) -> CliResult<()> {
    match args.action {
        ModAction::Search {
            query,
            server,
            core,
            mc_version,
            limit,
        } => {
            search(
                ctx,
                &query,
                server.as_deref(),
                core.as_deref(),
                mc_version.as_deref(),
                limit,
            )
            .await
        }
        ModAction::Add {
            server,
            project,
            version_id,
        } => add(ctx, &server, &project, version_id.as_deref()).await,
        ModAction::Remove { server, project } => remove(ctx, &server, &project),
        ModAction::Update { server } => update(ctx, &server).await,
        ModAction::List { server } => list(ctx, &server),
    }
}

async fn search(
    ctx: &AppContext,
    query: &str,
    server: Option<&str>,
    core: Option<&str>,
    mc_version: Option<&str>,
    limit: usize,
) -> CliResult<()> {
    let (resolved_core, resolved_mc) = if let Some(srv) = server {
        let rec = ServerRegistry::get(&ctx.paths, srv)?;
        (Some(rec.config.core.kind), Some(rec.config.core.mc_version))
    } else {
        let c = match core {
            Some(s) => Some(CoreKind::from_str(s)?),
            None => None,
        };
        (c, mc_version.map(String::from))
    };

    let global_cfg = GlobalConfig::load(&ctx.paths)?;
    let hits = search_mods(
        query,
        resolved_core,
        resolved_mc.as_deref(),
        limit,
        &global_cfg,
    )
    .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&hits).unwrap());
        return Ok(());
    }

    if hits.is_empty() {
        println!("未在 Modrinth 找到匹配的插件/Mod。");
        return Ok(());
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(vec!["Slug", "名称", "类型", "下载量", "简介"]);
    for h in hits {
        let desc = if h.description.chars().count() > 48 {
            let truncated: String = h.description.chars().take(45).collect();
            format!("{truncated}...")
        } else {
            h.description
        };
        table.add_row(vec![
            Cell::new(h.slug),
            Cell::new(h.title),
            Cell::new(h.project_type),
            Cell::new(h.downloads),
            Cell::new(desc),
        ]);
    }
    println!("{table}");
    Ok(())
}

async fn add(
    ctx: &AppContext,
    server: &str,
    project: &str,
    version_id: Option<&str>,
) -> CliResult<()> {
    let mut record = ServerRegistry::get(&ctx.paths, server)?;
    let global_cfg = GlobalConfig::load(&ctx.paths)?;

    let pb = if !ctx.json && std::io::stderr().is_terminal() {
        let bar = ProgressBar::new(0);
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} 下载 {msg} [{bar:30.cyan/blue}] {bytes}/{total_bytes}",
            )
            .unwrap()
            .progress_chars("#>-"),
        );
        bar.set_message(project.to_string());
        Some(bar)
    } else {
        None
    };

    let mut cb = |downloaded: u64, total: Option<u64>| {
        if let Some(ref bar) = pb {
            if let Some(t) = total {
                bar.set_length(t);
            }
            bar.set_position(downloaded);
        }
    };

    let res =
        add_mod_to_server(&mut record, project, version_id, &global_cfg, Some(&mut cb)).await?;

    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "已为服务器 '{server}' 安装 {} ({}) -> {}/{}",
            res.project, res.version_number, res.target_dir, res.filename
        );
    }
    Ok(())
}

fn remove(ctx: &AppContext, server: &str, project: &str) -> CliResult<()> {
    let mut record = ServerRegistry::get(&ctx.paths, server)?;
    let removed = remove_mod_from_server(&mut record, project)?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&removed).unwrap());
    } else {
        println!(
            "已从服务器 '{server}' 移除 {} ({})。",
            removed.project, removed.filename
        );
    }
    Ok(())
}

async fn update(ctx: &AppContext, server: &str) -> CliResult<()> {
    let mut record = ServerRegistry::get(&ctx.paths, server)?;
    let global_cfg = GlobalConfig::load(&ctx.paths)?;
    let updated = update_all_mods(&mut record, &global_cfg).await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&updated).unwrap());
    } else if updated.is_empty() {
        println!("服务器 '{server}' 的所有插件/Mod 均已是最新版本。");
    } else {
        println!("已更新 {} 个插件/Mod:", updated.len());
        for item in updated {
            println!(
                "  - {} -> {} ({})",
                item.project, item.version_number, item.filename
            );
        }
    }
    Ok(())
}

fn list(ctx: &AppContext, server: &str) -> CliResult<()> {
    let record = ServerRegistry::get(&ctx.paths, server)?;

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&record.config.mods).unwrap()
        );
        return Ok(());
    }

    if record.config.mods.is_empty() {
        println!("服务器 '{server}' 尚未通过 mcugs 安装任何插件/Mod。");
        return Ok(());
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(vec!["来源", "项目", "版本 ID", "文件名"]);
    for m in &record.config.mods {
        table.add_row(vec![
            Cell::new(&m.source),
            Cell::new(&m.project),
            Cell::new(&m.version_id),
            Cell::new(&m.filename),
        ]);
    }
    println!("{table}");
    Ok(())
}
