//! Recheck the live channel after pacing. A committed post intent is a
//! one-way boundary: even a failed request may have reached Discord.
use std::time::Duration;

use anyhow::Result;
use jiff::Timestamp;
use tokio::time::sleep;

use crate::config::Config;
use crate::domain::{Decision, Message, Outcome, Stage, Ticket, Verdict};
use crate::gate;
use crate::ports::{Chat, Clock, PortError, PortResult};
use crate::store::Store;

pub async fn reconcile(store: &mut Store, chat: &dyn Chat, clock: &dyn Clock) -> Result<()> {
    for post in store.pending_posts()? {
        match chat
            .find_reply(&post.channel_id, &post.message_id, &post.nonce)
            .await
        {
            Ok(Some(id)) if !id.is_empty() => store.mark_sent(post.ticket_id, &id, clock.now())?,
            _ => {
                store.record(&Decision {
                    at: clock.now(),
                    channel_id: post.channel_id,
                    message_id: post.message_id,
                    ticket_id: Some(post.ticket_id),
                    filter_score: None,
                    stage: Stage::Delivery,
                    outcome: Outcome::Silent,
                    reason: "unconfirmed".into(),
                    verdict: None,
                })?;
            }
        }
    }
    Ok(())
}

pub(crate) fn nonce(id: i64) -> String {
    format!("oia-{id}")
}

pub(crate) fn expired(config: &Config, message: &Message, now: Timestamp) -> bool {
    now.as_millisecond() - message.timestamp.as_millisecond()
        >= 60_000 * i64::from(config.timing.max_age_minutes)
}

pub(crate) enum Block {
    Silent(&'static str),
    Replied,
    Deleted(String),
    Edited(Box<Message>),
}

impl From<PortError> for Block {
    fn from(_: PortError) -> Self {
        Self::Silent("read_error")
    }
}

pub(crate) async fn check(
    config: &Config,
    chat: &dyn Chat,
    clock: &dyn Clock,
    bot: &str,
    ticket: &Ticket,
    verdict: &Verdict,
    last_post: Option<Timestamp>,
) -> Result<(), Block> {
    let reply = verdict.reply.as_deref().unwrap_or_default();
    if reply.trim().is_empty() {
        return Err(Block::Silent("empty_reply"));
    }
    if reply.chars().count() > config.reply_chars(ticket.burst.latest()) {
        return Err(Block::Silent("reply_too_long"));
    }
    if let Some(last) = last_post {
        let delay = last.as_millisecond() + 1000 * i64::from(config.timing.channel_gap_seconds)
            - clock.now().as_millisecond();
        if delay > 0 {
            sleep(Duration::from_millis(delay as u64)).await;
        }
    }
    let questions = &ticket.burst.messages;
    let latest = ticket.burst.latest();
    let channel = &latest.channel_id;
    if chat
        .find_reply(channel, &latest.id, &nonce(ticket.id))
        .await?
        .is_some()
    {
        return Err(Block::Silent("already_answered"));
    }
    for old in questions {
        match chat.message(channel, &old.id).await? {
            None => return Err(Block::Deleted(old.id.clone())),
            Some(m) if gate::changed(old, &m) => return Err(Block::Edited(Box::new(m))),
            Some(m) if gate::staff(&config.discord, &m) && !ticket.burst.mentions(bot) => {
                return Err(Block::Silent("staff"));
            }
            _ => (),
        }
    }
    let mut cursor = questions[0].id.clone();
    let mut remaining = 500;
    let mut seen = 1;
    loop {
        // At the bound, probe for one more message to distinguish exactly
        // 500 from a truncated history.
        let limit = remaining.clamp(1, 100);
        let page = chat.after(channel, &cursor, limit).await?;
        if page.len() > remaining {
            return Err(Block::Silent("history_gap"));
        }
        remaining -= page.len();
        for m in &page {
            if let Some(old) = questions.iter().find(|q| q.id == m.id) {
                if gate::changed(old, m) {
                    return Err(Block::Edited(Box::new(m.clone())));
                }
                seen += 1;
                continue;
            }
            if gate::staff(&config.discord, m) && gate::helps(config, m, &latest.author_id) {
                return Err(Block::Silent("staff"));
            }
            if m.author_id == latest.author_id && gate::addressed_elsewhere(m, bot) {
                return Err(Block::Silent("addressed_elsewhere"));
            }
            if m.author_id != latest.author_id
                && questions.iter().any(|q| m.reply_to.as_ref() == Some(&q.id))
            {
                if m.author_id == bot {
                    return Err(Block::Silent("already_answered"));
                }
                // The agent has already judged the replies it saw.
                if ticket.recent.iter().all(|r| r.id != m.id) {
                    return Err(Block::Replied);
                }
            }
        }
        if page.len() < limit {
            break;
        }
        cursor.clone_from(&page.last().unwrap().id);
    }
    if seen != questions.len() {
        return Err(Block::Silent("history_gap"));
    }
    if expired(config, latest, clock.now()) {
        return Err(Block::Silent("expired"));
    }
    Ok(())
}

pub(crate) async fn post(
    chat: &dyn Chat,
    ticket: &Ticket,
    verdict: &Verdict,
) -> PortResult<String> {
    let latest = ticket.burst.latest();
    let content = verdict.reply.as_deref().ok_or(PortError::Invalid)?;
    chat.reply(&latest.channel_id, &latest.id, content, &nonce(ticket.id))
        .await
}
