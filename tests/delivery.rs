use std::future::pending;
use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use jiff::Timestamp;
use onlyifasked::config::{ChannelMode, Config, Mode};
use onlyifasked::domain::{Action, Burst, Event, Message, Outcome, Ticket, Verdict};
use onlyifasked::pipeline::Pipeline;
use onlyifasked::ports::{Agent, Chat, Clock, PortError, PortResult};
use onlyifasked::store::{Store, TicketState};
use onlyifasked::test_support::{FakeAgent, FakeChat, FakeClock, FakeFilter};
use serde_json::json;

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(1_650_000_000 + seconds).unwrap()
}

fn question(id: &str, seconds: i64) -> Message {
    serde_json::from_value(json!({
        "id":id, "guild_id":"10", "channel_id":"20", "author_id":"30",
        "timestamp":at(seconds), "content":"How do I bookmark a trail?"
    }))
    .unwrap()
}

fn config() -> Config {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("knowledge")).unwrap();
    std::fs::write(dir.path().join("instructions.md"), "Help hikers.").unwrap();
    std::fs::write(
        dir.path().join("onlyifasked.toml"),
        include_str!("../src/cli/templates/onlyifasked.toml"),
    )
    .unwrap();
    let mut cfg = Config::load(dir.path()).unwrap();
    cfg.discord.guild = "10".into();
    cfg.discord.staff_users = vec!["40".into()];
    cfg.channels.insert("default".into(), ChannelMode::Always);
    cfg.mode = Mode::Live;
    cfg
}

fn verdict() -> Verdict {
    Verdict {
        action: Action::Ask,
        reply: Some("Which map?".into()),
        sources: vec![],
        reason: "private".into(),
    }
}

struct Change<'a> {
    chat: &'a FakeChat,
    clock: &'a FakeClock,
    case: &'static str,
}

#[async_trait]
impl Agent for Change<'_> {
    async fn run(&self, ticket: &Ticket, _: &Path) -> PortResult<Verdict> {
        let mut answer = verdict();
        if ticket.held_reply.is_some() {
            assert_eq!(ticket.held_reply, answer.reply);
            assert!(ticket.recent.iter().any(|m| m.id == "c"));
            answer.action = Action::Silent;
            answer.reply = None;
            return Ok(answer);
        }
        let mut history = self.chat.messages.lock().unwrap();
        let mut reply = question("c", 2);
        reply.author_id = "31".into();
        reply.reply_to = Some("a".into());
        match self.case {
            "deleted" => history.retain(|m| m.id != "a"),
            "edited" => history[0].content = "Solved".into(),
            "staff" => {
                reply.author_id = "40".into();
                reply.reply_to = None;
                history.push(reply);
            }
            "replied" => history.push(reply),
            "already_answered" => {
                reply.author_id = "99".into();
                reply.bot = true;
                history.push(reply);
            }
            "expired" => self.clock.advance(2700),
            "empty_reply" => answer.reply = Some("  ".into()),
            "reply_too_long" => answer.reply = Some("🌿".repeat(601)),
            "agent_silent" => {
                answer.action = Action::Silent;
                answer.reply = None;
            }
            "invalid_verdict" => answer.action = Action::Answer,
            "read_error" => *self.chat.read_error.lock().unwrap() = Some(PortError::Unavailable),
            "busy" => history.extend((0..499).map(|id| question(&id.to_string(), 3))),
            "busy_replied" => {
                history.extend((0..199).map(|id| question(&id.to_string(), 3)));
                history.push(reply);
            }
            "history_gap" => history.extend((0..500).map(|id| question(&id.to_string(), 3))),
            _ => unreachable!(),
        }
        Ok(answer)
    }
}

#[tokio::test(start_paused = true)]
async fn final_read_guards_every_message_of_the_burst_in_both_modes() -> Result<()> {
    for case in [
        "deleted",
        "edited",
        "staff",
        "replied",
        "already_answered",
        "expired",
        "empty_reply",
        "reply_too_long",
        "agent_silent",
        "invalid_verdict",
        "read_error",
        "busy",
        "busy_replied",
        "history_gap",
    ] {
        for mode in [Mode::Live, Mode::DryRun] {
            let mut cfg = config();
            cfg.mode = mode;
            let mut store = Store::memory()?;
            let chat = FakeChat::default();
            let clock = FakeClock::new(at(2));
            chat.events.lock().unwrap().extend([
                Ok(Event::Ready {
                    bot_id: "99".into(),
                }),
                Ok(Event::Created {
                    message: question("a", 0),
                }),
                Ok(Event::Created {
                    message: question("b", 1),
                }),
            ]);
            let agent = Change {
                chat: &chat,
                clock: &clock,
                case,
            };
            Pipeline::new(
                &cfg,
                &mut store,
                &chat,
                &FakeFilter::default(),
                &agent,
                &clock,
            )
            .run(pending(), |_| {})
            .await?;
            let decisions = store.recent_decisions(10)?;
            assert_eq!(decisions.len(), 1);
            if matches!(case, "busy" | "edited") {
                assert_eq!(
                    decisions[0].outcome,
                    if mode == Mode::Live {
                        Outcome::Sent
                    } else {
                        Outcome::DryRun
                    }
                );
                continue;
            }
            assert_eq!(
                decisions[0].reason,
                if case.ends_with("replied") {
                    "agent_silent"
                } else {
                    case
                }
            );
            assert_eq!(decisions[0].outcome, Outcome::Silent);
            assert_eq!(decisions[0].message_id, "b");
            if case == "agent_silent" {
                assert_eq!(decisions[0].verdict.as_ref().unwrap().reason, "private");
                store.delete_message("a", at(3))?;
                assert!(store.recent_decisions(1)?[0].verdict.is_none());
            } else if !case.ends_with("replied") {
                assert!(decisions[0].verdict.is_none());
            }
            assert!(chat.sent.lock().unwrap().is_empty());
            assert!(store.post(1)?.is_none());
            if case == "deleted" {
                assert!(store.message("a")?.is_none());
            }
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn recovery_retries_only_before_intent_and_never_resends() -> Result<()> {
    for (crash, reason, posts) in [
        ("running", "sent", 1),
        ("intent", "unconfirmed", 0),
        ("posted", "sent", 1),
        ("recorded", "sent", 1),
        ("lookup_error", "unconfirmed", 1),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("messages.db");
        let chat = FakeChat::default();
        let clock = FakeClock::new(at(2));
        let cfg = config();
        let agent = FakeAgent::default();
        agent.0.lock().unwrap().push_back(Ok(verdict()));
        let mut store = Store::open(&path)?;
        let m = question("a", 0);
        chat.messages.lock().unwrap().push(m.clone());
        let id = store
            .enqueue(
                &Burst {
                    messages: vec![m.clone()],
                },
                &[],
                at(0),
                2,
            )?
            .unwrap();
        store.claim_next()?;
        if crash != "running" {
            assert!(store.begin_post(id, "old", at(1))?);
            if crash != "intent" {
                let sent = chat.reply("20", "a", "Which map?", "old").await?;
                if crash == "recorded" {
                    store.mark_sent(id, &sent, clock.now())?;
                }
            }
        }
        if crash == "lookup_error" {
            *chat.read_error.lock().unwrap() = Some(PortError::Timeout);
        }
        drop(store);
        for _ in 0..2 {
            let mut store = Store::open(&path)?;
            chat.events.lock().unwrap().extend([
                Ok(Event::Ready {
                    bot_id: "99".into(),
                }),
                Ok(Event::Created { message: m.clone() }),
            ]);
            Pipeline::new(
                &cfg,
                &mut store,
                &chat,
                &FakeFilter::default(),
                &agent,
                &clock,
            )
            .run(pending(), |_| {})
            .await?;
            assert_eq!(store.state(id)?, Some(TicketState::Done));
            assert!(store.pending_posts()?.is_empty());
            let decisions = store.recent_decisions(5)?;
            assert_eq!(decisions.len(), 1);
            assert_eq!(decisions[0].reason, reason);
            let sent = chat.sent.lock().unwrap();
            assert_eq!(sent.len(), posts);
            if crash == "running" {
                assert_eq!(sent[0].message_id, "a");
                assert!(!sent[0].nonce.is_empty() && sent[0].nonce.len() <= 25);
                assert_eq!(sent[0].nonce, store.post(id)?.unwrap().nonce);
            } else {
                assert_eq!(store.agent_runs_last_day(at(3))?, 0);
            }
        }
    }
    Ok(())
}
