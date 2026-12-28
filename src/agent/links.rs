//! Accept only documented addresses. Never try to reproduce Discord's decisions
//! about what a Markdown label, escape, or Unicode hostname means.
use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

// Keep paths and ports intact. Prose and surrounding Markdown can abut a link.
fn candidates(text: &str) -> impl Iterator<Item = &str> {
    let mut path = false;
    text.split(move |c: char| {
        // Commas and parentheses inside a URL can change its destination.
        let boundary = c.is_whitespace()
            || matches!(c, '<' | '>' | '"')
            || (!path && matches!(c, ',' | '(' | ')' | '\''))
            || (!c.is_ascii() && !c.is_alphanumeric());
        path = !boundary && (path || matches!(c, '/' | '?' | '#'));
        boundary
    })
    .filter(|s| s.contains(['.', ':']) || s.contains("//"))
    .filter_map(|s| link(address(s)))
}

// A trailing underscore can be part of an invite code.
fn address(mut word: &str) -> &str {
    loop {
        word = word.trim_end_matches(['.', ',', '!', '?', ';', ')', '\'']);
        if !word.ends_with("::") {
            word = word.trim_end_matches(':');
        }
        let Some(inner) = [('`', '`'), ('*', '*'), ('_', '_'), ('~', '~'), ('[', ']')]
            .into_iter()
            .find_map(|(left, right)| word.strip_prefix(left)?.strip_suffix(right))
        else {
            return word;
        };
        word = inner;
    }
}

fn is_host(host: &str) -> bool {
    static TLDS: LazyLock<HashSet<&str>> =
        LazyLock::new(|| include_str!("tlds.txt").lines().collect());
    let host = host.trim_end_matches('.');
    let Some((name, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    if name.is_empty() {
        return false;
    }
    host.starts_with("www.")
        || host.parse::<Ipv4Addr>().is_ok()
        || !suffix.is_ascii()
        || matches!(
            suffix,
            "example" | "invalid" | "test" | "localhost" | "local" | "onion"
        )
        || TLDS.contains(suffix.to_ascii_uppercase().as_str())
}

fn bracketed_ip(text: &str) -> bool {
    text.strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .is_some_and(|(host, _)| host.parse::<Ipv6Addr>().is_ok())
}

fn link(mut text: &str) -> Option<&str> {
    let mut in_path = false;
    loop {
        let (head, tail) = text.split_at(
            text.find([':', '=', '/', '?', '#', ';', '!', ',', '(', ')'])
                .unwrap_or(text.len()),
        );
        // Detect formatting inside a host, but compare the original address.
        let plain = head
            .to_ascii_lowercase()
            .replace(['*', '`', '~', '|', '_'], "")
            .replace(".\\", ".");
        let placeholder = head.ends_with(".ID") && matches!(tail, ":true" | ":false");
        // A filename in src/main.rs is ordinary text. Still look for
        // explicit schemes and Discord invites after a slash.
        let host = plain.split('\\').next().unwrap_or_default();
        let invite = matches!(host, "discord.gg" | "discord.com" | "discordapp.com");
        let bare_host = !in_path && (!placeholder || host.starts_with("www.")) && is_host(host);
        if bare_host
            || invite
            || text.parse::<Ipv6Addr>().is_ok()
            || bracketed_ip(text)
            || tail.starts_with("://")
            || tail.starts_with("//")
            || (tail.starts_with(':')
                && matches!(
                    plain.as_str(),
                    "http" | "https" | "mailto" | "data" | "javascript" | "discord"
                ))
        {
            return Some(text);
        }
        // A label can precede a link, as in "Join:discord.gg/code".
        in_path = tail.starts_with('/');
        text = tail.get(1..)?;
    }
}

pub(crate) fn targets(reply: &str) -> Option<HashSet<&str>> {
    // Reference definitions start a line. An inline "[Windows]: Settings"
    // is ordinary prose, and an IPv6 port isn't a reference either.
    if reply.lines().map(str::trim_start).any(|line| {
        line.starts_with('[')
            && line.split_once("]:").is_some_and(|(_, rest)| {
                !bracketed_ip(line) || !rest.starts_with(|c: char| c.is_ascii_digit())
            })
    }) || reply
        .split(']')
        .skip(1)
        .any(|s| s.trim_start().starts_with(['(', '[']))
        || reply.contains(['．', '․', '／'])
        || reply
            .split(['。', '｡'])
            .skip(1)
            .any(|s| s.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '！'..='～')))
        || reply.contains(|c| {
            matches!(c, '\u{ad}' | '\u{034f}' | '\u{200b}'..='\u{200f}' |
            '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
    {
        return None;
    }
    let mut targets = HashSet::new();
    for target in candidates(reply) {
        if !target.is_ascii()
            || target.contains(['@', '\\', '`', '*', '|'])
            || target.contains(char::is_control)
        {
            return None;
        }
        targets.insert(target);
    }
    Some(targets)
}

/// A documented page also vouches for the pages above it and for the same
/// address without its scheme, because both stay on the documented site.
fn covers(documented: &str, link: &str) -> bool {
    let link = link.strip_suffix('/').unwrap_or(link);
    let bare = documented
        .strip_prefix("https://")
        .or_else(|| documented.strip_prefix("http://"));
    [Some(documented), bare]
        .into_iter()
        .flatten()
        .filter_map(|address| address.strip_prefix(link))
        .any(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

pub(super) fn verify(pending: &mut HashSet<&str>, path: &str, text: &str) {
    if let Some(name) = path.rsplit('/').next()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        pending.remove(name);
    }
    for word in text.split_whitespace() {
        if pending.is_empty() {
            break;
        }
        // Documentation often uses Markdown. Only its destination counts.
        let word = word.rsplit_once("](").map_or(word, |(_, url)| url);
        for target in candidates(word) {
            pending.retain(|link| !covers(target, link));
        }
    }
}

/// A new document can become evidence for later replies. Require exact
/// destinations here, without the answer agent's filename or parent shortcuts.
pub(crate) fn verify_exact(pending: &mut HashSet<&str>, text: &str) {
    for word in text.split_whitespace() {
        if pending.is_empty() {
            break;
        }
        let word = word.rsplit_once("](").map_or(word, |(_, url)| url);
        for target in candidates(word) {
            pending.remove(target);
        }
    }
}
