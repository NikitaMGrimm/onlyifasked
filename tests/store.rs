use std::process::Command;

use anyhow::Result;
use jiff::Timestamp;
use onlyifasked::config::Config;
use onlyifasked::domain::{Action, Burst, Decision, Message, Outcome, Stage, Verdict};
use onlyifasked::store::{Store, TicketState};
use serde_json::json;
use tempfile::tempdir;

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + seconds).unwrap()
}

fn question(id: &str) -> Message {
    serde_json::from_value(json!({
        "id":id, "guild_id":"10", "channel_id":"20", "author_id":"30",
        "timestamp":at(0), "content":"Where did my garden walk go?"
    }))
    .unwrap()
}

fn burst(id: &str) -> Burst {
    Burst {
        messages: vec![question(id)],
    }
}

fn dry_run(ticket: i64) -> Decision {
    Decision {
        at: at(1),
        channel_id: "20".into(),
        message_id: "40".into(),
        ticket_id: Some(ticket),
        filter_score: None,
        stage: Stage::Delivery,
        outcome: Outcome::DryRun,
        reason: "dry_run".into(),
        verdict: Some(Verdict {
            action: Action::Ask,
            reply: Some("Which walk?".into()),
            sources: vec![],
            reason: "private reason".into(),
        }),
    }
}

#[cfg(unix)]
#[test]
fn a_linked_parent_directory_works_for_both_store_connections() -> Result<()> {
    use std::os::unix::fs::symlink;

    let dir = tempdir()?;
    let alias = dir.path().join("alias");
    symlink(dir.path(), &alias)?;
    let path = alias.join("queue.db");
    let mut store = Store::open(&path)?;
    store.enqueue(&burst("40"), &[], at(0), 1)?;
    assert_eq!(Store::read_only(&path)?.tickets_last_hour("30", at(1))?, 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn store_rejects_links_to_the_database_or_its_sidecars() -> Result<()> {
    use std::os::unix::fs::symlink;

    for suffix in ["", "-wal", "-shm", "-journal"] {
        let dir = tempdir()?;
        let path = dir.path().join("queue.db");
        let target = dir.path().join("other.db");
        drop(Store::open(&target)?);
        if !suffix.is_empty() {
            drop(Store::open(&path)?);
        }
        symlink(&target, dir.path().join(format!("queue.db{suffix}")))?;
        assert!(Store::open(&path).is_err());
        assert!(Store::read_only(&path).is_err());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn restricting_a_read_only_database_keeps_it_read_only() -> Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let path = dir.path().join("readonly.db");
    drop(Store::open(&path)?);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
    let _reader = Store::read_only(&path)?;
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o400);
    Ok(())
}

#[cfg(unix)]
#[test]
fn database_and_sidecars_are_owner_only_on_creation_and_reopen() -> Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let path = dir.path().join("private.db");
    let mut store = Store::open(&path)?;
    store.enqueue(&burst("40"), &[], at(0), 1)?;
    let files = [
        &path,
        &dir.path().join("private.db-wal"),
        &dir.path().join("private.db-shm"),
    ];
    for file in files {
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        fs::set_permissions(file, fs::Permissions::from_mode(0o644))?;
    }
    let _other = Store::open(&path)?;
    for file in files {
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}

#[test]
fn claims_are_exclusive_and_keep_the_burst_in_order() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("queue.db");
    let mut store = Store::open(&path)?;
    let mut other = Store::open(&path)?;
    let first = store.enqueue(
        &Burst {
            messages: vec![question("41"), question("40")],
        },
        &[question("39")],
        at(0),
        2,
    )?;
    let second = store.enqueue(&burst("42"), &[], at(0), 2)?;
    let claimed = other.claim_next()?.unwrap();
    assert_eq!(Some(claimed.id), first);
    assert_eq!(claimed.burst.messages[0].id, "41");
    assert_eq!(claimed.burst.latest().id, "40");
    assert_eq!(claimed.recent[0].id, "39");
    assert_eq!(Some(store.claim_next()?.unwrap().id), second);
    assert!(other.claim_next()?.is_none());
    Ok(())
}

#[test]
fn interrupted_ticket_retries_once_then_records_silence() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("queue.db");
    let mut store = Store::open(&path)?;
    let id = store.enqueue(&burst("40"), &[], at(0), 1)?.unwrap();
    store.claim_next()?;
    drop(store);
    let mut store = Store::open(&path)?;
    store.recover(at(1))?;
    assert_eq!(store.claim_next()?.unwrap().id, id);
    drop(store);
    let mut store = Store::open(&path)?;
    store.recover(at(2))?;
    assert!(store.claim_next()?.is_none());
    let decisions = store.recent_decisions(5)?;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].outcome, Outcome::Silent);
    assert_eq!(decisions[0].reason, "interrupted");
    Ok(())
}

#[test]
fn uncertain_send_survives_restart_without_a_second_send() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("queue.db");
    let mut store = Store::open(&path)?;
    let id = store.enqueue(&burst("40"), &[], at(0), 2)?.unwrap();
    assert!(!store.begin_post(id, "n1", at(0))?);
    store.claim_next()?;
    assert!(store.begin_post(id, "n1", at(1))?);
    drop(store);

    let mut store = Store::open(&path)?;
    store.recover(at(2))?;
    let posts = store.pending_posts()?;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].message_id, "40");
    assert_eq!(posts[0].nonce, "n1");
    assert!(store.claim_next()?.is_none());
    assert!(!store.begin_post(id, "n2", at(2))?);
    store.mark_sent(id, "50", at(3))?;
    assert_eq!(store.state(id)?, Some(TicketState::Done));
    assert!(store.pending_posts()?.is_empty());
    assert_eq!(store.post(id)?.unwrap().sent_id.as_deref(), Some("50"));
    assert_eq!(store.last_post_at("20")?, Some(at(3)));
    assert_eq!(store.recent_decisions(1)?[0].outcome, Outcome::Sent);
    assert_eq!(store.enqueue(&burst("40"), &[], at(5), 2)?, None);
    Ok(())
}

#[test]
fn limits_use_rolling_windows_without_charging_duplicates_or_refusals() -> Result<()> {
    let mut store = Store::memory()?;
    assert!(store.enqueue(&burst("40"), &[], at(0), 1)?.is_some());
    assert!(store.enqueue(&burst("40"), &[], at(1), 2)?.is_none());
    assert!(store.enqueue(&burst("41"), &[], at(3599), 1)?.is_none());
    assert_eq!(store.tickets_last_hour("30", at(3599))?, 1);
    assert_eq!(store.tickets_last_hour("31", at(3599))?, 0);
    assert!(store.enqueue(&burst("41"), &[], at(3600), 1)?.is_some());
    assert!(store.try_agent_run(at(0), 1)?);
    assert!(!store.try_agent_run(at(86_399), 1)?);
    assert_eq!(store.agent_runs_last_day(at(86_399))?, 1);
    assert!(store.try_agent_run(at(86_400), 1)?);
    Ok(())
}

#[test]
fn deleting_context_erases_private_verdict_and_cancels_other_affected_work() -> Result<()> {
    let mut store = Store::memory()?;
    let id = store
        .enqueue(&burst("40"), &[question("39")], at(0), 2)?
        .unwrap();
    store.claim_next()?;
    store.record(&dry_run(id))?;
    assert_eq!(
        store.recent_decisions(1)?[0]
            .verdict
            .as_ref()
            .unwrap()
            .reply
            .as_deref(),
        Some("Which walk?")
    );
    store.enqueue(&burst("39"), &[], at(2), 2)?;
    store.delete_message("39", at(3))?;
    assert!(store.message("39")?.is_none());
    assert!(store.message("40")?.is_some());
    assert!(store.claim_next()?.is_none());
    let decisions = store.recent_decisions(2)?;
    assert_eq!(decisions[0].reason, "deleted");
    assert!(decisions[1].verdict.is_none());
    Ok(())
}

#[test]
fn an_edited_question_starts_over_a_limited_number_of_times() -> Result<()> {
    let mut store = Store::memory()?;
    let id = store.enqueue(&burst("40"), &[], at(0), 1)?.unwrap();
    let mut message = question("40");
    for text in ["Which wlak?", "Which walk?"] {
        store.claim_next()?;
        message.content = text.into();
        store.save_message(&message, at(1))?;
        assert!(!store.begin_post(id, "n1", at(2))?);
        assert!(!store.record(&dry_run(id))?);
    }
    let ticket = store.claim_next()?.unwrap();
    assert_eq!(ticket.burst.latest().content, "Which walk?");
    message.content = "Found it".into();
    store.save_message(&message, at(3))?;
    assert_eq!(store.recent_decisions(1)?[0].reason, "edited");
    Ok(())
}

#[test]
fn staff_cancellation_leaves_other_channels_alone() -> Result<()> {
    let mut store = Store::memory()?;
    store.enqueue(&burst("40"), &[], at(0), 2)?;
    let mut other = burst("41");
    other.messages[0].channel_id = "21".into();
    let id = store.enqueue(&other, &[], at(1), 2)?;
    assert_eq!(store.cancel_waiting("20", at(2))?, 1);
    assert_eq!(store.recent_decisions(1)?[0].reason, "staff");
    assert_eq!(Some(store.claim_next()?.unwrap().id), id);
    Ok(())
}

#[test]
fn retention_expires_posts_tickets_bodies_and_decisions_together() -> Result<()> {
    let mut store = Store::memory()?;
    let id = store.enqueue(&burst("40"), &[], at(0), 1)?.unwrap();
    store.claim_next()?;
    store.begin_post(id, "n1", at(1))?;
    store.mark_sent(id, "50", at(2))?;
    let mut new = question("41");
    new.timestamp = at(100);
    store.save_message(&new, at(100))?;
    store.prune(at(86_500), 1)?;
    assert!(store.post(id)?.is_none());
    assert!(store.state(id)?.is_none());
    assert!(store.message("40")?.is_none());
    assert!(store.message("41")?.is_some());
    assert!(store.recent_decisions(1)?.is_empty());
    Ok(())
}

#[test]
fn log_omits_private_text_and_does_not_restart_a_ticket() -> Result<()> {
    let dir = tempdir()?;
    let run = |cmd: &str| {
        Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
            .env_clear()
            .arg(cmd)
            .arg(dir.path())
            .output()
    };
    assert!(run("init")?.status.success());
    let mut store = Store::open(Config::load(dir.path())?.database)?;
    let id = store.enqueue(&burst("40"), &[], at(0), 2)?.unwrap();
    store.claim_next()?;
    store.record(&dry_run(id))?;
    let next = store.enqueue(&burst("41"), &[], at(2), 2)?.unwrap();
    store.claim_next()?;
    let result = run("log")?;
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout)?;
    assert!(text.contains("would ask a clarifying question"));
    assert!(!text.contains("walk"));
    assert!(!text.contains("private reason"));
    assert_eq!(store.state(next)?, Some(TicketState::Running));
    let mut answer = dry_run(next);
    answer.message_id = "41".into();
    answer.verdict = Some(Verdict {
        action: Action::Answer,
        reply: Some("Secret draft".into()),
        sources: vec!["knowledge/faq.md".into()],
        reason: "private".into(),
    });
    store.record(&answer)?;
    for flag in ["--json", "--limit=2"] {
        let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
            .args(["log", flag])
            .arg(dir.path())
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        assert!(text.contains("would reply, from knowledge/faq.md"));
        assert!(!text.contains("walk") && !text.contains("Secret draft"));
    }
    Ok(())
}

#[test]
fn duplicate_events_cannot_reopen_a_decision_or_preempt_a_ticket() -> Result<()> {
    let mut store = Store::memory()?;
    let denied = Decision::silent(&question("39"), at(0), Stage::Gate, "staff");
    assert!(store.record(&denied)?);
    assert!(store.enqueue(&burst("39"), &[], at(1), 1)?.is_none());
    let id = store.enqueue(&burst("40"), &[], at(1), 1)?.unwrap();
    let duplicate = Decision::silent(&question("40"), at(2), Stage::Gate, "limit");
    assert!(!store.record(&duplicate)?);
    store.claim_next()?;
    assert!(store.record(&dry_run(id))?);
    assert_eq!(store.recent_decisions(1)?[0].outcome, Outcome::DryRun);
    Ok(())
}

#[test]
fn reopening_the_initial_schema_preserves_waiting_work() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("old.db");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(include_str!("../src/schema.sql"))?;
    db.execute(
        "INSERT INTO messages VALUES('40',?,?)",
        rusqlite::params![
            at(0).as_millisecond(),
            serde_json::to_string(&question("40"))?
        ],
    )?;
    db.execute(
        "INSERT INTO tickets(channel_id,message_id,created) VALUES('20','40',?)",
        [at(0).as_millisecond()],
    )?;
    db.execute("INSERT INTO ticket_messages VALUES(1,'40',0,0)", [])?;
    drop(db);
    let mut store = Store::open(&path)?;
    assert_eq!(store.claim_next()?.unwrap().burst.latest().id, "40");
    store.delete_message("40", at(1))?;
    assert_eq!(
        Store::read_only(&path)?.recent_decisions(1)?[0].reason,
        "deleted"
    );
    Ok(())
}

#[test]
fn log_requires_replies_for_private_reasons_and_forgets_deleted_context() -> Result<()> {
    let dir = tempdir()?;
    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
            .args(args)
            .arg(dir.path())
            .output()?;
        assert!(output.status.success());
        Ok(String::from_utf8(output.stdout)?)
    };
    run(&["init"])?;
    let mut store = Store::open(Config::load(dir.path())?.database)?;
    let ask = store
        .enqueue(&burst("40"), &[question("39")], at(0), 2)?
        .unwrap();
    store.claim_next()?;
    store.record(&dry_run(ask))?;
    let id = store
        .enqueue(&burst("41"), &[question("39")], at(0), 2)?
        .unwrap();
    store.claim_next()?;
    let mut silent = Decision::silent(&question("41"), at(2), Stage::Agent, "agent_silent");
    silent.ticket_id = Some(id);
    silent.verdict = Some(Verdict {
        action: Action::Silent,
        reply: None,
        sources: vec![],
        reason: "\u{1b}[31mNo guide\u{1b}[0m\n\u{202e}".into(),
    });
    store.record(&silent)?;
    for flag in ["--json", "--limit=2"] {
        let public = run(&["log", flag])?;
        assert!(!public.contains("No guide") && !public.contains("private reason"));
        let private = run(&["log", flag, "--replies"])?;
        assert!(!private.contains(['\u{1b}', '\u{202e}']));
        if flag == "--json" {
            let rows = private
                .lines()
                .map(serde_json::from_str::<serde_json::Value>)
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(rows[0]["private_reason"], "No guide");
            assert_eq!(rows[1]["private_reason"], "private reason");
        } else {
            assert!(private.contains("Private reason: No guide"));
            assert!(private.contains("Private reason: private reason"));
        }
    }
    store.delete_message("39", at(3))?;
    let cleared = run(&["log", "--json", "--replies"])?;
    assert!(!cleared.contains("private_reason") && !cleared.contains("Which walk?"));
    Ok(())
}

#[test]
fn log_keeps_full_score_precision_in_text_and_json() -> Result<()> {
    let dir = tempdir()?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
            .args(args)
            .arg(dir.path())
            .output()
    };
    assert!(run(&["init"])?.status.success());
    let mut store = Store::open(Config::load(dir.path())?.database)?;
    let mut decision = Decision::silent(&question("1"), at(0), Stage::Filter, "below_threshold");
    decision.filter_score = Some(0.5999);
    store.record(&decision)?;
    let unscored = Decision::silent(&question("2"), at(1), Stage::Filter, "filter_timeout");
    store.record(&unscored)?;
    let text = String::from_utf8(run(&["log"])?.stdout)?;
    assert!(text.contains("needing an answer (0.5999)"));
    let json = String::from_utf8(run(&["log", "--json"])?.stdout)?;
    let rows = json
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(rows[0].get("filter_score").is_none());
    assert_eq!(rows[1]["filter_score"], 0.5999);
    Ok(())
}

#[cfg(target_os = "linux")]
fn assert_store_locks(read_only: bool) -> Result<()> {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempdir()?;
    let path = dir.path().join("live.db");
    let mut writer = Store::open(&path)?;
    writer.enqueue(&burst("40"), &[], at(0), 1)?;
    let files = [&path, &dir.path().join("live.db-shm")];
    let pid = std::process::id().to_string();
    let locked = || -> Result<Vec<bool>> {
        let locks = fs::read_to_string("/proc/locks")?;
        files
            .iter()
            .map(|file| {
                let inode = format!(":{}", file.metadata()?.ino());
                Ok(locks.lines().any(|line| {
                    let mut fields = line.split_whitespace();
                    fields.nth(3) == Some("READ")
                        && fields.next() == Some(&pid)
                        && fields.next().is_some_and(|key| key.ends_with(&inode))
                }))
            })
            .collect()
    };
    assert_eq!(locked()?, [true, true]);
    for file in files {
        fs::set_permissions(file, fs::Permissions::from_mode(0o644))?;
    }
    let second = if read_only {
        Store::read_only(&path)?
    } else {
        Store::open(&path)?
    };
    assert_eq!(second.tickets_last_hour("30", at(1))?, 1);
    drop(second);
    assert_eq!(locked()?, [true, true]);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn reading_while_live_keeps_both_sqlite_locks() -> Result<()> {
    assert_store_locks(true)
}

#[cfg(target_os = "linux")]
#[test]
fn opening_a_second_writer_keeps_both_sqlite_locks() -> Result<()> {
    assert_store_locks(false)
}
