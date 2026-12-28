use std::collections::HashSet;
use std::io;

use anyhow::{Result, ensure};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use jiff::Timestamp;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{edits, journal};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Suggestion {
    pub title: String,
    pub change: String,
    pub why: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Item {
    id: String,
    time: Timestamp,
    state: String,
    #[serde(flatten)]
    suggestion: Suggestion,
}

pub(super) fn recent(root: &Dir) -> Result<Vec<Item>> {
    let dir = match root.open_dir_nofollow("suggestions") {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut names = vec![];
    for entry in dir.entries()? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        if name.ends_with(".json") && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort_unstable();
    let mut items = vec![];
    let mut closed = 0;
    for name in names.iter().rev().take(512) {
        let Some(text) = edits::read(&dir, name, 8192)? else {
            continue;
        };
        let item: Item = serde_json::from_str(&text)?;
        if item.state != "open" {
            ensure!(
                matches!(item.state.as_str(), "done" | "declined"),
                "unknown suggestion state"
            );
            if closed >= 12 {
                continue;
            }
            closed += 1;
        }
        items.push(item);
        if items.len() >= 32 {
            break;
        }
    }
    Ok(items)
}

pub(super) fn deduplicate(report: &mut edits::Report, items: &[Item]) -> Result<()> {
    let mut titles: HashSet<_> = items
        .iter()
        .map(|i| i.suggestion.title.trim().to_lowercase())
        .collect();
    for s in &report.suggestions {
        ensure!(
            s.title.len() <= 120
                && s.change.len() <= 1024
                && s.why.len() <= 512
                && [&s.title, &s.change, &s.why]
                    .iter()
                    .all(|field| !field.trim().is_empty() && !field.contains(char::is_control)),
            "a suggestion field is empty, too long or has line breaks"
        );
    }
    report
        .suggestions
        .retain(|s| titles.insert(s.title.trim().to_lowercase()));
    Ok(())
}

// The report is the outbox. A crash may leave some files published.
// Never replace a file an external consumer may already have updated.
pub(super) fn export(db: &Connection, root: &Dir) -> Result<()> {
    let mut pending = db.prepare("SELECT id,at FROM improvements WHERE exported=0 AND state IN ('proposed','applied','unchanged','undone') ORDER BY id")?;
    let mut rows = pending.query([])?;
    while let Some(row) = rows.next()? {
        let pass: i64 = row.get(0)?;
        let time = Timestamp::from_millisecond(row.get(1)?)?;
        let (plan, _) = journal::load(db, pass)?;
        for (index, suggestion) in plan.report.suggestions.into_iter().enumerate() {
            if let Err(e) = root.create_dir("suggestions")
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
            let dir = root.open_dir_nofollow("suggestions")?;
            let id = format!("{pass:016}-{}", index + 1);
            let name = format!("{id}.json");
            if edits::read(&dir, &name, 8192)?.is_none() {
                let item = Item {
                    id,
                    time,
                    state: "open".into(),
                    suggestion,
                };
                journal::create(&dir, name, serde_json::to_string_pretty(&item)?)?;
            }
        }
        db.execute("UPDATE improvements SET exported=1 WHERE id=?", [pass])?;
    }
    Ok(())
}
