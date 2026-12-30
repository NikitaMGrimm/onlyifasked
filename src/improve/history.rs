use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::DAY;
use crate::config::{ChannelMode, Config};
use crate::domain::{Decision, Message, Outcome};
use crate::gate;
use crate::ports::{Chat, PortError};
use crate::store::Store;

const MAX_CASES: usize = 20;

pub(super) struct Case {
    decision: Decision,
    question: Vec<Message>,
    context: Vec<Message>,
}

pub(super) fn select(store: &Store, config: &Config, now: i64) -> Result<(i64, Vec<Case>)> {
    let cutoff = now - i64::from(config.limits.retention_days) * DAY;
    let mut cursor: i64 = store.0.query_row(
        "SELECT coalesce(max(cursor),0) FROM improvements WHERE state IN ('proposed','applied','unchanged','undone')", [], |r|r.get(0))?;
    let mut cases = vec![];
    let mut messages = store.0.prepare(
        "SELECT recent, body FROM (
            SELECT recent,position,message_id FROM ticket_messages WHERE ticket_id=?1
            UNION ALL
            SELECT recent,position,message_id FROM screened_messages WHERE question=?2
         ) JOIN messages ON messages.id=message_id WHERE at>=?3 ORDER BY recent,position DESC LIMIT 32")?;
    // Take turns across channels and outcomes before truncating the pool.
    // Among filtered questions prefer the closest misses.
    let batch = store.decisions(
        "WHERE sequence>? AND (ticket_id IS NOT NULL OR EXISTS
         (SELECT 1 FROM screened_messages WHERE question=decisions.message_id))
         AND reason NOT IN ('deleted','edited','off','not_mentioned')
         ORDER BY row_number() OVER (PARTITION BY channel_id, outcome='\"silent\"', ticket_id IS NULL ORDER BY
             filter_score DESC, sequence DESC),
             outcome='\"silent\"', ticket_id IS NULL, filter_score DESC, sequence DESC LIMIT 64",
        cursor,
    )?;
    if !batch.is_empty() {
        cursor = store
            .0
            .query_row("SELECT max(sequence) FROM decisions", [], |r| r.get(0))?;
    }
    for decision in batch {
        let mut question = vec![];
        let mut context = vec![];
        let mut rows = messages.query(params![decision.ticket_id, decision.message_id, cutoff])?;
        while let Some(row) = rows.next()? {
            let recent: bool = row.get(0)?;
            let m: Message = serde_json::from_str(&row.get::<_, String>(1)?)?;
            if m.guild_id != config.discord.guild || m.channel_id != decision.channel_id {
                continue;
            }
            if recent {
                context.push(m);
            } else {
                question.push(m);
            }
        }
        let Some(last) = question.first() else {
            continue;
        };
        if last.id != decision.message_id
            || config.channel_mode(&last.channel_id, last.parent_id.as_deref()) == ChannelMode::Off
        {
            continue;
        }
        question.reverse();
        context.truncate(8);
        context.reverse();
        cases.push(Case {
            decision,
            question,
            context,
        });
    }
    let mut selected = Vec::new();
    let mut channels: HashMap<String, usize> = HashMap::new();
    let mut kinds = [0usize; 3];
    while !cases.is_empty() && selected.len() < MAX_CASES {
        let kind = |case: &Case| match (case.decision.outcome, case.decision.ticket_id) {
            (Outcome::Silent, None) => 2,
            (Outcome::Silent, Some(_)) => 1,
            _ => 0,
        };
        let index = (0..cases.len())
            .min_by_key(|&i| {
                let case = &cases[i];
                let staff = case.context.iter().any(|m| gate::staff(&config.discord, m));
                (
                    kinds[kind(case)].min(3),
                    channels
                        .get(&case.decision.channel_id)
                        .copied()
                        .unwrap_or(0),
                    !staff,
                    i,
                )
            })
            .unwrap();
        let case = cases.remove(index);
        *channels
            .entry(case.decision.channel_id.clone())
            .or_default() += 1;
        kinds[kind(&case)] += 1;
        selected.push(case);
    }
    let mut cases = selected;
    cases.sort_by_key(|case| case.decision.at);
    Ok((cursor, cases))
}

pub(super) async fn conversations(
    cases: Vec<Case>,
    config: &Config,
    chat: Option<&dyn Chat>,
    staff: &mut Vec<String>,
) -> Result<Vec<Value>> {
    let mut data = vec![];
    for case in cases {
        let d = case.decision;
        let asker = &case.question.last().unwrap().author_id;
        let chat = chat.context("Discord history required")?;
        let after = timeout(
            Duration::from_secs(30),
            chat.after(&d.channel_id, &d.message_id, 12),
        )
        .await?;
        // A removed channel must not hold up the whole queue forever.
        let after = match after {
            Err(PortError::Denied) => None,
            result => Some(result?),
        };
        let after = after.map(|page| {
            page.into_iter()
                .take(12)
                .filter(|m| m.channel_id == d.channel_id && m.guild_id == config.discord.guild)
                .collect::<Vec<_>>()
        });
        let mut participants = HashMap::new();
        let mut messages = HashMap::new();
        for m in case
            .context
            .iter()
            .chain(&case.question)
            .chain(after.iter().flatten())
        {
            let next = participants.len() + 1;
            participants.entry(m.author_id.clone()).or_insert(next);
            let next = messages.len() + 1;
            messages.entry(m.id.clone()).or_insert(next);
        }
        let origin = case.question[0].timestamp.as_millisecond();
        let mut encode = |m: &Message| {
            let author = gate::role(&config.discord, m, asker);
            let content: String = m.content.chars().take(1000).collect();
            if author == "staff"
                && m.timestamp >= case.question[0].timestamp
                && content == m.content
            {
                staff.push(content.clone());
            }
            json!({"author":author,"participant":participants[&m.author_id],
                "message":messages[&m.id],
                "reply_to":m.reply_to.as_ref().and_then(|id| messages.get(id)),
                "offset_ms":m.timestamp.as_millisecond() - origin,"content":content})
        };
        let question: Vec<_> = case.question.iter().map(&mut encode).collect();
        let context: Vec<_> = case.context.iter().map(&mut encode).collect();
        let after: Option<Vec<_>> = after.map(|page| page.iter().map(&mut encode).collect());
        let verdict = d.verdict.map(|v| {
            json!({
                "action": v.action, "reply": v.reply,
                "reason": v.reason.chars().take(1000).collect::<String>(),
                "sources": v.sources
            })
        });
        data.push(json!({"question":question,"context":context,"after":after,
            "stage":d.stage,"outcome":d.outcome,"reason":d.reason,"verdict":verdict}));
    }
    Ok(data)
}

// Block obvious transcript copying. A model can still paraphrase private
// details, so the owner must treat every proposal as untrusted.
pub(super) fn reject_quotes(cases: &[Value], output: &Value) -> Result<()> {
    let report = output.to_string();
    anyhow::ensure!(report.len() <= 65536, "report too large");
    for case in cases {
        for field in ["question", "context", "after"] {
            for msg in case[field].as_array().into_iter().flatten() {
                let text = msg["content"].as_str().unwrap_or_default().trim();
                if text.chars().count() >= 24 && text.contains(char::is_whitespace) {
                    let quoted = serde_json::to_string(text)?;
                    anyhow::ensure!(
                        !report.contains(&quoted[1..quoted.len() - 1]),
                        "the result quotes a member's message"
                    );
                }
            }
        }
    }
    Ok(())
}
