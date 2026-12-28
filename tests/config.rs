use std::fs;
use std::process::Command;

use onlyifasked::config::{ChannelMode, Config, Mode, Secret};
use tempfile::{TempDir, tempdir};

fn community() -> TempDir {
    let dir = tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .env_clear()
        .current_dir(dir.path())
        .arg("init")
        .output()
        .unwrap();
    assert!(result.status.success());
    dir
}

fn change(dir: &TempDir, edit: impl FnOnce(String) -> String) {
    let path = dir.path().join("onlyifasked.toml");
    let settings = fs::read_to_string(&path).unwrap();
    fs::write(path, edit(settings)).unwrap();
}

#[test]
fn init_works_offline_and_never_overwrites() {
    let dir = community();
    let cfg = Config::load(dir.path()).unwrap();
    assert_eq!(cfg.mode, Mode::DryRun);
    assert!(cfg.knowledge.join("faq.md").is_file());
    fs::write(dir.path().join("instructions.md"), "keep this").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_onlyifasked"))
        .env_clear()
        .arg("init")
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(Config::load(dir.path()).unwrap().instructions, "keep this");
}

#[test]
fn thread_override_precedes_parent_then_default() {
    let dir = community();
    change(&dir, |s| {
        s.replace(
            "[channels]",
            "[channels]\n\"2\" = \"off\"\n\"3\" = \"always\"",
        )
    });
    let cfg = Config::load(dir.path()).unwrap();
    assert_eq!(cfg.channel_mode("2", Some("3")), ChannelMode::Off);
    assert_eq!(cfg.channel_mode("4", Some("3")), ChannelMode::Always);
    assert_eq!(cfg.channel_mode("4", None), ChannelMode::Mention);
}

#[test]
fn invalid_settings_fail_without_echoing_input() {
    let dir = community();
    let original = fs::read_to_string(dir.path().join("onlyifasked.toml")).unwrap();
    for invalid in [
        format!("mistake = 'private text'\n{original}"),
        original.replace("[discord]", "[discord]\nkey = 'private text'"),
        original.replace("[agent]", "[agent]\nsecret = 'private text'"),
        original.replace("dry-run", "private text"),
        original.replace("0.6", "nan"),
        original.replace("burst_max_seconds = 45", "burst_max_seconds = 5"),
        original.replace("100000000000000001", "0"),
        original.replace("data/onlyifasked.db", "../outside.db"),
        original.replace("data/onlyifasked.db", "knowledge/bot.db"),
    ] {
        change(&dir, |_| invalid);
        let err = Config::load(dir.path()).err().expect("bad config accepted");
        assert!(!format!("{err:#}").contains("private text"));
    }
}

#[test]
fn command_cannot_inherit_the_discord_token_or_file() {
    let dir = community();
    let settings = fs::read_to_string(dir.path().join("onlyifasked.toml")).unwrap();
    let prefix = settings.split_once("[agent]").unwrap().0;
    for name in ["DISCORD_TOKEN", "discord_token_file", "AGENT_KEY"] {
        change(&dir, |_| {
            format!(
                r#"{prefix}[agent]
kind = "command"
image = "lanternleaf:1"
command = ["lanternleaf"]
timeout_seconds = 30
require_source = true
env = ["{name}"]
"#
            )
        });
        assert_eq!(Config::load(dir.path()).is_ok(), name == "AGENT_KEY");
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escapes_including_dangling_files_and_sidecars() {
    use std::os::unix::fs::symlink;
    let outside = tempdir().unwrap();
    for name in [
        "knowledge",
        "sources",
        "data",
        "data/onlyifasked.db",
        "data/onlyifasked.db-wal",
        "nested",
    ] {
        let dir = community();
        let link = dir.path().join(name);
        if link.is_dir() {
            fs::remove_dir_all(&link).unwrap();
        }
        let target = if name.starts_with("data/") {
            outside.path().join("missing")
        } else {
            outside.path().to_owned()
        };
        symlink(target, link).unwrap();
        if name == "nested" {
            change(&dir, |s| {
                s.replace("data/onlyifasked.db", "nested/store.db")
            });
        }
        assert!(Config::load(dir.path()).is_err());
    }
}

#[test]
fn secret_resolution_rejects_ambiguous_or_empty_values_and_redacts_debug() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test-secret");
    fs::write(&path, "invented value\r\n").unwrap();
    let from_file = Secret::resolve("TEST_KEY", |key| {
        (key == "TEST_KEY_FILE").then(|| path.clone().into())
    })
    .unwrap();
    let direct = Secret::resolve("TEST_KEY", |key| {
        (key == "TEST_KEY").then(|| "invented value".into())
    })
    .unwrap();
    for secret in [from_file, direct] {
        assert_eq!(secret.expose(), "invented value");
        assert!(!format!("{secret:?}").contains("invented"));
    }
    assert!(Secret::resolve("TEST_KEY", |_| Some("both".into())).is_err());
    assert!(Secret::resolve("TEST_KEY", |_| None).is_err());
    assert!(Secret::resolve("TEST_KEY", |key| (key == "TEST_KEY").then(|| " ".into())).is_err());
}

#[test]
fn command_limits_default_to_the_existing_sandbox_and_reject_unsafe_settings() {
    use onlyifasked::config::AgentConfig;
    let dir = community();
    let settings = fs::read_to_string(dir.path().join("onlyifasked.toml")).unwrap();
    let prefix = settings.split_once("[agent]").unwrap().0;
    let load = |extra: &str| {
        change(&dir, |_| {
            format!(
                r#"{prefix}[agent]
kind = "command"
image = "lanternleaf:1"
command = ["lanternleaf"]
timeout_seconds = 30
require_source = true
{extra}
"#
            )
        });
        Config::load(dir.path())
    };
    assert!(matches!(load("").unwrap().agent, AgentConfig::Command {
        memory_mb: 256, cpus: 1.0, pids: 64, workspace_mb: 0, network, ..
    } if network == "bridge"));
    for valid in [
        "memory_mb = 6",
        "isolation = 'none'\nmemory_mb = 5",
        "network = 'none'",
        "network = 'workers-1.local_net'",
        "cpus = 0.5\nworkspace_mb = 32",
    ] {
        load(valid).unwrap();
    }
    for invalid in [
        "memory_mb = 0",
        "memory_mb = 5",
        "cpus = 0",
        "cpus = nan",
        "cpus = inf",
        "pids = 0",
        "workspace_mb = -1",
        "network = 'host'",
        "network = 'container:other'",
        "network = ''",
        "network = 'bridge,alias=x'",
    ] {
        assert!(load(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn http_filter_needs_a_safe_endpoint_and_never_takes_the_discord_key() {
    let dir = community();
    let settings = fs::read_to_string(dir.path().join("onlyifasked.toml")).unwrap();
    let (prefix, rest) = settings.split_once("[filter]").unwrap();
    let agent = rest.split_once("[agent]").unwrap().1;
    let load = |fields: &str| {
        change(&dir, |_| {
            format!("{prefix}[filter]\nthreshold = 0.6\n{fields}\n[agent]{agent}")
        });
        Config::load(dir.path())
    };
    let valid = "provider = 'http'\nbase_url = 'http://127.0.0.1:8080/score'";
    load(valid).unwrap();
    load("provider = 'http'\nbase_url = 'https://classifier.example/score'\napi_key_env = 'TOKEN'")
        .unwrap();
    for invalid in [
        "provider = 'http'",
        "provider = 'http'\nbase_url = 'http://remote.example'",
        "provider = 'http'\nbase_url = 'https://localhost/?secret=1'",
        "provider = 'openai'\nmodel = 'chat'",
        "provider = 'typesafe'\napi_key_env = 'KEY'",
        "provider = 'unknown'\nmodel = 'chat'\napi_key_env = 'KEY'",
        &format!("{valid}\nquestion = '   '"),
        &format!("{valid}\napi_key_env = 'DISCORD_TOKEN_FILE'"),
    ] {
        assert!(load(invalid).is_err(), "{invalid}");
    }
    for provider in ["typesafe", "http"] {
        change(&dir, |_| {
            format!(
                "{prefix}[filter]\nthreshold = 0.6\n{valid}\n[agent]{}",
                agent.replace("provider = \"openai\"", &format!("provider = '{provider}'"))
            )
        });
        assert!(Config::load(dir.path()).is_err());
    }
}

#[test]
fn api_overrides_are_only_valid_for_openai() {
    let dir = community();
    let settings = fs::read_to_string(dir.path().join("onlyifasked.toml")).unwrap();
    for section in ["[filter]", "[agent]"] {
        for (api, provider, valid) in [
            ("responses", "openai", true),
            ("chat", "openai", true),
            ("other", "openai", false),
            ("responses", "anthropic", false),
        ] {
            change(&dir, |_| {
                settings
                    .replace(section, &format!("{section}\napi = '{api}'"))
                    .replace("provider = \"openai\"", &format!("provider = '{provider}'"))
            });
            assert_eq!(
                Config::load(dir.path()).is_ok(),
                valid,
                "{section} {api} {provider}"
            );
        }
    }
}
