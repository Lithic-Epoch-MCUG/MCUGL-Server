use std::fs;
use std::path::PathBuf;
use std::process::Command;

use clap::{Args, Subcommand};
use mcugs_core::systemd::{SystemdServiceSpec, default_system_home, default_system_socket};
use mcugs_protocol::exit_code;
use serde_json::json;

use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct ServiceArgs {
    #[command(subcommand)]
    pub action: ServiceAction,
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// 生成并安装 systemd 服务单元文件
    Install {
        /// 安装为当前用户的 systemd --user 服务（无需 root）
        #[arg(long)]
        user: bool,

        /// 系统模式下运行的低权用户名
        #[arg(long, default_value = "mcugs")]
        service_user: String,

        /// 优雅停服最大等待秒数（建议大于服务器 stop_timeout_secs）
        #[arg(long, default_value_t = 90)]
        timeout_stop: u64,

        /// 仅打印生成的 unit 内容而不写入磁盘
        #[arg(long)]
        dry_run: bool,

        /// 将 unit 文件写入自定义路径（用于测试或手动部署）
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// 卸载 systemd 服务单元文件
    Uninstall {
        /// 卸载用户级 systemd --user 服务
        #[arg(long)]
        user: bool,
    },
    /// 查看 systemd 服务运行状态
    Status {
        /// 查看用户级 systemd --user 服务
        #[arg(long)]
        user: bool,
    },
}

pub async fn run(ctx: &AppContext, args: ServiceArgs) -> CliResult<()> {
    match args.action {
        ServiceAction::Install {
            user,
            service_user,
            timeout_stop,
            dry_run,
            output,
        } => install(ctx, user, &service_user, timeout_stop, dry_run, output),
        ServiceAction::Uninstall { user } => uninstall(ctx, user),
        ServiceAction::Status { user } => status(ctx, user),
    }
}

fn install(
    ctx: &AppContext,
    user_mode: bool,
    service_user: &str,
    timeout_stop: u64,
    dry_run: bool,
    output: Option<PathBuf>,
) -> CliResult<()> {
    let bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/local/bin/mcugs"));

    let (home_dir, socket_path) = if user_mode {
        (ctx.paths.home.clone(), ctx.paths.socket.clone())
    } else {
        (
            default_system_home(Some(&ctx.paths.home)),
            default_system_socket(Some(&ctx.paths.socket)),
        )
    };

    let spec = SystemdServiceSpec {
        binary_path: bin,
        home_dir,
        socket_path,
        user_mode,
        service_user: service_user.to_string(),
        service_group: service_user.to_string(),
        timeout_stop_secs: timeout_stop,
    };

    let unit_content = spec.render_unit();
    let unit_path = output.unwrap_or_else(|| spec.unit_file_path());

    if dry_run {
        if ctx.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "dry_run": true,
                    "unit_path": unit_path.display().to_string(),
                    "content": unit_content,
                }))
                .unwrap()
            );
        } else {
            println!("# 目标路径: {}\n{}", unit_path.display(), unit_content);
        }
        return Ok(());
    }

    let is_root = unsafe { libc::geteuid() == 0 };
    if !user_mode && !is_root && unit_path.starts_with("/etc/systemd") {
        return Err(CliError::new(
            exit_code::GENERAL_ERROR,
            format!(
                "写入 {} 需要 root 权限。请使用 `sudo mcugs service install`，或使用 `mcugs service install --user` 安装用户级服务。",
                unit_path.display()
            ),
        ));
    }

    // In system mode as root, create low-privilege user if missing.
    if !user_mode && is_root && unit_path.starts_with("/etc/systemd") {
        let user_exists = Command::new("id")
            .arg("-u")
            .arg(service_user)
            .output()
            .is_ok_and(|o| o.status.success());
        if !user_exists {
            let _ = Command::new("useradd")
                .args([
                    "--system",
                    "--home-dir",
                    &spec.home_dir.display().to_string(),
                    "--shell",
                    "/usr/sbin/nologin",
                    service_user,
                ])
                .status();
        }
    }

    if let Some(parent) = unit_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&unit_path, &unit_content)?;

    // Reload and enable via systemctl if systemd is active and writing to standard location.
    let mut systemctl_ran = false;
    if std::path::Path::new("/run/systemd/system").exists()
        && (unit_path.starts_with("/etc/systemd") || user_mode)
    {
        let mut reload = Command::new("systemctl");
        if user_mode {
            reload.arg("--user");
        }
        if reload
            .arg("daemon-reload")
            .status()
            .is_ok_and(|s| s.success())
        {
            let mut enable = Command::new("systemctl");
            if user_mode {
                enable.arg("--user");
            }
            let _ = enable.args(["enable", "--now", "mcugs.service"]).status();
            systemctl_ran = true;
        }
    }

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "unit_path": unit_path.display().to_string(),
                "user_mode": user_mode,
                "systemctl_activated": systemctl_ran,
            }))
            .unwrap()
        );
    } else {
        println!("已写入 systemd unit 文件: {}", unit_path.display());
        if systemctl_ran {
            println!("已通过 systemctl 启用并启动 mcugs.service。");
        } else {
            let flag = if user_mode { " --user" } else { "" };
            println!(
                "提示: 当前未自动激活 systemd（可能未运行 systemd 或写入自定义路径），如需手动启用请执行:"
            );
            println!(
                "  systemctl{flag} daemon-reload && systemctl{flag} enable --now mcugs.service"
            );
        }
    }
    Ok(())
}

fn uninstall(ctx: &AppContext, user_mode: bool) -> CliResult<()> {
    let spec = SystemdServiceSpec {
        binary_path: PathBuf::new(),
        home_dir: ctx.paths.home.clone(),
        socket_path: ctx.paths.socket.clone(),
        user_mode,
        service_user: "mcugs".into(),
        service_group: "mcugs".into(),
        timeout_stop_secs: 90,
    };
    let unit_path = spec.unit_file_path();

    if std::path::Path::new("/run/systemd/system").exists() {
        let mut disable = Command::new("systemctl");
        if user_mode {
            disable.arg("--user");
        }
        let _ = disable.args(["disable", "--now", "mcugs.service"]).status();
    }

    if unit_path.exists() {
        fs::remove_file(&unit_path)?;
    }

    if std::path::Path::new("/run/systemd/system").exists() {
        let mut reload = Command::new("systemctl");
        if user_mode {
            reload.arg("--user");
        }
        let _ = reload.arg("daemon-reload").status();
    }

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "removed": unit_path.display().to_string(),
            }))
            .unwrap()
        );
    } else {
        println!("已卸载 systemd 服务: {}", unit_path.display());
    }
    Ok(())
}

fn status(ctx: &AppContext, user_mode: bool) -> CliResult<()> {
    let spec = SystemdServiceSpec {
        binary_path: PathBuf::new(),
        home_dir: ctx.paths.home.clone(),
        socket_path: ctx.paths.socket.clone(),
        user_mode,
        service_user: "mcugs".into(),
        service_group: "mcugs".into(),
        timeout_stop_secs: 90,
    };
    let unit_path = spec.unit_file_path();
    let installed = unit_path.exists();

    let active_state = if std::path::Path::new("/run/systemd/system").exists() {
        let mut cmd = Command::new("systemctl");
        if user_mode {
            cmd.arg("--user");
        }
        cmd.args(["is-active", "mcugs.service"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    } else {
        "systemd-unavailable".to_string()
    };

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "installed": installed,
                "unit_path": unit_path.display().to_string(),
                "user_mode": user_mode,
                "active_state": active_state,
            }))
            .unwrap()
        );
    } else {
        println!("systemd 服务状态:");
        println!("  Unit 路径: {}", unit_path.display());
        println!("  已安装:    {}", if installed { "是" } else { "否" });
        println!("  运行状态:  {active_state}");
    }
    Ok(())
}
