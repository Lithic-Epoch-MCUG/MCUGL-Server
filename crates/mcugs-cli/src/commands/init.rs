use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::str::FromStr;

use clap::Args;
use indicatif::{ProgressBar, ProgressStyle};
use inquire::{Confirm, Select, Text};
use mcugs_core::config::{
    CoreKind, GlobalConfig, JvmPreset, ServerConfig, ServerRegistry, validate_server_name,
};
use mcugs_core::cores::{CoreDownloadSource, download_core_jar, resolve_core_download};
use mcugs_core::jvm::{
    check_memory_oom_warning, format_bytes_human, parse_memory_bytes, read_host_memory,
    recommend_memory,
};
use mcugs_protocol::exit_code;

use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct InitArgs {
    /// 服务器名称（交互模式下可省略）
    pub name: Option<String>,

    /// 服务端核心类型 (paper | purpur | leaves | folia | fabric | forge | arclight | vanilla | custom)
    #[arg(long)]
    pub core: Option<String>,

    /// 核心下载源 (fastmirror | official，默认 fastmirror)
    #[arg(long)]
    pub source: Option<String>,

    /// Minecraft 版本号（如 1.21.4 或 latest）
    #[arg(long = "mc")]
    pub mc_version: Option<String>,

    /// 核心构建号（默认 latest）
    #[arg(long, default_value = "latest")]
    pub build: String,

    /// 最大 JVM 内存（如 3G，留空则按宿主机内存自动推荐）
    #[arg(long = "mem")]
    pub memory_max: Option<String>,

    /// 最小 JVM 内存（如 1G，默认取最大内存的一半）
    #[arg(long = "min-mem")]
    pub memory_min: Option<String>,

    /// JVM 调优预设 (aikar | zgc-gen | none)
    #[arg(long, default_value = "aikar")]
    pub preset: String,

    /// 自动同意 Minecraft EULA
    #[arg(long)]
    pub eula: bool,

    /// 指定 Java 主版本号（留空则按 MC 版本自动推荐）
    #[arg(long)]
    pub java: Option<u32>,

    /// 显式指定 Java 可执行文件路径
    #[arg(long = "java-bin")]
    pub java_binary: Option<String>,

    /// 显式指定服务器目录（默认在 $MCUGS_HOME/servers/<name>）
    #[arg(long)]
    pub dir: Option<PathBuf>,

    /// 跳过自动下载服务端核心 jar
    #[arg(long)]
    pub skip_download: bool,

    /// 开启 Daemon 启动时自动拉起
    #[arg(long)]
    pub auto_start: bool,
}

pub async fn run(ctx: &AppContext, args: InitArgs) -> CliResult<()> {
    ctx.paths.ensure_base_dirs()?;
    let interactive = !ctx.yes && !ctx.json && std::io::stdin().is_terminal();

    let host_mem = read_host_memory().ok();
    let rec_mem = host_mem.map(|m| recommend_memory(m.total_bytes));

    // 1. Server name
    let name = match args.name {
        Some(n) => n,
        None if interactive => Text::new("服务器名称:")
            .with_default("survival")
            .prompt()
            .map_err(|e| CliError::new(exit_code::USAGE_OR_CONFIG_ERROR, e.to_string()))?,
        None => {
            return Err(CliError::new(
                exit_code::USAGE_OR_CONFIG_ERROR,
                "非交互模式下必须提供服务器名称，例如: `mcugs init survival --core paper --mc 1.21.4 --eula --yes`",
            ));
        }
    };
    validate_server_name(&name)?;

    // 2. Core kind
    let core_kind = match args.core {
        Some(c) => CoreKind::from_str(&c)?,
        None if interactive => {
            let options = vec![
                "paper", "purpur", "leaves", "folia", "fabric", "vanilla", "forge", "arclight",
                "custom",
            ];
            let chosen = Select::new("选择服务端核心:", options)
                .prompt()
                .map_err(|e| CliError::new(exit_code::USAGE_OR_CONFIG_ERROR, e.to_string()))?;
            CoreKind::from_str(chosen)?
        }
        None => CoreKind::Paper,
    };

    // 3. Minecraft version
    let mc_version = match args.mc_version {
        Some(v) => v,
        None if interactive => Text::new("Minecraft 版本:")
            .with_default("1.21.4")
            .prompt()
            .map_err(|e| CliError::new(exit_code::USAGE_OR_CONFIG_ERROR, e.to_string()))?,
        None => "1.21.4".to_string(),
    };

    // 4. Memory allocation with OOM guard
    let default_max = rec_mem
        .as_ref()
        .map(|r| r.recommended_max.clone())
        .unwrap_or_else(|| "2G".to_string());
    let default_min = rec_mem
        .as_ref()
        .map(|r| r.recommended_min.clone())
        .unwrap_or_else(|| "1G".to_string());

    let memory_max = match args.memory_max {
        Some(m) => m,
        None if interactive => {
            let help = if let Some(ref r) = rec_mem {
                format!(
                    "宿主机总内存 {}, 安全上限 {} (已预留 {})",
                    format_bytes_human(r.host_total_bytes),
                    format_bytes_human(r.safe_max_bytes),
                    format_bytes_human(r.reserved_bytes)
                )
            } else {
                "例如 2G, 4G, 1536M".to_string()
            };
            Text::new("JVM 最大内存 (-Xmx):")
                .with_default(&default_max)
                .with_help_message(&help)
                .prompt()
                .map_err(|e| CliError::new(exit_code::USAGE_OR_CONFIG_ERROR, e.to_string()))?
        }
        None => default_max,
    };

    let max_bytes = parse_memory_bytes(&memory_max)?;
    let memory_min = match args.memory_min {
        Some(m) => m,
        None => {
            let min_bytes = parse_memory_bytes(&default_min).unwrap_or(max_bytes / 2);
            if min_bytes <= max_bytes {
                default_min
            } else {
                memory_max.clone()
            }
        }
    };

    let oom_warning = host_mem.and_then(|m| check_memory_oom_warning(max_bytes, m.total_bytes));
    if let Some(ref warn_msg) = oom_warning
        && !ctx.json
    {
        eprintln!("{warn_msg}");
    }

    // 5. EULA acceptance
    let eula_accepted = if args.eula {
        true
    } else if interactive {
        Confirm::new("是否同意 Minecraft EULA (https://aka.ms/MinecraftEULA)?")
            .with_default(true)
            .prompt()
            .map_err(|e| CliError::new(exit_code::USAGE_OR_CONFIG_ERROR, e.to_string()))?
    } else {
        false
    };

    let preset = JvmPreset::from_str(&args.preset)?;

    let (server_dir, is_external) = match args.dir {
        Some(d) => (d, true),
        None => (ctx.paths.server_dir(&name), false),
    };

    if server_dir
        .join(mcugs_core::config::CONFIG_FILENAME)
        .exists()
    {
        return Err(CliError::new(
            exit_code::SERVER_STATE_ERROR,
            format!("服务器 '{}' 已存在于 {}", name, server_dir.display()),
        ));
    }

    let mut cfg = ServerConfig::new_default(
        &name,
        core_kind,
        &mc_version,
        &memory_min,
        &memory_max,
        eula_accepted,
    );
    cfg.server.auto_start = args.auto_start;
    cfg.core.build = args.build.clone();
    cfg.jvm.preset = preset;
    if let Some(jver) = args.java {
        cfg.java.version = jver;
    }
    if let Some(jbin) = args.java_binary {
        cfg.java.binary = jbin;
    }
    cfg.validate()?;

    fs::create_dir_all(&server_dir)?;

    // Download server core jar unless skipped or custom.
    if !args.skip_download && core_kind != CoreKind::Custom {
        let global_cfg = GlobalConfig::load(&ctx.paths)?;
        let source_override = match args.source.as_deref() {
            Some(s) => Some(CoreDownloadSource::from_str(s)?),
            None => None,
        };
        let spec = resolve_core_download(
            core_kind,
            &cfg.core.mc_version,
            &cfg.core.build,
            &global_cfg,
            source_override,
        )
        .await?;

        let jar_path = server_dir.join(&cfg.core.jar);
        let pb = if !ctx.json && std::io::stderr().is_terminal() {
            let bar = ProgressBar::new(0);
            bar.set_style(
                ProgressStyle::with_template(
                    "{spinner:.green} 下载 {msg} [{bar:30.cyan/blue}] {bytes}/{total_bytes} ({eta})",
                )
                .unwrap()
                .progress_chars("#>-"),
            );
            bar.set_message(format!("{} ({})", spec.filename, spec.source));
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

        let sha256 =
            download_core_jar(&spec, &jar_path, &global_cfg, Some(&mut progress_cb)).await?;
        if let Some(bar) = pb {
            bar.finish_with_message(format!(
                "{} (校验通过, 来源: {})",
                spec.filename, spec.source
            ));
        }

        cfg.core.mc_version = spec.mc_version;
        cfg.core.build = spec.build;
        cfg.core.sha256 = sha256;
    }

    // Write eula.txt and mcug.toml
    fs::write(
        server_dir.join("eula.txt"),
        format!(
            "# Managed by MCUGServer (mcugs)\neula={}\n",
            if cfg.server.eula_accepted {
                "true"
            } else {
                "false"
            }
        ),
    )?;
    cfg.save_to_dir(&server_dir)?;

    if is_external {
        ServerRegistry::register_external(&ctx.paths, &name, &server_dir)?;
    }

    if ctx.json {
        let out = serde_json::json!({
            "ok": true,
            "name": name,
            "dir": server_dir.display().to_string(),
            "core": cfg.core.kind.to_string(),
            "mc_version": cfg.core.mc_version,
            "build": cfg.core.build,
            "memory_min": cfg.jvm.memory_min,
            "memory_max": cfg.jvm.memory_max,
            "eula_accepted": cfg.server.eula_accepted,
            "warning": oom_warning,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    } else {
        println!("已初始化服务器 '{}':", name);
        println!("  目录: {}", server_dir.display());
        println!(
            "  核心: {} {} (build: {})",
            cfg.core.kind, cfg.core.mc_version, cfg.core.build
        );
        println!(
            "  内存: {} ~ {} (预设: {})",
            cfg.jvm.memory_min, cfg.jvm.memory_max, cfg.jvm.preset
        );
        println!("  下一步: 运行 `mcugs start {} --wait` 启动服务器", name);
    }

    Ok(())
}
