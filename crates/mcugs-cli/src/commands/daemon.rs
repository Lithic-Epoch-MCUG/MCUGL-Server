use clap::Args;
use mcugs_daemon::{DaemonOptions, run_daemon};
use mcugs_protocol::exit_code;

use crate::{AppContext, CliError, CliResult};

#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// 前台运行守护进程（供 systemd 或 WSL 调试使用）
    #[arg(long, default_value_t = true)]
    pub foreground: bool,

    /// 启动时不自动拉起 auto_start = true 的服务器
    #[arg(long)]
    pub no_autostart: bool,
}

pub async fn run(ctx: &AppContext, args: DaemonArgs) -> CliResult<()> {
    let opts = DaemonOptions {
        auto_start: !args.no_autostart,
    };
    run_daemon(ctx.paths.clone(), opts)
        .await
        .map_err(|e| CliError::new(exit_code::GENERAL_ERROR, e.to_string()))
}
