use onlyifasked::agent;
use onlyifasked::config::AgentConfig;
use onlyifasked::domain::{Action, Verdict};
use onlyifasked::ports::{PortError, PortResult};

use super::{Site, ticket};

pub(super) fn direct_config(script: &str) -> AgentConfig {
    serde_json::from_value(serde_json::json!({
        "kind": "command", "isolation": "none", "command": ["/bin/sh", "-c", script],
        "timeout_seconds": 2, "require_source": true
    }))
    .unwrap()
}

async fn direct(script: &str) -> PortResult<Verdict> {
    let mut site = Site::new();
    site.config.agent = direct_config(script);
    let result = agent::new(&site.config)
        .unwrap()
        .run(&ticket(), site.attachments.path())
        .await;
    assert!(!site.config.root.join("injected").exists());
    result
}

#[tokio::test]
async fn direct_command_receives_json_and_no_inherited_environment() {
    let output = direct(r#"
        [ -z "${HOME+x}${DISCORD_TOKEN+x}${CARGO_PKG_NAME+x}" ] || exit 1
        data=$(cat)
        case "$data" in *'$(touch injected)'*) ;; *) exit 2 ;; esac
        echo '{"action":"answer","reply":"Use Share.","reason":"Export guide","sources":["knowledge/faq.md"]}'
    "#).await.unwrap();
    assert_eq!(output.action, Action::Answer);
}

#[tokio::test]
async fn bad_command_results_fail_closed() {
    for output in [
        r#"{"action":"answer","reply":"Try Share.","sources":["sources/missing"],"reason":"faq"}"#,
        r#"{"action":"answer","reply":"Try Share.","sources":["knowledge/../instructions.md"],"reason":"faq"}"#,
        r#"{"action":"ask","reply":"Send the version.","reason":"details"}"#,
        r#"["ask","Which version?",[],"reason"]"#,
        r#"{"action":"silent","reason":"private"} trailing"#,
    ] {
        assert_eq!(
            direct(&format!("cat >/dev/null; echo '{output}'"))
                .await
                .err(),
            Some(PortError::Invalid)
        );
    }
    assert_eq!(
        direct("cat >/dev/null; echo secret >&2; exit 1")
            .await
            .err(),
        Some(PortError::Unavailable)
    );
}

#[tokio::test]
async fn command_output_is_bounded_even_on_stderr() {
    for redirect in ["", ">&2"] {
        let script = format!("cat >/dev/null; head -c 70000 /dev/zero {redirect}");
        assert_eq!(direct(&script).await.err(), Some(PortError::TooLarge));
    }
}

// Use a local static BusyBox as the entire filesystem. Never pull or build an
// image from the network and never depend on the developer's Docker context.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn docker_isolates_the_command_and_removes_it_on_timeout() {
    use std::fs;
    use std::process::{Command, Stdio};

    fn docker() -> Command {
        let mut cmd = Command::new("docker");
        cmd.env_clear();
        cmd
    }
    if !docker()
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
        || !Command::new("file")
            .args(["/usr/bin/busybox"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("statically linked"))
    {
        eprintln!("skipping sandbox test (needs local Docker and static /usr/bin/busybox)");
        return;
    }
    struct Image(String);
    impl Drop for Image {
        fn drop(&mut self) {
            let _ = docker().args(["image", "rm", &self.0]).output();
        }
    }

    let mut archive = Command::new("tar")
        .args(["-C", "/usr/bin", "-cf", "-", "busybox"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tag = format!("onlyifasked-test:{:016x}", getrandom::u64().unwrap());
    let imported = docker()
        .args(["import", "-", &tag])
        .stdin(archive.stdout.take().unwrap())
        .output()
        .unwrap();
    assert!(archive.wait().unwrap().success() && imported.status.success());
    let image = Image(tag);
    let mut site = Site::new();
    fs::write(site.attachments.path().join("log"), "walk").unwrap();
    fs::write(site.config.root.join("sources/tips"), "notes").unwrap();

    let script = r#"
        /busybox cat >/dev/null
        [ "$(/busybox id -u)" != 0 ] || exit 1
        [ -z "${DISCORD_TOKEN+x}${DISCORD_TOKEN_FILE+x}" ] || exit 2
        [ ! -e /var/run/docker.sock ] || exit 3
        /busybox ls /home/* && exit 4
        /busybox cat /knowledge/faq.md /sources/tips /attachments/log >/dev/null || exit 5
        for path in /root-write /knowledge/faq.md /sources/tips /attachments/log; do
            /busybox touch "$path" && exit 6
        done
        /busybox touch /tmp/probe || exit 7
        /busybox grep -q '^NoNewPrivs:[[:space:]]*1' /proc/self/status || exit 8
        /busybox grep -q '^CapEff:[[:space:]]*0000000000000000' /proc/self/status || exit 9
        echo '{"action":"answer","reply":"Use Share.","reason":"Export guide","sources":["knowledge/faq.md"]}'
    "#;
    site.config.agent = serde_json::from_value(serde_json::json!({
        "kind": "command", "image": image.0, "command": ["/busybox", "sh", "-c", script],
        "timeout_seconds": 60, "require_source": true
    }))
    .unwrap();
    agent::preflight(&site.config).await.unwrap();
    let agent = agent::new(&site.config).unwrap();
    assert_eq!(
        agent
            .run(&ticket(), site.attachments.path())
            .await
            .unwrap()
            .action,
        Action::Answer
    );
    if let AgentConfig::Command {
        command,
        timeout_seconds,
        ..
    } = &mut site.config.agent
    {
        *command = vec!["/busybox".into(), "sleep".into(), "30".into()];
        *timeout_seconds = 1;
    }
    let agent = agent::new(&site.config).unwrap();
    assert_eq!(
        agent.run(&ticket(), site.attachments.path()).await.err(),
        Some(PortError::Timeout)
    );
    let containers = docker()
        .args(["ps", "-aq", "--filter", &format!("ancestor={}", image.0)])
        .output()
        .unwrap();
    assert!(containers.status.success() && containers.stdout.is_empty());
}

// Give just this subprocess an invented token and a private executable search
// path. The fake Docker CLI observes argv and its own environment directly.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn docker_args_keep_secrets_and_ticket_data_off_the_command_line() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    if std::env::var("ONLYIFASKED_ARG_TEST").is_err() {
        let bin = tempfile::tempdir().unwrap();
        let docker = bin.path().join("docker");
        fs::write(&docker, r#"#!/bin/sh
set -eu
[ -z "${DISCORD_TOKEN+x}${ONLYIFASKED_ARG_TEST+x}" ]
case "$*" in *invented*|*injected*) exit 3;; esac
case "$3" in
    start) /bin/cat >/dev/null; /bin/cat "${0%/*}/verdict"; exit;;
    create) [ "$AGENT_KEY" = invented-key ];;
    *) exit 5;;
esac
case "$*" in
    *"example:2"*)
        limits="--memory=768m --memory-swap=768m --cpus=1.5 --pids-limit=128 --network=agent-net --workdir=/workspace HOME=/workspace /workspace:rw,exec,nosuid,nodev,size=32m"
        ;;
    *"/workspace"*) exit 4 ;;
    *) limits="--memory=256m --memory-swap=256m --cpus=1 --pids-limit=64 --network=bridge --workdir=/" ;;
esac
for option in $limits --read-only --security-opt=no-new-privileges --cap-drop=ALL '--env AGENT_KEY' 'target=/knowledge,readonly' 'target=/sources,readonly' 'target=/attachments,readonly' 'noexec' 'helper --json'; do
    case "$*" in *"$option"*) ;; *) exit 4 ;; esac
done
"#).unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "command::docker_args_keep_secrets_and_ticket_data_off_the_command_line",
            ])
            .env_clear()
            .env("PATH", bin.path())
            .env("ONLYIFASKED_ARG_TEST", "1")
            .env("DISCORD_TOKEN", "invented-token")
            .env("AGENT_KEY", "invented-key")
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let mut site = Site::new();
    fs::write(site.config.root.join("sources/export.rs"), "fn share() {}").unwrap();
    let output = std::path::PathBuf::from(std::env::var_os("PATH").unwrap()).join("verdict");
    for (tag, settings) in [
        (1, ""),
        (
            2,
            "memory_mb=768\ncpus=1.5\npids=128\nworkspace_mb=32\nnetwork='agent-net'",
        ),
    ] {
        site.config.agent = toml::from_str(&format!(
            r#"
            kind = "command"
            command = ["helper", "--json"]
            image = "example:{tag}"
            env = ["PATH", "AGENT_KEY"]
            timeout_seconds = 5
            require_source = true
            {settings}
        "#
        ))
        .unwrap();
        let agent = agent::new(&site.config).unwrap();
        for path in [
            "sources/export.rs",
            "/sources/export.rs",
            "/sources/../instructions.md",
            "/workspace/export.rs",
        ] {
            fs::write(&output, format!(r#"{{"action":"answer","reply":"Use Share.","reason":"Export","sources":["{path}"]}}"#)).unwrap();
            let result = agent.run(&ticket(), site.attachments.path()).await;
            if path.ends_with("sources/export.rs") {
                assert_eq!(result.unwrap().sources, ["sources/export.rs"]);
            } else {
                assert_eq!(result.err(), Some(PortError::Invalid));
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn timing_out_during_docker_creation_waits_for_cleanup_without_starting() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    if std::env::var("ONLYIFASKED_DELAY_TEST").is_err() {
        let bin = tempfile::tempdir().unwrap();
        let docker = bin.path().join("docker");
        fs::write(
            &docker,
            r#"#!/bin/sh
set -eu
cd "${0%/*}"
case "$3" in
    run|create)
        # The daemon finishes creation even if the client is killed.
        ( /bin/sleep 1.2; echo created > container ) &
        wait;;
    start) echo started > started;;
    rm) /bin/mv container removed;;
    *) exit 1;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "command::timing_out_during_docker_creation_waits_for_cleanup_without_starting",
            ])
            .env_clear()
            .env("PATH", bin.path())
            .env("ONLYIFASKED_DELAY_TEST", "1")
            .status()
            .unwrap();
        assert!(result.success());
        assert!(bin.path().join("removed").exists());
        assert!(!bin.path().join("started").exists());
        return;
    }
    let mut site = Site::new();
    site.config.agent = toml::from_str(
        r#"
        kind = "command"
        command = ["helper"]
        image = "example:1"
        env = ["PATH"]
        timeout_seconds = 1
        require_source = true
    "#,
    )
    .unwrap();
    let agent = agent::new(&site.config).unwrap();
    assert_eq!(
        agent.run(&ticket(), site.attachments.path()).await.err(),
        Some(PortError::Timeout)
    );
}

// CI builds the example with offline CLI fixtures first. Never substitute a
// developer's own image or key, and fail if Docker is unavailable.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires the coding-agent test image and a local Docker daemon"]
async fn coding_agent_builds_in_a_bounded_workspace_and_leaves_no_container() {
    use std::{fs, process::Command};

    let mut site = Site::new();
    fs::write(
        site.config.root.join("sources/export.c"),
        "#include <stdio.h>\nint main(void) { puts(\"Use Share.\"); }\n",
    )
    .unwrap();
    let image = "onlyifasked-coding-test:ci";
    for (cli, hang) in [("claude", false), ("codex", false), ("claude", true)] {
        let selection = format!("CODING_AGENT={cli}");
        let mut command = vec![
            "env",
            "CODING_MODEL=fixture",
            "OPENAI_BASE_URL=http://fixture/v1",
            &selection,
        ];
        if hang {
            command.push("HANG=1");
        }
        command.push("coding-agent");
        site.config.agent = serde_json::from_value(serde_json::json!({
            "kind": "command", "image": image, "command": command,
            "network": "none", "workspace_mb": 16, "memory_mb": 512,
            "timeout_seconds": if hang { 3 } else { 30 }, "require_source": true
        }))
        .unwrap();
        let result = agent::new(&site.config)
            .unwrap()
            .run(&ticket(), site.attachments.path())
            .await;
        if hang {
            assert_eq!(result.err(), Some(PortError::Timeout));
        } else {
            let verdict = result.unwrap();
            assert_eq!(verdict.reply.as_deref(), Some("Use Share."));
            assert_eq!(verdict.sources, ["sources/export.c"]);
        }
    }
    let left = Command::new("docker")
        .env_clear()
        .args(["ps", "-aq", "--filter", &format!("ancestor={image}")])
        .output()
        .unwrap();
    assert!(left.status.success() && left.stdout.is_empty());
}
