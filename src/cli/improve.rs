use std::path::Path;

use anyhow::{Result, bail, ensure};
use clap::Args;
use onlyifasked::agent::Improver;
use onlyifasked::config::{Config, Secret};
use onlyifasked::discord::Discord;
use onlyifasked::improve;
use onlyifasked::ports::{Chat, SystemClock};

use super::output::clean_terminal;

#[derive(Args, Default)]
#[group(multiple = false)]
pub(super) struct Action {
    /// List passes without private text.
    #[arg(long)]
    list: bool,
    /// Read the private report and diff.
    #[arg(long)]
    show: Option<i64>,
    /// Apply a saved proposal.
    #[arg(long)]
    accept: Option<i64>,
    /// Restore the files from before an applied pass.
    #[arg(long)]
    undo: Option<i64>,
}

pub(super) async fn execute(dir: &Path, action: Action) -> Result<()> {
    let config = Config::load(dir)?;
    if action.list {
        for line in
            improve::list(&config).map_err(|_| anyhow::anyhow!("could not read pass history"))?
        {
            println!("{line}");
        }
    } else if let Some(id) = action.show {
        for line in improve::show(&config, id)
            .map_err(|_| anyhow::anyhow!("no saved report for that pass"))?
        {
            println!("{}", clean_terminal(&line));
        }
    } else if let Some(id) = action.accept.or(action.undo) {
        if improve::change(&config, id, action.undo.is_some()).is_err() {
            bail!(
                "cannot change pass #{id}. Check the pass state, file contents, permissions and other reviews."
            );
        }
        println!(
            "Pass #{id} {}",
            if action.undo.is_some() {
                "undone"
            } else {
                "applied"
            }
        );
    } else {
        ensure!(
            config.improve.is_some(),
            "add [improve] to onlyifasked.toml to enable reviews"
        );
        let chat = Secret::load(&config.discord.token_env)
            .ok()
            .map(|token| Discord::history(&config, &token))
            .transpose()?;
        let reviewer = Improver(config.clone());
        match improve::once(
            &config,
            chat.as_ref().map(|c| c as &dyn Chat),
            &reviewer,
            &SystemClock,
            true,
        )
        .await
        {
            Ok(Some(id)) => println!("Completed pass #{id}. Use improve --show {id} to read it."),
            Ok(None) => println!("No new decisions or notes, or daily limit reached."),
            Err(error) => bail!(
                "review failed. {}",
                improve::rejected(&error).unwrap_or_else(|| {
                    "Check improve.md, notes, Discord access, agent settings and file permissions."
                        .into()
                })
            ),
        }
    }
    Ok(())
}
