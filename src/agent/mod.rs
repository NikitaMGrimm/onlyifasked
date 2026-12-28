//! Answering agents. Only a validated verdict crosses the port.
mod builtin;
mod command;
pub(crate) mod files;
pub(crate) mod links;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::time::timeout;

use self::files::Files;
use crate::config::{AgentConfig, Config, DiscordConfig, Isolation, Secret};
use crate::domain::{Action, Message, Ticket, Verdict};
use crate::gate;
use crate::model::{self, Model};
use crate::ports::{Agent, PortError, PortResult};

pub fn new(config: &Config) -> Result<Box<dyn Agent>> {
    Ok(Box::new(Answerer {
        config: config.clone(),
        runner: runner(config)?,
    }))
}

fn runner(config: &Config) -> Result<Runner> {
    match &config.agent {
        AgentConfig::Builtin {
            provider,
            api,
            model,
            base_url,
            api_key_env,
            max_steps,
            ..
        } => {
            let key = Secret::load(api_key_env)?;
            Ok(Runner::Builtin(
                model::new(*provider, model, base_url.as_deref(), *api, &key)?,
                *max_steps,
            ))
        }
        AgentConfig::Command { isolation, env, .. } => {
            if *isolation == Isolation::None {
                eprintln!(
                    "Warning! Agent isolation is off. The command has full access as the bot user."
                );
            }
            let vars = env
                .iter()
                .map(|name| Ok((name.clone(), Secret::load(name)?)))
                .collect::<Result<_>>()?;
            Ok(Runner::Command(vars))
        }
    }
}

pub fn with_model(config: &Config, model: Box<dyn Model>) -> Result<Box<dyn Agent>> {
    let AgentConfig::Builtin { max_steps, .. } = config.agent else {
        bail!("choose the builtin agent to use a model");
    };
    Ok(Box::new(Answerer {
        config: config.clone(),
        runner: Runner::Builtin(model, max_steps),
    }))
}

pub async fn preflight(config: &Config) -> Result<Vec<String>> {
    let cfg = config.clone();
    let (usable, warnings) = blocking(move || Files::open(&cfg, None)?.check()).await?;
    ensure!(
        usable > 0,
        "add a readable, nonempty text file to knowledge/\n{}",
        warnings.join("\n")
    );
    if let AgentConfig::Command {
        isolation: Isolation::Docker,
        image,
        ..
    } = &config.agent
    {
        command::check(image.as_deref().ok_or(PortError::Invalid)?).await?;
    }
    Ok(warnings)
}

struct Answerer {
    config: Config,
    runner: Runner,
}

enum Runner {
    Builtin(Box<dyn Model>, u32),
    Command(Vec<(String, Secret)>),
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> PortResult<T> + Send + 'static,
) -> PortResult<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| PortError::Unavailable)?
}

#[async_trait]
impl Agent for Answerer {
    async fn run(&self, ticket: &Ticket, attachments: &Path) -> PortResult<Verdict> {
        let duration = Duration::from_secs(self.config.agent.timeout_seconds().into());
        let mut container = None;
        let result = timeout(duration, async {
            let mut config = self.config.clone();
            let path = attachments.to_owned();
            let (config, files, _guard) = blocking(move || {
                let guard = if config.improve.is_some() {
                    let lock = crate::improve::reader(&config).map_err(|_| PortError::Denied)?;
                    config.instructions =
                        crate::improve::instructions(&config).map_err(|_| PortError::Denied)?;
                    Some(lock)
                } else {
                    None
                };
                config.notes = crate::improve::news(&config).unwrap_or_else(|_| {
                    tracing::warn!("Answering without notes/. Check its files, count and size.");
                    Default::default()
                });
                let files = Files::open(&config, Some(&path))?;
                Ok((config, files, guard))
            })
            .await?;
            match &self.runner {
                Runner::Builtin(model, max_steps) => {
                    builtin::run(&**model, *max_steps, &config, ticket, Arc::new(files)).await
                }
                Runner::Command(vars) => {
                    let verdict =
                        command::run(&config, ticket, attachments, &files, vars, &mut container)
                            .await?;
                    blocking(move || {
                        validate(verdict, &config, Evidence::Cited(&files)).map_err(|error| {
                            match error {
                                Invalid::Verdict => PortError::Invalid,
                                Invalid::Link => PortError::UnsafeLink,
                            }
                        })
                    })
                    .await
                }
            }
        })
        .await
        .unwrap_or(Err(PortError::Timeout));
        if let Some(container) = container {
            container.remove().await;
        }
        result
    }
}

/// What an agent needs to know about a ticket, without the bookkeeping.
fn view(ticket: &Ticket, discord: &DiscordConfig) -> Value {
    let latest = ticket.burst.latest();
    let messages = |list: &[Message]| -> Vec<Value> {
        list.iter()
            .map(|m| {
                let mut item = json!({
                    "id":m.id, "at":m.timestamp.strftime("%F %T UTC").to_string(),
                    "author":gate::role(discord, m, &latest.author_id), "name":m.author_name,
                    "content":m.content, "reply_to":m.reply_to,
                });
                if !m.attachments.is_empty() {
                    item["attachments"] = m
                        .attachments
                        .iter()
                        .map(|a| json!({"name":a.name,"file":a.file}))
                        .collect();
                }
                item
            })
            .collect()
    };
    let mut data = json!({
        "id":ticket.id,
        "channel":{"id":latest.channel_id,"name":latest.channel_name,"parent":latest.parent_id},
        "asker":latest.author_id,
        "recent":messages(&ticket.recent),
        "question":messages(&ticket.burst.messages),
    });
    if !ticket.missing_attachments.is_empty() {
        data["missing_attachments"] = json!(ticket.missing_attachments);
    }
    if let Some(reply) = &ticket.held_reply {
        data["held_reply"] = json!(reply);
    }
    data
}

pub struct Improver(pub Config);

#[async_trait]
impl crate::ports::Reviewer for Improver {
    async fn review(&self, mut input: serde_json::Value) -> PortResult<serde_json::Value> {
        let mut config = self.0.clone();
        let settings = config.improve.take().ok_or(PortError::Denied)?;
        if let Some(agent) = settings.agent {
            config.agent = agent;
        }
        let mut container = None;
        let duration = Duration::from_secs(config.agent.timeout_seconds().into());
        let result = timeout(duration, async {
            let cfg = config.clone();
            let files = blocking(move || Files::open(&cfg, None)).await?;
            input["knowledge_files"] =
                serde_json::json!(&files.knowledge[..files.knowledge.len().min(256)]);
            match runner(&config).map_err(|_| PortError::Unavailable)? {
                Runner::Builtin(model, steps) => {
                    builtin::review(&*model, steps, input, Arc::new(files)).await
                }
                Runner::Command(vars) => {
                    let bytes =
                        command::invoke(&config, None, &vars, &mut container, input).await?;
                    serde_json::from_slice(&bytes).map_err(|_| PortError::Invalid)
                }
            }
        })
        .await
        .unwrap_or(Err(PortError::Timeout));
        if let Some(c) = container {
            c.remove().await;
        }
        result
    }
}

enum Evidence<'a> {
    Read(&'a [(String, String)]),
    Cited(&'a Files),
}

enum Invalid {
    Verdict,
    Link,
}

fn validate(verdict: Verdict, config: &Config, evidence: Evidence<'_>) -> Result<Verdict, Invalid> {
    let require_source = config.agent.require_source();
    // A reviewer can create knowledge/ files. Their names (e.g. a bare
    // .md domain) must not themselves authorize new destinations.
    let verify = |pending: &mut std::collections::HashSet<&str>, path: &str, text: &str| {
        let path = if config.improve.is_some() && path.starts_with("knowledge/") {
            ""
        } else {
            path
        };
        links::verify(pending, path, text);
    };
    let reply = verdict.reply.as_deref().unwrap_or_default().trim();
    let valid = match verdict.action {
        Action::Answer => !reply.is_empty() && (!require_source || !verdict.sources.is_empty()),
        Action::Ask => {
            // Models often add a sentence after the question. Losing the whole
            // reply over that would be worse.
            reply.contains(['?', '？', '؟']) && reply.contains(char::is_alphanumeric)
        }
        Action::Silent => verdict.reply.is_none(),
    };
    if !valid || verdict.reason.trim().is_empty() || verdict.sources.len() > 16 {
        return Err(Invalid::Verdict);
    }
    let mut pending = links::targets(reply).ok_or(Invalid::Link)?;
    for (path, text) in &config.notes {
        verify(&mut pending, path, text);
    }
    let mut sources = verdict
        .sources
        .iter()
        .filter(|path| !config.notes.contains_key(*path));
    match evidence {
        Evidence::Read(passages) => {
            if !sources.all(|s| passages.iter().any(|(path, _)| path == s)) {
                return Err(Invalid::Verdict);
            }
            for (path, passage) in passages {
                verify(&mut pending, path, passage);
            }
        }
        Evidence::Cited(files) => {
            for path in sources {
                let text = files.source(path).ok_or(Invalid::Verdict)?;
                verify(&mut pending, path, &text);
            }
        }
    }
    if !pending.is_empty() {
        return Err(Invalid::Link);
    }
    Ok(verdict)
}
