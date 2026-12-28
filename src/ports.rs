//! Boundaries for external I/O. Map upstream failures to a safe category here.
//! Never forward request bodies, URLs, model errors or gateway payloads.
use std::path::Path;

use async_trait::async_trait;
use jiff::Timestamp;
use thiserror::Error;

use crate::domain::{Attachment, Burst, Event, Message, Ticket, Verdict};

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum PortError {
    #[error("request timed out")]
    Timeout,
    #[error("permission denied")]
    Denied,
    #[error("service unavailable")]
    Unavailable,
    #[error("invalid response")]
    Invalid,
    #[error("unsafe or unverified link")]
    UnsafeLink,
    #[error("size limit exceeded")]
    TooLarge,
}

pub type PortResult<T> = Result<T, PortError>;

#[async_trait]
pub trait Chat: Send + Sync {
    /// Single consumer. Return None at end of stream, Err on a broken stream.
    /// Edits are complete snapshots. A lost event must not look like success.
    async fn next_event(&self) -> PortResult<Option<Event>>;

    /// The latest messages, oldest first. Never return an empty list on error.
    async fn recent(&self, channel_id: &str, limit: usize) -> PortResult<Vec<Message>>;

    /// Up to limit messages strictly after the cursor, oldest first.
    /// A short page means the end of history. Errors must not truncate it.
    async fn after(
        &self,
        channel_id: &str,
        message_id: &str,
        limit: usize,
    ) -> PortResult<Vec<Message>>;

    /// None means confirmed missing. An uncertain lookup is an error.
    async fn message(&self, channel_id: &str, message_id: &str) -> PortResult<Option<Message>>;

    /// Reply to this exact message with mentions disabled and nonce enforced.
    /// Return the post id. An error may mean the post was already delivered.
    async fn reply(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
        nonce: &str,
    ) -> PortResult<String>;

    /// Find our own reply by nonce or reference. Neither None nor an error
    /// authorizes resending a post whose delivery is uncertain.
    async fn find_reply(
        &self,
        channel_id: &str,
        message_id: &str,
        nonce: &str,
    ) -> PortResult<Option<String>>;

    /// Only download from trusted attachment hosts. Enforce the limit on
    /// actual bytes as well as advertised size. Never return a partial file.
    async fn download(&self, attachment: &Attachment, max_bytes: usize) -> PortResult<Vec<u8>>;
}

#[async_trait]
pub trait Filter: Send + Sync {
    /// A finite probability in [0, 1]. Malformed answers are errors. An
    /// error means silence even if the configured threshold is zero.
    async fn score(&self, burst: &Burst, recent: &[Message]) -> PortResult<f64>;
}

#[async_trait]
pub trait Agent: Send + Sync {
    /// The caller owns the private attachment directory for this call.
    /// Validate the verdict and source evidence before returning. Any
    /// timeout, malformed output or missing evidence must fail closed.
    async fn run(&self, ticket: &Ticket, attachments: &Path) -> PortResult<Verdict>;
}

pub trait Clock: Send + Sync {
    /// Wall time for message ages, rate limits and persistent records.
    fn now(&self) -> Timestamp;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Returns an untrusted proposal. The host owns validation and all writes.
#[async_trait]
pub trait Reviewer: Send + Sync {
    async fn review(&self, input: serde_json::Value) -> PortResult<serde_json::Value>;
}
