use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mcugs_core::paths::McugsPaths;
use mcugs_protocol::exit_code;

mod attach;
mod client;
mod commands;
mod tui;

/// CLI error carrying an explicit spec-compliant exit code.
#[derive(Debug)]
pub struct CliError {
    pub code: i32,
    pub message: String,
}

impl CliError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn from_core(err: mcugs_core::CoreError) -> Self {
        Self {
            code: err.exit_code(),
            message: err.to_string(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<mcugs_core::CoreError> for CliError {
    fn from(value: mcugs_core::CoreError) -> Self {
        Self::from_core(value)
    }
}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        Self::new(exit_code::GENERAL_ERROR, value.to_string())
    }
}

pub type CliResult<T = ()> = Result<T, CliError>;

/// Runtime context shared by all CLI subcommands.
#[derive(Debug, Clone)]
pub struct AppContext {
    pub paths: McugsPaths,
    pub json: bool,
    pub color: bool,
    pub yes: bool,
    pub verbose: u8,
}

#[derive(Debug, Parser)]
#[command(
    name = "mcugs",
    version,
    about = "MCUGServer (mcugs) - 云服务器 Minecraft 服务端管理 CLI & Daemon"
)]
pub struct Cli {
    /// 指定数据目录（覆盖 MCUGS_HOME）
    #[arg(long, global = true, env = "MCUGS_HOME")]
    pub home: Option<PathBuf>,

    /// 指定 Daemon Socket 路径（覆盖 MCUGS_SOCKET）
    #[arg(long, global = true, env = "MCUGS_SOCKET")]
    pub socket: Option<PathBuf>,

    /// 以结构化 JSON 输出
    #[arg(long, global = true)]
    pub json: bool,

    /// 禁用 ANSI 颜色输出
    #[arg(long, global = true)]
    pub no_color: bool,

    /// 跳过交互确认，使用默认值或显式参数
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// 增加日志详细度 (-v / -vv)
    #[arg(short = 'v', long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// 创建/向导初始化新的 Minecraft 服务器实例
    Init(commands::init::InitArgs),

    /// 管理服务端 JDK 运行时
    Java(commands::java::JavaArgs),

    /// 启动服务器
    Start(commands::lifecycle::StartArgs),

    /// 优雅停服
    Stop(commands::lifecycle::StopArgs),

    /// 重启服务器
    Restart(commands::lifecycle::RestartArgs),

    /// 立即强杀服务器进程（兜底使用）
    Kill(commands::lifecycle::KillArgs),

    /// 查看所有服务器运行状态
    Ps,

    /// 查看单个或全部服务器状态详情
    Status(commands::status::StatusArgs),

    /// 接入实时控制台（固定底部输入栏，Ctrl+] 无损脱离）
    Attach(commands::logs::AttachArgs),

    /// 查看或实时追踪服务器日志
    Logs(commands::logs::LogsArgs),

    /// 向运行中服务器发送单条控制台命令并收集回显
    Exec(commands::exec::ExecArgs),

    /// 创建、列出、恢复或清理服务器热备份
    Backup(commands::backup::BackupArgs),

    /// 快速读写 server.properties 或 mcug.toml 配置
    Config(commands::config_cmd::ConfigArgs),

    /// 云服务器运行环境体检
    Doctor,

    /// 安装、卸载或查看 systemd 系统服务
    Service(commands::service::ServiceArgs),

    /// 检查、升级或回滚服务端核心 (Paper/Purpur/Fabric/Vanilla)
    Core(commands::core_cmd::CoreArgs),

    /// 管理 Modrinth 插件与 Mod
    Mod(commands::mod_cmd::ModArgs),

    /// 打开全屏交互式多服管理面板 (TUI)
    Ui,

    /// 生成 Shell 自动补全脚本 (bash / zsh / fish)
    Completions(commands::completions::CompletionsArgs),

    /// 运行 MCUGServer 后台守护进程
    Daemon(commands::daemon::DaemonArgs),
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    init_tracing(cli.verbose, matches!(cli.command, Commands::Daemon(_)));

    let use_color = !cli.no_color
        && std::env::var_os("NO_COLOR").is_none()
        && std::io::stdout().is_terminal()
        && !cli.json;

    let paths = McugsPaths::resolve(cli.home.as_deref(), cli.socket.as_deref());
    let ctx = AppContext {
        paths,
        json: cli.json,
        color: use_color,
        yes: cli.yes,
        verbose: cli.verbose,
    };

    let result = match cli.command {
        Commands::Init(args) => commands::init::run(&ctx, args).await,
        Commands::Java(args) => commands::java::run(&ctx, args).await,
        Commands::Start(args) => commands::lifecycle::start(&ctx, args).await,
        Commands::Stop(args) => commands::lifecycle::stop(&ctx, args).await,
        Commands::Restart(args) => commands::lifecycle::restart(&ctx, args).await,
        Commands::Kill(args) => commands::lifecycle::kill(&ctx, args).await,
        Commands::Ps => commands::status::ps(&ctx).await,
        Commands::Status(args) => commands::status::status(&ctx, args).await,
        Commands::Attach(args) => commands::logs::attach(&ctx, args).await,
        Commands::Logs(args) => commands::logs::logs(&ctx, args).await,
        Commands::Exec(args) => commands::exec::run(&ctx, args).await,
        Commands::Backup(args) => commands::backup::run(&ctx, args).await,
        Commands::Config(args) => commands::config_cmd::run(&ctx, args).await,
        Commands::Doctor => commands::doctor::run(&ctx).await,
        Commands::Service(args) => commands::service::run(&ctx, args).await,
        Commands::Core(args) => commands::core_cmd::run(&ctx, args).await,
        Commands::Mod(args) => commands::mod_cmd::run(&ctx, args).await,
        Commands::Ui => tui::run_ui(&ctx).await,
        Commands::Completions(args) => commands::completions::run(args),
        Commands::Daemon(args) => commands::daemon::run(&ctx, args).await,
    };

    match result {
        Ok(()) => ExitCode::from(exit_code::SUCCESS as u8),
        Err(err) => {
            if ctx.json {
                let body = serde_json::json!({
                    "ok": false,
                    "exit_code": err.code,
                    "error": err.message,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).unwrap_or_default()
                );
            } else {
                eprintln!("错误: {}", err.message);
            }
            ExitCode::from(err.code.clamp(0, 255) as u8)
        }
    }
}

fn init_tracing(verbose: u8, is_daemon: bool) {
    let default_level = match (is_daemon, verbose) {
        (_, 2..) => "debug",
        (_, 1) => "info",
        (true, 0) => "info",
        (false, 0) => "warn",
    };

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn verify_cli_command_tree() {
        crate::Cli::command().debug_assert();
    }
}
