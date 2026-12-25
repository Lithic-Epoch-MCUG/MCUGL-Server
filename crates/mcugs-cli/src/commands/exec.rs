use clap::Args;
use mcugs_protocol::ServerExecResult;
use serde_json::json;

use crate::client::DaemonClient;
use crate::{AppContext, CliResult};

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// 服务器名称
    pub name: String,

    /// 收集控制台回显的等待毫秒数
    #[arg(long, default_value_t = 1500)]
    pub wait_ms: u64,

    /// 要发送给服务器的控制台命令
    #[arg(required = true, trailing_var_arg = true)]
    pub command: Vec<String>,
}

pub async fn run(ctx: &AppContext, args: ExecArgs) -> CliResult<()> {
    let cmd_str = args.command.join(" ");
    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let res: ServerExecResult = client
        .call(
            "server.exec",
            json!({
                "name": args.name,
                "command": cmd_str,
                "wait_ms": args.wait_ms,
            }),
        )
        .await?;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        for entry in res.output {
            println!("{}", entry.line);
        }
    }
    Ok(())
}
