use std::io::IsTerminal;
use std::str::FromStr;

use clap::{Args, Subcommand};
use comfy_table::{Cell, Table, presets::UTF8_FULL_CONDENSED};
use indicatif::{ProgressBar, ProgressStyle};
use mcugs_core::config::{GlobalConfig, ServerRegistry};
use mcugs_core::java::{JavaDownloadSource, install_java, list_java_installations};
use mcugs_protocol::exit_code;

use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct JavaArgs {
    #[command(subcommand)]
    pub action: JavaAction,
}

#[derive(Debug, Subcommand)]
pub enum JavaAction {
    /// 列出已安装（托管及系统）的 Java 运行时
    List,
    /// 自动下载并安装指定主版本的 Linux JDK（默认自动切换清华 TUNA / Azul Zulu / Adoptium）
    Install {
        /// Java 主版本号（如 21, 17, 8）
        version: u32,
        /// 可选：显式指定下载源 (auto | tuna | zulu | adoptium)
        #[arg(long)]
        source: Option<String>,
    },
    /// 为指定服务器切换使用的 Java 主版本
    Use {
        /// Java 主版本号
        version: u32,
        /// 目标服务器名称
        server: String,
    },
}

pub async fn run(ctx: &AppContext, args: JavaArgs) -> CliResult<()> {
    match args.action {
        JavaAction::List => {
            let list = list_java_installations(&ctx.paths);
            if ctx.json {
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
                return Ok(());
            }
            if list.is_empty() {
                println!(
                    "未检测到任何 Java 运行时。可运行 `mcugs java install 21` 安装 Temurin JDK 21。"
                );
                return Ok(());
            }
            let mut table = Table::new();
            table.load_preset(UTF8_FULL_CONDENSED);
            table.set_header(vec!["主版本", "版本", "来源", "路径"]);
            for item in list {
                table.add_row(vec![
                    Cell::new(item.major),
                    Cell::new(item.version_string),
                    Cell::new(if item.managed {
                        "mcugs 托管"
                    } else {
                        "系统"
                    }),
                    Cell::new(item.binary.display().to_string()),
                ]);
            }
            println!("{table}");
            Ok(())
        }
        JavaAction::Install { version, source } => {
            let global_cfg = GlobalConfig::load(&ctx.paths)?;
            let source_override = match source.as_deref() {
                Some(s) => Some(JavaDownloadSource::from_str(s)?),
                None => None,
            };
            let pb = if !ctx.json && std::io::stderr().is_terminal() {
                let bar = ProgressBar::new(0);
                bar.set_style(
                    ProgressStyle::with_template(
                        "{spinner:.green} 下载 JDK {msg} [{bar:30.cyan/blue}] {bytes}/{total_bytes} ({eta})",
                    )
                    .unwrap()
                    .progress_chars("#>-"),
                );
                bar.set_message(version.to_string());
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

            let installed = install_java(
                version,
                &ctx.paths,
                &global_cfg,
                source_override,
                Some(&mut progress_cb),
            )
            .await?;
            if let Some(bar) = pb {
                bar.finish_with_message(format!("{} 安装完成", installed.version_string));
            }

            if ctx.json {
                println!("{}", serde_json::to_string_pretty(&installed).unwrap());
            } else {
                let provider = installed.provider.as_deref().unwrap_or("JDK");
                println!(
                    "已安装 {} {} ({}) -> {}",
                    provider,
                    installed.major,
                    installed.version_string,
                    installed.binary.display()
                );
            }
            Ok(())
        }
        JavaAction::Use { version, server } => {
            let mut record = ServerRegistry::get(&ctx.paths, &server)?;
            let installed = list_java_installations(&ctx.paths);
            let matched = installed
                .iter()
                .find(|j| j.major == version)
                .ok_or_else(|| {
                    CliError::new(
                        exit_code::USAGE_OR_CONFIG_ERROR,
                        format!("未找到 Java {version}，请先运行 `mcugs java install {version}`"),
                    )
                })?;
            record.config.java.version = version;
            record.config.java.binary = if matched.managed {
                String::new()
            } else {
                matched.binary.display().to_string()
            };
            record.config.save_to_dir(&record.dir)?;
            if ctx.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "server": server,
                        "java_version": version,
                        "binary": matched.binary.display().to_string(),
                    }))
                    .unwrap()
                );
            } else {
                println!(
                    "已将服务器 '{}' 的 Java 版本切换为 {} ({})",
                    server,
                    version,
                    matched.binary.display()
                );
            }
            Ok(())
        }
    }
}
