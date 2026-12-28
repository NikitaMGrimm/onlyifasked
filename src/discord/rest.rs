use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use futures_util::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use twilight_http::{
    Client, api_error::ApiError, error::ErrorType, request::Request, routing::Route,
};
use twilight_model::channel::{
    self, Channel,
    message::{MessageFlags, MessageReference, MessageReferenceType, MessageType},
};
use twilight_model::id::{Id, marker::*};

use super::TIMEOUT;
use crate::domain::{Attachment, Message};
use crate::ports::{PortError, PortResult};

pub(super) type ChannelId = Id<ChannelMarker>;
pub(super) type UserId = Id<UserMarker>;
type MessageId = Id<MessageMarker>;

pub(super) fn id<T>(value: &str) -> PortResult<Id<T>> {
    value.parse().map_err(|_| PortError::Invalid)
}

fn http_error(error: twilight_http::Error) -> PortError {
    match error.kind() {
        ErrorType::Unauthorized => PortError::Denied,
        ErrorType::Response { status, .. } if matches!(status.get(), 401 | 403 | 404) => {
            PortError::Denied
        }
        ErrorType::RequestTimedOut => PortError::Timeout,
        ErrorType::Validation | ErrorType::Parsing { .. } => PortError::Invalid,
        _ => PortError::Unavailable,
    }
}

#[derive(Deserialize)]
pub(super) struct User {
    pub id: UserId,
    #[serde(default)]
    bot: bool,
    global_name: Option<String>,
    username: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Member {
    pub roles: Vec<Id<RoleMarker>>,
    nick: Option<String>,
}

#[derive(Deserialize)]
struct Referenced {
    author: User,
}

// Decode only fields we consume. Twilight's full Message drops nonce, and
// Discord may omit member or send just the user inside referenced_message.
#[derive(Deserialize)]
pub(super) struct Snapshot {
    pub id: MessageId,
    pub channel_id: ChannelId,
    guild_id: Option<Id<GuildMarker>>,
    author: User,
    member: Option<Member>,
    webhook_id: Option<Id<WebhookMarker>>,
    #[serde(rename = "type")]
    kind: MessageType,
    timestamp: Timestamp,
    edited_timestamp: Option<Timestamp>,
    content: String,
    mentions: Vec<User>,
    attachments: Vec<channel::Attachment>,
    message_reference: Option<MessageReference>,
    referenced_message: Option<Referenced>,
    nonce: Option<Value>,
}

impl Snapshot {
    fn reply_to(&self) -> Option<MessageId> {
        let reference = self.message_reference.as_ref()?;
        if self.kind == MessageType::Reply
            && reference.kind == MessageReferenceType::Default
            && reference.channel_id.is_none_or(|id| id == self.channel_id)
        {
            reference.message_id
        } else {
            None
        }
    }

    fn has_nonce(&self, nonce: &str) -> bool {
        match &self.nonce {
            Some(Value::String(s)) => s == nonce,
            Some(Value::Number(n)) => n.to_string() == nonce,
            _ => false,
        }
    }

    fn needs_member(&self) -> bool {
        self.member.is_none()
            && !self.author.bot
            && self.webhook_id.is_none()
            && matches!(self.kind, MessageType::Regular | MessageType::Reply)
    }

    fn into_message(
        self,
        guild: Id<GuildMarker>,
        channel: Known,
        fetched: Option<&Member>,
    ) -> Message {
        let member = self.member.as_ref().or(fetched);
        let reply_to = self.reply_to().map(|id| id.to_string());
        Message {
            id: self.id.to_string(),
            guild_id: guild.to_string(),
            channel_id: self.channel_id.to_string(),
            parent_id: channel.parent.map(|id| id.to_string()),
            channel_name: channel.name,
            author_name: member
                .and_then(|m| m.nick.clone())
                .or(self.author.global_name)
                .or(self.author.username),
            author_id: self.author.id.to_string(),
            roles: member
                .iter()
                .flat_map(|m| &m.roles)
                .map(ToString::to_string)
                .collect(),
            bot: self.author.bot,
            webhook: self.webhook_id.is_some(),
            system: !matches!(self.kind, MessageType::Regular | MessageType::Reply),
            timestamp: self.timestamp,
            edited_at: self.edited_timestamp,
            content: self.content,
            mentions: self
                .mentions
                .into_iter()
                .map(|user| user.id.to_string())
                .collect(),
            reply_to_author: reply_to
                .as_ref()
                .and(self.referenced_message)
                .map(|m| m.author.id.to_string()),
            reply_to,
            attachments: self.attachments.into_iter().map(attachment).collect(),
        }
    }
}

/// Screenshots of large monitors exceed our limit. Discord makes smaller copies.
fn attachment(file: channel::Attachment) -> Attachment {
    let mut result = Attachment {
        id: file.id.to_string(),
        name: file.filename,
        url: file.url,
        size: file.size,
        content_type: file.content_type,
        file: None,
    };
    let image = result
        .content_type
        .as_ref()
        .is_some_and(|kind| kind.starts_with("image/"));
    if let (true, Some(width @ 1..), Some(height @ 1..)) = (image, file.width, file.height)
        && file.size > crate::pipeline::MAX_BYTES as u64
    {
        let side = width.max(height).max(1920);
        let scaled = |n: u64| (n * 1920 / side).max(1);
        let join = if file.proxy_url.contains('?') {
            '&'
        } else {
            '?'
        };
        result.url = format!(
            "{}{join}format=webp&width={}&height={}",
            file.proxy_url.trim_end_matches('&'),
            scaled(width),
            scaled(height)
        );
        result.content_type = Some("image/webp".into());
        result.size = 0; // unknown until downloaded
    }
    result
}

#[derive(Clone)]
struct Known {
    /// Set for threads only.
    parent: Option<ChannelId>,
    name: Option<String>,
}

pub(super) struct Rest {
    http: Client,
    pub guild: Id<GuildMarker>,
    pub bot: OnceCell<UserId>,
    channels: Mutex<HashMap<ChannelId, Known>>,
}

impl Rest {
    pub fn new(http: Client, guild: Id<GuildMarker>) -> Self {
        Self {
            http,
            guild,
            bot: OnceCell::new(),
            channels: Mutex::default(),
        }
    }

    pub async fn get<T: DeserializeOwned + Unpin>(&self, route: Route<'_>) -> PortResult<T> {
        self.request(Request::from_route(&route)).await
    }

    async fn request<T: DeserializeOwned + Unpin>(&self, request: Request) -> PortResult<T> {
        self.fetch(request, None).await?.ok_or(PortError::Denied)
    }

    async fn fetch<T: DeserializeOwned + Unpin>(
        &self,
        request: Request,
        missing_code: Option<u64>,
    ) -> PortResult<Option<T>> {
        // Include queueing and reading the response body in the deadline.
        tokio::time::timeout(TIMEOUT, async {
            let response = match self.http.request::<T>(request).await {
                Ok(response) => response,
                // A generic 404 does not prove this specific resource is missing.
                Err(e) if matches!(e.kind(), ErrorType::Response { status, error: ApiError::General(g), .. }
                    if status.get() == 404 && Some(g.code) == missing_code) => return Ok(None),
                Err(e) => return Err(http_error(e)),
            };
            response.model().await.map(Some).map_err(|_| PortError::Invalid)
        }).await.map_err(|_| PortError::Timeout)?
    }

    pub async fn bot_id(&self) -> PortResult<UserId> {
        self.bot
            .get_or_try_init(|| async {
                let user: User = self.get(Route::GetCurrentUser).await?;
                if !user.bot {
                    return Err(PortError::Denied);
                }
                Ok(user.id)
            })
            .await
            .copied()
    }

    async fn lookup(&self, id: ChannelId) -> PortResult<Option<Channel>> {
        let channel: Channel = self
            .get(Route::GetChannel {
                channel_id: id.get(),
            })
            .await?;
        if channel.id != id {
            return Err(PortError::Invalid);
        }
        Ok((channel.guild_id == Some(self.guild)).then_some(channel))
    }

    pub async fn in_guild(&self, id: ChannelId) -> PortResult<bool> {
        if self.channels.lock().unwrap().contains_key(&id) {
            return Ok(true);
        }
        let Some(channel) = self.lookup(id).await? else {
            return Ok(false);
        };
        self.remember(&channel)?;
        Ok(true)
    }

    pub async fn channel(&self, id: ChannelId) -> PortResult<Channel> {
        self.lookup(id).await?.ok_or(PortError::Denied)
    }

    pub fn remember(&self, channel: &Channel) -> PortResult<()> {
        self.known(channel).map(|_| ())
    }

    fn known(&self, channel: &Channel) -> PortResult<Known> {
        if channel.guild_id.is_some_and(|guild| guild != self.guild) {
            return Err(PortError::Denied);
        }
        // Category IDs on normal text channels must never grant thread settings.
        let parent = if channel.kind.is_thread() {
            Some(channel.parent_id.ok_or(PortError::Invalid)?)
        } else {
            None
        };
        let known = Known {
            parent,
            name: channel.name.clone(),
        };
        let mut channels = self.channels.lock().unwrap();
        if channels.len() >= 4096 {
            channels.clear();
        }
        channels.insert(channel.id, known.clone());
        Ok(known)
    }

    pub fn forget(&self, deleted: ChannelId) {
        self.channels
            .lock()
            .unwrap()
            .retain(|id, known| *id != deleted && known.parent != Some(deleted));
    }

    async fn place(&self, id: ChannelId) -> PortResult<Known> {
        if let Some(known) = self.channels.lock().unwrap().get(&id).cloned() {
            return Ok(known);
        }
        // Works before THREAD_CREATE, for archived threads and during startup recovery.
        self.known(&self.channel(id).await?)
    }

    pub async fn member(&self, user: UserId) -> PortResult<Option<Member>> {
        let request = Request::from_route(&Route::GetMember {
            guild_id: self.guild.get(),
            user_id: user.get(),
        });
        self.fetch(request, Some(10007)).await
    }

    async fn hydrate(
        &self,
        channel: ChannelId,
        messages: Vec<Snapshot>,
    ) -> PortResult<Vec<Message>> {
        if messages
            .iter()
            .any(|m| m.channel_id != channel || m.guild_id.is_some_and(|g| g != self.guild))
        {
            return Err(PortError::Invalid);
        }
        let place = self.place(channel).await?;
        // Never reuse a previous delivery's role snapshot. HTTP history has no
        // member data, and this bot does not subscribe to role changes.
        let authors: HashSet<_> = messages
            .iter()
            .filter(|m| m.needs_member())
            .map(|m| m.author.id)
            .collect();
        let lookups = stream::iter(authors)
            .map(|user| async move {
                // A departed author has no current guild roles.
                Ok::<_, PortError>((user, self.member(user).await?))
            })
            .buffer_unordered(4)
            .try_collect::<HashMap<_, _>>();
        let members = tokio::time::timeout(TIMEOUT, lookups)
            .await
            .map_err(|_| PortError::Timeout)??;
        messages
            .into_iter()
            .map(|m| {
                let fetched = if m.needs_member() {
                    members
                        .get(&m.author.id)
                        .ok_or(PortError::Invalid)?
                        .as_ref()
                } else {
                    None
                };
                Ok(m.into_message(self.guild, place.clone(), fetched))
            })
            .collect()
    }

    pub async fn snapshot(&self, channel: ChannelId, message: Snapshot) -> PortResult<Message> {
        self.hydrate(channel, vec![message])
            .await?
            .pop()
            .ok_or(PortError::Invalid)
    }

    pub async fn message(
        &self,
        channel: ChannelId,
        message: MessageId,
    ) -> PortResult<Option<Message>> {
        let request = Request::from_route(&Route::GetMessage {
            channel_id: channel.get(),
            message_id: message.get(),
        });
        let Some(snapshot) = self.fetch::<Snapshot>(request, Some(10008)).await? else {
            return Ok(None);
        };
        if snapshot.id != message {
            return Err(PortError::Invalid);
        }
        self.snapshot(channel, snapshot).await.map(Some)
    }

    async fn page(
        &self,
        channel: ChannelId,
        limit: u16,
        before: Option<u64>,
    ) -> PortResult<Vec<Snapshot>> {
        self.get(Route::GetMessages {
            channel_id: channel.get(),
            before,
            after: None,
            around: None,
            limit: Some(limit),
        })
        .await
    }

    pub async fn recent(&self, channel: ChannelId, limit: usize) -> PortResult<Vec<Message>> {
        if !(1..=100).contains(&limit) {
            return Err(PortError::Invalid);
        }
        let mut messages = self.page(channel, limit as u16, None).await?;
        if messages.len() > limit {
            return Err(PortError::Invalid);
        }
        messages.reverse();
        self.hydrate(channel, messages).await
    }

    pub async fn after(
        &self,
        channel: ChannelId,
        cursor: MessageId,
        limit: usize,
    ) -> PortResult<Vec<Message>> {
        if !(1..=100).contains(&limit) {
            return Err(PortError::Invalid);
        }
        let mut messages: Vec<Snapshot> = self
            .get(Route::GetMessages {
                channel_id: channel.get(),
                before: None,
                after: Some(cursor.get()),
                around: None,
                limit: Some(limit as u16),
            })
            .await?;
        messages.sort_unstable_by_key(|m| m.id);
        if messages.len() > limit
            || messages.first().is_some_and(|m| m.id <= cursor)
            || messages.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(PortError::Invalid);
        }
        self.hydrate(channel, messages).await
    }

    pub async fn reply(
        &self,
        channel: ChannelId,
        message: MessageId,
        content: &str,
        nonce: &str,
    ) -> PortResult<String> {
        self.place(channel).await?;
        // Twilight 0.18's create_message builder only accepts numeric nonces
        // and cannot set enforce_nonce. Keep its authenticated, rate-limited route.
        let request = Request::builder(&Route::CreateMessage { channel_id: channel.get() })
            .json(&json!({
                "content": content,
                "allowed_mentions": {"parse": [], "replied_user": false},
                "flags": MessageFlags::SUPPRESS_EMBEDS,
                "message_reference": {"message_id": message, "channel_id": channel, "fail_if_not_exists": true},
                "nonce": nonce, "enforce_nonce": true
            })).build().map_err(http_error)?;
        #[derive(Deserialize)]
        struct Posted {
            id: MessageId,
        }
        let posted: Posted = self.request(request).await?;
        Ok(posted.id.to_string())
    }

    // Discord can echo a nonce on creation but does not promise it in history.
    // The durable signal is our own reply's exact message reference. Deleted
    // posts and replies beyond the bounded scan cannot be confirmed. Never resend.
    pub async fn find_reply(
        &self,
        channel: ChannelId,
        target: MessageId,
        nonce: &str,
    ) -> PortResult<Option<String>> {
        self.place(channel).await?;
        let bot = self.bot_id().await?;
        let mut before = None;
        for _ in 0..10 {
            let page = self.page(channel, 100, before).await?;
            for m in &page {
                if m.channel_id != channel || m.guild_id.is_some_and(|g| g != self.guild) {
                    return Err(PortError::Invalid);
                }
                if m.author.id == bot
                    && m.webhook_id.is_none()
                    && (m.has_nonce(nonce) || m.reply_to() == Some(target))
                {
                    return Ok(Some(m.id.to_string()));
                }
            }
            before = page.iter().map(|m| m.id.get()).min();
            if page.len() < 100 || before.is_some_and(|id| id <= target.get()) {
                return Ok(None);
            }
        }
        Err(PortError::Unavailable)
    }
}
