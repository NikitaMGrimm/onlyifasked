//! Deterministic, network-free ports for integration tests.
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use crate::domain::{Attachment, Burst, Event, Message, Ticket, Verdict};
use crate::ports::{Agent, Chat, Clock, Filter, PortError, PortResult};

pub struct FakeClock(Mutex<Timestamp>);

impl FakeClock {
    pub fn new(now: Timestamp) -> Self {
        Self(Mutex::new(now))
    }

    pub fn set(&self, now: Timestamp) {
        *self.0.lock().unwrap() = now;
    }

    pub fn advance(&self, seconds: i64) {
        *self.0.lock().unwrap() += SignedDuration::from_secs(seconds);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

#[derive(Default)]
pub struct FakeFilter(pub Mutex<VecDeque<PortResult<f64>>>);

#[async_trait]
impl Filter for FakeFilter {
    async fn score(&self, _: &Burst, _: &[Message]) -> PortResult<f64> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(PortError::Unavailable))
    }
}

#[derive(Default)]
pub struct FakeAgent(pub Mutex<VecDeque<PortResult<Verdict>>>);

#[async_trait]
impl Agent for FakeAgent {
    async fn run(&self, _: &Ticket, _: &Path) -> PortResult<Verdict> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(PortError::Unavailable))
    }
}

#[derive(Clone)]
pub struct SentReply {
    pub id: String,
    pub channel_id: String,
    pub message_id: String,
    pub content: String,
    pub nonce: String,
}

#[derive(Default)]
pub struct FakeChat {
    pub events: Mutex<VecDeque<PortResult<Event>>>,
    /// Oldest first. Consuming an event updates this history.
    pub messages: Mutex<Vec<Message>>,
    pub sent: Mutex<Vec<SentReply>>,
    /// Keyed by attachment id.
    pub downloads: Mutex<HashMap<String, Vec<u8>>>,
    pub read_error: Mutex<Option<PortError>>,
    pub send_error: Mutex<Option<PortError>>,
}

impl FakeChat {
    fn check_read(&self) -> PortResult<()> {
        self.read_error.lock().unwrap().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl Chat for FakeChat {
    async fn next_event(&self) -> PortResult<Option<Event>> {
        let event = self.events.lock().unwrap().pop_front().transpose()?;
        let mut history = self.messages.lock().unwrap();
        match &event {
            Some(Event::Created { message } | Event::Edited { message }) => {
                if let Some(old) = history.iter_mut().find(|m| m.id == message.id) {
                    old.clone_from(message);
                } else {
                    history.push(message.clone());
                    history.sort_by_key(|m| m.timestamp);
                }
            }
            Some(Event::Deleted { message_id, .. }) => history.retain(|m| m.id != *message_id),
            Some(Event::ChannelDeleted { channel_id }) => history.retain(|m| {
                m.channel_id != *channel_id && m.parent_id.as_ref() != Some(channel_id)
            }),
            _ => (),
        }
        Ok(event)
    }

    async fn recent(&self, channel_id: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.check_read()?;
        let mut recent: Vec<_> = self
            .messages
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|m| m.channel_id == channel_id)
            .take(limit)
            .cloned()
            .collect();
        recent.reverse();
        Ok(recent)
    }

    async fn after(&self, channel: &str, cursor: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.check_read()?;
        let history = self.messages.lock().unwrap();
        let start = history
            .iter()
            .position(|m| m.channel_id == channel && m.id == cursor)
            .ok_or(PortError::Invalid)?;
        Ok(history[start + 1..]
            .iter()
            .filter(|m| m.channel_id == channel)
            .take(limit)
            .cloned()
            .collect())
    }

    async fn message(&self, channel_id: &str, message_id: &str) -> PortResult<Option<Message>> {
        self.check_read()?;
        Ok(self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.channel_id == channel_id && m.id == message_id)
            .cloned())
    }

    async fn reply(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
        nonce: &str,
    ) -> PortResult<String> {
        if let Some(error) = *self.send_error.lock().unwrap() {
            return Err(error);
        }
        let mut sent = self.sent.lock().unwrap();
        if let Some(existing) = sent.iter().find(|post| post.nonce == nonce) {
            return Ok(existing.id.clone());
        }
        let id = (sent.len() + 1).to_string();
        sent.push(SentReply {
            id: id.clone(),
            channel_id: channel_id.into(),
            message_id: message_id.into(),
            content: content.into(),
            nonce: nonce.into(),
        });
        Ok(id)
    }

    async fn find_reply(
        &self,
        channel_id: &str,
        message_id: &str,
        nonce: &str,
    ) -> PortResult<Option<String>> {
        self.check_read()?;
        Ok(self
            .sent
            .lock()
            .unwrap()
            .iter()
            .find(|p| {
                p.channel_id == channel_id && (p.message_id == message_id || p.nonce == nonce)
            })
            .map(|p| p.id.clone()))
    }

    async fn download(&self, attachment: &Attachment, max_bytes: usize) -> PortResult<Vec<u8>> {
        self.check_read()?;
        let files = self.downloads.lock().unwrap();
        let data = files.get(&attachment.id).ok_or(PortError::Unavailable)?;
        if data.len() > max_bytes || attachment.size > max_bytes as u64 {
            return Err(PortError::TooLarge);
        }
        Ok(data.clone())
    }
}
