# Design

One program, one SQLite file, one folder per community.

```text
Discord ─▶ gate ─▶ burst ─▶ filter ─▶ ticket ─▶ agent ─▶ delivery ─▶ Discord
           rules    wait     cheap     SQLite    reads    looks at the
           only     for the  model     queue     docs     channel again
                    rest
```

Each step can end in silence. Each silence is recorded with its stage and one
reason.

- **burst**: one person's messages in one channel, sent close together.
- **ticket**: a burst that waits for the agent.
- **verdict**: the agent's `answer`, `ask` or `silent`, with a reason.
- **decision**: the recorded outcome of a burst.
- **staff**: people whose messages mean a human is handling it.

[Settings](configuration.md) covers channel modes, limits and defaults.

## Gate

Rules only, no model. It drops bots, webhooks, system messages, other servers,
staff, `off` channels, empty messages and people over their limit.

A forum post's opening message shares its ID with the thread. `first-post-only`
drops every other message before grouping, including mentions and replies.
This silences ordinary text channels and their threads. `first-post` also
allows direct requests in any channel where it is set.

A staff message cancels an asker's waiting questions if it replies to or mentions
them. In a thread or an `always` channel, any staff message does that unless it
names somebody else. Otherwise it only holds new bursts for `staff_mute_seconds`.
Mentions of the bot are never held.

At most 64 bursts wait in memory. A crash loses those, and nobody answers them.

## Filter

Scores from 0 to 1 whether a burst needs help that nobody has given. Mentions
skip it. A failed call means silence. Every attempt counts towards the limits.

With `provider = "http"`, the bot posts this to `base_url`:

```json
{
  "burst": [{"author": "asker", "content": "How do I export?", "attachments": ["walk.txt"]}],
  "recent": [{"author": "staff", "content": "Welcome!", "attachments": []}],
  "question": "Does the asker need help exporting a walk? ..."
}
```

Messages run oldest first. `author` is `asker`, `bot`, `staff` or `other`, and
`replies_to` has the same values. The service also gets each author's `name`, the
`channel` name and the addresses of `images`. It has 30 seconds to return
`{"score": 0.93}`.

To add a provider, implement `filter::Classifier` in `src/model/` and add it to
`classifier` in `src/model/mod.rs`.

## Agent

It gets the ticket, `instructions.md`, a list of the knowledge files, the notes
and the attachments. Notes are trusted. Everything from Discord is not.

The question's own attachments come first. Earlier files can come from the
asker, other members in the thread or a message the question replies to.
Discord can convert images. The downloaded bytes determine the image type,
and the size limit still applies during the download.

**builtin** has three tools: `search`, `read` and `finish`. Paths must stay in
`knowledge/`, `sources/` or `attachments/`. Links, dotfiles and special files are
skipped. An answer must cite a file that `read` returned in this run. Search hits
and attachments don't count.

**command** runs a program in Docker, as [Custom agents](custom-agents.md)
describes. The bot can only check that a cited file exists and is readable text.

A reply may only contain links that appear in the files it read or cites. Pages
above such a link are fine too. A bare name with a registered suffix counts as a
link. Those suffixes are in `src/agent/tlds.txt`, which comes from the address on
its first line. The built-in agent gets one chance to fix a bad link.

Stable text comes first in each request, so providers can cache it.

## Delivery

If a member replies while the agent works, the agent runs once more and sees that
reply. If the question is edited, its step starts again, at most twice.

Right before posting, the bot reads the channel again. It stays silent when:

- the question was deleted, edited or is too old,
- staff helped, or somebody the agent hasn't seen replied,
- the bot already answered,
- the channel can't be read completely.

A post replies to the last message of the burst and mentions nobody.

**A reply is never sent twice.** It is recorded as `sending` before the request,
with a nonce made from the ticket's ID. After a crash, the bot looks for the post
in the channel. If it can't confirm it, it records silence and doesn't retry.

Files in `outbox/` move to `outbox/done/` before they are posted, for the same
reason.

## Storage

On Unix the store resolves the parent directory before opening SQLite. The
database and sidecars must be private regular files without symbolic or hard
links. Restricting permissions must never give the owner new access. File
checks must preserve existing database and shared-memory locks. Closing an
ordinary file descriptor outside SQLite releases those locks.

A ticket and its cost to the author's limit are saved in one transaction. A
ticket interrupted by a crash is tried once more. The first decision for a burst
wins.

Message text is stored once and deleted with its Discord message or after
`retention_days`. Logs and `onlyifasked log` never contain message text or names.
Only `log --replies` shows drafts and private reasons. Reasons for failures are
fixed codes, never a provider's own text.

## Improvement passes

[Reviews](improving.md) take up to 20 decisions since the last completed pass,
with up to 12 messages that followed each. A pool of 64 candidates balances
channels and outcomes, preferring higher filter scores for near misses. Reserve
up to three examples per available outcome group (replies, ticket silences and
filtered questions), then favor less represented channels and staff context.
The reviewer has the same tools and limits as the answer agent, but no
attachments.

A command reviewer gets `task: "improve"`, the numeric `review_id`, `rules`,
`improve`, `instructions`, `knowledge_files`, `notes`, `untrusted` and
`result_schema`. It returns a
[report](../src/improve/result.json). Messages in each decision retain their
`author` role and `content`. The numbers `participant` and `message` are local to
that case. `reply_to` references a message in the case or is null. `offset_ms`
is relative to the first message of the question.

Only explicitly handled notes are filed. Scheduled reviews revisit unfinished
notes after applied or unchanged passes. A pending proposal or an undo pauses
automatic reviews of the same note until its contents change. Accepting unrelated
edits from a later manual review preserves that pause.

A pass may change up to three files, only `instructions.md` and text files under
`knowledge/`. The bot rejects edits with unknown links, new mentions or IDs, and
long quotes from messages. A rejected report goes back once, as `rejected` with
the `reason` and the `result`.

Every pass is saved with the previous contents before any file changes. It never
overwrites a file that somebody else changed since. An interrupted update is
rolled back at the next start.

## Replay

`onlyifasked replay` runs a recorded conversation and never contacts Discord or
posts. Each line of the file is one event, as in the
[demo](../examples/demo/conversation.jsonl). `--script` also takes the model
answers from a file:

```json
{"filter": 0.99}
{"agent": {"action": "answer", "reply": "...", "sources": ["knowledge/faq.md"], "reason": "..."}}
```

## Modules

| Path | Role |
| --- | --- |
| `src/cli/` | Commands and terminal output |
| `src/config.rs` | Settings and secrets |
| `src/domain.rs` | Message, burst, ticket, verdict, decision; no I/O |
| `src/ports.rs` | Traits for everything external; tests use fakes |
| `src/store.rs`, `src/schema.sql` | SQLite |
| `src/gate.rs`, `src/burst.rs` | Rules |
| `src/pipeline.rs`, `src/delivery.rs` | A message from arrival to outcome |
| `src/outbox.rs` | Replies written by other programs |
| `src/discord.rs` | The only module that uses Twilight |
| `src/model/` | Model clients |
| `src/filter.rs` | The filter's prompt and result |
| `src/agent/` | The built-in agent, commands and link checks |
| `src/improve/` | Reviews |
