use std::str::FromStr;

use clap::{Args, Subcommand};
use mcugs_core::config::{CompressionKind, JvmPreset, RestartPolicy, ServerConfig, ServerRegistry};
use mcugs_core::properties::ServerProperties;
use mcugs_protocol::exit_code;
use serde_json::json;

use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// 读取配置项（默认读写 server.properties；点分键如 jvm.memory_max 自动读写 mcug.toml）
    Get {
        /// 服务器名称
        name: String,
        /// 配置键（省略则列出 server.properties 全部键值）
        key: Option<String>,
        /// 强制从 mcug.toml 读取
        #[arg(long)]
        toml: bool,
    },
    /// 修改配置项（无损保留 server.properties 注释与顺序，或校验后写回 mcug.toml）
    Set {
        /// 服务器名称
        name: String,
        /// 配置键（如 online-mode, server-port, max-players, motd 或 jvm.memory_max）
        key: String,
        /// 新配置值
        value: String,
        /// 强制写入 mcug.toml
        #[arg(long)]
        toml: bool,
    },
}

const TOML_SECTIONS: &[&str] = &[
    "server.",
    "core.",
    "java.",
    "jvm.",
    "lifecycle.",
    "restart.",
    "backup.",
];

fn is_toml_key(key: &str, force_toml: bool) -> bool {
    force_toml || TOML_SECTIONS.iter().any(|p| key.starts_with(p))
}

pub async fn run(ctx: &AppContext, args: ConfigArgs) -> CliResult<()> {
    match args.action {
        ConfigAction::Get { name, key, toml } => get(ctx, &name, key.as_deref(), toml),
        ConfigAction::Set {
            name,
            key,
            value,
            toml,
        } => set(ctx, &name, &key, &value, toml),
    }
}

fn get(ctx: &AppContext, name: &str, key: Option<&str>, force_toml: bool) -> CliResult<()> {
    let record = ServerRegistry::get(&ctx.paths, name)?;
    let props_path = record.workdir().join("server.properties");

    match key {
        None => {
            if force_toml {
                if ctx.json {
                    println!("{}", serde_json::to_string_pretty(&record.config).unwrap());
                } else {
                    let s = toml::to_string_pretty(&record.config)
                        .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))?;
                    print!("{s}");
                }
            } else {
                let props = ServerProperties::load(&props_path)?;
                let map = props.to_map();
                if ctx.json {
                    println!("{}", serde_json::to_string_pretty(&map).unwrap());
                } else if map.is_empty() {
                    println!(
                        "server.properties 为空或尚未生成 ({})。",
                        props_path.display()
                    );
                } else {
                    for (k, v) in map {
                        println!("{k}={v}");
                    }
                }
            }
            Ok(())
        }
        Some(k) if is_toml_key(k, force_toml) => {
            let val = get_toml_key(&record.config, k)?;
            if ctx.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "server": name,
                        "source": "mcug.toml",
                        "key": k,
                        "value": val,
                    }))
                    .unwrap()
                );
            } else {
                println!("{val}");
            }
            Ok(())
        }
        Some(k) => {
            let props = ServerProperties::load(&props_path)?;
            let val = props.get(k);
            if ctx.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "server": name,
                        "source": "server.properties",
                        "key": k,
                        "value": val,
                    }))
                    .unwrap()
                );
            } else if let Some(v) = val {
                println!("{v}");
            } else {
                return Err(CliError::new(
                    exit_code::USAGE_OR_CONFIG_ERROR,
                    format!("server.properties 中不存在配置项 '{k}'"),
                ));
            }
            Ok(())
        }
    }
}

fn set(ctx: &AppContext, name: &str, key: &str, value: &str, force_toml: bool) -> CliResult<()> {
    let mut record = ServerRegistry::get(&ctx.paths, name)?;

    if is_toml_key(key, force_toml) {
        set_toml_key(&mut record.config, key, value)?;
        record.config.save_to_dir(&record.dir)?;
        if ctx.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "server": name,
                    "source": "mcug.toml",
                    "key": key,
                    "value": value,
                }))
                .unwrap()
            );
        } else {
            println!("已更新 {name} 的 mcug.toml: {key} = {value}");
        }
    } else {
        let props_path = record.workdir().join("server.properties");
        let mut props = ServerProperties::load(&props_path)?;
        props.set(key, value);
        props.save(&props_path)?;
        if ctx.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "server": name,
                    "source": "server.properties",
                    "key": key,
                    "value": value,
                }))
                .unwrap()
            );
        } else {
            println!("已更新 {name} 的 server.properties: {key}={value}");
        }
    }
    Ok(())
}

fn get_toml_key(cfg: &ServerConfig, key: &str) -> CliResult<String> {
    let val = match key {
        "server.auto_start" => cfg.server.auto_start.to_string(),
        "server.eula_accepted" => cfg.server.eula_accepted.to_string(),
        "server.workdir" => cfg.server.workdir.clone(),
        "core.kind" => cfg.core.kind.to_string(),
        "core.mc_version" => cfg.core.mc_version.clone(),
        "core.build" => cfg.core.build.clone(),
        "core.jar" => cfg.core.jar.clone(),
        "java.version" => cfg.java.version.to_string(),
        "java.binary" => cfg.java.binary.clone(),
        "jvm.memory_min" => cfg.jvm.memory_min.clone(),
        "jvm.memory_max" => cfg.jvm.memory_max.clone(),
        "jvm.preset" => cfg.jvm.preset.to_string(),
        "lifecycle.stop_command" => cfg.lifecycle.stop_command.clone(),
        "lifecycle.stop_timeout_secs" => cfg.lifecycle.stop_timeout_secs.to_string(),
        "lifecycle.ready_pattern" => cfg.lifecycle.ready_pattern.clone(),
        "restart.policy" => cfg.restart.policy.to_string(),
        "restart.max_retries" => cfg.restart.max_retries.to_string(),
        "restart.window_secs" => cfg.restart.window_secs.to_string(),
        "backup.enabled" => cfg.backup.enabled.to_string(),
        "backup.cron" => cfg.backup.cron.clone(),
        "backup.keep_last" => cfg.backup.keep_last.to_string(),
        "backup.compression" => cfg.backup.compression.to_string(),
        "backup.flush_timeout_secs" => cfg.backup.flush_timeout_secs.to_string(),
        other => {
            return Err(CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                format!("未知的 mcug.toml 配置键: '{other}'"),
            ));
        }
    };
    Ok(val)
}

fn set_toml_key(cfg: &mut ServerConfig, key: &str, value: &str) -> CliResult<()> {
    let parse_bool = |v: &str| {
        v.parse::<bool>().map_err(|_| {
            CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                format!("配置项 '{key}' 需要布尔值 (true/false)，收到 '{v}'"),
            )
        })
    };
    let parse_u64 = |v: &str| {
        v.parse::<u64>().map_err(|_| {
            CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                format!("配置项 '{key}' 需要非负整数，收到 '{v}'"),
            )
        })
    };

    match key {
        "server.auto_start" => cfg.server.auto_start = parse_bool(value)?,
        "server.eula_accepted" => cfg.server.eula_accepted = parse_bool(value)?,
        "server.workdir" => cfg.server.workdir = value.to_string(),
        "core.mc_version" => cfg.core.mc_version = value.to_string(),
        "core.build" => cfg.core.build = value.to_string(),
        "core.jar" => cfg.core.jar = value.to_string(),
        "java.version" => cfg.java.version = parse_u64(value)? as u32,
        "java.binary" => cfg.java.binary = value.to_string(),
        "jvm.memory_min" => cfg.jvm.memory_min = value.to_string(),
        "jvm.memory_max" => cfg.jvm.memory_max = value.to_string(),
        "jvm.preset" => cfg.jvm.preset = JvmPreset::from_str(value)?,
        "lifecycle.stop_command" => cfg.lifecycle.stop_command = value.to_string(),
        "lifecycle.stop_timeout_secs" => cfg.lifecycle.stop_timeout_secs = parse_u64(value)?,
        "lifecycle.ready_pattern" => cfg.lifecycle.ready_pattern = value.to_string(),
        "restart.policy" => cfg.restart.policy = RestartPolicy::from_str(value)?,
        "restart.max_retries" => cfg.restart.max_retries = parse_u64(value)? as u32,
        "restart.window_secs" => cfg.restart.window_secs = parse_u64(value)?,
        "backup.enabled" => cfg.backup.enabled = parse_bool(value)?,
        "backup.cron" => cfg.backup.cron = value.to_string(),
        "backup.keep_last" => cfg.backup.keep_last = parse_u64(value)? as usize,
        "backup.compression" => {
            cfg.backup.compression = match value.to_ascii_lowercase().as_str() {
                "gzip" | "gz" => CompressionKind::Gzip,
                "zstd" | "zst" => CompressionKind::Zstd,
                _ => {
                    return Err(CliError::new(
                        exit_code::USAGE_OR_CONFIG_ERROR,
                        format!("无效的压缩算法 '{value}'，可选: gzip, zstd"),
                    ));
                }
            };
        }
        "backup.flush_timeout_secs" => cfg.backup.flush_timeout_secs = parse_u64(value)?,
        other => {
            return Err(CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                format!("不支持修改的 mcug.toml 配置键: '{other}'"),
            ));
        }
    }
    cfg.validate()?;
    Ok(())
}
