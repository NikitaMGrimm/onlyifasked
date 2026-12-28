use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use jiff::Timestamp;
use onlyifasked::agent;
use onlyifasked::config::{Config, Secret};
use onlyifasked::discord;
use onlyifasked::domain::{Burst, Message, Ticket};
use onlyifasked::filter::ModelFilter;
use onlyifasked::ports::{Filter, PortError};
use serde_json::json;

fn check_files(config: &Config) -> Result<()> {
    let count = readable_files(&config.knowledge)?;
    ensure!(
        count > 0,
        "add a readable, nonempty text file to knowledge/"
    );
    println!("Offline check: files are valid");
    println!("instructions.md: ok");
    println!("knowledge/: {count} readable file(s)");
    let mut placeholders = vec!["discord.guild".to_owned(), "discord.token_env".to_owned()];
    if config.channels.keys().any(|key| key != "default") {
        placeholders.push("channels.<id>".into());
    }
    if config.filter.provider != "http" {
        placeholders.push("filter.model".into());
    }
    placeholders.push(config.discord.token_env.clone());
    placeholders.extend(config.filter.api_key_env.clone());
    if let onlyifasked::config::AgentConfig::Builtin { api_key_env, .. } = &config.agent {
        placeholders.push("agent.model".into());
        placeholders.push(api_key_env.clone());
    }
    placeholders.sort();
    placeholders.dedup();
    println!("Fill in before a live check: {}", placeholders.join(", "));
    Ok(())
}

pub(super) async fn check(dir: &Path, offline: bool) -> Result<()> {
    let config = Config::load(dir)?;
    if config.improve.is_some() {
        onlyifasked::improve::check(&config).map_err(|_|anyhow::anyhow!(
            "check improve.md, instructions.md, notes and suggestions for unreadable files, links or size limits"
        ))?;
    }
    if offline {
        return check_files(&config);
    }
    let mut failed = false;
    println!("Check for {}", config.root.display());
    match Secret::load(&config.discord.token_env) {
        Ok(token) => match discord::preflight(&config, &token).await {
            Ok(report) => {
                println!("Discord token: ok");
                if !report.message_content {
                    failed = true;
                    println!(
                        "Discord Message Content Intent: FAIL — enable it in the Developer Portal"
                    );
                } else {
                    println!("Discord Message Content Intent: ok");
                }
                if !report.in_guild {
                    failed = true;
                    println!("Discord server: FAIL — invite the bot to the configured guild");
                }
                for channel in report.channels {
                    let good = channel.view
                        && channel.read_history
                        && channel.send
                        && channel.send_in_threads;
                    if !good {
                        failed = true;
                        println!(
                            "Channel {}: FAIL — grant View Channel, Read Message History, Send Messages and Send Messages in Threads",
                            channel.channel_id
                        );
                    } else {
                        println!("Channel {} permissions: ok", channel.channel_id);
                    }
                }
            }
            Err(error) => {
                failed = true;
                println!("Discord preflight: FAIL — {}", discord_fix(error));
            }
        },
        Err(error) => {
            failed = true;
            println!("Discord token: FAIL — {error}");
        }
    }
    match agent::preflight(&config).await {
        Ok(warnings) => {
            for warning in warnings {
                println!("Agent files: skipped {warning}");
            }
            println!("Agent files and runtime: ok");
        }
        Err(error) => {
            failed = true;
            println!(
                "Agent preflight: FAIL — {error} Fix the knowledge files or configured agent runtime."
            );
        }
    }
    let filter = match ModelFilter::load(&config.filter, &config.discord) {
        Ok(filter) => Some(filter),
        Err(error) => {
            failed = true;
            println!("Filter model setup: FAIL — {error}");
            None
        }
    };
    if let Some(filter) = filter {
        let message = sample_message(&config);
        let burst = Burst {
            messages: vec![message],
        };
        match filter.score(&burst, &[]).await {
            Ok(score) if (0.0..=1.0).contains(&score) => println!("Filter model call: ok"),
            Ok(_) | Err(_) => {
                failed = true;
                println!(
                    "Filter model call: FAIL — return a JSON probability from 0 to 1 from the configured model"
                );
            }
        }
    }
    match agent::new(&config) {
        Ok(agent) => {
            let ticket = Ticket {
                id: 0,
                burst: Burst {
                    messages: vec![sample_message(&config)],
                },
                recent: vec![],
                missing_attachments: vec![],
                held_reply: None,
                created_at: Timestamp::now(),
            };
            match tempfile::tempdir() {
                Ok(dir) => match agent.run(&ticket, dir.path()).await {
                    Ok(_) => println!("Agent model call: ok"),
                    Err(_) => {
                        failed = true;
                        println!(
                            "Agent model call: FAIL — return a valid verdict with a readable source from knowledge/ or sources/"
                        );
                    }
                },
                Err(_) => {
                    failed = true;
                    println!("Agent model call: FAIL — create a temporary attachment directory");
                }
            }
        }
        Err(error) => {
            failed = true;
            println!("Agent model setup: FAIL — {error}");
        }
    }
    if failed {
        bail!("check failed")
    } else {
        Ok(())
    }
}

fn readable_files(root: &Path) -> Result<usize> {
    let mut count = 0;
    for entry in walkdir(root)? {
        let path = entry?;
        if path.is_file()
            && fs::read(&path)
                .is_ok_and(|bytes| !bytes.is_empty() && std::str::from_utf8(&bytes).is_ok())
        {
            count += 1;
        }
    }
    Ok(count)
}

fn walkdir(root: &Path) -> Result<Vec<Result<PathBuf>>> {
    let mut out = vec![];
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else if entry.file_type()?.is_file() {
                out.push(Ok(path));
            }
        }
    }
    Ok(out)
}

fn sample_message(config: &Config) -> Message {
    serde_json::from_value(json!({"id":"1","guild_id":config.discord.guild,"channel_id":"1","author_id":"1","timestamp":Timestamp::now(),"content":"How do I use this?"})).expect("sample message")
}

pub(super) fn discord_fix(error: PortError) -> &'static str {
    match error {
        PortError::Denied => "check the bot token, guild membership and Discord permissions",
        PortError::Timeout => "check network access and Discord availability",
        PortError::Unavailable => "check network access and Discord availability",
        PortError::Invalid | PortError::UnsafeLink | PortError::TooLarge => {
            "check the configured guild and channel IDs"
        }
    }
}
