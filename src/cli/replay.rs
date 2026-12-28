use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use jiff::Timestamp;
use onlyifasked::agent;
use onlyifasked::config::{Config, Mode};
use onlyifasked::domain::{Burst, Decision, Event, Message, Ticket, Verdict};
use onlyifasked::filter::ModelFilter;
use onlyifasked::pipeline::Pipeline;
use onlyifasked::ports::{Agent, Chat, Clock, Filter, PortError, PortResult};
use onlyifasked::store::Store;
use onlyifasked::test_support::{FakeAgent, FakeChat, FakeFilter};
use serde_json::Value;
use tokio::runtime::{Builder, Handle};
use tokio::time::{Instant, sleep_until};

use super::output::{ReplayRow, clean_terminal, print_replay};

struct RealTime<T: ?Sized> {
    client: Arc<T>,
    runtime: Handle,
}

impl<T: ?Sized> RealTime<T> {
    // A blocking task holds Tokio's simulated clock still. Drive the call on
    // the outer runtime so HTTP, deadlines and cleanup all use real time.
    async fn call<R: Send + 'static>(
        &self,
        progress: &str,
        call: impl Future<Output = PortResult<R>> + Send + 'static,
    ) -> PortResult<R> {
        if std::io::stderr().is_terminal() {
            eprintln!("{progress}");
        }
        let runtime = self.runtime.clone();
        tokio::task::spawn_blocking(move || runtime.block_on(call))
            .await
            .map_err(|_| PortError::Unavailable)?
    }
}

#[async_trait]
impl Filter for RealTime<ModelFilter> {
    async fn score(&self, burst: &Burst, recent: &[Message]) -> PortResult<f64> {
        let (filter, burst, recent) = (self.client.clone(), burst.clone(), recent.to_vec());
        self.call("Filtering a question…", async move {
            filter.score(&burst, &recent).await
        })
        .await
    }
}

#[async_trait]
impl Agent for RealTime<dyn Agent> {
    async fn run(&self, ticket: &Ticket, attachments: &Path) -> PortResult<Verdict> {
        let (agent, ticket, dir) = (self.client.clone(), ticket.clone(), attachments.to_owned());
        self.call("Running the answer agent…", async move {
            agent.run(&ticket, &dir).await
        })
        .await
    }
}

struct ReplayClock(Mutex<Timestamp>);
impl ReplayClock {
    fn set(&self, now: Timestamp) {
        *self.0.lock().unwrap() = now;
    }
}
impl Clock for ReplayClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

struct ReplayChat {
    inner: FakeChat,
    events: Mutex<VecDeque<(Instant, PortResult<Event>)>>,
    clock: Arc<ReplayClock>,
}
#[async_trait]
impl Chat for ReplayChat {
    async fn next_event(&self) -> PortResult<Option<Event>> {
        let Some((at, event)) = self.events.lock().unwrap().pop_front() else {
            return Ok(None);
        };
        sleep_until(at).await;
        if let Ok(event) = &event {
            self.set_clock(event);
        }
        self.inner.events.lock().unwrap().push_back(event);
        self.inner.next_event().await
    }
    async fn recent(&self, channel: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.inner.recent(channel, limit).await
    }
    async fn after(&self, channel: &str, cursor: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.inner.after(channel, cursor, limit).await
    }

    async fn message(&self, channel: &str, id: &str) -> PortResult<Option<Message>> {
        self.inner.message(channel, id).await
    }
    async fn reply(&self, channel: &str, id: &str, text: &str, nonce: &str) -> PortResult<String> {
        self.inner.reply(channel, id, text, nonce).await
    }
    async fn find_reply(&self, channel: &str, id: &str, nonce: &str) -> PortResult<Option<String>> {
        self.inner.find_reply(channel, id, nonce).await
    }
    async fn download(
        &self,
        attachment: &onlyifasked::domain::Attachment,
        max: usize,
    ) -> PortResult<Vec<u8>> {
        self.inner.download(attachment, max).await
    }
}
impl ReplayChat {
    fn set_clock(&self, event: &Event) {
        let message = match event {
            Event::Created { message } | Event::Edited { message } => Some(message),
            _ => None,
        };
        if let Some(message) = message {
            self.clock.set(message.timestamp);
        }
    }
}

#[derive(Default)]
struct Names {
    channels: HashMap<String, String>,
    authors: HashMap<String, String>,
}

impl Names {
    fn row(&self, decision: Decision, message: Option<&Message>) -> ReplayRow {
        let channel = self
            .channels
            .get(&decision.channel_id)
            .map(|name| format!("#{}", name.trim_start_matches('#')))
            .unwrap_or_else(|| decision.channel_id.clone());
        let author = message.map_or("—", |m| {
            self.authors.get(&m.author_id).unwrap_or(&m.author_id)
        });
        let first = message.map_or("[deleted]", |m| {
            m.content.lines().next().unwrap_or_default()
        });
        let recipient = message
            .and_then(|m| m.reply_to_author.as_ref())
            .and_then(|id| self.authors.get(id));
        ReplayRow {
            at: message.map_or(decision.at, |m| m.timestamp),
            channel: clean_terminal(&channel),
            author: clean_terminal(author),
            text: clean_terminal(first),
            recipient: recipient.map(|name| clean_terminal(name)),
            decision,
        }
    }
}

pub(super) async fn replay(
    file: PathBuf,
    dir: PathBuf,
    script: Option<PathBuf>,
    scores: bool,
) -> Result<()> {
    let runtime = Handle::current();
    // Own the paused runtime on a synchronous thread so it can shut down
    // there, even when reading the replay or setting up a client fails.
    tokio::task::spawn_blocking(move || {
        Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()?
            .block_on(simulate(&file, &dir, script.as_deref(), scores, runtime))
    })
    .await?
}

async fn simulate(
    file: &Path,
    dir: &Path,
    script: Option<&Path>,
    scores: bool,
    runtime: Handle,
) -> Result<()> {
    let mut config = Config::load(dir)?;
    config.mode = Mode::DryRun;
    let (events, names) = read_replay(file)?;
    let count = events
        .iter()
        .filter(|e| matches!(e, Event::Created { .. }))
        .count();
    let first = events
        .iter()
        .find_map(|e| match e {
            Event::Created { message } | Event::Edited { message } => Some(message.timestamp),
            _ => None,
        })
        .unwrap_or_else(Timestamp::now);
    let start = Instant::now();
    let mut queue = VecDeque::new();
    for event in events {
        let timestamp = match &event {
            Event::Created { message } | Event::Edited { message } => message.timestamp,
            _ => first,
        };
        let delta = timestamp
            .as_millisecond()
            .saturating_sub(first.as_millisecond())
            .max(0) as u64;
        queue.push_back((start + Duration::from_millis(delta), Ok(event)));
    }
    let clock = Arc::new(ReplayClock(Mutex::new(first)));
    let chat = ReplayChat {
        inner: FakeChat::default(),
        events: Mutex::new(queue),
        clock: clock.clone(),
    };
    let (filter, agent): (Box<dyn Filter>, Box<dyn Agent>) = if let Some(script) = script {
        let (filters, agents) = read_script(script)?;
        (
            Box::new(FakeFilter(Mutex::new(filters))),
            Box::new(FakeAgent(Mutex::new(agents))),
        )
    } else {
        let filter = ModelFilter::load(&config.filter, &config.discord)?;
        let agent = agent::new(&config)?;
        (
            Box::new(RealTime {
                client: Arc::new(filter),
                runtime: runtime.clone(),
            }),
            Box::new(RealTime {
                client: Arc::<dyn Agent>::from(agent),
                runtime,
            }),
        )
    };
    let mut store = Store::memory()?;
    let mut decisions = vec![];
    let pipeline = Pipeline::new(&config, &mut store, &chat, &*filter, &*agent, &*clock);
    pipeline
        .run(std::future::pending::<()>(), |decision| {
            let mut public = decision.clone();
            public.verdict = None;
            decisions.push(public);
        })
        .await?;
    // Later edits and deletions can erase private verdicts, including those
    // based on deleted context. Only use text still present at the end.
    let mut verdicts: HashMap<_, _> = store
        .recent_decisions(decisions.len())?
        .into_iter()
        .filter_map(|d| Some((d.message_id, d.verdict?)))
        .collect();
    let messages = chat.inner.messages.into_inner().unwrap();
    let history: HashMap<_, _> = messages.iter().map(|m| (&m.id, m)).collect();
    let mut rows: Vec<_> = decisions
        .into_iter()
        .map(|mut decision| {
            decision.verdict = verdicts.remove(&decision.message_id);
            let message = history.get(&decision.message_id).copied();
            names.row(decision, message)
        })
        .collect();
    // A helper's reply can reach a decision before the original question.
    rows.sort_by_key(|row| row.at);
    print_replay(&rows, count, scores);
    Ok(())
}

fn read_replay(path: &Path) -> Result<(Vec<Event>, Names)> {
    let text =
        fs::read_to_string(path).with_context(|| format!("read replay file {}", path.display()))?;
    let mut events = vec![];
    let mut names = Names::default();
    for (line, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let mut value: Value = serde_json::from_str(raw)
            .with_context(|| format!("invalid replay JSON on line {}", line + 1))?;
        if let Some(message) = value.get("message") {
            if let Some(id) = message.get("channel_id").and_then(Value::as_str)
                && let Some(name) = message
                    .get("channel_name")
                    .or_else(|| message.get("channel"))
                    .and_then(Value::as_str)
            {
                names.channels.insert(id.into(), name.into());
            }
            if let Some(id) = message.get("author_id").and_then(Value::as_str)
                && let Some(name) = message
                    .get("author_name")
                    .or_else(|| message.get("author"))
                    .and_then(Value::as_str)
            {
                names.authors.insert(id.into(), name.into());
            }
        }
        events.push(
            serde_json::from_value(value.take())
                .with_context(|| format!("invalid replay event on line {}", line + 1))?,
        );
    }
    Ok((events, names))
}

type ScriptAnswers = (VecDeque<PortResult<f64>>, VecDeque<PortResult<Verdict>>);

fn read_script(path: &Path) -> Result<ScriptAnswers> {
    let mut filters = VecDeque::new();
    let mut agents = VecDeque::new();
    for (line, raw) in fs::read_to_string(path)?.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(raw)
            .with_context(|| format!("invalid script JSON on line {}", line + 1))?;
        if let Some(score) = value.get("filter") {
            filters.push_back(Ok(score.as_f64().ok_or_else(|| {
                anyhow::anyhow!("script filter on line {} must be a number", line + 1)
            })?));
        } else if let Some(answer) = value.get("agent") {
            let verdict = serde_json::from_value(answer.clone()).map_err(|_| {
                anyhow::anyhow!("script agent on line {} must be a verdict", line + 1)
            })?;
            agents.push_back(Ok(verdict));
        } else {
            bail!("script line {} must contain filter or agent", line + 1);
        }
    }
    Ok((filters, agents))
}
