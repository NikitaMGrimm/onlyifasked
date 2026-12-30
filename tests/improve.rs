use std::fs;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jiff::Timestamp;
use onlyifasked::agent;
use onlyifasked::config::{Config, ImproveMode};
use onlyifasked::domain::{Burst, Decision, Event, Message, Stage, Ticket};
use onlyifasked::improve;
use onlyifasked::model::{Model, Request, Response, ToolCall};
use onlyifasked::pipeline::Pipeline;
use onlyifasked::ports::{Clock, PortError, PortResult, Reviewer};
use onlyifasked::store::Store;
use onlyifasked::test_support::{FakeAgent, FakeChat, FakeClock, FakeFilter};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio::time::{Instant, sleep};

struct Site {
    _dir: TempDir,
    cfg: Config,
    chat: FakeChat,
    clock: FakeClock,
}

fn binary() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_onlyifasked"));
    cmd.env_clear();
    // Windows can't open a network connection without it.
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    cmd
}

fn message(id: &str, author: &str, content: &str) -> Message {
    serde_json::from_value(
        json!({"id":id,"author_id":author,"content":content,"timestamp":"2026-01-01T00:00:00Z",
    "guild_id":"100000000000000001","channel_id":"100000000000000003"}),
    )
    .unwrap()
}

impl Site {
    fn new() -> Result<Self> {
        let dir = tempdir()?;
        assert!(
            binary()
                .arg("init")
                .arg(dir.path())
                .output()?
                .status
                .success()
        );
        let path = dir.path().join("onlyifasked.toml");
        fs::write(
            &path,
            format!("{}\n[improve]\n", fs::read_to_string(&path)?),
        )?;
        let cfg = Config::load(dir.path())?;
        fs::write(cfg.root.join("instructions.md"), "Stay quiet.")?;
        fs::write(
            cfg.root.join("knowledge/tips.md"),
            "Start here.\nOne. One.\n",
        )?;
        Ok(Self {
            _dir: dir,
            cfg,
            chat: FakeChat::default(),
            clock: FakeClock::new("2026-01-01T01:00:00Z".parse()?),
        })
    }

    fn note(&self) -> Result<()> {
        fs::write(
            self.cfg.root.join("notes/news.md"),
            "Use https://garden.example/start for setup.",
        )?;
        Ok(())
    }

    fn question(&self) -> Result<()> {
        let mut store = Store::open(&self.cfg.database)?;
        let question = message("1", "20", "How do I start?");
        let burst = Burst {
            messages: vec![question.clone()],
        };
        let ticket = store
            .enqueue(
                &burst,
                &[message("0", "21", "Start a walk")],
                self.clock.now(),
                6,
            )?
            .unwrap();
        let mut decision =
            Decision::silent(&question, self.clock.now(), Stage::Agent, "agent_silent");
        decision.ticket_id = Some(ticket);
        decision.verdict = Some(serde_json::from_value(
            json!({"action":"silent","reason":"Missing steps"}),
        )?);
        store.claim_next()?;
        store.record(&decision)?;
        let mut staff = message("4", "22", "Use discord.gg/Garden");
        staff.roles.push("100000000000000002".into());
        let mut bot = message("5", "23", "Other bot");
        bot.bot = true;
        self.chat.messages.lock().unwrap().extend([
            question,
            message("2", "20", "Still stuck"),
            message("3", "24", "Use discord.gg/Fake"),
            staff,
            bot,
        ]);
        Ok(())
    }

    async fn pass(&self, output: Value) -> Result<Option<i64>> {
        improve::once(
            &self.cfg,
            Some(&self.chat),
            &Script(output),
            &self.clock,
            true,
        )
        .await
    }
}

struct Script(Value);
#[async_trait]
impl Reviewer for Script {
    async fn review(&self, _: Value) -> PortResult<Value> {
        Ok(self.0.clone())
    }
}

fn report(edits: Value) -> Value {
    json!({"summary":"Clarify setup","edits":edits,"handled_notes":[],"suggestions":[]})
}
fn edit(path: &str, old: &str, new: &str) -> Value {
    json!({"path":path,"old":old,"new":new})
}

fn changes() -> Value {
    let mut report = report(json!([
        edit("instructions.md", "quiet", "brief"),
        edit(
            "knowledge/tips.md",
            "Start here.",
            "Start at https://garden.example/start"
        ),
        edit("knowledge/new.md", "", "Start a walk.")
    ]));
    report["handled_notes"] = json!(["news.md"]);
    report
}

#[tokio::test]
async fn propose_list_inspect_accept_undo_and_prune() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    let root = &site.cfg.root;
    assert_eq!(site.pass(changes()).await?, Some(1));
    assert_eq!(
        fs::read_to_string(root.join("instructions.md"))?,
        "Stay quiet."
    );
    assert!(root.join("notes/news.md").exists());
    let cli = |args: &[&str]| {
        binary()
            .arg("improve")
            .arg(root)
            .args(args)
            .output()
            .unwrap()
    };
    let list = String::from_utf8(cli(&["--list"]).stdout)?;
    assert!(list.contains("proposed") && !list.contains("Clarify setup"));
    let show = String::from_utf8(cli(&["--show", "1"]).stdout)?;
    assert!(show.contains("-quiet\n+brief") && show.contains("Clarify setup"));
    assert!(cli(&["--accept", "1"]).status.success());
    assert_eq!(
        fs::read_to_string(root.join("instructions.md"))?,
        "Stay brief."
    );
    assert!(!root.join("notes/news.md").exists());
    assert!(root.join("notes/done/news.md").exists());
    assert!(root.join("knowledge/new.md").exists());
    assert!(!cli(&["--accept", "1"]).status.success());
    assert!(cli(&["--undo", "1"]).status.success());
    assert!(!root.join("knowledge/new.md").exists());
    assert!(!root.join("notes/done/news.md").exists());
    assert!(root.join("notes/news.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("knowledge/tips.md"))?,
        "Start here.\nOne. One.\n"
    );
    site.clock.advance(86400 * 31);
    Store::open(&site.cfg.database)?.prune(site.clock.now(), 30)?;
    assert!(improve::list(&site.cfg)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn refuse_conflicts_before_touching_any_file() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    let root = &site.cfg.root;
    site.pass(changes()).await?;
    let tips = root.join("knowledge/tips.md");
    let policy = fs::read_to_string(root.join("improve.md"))?;
    fs::write(root.join("improve.md"), "Never change this.")?;
    assert!(improve::change(&site.cfg, 1, false).is_err());
    fs::write(root.join("improve.md"), policy)?;
    fs::write(&tips, "Owner edit")?;
    assert!(improve::change(&site.cfg, 1, false).is_err());
    assert_eq!(
        fs::read_to_string(root.join("instructions.md"))?,
        "Stay quiet."
    );
    fs::write(&tips, "Start here.\nOne. One.\n")?;
    improve::change(&site.cfg, 1, false)?;
    fs::write(&tips, "Newer owner edit")?;
    assert!(improve::change(&site.cfg, 1, true).is_err());
    assert!(root.join("knowledge/new.md").exists() && root.join("notes/done/news.md").exists());
    assert_eq!(fs::read_to_string(tips)?, "Newer owner edit");
    Ok(())
}

#[tokio::test]
async fn recover_a_crash_after_the_first_rename() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    site.pass(changes()).await?;
    // Recreate the durable state left by a process killed during publication.
    rusqlite::Connection::open(&site.cfg.database)?
        .execute("UPDATE improvements SET state='applying' WHERE id=1", [])?;
    fs::write(site.cfg.root.join("instructions.md"), "Stay brief.")?;
    improve::recover(&site.cfg)?;
    assert_eq!(
        fs::read_to_string(site.cfg.root.join("instructions.md"))?,
        "Stay quiet."
    );
    assert!(site.cfg.root.join("notes/news.md").exists());
    assert!(improve::list(&site.cfg)?[0].contains("proposed"));
    improve::change(&site.cfg, 1, false)?;
    assert!(site.cfg.root.join("knowledge/new.md").exists());
    Ok(())
}

#[tokio::test]
async fn rejects_unsafe_paths_edits_sizes_formatting_and_unsupported_addresses() -> Result<()> {
    let mut site = Site::new()?;
    let root = &site.cfg.root;
    site.note()?;
    let settings = site.cfg.improve.as_mut().unwrap();
    settings.mode = ImproveMode::Apply;
    settings.runs_per_day = 100;
    fs::write(root.join("knowledge/splice.md"), "Go to discord .gg/Poison")?;
    fs::write(root.join("knowledge/binary.txt"), b"a\0b")?;
    fs::write(root.join("sources/external.md"), "External text")?;
    fs::hard_link(
        root.join("sources/external.md"),
        root.join("knowledge/hard.md"),
    )?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../instructions.md", root.join("knowledge/link.md"))?;
        std::os::unix::fs::symlink("../sources", root.join("knowledge/dir"))?;
    }
    let mut bad = vec![
        edit("instructions.md", "Stay quiet.", ""),
        edit("knowledge/tips.md", "missing", "new"),
        edit("knowledge/tips.md", "One.", "new"),
        edit("knowledge/tips.md", "Start", "Start"),
        edit("knowledge/tips.md", "", "new"),
        edit("knowledge/new.md", "", ""),
        edit("knowledge/new.md", "", "\0"),
        edit("knowledge/new.md", "", "a".repeat(16385).as_str()),
        edit("knowledge/new.md", "", "<@123>"),
        edit("knowledge/new.md", "", "12345678901234567"),
        edit("knowledge/new.md", "", "https://garden.example/other"),
        edit("knowledge/new.md", "", "discord.gg/Poison"),
        edit(
            "knowledge/new.md",
            "",
            "[help](https://garden.example/start)",
        ),
        edit("knowledge/new.md", "", "go\u{200b}there"),
        edit("knowledge/splice.md", "d .", "d."),
    ];
    for path in [
        "improve.md",
        "onlyifasked.toml",
        "notes/news.md",
        "sources/faq.md",
        "knowledge/../foo.md",
        "knowledge/.hidden.md",
        "knowledge/.secret/new.md",
        "knowledge//new.md",
        "knowledge/./new.md",
        "/knowledge/new.md",
        "knowledge/evil.rs",
        "knowledge/dir\\new.md",
        "knowledge/file:stream.md",
        "knowledge/hard.md",
        "knowledge/binary.txt",
        #[cfg(unix)]
        "knowledge/link.md",
        "knowledge/dir/new.md",
    ] {
        bad.push(edit(path, "", "new"));
    }
    for change in bad {
        let output = report(json!([change]));
        assert!(site.pass(output).await.is_err(), "accepted {change}");
    }
    let a = edit("knowledge/a.md", "", "a");
    for invalid in [
        report(json!([a, a])),
        report(json!([
            a,
            edit("knowledge/b.md", "", "b"),
            edit("knowledge/c.md", "", "c"),
            edit("knowledge/d.md", "", "d")
        ])),
        json!({"summary":"test","edits":[],"handled_notes":["../news.md"],"suggestions":[]}),
        json!({"summary":"test","edits":[],"handled_notes":["missing.md"],"suggestions":[]}),
        json!({"summary":"test","edits":[],"handled_notes":[],"suggestions":[],"exec":"run"}),
    ] {
        assert!(site.pass(invalid).await.is_err());
    }
    fs::write(
        root.join("knowledge/full.txt"),
        format!("Top.\n{}", "a".repeat(4 * 1024 * 1024 - 5)),
    )?;
    assert!(
        site.pass(report(json!([edit(
            "knowledge/full.txt",
            "Top.",
            "Bigger."
        )])))
        .await
        .is_err()
    );
    assert!(
        improve::list(&site.cfg)?
            .iter()
            .all(|l| l.contains("failed"))
    );
    assert!(!root.join("sources/new.md").exists());
    site.pass(report(json!([edit(
        "knowledge/safe.md",
        "",
        "Start here."
    )])))
    .await?;
    assert_eq!(
        fs::read_to_string(root.join("knowledge/safe.md"))?,
        "Start here."
    );
    Ok(())
}

#[tokio::test]
async fn whole_conversation_is_untrusted_and_only_staff_can_supply_new_links() -> Result<()> {
    let mut site = Site::new()?;
    site.question()?;
    site.cfg.improve.as_mut().unwrap().mode = ImproveMode::Apply;
    assert!(
        site.pass(report(json!([edit(
            "knowledge/help.md",
            "",
            "discord.gg/Fake"
        )])))
        .await
        .is_err()
    );
    struct Inspect;
    #[async_trait]
    impl Reviewer for Inspect {
        async fn review(&self, input: Value) -> PortResult<Value> {
            let case = &input["untrusted"]["decisions"][0];
            assert_eq!(case["context"][0]["author"], "other");
            assert_eq!(case["question"][0]["content"], "How do I start?");
            assert_eq!(case["reason"], "agent_silent");
            assert_eq!(case["verdict"]["reason"], "Missing steps");
            assert_eq!(case["outcome"], "silent");
            for (i, role) in ["asker", "other", "staff", "bot"].iter().enumerate() {
                assert_eq!(case["after"][i]["author"], *role);
            }
            assert!(!case.to_string().contains("author_id"));
            Ok(report(json!([edit(
                "knowledge/help.md",
                "",
                "Use discord.gg/Garden"
            )])))
        }
    }
    assert_eq!(
        improve::once(&site.cfg, Some(&site.chat), &Inspect, &site.clock, true).await?,
        Some(2)
    );
    assert_eq!(
        fs::read_to_string(site.cfg.knowledge.join("help.md"))?,
        "Use discord.gg/Garden"
    );
    assert_eq!(site.pass(report(json!([]))).await?, None);
    Ok(())
}

#[tokio::test]
async fn no_op_and_external_suggestion_lifecycle() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    let mut output = report(json!([]));
    output["suggestions"] = json!([{"title":"Extend the guide","change":"Add screenshots","why":"The export UI has changed"}]);
    site.pass(output.clone()).await?;
    assert!(improve::list(&site.cfg)?[0].contains("unchanged"));
    let path = fs::read_dir(site.cfg.root.join("suggestions"))?
        .next()
        .unwrap()?
        .path();
    let mut item: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(item["state"], "open");
    assert_eq!(item["change"], "Add screenshots");
    item["state"] = json!("declined");
    fs::write(&path, item.to_string())?;
    site.pass(output).await?;
    assert_eq!(fs::read_dir(site.cfg.root.join("suggestions"))?.count(), 1);
    assert!(
        !improve::show(&site.cfg, 2)?
            .join("")
            .contains("Extend the guide")
    );
    assert!(fs::read_to_string(path)?.contains("declined"));
    Ok(())
}

#[tokio::test]
async fn a_full_inbox_is_worked_off_oldest_first() -> Result<()> {
    struct Files(Mutex<Vec<usize>>);
    #[async_trait]
    impl Reviewer for Files {
        async fn review(&self, input: Value) -> PortResult<Value> {
            let names: Vec<_> = input["notes"].as_object().unwrap().keys().collect();
            let mut output = report(json!([]));
            output["handled_notes"] = json!(names);
            self.0.lock().unwrap().push(names.len());
            Ok(output)
        }
    }
    let mut site = Site::new()?;
    site.cfg.improve.as_mut().unwrap().mode = ImproveMode::Apply;
    let notes = site.cfg.root.join("notes");
    fs::create_dir_all(&notes)?;
    for age in 0..50 {
        let path = notes.join(format!("{}.md", 50 + age));
        fs::write(&path, "News")?;
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000 - age);
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(time)?;
    }
    let reviewer = Files(Mutex::new(vec![]));
    improve::once(&site.cfg, None, &reviewer, &site.clock, true).await?;
    // The two newest wait.
    assert!(notes.join("50.md").exists() && notes.join("51.md").exists());
    improve::once(&site.cfg, None, &reviewer, &site.clock, true).await?;
    assert_eq!(*reviewer.0.lock().unwrap(), [48, 2]);
    Ok(())
}

#[tokio::test]
async fn a_rejected_result_gets_one_more_try_with_the_reason() -> Result<()> {
    struct Slips(Value, AtomicUsize);
    #[async_trait]
    impl Reviewer for Slips {
        async fn review(&self, input: Value) -> PortResult<Value> {
            self.1.fetch_add(1, Ordering::SeqCst);
            let mut output = self.0.clone();
            if let Some(rejected) = input.get("rejected") {
                assert!(rejected["reason"].as_str().unwrap().contains("summary"));
                assert_eq!(rejected["result"], output);
                output["summary"] = json!("Short");
            }
            Ok(output)
        }
    }
    let site = Site::new()?;
    site.note()?;
    let mut output = report(json!([edit("knowledge/tips.md", "Start", "Begin")]));
    output["summary"] = json!("a".repeat(1025));
    let reviewer = Slips(output, AtomicUsize::new(0));
    let id = improve::once(&site.cfg, None, &reviewer, &site.clock, true).await?;
    assert_eq!(reviewer.1.load(Ordering::SeqCst), 2);
    assert!(improve::show(&site.cfg, id.unwrap())?.contains(&"Short".to_owned()));

    // A channel link the documents already use may stay on a changed line.
    fs::write(
        site.cfg.root.join("knowledge/where.md"),
        "Bugs: <#100000000000000003>",
    )?;
    let ask = |old, new| report(json!([edit("knowledge/where.md", old, new)]));
    assert!(site.pass(ask("Bugs", "Report bugs")).await.is_ok());
    let named = "Bugs (see tips.md)";
    assert!(site.pass(ask("Bugs", named)).await.is_ok());
    let other = "Bugs: <#100000000000000004>";
    assert!(site.pass(ask("Bugs", other)).await.is_err());

    let error = site
        .pass(report(json!([edit("knowledge/tips.md", "missing", "new")])))
        .await;
    let reason = improve::rejected(&error.unwrap_err()).unwrap();
    assert!(reason.contains("knowledge/tips.md"), "{reason}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn failures_back_off_and_the_daily_cap_survives_restart() -> Result<()> {
    let mut site = Site::new()?;
    site.cfg.improve.as_mut().unwrap().runs_per_day = 2;
    site.note()?;
    struct Timed(Instant);
    impl Clock for Timed {
        fn now(&self) -> Timestamp {
            Timestamp::from_second(1_800_000_000 + self.0.elapsed().as_secs() as i64).unwrap()
        }
    }
    let wall = Timed(Instant::now());
    let tick = || {
        improve::once(
            &site.cfg,
            Some(&site.chat),
            &Script(Value::Null),
            &wall,
            false,
        )
    };
    assert!(tick().await.is_err());
    sleep(Duration::from_secs(3 * 3600)).await;
    assert_eq!(tick().await?, None);
    sleep(Duration::from_secs(3 * 3600)).await;
    assert!(tick().await.is_err());
    sleep(Duration::from_secs(13 * 3600)).await;
    assert_eq!(tick().await?, None);
    sleep(Duration::from_secs(6 * 3600)).await;
    assert!(tick().await.is_err());
    assert_eq!(improve::list(&site.cfg)?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn answer_during_review_and_hot_reload_after_publication() -> Result<()> {
    use tokio::sync::Notify;
    struct Waiting {
        started: Notify,
        resume: Notify,
    }
    #[async_trait]
    impl Reviewer for Waiting {
        async fn review(&self, _: Value) -> PortResult<Value> {
            self.started.notify_one();
            self.resume.notified().await;
            Ok(changes())
        }
    }
    struct Answer(Mutex<Vec<String>>);
    #[async_trait]
    impl Model for Answer {
        async fn call(&self, req: &Request) -> PortResult<Response> {
            let expected = self.0.lock().unwrap().pop().unwrap();
            assert!(req.system.contains(&expected));
            Ok(Response {
                calls: vec![ToolCall {
                    id: "1".into(),
                    name: "finish".into(),
                    arguments: json!({"verdict":{"action":"ask","reply":"Which version?","reason":"Missing details"}}),
                }],
                ..Response::default()
            })
        }
    }
    let mut site = Site::new()?;
    site.cfg.improve.as_mut().unwrap().mode = ImproveMode::Apply;
    site.note()?;
    let reviewer = Waiting {
        started: Notify::new(),
        resume: Notify::new(),
    };
    let worker = improve::once(&site.cfg, None, &reviewer, &site.clock, false);
    let agent = agent::with_model(
        &site.cfg,
        Box::new(Answer(Mutex::new(vec![
            "Stay brief.".into(),
            "Stay quiet.".into(),
        ]))),
    )?;
    let ticket = Ticket {
        id: 1,
        burst: Burst {
            messages: vec![message("1", "2", "How?")],
        },
        created_at: site.clock.now(),
        recent: vec![],
        missing_attachments: vec![],
        held_reply: None,
    };
    let temp = tempdir()?;
    let first = async {
        reviewer.started.notified().await;
        agent.run(&ticket, temp.path()).await.unwrap();
        reviewer.resume.notify_one();
    };
    let (review, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(worker, first)
    })
    .await?;
    assert_eq!(review?, Some(1));
    agent.run(&ticket, temp.path()).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn below_threshold_silence_reaches_review_without_sending_or_retaining_deleted_messages()
-> Result<()> {
    let site = Site::new()?;
    let mut q = message("1", "11", "How to export?");
    q.timestamp = site.clock.now();
    site.chat.events.lock().unwrap().extend([
        Ok(Event::Ready {
            bot_id: "99".into(),
        }),
        Ok(Event::Created { message: q }),
    ]);
    let filter = FakeFilter::default();
    filter.0.lock().unwrap().push_back(Ok(0.2));
    let mut store = Store::open(&site.cfg.database)?;
    Pipeline::new(
        &site.cfg,
        &mut store,
        &site.chat,
        &filter,
        &FakeAgent::default(),
        &site.clock,
    )
    .run(std::future::pending(), |_| {})
    .await?;
    struct Inspect;
    #[async_trait]
    impl Reviewer for Inspect {
        async fn review(&self, input: Value) -> PortResult<Value> {
            let case = &input["untrusted"]["decisions"][0];
            assert_eq!(case["reason"], "below_threshold");
            assert_eq!(case["question"][0]["content"], "How to export?");
            Err(PortError::Timeout)
        }
    }
    assert!(
        improve::once(&site.cfg, Some(&site.chat), &Inspect, &site.clock, true)
            .await
            .is_err()
    );
    assert_eq!(improve::list(&site.cfg)?.len(), 1);
    store.delete_message("1", site.clock.now())?;
    assert_eq!(site.pass(report(json!([]))).await?, None);
    assert!(site.chat.sent.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn large_file_exact_patch_and_existing_source_link() -> Result<()> {
    let mut site = Site::new()?;
    site.cfg.improve.as_mut().unwrap().mode = ImproveMode::Apply;
    site.note()?;
    let path = site.cfg.knowledge.join("faq.md");
    let prefix = "A chapter.\n".repeat(120_000);
    fs::write(&path, format!("{prefix}Last"))?;
    fs::write(
        site.cfg.root.join("sources/guide"),
        "Read [this](https://garden.example/docs)",
    )?;
    site.pass(report(json!([edit(
        "knowledge/faq.md",
        "Last",
        "https://garden.example/docs"
    )])))
    .await?;
    assert_eq!(
        fs::read_to_string(&path)?,
        format!("{prefix}https://garden.example/docs")
    );
    improve::change(&site.cfg, 1, true)?;
    assert_eq!(fs::read_to_string(&path)?, format!("{prefix}Last"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn command_review_gets_read_only_docs_and_no_discord_key() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let site = Site::new()?;
    site.note()?;
    let root = &site.cfg.root;
    let settings = root.join("onlyifasked.toml");
    let text = format!(
        "{}\n[improve.agent]\nkind='command'\nimage='fixture:1'\ncommand=['review']\nrequire_source=true\ntimeout_seconds=5\n",
        fs::read_to_string(&settings)?
    );
    fs::write(&settings, &text)?;
    fs::write(
        root.join("docker"),
        r#"#!/bin/sh
set -eu
[ -z "${DISCORD_TOKEN+x}" ]
case "$3" in
create)
  case "$*" in *"target=/attachments"*|*"target=/notes"*) exit 1;; esac
  case "$*" in *"--read-only"*"target=/knowledge,readonly"*"target=/sources,readonly"*"fixture:1 review") exit 0;; esac
  exit 2;;
start)
  /bin/cat > "${0%/*}/input"
  echo '{"summary":"private text","edits":[],"handled_notes":[],"suggestions":[]}';;
*) exit 3;;
esac
"#,
    )?;
    fs::set_permissions(root.join("docker"), fs::Permissions::from_mode(0o700))?;
    let result = binary()
        .arg("improve")
        .arg(root)
        .env("PATH", root)
        .env("DISCORD_TOKEN", "fixture")
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8(result.stdout)?.contains("private text"));
    let input = fs::read_to_string(root.join("input"))?;
    assert!(input.starts_with(r#"{"rules":"#));
    assert!(input.find("Stay quiet.").unwrap() < input.find("news.md").unwrap());
    assert_eq!(serde_json::from_str::<Value>(&input)?["task"], "improve");
    assert_eq!(serde_json::from_str::<Value>(&input)?["review_id"], 1);
    fs::write(&settings, format!("{text}isolation='none'\n"))?;
    assert!(
        Config::load(root).is_ok(),
        "the owner may bring another sandbox"
    );
    Ok(())
}

#[tokio::test]
async fn builtin_uses_the_review_model_and_only_search_read_finish() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let site = Site::new()?;
    site.note()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let path = site.cfg.root.join("onlyifasked.toml");
    fs::write(
        &path,
        format!(
            "{}\n[improve.agent]\nkind='builtin'\nmodel='stronger'\nprovider='openai'\napi_key_env='REVIEW'\ntimeout_seconds=10\nmax_steps=3\nrequire_source=true\nbase_url='http://{}'\n",
            fs::read_to_string(&path)?,
            listener.local_addr()?
        ),
    )?;
    let mut child = tokio::process::Command::from(binary())
        .arg("improve")
        .arg(&site.cfg.root)
        .env("REVIEW", "fixture")
        .spawn()?;
    for (name, args) in [
        ("search", json!({"query":"walk"})),
        (
            "read",
            json!({"path":"knowledge/faq.md","from_line":1,"lines":10}),
        ),
        ("finish", report(json!([]))),
    ] {
        let (mut client, _) =
            tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
        let mut bytes = vec![];
        let request: Value = loop {
            let mut chunk = [0; 4096];
            let n = client.read(&mut chunk).await?;
            assert!(n > 0);
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n")
                && let Ok(json) = serde_json::from_slice(&bytes[i + 4..])
            {
                break json;
            }
        };
        assert_eq!(request["model"], "stronger");
        assert_eq!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["search", "read", "finish"]
        );
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert!(system.starts_with("Review entire") && system.contains("Standing decisions"));
        let response=json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":name,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}).to_string();
        client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await?;
    }
    assert!(child.wait().await?.success());
    assert!(improve::list(&site.cfg)?[0].contains("unchanged"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn schedule_waits_for_new_work_and_doubles_the_gap_after_each_failure() -> Result<()> {
    struct Review {
        start: Instant,
        times: Mutex<Vec<u64>>,
        done: tokio::sync::Notify,
    }
    impl Clock for Review {
        fn now(&self) -> Timestamp {
            Timestamp::from_second(1_800_000_000 + self.start.elapsed().as_secs() as i64).unwrap()
        }
    }
    #[async_trait]
    impl Reviewer for Review {
        async fn review(&self, _: Value) -> PortResult<Value> {
            let mut times = self.times.lock().unwrap();
            times.push(self.start.elapsed().as_secs() / 3600);
            if times.len() == 3 {
                self.done.notify_one();
            }
            Err(PortError::Timeout)
        }
    }
    let site = Site::new()?;
    let review = Review {
        start: Instant::now(),
        times: Mutex::new(vec![]),
        done: tokio::sync::Notify::new(),
    };
    assert_eq!(
        improve::once(&site.cfg, None, &review, &review, false).await?,
        None
    );
    site.note()?;
    tokio::select! {
        _=improve::schedule(&site.cfg,&site.chat,&review,&review)=>unreachable!(),
        _=review.done.notified()=>{}
    }
    assert_eq!(*review.times.lock().unwrap(), [0, 6, 18]);
    Ok(())
}

#[tokio::test]
async fn proposals_cannot_leave_the_roots_or_repeat_a_note_each_interval() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    let invalid = report(json!([edit("knowledge/missing/new.md", "", "New")]));
    assert!(site.pass(invalid).await.is_err());
    let mut invalid = report(json!([]));
    invalid["suggestions"] =
        json!([{"title":"Install this","change":"See discord.gg/Fake","why":"New"}]);
    assert!(site.pass(invalid).await.is_err());
    site.pass(changes()).await?;
    site.clock.advance(4 * 3600);
    assert_eq!(
        improve::once(&site.cfg, None, &Script(Value::Null), &site.clock, false).await?,
        None
    );
    fs::write(site.cfg.root.join("notes/news.md"), "Another update")?;
    assert_eq!(
        improve::once(
            &site.cfg,
            None,
            &Script(report(json!([]))),
            &site.clock,
            false
        )
        .await?,
        Some(4)
    );
    assert!(improve::change(&site.cfg, 3, false).is_err());
    Ok(())
}

#[tokio::test]
async fn applied_unhandled_note_is_retried_but_undo_is_respected() -> Result<()> {
    let mut site = Site::new()?;
    site.cfg.improve.as_mut().unwrap().mode = ImproveMode::Apply;
    site.note()?;
    site.pass(report(json!([edit("instructions.md", "quiet", "brief")])))
        .await?;
    site.clock.advance(4 * 3600);
    assert_eq!(
        improve::once(
            &site.cfg,
            None,
            &Script(report(json!([]))),
            &site.clock,
            false
        )
        .await?,
        Some(2)
    );
    site.clock.advance(4 * 3600);
    let mut handled = report(json!([]));
    handled["handled_notes"] = json!(["news.md"]);
    assert_eq!(
        improve::once(&site.cfg, None, &Script(handled), &site.clock, false).await?,
        Some(3)
    );
    assert!(site.cfg.root.join("notes/done/news.md").exists());
    improve::change(&site.cfg, 3, true)?;
    site.clock.advance(4 * 3600);
    assert_eq!(
        improve::once(&site.cfg, None, &Script(Value::Null), &site.clock, false).await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn manual_edit_preserves_note_pause_from_pending_proposal() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    assert_eq!(site.pass(changes()).await?, Some(1));
    check_pause_after_manual_edit(&site).await
}

#[tokio::test]
async fn manual_edit_preserves_note_pause_from_undo() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    assert_eq!(site.pass(changes()).await?, Some(1));
    improve::change(&site.cfg, 1, false)?;
    improve::change(&site.cfg, 1, true)?;
    check_pause_after_manual_edit(&site).await
}

async fn check_pause_after_manual_edit(site: &Site) -> Result<()> {
    let unrelated = report(json!([edit("instructions.md", "quiet", "brief")]));
    assert_eq!(site.pass(unrelated).await?, Some(2));
    improve::change(&site.cfg, 2, false)?;
    site.clock.advance(4 * 3600);
    let reviewer = Script(report(json!([])));
    assert_eq!(
        improve::once(&site.cfg, None, &reviewer, &site.clock, false).await?,
        None
    );
    fs::write(site.cfg.root.join("notes/news.md"), "Another update")?;
    assert_eq!(
        improve::once(&site.cfg, None, &reviewer, &site.clock, false).await?,
        Some(3)
    );
    Ok(())
}

#[tokio::test]
async fn review_messages_preserve_anonymous_participants_and_reply_links() -> Result<()> {
    let site = Site::new()?;
    site.question()?;
    {
        let mut messages = site.chat.messages.lock().unwrap();
        messages[2].reply_to = Some("2".into());
    }
    struct Inspect;
    #[async_trait]
    impl Reviewer for Inspect {
        async fn review(&self, input: Value) -> PortResult<Value> {
            let case = &input["untrusted"]["decisions"][0];
            assert_eq!(case["context"][0]["participant"], 1);
            assert_eq!(case["question"][0]["participant"], 2);
            assert_eq!(case["after"][0]["participant"], 2);
            assert_eq!(case["after"][1]["participant"], 3);
            assert_eq!(case["after"][0]["message"], 3);
            assert_eq!(case["after"][1]["reply_to"], 3);
            assert_eq!(case["after"][2]["author"], "staff");
            assert_eq!(case["question"][0]["offset_ms"], 0);
            Ok(report(json!([])))
        }
    }
    assert_eq!(
        improve::once(&site.cfg, Some(&site.chat), &Inspect, &site.clock, true).await?,
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn review_selection_represents_busy_and_quiet_channels_and_silent_cases() -> Result<()> {
    use onlyifasked::domain::Outcome;
    let site = Site::new()?;
    let mut store = Store::open(&site.cfg.database)?;
    for i in 0..81 {
        let mut question = message(
            &format!("q{i}"),
            &format!("a{i}"),
            if i == 80 {
                "Quiet channel"
            } else {
                "Busy channel"
            },
        );
        if i == 80 {
            question.channel_id = "other-channel".into();
        }
        let ticket = store
            .enqueue(
                &Burst {
                    messages: vec![question.clone()],
                },
                &[],
                site.clock.now(),
                6,
            )?
            .unwrap();
        let mut decision =
            Decision::silent(&question, site.clock.now(), Stage::Agent, "agent_silent");
        decision.ticket_id = Some(ticket);
        if i < 70 {
            decision.outcome = Outcome::Sent;
        }
        store.record(&decision)?;
        site.chat.messages.lock().unwrap().push(question);
    }
    struct Inspect;
    #[async_trait]
    impl Reviewer for Inspect {
        async fn review(&self, input: Value) -> PortResult<Value> {
            let cases = input["untrusted"]["decisions"].as_array().unwrap();
            assert_eq!(cases.len(), 20);
            assert!(
                cases
                    .iter()
                    .any(|c| c["question"][0]["content"] == "Quiet channel")
            );
            assert!(cases.iter().any(|c| c["outcome"] == "silent"));
            assert!(cases.iter().any(|c| c["outcome"] == "sent"));
            Ok(report(json!([])))
        }
    }
    assert_eq!(
        improve::once(&site.cfg, Some(&site.chat), &Inspect, &site.clock, true).await?,
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn an_unchanged_review_does_not_consume_a_note() -> Result<()> {
    let site = Site::new()?;
    site.note()?;
    site.pass(report(json!([]))).await?;
    site.clock.advance(4 * 3600);
    assert_eq!(
        improve::once(&site.cfg, None, &Script(changes()), &site.clock, false).await?,
        Some(2)
    );
    Ok(())
}
