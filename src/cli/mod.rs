mod check;
mod improve;
mod init;
mod log;
mod output;
mod reasons;
mod replay;
mod run;

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use check::check;
use init::init;
use log::log;
use replay::replay;
use run::run;

#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a community folder with sample settings and knowledge.
    Init {
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Check settings, credentials, permissions and models.
    Check {
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Validate files without reading secrets or contacting Discord or models.
        #[arg(long)]
        offline: bool,
    },
    /// Connect to Discord and listen for questions.
    Run {
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Review new decisions and notes, or manage saved passes.
    Improve {
        #[arg(default_value = ".")]
        dir: PathBuf,
        #[command(flatten)]
        action: improve::Action,
    },
    /// Replay a JSON Lines conversation without Discord.
    Replay {
        file: PathBuf,
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Read model answers from this file for an offline replay.
        #[arg(long)]
        script: Option<PathBuf>,
        /// Show the filter score when a burst was scored.
        #[arg(long)]
        scores: bool,
    },
    /// Show recent decisions without revealing message text.
    Log {
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Print JSON Lines instead of the readable table.
        #[arg(long)]
        json: bool,
        /// Print private drafts and reasons for silence or clarification.
        #[arg(long)]
        replies: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

impl Cli {
    pub async fn execute(self) -> Result<()> {
        init_tracing();
        match self.command {
            Command::Init { dir } => init(&dir),
            Command::Log {
                dir,
                json,
                replies,
                limit,
            } => log(&dir, json, replies, limit),
            Command::Check { dir, offline } => check(&dir, offline).await,
            Command::Improve { dir, action } => improve::execute(&dir, action).await,
            Command::Run { dir } => run(&dir).await,
            Command::Replay {
                file,
                dir,
                script,
                scores,
            } => replay(file, dir, script, scores).await,
        }
    }
}

fn init_tracing() {
    use tracing_subscriber::prelude::*;
    let ansi = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let filter =
        tracing_subscriber::filter::filter_fn(|meta| meta.target().starts_with("onlyifasked"));
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(ansi)
        .with_target(false)
        .with_filter(filter);
    let _ = tracing_subscriber::registry().with(layer).try_init();
}
