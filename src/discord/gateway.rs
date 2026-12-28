use std::collections::VecDeque;
use std::sync::Arc;

use futures_util::{Stream, StreamExt};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::mpsc;
use twilight_gateway::{
    Message,
    error::{ReceiveMessageError, ReceiveMessageErrorType},
};
use twilight_model::{
    channel::Channel,
    gateway::CloseCode,
    id::{Id, marker::MessageMarker},
};

use super::rest::{ChannelId, Rest, Snapshot, User};
use crate::domain::Event;
use crate::ports::{PortError, PortResult};

pub(super) type Frame = Result<Message, ReceiveMessageError>;

// A shard must keep polling for heartbeats while HTTP fills in partial events.
// Bound both queues. Cancelling next_event cannot lose an edit or bulk delete.
pub(super) fn listen(
    rest: Arc<Rest>,
    mut shard: impl Stream<Item = Frame> + Send + Unpin + 'static,
) -> mpsc::Receiver<PortResult<Event>> {
    let (frames, mut pending) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                _ = frames.closed() => return,
                frame = shard.next() => frame,
            };
            // Twilight owns heartbeats, reconnect backoff and session resume.
            let result = match frame {
                Some(Ok(Message::Text(text))) => Ok(text),
                Some(Ok(Message::Close(frame))) => {
                    let code = frame.and_then(|f| CloseCode::try_from(f.code).ok());
                    match code {
                        Some(code) if !code.can_reconnect() => Err(fatal(code)),
                        _ => continue,
                    }
                }
                Some(Err(e)) if matches!(e.kind(), ReceiveMessageErrorType::Reconnect) => continue,
                Some(Err(_)) => Err(PortError::Invalid),
                None => return,
            };
            if frames.send(result).await.is_err() {
                return;
            }
        }
    });
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(async move {
        let mut gateway = Gateway {
            rest,
            ready: false,
            starters: VecDeque::new(),
        };
        loop {
            let frame = tokio::select! {
                _ = tx.closed() => return,
                frame = pending.recv() => frame,
            };
            let result = match frame {
                Some(Ok(text)) => gateway.dispatch(&text).await,
                Some(Err(error)) => Err(error),
                None => Err(PortError::Unavailable),
            };
            match result {
                Ok(events) => {
                    for event in events {
                        if tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    }
                }
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                    return;
                }
            }
        }
    });
    rx
}

fn fatal(code: CloseCode) -> PortError {
    match code {
        CloseCode::AuthenticationFailed => {
            tracing::error!("Discord rejected authentication. Check the bot token.")
        }
        CloseCode::DisallowedIntents | CloseCode::InvalidIntents => tracing::error!(
            "Discord rejected gateway intents. Enable Message Content Intent in the Developer Portal."
        ),
        _ => tracing::error!(
            code = code as u16,
            "Discord rejected the gateway configuration. Check shard count and API version."
        ),
    }
    PortError::Denied
}

fn decode<T: DeserializeOwned>(value: Value) -> PortResult<T> {
    serde_json::from_value(value).map_err(|_| PortError::Invalid)
}

struct Gateway {
    rest: Arc<Rest>,
    ready: bool,
    starters: VecDeque<ChannelId>,
}

impl Gateway {
    fn first_post(&mut self, thread: ChannelId) -> bool {
        if self.starters.contains(&thread) {
            return false;
        }
        if self.starters.len() == 256 {
            self.starters.pop_front();
        }
        self.starters.push_back(thread);
        true
    }

    // Twilight's MessageUpdate expects a complete Message, but Discord may
    // dispatch only IDs and changed fields. Read the envelope before the body.
    async fn dispatch(&mut self, text: &str) -> PortResult<Vec<Event>> {
        #[derive(Deserialize)]
        struct Envelope {
            t: Option<String>,
            #[serde(default)]
            d: Value,
        }
        let Envelope { t, d: mut data } =
            serde_json::from_str(text).map_err(|_| PortError::Invalid)?;
        let Some(kind) = t.as_deref() else {
            return Ok(vec![]);
        };
        if !data.is_object() {
            return Err(PortError::Invalid);
        }
        if kind == "READY" {
            // A successful resume ends in RESUMED. A second READY starts a
            // fresh session, so intervening edits and deletes may be lost.
            if self.ready {
                tracing::error!(
                    "Discord could not resume the session. Restart to discard interrupted work."
                );
                return Err(PortError::Unavailable);
            }
            self.ready = true;
            let user: User = decode(data["user"].take())?;
            if self.rest.bot.get().is_some_and(|id| *id != user.id) {
                return Err(PortError::Denied);
            }
            let _ = self.rest.bot.set(user.id);
            tracing::info!("Connected to Discord.");
            return Ok(vec![Event::Ready {
                bot_id: user.id.to_string(),
            }]);
        }
        let guild_key = if kind == "GUILD_CREATE" {
            "id"
        } else {
            "guild_id"
        };
        if let Some(guild) = data.get(guild_key).and_then(Value::as_str) {
            if guild != self.rest.guild.to_string() {
                return Ok(vec![]);
            }
        } else if kind == "MESSAGE_UPDATE" {
            // Some partial updates only have channel and message IDs.
            let channel = decode(data["channel_id"].clone())?;
            if !self.rest.in_guild(channel).await? {
                return Ok(vec![]);
            }
        } else {
            return Ok(vec![]);
        }

        let event = match kind {
            "GUILD_CREATE" | "THREAD_LIST_SYNC" => {
                for key in ["channels", "threads"] {
                    if let Some(items) = data.get_mut(key) {
                        for channel in decode::<Vec<Channel>>(items.take())? {
                            self.rest.remember(&channel)?;
                        }
                    }
                }
                return Ok(vec![]);
            }
            "THREAD_CREATE" | "THREAD_UPDATE" | "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
                let channel: Channel = decode(data)?;
                self.rest.remember(&channel)?;
                // A new forum post and its thread share an ID. THREAD_CREATE
                // and MESSAGE_CREATE can arrive in either order.
                if kind != "THREAD_CREATE"
                    || channel.newly_created != Some(true)
                    || channel.last_message_id != Some(channel.id.cast())
                    || !self.first_post(channel.id)
                {
                    return Ok(vec![]);
                }
                let Some(message) = self.rest.message(channel.id, channel.id.cast()).await? else {
                    return Ok(vec![]);
                };
                Event::Created { message }
            }
            "THREAD_DELETE" | "CHANNEL_DELETE" => {
                let id: ChannelId = decode(data["id"].take())?;
                self.rest.forget(id);
                Event::ChannelDeleted {
                    channel_id: id.to_string(),
                }
            }
            "MESSAGE_CREATE" => {
                let m: Snapshot = decode(data)?;
                if m.id == m.channel_id.cast() && !self.first_post(m.channel_id) {
                    return Ok(vec![]);
                }
                Event::Created {
                    message: self.rest.snapshot(m.channel_id, m).await?,
                }
            }
            "MESSAGE_UPDATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK" => {
                let channel: ChannelId = decode(data["channel_id"].take())?;
                let deleted = |id: Id<MessageMarker>| Event::Deleted {
                    channel_id: channel.to_string(),
                    message_id: id.to_string(),
                };
                if kind == "MESSAGE_DELETE_BULK" {
                    let ids: Vec<_> = decode(data["ids"].take())?;
                    return Ok(ids.into_iter().map(deleted).collect());
                }
                let id = decode(data["id"].take())?;
                if kind == "MESSAGE_DELETE" {
                    deleted(id)
                } else {
                    match self.rest.message(channel, id).await? {
                        Some(message) => Event::Edited { message },
                        None => deleted(id),
                    }
                }
            }
            _ => return Ok(vec![]),
        };
        Ok(vec![event])
    }
}
