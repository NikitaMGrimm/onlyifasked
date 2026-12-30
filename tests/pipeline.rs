use std::collections::VecDeque;
use std::future::pending;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use onlyifasked::config::{ChannelMode, Config, Mode};
use onlyifasked::domain::{
    Action, Attachment, Burst, Decision, Event, Message, Outcome, Stage, Ticket, Verdict,
};
use onlyifasked::pipeline::{Pipeline, StreamError};
use onlyifasked::ports::{Agent, Chat, Clock, Filter, PortError, PortResult};
use onlyifasked::store::{Store, TicketState};
use onlyifasked::test_support::{FakeAgent, FakeChat, FakeFilter};
use serde_json::json;
use tokio::time::{Instant, sleep, sleep_until};

fn at(offset: i64) -> Timestamp {
    Timestamp::from_second(1_600_000_000 + offset).unwrap()
}

fn question(id: &str, seconds: i64) -> Message {
    serde_json::from_value(json!({
        "id":id, "guild_id":"10", "channel_id":"20", "author_id":"30",
        "timestamp":at(seconds), "content":"How do I add a trail?"
    }))
    .unwrap()
}

fn created(message: Message) -> Event {
    Event::Created { message }
}
fn deleted(id: &str) -> Event {
    Event::Deleted {
        channel_id: "20".into(),
        message_id: id.into(),
    }
}

fn edited(id: &str, seconds: i64) -> Event {
    let mut m = question(id, 0);
    m.content = "How do I rename a trail?".into();
    m.edited_at = Some(at(seconds));
    Event::Edited { message: m }
}

fn staff(offset: i64) -> Message {
    let mut m = question("staff", offset);
    m.author_id = "32".into();
    m.roles.push("40".into());
    m
}

fn answer() -> Verdict {
    Verdict {
        action: Action::Ask,
        reply: Some("Which map?".into()),
        sources: vec![],
        reason: "private".into(),
    }
}

// All events and wall times here are relative to the same historical instant.
// Removing the next event before sleeping catches cancelled gateway reads.
struct Replay {
    chat: FakeChat,
    start: Instant,
    fail_read: Option<&'static str>,
    events: Mutex<VecDeque<(u64, PortResult<Event>)>>,
}

impl Clock for Replay {
    fn now(&self) -> Timestamp {
        at(0) + SignedDuration::from_millis(self.start.elapsed().as_millis() as i64)
    }
}

#[async_trait]
impl Chat for Replay {
    async fn next_event(&self) -> PortResult<Option<Event>> {
        let next = self.events.lock().unwrap().pop_front();
        let Some((offset, event)) = next else {
            return Ok(None);
        };
        sleep_until(self.start + Duration::from_secs(offset)).await;
        self.chat.events.lock().unwrap().push_back(event);
        self.chat.next_event().await
    }
    async fn recent(&self, channel: &str, limit: usize) -> PortResult<Vec<Message>> {
        self.chat.recent(channel, limit).await
    }
    async fn after(&self, channel: &str, cursor: &str, limit: usize) -> PortResult<Vec<Message>> {
        if self.fail_read == Some("history") {
            return Err(PortError::Timeout);
        }
        self.chat.after(channel, cursor, limit).await
    }

    async fn message(&self, channel: &str, id: &str) -> PortResult<Option<Message>> {
        if self.fail_read == Some("question") {
            return Err(PortError::Denied);
        }
        self.chat.message(channel, id).await
    }
    async fn reply(
        &self,
        channel: &str,
        id: &str,
        content: &str,
        nonce: &str,
    ) -> PortResult<String> {
        self.chat.reply(channel, id, content, nonce).await
    }
    async fn find_reply(&self, channel: &str, id: &str, nonce: &str) -> PortResult<Option<String>> {
        self.chat.find_reply(channel, id, nonce).await
    }
    async fn download(&self, file: &Attachment, max: usize) -> PortResult<Vec<u8>> {
        self.chat.download(file, max).await
    }
}

#[derive(Default)]
struct Models {
    agent: FakeAgent,
    filter: FakeFilter,
    filter_delay: u64,
    agent_delay: u64,
    tickets: Mutex<Vec<Ticket>>,
    files: Mutex<Vec<(PathBuf, Vec<u8>)>>,
}

#[async_trait]
impl Filter for Models {
    async fn score(&self, burst: &Burst, recent: &[Message]) -> PortResult<f64> {
        if self.filter_delay > 0 {
            sleep(Duration::from_secs(self.filter_delay)).await;
        }
        self.filter.score(burst, recent).await
    }
}

#[async_trait]
impl Agent for Models {
    async fn run(&self, ticket: &Ticket, dir: &Path) -> PortResult<Verdict> {
        self.tickets.lock().unwrap().push(ticket.clone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            self.files.lock().unwrap().push((path, bytes));
        }
        if self.agent_delay > 0 {
            sleep(Duration::from_secs(self.agent_delay)).await;
        }
        self.agent.run(ticket, dir).await
    }
}

struct Case {
    cfg: Config,
    store: Store,
    replay: Replay,
    models: Models,
}

impl Case {
    fn new(events: Vec<(u64, Event)>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("knowledge")).unwrap();
        std::fs::write(dir.path().join("instructions.md"), "Help hikers.").unwrap();
        std::fs::write(
            dir.path().join("onlyifasked.toml"),
            include_str!("../src/cli/templates/onlyifasked.toml"),
        )
        .unwrap();
        let mut cfg = Config::load(dir.path()).unwrap();
        cfg.mode = Mode::Live;
        cfg.discord.guild = "10".into();
        cfg.discord.staff_roles = vec!["40".into()];
        cfg.channels.insert("default".into(), ChannelMode::Always);
        cfg.timing.burst_seconds = 2;
        cfg.timing.burst_max_seconds = 5;
        let mut queue = VecDeque::from([(
            0,
            Ok(Event::Ready {
                bot_id: "99".into(),
            }),
        )]);
        queue.extend(events.into_iter().map(|(time, event)| (time, Ok(event))));
        let models = Models::default();
        models
            .agent
            .0
            .lock()
            .unwrap()
            .extend((0..6).map(|_| Ok(answer())));
        Self {
            cfg,
            store: Store::memory().unwrap(),
            models,
            replay: Replay {
                start: Instant::now(),
                fail_read: None,
                chat: FakeChat::default(),
                events: Mutex::new(queue),
            },
        }
    }

    fn pipeline(&mut self) -> Pipeline<'_> {
        Pipeline::new(
            &self.cfg,
            &mut self.store,
            &self.replay,
            &self.models,
            &self.models,
            &self.replay,
        )
    }

    async fn run(&mut self) -> Vec<Decision> {
        let mut decisions = vec![];
        self.pipeline()
            .run(pending(), |d| decisions.push(d.clone()))
            .await
            .unwrap();
        assert_eq!(
            self.store.recent_decisions(100).unwrap().len(),
            decisions.len()
        );
        decisions
    }

    async fn expect(&mut self, reasons: &[&str]) {
        let decisions = self.run().await;
        assert_eq!(
            decisions
                .iter()
                .map(|d| d.reason.as_str())
                .collect::<Vec<_>>(),
            reasons
        );
        assert_eq!(
            self.replay.chat.sent.lock().unwrap().len(),
            reasons.iter().filter(|&&r| r == "sent").count()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn replay_uses_historical_offsets_caps_continuous_bursts_and_drains_at_eof() {
    let mut case = Case::new(
        (0..=6)
            .map(|i| (i, created(question(&i.to_string(), i as i64))))
            .collect(),
    );
    let decisions = case.run().await;
    assert_eq!(decisions.len(), 2);
    assert_eq!((&*decisions[0].message_id, decisions[0].at), ("4", at(5)));
    assert_eq!((&*decisions[1].message_id, decisions[1].at), ("6", at(9)));
    assert_eq!(
        case.models.tickets.lock().unwrap()[0].burst.messages.len(),
        5
    );
}

#[tokio::test(start_paused = true)]
async fn collecting_uses_latest_edit_and_removes_only_deleted_parts() {
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (1, created(question("b", 1))),
        (1, edited("a", 1)),
        (1, deleted("b")),
    ]);
    case.expect(&["sent"]).await;
    let tickets = case.models.tickets.lock().unwrap();
    assert_eq!(tickets[0].burst.messages.len(), 1);
    assert_eq!(
        tickets[0].burst.latest().content,
        "How do I rename a trail?"
    );
    assert_eq!(case.replay.chat.sent.lock().unwrap()[0].message_id, "a");
}

#[tokio::test(start_paused = true)]
async fn deleting_the_only_message_drops_the_burst() {
    Case::new(vec![(0, created(question("a", 0))), (1, deleted("a"))])
        .expect(&["deleted"])
        .await;
}

#[tokio::test(start_paused = true)]
async fn slow_filter_bounds_waiting_bursts_and_records_overflow() {
    let mut events = vec![(0, created(question("first", 0)))];
    for i in 0..65 {
        let mut m = question(&format!("q{i}"), 3);
        m.author_id = (i + 100).to_string();
        events.push((3, created(m)));
    }
    let mut case = Case::new(events);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models.filter_delay = 10;
    case.models
        .filter
        .0
        .lock()
        .unwrap()
        .extend((0..66).map(|_| Ok(0.0)));
    let decisions = case.run().await;
    assert_eq!(decisions.len(), 66);
    assert_eq!(decisions[0].reason, "burst_limit");
    assert_eq!(decisions[0].message_id, "q64");
    assert_eq!(decisions[0].outcome, Outcome::Silent);
    assert!(decisions[1..].iter().all(|d| d.reason == "below_threshold"));
}

#[tokio::test(start_paused = true)]
async fn deletions_and_staff_cancel_an_inflight_filter() {
    for (event, reason) in [(deleted("a"), "deleted"), (created(staff(3)), "staff")] {
        let mut case = Case::new(vec![(0, created(question("a", 0))), (3, event)]);
        // Any staff message in a thread belongs to that conversation.
        for (_, event) in case.replay.events.lock().unwrap().iter_mut() {
            if let Ok(Event::Created { message }) = event {
                message.parent_id = Some("21".into());
            }
        }
        case.cfg.channels.insert("20".into(), ChannelMode::Filter);
        case.models.filter_delay = 10;
        case.models.filter.0.lock().unwrap().push_back(Ok(1.0));
        let decisions = case.run().await;
        let d = decisions.iter().find(|d| d.message_id == "a").unwrap();
        assert_eq!((d.stage, &*d.reason, d.at), (Stage::Filter, reason, at(3)));
        assert_eq!(case.store.tickets_last_hour("30", at(10)).unwrap(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn an_edit_restarts_the_filter_and_the_agent_with_the_new_text() {
    for mode in [ChannelMode::Filter, ChannelMode::Always] {
        let mut case = Case::new(vec![(0, created(question("a", 0))), (3, edited("a", 3))]);
        case.cfg.channels.insert("20".into(), mode);
        case.models.filter_delay = 10;
        case.models.agent_delay = 10;
        case.models.filter.0.lock().unwrap().push_back(Ok(1.0));
        case.expect(&["sent"]).await;
        let tickets = case.models.tickets.lock().unwrap();
        assert_eq!(
            tickets.last().unwrap().burst.latest().content,
            "How do I rename a trail?"
        );
        assert_eq!(
            tickets.len(),
            if mode == ChannelMode::Filter { 1 } else { 2 }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn chatting_staff_postpone_questions_in_a_shared_channel() {
    let mut second = staff(100);
    second.id = "staff2".into();
    let mut case = Case::new(vec![
        (0, created(staff(0))),
        (10, created(question("a", 10))),
        (100, created(second)),
    ]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models.filter.0.lock().unwrap().push_back(Ok(1.0));
    let decisions = case.run().await;
    assert_eq!(decisions.last().unwrap().reason, "sent");
    assert_eq!(decisions.last().unwrap().at, at(220));
}

#[tokio::test(start_paused = true)]
async fn staff_who_help_the_asker_end_a_postponed_question() {
    let mut help = staff(20);
    help.id = "staff2".into();
    help.reply_to = Some("a".into());
    help.reply_to_author = Some("30".into());
    let mut case = Case::new(vec![
        (0, created(staff(0))),
        (10, created(question("a", 10))),
        (20, created(help)),
    ]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.expect(&["staff", "staff", "staff"]).await;
}

#[tokio::test(start_paused = true)]
async fn staff_can_ask_the_bot_directly() {
    let mut ask = staff(0);
    ask.mentions.push("99".into());
    let mut more = staff(1);
    more.id = "more".into();
    let mut case = Case::new(vec![(0, created(ask)), (1, created(more))]);
    case.expect(&["sent"]).await;
    assert_eq!(
        case.models.tickets.lock().unwrap()[0].burst.messages.len(),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn first_post_mode_ignores_the_discussion_below() {
    let mut first = question("20", 0);
    first.parent_id = Some("21".into());
    let mut later = question("b", 9);
    later.parent_id = Some("21".into());
    let mut case = Case::new(vec![(0, created(first)), (9, created(later))]);
    case.cfg
        .channels
        .insert("21".into(), ChannelMode::FirstPost);
    case.expect(&["sent", "not_first_post"]).await;
}

#[tokio::test(start_paused = true)]
async fn strict_first_post_keeps_even_direct_followups_out_of_the_opening_burst() {
    let mut first = question("20", 0);
    let mut mention = question("b", 1);
    let mut reply = question("c", 10);
    for m in [&mut first, &mut mention, &mut reply] {
        m.parent_id = Some("21".into());
    }
    mention.mentions.push("99".into());
    reply.reply_to_author = Some("99".into());
    let mut case = Case::new(vec![
        (0, created(first)),
        (1, created(mention)),
        (10, created(reply)),
    ]);
    case.cfg
        .channels
        .insert("21".into(), ChannelMode::FirstPostOnly);
    case.expect(&["not_first_post", "sent", "not_first_post"])
        .await;
    assert_eq!(
        case.models.tickets.lock().unwrap()[0].burst.messages.len(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn earlier_files_of_a_thread_fill_the_remaining_places() {
    let mut earlier = question("old", 0);
    earlier.author_id = "31".into();
    earlier.attachments = vec![file("log", "game.log", "text/plain")];
    let mut m = question("a", 5);
    m.attachments = vec![file("pic", "error.jpg", "image/jpeg")];
    for thread in [true, false] {
        let mut case = Case::new(vec![(5, created(m.clone()))]);
        let mut old = earlier.clone();
        if thread {
            old.parent_id = Some("21".into());
        }
        case.replay.chat.messages.lock().unwrap().push(old);
        case.replay.chat.downloads.lock().unwrap().extend([
            ("log".into(), b"logs".to_vec()),
            ("pic".into(), vec![255, 216, 255, 1]),
        ]);
        case.expect(&["sent"]).await;
        let ticket = &case.models.tickets.lock().unwrap()[0];
        let path = |m: &Message| m.attachments[0].file.clone();
        assert_eq!(
            path(ticket.burst.latest()).as_deref(),
            Some("attachments/0.jpg")
        );
        assert_eq!(
            path(&ticket.recent[0]).as_deref(),
            thread.then_some("attachments/1.txt")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn images_of_the_message_replied_to_are_saved_by_their_real_type() {
    let mut earlier = question("old", 0);
    earlier.author_id = "31".into();
    earlier.attachments = vec![file("pic", "error.png", "image/webp")];
    for reply in [true, false] {
        let mut m = question("a", 5);
        m.reply_to = reply.then(|| "old".into());
        let mut case = Case::new(vec![(5, created(m))]);
        let chat = &case.replay.chat;
        chat.messages.lock().unwrap().push(earlier.clone());
        chat.downloads
            .lock()
            .unwrap()
            .insert("pic".into(), b"\x89PNG\r\n\x1a\nimage".to_vec());
        case.expect(&["sent"]).await;
        let ticket = &case.models.tickets.lock().unwrap()[0];
        assert_eq!(
            ticket.recent[0].attachments[0].file.as_deref(),
            reply.then_some("attachments/0.png")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_better_answer_is_posted_after_a_member_replied_first() {
    let mut reply = question("c", 4);
    reply.author_id = "31".into();
    reply.reply_to = Some("a".into());
    reply.reply_to_author = Some("30".into());
    let mut case = Case::new(vec![(0, created(question("a", 0))), (4, created(reply))]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models
        .filter
        .0
        .lock()
        .unwrap()
        .extend([Ok(1.0), Ok(0.0)]);
    case.models.agent_delay = 5;
    let decisions = case.run().await;
    let answered = decisions.iter().find(|d| d.message_id == "a").unwrap();
    assert_eq!(answered.reason, "sent");
    let tickets = case.models.tickets.lock().unwrap();
    assert_eq!(tickets.len(), 2);
    assert_eq!(tickets[0].held_reply, None);
    assert_eq!(tickets[1].held_reply.as_deref(), Some("Which map?"));
}

#[tokio::test(start_paused = true)]
async fn staff_can_answer_while_agent_runs() {
    let mut case = Case::new(vec![(0, created(question("a", 0))), (3, created(staff(3)))]);
    case.models.agent_delay = 10;
    case.expect(&["staff", "staff"]).await;
    assert_eq!(case.models.tickets.lock().unwrap().len(), 1);
    assert_eq!(case.replay.now(), at(3));
}

#[tokio::test(start_paused = true)]
async fn deleting_the_question_stops_the_agent_and_erases_the_text() {
    let mut case = Case::new(vec![(0, created(question("a", 0))), (3, deleted("a"))]);
    case.models.agent_delay = 10;
    case.expect(&["deleted"]).await;
    assert_eq!(case.models.tickets.lock().unwrap().len(), 1);
    assert!(case.store.message("a").unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn deletes_and_staff_cancel_waiting_tickets() {
    for (event, reason) in [(deleted("a"), "deleted"), (created(staff(4)), "staff")] {
        let mut other = question("other", 0);
        other.channel_id = "21".into();
        let mut case = Case::new(vec![
            (0, created(other)),
            (1, created(question("a", 1))),
            (4, event),
        ]);
        case.models.agent_delay = 10;
        let decisions = case.run().await;
        let cancelled = decisions.iter().find(|d| d.message_id == "a").unwrap();
        assert_eq!(cancelled.reason, reason);
        assert_eq!(cancelled.stage, Stage::Queue);
        assert_eq!(case.models.tickets.lock().unwrap().len(), 1);
        assert_eq!(case.replay.chat.sent.lock().unwrap()[0].message_id, "other");
    }
}

#[tokio::test(start_paused = true)]
async fn talking_to_a_helper_ends_the_old_question_but_can_raise_a_new_one() {
    for delay in [1, 3] {
        let mut followup = question("b", delay);
        followup.reply_to = Some("helper".into());
        followup.reply_to_author = Some("31".into());
        let mut case = Case::new(vec![
            (0, created(question("a", 0))),
            (delay as u64, created(followup)),
        ]);
        case.models.agent_delay = 10;
        case.expect(if delay == 1 {
            &["sent"]
        } else {
            &["addressed_elsewhere", "sent"]
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn self_and_bot_replies_still_join_the_question() {
    for target in ["30", "99"] {
        let mut followup = question("b", 1);
        followup.reply_to_author = Some(target.into());
        let mut case = Case::new(vec![(0, created(question("a", 0))), (1, created(followup))]);
        case.expect(&["sent"]).await;
        assert_eq!(
            case.models.tickets.lock().unwrap()[0].burst.messages.len(),
            2
        );
    }
}

#[tokio::test(start_paused = true)]
async fn staff_addressing_someone_else_preserves_the_question() {
    for offset in [1, 3] {
        let mut m = staff(offset);
        m.mentions.push("31".into());
        let mut case = Case::new(vec![
            (0, created(question("a", 0))),
            (offset as u64, created(m)),
        ]);
        case.models.agent_delay = 5;
        case.expect(&["staff", "sent"]).await;
    }
}

#[tokio::test(start_paused = true)]
async fn direct_mention_bypasses_mute_and_filter() {
    let mut direct = question("c", 2);
    direct.mentions.push("99".into());
    let mut case = Case::new(vec![
        (0, created(staff(0))),
        (1, created(question("b", 1))),
        (2, created(direct)),
    ]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    let decisions = case.run().await;
    assert_eq!((&*decisions[1].reason, decisions[1].at), ("sent", at(4)));
}

#[tokio::test(start_paused = true)]
async fn threads_inherit_the_parent_unless_explicitly_configured() {
    let mut m = question("a", 0);
    m.parent_id = Some("21".into());
    let mut another = m.clone();
    another.channel_id = "22".into();
    another.id = "b".into();
    let mut case = Case::new(vec![(0, created(m)), (0, created(another))]);
    case.cfg.channels.insert("21".into(), ChannelMode::Off);
    case.cfg.channels.insert("22".into(), ChannelMode::Always);
    case.expect(&["off", "sent"]).await;
    assert_eq!(case.replay.chat.sent.lock().unwrap()[0].channel_id, "22");
}

#[tokio::test(start_paused = true)]
async fn deleting_a_thread_interrupts_work_and_purges_its_body() {
    let mut m = question("a", 0);
    m.parent_id = Some("21".into());
    let mut case = Case::new(vec![
        (0, created(m)),
        (
            3,
            Event::ChannelDeleted {
                channel_id: "20".into(),
            },
        ),
    ]);
    case.models.agent_delay = 10;
    case.expect(&["deleted"]).await;
    assert!(case.store.message("a").unwrap().is_none());
    assert!(case.replay.chat.messages.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn deleting_parent_purges_children_and_cancels_collecting_bursts() {
    let mut m = question("a", 0);
    m.parent_id = Some("21".into());
    let mut next = question("b", 3);
    next.parent_id = Some("21".into());
    let mut case = Case::new(vec![
        (0, created(m)),
        (3, created(next)),
        (
            4,
            Event::ChannelDeleted {
                channel_id: "21".into(),
            },
        ),
    ]);
    case.cfg.mode = Mode::DryRun;
    case.expect(&["dry_run", "deleted"]).await;
    assert!(case.store.message("a").unwrap().is_none());
    assert!(case.store.recent_decisions(2).unwrap()[1].verdict.is_none());
    assert!(case.replay.chat.messages.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn failed_and_rejected_filter_calls_consume_a_rolling_author_budget() {
    let mut case = Case::new(
        [0, 3, 6, 9, 12, 15, 3600]
            .into_iter()
            .map(|t| (t, created(question(&t.to_string(), t as i64))))
            .collect(),
    );
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.cfg.limits.tickets_per_user_per_hour = 1;
    case.models.filter.0.lock().unwrap().extend([
        Err(PortError::Timeout),
        Ok(0.0),
        Ok(0.0),
        Ok(0.0),
        Ok(0.0),
        Ok(1.0),
    ]);
    case.expect(&[
        "filter_timeout",
        "below_threshold",
        "below_threshold",
        "below_threshold",
        "below_threshold",
        "filter_user_limit",
        "sent",
    ])
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_crash_loses_unadmitted_bursts_but_keeps_the_filter_charge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interrupted.db");
    {
        let mut case = Case::new(vec![
            (0, created(question("scoring", 0))),
            (3, created(question("collecting", 3))),
        ]);
        case.store = Store::open(&path).unwrap();
        case.cfg.channels.insert("20".into(), ChannelMode::Filter);
        case.models.filter_delay = 10;
        // Drop the pipeline mid-call, without a shutdown event.
        assert!(
            tokio::time::timeout(
                Duration::from_secs(4),
                case.pipeline()
                    .run(pending(), |_| panic!("unexpected decision"))
            )
            .await
            .is_err()
        );
    }
    let mut restarted = Case::new(vec![(5, created(question("new", 5)))]);
    restarted.store = Store::open(&path).unwrap();
    restarted
        .cfg
        .channels
        .insert("20".into(), ChannelMode::Filter);
    restarted.cfg.limits.filter_calls_per_day = 1;
    restarted.models.filter.0.lock().unwrap().push_back(Ok(1.0));
    let decisions = restarted.run().await;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].message_id, "new");
    assert_eq!(decisions[0].reason, "filter_limit");
    assert_eq!(restarted.store.tickets_last_hour("30", at(10)).unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn community_filter_budget_survives_restart_and_expires_after_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("budget.db");
    for (time, author, reason) in [
        (0, "30", "below_threshold"),
        (86399, "31", "filter_limit"),
        (86400, "31", "below_threshold"),
    ] {
        let mut m = question(&time.to_string(), time);
        m.author_id = author.into();
        let mut case = Case::new(vec![(time as u64, created(m))]);
        case.store = Store::open(&path).unwrap();
        case.cfg.channels.insert("20".into(), ChannelMode::Filter);
        case.cfg.limits.filter_calls_per_day = 1;
        case.models.filter.0.lock().unwrap().push_back(Ok(0.0));
        let mut reasons = vec![];
        case.pipeline()
            .run(pending(), |d| reasons.push(d.reason.clone()))
            .await
            .unwrap();
        assert_eq!(reasons, [reason]);
    }
}

#[tokio::test(start_paused = true)]
async fn limits_are_charged_at_admission_and_attempt() {
    let mut other = question("c", 4);
    other.author_id = "31".into();
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (3, created(question("b", 3))),
        (4, created(other)),
    ]);
    case.cfg.limits.tickets_per_user_per_hour = 1;
    case.cfg.limits.agent_runs_per_day = 1;
    case.expect(&["sent", "user_limit", "agent_limit"]).await;
    assert_eq!(case.store.tickets_last_hour("31", at(10)).unwrap(), 1);
    assert_eq!(case.models.tickets.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn duplicate_creates_during_collection_execution_and_after_completion_are_inert() {
    let mut case = Case::new(
        [0, 1, 3, 7]
            .into_iter()
            .map(|s| (s, created(question("a", 0))))
            .collect(),
    );
    case.models.agent_delay = 3;
    case.expect(&["sent"]).await;
    assert_eq!(case.store.agent_runs_last_day(at(8)).unwrap(), 1);
    assert_eq!(case.store.tickets_last_hour("30", at(8)).unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn signal_preserves_waiting_tickets_for_restart() -> Result<()> {
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (3, created(question("b", 3))),
    ]);
    case.models.agent_delay = 20;
    case.pipeline()
        .run(sleep(Duration::from_secs(6)), |_| {})
        .await?;
    assert_eq!(case.store.state(2)?, Some(TicketState::Waiting));
    case.replay.events.lock().unwrap().push_back((
        6,
        Ok(Event::Ready {
            bot_id: "99".into(),
        }),
    ));
    case.models.agent_delay = 0;
    case.expect(&["sent", "sent"]).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn mention_mode_accepts_a_reply_to_the_bot() {
    let mut reply = question("b", 3);
    reply.reply_to = Some("old".into());
    reply.reply_to_author = Some("99".into());
    let mut case = Case::new(vec![(0, created(question("a", 0))), (3, created(reply))]);
    case.cfg.channels.insert("20".into(), ChannelMode::Mention);
    case.expect(&["not_mentioned", "sent"]).await;
}

#[tokio::test(start_paused = true)]
async fn gate_drops_unsupported_senders_and_empty_messages() {
    let mut events = vec![];
    for (i, key) in ["other", "own", "hook", "system", "bot", "blank", "staff"]
        .iter()
        .enumerate()
    {
        let mut m = question(key, i as i64);
        match *key {
            "other" => m.guild_id = "11".into(),
            "own" => m.author_id = "99".into(),
            "hook" => {
                m.bot = true;
                m.webhook = true;
            }
            "system" => m.system = true,
            "bot" => m.bot = true,
            "blank" => m.content = "  ".into(),
            _ => m.author_id = "33".into(),
        }
        events.push((i as u64, created(m)));
    }
    let mut case = Case::new(events);
    case.cfg.discord.staff_users.push("33".into());
    case.expect(&[
        "other_guild",
        "self",
        "webhook",
        "system",
        "bot",
        "empty",
        "staff",
    ])
    .await;
}

#[tokio::test(start_paused = true)]
async fn score_must_be_valid_and_at_least_the_threshold() {
    let mut case = Case::new(
        (0..4)
            .map(|i| (3 * i, created(question(&i.to_string(), (3 * i) as i64))))
            .collect(),
    );
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.cfg.filter.threshold = 0.6;
    case.models.filter.0.lock().unwrap().extend([
        Ok(0.59),
        Ok(0.6),
        Err(PortError::Timeout),
        Ok(f64::NAN),
    ]);
    case.expect(&[
        "below_threshold",
        "sent",
        "filter_timeout",
        "filter_invalid",
    ])
    .await;
    let scores: Vec<_> = case
        .store
        .recent_decisions(4)
        .unwrap()
        .into_iter()
        .map(|d| d.filter_score)
        .collect();
    assert_eq!(scores, [None, None, Some(0.6), Some(0.59)]);
}

#[tokio::test(start_paused = true)]
async fn gateway_loss_stops_inflight_work() {
    let mut case = Case::new(vec![(0, created(question("a", 0)))]);
    case.models.agent_delay = 20;
    case.replay
        .events
        .lock()
        .unwrap()
        .push_back((3, Err(PortError::Unavailable)));
    let mut decisions = vec![];
    let error = case
        .pipeline()
        .run(pending(), |d| decisions.push(d.clone()))
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast::<StreamError>().unwrap().0,
        PortError::Unavailable
    );
    assert!(
        decisions.is_empty(),
        "the interrupted ticket stays queued for reconnect"
    );
    assert_eq!(case.store.state(1).unwrap(), Some(TicketState::Waiting));
    assert!(case.replay.chat.sent.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn context_agent_and_post_failures_never_send() {
    for reason in ["context_error", "agent_timeout", "send_error"] {
        let mut case = Case::new(vec![(0, created(question("a", 0)))]);
        match reason {
            "context_error" => {
                *case.replay.chat.read_error.lock().unwrap() = Some(PortError::Denied)
            }
            "agent_timeout" => case
                .models
                .agent
                .0
                .lock()
                .unwrap()
                .push_front(Err(PortError::Timeout)),
            _ => *case.replay.chat.send_error.lock().unwrap() = Some(PortError::Timeout),
        }
        case.expect(&[reason]).await;
        assert!(case.store.pending_posts().unwrap().is_empty());
    }
}

fn file(id: &str, name: &str, mime: &str) -> Attachment {
    Attachment {
        id: id.into(),
        name: name.into(),
        url: "https://invalid.example".into(),
        size: 4,
        content_type: Some(mime.into()),
        file: None,
    }
}

#[tokio::test(start_paused = true)]
async fn generated_attachment_names_private_directory_count_limit_and_cleanup() {
    let mut m = question("a", 0);
    m.content.clear();
    m.attachments = vec![
        file("bad", "run.exe", "application/x-msdownload"),
        file("log", "../../run.log", "text/plain; charset=UTF-8"),
        file("pic", "../../pic.jpg", "image/jpeg"),
        file("extra", "extra.log", "text/plain"),
    ];
    let mut case = Case::new(vec![(0, created(m))]);
    case.cfg.limits.attachments_per_ticket = 2;
    case.replay.chat.downloads.lock().unwrap().extend([
        ("log".into(), b"logs".to_vec()),
        ("pic".into(), vec![255, 216, 255, 1]),
    ]);
    case.expect(&["sent"]).await;
    assert!(
        case.models.tickets.lock().unwrap()[0]
            .burst
            .latest()
            .attachments
            .iter()
            .all(|a| a.url.is_empty())
    );
    let mut files = case.models.files.lock().unwrap();
    files.sort();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].0.file_name().unwrap(), "0.txt");
    assert_eq!(files[0].1, b"logs");
    assert_eq!(files[1].0.file_name().unwrap(), "1.jpg");
    assert!(!files[0].0.parent().unwrap().exists());
}

#[tokio::test(start_paused = true)]
async fn attachment_mb_lets_larger_files_through() {
    let mut m = question("a", 0);
    let bytes = vec![b'x'; 5 << 20];
    let mut big = file("1", "big.log", "text/plain");
    big.size = bytes.len() as u64;
    m.attachments = vec![big];
    let mut case = Case::new(vec![(0, created(m))]);
    case.cfg.limits.attachment_mb = 5;
    let downloads = &case.replay.chat.downloads;
    downloads.lock().unwrap().insert("1".into(), bytes.clone());
    case.expect(&["sent"]).await;
    assert!(case.models.files.lock().unwrap()[0].1 == bytes);
}

#[tokio::test(start_paused = true)]
async fn bad_attachments_are_reported_while_good_files_reach_the_agent() {
    let mut m = question("a", 0);
    let mut big = file("1", "big.log", "text/plain");
    big.size = 5 * 1024 * 1024;
    m.attachments = vec![
        big,
        file("2", "gone.png", "image/png"),
        file("3", "fake.jpg", "image/jpeg"),
        file("4", "good.log", "text/plain"),
        file("5", "extra.log", "text/plain"),
        file("6", "binary.exe", "application/x-msdownload"),
    ];
    let mut case = Case::new(vec![(0, created(m))]);
    case.replay.chat.downloads.lock().unwrap().extend([
        ("3".into(), b"fake".to_vec()),
        ("4".into(), b"logs \xe9".to_vec()),
    ]);
    case.expect(&["sent"]).await;
    let ticket = serde_json::to_value(&case.models.tickets.lock().unwrap()[0]).unwrap();
    assert_eq!(
        ticket["missing_attachments"],
        json!([
            {"id":"1","name":"big.log","reason":"too_large"},
            {"id":"2","name":"gone.png","reason":"download_failed"},
            {"id":"3","name":"fake.jpg","reason":"invalid_content"},
            {"id":"5","name":"extra.log","reason":"limit"},
            {"id":"6","name":"binary.exe","reason":"unsupported"},
        ])
    );
    assert!(!ticket.to_string().contains("https://"));
    let files = case.models.files.lock().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1, "logs \u{fffd}".as_bytes());
}

#[tokio::test(start_paused = true)]
async fn reply_arriving_during_channel_gap_is_detected_by_final_read() {
    let mut reply = question("c", 6);
    reply.author_id = "31".into();
    reply.reply_to = Some("b".into());
    reply.mentions.push("30".into());
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (3, created(question("b", 3))),
        (6, created(reply)),
    ]);
    case.cfg.timing.channel_gap_seconds = 10;
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models
        .filter
        .0
        .lock()
        .unwrap()
        .extend([Ok(1.0), Ok(1.0), Ok(0.0)]);
    let mut silent = answer();
    silent.action = Action::Silent;
    silent.reply = None;
    *case.models.agent.0.lock().unwrap() = [Ok(answer()), Ok(answer()), Ok(silent)].into();
    let decisions = case.run().await;
    assert_eq!(decisions.len(), 3);
    assert_eq!(decisions[2].reason, "agent_silent");
    assert_eq!(decisions[2].at, at(12));
    assert_eq!(case.replay.chat.sent.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn retention_runs_daily_even_on_an_idle_gateway() {
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (173_000, created(question("b", 173_000))),
    ]);
    case.cfg.limits.retention_days = 1;
    let mut seen = vec![];
    case.pipeline()
        .run(pending(), |d| seen.push(d.message_id.clone()))
        .await
        .unwrap();
    assert_eq!(seen, ["a", "b"]);
    assert!(case.store.message("a").unwrap().is_none());
    assert_eq!(case.store.recent_decisions(10).unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn dry_run_observer_sees_text_but_serialized_decision_does_not() {
    let mut case = Case::new(vec![(0, created(question("a", 0)))]);
    case.cfg.mode = Mode::DryRun;
    let decisions = case.run().await;
    assert_eq!(decisions[0].outcome, Outcome::DryRun);
    assert_eq!(
        decisions[0].verdict.as_ref().unwrap().reply.as_deref(),
        Some("Which map?")
    );
    let json = serde_json::to_string(&decisions[0]).unwrap();
    assert!(!json.contains("map") && !json.contains("private"));
    assert!(case.replay.chat.sent.lock().unwrap().is_empty());
    assert!(case.store.post(1).unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn removing_the_mention_during_a_mute_cannot_bypass_it() {
    let mut m = question("a", 1);
    m.mentions.push("99".into());
    let mut case = Case::new(vec![
        (0, created(staff(0))),
        (1, created(m)),
        (2, edited("a", 2)),
    ]);
    let decisions = case.run().await;
    assert_eq!(decisions[1].at, at(120));
}

#[tokio::test(start_paused = true)]
async fn a_mention_after_staff_in_the_same_timestamp_is_directed_to_the_bot() {
    let mut m = question("a", 0);
    m.mentions.push("99".into());
    let mut case = Case::new(vec![(0, created(staff(0))), (0, created(m))]);
    case.expect(&["staff", "sent"]).await;
}

#[tokio::test(start_paused = true)]
async fn restart_respects_a_channel_turned_off_while_stopped() {
    let mut case = Case::new(vec![]);
    let m = question("a", 0);
    case.store
        .enqueue(
            &Burst {
                messages: vec![m.clone()],
            },
            &[],
            at(0),
            1,
        )
        .unwrap();
    case.replay.chat.messages.lock().unwrap().push(m);
    case.cfg.channels.insert("20".into(), ChannelMode::Off);
    case.expect(&["off"]).await;
    assert!(case.models.tickets.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn deleted_context_is_not_kept_with_the_question() {
    let mut m = question("b", 1);
    m.author_id = "31".into();
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (1, created(m)),
        (3, deleted("b")),
    ]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models.filter_delay = 3;
    case.models.filter.0.lock().unwrap().push_back(Ok(1.0));
    case.expect(&["deleted", "sent"]).await;
    assert!(case.models.tickets.lock().unwrap()[0].recent.is_empty());
    assert!(case.store.message("b").unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn replaying_the_first_part_of_a_rejected_burst_cannot_start_another_one() {
    let mut case = Case::new(vec![
        (0, created(question("a", 0))),
        (1, created(question("b", 1))),
        (4, created(question("a", 0))),
    ]);
    case.cfg.channels.insert("20".into(), ChannelMode::Filter);
    case.models
        .filter
        .0
        .lock()
        .unwrap()
        .extend([Ok(0.0), Ok(1.0)]);
    case.expect(&["below_threshold"]).await;
}

#[tokio::test(start_paused = true)]
async fn failed_question_lookup_or_failed_final_history_read_stops_delivery() {
    for fail in ["question", "history"] {
        let mut case = Case::new(vec![(0, created(question("a", 0)))]);
        case.replay.fail_read = Some(fail);
        case.expect(&["read_error"]).await;
        assert!(case.store.post(1).unwrap().is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn model_failures_record_only_stage_and_category() {
    for (error, filter, agent) in [
        (PortError::Timeout, "filter_timeout", "agent_timeout"),
        (PortError::Denied, "filter_denied", "agent_denied"),
        (
            PortError::Unavailable,
            "filter_unavailable",
            "agent_unavailable",
        ),
        (PortError::Invalid, "filter_invalid", "agent_invalid"),
        (PortError::UnsafeLink, "filter_invalid", "agent_unsafe_link"),
        (PortError::TooLarge, "filter_too_large", "agent_too_large"),
    ] {
        let mut case = Case::new(vec![
            (0, created(question("a", 0))),
            (4, created(question("b", 4))),
        ]);
        case.cfg.channels.insert("20".into(), ChannelMode::Filter);
        case.models
            .filter
            .0
            .lock()
            .unwrap()
            .extend([Err(error), Ok(1.0)]);
        case.models.agent.0.lock().unwrap().push_front(Err(error));
        case.expect(&[filter, agent]).await;
    }
}

#[tokio::test(start_paused = true)]
async fn live_question_reason_stays_in_the_store_until_deletion() {
    let mut case = Case::new(vec![(0, created(question("a", 0)))]);
    let seen = case.run().await;
    assert!(seen[0].verdict.is_none());
    let saved = case.store.recent_decisions(1).unwrap();
    assert_eq!(saved[0].outcome, Outcome::Sent);
    assert_eq!(saved[0].verdict.as_ref().unwrap().reason, "private");
    case.store.delete_message("a", at(3)).unwrap();
    assert!(case.store.recent_decisions(1).unwrap()[0].verdict.is_none());
}
