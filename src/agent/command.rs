use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::ensure;
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use super::{Files, view};
use crate::config::{AgentConfig, Config, Isolation, Secret};
use crate::domain::{Ticket, Verdict};
use crate::ports::{PortError, PortResult};

/// Start without the host's variables. Windows programs can't open a network
/// connection without SystemRoot.
fn clear_env(cmd: &mut Command) -> &mut Command {
    cmd.env_clear();
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    cmd
}

fn docker(config: &TempDir) -> Command {
    let mut cmd = Command::new("docker");
    // Host Docker profiles can inject proxy credentials into every container.
    clear_env(&mut cmd)
        .arg("--config")
        .arg(config.path())
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Resolve the same CLI for create, start and cleanup. Only explicit
    // --env flags forward host variables into the container.
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd
}

pub(super) async fn check(image: &str) -> anyhow::Result<()> {
    let config = tempfile::tempdir().map_err(|_| PortError::Unavailable)?;
    for (args, message) in [
        (
            vec!["version"],
            "make the local Docker daemon accessible to the bot",
        ),
        (
            vec!["image", "inspect", "--", image],
            "install the configured agent image locally",
        ),
    ] {
        ensure!(
            matches!(timeout(Duration::from_secs(10), docker(&config).args(args).status()).await, Ok(Ok(status)) if status.success()),
            message
        );
    }
    Ok(())
}

// The Docker CLI is just a client. Killing it does not stop the workload.
pub(super) struct Container {
    config: TempDir,
    name: String,
    creating: Option<Child>,
}

impl Container {
    fn cleanup(&mut self) -> tokio::task::JoinHandle<()> {
        let mut cmd = docker(&self.config);
        cmd.args(["rm", "--force", "--volumes", &self.name]);
        self.name.clear();
        let creating = self.creating.take();
        tokio::spawn(async move {
            // The daemon may not know this name yet. Let create finish, but
            // never start a workload after the caller has timed out.
            if let Some(mut child) = creating {
                let _ = child.wait().await;
            }
            let _ = timeout(Duration::from_secs(5), cmd.status()).await;
        })
    }

    pub async fn remove(mut self) {
        // If Docker is slow, cleanup continues independently of the ticket.
        let _ = timeout(Duration::from_secs(5), self.cleanup()).await;
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        if !self.name.is_empty() {
            self.cleanup();
        }
    }
}

fn mount(cmd: &mut Command, path: &Path, target: &str) -> PortResult<()> {
    let source = path.to_str().ok_or(PortError::Denied)?;
    if !path.is_absolute() || source.contains([',', '"', '\n', '\r']) {
        return Err(PortError::Denied);
    }
    cmd.arg("--mount").arg(format!(
        "type=bind,source={source},target=/{target},readonly,bind-recursive=disabled"
    ));
    Ok(())
}

fn sandbox(
    config: &Config,
    attachments: Option<&Path>,
    container: &Container,
) -> PortResult<Command> {
    let AgentConfig::Command {
        memory_mb,
        cpus,
        pids,
        workspace_mb,
        network,
        ..
    } = &config.agent
    else {
        return Err(PortError::Invalid);
    };
    let mut cmd = docker(&container.config);
    // An ordinary local user can read its own private attachment directory.
    #[cfg(unix)]
    let uid = rustix::process::geteuid().as_raw();
    #[cfg(not(unix))]
    let uid = 65534;
    let uid = if uid == 0 { 65534 } else { uid };
    cmd.args([
        "create",
        "--rm",
        "--interactive",
        "--pull=never",
        "--log-driver=none",
        "--name",
        &container.name,
        "--user",
        &format!("{uid}:65534"),
        "--read-only",
        "--tmpfs",
        "/tmp:rw,noexec,nosuid,nodev,size=16m",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        &format!("--memory={memory_mb}m"),
        &format!("--memory-swap={memory_mb}m"),
        &format!("--cpus={cpus}"),
        &format!("--pids-limit={pids}"),
        &format!("--network={network}"),
    ]);
    if *workspace_mb > 0 {
        // tmpfs pages count against the same memory limit as the build.
        cmd.args([
            "--tmpfs",
            &format!("/workspace:rw,exec,nosuid,nodev,size={workspace_mb}m,uid={uid},mode=0700"),
            "--env",
            "HOME=/workspace",
            "--workdir=/workspace",
        ]);
    } else {
        cmd.arg("--workdir=/");
    }
    mount(&mut cmd, &config.knowledge, "knowledge")?;
    if let Some(path) = &config.sources {
        mount(&mut cmd, path, "sources")?;
    }
    if let Some(path) = attachments {
        mount(&mut cmd, path, "attachments")?;
    }
    Ok(cmd)
}

pub(super) async fn run(
    config: &Config,
    ticket: &Ticket,
    attachments: &Path,
    files: &Files,
    vars: &[(String, Secret)],
    container: &mut Option<Container>,
) -> PortResult<Verdict> {
    let AgentConfig::Command { isolation, .. } = &config.agent else {
        return Err(PortError::Invalid);
    };
    let mut input = view(ticket, &config.discord);
    input["instructions"] = json!(config.instructions);
    input["knowledge_files"] = json!(files.knowledge);
    input["reply_chars"] = json!(config.reply_chars(ticket.burst.latest()));
    if !config.notes.is_empty() {
        input["notes"] = json!(config.notes);
    }
    input["attachments_dir"] = json!(match isolation {
        Isolation::Docker => "/attachments",
        Isolation::None => attachments.to_str().ok_or(PortError::Denied)?,
    });
    let output = invoke(config, Some(attachments), vars, container, input).await?;
    let mut verdict: Verdict = serde_json::from_slice(&output).map_err(|_| PortError::Invalid)?;
    if *isolation == Isolation::Docker {
        // Map only the two document mounts. Files::source still checks each component.
        for path in &mut verdict.sources {
            if ["/sources/", "/knowledge/", "/notes/"]
                .iter()
                .any(|root| path.starts_with(root))
            {
                path.remove(0);
            }
        }
    }
    Ok(verdict)
}

pub(super) async fn invoke(
    config: &Config,
    attachments: Option<&Path>,
    vars: &[(String, Secret)],
    container: &mut Option<Container>,
    mut input: Value,
) -> PortResult<Vec<u8>> {
    let AgentConfig::Command {
        isolation,
        image,
        command,
        ..
    } = &config.agent
    else {
        return Err(PortError::Invalid);
    };
    let mut cmd = match isolation {
        Isolation::None => {
            let mut cmd = Command::new(&command[0]);
            clear_env(&mut cmd)
                .current_dir(&config.root)
                .args(&command[1..]);
            cmd
        }
        Isolation::Docker => {
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(|_| PortError::Unavailable)?;
            let name = format!("onlyifasked-{:032x}", u128::from_le_bytes(random));
            let guard = Container {
                name,
                creating: None,
                config: tempfile::tempdir().map_err(|_| PortError::Unavailable)?,
            };
            let mut cmd = sandbox(config, attachments, &guard)?;
            for (key, _) in vars {
                cmd.arg("--env").arg(key);
            }
            cmd.arg("--")
                .arg(image.as_deref().ok_or(PortError::Invalid)?)
                .args(command);
            *container = Some(guard);
            cmd
        }
    };
    for (key, secret) in vars {
        cmd.env(key, secret.expose());
    }
    if let Some(guard) = container {
        let child = cmd.spawn().map_err(|_| PortError::Unavailable)?;
        let creating = guard.creating.insert(child);
        let status = creating.wait().await.map_err(|_| PortError::Unavailable)?;
        guard.creating = None;
        if !status.success() {
            return Err(PortError::Unavailable);
        }
        cmd = docker(&guard.config);
        cmd.args(["start", "--attach", "--interactive", &guard.name]);
    }
    // Keep the command wire format flat while putting stable fields first.
    #[derive(Serialize)]
    struct Prompt {
        #[serde(skip_serializing_if = "Option::is_none")]
        rules: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        improve: Option<Value>,
        instructions: Value,
        knowledge_files: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        reply_chars: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        notes: Option<Value>,
        #[serde(flatten)]
        data: Value,
    }
    let fields = input.as_object_mut().ok_or(PortError::Invalid)?;
    let prompt = Prompt {
        rules: fields.remove("rules"),
        improve: fields.remove("improve"),
        instructions: fields.remove("instructions").ok_or(PortError::Invalid)?,
        knowledge_files: fields.remove("knowledge_files").ok_or(PortError::Invalid)?,
        reply_chars: fields.remove("reply_chars"),
        notes: fields.remove("notes"),
        data: input,
    };
    let bytes = serde_json::to_vec(&prompt).map_err(|_| PortError::Invalid)?;
    let output = exchange(cmd, &bytes).await?;
    // A successful client exit implies --rm has taken over cleanup.
    if let Some(mut c) = container.take() {
        c.name.clear();
    }
    if !output.trim_ascii_start().starts_with(b"{") {
        return Err(PortError::Invalid);
    }
    Ok(output)
}

async fn bounded(stream: impl AsyncRead + Unpin) -> PortResult<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    stream
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| PortError::Unavailable)?;
    if bytes.len() as u64 > LIMIT {
        return Err(PortError::TooLarge);
    }
    Ok(bytes)
}

async fn exchange(mut cmd: Command, input: &[u8]) -> PortResult<Vec<u8>> {
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| PortError::Unavailable)?;
    let mut stdin = child.stdin.take().ok_or(PortError::Unavailable)?;
    let stdout = child.stdout.take().ok_or(PortError::Unavailable)?;
    let stderr = child.stderr.take().ok_or(PortError::Unavailable)?;
    // Drain both pipes while writing so a full pipe cannot deadlock the other side.
    let (_, output, _, status) = tokio::try_join!(
        async move {
            stdin
                .write_all(input)
                .await
                .map_err(|_| PortError::Unavailable)
        },
        bounded(stdout),
        bounded(stderr),
        async { child.wait().await.map_err(|_| PortError::Unavailable) }
    )?;
    if !status.success() {
        return Err(PortError::Unavailable);
    }
    Ok(output)
}
