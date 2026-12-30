//! One SQLite writer. No transaction is held across an await. Run recovery
//! explicitly, once at startup, so inspecting the log cannot restart a job.
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::config::Config;
use crate::domain::{Burst, Decision, Message, Outcome, Stage, Ticket, Verdict};
use crate::gate;

pub struct Store(pub(crate) Connection);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketState {
    Waiting,
    Running,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    pub ticket_id: i64,
    pub channel_id: String,
    pub message_id: String,
    pub nonce: String,
    /// None means sending. The request might already have succeeded.
    pub sent_id: Option<String>,
    pub at: Timestamp,
}

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

// SQLite copies the database mode when creating WAL, SHM and journal files.
// Secure the database and any surviving sidecars before SQLite can use them.
#[cfg(unix)]
fn private_files(path: &Path, create: bool) -> Result<std::path::PathBuf> {
    use std::fs::{self, OpenOptions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    // SQLite's NOFOLLOW checks the whole path, including aliases like /var
    // on macOS. Resolve only the directory so file links remain visible.
    let absolute = std::path::absolute(path)?;
    let path = absolute
        .parent()
        .context("missing database directory")?
        .canonicalize()?
        .join(absolute.file_name().context("missing database name")?);

    // Closing even an unrelated descriptor for the DB or SHM releases *all*
    // this process's POSIX locks on that inode, including SQLite's WAL locks.
    if create {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            result => drop(result.context("cannot create private database")?),
        }
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let metadata = match fs::symlink_metadata(&name) {
            Err(e) if !suffix.is_empty() && e.kind() == ErrorKind::NotFound => continue,
            result => result.context("cannot inspect private database files")?,
        };
        ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "use regular database files without hard links"
        );
        if metadata.mode() & 0o077 != 0 {
            restrict(Path::new(&name), &metadata)
                .context("cannot restrict database files to their owner")?;
        }
    }
    Ok(path)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn restrict(path: &Path, expected: &std::fs::Metadata) -> Result<()> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    // O_PATH pins the inspected inode without disturbing POSIX locks.
    let file = std::fs::File::from(open(
        path,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    ensure!(
        meta.dev() == expected.dev()
            && meta.ino() == expected.ino()
            && meta.is_file()
            && meta.nlink() == 1,
        "database file changed"
    );
    std::fs::set_permissions(
        format!("/proc/self/fd/{}", file.as_raw_fd()),
        std::fs::Permissions::from_mode(meta.mode() & 0o600),
    )?;
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn restrict(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    use rustix::fs::{AtFlags, CWD, Mode, chmodat};
    use std::os::unix::fs::MetadataExt;

    chmodat(
        CWD,
        path,
        Mode::from_raw_mode((metadata.mode() & 0o600) as _),
        AtFlags::SYMLINK_NOFOLLOW,
    )?;
    Ok(())
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        #[cfg(unix)]
        let path = private_files(path.as_ref(), true)?;
        Self::init(
            Connection::open_with_flags(
                path,
                OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|_| {
                anyhow::anyhow!("could not open database, check file and directory permissions")
            })?,
        )
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    pub fn read_only(path: impl AsRef<Path>) -> Result<Self> {
        #[cfg(unix)]
        let path = private_files(path.as_ref(), false)?;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| anyhow::anyhow!("open an existing database or run the bot first"))?;
        ensure!(
            version(&db)? == 1,
            "unsupported database version, update onlyifasked"
        );
        Ok(Self(db))
    }

    fn init(mut db: Connection) -> Result<Self> {
        ensure!(
            version(&db)? <= 1,
            "database is newer than this program, update onlyifasked"
        );
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;",
        )?;
        db.set_transaction_behavior(TransactionBehavior::Immediate);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version(&tx)? == 0 {
            tx.execute_batch(include_str!("schema.sql"))?;
        }
        tx.commit()?;
        Ok(Self(db))
    }

    /// Keep a message snapshot. Start over on a question that was edited
    /// while the agent was reading it, up to a limit.
    pub fn save_message(&mut self, message: &Message, now: Timestamp) -> Result<()> {
        let tx = self.0.transaction()?;
        if let Some(old) = load_message(&tx, &message.id)?
            && gate::changed(&old, message)
        {
            erase_verdicts(&tx, &message.id)?;
            let asked = "state='running' AND id IN
                (SELECT ticket_id FROM ticket_messages WHERE message_id=? AND NOT recent)";
            silence(
                &tx,
                &format!("attempts>2 AND {asked}"),
                [&message.id],
                now,
                "edited",
            )?;
            tx.execute(
                &format!(
                    "UPDATE tickets SET state='waiting'
                    WHERE id NOT IN (SELECT ticket_id FROM posts) AND {asked}"
                ),
                [&message.id],
            )?;
        }
        tx.execute("INSERT INTO messages(id,at,body) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![message.id, message.timestamp.as_millisecond(), serde_json::to_string(message)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn message(&self, id: &str) -> Result<Option<Message>> {
        load_message(&self.0, id)
    }

    pub fn delete_message(&mut self, id: &str, now: Timestamp) -> Result<()> {
        let tx = self.0.transaction()?;
        forget(&tx, id, now)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_channel(&mut self, channel: &str, now: Timestamp) -> Result<()> {
        let tx = self.0.transaction()?;
        let ids = tx
            .prepare(
                "SELECT id FROM messages WHERE json_extract(body,'$.channel_id')=?1
                OR json_extract(body,'$.parent_id')=?1",
            )?
            .query_map([channel], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            forget(&tx, &id, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn handled(&self, id: &str) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM decisions WHERE message_id=?1)
                 OR EXISTS(SELECT 1 FROM ignored_messages WHERE id=?1)
                 OR EXISTS(SELECT 1 FROM ticket_messages WHERE message_id=?1 AND NOT recent)
                 OR EXISTS(SELECT 1 FROM tickets WHERE message_id=?1)",
            [id],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn reject_burst(
        &mut self,
        burst: &Burst,
        decision: &Decision,
        review: Option<&[Message]>,
    ) -> Result<()> {
        let tx = self.0.transaction()?;
        if record(&tx, decision)? {
            if let Some(recent) = review {
                for (context, messages) in [(false, burst.messages.as_slice()), (true, recent)] {
                    for (position, m) in messages.iter().enumerate() {
                        tx.execute(
                            "INSERT OR IGNORE INTO messages(id,at,body) VALUES(?,?,?)",
                            params![
                                m.id,
                                m.timestamp.as_millisecond(),
                                serde_json::to_string(m)?
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO screened_messages VALUES(?,?,?,?)",
                            params![decision.message_id, m.id, context, i64::try_from(position)?],
                        )?;
                    }
                }
            }
            for m in burst.messages.iter().rev().skip(1) {
                tx.execute(
                    "INSERT OR IGNORE INTO ignored_messages VALUES(?,?)",
                    params![m.id, decision.at.as_millisecond()],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The time left until staff have been quiet in this channel for long enough.
    pub(crate) fn muted(
        &self,
        channel: &str,
        now: Timestamp,
        seconds: u32,
    ) -> Result<Option<Duration>> {
        let last: Option<i64> = self.0.query_row(
            "SELECT max(at) FROM decisions WHERE channel_id=? AND reason='staff' AND stage=?",
            params![channel, serde_json::to_string(&Stage::Gate)?],
            |r| r.get(0),
        )?;
        let left = last.map(|at| at + 1000 * i64::from(seconds) - now.as_millisecond());
        Ok(left
            .and_then(|ms| u64::try_from(ms).ok())
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis))
    }

    pub(crate) fn staff_spoke(
        &mut self,
        config: &Config,
        staff: &Message,
        now: Timestamp,
    ) -> Result<()> {
        let tx = self.0.transaction()?;
        let active = tx
            .prepare(
                "SELECT tickets.id,json_extract(body,'$.author_id')
             FROM tickets JOIN messages ON messages.id=tickets.message_id
             WHERE channel_id=? AND state!='done'",
            )?
            .query_map([&staff.channel_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, author) in active {
            if gate::helps(config, staff, &author) {
                silence(&tx, "id=?", [id], now, "staff")?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A member replied first. Let the agent compare its answer with theirs.
    pub(crate) fn look_again(&mut self, id: i64, held: &str, recent: &[Message]) -> Result<()> {
        let tx = self.0.transaction()?;
        let moved = tx.execute(
            "UPDATE tickets SET state='waiting', held_reply=? WHERE id=? AND state='running'",
            params![held, id],
        )?;
        if moved == 1 {
            tx.execute(
                "DELETE FROM ticket_messages WHERE ticket_id=? AND recent",
                [id],
            )?;
            keep_messages(&tx, id, true, recent)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn tickets_last_hour(&self, user: &str, now: Timestamp) -> Result<u32> {
        usage(&self.0, Some(user), now, HOUR)
    }

    pub fn agent_runs_last_day(&self, now: Timestamp) -> Result<u32> {
        usage(&self.0, None, now, DAY)
    }

    /// Admission and accounting are atomic. None means over quota or a
    /// duplicate burst. Neither case consumes a ticket.
    pub fn enqueue(
        &mut self,
        burst: &Burst,
        recent: &[Message],
        now: Timestamp,
        user_limit: u32,
    ) -> Result<Option<i64>> {
        self.enqueue_scored(burst, recent, now, user_limit, None)
    }

    pub(crate) fn enqueue_scored(
        &mut self,
        burst: &Burst,
        recent: &[Message],
        now: Timestamp,
        user_limit: u32,
        filter_score: Option<f64>,
    ) -> Result<Option<i64>> {
        let latest = burst
            .messages
            .last()
            .context("cannot enqueue an empty burst")?;
        ensure!(
            burst
                .messages
                .iter()
                .all(|m| m.author_id == latest.author_id && m.channel_id == latest.channel_id),
            "a burst needs one author and one channel"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if usage(&tx, Some(&latest.author_id), now, HOUR)? >= user_limit {
            return Ok(None);
        }
        let inserted = tx.execute(
            "INSERT INTO tickets(channel_id,message_id,created,filter_score)
             SELECT ?1,?2,?3,?4 WHERE NOT EXISTS (SELECT 1 FROM decisions WHERE message_id=?2)
             ON CONFLICT(message_id) DO NOTHING",
            params![
                latest.channel_id,
                latest.id,
                now.as_millisecond(),
                filter_score
            ],
        )?;
        if inserted == 0 {
            return Ok(None);
        }
        let id = tx.last_insert_rowid();
        for (context, messages) in [(false, burst.messages.as_slice()), (true, recent)] {
            keep_messages(&tx, id, context, messages)?;
        }
        tx.execute(
            "INSERT INTO usage VALUES(?,?)",
            params![latest.author_id, now.as_millisecond()],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    /// Reserve a filter attempt against both windows or return a silence reason.
    pub(crate) fn reserve_filter(
        &mut self,
        user: &str,
        now: Timestamp,
        hourly: u32,
        daily: u32,
    ) -> Result<Option<&'static str>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let at = now.as_millisecond();
        if tx.query_row(
            "SELECT count(*) FROM filter_calls WHERE at>?",
            [at - DAY],
            |r| r.get::<_, u32>(0),
        )? >= daily
        {
            return Ok(Some("filter_limit"));
        }
        if tx.query_row(
            "SELECT count(*) FROM filter_calls WHERE user_id=? AND at>?",
            params![user, at - HOUR],
            |r| r.get::<_, u32>(0),
        )? >= hourly
        {
            return Ok(Some("filter_user_limit"));
        }
        tx.execute("INSERT INTO filter_calls VALUES(?,?)", params![user, at])?;
        tx.commit()?;
        Ok(None)
    }

    /// Reserve one run immediately before calling the agent, including
    /// retries and runs that time out. False means no remaining budget.
    pub fn try_agent_run(&mut self, now: Timestamp, limit: u32) -> Result<bool> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if usage(&tx, None, now, DAY)? >= limit {
            return Ok(false);
        }
        tx.execute("INSERT INTO usage VALUES(NULL,?)", [now.as_millisecond()])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn state(&self, ticket_id: i64) -> Result<Option<TicketState>> {
        let state: Option<String> = self
            .0
            .query_row("SELECT state FROM tickets WHERE id=?", [ticket_id], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(state.map(|s| match s.as_str() {
            "waiting" => TicketState::Waiting,
            "running" => TicketState::Running,
            _ => TicketState::Done,
        }))
    }

    pub fn claim_next(&mut self) -> Result<Option<Ticket>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, i64, Option<String>)> = tx
            .query_row(
                "UPDATE tickets SET state='running', attempts=attempts+1
             WHERE id=(SELECT id FROM tickets WHERE state='waiting' ORDER BY id LIMIT 1)
             RETURNING id,created,held_reply",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((id, created, held_reply)) = row else {
            return Ok(None);
        };
        let mut ticket = Ticket {
            id,
            created_at: Timestamp::from_millisecond(created)?,
            burst: Burst { messages: vec![] },
            recent: vec![],
            missing_attachments: vec![],
            held_reply,
        };
        {
            let mut query = tx.prepare(
                "SELECT recent,body FROM ticket_messages JOIN messages ON messages.id=message_id
                 WHERE ticket_id=? ORDER BY recent,position",
            )?;
            let mut rows = query.query([id])?;
            while let Some(row) = rows.next()? {
                let message = serde_json::from_str(&row.get::<_, String>(1)?)?;
                if row.get::<_, bool>(0)? {
                    ticket.recent.push(message);
                } else {
                    ticket.burst.messages.push(message);
                }
            }
        }
        ensure!(
            !ticket.burst.messages.is_empty(),
            "ticket lost its messages"
        );
        tx.commit()?;
        Ok(Some(ticket))
    }

    /// Retry an interrupted run once. Never rerun anything with a post
    /// record. Reconcile those separately using pending_posts.
    pub fn recover(&mut self, now: Timestamp) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute(
            "UPDATE tickets SET state='waiting' WHERE state='running' AND attempts=1
                    AND id NOT IN (SELECT ticket_id FROM posts)",
            [],
        )?;
        silence(&tx, "state='running'", [], now, "interrupted")?;
        tx.commit()?;
        Ok(())
    }

    pub fn cancel_waiting(&mut self, channel_id: &str, now: Timestamp) -> Result<usize> {
        let tx = self.0.transaction()?;
        let count = silence(
            &tx,
            "state='waiting' AND channel_id=?",
            [channel_id],
            now,
            "staff",
        )?;
        tx.commit()?;
        Ok(count)
    }

    /// Finish a ticket or record a decision made before admission. First
    /// decision wins, so a late worker cannot override cancellation.
    pub fn record(&mut self, decision: &Decision) -> Result<bool> {
        let tx = self.0.transaction()?;
        let inserted = record(&tx, decision)?;
        tx.commit()?;
        Ok(inserted)
    }

    pub fn recent_decisions(&self, limit: usize) -> Result<Vec<Decision>> {
        self.decisions("ORDER BY at DESC,rowid DESC LIMIT ?", i64::try_from(limit)?)
    }

    pub(crate) fn cursor(&self) -> Result<i64> {
        Ok(self
            .0
            .query_row("SELECT coalesce(max(rowid),0) FROM decisions", [], |r| {
                r.get(0)
            })?)
    }

    pub(crate) fn since(&self, cursor: i64) -> Result<Vec<Decision>> {
        self.decisions("WHERE rowid>? ORDER BY rowid", cursor)
    }

    pub(crate) fn decisions(&self, suffix: &str, arg: i64) -> Result<Vec<Decision>> {
        let mut query = self.0.prepare(&format!(
            "SELECT at,channel_id,message_id,ticket_id,stage,outcome,reason,verdict,filter_score
             FROM decisions {suffix}",
        ))?;
        let mut rows = query.query([arg])?;
        let mut decisions = vec![];
        while let Some(r) = rows.next()? {
            decisions.push(Decision {
                at: Timestamp::from_millisecond(r.get(0)?)?,
                channel_id: r.get(1)?,
                message_id: r.get(2)?,
                ticket_id: r.get(3)?,
                stage: serde_json::from_str(&r.get::<_, String>(4)?)?,
                outcome: serde_json::from_str(&r.get::<_, String>(5)?)?,
                reason: r.get(6)?,
                filter_score: r.get(8)?,
                verdict: r
                    .get::<_, Option<String>>(7)?
                    .map(|s| serde_json::from_str(&s))
                    .transpose()?,
            });
        }
        Ok(decisions)
    }

    /// The caller may send only if this returns true. The nonce and ticket
    /// are unique even across restarts. A conflict never permits a retry.
    pub fn begin_post(&self, ticket_id: i64, nonce: &str, now: Timestamp) -> Result<bool> {
        ensure!((1..=25).contains(&nonce.len()), "invalid post nonce length");
        Ok(self.0.execute(
            "INSERT OR IGNORE INTO posts(ticket_id,nonce,state,at)
            SELECT id,?,'sending',? FROM tickets WHERE id=? AND state='running'",
            params![nonce, now.as_millisecond(), ticket_id],
        )? == 1)
    }

    pub fn pending_posts(&self) -> Result<Vec<Post>> {
        self.posts("posts.state='sending' AND tickets.state='running'", [])
    }

    pub fn post(&self, ticket_id: i64) -> Result<Option<Post>> {
        Ok(self.posts("ticket_id=?", [ticket_id])?.pop())
    }

    pub fn last_post_at(&self, channel_id: &str) -> Result<Option<Timestamp>> {
        let at: Option<i64> = self.0.query_row(
            "SELECT max(at) FROM posts JOIN tickets ON tickets.id=ticket_id WHERE channel_id=?",
            [channel_id],
            |r| r.get(0),
        )?;
        at.map(Timestamp::from_millisecond)
            .transpose()
            .map_err(Into::into)
    }

    fn posts(&self, condition: &str, args: impl rusqlite::Params) -> Result<Vec<Post>> {
        let mut query = self.0.prepare(&format!(
            "SELECT ticket_id,channel_id,message_id,nonce,sent_id,at
            FROM posts JOIN tickets ON tickets.id=ticket_id WHERE {condition} ORDER BY ticket_id"
        ))?;
        let mut rows = query.query(args)?;
        let mut result = vec![];
        while let Some(r) = rows.next()? {
            result.push(Post {
                ticket_id: r.get(0)?,
                channel_id: r.get(1)?,
                message_id: r.get(2)?,
                nonce: r.get(3)?,
                sent_id: r.get(4)?,
                at: Timestamp::from_millisecond(r.get(5)?)?,
            });
        }
        Ok(result)
    }

    /// Confirm delivery and finish the ticket in a single transaction.
    pub fn mark_sent(&mut self, ticket_id: i64, sent_id: &str, now: Timestamp) -> Result<()> {
        self.confirm_post(ticket_id, sent_id, now, None)
    }

    pub(crate) fn confirm_post(
        &mut self,
        ticket_id: i64,
        sent_id: &str,
        now: Timestamp,
        verdict: Option<Verdict>,
    ) -> Result<()> {
        let tx = self.0.transaction()?;
        let (channel_id, message_id) = tx.query_row(
            "SELECT channel_id,message_id FROM tickets WHERE id=?",
            [ticket_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(tx.execute("UPDATE posts SET state='sent',sent_id=?,at=? WHERE ticket_id=? AND state='sending'",
            params![sent_id, now.as_millisecond(), ticket_id])? == 1, "no pending post for this ticket");
        ensure!(
            record(
                &tx,
                &Decision {
                    at: now,
                    channel_id,
                    message_id,
                    ticket_id: Some(ticket_id),
                    filter_score: None,
                    stage: Stage::Delivery,
                    outcome: Outcome::Sent,
                    reason: "sent".into(),
                    verdict
                }
            )?,
            "ticket already finished"
        );
        tx.commit()?;
        Ok(())
    }

    pub fn prune(&mut self, now: Timestamp, retention_days: u32) -> Result<()> {
        let cutoff = now.as_millisecond() - i64::from(retention_days) * DAY;
        let tx = self.0.transaction()?;
        // Record expirations before removing rows so new decisions always
        // sort after the observer's previous cursor, even on an empty log.
        silence(
            &tx,
            "state!='done' AND (created<?1 OR id IN
                (SELECT ticket_id FROM ticket_messages JOIN messages ON messages.id=message_id
                 WHERE at<?1 AND NOT recent))",
            [cutoff],
            now,
            "expired",
        )?;
        tx.execute(
            "DELETE FROM improvements WHERE at<? AND state NOT IN ('applying','undoing','running')",
            [cutoff],
        )?;
        tx.execute("DELETE FROM decisions WHERE at<?", [cutoff])?;
        tx.execute(
            "UPDATE decisions SET verdict=NULL WHERE ticket_id IN
                 (SELECT ticket_id FROM ticket_messages JOIN messages ON messages.id=message_id WHERE at<?1)
             OR ticket_id IN (SELECT id FROM tickets WHERE created<?1)", [cutoff])?;
        tx.execute(
            "DELETE FROM tickets WHERE created<? AND state='done'",
            [cutoff],
        )?;
        tx.execute("DELETE FROM messages WHERE at<?", [cutoff])?;
        tx.execute("DELETE FROM ignored_messages WHERE at<?", [cutoff])?;
        tx.execute("DELETE FROM usage WHERE at<?", [cutoff])?;
        tx.execute(
            "DELETE FROM filter_calls WHERE at<=?",
            [now.as_millisecond() - DAY],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

fn usage(db: &Connection, user: Option<&str>, now: Timestamp, window: i64) -> Result<u32> {
    Ok(db.query_row(
        "SELECT count(*) FROM usage WHERE user_id IS ? AND at>?",
        params![user, now.as_millisecond() - window],
        |r| r.get(0),
    )?)
}

fn keep_messages(db: &Connection, ticket: i64, recent: bool, messages: &[Message]) -> Result<()> {
    for (position, m) in messages.iter().enumerate() {
        db.execute(
            "INSERT INTO messages(id,at,body) VALUES(?,?,?) ON CONFLICT(id) DO NOTHING",
            params![
                m.id,
                m.timestamp.as_millisecond(),
                serde_json::to_string(m)?
            ],
        )?;
        db.execute(
            "INSERT INTO ticket_messages VALUES(?,?,?,?)",
            params![ticket, m.id, recent, i64::try_from(position)?],
        )?;
    }
    Ok(())
}

fn load_message(db: &Connection, id: &str) -> Result<Option<Message>> {
    let json: Option<String> = db
        .query_row("SELECT body FROM messages WHERE id=?", [id], |r| r.get(0))
        .optional()?;
    Ok(json.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn forget(db: &Connection, id: &str, now: Timestamp) -> Result<()> {
    erase_verdicts(db, id)?;
    silence(
        db,
        "state!='done' AND id IN
            (SELECT ticket_id FROM ticket_messages WHERE message_id=? AND NOT recent)",
        [id],
        now,
        "deleted",
    )?;
    db.execute("DELETE FROM messages WHERE id=?", [id])?;
    db.execute(
        "INSERT OR IGNORE INTO ignored_messages VALUES(?,?)",
        params![id, now.as_millisecond()],
    )?;
    Ok(())
}

fn erase_verdicts(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "UPDATE decisions SET verdict=NULL WHERE message_id=?1 OR ticket_id IN (SELECT ticket_id FROM posts WHERE sent_id=?1) OR ticket_id IN
        (SELECT ticket_id FROM ticket_messages WHERE message_id=?1)",
        [id],
    )?;
    Ok(())
}

fn silence(
    db: &Connection,
    condition: &str,
    args: impl rusqlite::Params,
    now: Timestamp,
    reason: &str,
) -> Result<usize> {
    let mut query = db.prepare(&format!(
        "SELECT id,channel_id,message_id FROM tickets WHERE {condition}
        AND id NOT IN (SELECT ticket_id FROM posts)"
    ))?;
    let tickets = query
        .query_map(args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut count = 0;
    for (ticket_id, channel_id, message_id) in tickets {
        count += usize::from(record(
            db,
            &Decision {
                at: now,
                channel_id,
                message_id,
                ticket_id: Some(ticket_id),
                filter_score: None,
                stage: Stage::Queue,
                outcome: Outcome::Silent,
                reason: reason.into(),
                verdict: None,
            },
        )?);
    }
    Ok(count)
}

fn record(db: &Connection, d: &Decision) -> Result<bool> {
    if let Some(id) = d.ticket_id {
        let matches: bool = db.query_row(
            // An edit sends the ticket back to waiting. A late verdict on the
            // old text must not finish it.
            "SELECT EXISTS(SELECT 1 FROM tickets WHERE id=? AND message_id=? AND channel_id=?
                AND (state='running' OR (state='waiting' AND ?)))",
            params![id, d.message_id, d.channel_id, d.verdict.is_none()],
            |r| r.get(0),
        )?;
        if !matches {
            return Ok(false);
        }
    } else {
        ensure!(
            d.verdict.is_none(),
            "a private verdict must belong to a ticket"
        );
        // A redelivered event can fail the gate while its first copy is
        // still in flight. Leave the final decision to the ticket owner.
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tickets WHERE message_id=?)",
            [&d.message_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
    }
    let verdict = d.verdict.as_ref().map(serde_json::to_string).transpose()?;
    let inserted = db.execute(
        "INSERT INTO decisions(message_id,ticket_id,channel_id,at,stage,outcome,reason,verdict,filter_score)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,coalesce((SELECT filter_score FROM tickets WHERE id=?2),?9)) ON CONFLICT DO NOTHING",
        params![
            d.message_id,
            d.ticket_id,
            d.channel_id,
            d.at.as_millisecond(),
            serde_json::to_string(&d.stage)?,
            serde_json::to_string(&d.outcome)?,
            d.reason,
            verdict,
            d.filter_score
        ],
    )?;
    if inserted == 1
        && let Some(id) = d.ticket_id
    {
        db.execute("UPDATE tickets SET state='done' WHERE id=?", [id])?;
    }
    Ok(inserted == 1)
}
