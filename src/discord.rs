//! Discord is the only boundary that handles the bot token and raw gateway data.
mod gateway;
mod preflight;
mod rest;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::{StatusCode, Url};
use tokio::sync::{Mutex, mpsc};
use twilight_gateway::{Intents, Shard, ShardId};
use twilight_http::Client;

use crate::config::{Config, Secret};
use crate::domain::{Attachment, Event, Message};
use crate::ports::{Chat, PortError, PortResult};
pub use preflight::{ChannelCheck, Preflight, preflight};
use rest::{Rest, id};

const TIMEOUT: Duration = Duration::from_secs(15);

fn client(token: &Secret) -> Client {
    Client::builder()
        .token(token.expose().to_owned())
        .timeout(TIMEOUT)
        .build()
}

pub struct Discord {
    rest: Arc<Rest>,
    events: Mutex<mpsc::Receiver<PortResult<Event>>>,
    cdn: reqwest::Client,
}

impl Discord {
    /// REST only. A manual review must not open another gateway session.
    pub fn history(config: &Config, token: &Secret) -> PortResult<Self> {
        let rest = Rest::new(client(token), id(&config.discord.guild)?);
        Ok(Self {
            rest: Arc::new(rest),
            events: Mutex::new(mpsc::channel(1).1),
            cdn: reqwest::Client::new(),
        })
    }

    /// Start a single shard on the current Tokio runtime.
    pub fn new(config: &Config, token: &Secret) -> PortResult<Self> {
        let rest = Rest::new(client(token), id(&config.discord.guild)?);
        let intents = Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT;
        let shard = Shard::new(ShardId::ONE, token.expose().to_owned(), intents);
        Self::start(rest, shard)
    }

    fn start(
        rest: Rest,
        shard: impl futures_util::Stream<Item = gateway::Frame> + Send + Unpin + 'static,
    ) -> PortResult<Self> {
        let cdn = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| PortError::Unavailable)?;
        let rest = Arc::new(rest);
        let events = Mutex::new(gateway::listen(rest.clone(), shard));
        Ok(Self { rest, events, cdn })
    }
}

#[async_trait]
impl Chat for Discord {
    async fn next_event(&self) -> PortResult<Option<Event>> {
        self.events.lock().await.recv().await.transpose()
    }

    async fn recent(&self, channel_id: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.rest.recent(id(channel_id)?, limit).await
    }

    async fn after(&self, channel: &str, cursor: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.rest.after(id(channel)?, id(cursor)?, limit).await
    }

    async fn message(&self, channel_id: &str, message_id: &str) -> PortResult<Option<Message>> {
        self.rest.message(id(channel_id)?, id(message_id)?).await
    }

    async fn reply(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
        nonce: &str,
    ) -> PortResult<String> {
        self.rest
            .reply(id(channel_id)?, id(message_id)?, content, nonce)
            .await
    }

    async fn find_reply(
        &self,
        channel_id: &str,
        message_id: &str,
        nonce: &str,
    ) -> PortResult<Option<String>> {
        self.rest
            .find_reply(id(channel_id)?, id(message_id)?, nonce)
            .await
    }

    async fn download(&self, attachment: &Attachment, max_bytes: usize) -> PortResult<Vec<u8>> {
        if attachment.size > max_bytes as u64 {
            return Err(PortError::TooLarge);
        }
        let url = Url::parse(&attachment.url).map_err(|_| PortError::Denied)?;
        if url.scheme() != "https"
            || !matches!(
                url.host_str(),
                Some("cdn.discordapp.com" | "media.discordapp.net")
            )
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(PortError::Denied);
        }
        let response = self.cdn.get(url).send().await.map_err(download_error)?;
        read_attachment(response, attachment, max_bytes).await
    }
}

fn download_error(error: reqwest::Error) -> PortError {
    if error.is_timeout() {
        PortError::Timeout
    } else {
        PortError::Unavailable
    }
}

async fn read_attachment(
    response: reqwest::Response,
    attachment: &Attachment,
    max_bytes: usize,
) -> PortResult<Vec<u8>> {
    if response.status() != StatusCode::OK {
        return Err(PortError::Denied);
    }
    if response
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return Err(PortError::TooLarge);
    }
    let mut stream = response.bytes_stream();
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(download_error)?;
        if chunk.len() > max_bytes - data.len() {
            return Err(PortError::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    // Discord lists many PNGs as WebP, with the size of a copy it doesn't send.
    let size = match attachment.content_type.as_deref() {
        Some("image/webp") => 0,
        _ => attachment.size,
    };
    if data.is_empty() || (size != 0 && data.len() as u64 != size) {
        return Err(PortError::Invalid);
    }
    Ok(data)
}
