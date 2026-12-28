//! Discord ids stay strings on every wire. Times are UTC instants.
//! Types containing untrusted text deliberately omit Debug to keep it out of logs.
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub url: String,
    pub size: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    /// Where this run's agent finds the downloaded copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub guild_id: String,
    pub channel_id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    pub author_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub bot: bool,
    #[serde(default)]
    pub webhook: bool,
    #[serde(default)]
    pub system: bool,
    pub timestamp: Timestamp,
    #[serde(default)]
    pub edited_at: Option<Timestamp>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub reply_to_author: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Ready {
        bot_id: String,
    },
    Created {
        message: Message,
    },
    Edited {
        message: Message,
    },
    Deleted {
        channel_id: String,
        message_id: String,
    },
    /// A deleted channel or thread also invalidates messages in its children.
    ChannelDeleted {
        channel_id: String,
    },
}

/// Nonempty, oldest first, one author in one channel.
#[derive(Clone, Serialize, Deserialize)]
pub struct Burst {
    pub messages: Vec<Message>,
}

impl Burst {
    pub fn latest(&self) -> &Message {
        self.messages
            .last()
            .expect("a burst must contain a message")
    }

    /// A mention can occur anywhere in the burst, including a follow-up.
    pub fn mentions(&self, user: &str) -> bool {
        self.messages
            .iter()
            .any(|m| m.mentions.iter().any(|id| id == user))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Ticket {
    pub id: i64,
    pub burst: Burst,
    pub recent: Vec<Message>,
    pub created_at: Timestamp,
    #[serde(default)]
    pub missing_attachments: Vec<MissingAttachment>,
    /// Our answer to this question, held back because a member replied first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_reply: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MissingAttachment {
    pub id: String,
    pub name: String,
    pub reason: AttachmentFailure,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentFailure {
    TooLarge,
    DownloadFailed,
    InvalidContent,
    Limit,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Answer,
    Ask,
    Silent,
}

/// Raw model output. Consumers still have to validate it before delivery.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub action: Action,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Gate,
    Burst,
    Filter,
    Queue,
    Agent,
    Delivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Silent,
    DryRun,
    Sent,
}

/// Use a fixed, public reason code here. Model output belongs only in
/// `verdict`, which is private even for a dry run.
#[derive(Clone, Serialize, Deserialize)]
pub struct Decision {
    pub at: Timestamp,
    pub channel_id: String,
    pub message_id: String,
    pub ticket_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter_score: Option<f64>,
    pub stage: Stage,
    pub outcome: Outcome,
    pub reason: String,
    #[serde(skip_serializing, default)]
    pub verdict: Option<Verdict>,
}

impl Decision {
    pub fn silent(message: &Message, at: Timestamp, stage: Stage, reason: &str) -> Self {
        Self {
            at,
            channel_id: message.channel_id.clone(),
            message_id: message.id.clone(),
            ticket_id: None,
            filter_score: None,
            stage,
            outcome: Outcome::Silent,
            reason: reason.into(),
            verdict: None,
        }
    }
}
