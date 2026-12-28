//! Commit intent to SQLite before the first rename. Recovery restores
//! preimages, including notes, and never overwrites a third version.
use std::fs::File;
use std::io::{self, Write};

use anyhow::{Context, Result, ensure};
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, OpenOptions};
use rusqlite::{Connection, OptionalExtension, params};

use super::edits::{self, Plan, Texts};
use crate::agent::files::{self, TEXT_BYTES};
use crate::config::Config;
use crate::store::Store;

fn lock(config: &Config, extension: &str) -> Result<File> {
    let path = config.database.with_extension(extension);
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

// A review may wait for a model for minutes. Only publication needs to
// exclude answers, so keep these two locks separate.
pub(super) fn reserve(config: &Config) -> Result<File> {
    let file = lock(config, "improve.lock")?;
    // A child process started elsewhere in the bot holds a copy of our open
    // files until its program starts. Give a finished pass time to let go.
    for _ in 0..20 {
        if file.try_lock().is_ok() {
            return Ok(file);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    anyhow::bail!("another improvement is running")
}

pub(crate) fn reader(config: &Config) -> Result<File> {
    let file = lock(config, "documents.lock")?;
    file.lock_shared()?;
    if config.database.exists() {
        let store = Store::read_only(&config.database)?;
        ensure!(interrupted(&store.0)?.is_none(), "interrupted file update");
    }
    Ok(file)
}

pub(super) fn interrupted(db: &Connection) -> Result<Option<(i64, String)>> {
    Ok(db
        .query_row(
            "SELECT id,state FROM improvements WHERE state IN ('applying','undoing')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub(super) fn load(db: &Connection, id: i64) -> Result<(Plan, Texts)> {
    let (plan, notes): (String, String) = db.query_row(
        "SELECT report,notes FROM improvements WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((serde_json::from_str(&plan)?, serde_json::from_str(&notes)?))
}

struct Change {
    path: String,
    from: Option<String>,
    to: Option<String>,
}

impl Change {
    fn check(&self, root: &Dir, repairing: bool) -> Result<bool> {
        let (dir, name) = files::parent(root, &self.path)?;
        let current = edits::read(&dir, name, TEXT_BYTES)?;
        if repairing && current == self.to {
            return Ok(false);
        }
        ensure!(current == self.from, "file has changed");
        Ok(true)
    }

    fn write(&self, root: &Dir) -> Result<()> {
        let (dir, name) = files::parent(root, &self.path)?;
        if let Some(text) = &self.to {
            let tmp = format!(
                ".improve-{:016x}",
                getrandom::u64().map_err(|_| io::Error::from(io::ErrorKind::Other))?
            );
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = dir.open_with(&tmp, &opts)?;
            let result = (|| -> Result<()> {
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                drop(file);
                self.check(root, false)?;
                dir.rename(&tmp, &dir, name)?;
                Ok(())
            })();
            if result.is_err() {
                let _ = dir.remove_file(&tmp);
            }
            result?;
        } else {
            self.check(root, false)?;
            dir.remove_file(name)?;
        }
        #[cfg(unix)]
        dir.open(".")?.sync_all()?;
        Ok(())
    }
}

fn changes(plan: Plan, notes: Texts, undo: bool) -> Result<Vec<Change>> {
    let mut result = vec![];
    for edit in plan.report.edits {
        let from = plan.before.get(&edit.path).cloned();
        let to = Some(edit.replace(from.as_ref())?);
        result.push(Change {
            path: edit.path,
            from,
            to,
        });
    }
    for name in plan.report.handled_notes {
        ensure!(
            files::component(&name) && !name.contains('/') && name.ends_with(".md"),
            "invalid note"
        );
        let body = notes.get(&name).context("missing note")?.clone();
        result.push(Change {
            path: format!("notes/done/{name}"),
            from: None,
            to: Some(body.clone()),
        });
        result.push(Change {
            path: format!("notes/{name}"),
            from: Some(body),
            to: None,
        });
    }
    if undo {
        result.reverse();
        for change in &mut result {
            std::mem::swap(&mut change.from, &mut change.to);
        }
    }
    Ok(result)
}

fn rollback(db: &Connection, root: &Dir) -> Result<()> {
    if let Some((id, state)) = interrupted(db)? {
        let (plan, notes) = load(db, id)?;
        let applying = state == "applying";
        for change in changes(plan, notes, applying)? {
            if change.check(root, true)? {
                change.write(root)?;
            }
        }
        let restored = if applying { "proposed" } else { "applied" };
        db.execute(
            "UPDATE improvements SET state=? WHERE id=?",
            params![restored, id],
        )?;
    }
    Ok(())
}

pub(super) fn recover(config: &Config, db: &Connection, root: &Dir) -> Result<()> {
    if interrupted(db)?.is_some() {
        let guard = lock(config, "documents.lock")?;
        guard.lock()?;
        rollback(db, root)?;
    }
    db.execute(
        "UPDATE improvements SET state='failed' WHERE state='running'",
        [],
    )?;
    super::suggestions::export(db, root)
}

pub(super) fn publish(
    config: &Config,
    db: &Connection,
    root: &Dir,
    id: i64,
    undo: bool,
) -> Result<()> {
    let (plan, notes) = load(db, id)?;
    let guard = lock(config, "documents.lock")?;
    guard.lock()?;
    if !undo {
        ensure!(
            plan.policy == edits::owner(root, "improve.md")?,
            "owner rules changed"
        );
        if !plan.report.handled_notes.is_empty() {
            let inbox = root.open_dir_nofollow("notes")?;
            if let Err(e) = inbox.create_dir("done")
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
        }
    }
    let changes = changes(plan, notes, undo)?;
    for change in &changes {
        change.check(root, false)?;
    }
    let (from, writing, to) = if undo {
        ("applied", "undoing", "undone")
    } else {
        ("proposed", "applying", "applied")
    };
    ensure!(
        db.execute(
            "UPDATE improvements SET state=? WHERE id=? AND state=?",
            params![writing, id, from]
        )? == 1,
        "wrong pass state"
    );
    let result = (|| -> Result<()> {
        for change in changes {
            change.write(root)?;
        }
        db.execute(
            "UPDATE improvements SET state=? WHERE id=?",
            params![to, id],
        )?;
        Ok(())
    })();
    if result.is_err() {
        rollback(db, root)?;
    }
    result
}

pub(super) fn create(dir: &Dir, name: String, text: String) -> Result<()> {
    Change {
        path: name,
        from: None,
        to: Some(text),
    }
    .write(dir)
}
