use std::collections::{BTreeMap, HashSet};
use std::io;

use anyhow::{Context, Result, ensure};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{
    files::{self, Files, TEXT_BYTES},
    links,
};
use crate::config::Config;

pub(super) type Texts = BTreeMap<String, String>;
pub(super) const OWNER_LIMIT: usize = 32 * 1024;
const NOTES: usize = 48;
const NOTES_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub summary: String,
    pub edits: Vec<Edit>,
    pub handled_notes: Vec<String>,
    pub suggestions: Vec<super::suggestions::Suggestion>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub path: String,
    pub old: String,
    pub new: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Plan {
    pub report: Report,
    pub before: Texts,
    pub policy: String,
}

pub(super) fn read(dir: &Dir, name: &str, limit: usize) -> Result<Option<String>> {
    match files::bytes(dir, name, limit) {
        Ok(data) => {
            let text = String::from_utf8(data)?;
            ensure!(plain(&text), "expected plain text");
            Ok(Some(text))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn plain(s: &str) -> bool {
    !s.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub(super) fn owner(root: &Dir, name: &str) -> Result<String> {
    read(root, name, OWNER_LIMIT)?
        .filter(|s| !s.trim().is_empty())
        .context("missing or empty owner file")
}

pub(super) fn notes(root: &Dir) -> Result<Texts> {
    let dir = match root.open_dir_nofollow("notes") {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Texts::new()),
        Err(e) => return Err(e.into()),
    };
    let mut names = vec![];
    for entry in dir.entries()? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.ends_with(".md") && files::component(&name) {
            names.push((entry.metadata()?.modified()?.into_std(), name));
        }
    }
    // Oldest first. The others wait until a review has filed these.
    names.sort_unstable();
    let mut notes = Texts::new();
    let mut left = NOTES_BYTES;
    let mut waiting = 0;
    for (_, name) in names {
        let size = dir.symlink_metadata(&name)?.len();
        if notes.len() >= NOTES || size > left as u64 {
            waiting += 1;
        } else if let Some(body) = read(&dir, &name, left)? {
            left -= body.len();
            notes.insert(name, body);
        }
    }
    if waiting > 0 {
        tracing::warn!("{waiting} file(s) in notes/ don't fit and wait for the next review.");
    }
    Ok(notes)
}

// Take the baseline before contacting the model, including files it may
// choose to edit through a command agent. The search budget bounds memory.
pub(super) fn snapshot(config: &Config, root: &Dir) -> Result<Texts> {
    let mut texts = Texts::new();
    texts.insert("instructions.md".into(), owner(root, "instructions.md")?);
    let mut cfg = config.clone();
    cfg.sources = None;
    Files::open(&cfg, None)?.scan(None, |path, text| {
        if allowed(path) {
            texts.insert(path.into(), text.into());
        }
        Ok(())
    })?;
    Ok(texts)
}

fn allowed(path: &str) -> bool {
    path == "instructions.md"
        || (path.starts_with("knowledge/")
            && (path.ends_with(".md") || path.ends_with(".txt"))
            && path.len() <= 512
            && path.split('/').count() <= 18
            && path.split('/').all(|part| {
                files::component(part)
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_. ".contains(&c))
            }))
}

impl Edit {
    pub fn replace(&self, before: Option<&String>) -> Result<String> {
        ensure!(
            allowed(&self.path) && self.new != self.old && plain(&self.new),
            "the change is empty or not plain text"
        );
        let text = if let Some(text) = before {
            ensure!(
                !self.old.trim().is_empty()
                    && text.find(&self.old).is_some()
                    && text.find(&self.old) == text.rfind(&self.old),
                "`old` must match exactly one place"
            );
            text.replacen(&self.old, &self.new, 1)
        } else {
            ensure!(
                self.old.is_empty() && self.path.starts_with("knowledge/"),
                "this file does not exist, or `old` is not empty"
            );
            self.new.clone()
        };
        let limit = if self.path == "instructions.md" {
            OWNER_LIMIT
        } else {
            TEXT_BYTES
        };
        ensure!(
            text.len() <= limit && !text.trim().is_empty() && plain(&text),
            "the file would be empty or too large"
        );
        Ok(text)
    }
}

const MENTIONS: [&str; 4] = ["<@", "<#", "@everyone", "@here"];

fn long_ids(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|digits| digits.len() >= 15)
}

/// Mentions and IDs the owner's documents already use, such as channel links.
struct Known {
    ids: HashSet<String>,
    mentions: Vec<&'static str>,
}

impl Known {
    fn new(texts: &Texts) -> Self {
        Self {
            ids: texts
                .values()
                .flat_map(|t| long_ids(t))
                .map(Into::into)
                .collect(),
            mentions: MENTIONS
                .into_iter()
                .filter(|m| texts.values().any(|t| t.contains(m)))
                .collect(),
        }
    }

    fn private(&self, text: &str) -> bool {
        long_ids(text).any(|id| !self.ids.contains(id))
            || MENTIONS
                .iter()
                .any(|m| text.contains(m) && !self.mentions.contains(m))
    }
}

pub(super) fn validate(
    config: &Config,
    output: Value,
    mut snapshot: Texts,
    policy: String,
    notes: &Texts,
    staff: &[String],
) -> Result<Plan> {
    ensure!(
        output.is_object()
            && output["edits"]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_object))
            && output["suggestions"]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_object)),
        "invalid report"
    );
    let report: Report =
        serde_json::from_value(output).map_err(|_| anyhow::anyhow!("invalid report"))?;
    ensure!(
        !report.summary.trim().is_empty() && report.summary.len() <= 1024,
        "the summary is empty or over 1024 bytes"
    );
    ensure!(
        report.suggestions.len() <= 3 && report.edits.len() <= 3,
        "more than three edits or suggestions"
    );
    let mut seen = HashSet::new();
    for note in &report.handled_notes {
        ensure!(
            notes.contains_key(note) && seen.insert(note),
            "unknown or repeated name in handled_notes"
        );
    }
    let known = Known::new(&snapshot);
    // "setup.md" could be a web address, but not when a file has that name.
    let names: Vec<String> = snapshot
        .keys()
        .chain(notes.keys())
        .map(|path| path.rsplit('/').next().unwrap_or(path).to_owned())
        .collect();
    let mut before = Texts::new();
    let mut paths = HashSet::new();
    let mut changed = Vec::new();
    let mut size = 0;
    for edit in &report.edits {
        size += edit.old.len() + edit.new.len();
        ensure!(
            size <= 16 * 1024 && paths.insert(edit.path.to_ascii_lowercase()),
            "more than 16 KiB of edits, or two for one file"
        );
        ensure!(
            allowed(&edit.path),
            "an edit has a path that is not allowed"
        );
        let original = snapshot.remove(&edit.path);
        let text = edit
            .replace(original.as_ref())
            .map_err(|e| anyhow::anyhow!("{}: {e}", edit.path))?;
        let pos = original
            .as_ref()
            .and_then(|s| s.find(&edit.old))
            .unwrap_or(0);
        // Inspect the resulting lines, not just inserted bytes. Deleting a
        // space or changing one letter can create a new invite or hostname.
        let start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
        let end = pos + edit.new.len();
        let end = text[end..].find('\n').map_or(text.len(), |i| end + i);
        let span = &text[start..end];
        ensure!(
            span.len() <= 64 * 1024 && !known.private(&edit.path),
            "unsafe text"
        );
        changed.push(span.to_owned());
        if let Some(original) = original {
            before.insert(edit.path.clone(), original);
        }
    }
    let mut pending = HashSet::new();
    for span in changed.iter().chain(
        report
            .suggestions
            .iter()
            .flat_map(|s| [&s.title, &s.change, &s.why]),
    ) {
        ensure!(
            !known.private(span),
            "a changed line or suggestion has a mention or a long ID that no document has"
        );
        pending.extend(
            links::targets(span)
                .context("a changed line or suggestion has a link that is not written plainly")?,
        );
    }
    for evidence in notes
        .values()
        .chain(&names)
        .chain(staff)
        .chain(before.get("instructions.md"))
        .chain(snapshot.get("instructions.md"))
    {
        links::verify_exact(&mut pending, evidence);
    }
    if !pending.is_empty() {
        Files::open(config, None)?.scan(None, |_, text| {
            links::verify_exact(&mut pending, text);
            Ok(())
        })?;
    }
    if let Some(address) = pending.iter().next() {
        anyhow::bail!("no document, note or staff message contains {address}");
    }
    Ok(Plan {
        report,
        before,
        policy,
    })
}
