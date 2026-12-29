//! Loading the folder is independent from reading secrets. Offline commands
//! can validate settings and inspect decisions without any credentials.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::{env, fmt, fs, io};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::domain::Message;

#[derive(Clone)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Secret {
    pub fn load(name: &str) -> Result<Self> {
        Self::resolve(name, |key| env::var_os(key))
    }

    pub fn resolve(name: &str, lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        validate_env(name)?;
        let value = match (lookup(name), lookup(&format!("{name}_FILE"))) {
            (Some(_), Some(_)) => bail!("set only one of {name} and {name}_FILE"),
            (None, None) => bail!("set {name} or point {name}_FILE to a secret file"),
            (Some(raw), None) => raw
                .into_string()
                .map_err(|_| anyhow::anyhow!("set {name} to UTF-8 text"))?,
            (None, Some(path)) => fs::read_to_string(path)
                .map_err(|_| anyhow::anyhow!("point {name}_FILE to a readable UTF-8 file"))?,
        };
        let value = value.trim_end_matches(['\r', '\n']);
        ensure!(
            !value.trim().is_empty() && !value.contains(['\n', '\r', '\0']),
            "provide a single nonempty line for {name}"
        );
        Ok(Self(value.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    DryRun,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMode {
    Off,
    Mention,
    Filter,
    #[serde(rename = "first-post")]
    FirstPost,
    #[serde(rename = "first-post-only")]
    FirstPostOnly,
    Always,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordConfig {
    pub guild: String,
    pub token_env: String,
    #[serde(default)]
    pub staff_roles: Vec<String>,
    #[serde(default)]
    pub staff_users: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    pub burst_seconds: u32,
    pub burst_max_seconds: u32,
    pub staff_mute_seconds: u32,
    pub max_age_minutes: u32,
    pub channel_gap_seconds: u32,
}

fn default_filter_calls() -> u32 {
    2000
}
fn default_attachment_mb() -> usize {
    4
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub tickets_per_user_per_hour: u32,
    #[serde(default = "default_filter_calls")]
    pub filter_calls_per_day: u32,
    pub agent_runs_per_day: u32,
    pub reply_chars: usize,
    #[serde(default)]
    pub channel_reply_chars: BTreeMap<String, usize>,
    pub context_messages: usize,
    pub attachments_per_ticket: usize,
    #[serde(default = "default_attachment_mb")]
    pub attachment_mb: usize,
    pub retention_days: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    OpenAi,
    Anthropic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenAiApi {
    Chat,
    Responses,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterConfig {
    pub api: Option<OpenAiApi>,
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub api_key_env: Option<String>,
    pub question: Option<String>,
    pub base_url: Option<String>,
    pub threshold: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Docker,
    None,
}

fn default_memory_mb() -> u32 {
    256
}

fn default_cpus() -> f64 {
    1.0
}

fn default_pids() -> u32 {
    64
}

fn default_network() -> String {
    "bridge".into()
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum AgentConfig {
    Builtin {
        provider: Provider,
        api: Option<OpenAiApi>,
        model: String,
        api_key_env: String,
        base_url: Option<String>,
        timeout_seconds: u32,
        max_steps: u32,
        require_source: bool,
    },
    Command {
        #[serde(default)]
        isolation: Isolation,
        image: Option<String>,
        #[serde(default = "default_memory_mb")]
        memory_mb: u32,
        #[serde(default = "default_cpus")]
        cpus: f64,
        #[serde(default = "default_pids")]
        pids: u32,
        #[serde(default)]
        workspace_mb: u32,
        #[serde(default = "default_network")]
        network: String,
        command: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
        timeout_seconds: u32,
        require_source: bool,
    },
}

impl AgentConfig {
    pub fn timeout_seconds(&self) -> u32 {
        match self {
            Self::Builtin {
                timeout_seconds, ..
            }
            | Self::Command {
                timeout_seconds, ..
            } => *timeout_seconds,
        }
    }

    pub fn require_source(&self) -> bool {
        match self {
            Self::Builtin { require_source, .. } | Self::Command { require_source, .. } => {
                *require_source
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImproveMode {
    Propose,
    Apply,
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImproveConfig {
    pub mode: ImproveMode,
    pub interval_hours: u32,
    pub runs_per_day: u32,
    pub agent: Option<AgentConfig>,
}

impl Default for ImproveConfig {
    fn default() -> Self {
        Self {
            mode: ImproveMode::Propose,
            interval_hours: 3,
            runs_per_day: 8,
            agent: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(default)]
    mode: Mode,
    database: PathBuf,
    discord: DiscordConfig,
    channels: BTreeMap<String, ChannelMode>,
    timing: Timing,
    limits: Limits,
    filter: FilterConfig,
    agent: AgentConfig,
    improve: Option<ImproveConfig>,
}

#[derive(Clone)]
pub struct Config {
    pub root: PathBuf,
    pub database: PathBuf,
    pub knowledge: PathBuf,
    pub sources: Option<PathBuf>,
    pub instructions: String,
    /// Owner news by path. Read again for every question.
    pub notes: BTreeMap<String, String>,
    pub mode: Mode,
    pub discord: DiscordConfig,
    pub channels: BTreeMap<String, ChannelMode>,
    pub timing: Timing,
    pub limits: Limits,
    pub filter: FilterConfig,
    pub agent: AgentConfig,
    pub improve: Option<ImproveConfig>,
}

impl Config {
    pub fn load(dir: impl AsRef<Path>) -> Result<Self> {
        let root = dir
            .as_ref()
            .canonicalize()
            .context("choose an existing community folder or run onlyifasked init")?;
        let text = read_file(&root, "onlyifasked.toml")?;
        let settings: Settings = toml::from_str(&text).map_err(|error: toml::de::Error| {
            // Display for TOML errors includes the entire offending line.
            let line = error.span().map_or(1, |span| {
                1 + text.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
            });
            let message = error.message();
            let hint = if message.starts_with("unknown field") {
                "remove the unknown setting"
            } else if message.starts_with("missing field") {
                message
            } else {
                "check the syntax, type and allowed values against the init template"
            };
            anyhow::anyhow!("onlyifasked.toml near line {line}: {hint}")
        })?;
        settings.validate()?;
        let instructions = read_file(&root, "instructions.md")?;
        ensure!(
            !instructions.trim().is_empty(),
            "add instructions to instructions.md"
        );
        let knowledge = root.join("knowledge");
        let sources = root.join("sources");
        ensure!(
            local_directory(&knowledge)?,
            "create the knowledge directory"
        );
        let sources = local_directory(&sources)?.then_some(sources);
        let database = database_path(&root, &settings.database)?;
        Ok(Self {
            root,
            database,
            knowledge,
            sources,
            instructions,
            notes: BTreeMap::new(),
            mode: settings.mode,
            discord: settings.discord,
            channels: settings.channels,
            timing: settings.timing,
            limits: settings.limits,
            filter: settings.filter,
            agent: settings.agent,
            improve: settings.improve,
        })
    }

    pub fn reply_chars(&self, m: &Message) -> usize {
        let limits = &self.limits;
        inherited(
            &limits.channel_reply_chars,
            &m.channel_id,
            m.parent_id.as_deref(),
        )
        .copied()
        .unwrap_or(limits.reply_chars)
    }

    pub fn channel_mode(&self, channel_id: &str, parent_id: Option<&str>) -> ChannelMode {
        inherited(&self.channels, channel_id, parent_id)
            .or_else(|| self.channels.get("default"))
            .copied()
            .unwrap_or(ChannelMode::Off)
    }
}

/// A thread's own setting comes before its channel's.
fn inherited<'a, T>(
    settings: &'a BTreeMap<String, T>,
    channel: &str,
    parent: Option<&str>,
) -> Option<&'a T> {
    settings
        .get(channel)
        .or_else(|| parent.and_then(|id| settings.get(id)))
}

fn read_file(root: &Path, name: &str) -> Result<String> {
    let path = root.join(name);
    ensure!(
        path.symlink_metadata().is_ok_and(|m| m.is_file()),
        "create a regular {name} file in the community folder"
    );
    fs::read_to_string(path).with_context(|| format!("make {name} readable UTF-8 text"))
}

fn local_directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => bail!(
            "use real, accessible directories inside the community folder for knowledge and sources"
        ),
    }
}

fn database_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative.file_name().is_some()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "set database to a relative file inside the community folder without '..'"
    );
    let path = root.join(relative);
    let raw_parent = path.parent().unwrap();
    if !raw_parent.exists() {
        fs::create_dir_all(raw_parent)
            .context("create the database parent directory inside the community folder")?;
    }
    let parent = raw_parent
        .canonicalize()
        .context("access the database parent directory inside the community folder")?;
    let path = parent.join(relative.file_name().unwrap());
    ensure!(
        parent.starts_with(root)
            && !path.starts_with(root.join("knowledge"))
            && !path.starts_with(root.join("sources"))
            && !path.starts_with(root.join("suggestions"))
            && !path.starts_with(root.join("notes"))
            && path != root.join("improve.md")
            && path != root.join("instructions.md")
            && path != root.join("onlyifasked.toml"),
        "keep database inside the community folder and separate from instructions, settings, knowledge and sources"
    );
    // SQLite also opens these sibling files, including on recovery.
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match fs::symlink_metadata(file) {
            Ok(meta) if meta.is_file() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => bail!("use regular files, never links, for database and SQLite sidecars"),
        }
    }
    Ok(path)
}

fn validate_env(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.as_bytes()[0].is_ascii_digit()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "use an environment variable name such as DISCORD_TOKEN in *_env and agent.env"
    );
    Ok(())
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u64>().is_ok(),
        "use quoted nonzero Discord ids for guild, staff and channel settings"
    );
    Ok(())
}

fn validate_model(model: &str, key: &str, url: Option<&str>) -> Result<()> {
    validate_env(key)?;
    ensure!(
        !model.trim().is_empty(),
        "set model to a nonempty model name"
    );
    if let Some(raw) = url {
        crate::model::base_url(raw)?;
    }
    Ok(())
}

impl Settings {
    fn validate(&self) -> Result<()> {
        validate_env(&self.discord.token_env)?;
        validate_id(&self.discord.guild)?;
        for id in self
            .discord
            .staff_users
            .iter()
            .chain(&self.discord.staff_roles)
        {
            validate_id(id)?;
        }
        ensure!(
            self.channels.contains_key("default"),
            "set channels.default to off, mention, filter, first-post, first-post-only or always"
        );
        for key in self
            .channels
            .keys()
            .filter(|k| *k != "default")
            .chain(self.limits.channel_reply_chars.keys())
        {
            validate_id(key)?;
        }
        ensure!(
            self.timing.burst_max_seconds >= self.timing.burst_seconds
                && self.timing.burst_max_seconds > 0,
            "set burst_max_seconds to a positive value at least as large as burst_seconds"
        );
        ensure!(
            self.timing.max_age_minutes > 0,
            "use a positive max_age_minutes"
        );
        ensure!(
            std::iter::once(&self.limits.reply_chars)
                .chain(self.limits.channel_reply_chars.values())
                .all(|n| (1..=2000).contains(n)),
            "set reply_chars and channel_reply_chars between 1 and 2000"
        );
        ensure!(
            (1..=100).contains(&self.limits.context_messages),
            "set context_messages between 1 and 100"
        );
        ensure!(
            (1..=64).contains(&self.limits.attachment_mb),
            "set attachment_mb between 1 and 64"
        );
        ensure!(
            self.limits.retention_days > 0,
            "use a positive retention_days"
        );
        ensure!(
            (0.0..=1.0).contains(&self.filter.threshold),
            "set filter.threshold between 0 and 1"
        );
        crate::model::classifier(&self.filter.provider)?;
        ensure!(
            self.filter.api.is_none() || self.filter.provider == "openai",
            "filter.api requires provider openai"
        );
        ensure!(
            self.filter
                .question
                .as_ref()
                .is_none_or(|s| !s.trim().is_empty()),
            "set filter.question to a nonempty question"
        );
        if self.filter.provider == "http" {
            let url = self
                .filter
                .base_url
                .as_deref()
                .context("set filter.base_url to the classifier endpoint")?;
            crate::model::base_url(url)?;
            if let Some(key) = &self.filter.api_key_env {
                validate_env(key)?;
            }
        } else {
            validate_model(
                &self.filter.model,
                self.filter
                    .api_key_env
                    .as_deref()
                    .context("set filter.api_key_env")?,
                self.filter.base_url.as_deref(),
            )?;
        }
        let token = &self.discord.token_env;
        let reserved = |name: &str| {
            name.eq_ignore_ascii_case(token) || name.eq_ignore_ascii_case(&format!("{token}_FILE"))
        };
        ensure!(
            !self.filter.api_key_env.as_deref().is_some_and(reserved),
            "use a separate filter key from the Discord token"
        );
        Self::validate_agent(&self.agent, reserved)?;
        if let Some(review) = &self.improve {
            ensure!(
                review.interval_hours > 0 && review.runs_per_day > 0,
                "set positive improve.interval_hours and improve.runs_per_day"
            );
            if let Some(agent) = &review.agent {
                Self::validate_agent(agent, reserved)?;
            }
        }
        Ok(())
    }

    fn validate_agent(agent: &AgentConfig, reserved: impl Fn(&str) -> bool) -> Result<()> {
        ensure!(
            agent.timeout_seconds() > 0,
            "use a positive agent.timeout_seconds"
        );
        match agent {
            AgentConfig::Builtin {
                provider,
                api,
                model,
                api_key_env,
                base_url,
                max_steps,
                ..
            } => {
                ensure!(
                    api.is_none() || *provider == Provider::OpenAi,
                    "agent.api requires provider openai"
                );
                ensure!(*max_steps > 0, "use a positive agent.max_steps");
                ensure!(
                    !reserved(api_key_env),
                    "use a separate agent key from the Discord token"
                );
                validate_model(model, api_key_env, base_url.as_deref())?;
            }
            AgentConfig::Command {
                isolation,
                image,
                memory_mb,
                cpus,
                pids,
                network,
                command,
                env,
                ..
            } => {
                ensure!(
                    command.first().is_some_and(|s| !s.trim().is_empty()),
                    "set agent.command to a nonempty argument list"
                );
                let min_memory = if *isolation == Isolation::Docker {
                    6
                } else {
                    1
                };
                ensure!(
                    *memory_mb >= min_memory,
                    "set agent.memory_mb to at least {min_memory}"
                );
                ensure!(
                    cpus.is_finite() && *cpus >= 0.01,
                    "set agent.cpus to at least 0.01"
                );
                ensure!(*pids > 0, "use a positive agent.pids");
                ensure!(
                    !network.eq_ignore_ascii_case("host")
                        && network
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_alphanumeric)
                        && network
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                    "set agent.network to none or a Docker network name other than host"
                );
                if *isolation == Isolation::Docker {
                    ensure!(
                        image.as_ref().is_some_and(|s| !s.is_empty()
                            && !s.starts_with('-')
                            && !s.contains(char::is_whitespace)),
                        "set agent.image to a Docker image name"
                    );
                }
                for name in env {
                    validate_env(name)?;
                    ensure!(
                        !reserved(name),
                        "remove the Discord token and its file variable from agent.env"
                    );
                }
            }
        }
        Ok(())
    }
}
