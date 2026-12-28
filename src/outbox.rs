//! Replies written by other programs, one JSON file each in `outbox/`.
//! Move a file away before posting it, so that a crash never posts twice.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::ports::{Chat, PortError};

const MAX_BYTES: u64 = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    channel: String,
    message: String,
    text: String,
}

fn waiting(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        entries => entries?,
    };
    let mut files = vec![];
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && path.extension().is_some_and(|e| e == "json") {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn take(path: &Path) -> io::Result<(PathBuf, Option<Reply>)> {
    let done = path.with_file_name("done");
    fs::create_dir_all(&done)?;
    let done = done.join(path.file_name().unwrap_or_default());
    fs::rename(path, &done)?;
    let small = fs::metadata(&done)?.len() <= MAX_BYTES;
    let reply = small
        .then(|| fs::read(&done))
        .transpose()?
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Ok((done, reply))
}

async fn post(chat: &dyn Chat, name: &Path, reply: &Reply) -> Result<String, &'static str> {
    if reply.text.trim().is_empty() || reply.text.chars().count() > 2000 {
        return Err("text must have 1 to 2000 characters");
    }
    let reason = |error| match error {
        PortError::Denied => "Discord denied access",
        PortError::Invalid => "invalid channel or message",
        _ => "Discord is unavailable",
    };
    let found = chat.message(&reply.channel, &reply.message).await;
    if found.map_err(reason)?.is_none() {
        return Err("the message no longer exists");
    }
    let mut hash = DefaultHasher::new();
    (name, &reply.text).hash(&mut hash);
    let nonce = format!("out-{:016x}", hash.finish());
    chat.reply(&reply.channel, &reply.message, &reply.text, &nonce)
        .await
        .map_err(|_| "unconfirmed, check the channel before trying again")
}

/// Post what is waiting, oldest name first, and note the result in each file.
pub async fn deliver(root: &Path, chat: &dyn Chat, gap: Duration) -> io::Result<()> {
    for path in waiting(&root.join("outbox"))? {
        let (path, reply) = take(&path)?;
        let result = match &reply {
            Some(reply) => post(chat, &path, reply).await,
            None => Err("expected channel, message and text as strings"),
        };
        if let Err(reason) = result {
            tracing::warn!("Could not post {}: {reason}.", path.display());
        }
        let mut record: Value = serde_json::from_slice(&fs::read(&path)?).unwrap_or(json!({}));
        if let Some(record) = record.as_object_mut() {
            match &result {
                Ok(id) => record.insert("sent".into(), json!(id)),
                Err(reason) => record.insert("failed".into(), json!(reason)),
            };
        }
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, record.to_string())?;
        fs::rename(temporary, path)?;
        if result.is_ok() {
            tokio::time::sleep(gap).await;
        }
    }
    Ok(())
}

pub async fn watch(root: &Path, chat: &dyn Chat, gap: Duration) {
    loop {
        if let Err(error) = deliver(root, chat, gap).await {
            tracing::warn!("Could not read outbox/: {}.", error.kind());
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
