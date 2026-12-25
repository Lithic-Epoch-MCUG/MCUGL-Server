use mcugs_core::doctor::{CheckStatus, run_doctor};

use crate::{AppContext, CliResult};

pub async fn run(ctx: &AppContext) -> CliResult<()> {
    let report = run_doctor(&ctx.paths).await;

    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        return Ok(());
    }

    println!("MCUGServer 云服务器环境体检报告\n");
    for check in &report.checks {
        let badge = match (check.status, ctx.color) {
            (CheckStatus::Ok, true) => "\x1b[32m[OK]\x1b[0m  ",
            (CheckStatus::Warn, true) => "\x1b[33m[WARN]\x1b[0m",
            (CheckStatus::Fail, true) => "\x1b[31m[FAIL]\x1b[0m",
            (CheckStatus::Ok, false) => "[OK]  ",
            (CheckStatus::Warn, false) => "[WARN]",
            (CheckStatus::Fail, false) => "[FAIL]",
        };
        println!("{badge} {}: {}", check.name, check.detail);
        if let Some(ref suggestion) = check.suggestion {
            println!("       建议: {suggestion}");
        }
    }

    println!();
    if report.ok {
        println!("体检总结: 未发现阻断性问题。");
    } else {
        println!("体检总结: 发现严重问题 (FAIL)，请先按上述建议修复。");
    }
    Ok(())
}
