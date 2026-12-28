use std::collections::BTreeMap;

use serde::Deserialize;
use twilight_http::routing::Route;
use twilight_model::{
    channel::ChannelType,
    guild::Permissions,
    id::{Id, marker::RoleMarker},
    oauth::ApplicationFlags,
};
use twilight_util::permission_calculator::PermissionCalculator;

use super::{
    client,
    rest::{ChannelId, Rest, UserId, id},
};
use crate::config::{ChannelMode, Config, Secret};
use crate::ports::{PortError, PortResult};

#[derive(Debug)]
pub struct Preflight {
    pub bot_id: String,
    pub message_content: bool,
    pub in_guild: bool,
    pub channels: Vec<ChannelCheck>,
}

#[derive(Debug, Default)]
pub struct ChannelCheck {
    pub channel_id: String,
    pub view: bool,
    pub read_history: bool,
    /// Effective send permission at this destination. For a forum we only
    /// reply inside its posts, so creating new posts is unnecessary.
    pub send: bool,
    pub send_in_threads: bool,
}

/// Performs read-only HTTP checks. A rejected token returns PortError::Denied.
/// A missing guild or inaccessible channel is represented in the report.
pub async fn preflight(config: &Config, token: &Secret) -> PortResult<Preflight> {
    let rest = Rest::new(client(token), id(&config.discord.guild)?);
    check(&rest, watched(&config.channels)?).await
}

/// The bot needs no access to a channel that is off.
pub(super) fn watched(channels: &BTreeMap<String, ChannelMode>) -> PortResult<Vec<ChannelId>> {
    channels
        .iter()
        .filter(|(key, mode)| *key != "default" && **mode != ChannelMode::Off)
        .map(|(key, _)| id(key))
        .collect()
}

#[derive(Deserialize)]
struct Application {
    flags: ApplicationFlags,
}

#[derive(Deserialize)]
struct Guild {
    owner_id: UserId,
    roles: Vec<Role>,
}

#[derive(Deserialize)]
struct Role {
    id: Id<RoleMarker>,
    permissions: Permissions,
}

pub(super) async fn check(rest: &Rest, channels: Vec<ChannelId>) -> PortResult<Preflight> {
    let bot = rest.bot_id().await?;
    let app: Application = rest.get(Route::GetCurrentUserApplicationInfo).await?;
    let mut report = Preflight {
        bot_id: bot.to_string(),
        message_content: app.flags.intersects(
            ApplicationFlags::GATEWAY_MESSAGE_CONTENT
                | ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED,
        ),
        in_guild: false,
        channels: channels
            .into_iter()
            .map(|id| ChannelCheck {
                channel_id: id.to_string(),
                ..Default::default()
            })
            .collect(),
    };
    let guild: Guild = match rest
        .get(Route::GetGuild {
            guild_id: rest.guild.get(),
            with_counts: false,
        })
        .await
    {
        Err(PortError::Denied) => return Ok(report),
        other => other?,
    };
    let member = rest.member(bot).await?.ok_or(PortError::Denied)?;
    report.in_guild = true;
    let permissions = |id| {
        guild
            .roles
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.permissions)
            .ok_or(PortError::Invalid)
    };
    let roles = member
        .roles
        .into_iter()
        .map(|id| Ok((id, permissions(id)?)))
        .collect::<PortResult<Vec<_>>>()?;
    let calculator =
        PermissionCalculator::new(rest.guild, bot, permissions(rest.guild.cast())?, &roles)
            .owner_id(guild.owner_id);
    for channel in &mut report.channels {
        match check_channel(rest, id(&channel.channel_id)?, calculator.clone()).await {
            Ok(result) => *channel = result,
            Err(PortError::Denied) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(report)
}

async fn check_channel(
    rest: &Rest,
    id: ChannelId,
    calculator: PermissionCalculator<'_>,
) -> PortResult<ChannelCheck> {
    let channel = rest.channel(id).await?;
    let thread = channel.kind.is_thread();
    let locked = channel
        .thread_metadata
        .as_ref()
        .is_some_and(|t| t.archived && t.locked);
    let scope = if thread {
        rest.channel(channel.parent_id.ok_or(PortError::Invalid)?)
            .await?
    } else {
        channel
    };
    let permissions = calculator.in_channel(
        scope.kind,
        scope
            .permission_overwrites
            .as_deref()
            .ok_or(PortError::Invalid)?,
    );
    let view = permissions.contains(Permissions::VIEW_CHANNEL);
    let send_in_threads =
        view && !locked && permissions.contains(Permissions::SEND_MESSAGES_IN_THREADS);
    let send = if thread
        || matches!(
            scope.kind,
            ChannelType::GuildForum | ChannelType::GuildMedia
        ) {
        send_in_threads
    } else {
        view && permissions.contains(Permissions::SEND_MESSAGES)
    };
    Ok(ChannelCheck {
        channel_id: id.to_string(),
        view,
        read_history: view && permissions.contains(Permissions::READ_MESSAGE_HISTORY),
        send,
        send_in_threads,
    })
}
