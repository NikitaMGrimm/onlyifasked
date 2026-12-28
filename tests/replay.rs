mod common;

use std::process::Command;

#[test]
fn demo_replay_uses_display_names_and_prints_the_draft() {
    let root = env!("CARGO_MANIFEST_DIR");
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .args([
            "replay",
            "examples/demo/conversation.jsonl",
            "examples/demo",
            "--script",
            "examples/demo/script.jsonl",
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("#help"));
    assert!(text.contains("→ answer, from knowledge/faq.md"));
    assert!(text.contains("· silent: no support question"));
    assert!(!text.contains("(0.04)") && !text.contains("(0.99)"));
    assert!(text.contains("· staff"));
    assert!(text.ends_with("4 messages: 1 answer, 3 silent. Nothing was posted.\n"));
    assert!(!text.contains('\u{1b}'));
    let lines: Vec<_> = text.lines().collect();
    let i = lines
        .iter()
        .position(|line| line.contains("robin"))
        .unwrap();
    let column = lines[i].find("How do I").unwrap();
    assert_eq!(lines[i + 1].find('→'), Some(column));
    assert_eq!(lines[i + 2].find("Open the walk"), Some(column + 2));
    assert!(lines[i + 3].is_empty());
    assert!(text.contains("How do I save a walk as Markdown?"));
    assert!(text.lines().all(|line| line.chars().count() <= 80));
    assert!(text.contains("Open the walk, select Share, then Save as Markdown."));
    assert!(text.contains("robin"));
}

#[test]
fn replay_scores_include_both_sides_of_the_threshold_and_skip_unscored_messages() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("scores.jsonl");
    std::fs::write(
        &script,
        r#"{"filter":0.5999}
{"filter":0.6}
{"agent":{"action":"answer","reply":"Use Share.","sources":["knowledge/faq.md"],"reason":"FAQ"}}
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .args([
            "replay",
            "examples/demo/conversation.jsonl",
            "examples/demo",
            "--script",
        ])
        .arg(script)
        .arg("--scores")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("· silent: no support question (0.5999)"));
    assert!(text.contains("→ answer, from knowledge/faq.md (0.6)"));
    assert_eq!(text.matches('(').count(), 2);
}

#[test]
fn replay_identifies_a_member_reply_and_keeps_the_exchange_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.jsonl");
    let script = dir.path().join("script.jsonl");
    std::fs::write(&input, r#"{"type":"ready","bot_id":"100000000000000004"}
{"type":"created","message":{"id":"300000000000000005","guild_id":"100000000000000001","channel_id":"100000000000000003","author_id":"200000000000000005","timestamp":"2026-04-15T10:01:30Z","content":"Where do the photos go when I export a walk?","channel_name":"help","author_name":"lee"}}
{"type":"created","message":{"id":"300000000000000006","guild_id":"100000000000000001","channel_id":"100000000000000003","author_id":"200000000000000001","timestamp":"2026-04-15T10:01:35Z","content":"In a folder beside the Markdown file.","channel_name":"help","author_name":"sam","reply_to":"300000000000000005","reply_to_author":"200000000000000005"}}
"#).unwrap();
    std::fs::write(
        &script,
        r#"{"filter":0.97}
{"agent":{"action":"silent","reason":"sam already explained it"}}
{"filter":0.02}
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .arg("replay")
        .arg(input)
        .args(["examples/demo", "--script"])
        .arg(script)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("sam already explained it"));
    assert!(text.contains("· silent: no support question"));
    assert!(text.find("Where do the photos").unwrap() < text.find("In a folder beside").unwrap());
}

#[test]
fn replay_strips_terminal_escape_sequences_from_model_text() {
    let root = env!("CARGO_MANIFEST_DIR");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("script.jsonl"), r#"{"filter":0.99}
{"agent":{"action":"answer","reply":"\u001b[31mSafe\u001b[0m","sources":["knowledge/faq.md"],"reason":"ok"}}
"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .args([
            "replay",
            &format!("{root}/examples/demo/conversation.jsonl"),
            "examples/demo",
            "--script",
            &format!("{}/script.jsonl", dir.path().display()),
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains('\u{1b}'));
    assert!(text.contains("Safe"));
}

#[test]
fn replay_trims_untrusted_first_lines_and_marks_questions() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.jsonl");
    let script = dir.path().join("script.jsonl");
    let message = serde_json::json!({"type":"created","message":{
        "id":"1","author_id":"2","channel_id":"100000000000000003","guild_id":"100000000000000001",
        "timestamp":"2026-04-15T10:00:00Z","content":format!("\u{1b}[31mHelp\u{1b}[0m {}\nsecond line", "🌿".repeat(200))
    }});
    std::fs::write(
        &input,
        format!("{{\"type\":\"ready\",\"bot_id\":\"3\"}}\n{message}\n"),
    )
    .unwrap();
    std::fs::write(
        &script,
        r#"{"filter":0.99}
{"agent":{"action":"ask","reply":"Which trail?","reason":"unclear"}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .arg("replay")
        .arg(input)
        .arg("examples/demo")
        .arg("--script")
        .arg(script)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Help 🌿") && text.contains('…'));
    assert!(!text.contains("second line") && !text.contains('\u{1b}'));
    assert!(text.contains("→ question"));
    assert!(text.contains("1 message: 1 question. Nothing was posted."));
    assert!(text.contains("Private reason: unclear"));
    assert!(text.lines().all(|line| line.chars().count() <= 90));
}

#[test]
fn replay_includes_a_sanitized_private_reason_for_silence() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.jsonl");
    std::fs::write(
        &script,
        r#"{"filter":0.99}
{"agent":{"action":"silent","reason":"\u001b[31mNo guide\u001b[0m\u202e"}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .args([
            "replay",
            "examples/demo/conversation.jsonl",
            "examples/demo",
            "--script",
        ])
        .arg(script)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Private reason: No guide"));
    assert!(!text.contains(['\u{1b}', '\u{202e}']));
}

#[test]
fn deletion_before_replay_finishes_removes_the_preview_and_private_reason() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.jsonl");
    let script = dir.path().join("script.jsonl");
    std::fs::write(&input, r#"{"type":"ready","bot_id":"9"}
{"type":"created","message":{"id":"1","author_id":"2","channel_id":"100000000000000003","guild_id":"100000000000000001","timestamp":"2026-04-15T10:00:00Z","content":"Private question"}}
{"type":"created","message":{"id":"2","author_id":"3","channel_id":"100000000000000003","guild_id":"100000000000000001","timestamp":"2026-04-15T10:01:00Z","content":"Checking.","bot":true}}
{"type":"deleted","channel_id":"100000000000000003","message_id":"1"}"#).unwrap();
    std::fs::write(
        &script,
        r#"{"filter":0.99}
{"agent":{"action":"silent","reason":"Private explanation"}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .arg("replay")
        .arg(input)
        .args(["examples/demo", "--script"])
        .arg(script)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("the agent chose silence"));
    assert!(!text.contains("Private"));
}

#[test]
fn replay_wraps_indented_drafts_without_dropping_words_or_wide_characters() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.jsonl");
    let reply = format!("{}{}", "Export the walk. ".repeat(10), "樹".repeat(75));
    let answer = serde_json::json!({"agent":{"action":"answer","reply":reply,"sources":["knowledge/faq.md"],"reason":"ok"}});
    std::fs::write(&script, format!("{{\"filter\":1}}\n{answer}")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .args([
            "replay",
            "examples/demo/conversation.jsonl",
            "examples/demo",
            "--script",
        ])
        .arg(script)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches('樹').count(), 75);
    assert_eq!(text.matches("Export").count(), 10);
    for line in text
        .lines()
        .filter(|l| l.contains("Export") || l.contains('樹'))
    {
        assert!(line.starts_with("    "));
        assert!(
            line.chars().count() + line.matches('樹').count() <= 90,
            "{line}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn replay_respects_the_terminal_width_and_no_color() {
    for color in [true, false] {
        let (stdout, read) = common::terminal(56);
        let mut command = Command::new(env!("CARGO_BIN_EXE_onlyifasked"));
        if color {
            command.env_remove("NO_COLOR");
        } else {
            command.env("NO_COLOR", "1");
        }
        let status = command
            .stdout(stdout)
            .args([
                "replay",
                "examples/demo/conversation.jsonl",
                "examples/demo",
                "--script",
                "examples/demo/script.jsonl",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let text = read("Nothing was posted.");
        if color {
            assert!(text.contains("\x1b[2m") && text.contains("\x1b[32m"));
        } else {
            assert!(!text.contains('\x1b'));
            assert!(
                text.lines().all(|line| line.chars().count() <= 56),
                "{text}"
            );
            assert!(text.contains("Markdown."));
        }
    }
}
