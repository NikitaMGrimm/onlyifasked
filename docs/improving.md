# Reviews

A second agent reads past conversations and fixes gaps in your instructions and
docs. It never posts to Discord. Turn it on in `onlyifasked.toml`:

```toml
[improve]
mode = "propose"
```

It runs at most every three hours, and only when there is something new to read.
`improve.md` tells it what to look for and what to leave alone.

`mode = "propose"` waits for your approval. `mode = "apply"` changes the files
right away, even during a dry run.

## Commands

```sh
onlyifasked improve             # review now
onlyifasked improve --list
onlyifasked improve --show 7    # summary and diff
onlyifasked improve --accept 7
onlyifasked improve --undo 7
```

Reports and backups are deleted after `limits.retention_days`.

## Notes

Put news into `notes/` as Markdown, with a new file name each time. The bot uses
it from the next answer on, even without reviews. A review later moves it into
your docs and the file into `notes/done/`. The bot reads the oldest 48 notes, up
to 64 KiB in total. It trusts them, so limit who can write there. A note stays
in the inbox for later reviews until explicitly handled. Pending proposals and
undone reviews pause automatic retries of those notes.

For command agents, the [review input](design.md#improvement-passes) includes
the review number and anonymous conversation references. Returning a report
does not guarantee acceptance. Check the final review state before acting on it.

## Suggestions

Ideas the reviewer can't carry out itself become files in `suggestions/`:

```json
{
  "id": "0000000000000007-1",
  "time": "2026-01-03T10:00:00Z",
  "state": "open",
  "title": "Show the export menu",
  "change": "Add a screenshot to the guide.",
  "why": "The menu moved in the last release."
}
```

Set `state` to `done` or `declined` and keep the file, so the reviewer doesn't
repeat the idea.

**Strangers' messages influence edits and suggestions.** The bot checks paths,
sizes and links, but can't tell whether a claim is true. Never run a suggestion
as a command.
