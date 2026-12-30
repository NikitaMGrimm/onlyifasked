//! One writer and two independent, cancellable futures. Keeping the gateway
//! read alive across ticks also works with a non-cancellation-safe Chat.
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures_util::future::BoxFuture;
use tempfile::TempDir;
use tokio::time::{Instant, sleep_until};

use crate::burst::Bursts;
use crate::config::{Config, Limits, Mode};
use crate::delivery::{self, Block};
use crate::domain::{
    Action, Attachment, AttachmentFailure, Burst, Decision, Event, Message, MissingAttachment,
    Outcome, Stage, Ticket, Verdict,
};
use crate::gate;
use crate::ports::{Agent, Chat, Clock, Filter, PortError, PortResult};
use crate::store::{Store, TicketState};

const MAX_WAITING_BURSTS: usize = 64;

type ScreeningResult = Result<(Vec<Message>, Option<f64>), &'static str>;

struct Screening<'a> {
    burst: Arc<Burst>,
    needs_score: bool,
    // Context is fetched inside the future. Drop what was deleted meanwhile.
    deleted: HashSet<String>,
    future: BoxFuture<'a, ScreeningResult>,
}

struct Job<'a> {
    ticket: Arc<Ticket>,
    future: BoxFuture<'a, Step>,
}

enum Step {
    Prepared(PortResult<(TempDir, Files)>),
    Assessed(PortResult<Verdict>),
    Checked(Verdict, Result<(), Block>),
    Reread(PortResult<Vec<Message>>, Verdict),
    Posted(PortResult<String>, Verdict),
}

/// Only a failure of Chat::next_event should trigger a reconnect.
#[derive(Debug, thiserror::Error)]
#[error("event stream failed: {0}")]
pub struct StreamError(pub PortError);

pub struct Pipeline<'a> {
    config: &'a Config,
    store: &'a mut Store,
    chat: &'a dyn Chat,
    filter: &'a dyn Filter,
    agent: &'a dyn Agent,
    clock: &'a dyn Clock,
    bot: Option<String>,
    collecting: Bursts,
    ready: VecDeque<Burst>,
    screening: Option<Screening<'a>>,
    job: Option<Job<'a>>,
}

impl<'a> Pipeline<'a> {
    pub fn new(
        config: &'a Config,
        store: &'a mut Store,
        chat: &'a dyn Chat,
        filter: &'a dyn Filter,
        agent: &'a dyn Agent,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            config,
            store,
            chat,
            filter,
            agent,
            clock,
            bot: None,
            collecting: Bursts::default(),
            ready: VecDeque::new(),
            screening: None,
            job: None,
        }
    }

    /// EOF drains replay. A shutdown signal leaves admitted work in SQLite
    /// for recovery. Only dry runs expose private text to the observer.
    pub async fn run(
        mut self,
        shutdown: impl Future<Output = ()>,
        mut observe: impl FnMut(&Decision),
    ) -> Result<()> {
        let mut cursor = self.store.cursor()?;
        self.store.recover(self.clock.now())?;
        tokio::pin!(shutdown);
        tokio::select! {
            _ = &mut shutdown => {
                self.notify(&mut cursor, &mut observe)?;
                return Ok(());
            }
            result = delivery::reconcile(self.store, self.chat, self.clock) => result?,
        }
        let mut prune_at = Instant::now();
        let mut incoming = self.chat.next_event();
        let mut eof = false;
        loop {
            let now = Instant::now();
            if now >= prune_at {
                self.store
                    .prune(self.clock.now(), self.config.limits.retention_days)?;
                prune_at = now + Duration::from_secs(86_400);
            }
            self.ready.extend(self.collecting.due(now));
            self.start_work()?;
            self.notify(&mut cursor, &mut observe)?;
            if eof
                && self.collecting.deadline().is_none()
                && self.screening.is_none()
                && self.job.is_none()
            {
                return Ok(());
            }
            let wake = self.collecting.deadline().unwrap_or(prune_at).min(prune_at);
            tokio::select! {
                // In a tie, consume edits and cancellations before committing a result.
                biased;
                _ = &mut shutdown => {
                    self.cancel(|_| true, "shutdown")?;
                    self.notify(&mut cursor, &mut observe)?;
                    return Ok(());
                }
                event = &mut incoming, if !eof => match event {
                    Ok(Some(event)) => {
                        self.event(event)?;
                        incoming = self.chat.next_event();
                    }
                    Ok(None) => eof = true,
                    Err(error) => {
                        // Keep admitted waiting tickets across a reconnect. The
                        // interrupted running ticket is recovered according to its
                        // normal one-retry rule when the next pipeline starts.
                        self.cancel(|_| true, "stream_error")?;
                        self.store.recover(self.clock.now())?;
                        self.notify(&mut cursor, &mut observe)?;
                        return Err(StreamError(error).into());
                    }
                },
                result = async { self.screening.as_mut().unwrap().future.as_mut().await }, if self.screening.is_some() => self.admit(result)?,
                result = async { self.job.as_mut().unwrap().future.as_mut().await }, if self.job.is_some() => self.advance(result)?,
                _ = sleep_until(wake) => {}
            }
        }
    }

    fn notify(&self, cursor: &mut i64, observe: &mut impl FnMut(&Decision)) -> Result<()> {
        for mut decision in self.store.since(*cursor)? {
            if self.config.mode == Mode::Live {
                decision.verdict = None;
            }
            observe(&decision);
        }
        *cursor = self.store.cursor()?;
        Ok(())
    }

    fn silent(&mut self, m: &Message, stage: Stage, reason: &str) -> Result<()> {
        self.store
            .record(&Decision::silent(m, self.clock.now(), stage, reason))?;
        Ok(())
    }

    fn reject(&mut self, burst: &Burst, stage: Stage, reason: &str) -> Result<()> {
        self.store.reject_burst(
            burst,
            &Decision::silent(burst.latest(), self.clock.now(), stage, reason),
            None,
        )
    }

    fn cancel(&mut self, matches: impl Fn(&Burst) -> bool, reason: &'static str) -> Result<()> {
        let mut cancelled = self.collecting.take(&matches);
        let mut keep = VecDeque::new();
        for burst in self.ready.drain(..) {
            if matches(&burst) {
                cancelled.push(burst);
            } else {
                keep.push_back(burst);
            }
        }
        self.ready = keep;
        for burst in cancelled {
            self.reject(&burst, Stage::Burst, reason)?;
        }
        if self.screening.as_ref().is_some_and(|s| matches(&s.burst)) {
            let screen = self.screening.take().unwrap();
            self.reject(&screen.burst, Stage::Filter, reason)?;
        }
        Ok(())
    }

    /// When staff will have been quiet for long enough, unless the message
    /// asks the bot directly.
    fn hold(&self, m: &Message) -> Result<Option<Instant>> {
        let bot = self.bot.as_deref().unwrap_or_default();
        if m.mentions.iter().any(|id| id == bot) || self.collecting.mentions(m, bot) {
            return Ok(None);
        }
        let mute = self.config.timing.staff_mute_seconds;
        let left = self.store.muted(&m.channel_id, self.clock.now(), mute)?;
        Ok(left.map(|left| Instant::now() + left))
    }

    /// Update an edited question that is waiting for the filter, or start
    /// its filter call again.
    fn rescreen(&mut self, message: &Message) {
        for m in self.ready.iter_mut().flat_map(|b| &mut b.messages) {
            if m.id == message.id {
                m.clone_from(message);
            }
        }
        if let Some(screen) = self
            .screening
            .take_if(|s| s.burst.messages.iter().any(|m| m.id == message.id))
        {
            let mut burst = Arc::unwrap_or_clone(screen.burst);
            for m in &mut burst.messages {
                if m.id == message.id {
                    m.clone_from(message);
                }
            }
            self.ready.push_front(burst);
        }
    }

    fn event(&mut self, event: Event) -> Result<()> {
        let now = self.clock.now();
        match event {
            Event::Ready { bot_id } => self.bot = Some(bot_id),
            Event::ChannelDeleted { channel_id } => {
                self.store.delete_channel(&channel_id, now)?;
                self.cancel(
                    |b| {
                        b.messages.iter().any(|m| {
                            m.channel_id == channel_id || m.parent_id.as_ref() == Some(&channel_id)
                        })
                    },
                    "deleted",
                )?;
            }
            Event::Deleted { message_id, .. } => {
                self.store.delete_message(&message_id, now)?;
                if let Some(last) = self.collecting.delete(&message_id) {
                    self.silent(&last, Stage::Burst, "deleted")?;
                }
                if let Some(screen) = &mut self.screening {
                    screen.deleted.insert(message_id.clone());
                }
                self.cancel(|b| b.messages.iter().any(|m| m.id == message_id), "deleted")?;
            }
            Event::Edited { message } => {
                if let Some(old) = self.store.message(&message.id)? {
                    if !gate::changed(&old, &message) {
                        return Ok(());
                    }
                    self.store.save_message(&message, now)?;
                }
                if self.collecting.contains(&message.id) {
                    let bot = self.bot.as_deref().unwrap_or_default();
                    let directed = self.collecting.mentions(&message, bot);
                    if let Some(reason) = gate::reject(self.config, bot, &message, directed, 0) {
                        if let Some(last) = self.collecting.delete(&message.id) {
                            self.silent(&last, Stage::Burst, reason)?;
                        }
                    } else {
                        // Take the old text out first. It may have mentioned us.
                        self.collecting.edit(&message, None);
                        let hold = self.hold(&message)?;
                        self.collecting.edit(&message, hold);
                    }
                } else {
                    self.rescreen(&message);
                }
            }
            Event::Created { message: m } => {
                if self.store.handled(&m.id)?
                    || self.collecting.contains(&m.id)
                    || self
                        .ready
                        .iter()
                        .any(|b| b.messages.iter().any(|q| q.id == m.id))
                    || self
                        .screening
                        .as_ref()
                        .is_some_and(|s| s.burst.messages.iter().any(|q| q.id == m.id))
                {
                    return Ok(());
                }
                let Some(bot) = &self.bot else {
                    return self.silent(&m, Stage::Gate, "not_ready");
                };
                let used = self.store.tickets_last_hour(&m.author_id, now)?;
                let directed = self.collecting.mentions(&m, bot);
                if let Some(reason) = gate::reject(self.config, bot, &m, directed, used) {
                    self.silent(&m, Stage::Gate, reason)?;
                    if reason == "staff" {
                        let config = self.config;
                        self.store.staff_spoke(config, &m, now)?;
                        self.cancel(
                            |b| {
                                b.latest().channel_id == m.channel_id
                                    && gate::helps(config, &m, &b.latest().author_id)
                            },
                            "staff",
                        )?;
                        if let Some(until) = self.hold(&m)? {
                            self.collecting.hold(&m.channel_id, until);
                        }
                    }
                    return Ok(());
                }
                let hold = self.hold(&m)?;
                let arrival = Instant::now();
                self.ready.extend(self.collecting.due(arrival));
                let capacity = MAX_WAITING_BURSTS - self.ready.len();
                if let Some(overflow) =
                    self.collecting
                        .push(m, arrival, &self.config.timing, capacity, hold)
                {
                    self.silent(&overflow, Stage::Burst, "burst_limit")?;
                }
            }
        }
        Ok(())
    }

    fn start_work(&mut self) -> Result<()> {
        let Some(bot) = self.bot.clone() else {
            return Ok(());
        };
        let (cfg, chat) = (self.config, self.chat);
        while self.screening.is_none()
            && let Some(burst) = self.ready.pop_front()
        {
            let m = burst.latest();
            if delivery::expired(cfg, m, self.clock.now()) {
                self.reject(&burst, Stage::Burst, "expired")?;
                continue;
            }
            let score = match gate::needs_filter(cfg, &bot, &burst) {
                Ok(required) => required,
                Err(reason) => {
                    self.reject(&burst, Stage::Gate, reason)?;
                    continue;
                }
            };
            let burst = Arc::new(burst);
            self.screening = Some(Screening {
                future: Box::pin(context(cfg, chat, self.clock, burst.clone())),
                needs_score: score,
                deleted: HashSet::new(),
                burst,
            });
        }
        if let Some(job) = &self.job
            && self.store.state(job.ticket.id)? != Some(TicketState::Running)
        {
            self.job = None;
        }
        while self.job.is_none()
            && let Some(ticket) = self.store.claim_next()?
        {
            let latest = ticket.burst.latest();
            // Settings may have changed since admission, including on restart.
            let denied = gate::reject(cfg, &bot, latest, ticket.burst.mentions(&bot), 0)
                .or_else(|| gate::needs_filter(cfg, &bot, &ticket.burst).err());
            let reason = if denied.is_some() {
                denied
            } else if delivery::expired(cfg, latest, self.clock.now()) {
                Some("expired")
            } else if self.store.agent_runs_last_day(self.clock.now())?
                >= cfg.limits.agent_runs_per_day
            {
                Some("agent_limit")
            } else {
                None
            };
            if let Some(reason) = reason {
                self.finish(&ticket, Stage::Queue, reason)?;
                continue;
            }
            let ticket = Arc::new(ticket);
            let input = ticket.clone();
            self.job = Some(Job {
                ticket,
                future: Box::pin(async move {
                    Step::Prepared(attachments(chat, &input, &cfg.limits).await)
                }),
            });
        }
        Ok(())
    }

    fn admit(&mut self, result: ScreeningResult) -> Result<()> {
        let mut screen = self.screening.take().unwrap();
        let (recent, filter_score) = match result {
            Ok((mut messages, score)) => {
                messages.retain(|m| !screen.deleted.contains(&m.id));
                (messages, score)
            }
            Err(reason) => return self.reject(&screen.burst, Stage::Filter, reason),
        };
        let reject = |store: &mut Store, stage, reason: &str, context: Option<&[Message]>| {
            let mut decision =
                Decision::silent(screen.burst.latest(), self.clock.now(), stage, reason);
            decision.filter_score = filter_score;
            store.reject_burst(&screen.burst, &decision, context)
        };
        if filter_score.is_some_and(|score| score < self.config.filter.threshold) {
            return reject(
                self.store,
                Stage::Filter,
                "below_threshold",
                self.config.improve.as_ref().map(|_| recent.as_slice()),
            );
        }
        let limit = self.config.limits.tickets_per_user_per_hour;
        if screen.needs_score {
            if let Some(reason) = self.store.reserve_filter(
                &screen.burst.latest().author_id,
                self.clock.now(),
                limit.saturating_mul(5),
                self.config.limits.filter_calls_per_day,
            )? {
                return self.reject(&screen.burst, Stage::Filter, reason);
            }
            screen.needs_score = false;
            screen.future = Box::pin(score(self.filter, screen.burst.clone(), recent));
            self.screening = Some(screen);
            return Ok(());
        }
        if self
            .store
            .enqueue_scored(
                &screen.burst,
                &recent,
                self.clock.now(),
                limit,
                filter_score,
            )?
            .is_none()
        {
            reject(self.store, Stage::Queue, "user_limit", None)?;
        }
        Ok(())
    }

    fn finish(&mut self, ticket: &Ticket, stage: Stage, reason: &str) -> Result<()> {
        let mut decision = Decision::silent(ticket.burst.latest(), self.clock.now(), stage, reason);
        decision.ticket_id = Some(ticket.id);
        self.store.record(&decision)?;
        Ok(())
    }

    fn advance(&mut self, step: Step) -> Result<()> {
        let Job { mut ticket, .. } = self.job.take().unwrap();
        let (cfg, chat, agent, clock) = (self.config, self.chat, self.agent, self.clock);
        let future: BoxFuture<'a, Step> = match step {
            Step::Prepared(Err(_)) => {
                return self.finish(&ticket, Stage::Agent, "attachment_error");
            }
            Step::Prepared(Ok((dir, files))) => {
                // The agent gets local files, never signed CDN credentials.
                let t = Arc::make_mut(&mut ticket);
                t.missing_attachments = files.missing;
                for m in t.burst.messages.iter_mut().chain(&mut t.recent) {
                    for attachment in &mut m.attachments {
                        attachment.url.clear();
                        attachment.file = files.saved.get(&attachment.id).cloned();
                    }
                }

                if !self
                    .store
                    .try_agent_run(clock.now(), cfg.limits.agent_runs_per_day)?
                {
                    return self.finish(&ticket, Stage::Queue, "agent_limit");
                }
                let input = ticket.clone();
                Box::pin(async move { Step::Assessed(agent.run(&input, dir.path()).await) })
            }
            Step::Assessed(Err(error)) => {
                let reason = match error {
                    PortError::Timeout => "agent_timeout",
                    PortError::Denied => "agent_denied",
                    PortError::Unavailable => "agent_unavailable",
                    PortError::Invalid => "agent_invalid",
                    PortError::UnsafeLink => "agent_unsafe_link",
                    PortError::TooLarge => "agent_too_large",
                };
                return self.finish(&ticket, Stage::Agent, reason);
            }
            Step::Assessed(Ok(verdict)) => {
                if verdict.reason.trim().is_empty()
                    || (verdict.action == Action::Answer
                        && cfg.agent.require_source()
                        && verdict.sources.is_empty())
                {
                    return self.finish(&ticket, Stage::Agent, "invalid_verdict");
                }
                if verdict.action == Action::Silent {
                    let mut decision = Decision::silent(
                        ticket.burst.latest(),
                        clock.now(),
                        Stage::Agent,
                        "agent_silent",
                    );
                    decision.ticket_id = Some(ticket.id);
                    decision.verdict = Some(verdict);
                    self.store.record(&decision)?;
                    return Ok(());
                }
                let last = self.store.last_post_at(&ticket.burst.latest().channel_id)?;
                let bot = self.bot.clone().unwrap();
                let input = ticket.clone();
                Box::pin(async move {
                    let result =
                        delivery::check(cfg, chat, clock, &bot, &input, &verdict, last).await;
                    Step::Checked(verdict, result)
                })
            }
            Step::Checked(verdict, Err(Block::Replied)) if ticket.held_reply.is_none() => {
                let burst = Arc::new(ticket.burst.clone());
                Box::pin(async move {
                    let recent = context(cfg, chat, clock, burst).await;
                    Step::Reread(
                        recent.map(|r| r.0).map_err(|_| PortError::Unavailable),
                        verdict,
                    )
                })
            }
            Step::Checked(_, Err(block)) => {
                return match block {
                    Block::Silent(reason) => self.finish(&ticket, Stage::Delivery, reason),
                    Block::Replied => self.finish(&ticket, Stage::Delivery, "replied"),
                    Block::Deleted(id) => {
                        self.finish(&ticket, Stage::Delivery, "deleted")?;
                        self.store.delete_message(&id, clock.now())
                    }
                    Block::Edited(m) => self.store.save_message(&m, clock.now()),
                };
            }
            // Members often answer first, and not always correctly.
            Step::Reread(Ok(recent), verdict) => {
                let held = verdict.reply.unwrap_or_default();
                return self.store.look_again(ticket.id, &held, &recent);
            }
            Step::Reread(Err(_), _) => {
                return self.finish(&ticket, Stage::Delivery, "replied");
            }
            Step::Checked(verdict, Ok(())) => {
                if cfg.mode == Mode::DryRun {
                    let mut decision = Decision::silent(
                        ticket.burst.latest(),
                        clock.now(),
                        Stage::Delivery,
                        "dry_run",
                    );
                    decision.ticket_id = Some(ticket.id);
                    decision.outcome = Outcome::DryRun;
                    decision.verdict = Some(verdict);
                    self.store.record(&decision)?;
                    return Ok(());
                }
                if !self
                    .store
                    .begin_post(ticket.id, &delivery::nonce(ticket.id), clock.now())?
                {
                    return self.finish(&ticket, Stage::Delivery, "already_answered");
                }
                let input = ticket.clone();
                Box::pin(async move {
                    Step::Posted(delivery::post(chat, &input, &verdict).await, verdict)
                })
            }
            Step::Posted(Ok(id), verdict) if !id.is_empty() => {
                // A delete or edit can arrive while Discord confirms the post.
                // Never put erased private text back into the log.
                let mut question =
                    (verdict.action == Action::Ask || cfg.improve.is_some()).then_some(verdict);
                if question.is_some() {
                    for old in ticket.burst.messages.iter().chain(&ticket.recent) {
                        if self
                            .store
                            .message(&old.id)?
                            .is_none_or(|m| gate::changed(old, &m))
                        {
                            question = None;
                            break;
                        }
                    }
                }
                return self
                    .store
                    .confirm_post(ticket.id, &id, clock.now(), question);
            }
            Step::Posted(_, _) => return self.finish(&ticket, Stage::Delivery, "send_error"),
        };
        self.job = Some(Job { ticket, future });
        Ok(())
    }
}

async fn context(
    config: &Config,
    chat: &dyn Chat,
    clock: &dyn Clock,
    burst: Arc<Burst>,
) -> ScreeningResult {
    let mut recent = chat
        .recent(&burst.latest().channel_id, config.limits.context_messages)
        .await
        .map_err(|_| "context_error")?;
    // Do not re-import pruned messages from a quiet channel.
    let cutoff =
        clock.now().as_millisecond() - i64::from(config.limits.retention_days) * 86_400_000;
    recent.retain(|m| {
        m.timestamp.as_millisecond() >= cutoff && !burst.messages.iter().any(|q| q.id == m.id)
    });
    Ok((recent, None))
}

async fn score(filter: &dyn Filter, burst: Arc<Burst>, recent: Vec<Message>) -> ScreeningResult {
    let probability = filter
        .score(&burst, &recent)
        .await
        .map_err(|error| match error {
            PortError::Timeout => "filter_timeout",
            PortError::Denied => "filter_denied",
            PortError::Unavailable => "filter_unavailable",
            PortError::Invalid | PortError::UnsafeLink => "filter_invalid",
            PortError::TooLarge => "filter_too_large",
        })?;
    if !(0.0..=1.0).contains(&probability) {
        return Err("filter_invalid");
    }
    Ok((recent, Some(probability)))
}

/// Larger images come from Discord's proxy, scaled down.
pub(crate) const MAX_BYTES: usize = 4 * 1024 * 1024;

fn extension(a: &Attachment) -> Option<&'static str> {
    let mime = a
        .content_type
        .as_deref()
        .unwrap_or("")
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase();
    let name = a.name.to_ascii_lowercase();
    match mime.as_str() {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "text/plain" => Some("txt"),
        "" | "application/octet-stream" => match name.rsplit_once('.')?.1 {
            "log" | "txt" => Some("txt"),
            "jpg" | "jpeg" => Some("jpg"),
            "png" => Some("png"),
            "gif" => Some("gif"),
            "webp" => Some("webp"),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Default)]
struct Files {
    /// Attachment IDs and the paths the agent uses.
    saved: HashMap<String, String>,
    missing: Vec<MissingAttachment>,
}

/// The question's own files come first. Then add what the asker, or anybody
/// in the same thread, posted earlier, and what the question replies to.
/// Nobody should have to upload twice.
fn candidates(ticket: &Ticket) -> Vec<(bool, &Attachment)> {
    let latest = ticket.burst.latest();
    let mut files = vec![];
    for m in &ticket.burst.messages {
        files.extend(m.attachments.iter().map(|a| (true, a)));
    }
    for m in ticket.recent.iter().rev() {
        let person = !m.bot && !m.webhook;
        let replied_to = || {
            let mut asked = ticket.burst.messages.iter();
            asked.any(|q| q.reply_to.as_ref() == Some(&m.id))
        };
        if person && (m.parent_id.is_some() || m.author_id == latest.author_id || replied_to()) {
            files.extend(m.attachments.iter().map(|a| (false, a)));
        }
    }
    files
}

async fn attachments(
    chat: &dyn Chat,
    ticket: &Ticket,
    limits: &Limits,
) -> PortResult<(TempDir, Files)> {
    let (limit, max) = (limits.attachments_per_ticket, limits.attachment_mb << 20);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir().map_err(|_| PortError::Unavailable)?;
    let mut files = Files::default();
    let mut attempts = 0;
    for (asked, file) in candidates(ticket) {
        if !asked && attempts >= limit {
            break;
        }
        let reason = match extension(file) {
            None => AttachmentFailure::Unsupported,
            Some(_) if attempts >= limit => AttachmentFailure::Limit,
            Some(ext) => {
                let index = attempts;
                attempts += 1;
                match download(chat, file, ext, max).await {
                    Ok((ext, bytes)) => {
                        let name = format!("{index}.{ext}");
                        tokio::fs::write(dir.path().join(&name), bytes)
                            .await
                            .map_err(|_| PortError::Unavailable)?;
                        let path = format!("attachments/{name}");
                        files.saved.insert(file.id.clone(), path);
                        continue;
                    }
                    Err(reason) => reason,
                }
            }
        };
        if asked {
            files.missing.push(MissingAttachment {
                id: file.id.clone(),
                name: file.name.clone(),
                reason,
            });
        }
    }
    Ok((dir, files))
}

async fn download(
    chat: &dyn Chat,
    file: &Attachment,
    ext: &'static str,
    max: usize,
) -> Result<(&'static str, Vec<u8>), AttachmentFailure> {
    if file.size > max as u64 {
        return Err(AttachmentFailure::TooLarge);
    }
    let mut bytes = chat
        .download(file, max)
        .await
        .map_err(|error| match error {
            PortError::TooLarge => AttachmentFailure::TooLarge,
            _ => AttachmentFailure::DownloadFailed,
        })?;
    if bytes.len() > max {
        return Err(AttachmentFailure::TooLarge);
    }
    if ext == "txt" {
        // One odd byte in a path must not cost us the whole log.
        if std::str::from_utf8(&bytes).is_err() {
            bytes = String::from_utf8_lossy(&bytes).into_owned().into_bytes();
        }
        return if bytes.contains(&0) {
            Err(AttachmentFailure::InvalidContent)
        } else {
            Ok((ext, bytes))
        };
    }
    // Discord may convert an image, so its bytes decide the type.
    image_type(&bytes)
        .map(|ext| (ext, bytes))
        .ok_or(AttachmentFailure::InvalidContent)
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}
