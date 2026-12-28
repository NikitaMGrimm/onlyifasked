use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use onlyifasked::config::{Config, Mode, Secret};
use onlyifasked::discord::{self, Discord};
use onlyifasked::filter::ModelFilter;
use onlyifasked::pipeline::{Pipeline, StreamError};
use onlyifasked::ports::{PortError, PortResult, SystemClock};
use onlyifasked::store::Store;
use onlyifasked::{agent, improve, outbox};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

use super::check::discord_fix;
use super::output::print_decision;

struct InstanceLock {
    _file: File,
}
impl InstanceLock {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("lock {}", path.display()))?;
        #[cfg(unix)]
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |_| anyhow::anyhow!("another onlyifasked process is already using this database"),
        )?;
        Ok(Self { _file: file })
    }
}

pub(super) async fn run(dir: &Path) -> Result<()> {
    let config = Config::load(dir)?;
    println!(
        "Mode: {}",
        if config.mode == Mode::DryRun {
            "dry run"
        } else {
            "live"
        }
    );
    let lock = InstanceLock::acquire(&config.database.with_extension("lock"))?;
    let mut store = Store::open(&config.database).map_err(local_error)?;
    improve::recover(&config)
        .map_err(|_| anyhow::anyhow!("could not recover an interrupted improvement"))?;
    let token = Secret::load(&config.discord.token_env).context("Discord token is unavailable")?;
    let filter = ModelFilter::load(&config.filter, &config.discord)?;
    let agent = agent::new(&config)?;
    let clock = SystemClock;
    let shutdown = Arc::new(Notify::new());
    let signal = shutdown.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        signal.notify_one();
    });
    let preflight = tokio::select! {
        _ = shutdown.notified() => return Ok(()),
        result = preflight(async || discord::preflight(&config, &token).await) =>
            result.map_err(|error| anyhow::anyhow!("Discord preflight failed: {}", discord_fix(error)))?,
    };
    ensure!(
        preflight.message_content,
        "Discord rejected Message Content Intent. Enable it in the Developer Portal."
    );
    ensure!(
        preflight.in_guild,
        "Discord preflight failed. Invite the bot to the configured server."
    );
    for channel in &preflight.channels {
        ensure!(
            channel.view && channel.read_history && channel.send && channel.send_in_threads,
            "Discord preflight failed for channel {}. Grant View Channel, Read Message History, Send Messages and Send Messages in Threads.",
            channel.channel_id
        );
    }
    reconnect(&shutdown, async || {
        let chat = Discord::new(&config, &token)
            .map_err(|_| anyhow::anyhow!("could not start Discord gateway"))?;
        let pipeline = Pipeline::new(&config, &mut store, &chat, &filter, &*agent, &clock);
        let answers = pipeline.run(shutdown.notified(), |decision| {
            print_decision(decision, None, config.mode == Mode::DryRun);
        });
        let reviews = async {
            if config.improve.is_some() {
                let reviewer = agent::Improver(config.clone());
                improve::schedule(&config, &chat, &reviewer, &clock).await;
            }
            std::future::pending::<()>().await;
        };
        let outbox = async {
            if config.mode == Mode::Live {
                let gap = Duration::from_secs(config.timing.channel_gap_seconds.into());
                outbox::watch(&config.root, &chat, gap).await;
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            result = answers => result,
            _ = reviews => unreachable!(),
            _ = outbox => unreachable!(),
        }
    })
    .await?;
    drop(lock);
    Ok(())
}

async fn preflight(
    mut check: impl AsyncFnMut() -> PortResult<discord::Preflight>,
) -> PortResult<discord::Preflight> {
    let mut delay = 1;
    loop {
        match check().await {
            Err(PortError::Timeout | PortError::Unavailable) => {
                eprintln!("Discord is unreachable. Retrying in {delay}s.");
                sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
            result => return result,
        }
    }
}

async fn reconnect(shutdown: &Notify, mut session: impl AsyncFnMut() -> Result<()>) -> Result<()> {
    let mut delay = 1;
    loop {
        let start = Instant::now();
        let Err(error) = session().await else {
            return Ok(());
        };
        let Some(StreamError(cause)) = error.downcast_ref() else {
            return Err(local_error(error));
        };
        if *cause == PortError::Denied {
            anyhow::bail!(
                "Discord rejected the connection. Check the bot token and enable the required intents."
            );
        }
        if start.elapsed() >= Duration::from_secs(60) {
            delay = 1;
        }
        eprintln!("Discord event stream broke ({cause}). Reconnecting in {delay}s.");
        tokio::select! {
            _ = shutdown.notified() => return Ok(()),
            _ = sleep(Duration::from_secs(delay)) => {}
        }
        delay = (delay * 2).min(30);
    }
}

// SQLite diagnostics and decoding errors can include the offending data.
fn local_error(error: anyhow::Error) -> anyhow::Error {
    if let Some(sqlite) = error.downcast_ref::<rusqlite::Error>() {
        return match sqlite.sqlite_error() {
            Some(code) => anyhow::anyhow!("database failure: {code}"),
            None => {
                anyhow::anyhow!("database failure, check the database and available disk space")
            }
        };
    }
    if error.is::<serde_json::Error>() {
        return anyhow::anyhow!("could not decode a stored record, check the database");
    }
    error.context("could not run the support agent")
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn startup_retries_network_errors_but_stops_on_denial() {
        let start = Instant::now();
        let mut errors = [
            PortError::Unavailable,
            PortError::Timeout,
            PortError::Denied,
        ]
        .into_iter();
        let result = preflight(async || Err(errors.next().unwrap())).await;
        assert_eq!(result.unwrap_err(), PortError::Denied);
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn database_failure_stops_the_process_without_retrying_or_printing_data() {
        let start = Instant::now();
        let mut failure = Some(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            Some("private text".into()),
        ));
        let error = reconnect(&Notify::new(), async || {
            Err(failure.take().expect("retried a database failure").into())
        })
        .await
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("database") && text.contains("full"), "{text}");
        assert!(!text.contains("private text"));
        assert!(start.elapsed().is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_stream_resets_the_reconnect_delay() {
        let start = Instant::now();
        let mut runs = [0, 0, 60].into_iter();
        reconnect(&Notify::new(), async || {
            let Some(seconds) = runs.next() else {
                return Ok(());
            };
            if seconds != 0 {
                sleep(Duration::from_secs(seconds)).await;
            }
            Err(StreamError(PortError::Unavailable).into())
        })
        .await
        .unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(64));
    }
}
