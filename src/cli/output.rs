use std::io::IsTerminal;

use jiff::{Timestamp, tz::TimeZone};
use onlyifasked::domain::{Action, Decision, Outcome, Stage};
use textwrap::core::display_width;

use super::reasons;

pub(super) fn description(decision: &Decision) -> String {
    if decision.outcome == Outcome::DryRun
        && let Some(verdict) = &decision.verdict
    {
        if verdict.action == Action::Ask {
            return "would ask a clarifying question".into();
        }
        if !verdict.sources.is_empty() {
            return format!(
                "would reply, from {}",
                clean_terminal(&verdict.sources.join(", "))
            );
        }
    }
    reasons::explain(&decision.reason)
        .unwrap_or("an unclassified decision")
        .into()
}

fn outcome(decision: &Decision) -> &'static str {
    match (
        decision.outcome,
        decision.verdict.as_ref().map(|v| v.action),
    ) {
        (Outcome::Silent, _) => "silent",
        (Outcome::Sent, _) => "sent",
        (Outcome::DryRun, Some(Action::Ask)) => "question",
        (Outcome::DryRun, _) => "answer",
    }
}

fn with_score(mut label: String, decision: &Decision) -> String {
    if let Some(score) = decision.filter_score {
        label.push_str(&format!(" ({score})"));
    }
    label
}

pub(super) fn print_decision(decision: &Decision, author: Option<&str>, with_reply: bool) {
    let outcome = outcome(decision);
    let stage = serde_json::to_string(&decision.stage)
        .unwrap_or_default()
        .trim_matches('"')
        .to_owned();
    let reason = with_score(description(decision), decision);
    let time = time(decision.at);
    let channel = clean_terminal(&decision.channel_id);
    let author = clean_terminal(author.unwrap_or(&decision.message_id));
    println!("{time}  {channel:<12} {author:<10} {outcome:<8} {stage:<9} {reason}");
    if with_reply && let Some(reply) = decision.verdict.as_ref().and_then(|v| v.reply.as_deref()) {
        let width = columns();
        wrapped(
            &format!("\"{}\"", clean_terminal(reply)),
            30.min(width / 2),
            width,
            "",
        );
    }
}

fn time(at: Timestamp) -> String {
    at.to_zoned_datetime(TimeZone::system())
        .strftime("%H:%M:%S")
        .to_string()
}

fn columns() -> usize {
    if std::io::stdout().is_terminal() {
        textwrap::termwidth().clamp(1, 90)
    } else {
        90
    }
}

fn wrapped(text: &str, indent: usize, width: usize, style: &str) {
    let indent = indent.min(width.saturating_sub(2));
    let reset = if style.is_empty() { "" } else { "\x1b[0m" };
    for line in textwrap::wrap(text, width - indent) {
        println!("{:indent$}{style}{line}{reset}", "");
    }
}

fn shortened(text: &str, limit: usize) -> String {
    if display_width(text) <= limit {
        return text.to_owned();
    }
    let mut width = 0;
    for (i, ch) in text.char_indices() {
        width += display_width(ch.encode_utf8(&mut [0; 4]));
        if width >= limit {
            return format!("{}…", &text[..i]);
        }
    }
    text.to_owned()
}

pub(super) fn clean_terminal(text: &str) -> String {
    let mut result = String::new();
    let mut escape = false;
    for ch in text.chars() {
        if escape {
            if ch != '[' && ('@'..='~').contains(&ch) {
                escape = false;
            }
            continue;
        }
        if ch == '\u{1b}' {
            escape = true;
            continue;
        }
        if matches!(ch, '\n' | '\r' | '\t') {
            result.push(' ');
        } else if !ch.is_control()
            && !matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            result.push(ch);
        }
    }
    result
}

pub(super) fn private_reason(decision: &Decision) -> Option<String> {
    decision
        .verdict
        .as_ref()
        .filter(|v| matches!(v.action, Action::Ask | Action::Silent))
        .map(|v| clean_terminal(&v.reason).trim().to_owned())
}

pub(super) fn print_private_reason(decision: &Decision) {
    if let Some(reason) = private_reason(decision) {
        let width = columns();
        wrapped(
            &format!("Private reason: {reason}"),
            30.min(width / 2),
            width,
            "",
        );
    }
}

pub(super) struct ReplayRow {
    pub at: Timestamp,
    pub channel: String,
    pub author: String,
    pub text: String,
    pub recipient: Option<String>,
    pub decision: Decision,
}

impl ReplayRow {
    fn label(&self) -> String {
        let decision = &self.decision;
        match (decision.reason.as_str(), &self.recipient) {
            ("dry_run", _) => {
                let mut label = format!("→ {}", outcome(decision));
                if let Some(v) = &decision.verdict
                    && v.action == Action::Answer
                    && !v.sources.is_empty()
                {
                    label.push_str(&format!(", from {}", clean_terminal(&v.sources.join(", "))));
                }
                label
            }
            ("staff", _) if decision.stage == Stage::Gate => "· staff".into(),
            ("addressed_elsewhere", Some(name)) => {
                format!("· silent: talking to {name}")
            }
            ("below_threshold", _) => "· silent: no support question".into(),
            ("agent_silent", _) if decision.verdict.is_some() => "· silent".into(),
            _ => format!("· silent: {}", description(decision)),
        }
    }
}

pub(super) fn print_replay(rows: &[ReplayRow], count: usize, scores: bool) {
    let width = columns();
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (dim, green, yellow, reset) = if color {
        ("\x1b[2m", "\x1b[32m", "\x1b[33m", "\x1b[0m")
    } else {
        ("", "", "", "")
    };
    let max_name = (width / 2).min(30);
    let channel_width = rows
        .iter()
        .map(|r| display_width(&r.channel))
        .max()
        .unwrap_or(0)
        .min(max_name);
    let author_width = rows
        .iter()
        .map(|r| display_width(&r.author))
        .max()
        .unwrap_or(0)
        .min(max_name);
    let mut answers = 0;
    let mut questions = 0;
    for row in rows {
        let channel = shortened(&row.channel, channel_width);
        let author = shortened(&row.author, author_width);
        let channel_gap = channel_width.saturating_sub(display_width(&channel)) + 2;
        let author_gap = author_width.saturating_sub(display_width(&author)) + 2;
        let time = time(row.at);
        let header = format!(
            "{dim}{time}  {channel}{reset}{:channel_gap$}{author}{:author_gap$}",
            "", ""
        );
        let indent = display_width(&header);
        let indent = if indent + 16 <= width {
            println!("{header}{}", shortened(&row.text, width - indent));
            indent
        } else {
            // Stack metadata above the message when long IDs leave little room.
            wrapped(&format!("{time}  {channel}  {author}"), 0, width, dim);
            println!("{}", shortened(&row.text, width));
            0
        };

        let style = match outcome(&row.decision) {
            "answer" => {
                answers += 1;
                green
            }
            "question" => {
                questions += 1;
                yellow
            }
            _ => dim,
        };
        let mut label = row.label();
        if scores {
            label = with_score(label, &row.decision);
        }
        wrapped(&label, indent, width, style);
        if let Some(reply) = row
            .decision
            .verdict
            .as_ref()
            .and_then(|v| v.reply.as_deref())
        {
            wrapped(&clean_terminal(reply), indent + 2, width, style);
        }
        if let Some(reason) = private_reason(&row.decision) {
            wrapped(&format!("Private reason: {reason}"), indent + 2, width, dim);
        }
        println!();
    }
    let plural = |n, word| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let mut total = plural(count, "message");
    if count != rows.len() {
        total.push_str(&format!(", {}", plural(rows.len(), "decision")));
    }
    let mut results = Vec::new();
    if answers != 0 {
        results.push(plural(answers, "answer"));
    }
    if questions != 0 {
        results.push(plural(questions, "question"));
    }
    let silent = rows.len() - answers - questions;
    if silent != 0 || results.is_empty() {
        results.push(format!("{silent} silent"));
    }
    wrapped(
        &format!("{total}: {}. Nothing was posted.", results.join(", ")),
        0,
        width,
        "",
    );
}
