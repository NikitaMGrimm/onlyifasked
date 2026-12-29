//! Decisions that require neither a model nor I/O.
use crate::config::{ChannelMode, Config, DiscordConfig};
use crate::domain::{Burst, Message};

pub fn staff(discord: &DiscordConfig, m: &Message) -> bool {
    m.guild_id == discord.guild
        && !m.bot
        && !m.webhook
        && !m.system
        && (discord.staff_users.contains(&m.author_id)
            || m.roles.iter().any(|r| discord.staff_roles.contains(r)))
}

/// How the models see who wrote a message.
pub(crate) fn role(discord: &DiscordConfig, m: &Message, asker: &str) -> &'static str {
    if m.author_id == asker {
        "asker"
    } else if staff(discord, m) {
        "staff"
    } else if m.bot && !m.webhook {
        "bot"
    } else {
        "other"
    }
}

/// Whether this staff message shows that a person is helping the author.
/// In a thread or support channel any staff message does, unless it names
/// somebody else. In a shared chat staff also talk about other things.
pub fn helps(config: &Config, m: &Message, author: &str) -> bool {
    if m.author_id == author {
        return false;
    }
    let mut targets = m.reply_to_author.iter().chain(&m.mentions).peekable();
    if targets.peek().is_some() {
        return targets.any(|id| id == author);
    }
    m.parent_id.is_some() || config.channel_mode(&m.channel_id, None) == ChannelMode::Always
}

pub(crate) fn addressed_elsewhere(m: &Message, bot: &str) -> bool {
    m.reply_to_author
        .iter()
        .chain(&m.mentions)
        .any(|id| id != bot && id != &m.author_id)
}

/// Staff are helpers, except when they ask the bot something. `directed`
/// means that the burst this message belongs to already mentions the bot.
pub fn reject(
    config: &Config,
    bot: &str,
    m: &Message,
    directed: bool,
    tickets: u32,
) -> Option<&'static str> {
    let mode = config.channel_mode(&m.channel_id, m.parent_id.as_deref());
    if m.guild_id != config.discord.guild {
        Some("other_guild")
    } else if m.author_id == bot {
        Some("self")
    } else if m.webhook {
        Some("webhook")
    } else if m.system {
        Some("system")
    } else if m.bot {
        Some("bot")
    } else if staff(&config.discord, m) && !directed && !m.mentions.iter().any(|id| id == bot) {
        Some("staff")
    } else if mode == ChannelMode::Off {
        Some("off")
    } else if mode == ChannelMode::FirstPostOnly && m.id != m.channel_id {
        Some("not_first_post")
    } else if m.content.trim().is_empty() && m.attachments.is_empty() {
        Some("empty")
    } else if tickets >= config.limits.tickets_per_user_per_hour {
        Some("user_limit")
    } else {
        None
    }
}

pub fn needs_filter(config: &Config, bot: &str, burst: &Burst) -> Result<bool, &'static str> {
    let m = burst.latest();
    if burst.mentions(bot)
        || burst
            .messages
            .iter()
            .any(|m| m.reply_to_author.as_deref() == Some(bot))
    {
        return match config.channel_mode(&m.channel_id, m.parent_id.as_deref()) {
            ChannelMode::Off => Err("off"),
            _ => Ok(false),
        };
    }
    match config.channel_mode(&m.channel_id, m.parent_id.as_deref()) {
        ChannelMode::Off => Err("off"),
        ChannelMode::Mention => Err("not_mentioned"),
        ChannelMode::Filter => Ok(true),
        // A forum post and its thread share an ID.
        ChannelMode::FirstPost if burst.messages.iter().all(|m| m.id != m.channel_id) => {
            Err("not_first_post")
        }
        ChannelMode::FirstPost | ChannelMode::FirstPostOnly | ChannelMode::Always => Ok(false),
    }
}

/// CDN signatures can change without an edit.
pub(crate) fn changed(old: &Message, new: &Message) -> bool {
    old.id != new.id
        || old.channel_id != new.channel_id
        || old.author_id != new.author_id
        || old.guild_id != new.guild_id
        || old.edited_at != new.edited_at
        || old.content != new.content
        || old.mentions != new.mentions
        || old.reply_to != new.reply_to
        || old.attachments.len() != new.attachments.len()
        || old.attachments.iter().zip(&new.attachments).any(|(a, b)| {
            a.id != b.id || a.name != b.name || a.size != b.size || a.content_type != b.content_type
        })
}
