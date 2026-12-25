use std::io;

use clap::{Args, CommandFactory, ValueEnum};
use clap_complete::{Shell, generate};

use crate::{Cli, CliResult};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// 目标 Shell 类型 (bash | zsh | fish)
    #[arg(value_enum)]
    pub shell: ShellKind,
}

pub fn run(args: CompletionsArgs) -> CliResult<()> {
    let mut cmd = Cli::command();
    let shell = match args.shell {
        ShellKind::Bash => Shell::Bash,
        ShellKind::Zsh => Shell::Zsh,
        ShellKind::Fish => Shell::Fish,
    };
    generate(shell, &mut cmd, "mcugs", &mut io::stdout());
    Ok(())
}
