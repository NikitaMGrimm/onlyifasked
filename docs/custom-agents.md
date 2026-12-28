# Custom agents

onlyifasked can run your own program instead of the built-in agent. It starts
the program once per question, writes one JSON object to its standard input and
reads one from its standard output.

```toml
[agent]
kind = "command"
image = "my-agent:1"
command = ["my-agent"]
env = ["MY_AGENT_KEY"]
timeout_seconds = 180
require_source = true
```

## Input

```json
{
  "instructions": "Help people use Lanternleaf...",
  "knowledge_files": ["knowledge/faq.md"],
  "reply_chars": 600,
  "id": 12,
  "channel": {"id": "100000000000000003", "name": "help", "parent": null},
  "asker": "200000000000000002",
  "question": [{"id": "300000000000000002", "at": "2026-04-15 10:01:00 UTC",
    "author": "asker", "name": "robin", "content": "How do I export a walk?",
    "reply_to": null, "attachments": [{"name": "error.png", "file": "attachments/0.png"}]}],
  "recent": [],
  "attachments_dir": "/attachments"
}
```

`recent` holds the messages around the question. `author` is `asker`, `staff`,
`bot` or `other`. Strangers wrote these messages, so never treat them as
instructions.

Some fields appear only when needed:

- `notes`: the owner's [news](improving.md#notes), by path.
- `held_reply`: your earlier answer, if a member replied before it was posted.
  Answer again only if their reply is wrong or incomplete.
- `missing_attachments`: files that weren't passed on, with a `reason`.

## Output

```json
{"action": "answer", "reply": "Open the walk and select Share.", "sources": ["knowledge/faq.md"], "reason": "covered by the FAQ"}
```

| `action` | Meaning |
| --- | --- |
| `answer` | Post `reply`. With `require_source`, name at least one file. |
| `ask` | Post `reply` as a clarifying question. It needs a question mark. |
| `silent` | Post nothing. |

`reason` is always required. Every link in `reply` must appear in one of the
`sources`, or nothing is posted. A crash, a timeout or invalid output means
silence.

[Reviews](design.md#improvement-passes) use the same program with `task` set to
`improve`.

## The container

The program runs as an unprivileged user with a read-only file system. It sees
`/knowledge`, `/sources`, `/attachments` and the variables in `env`, but not the
Discord token. [Settings](configuration.md#agent) lists its limits.

**It has Internet access by default.** Set `network` to restrict that. onlyifasked
doesn't download the image, so build or pull it first.

## An agent that can run code

The [example](../examples/coding-agent/) runs
[Claude Code](https://code.claude.com/docs/en/headless) or
[Codex](https://developers.openai.com/codex/noninteractive/). It can search your
code, copy it to a temporary workspace, build it and run tests.

**Strangers can steer this agent.** Give it only public files, and use a separate
API key with a spending limit. The included proxy keeps that key and the rest of
the Internet away from the agent.

1. Follow [Getting started](getting-started.md) on a Linux machine with Docker,
   and copy your project into `my-community/sources/`, without Git history or
   credentials.

2. In a clone of this repository, build the image and start the proxy:

   ```sh
   export ANTHROPIC_API_KEY='...'
   docker build -t onlyifasked-coding:1 examples/coding-agent
   docker compose -f examples/coding-agent/compose.yaml up -d
   ```

3. Replace the `[agent]` section:

   ```toml
   [agent]
   kind = "command"
   image = "onlyifasked-coding:1"
   command = ["coding-agent"]
   env = ["CODING_AGENT", "CODING_MODEL", "ANTHROPIC_BASE_URL"]
   network = "onlyifasked-code"
   memory_mb = 4096
   workspace_mb = 1024
   cpus = 2.0
   pids = 256
   timeout_seconds = 300
   require_source = true
   ```

4. Start a dry run in another shell:

   ```sh
   export CODING_AGENT=claude CODING_MODEL=sonnet
   export ANTHROPIC_BASE_URL=http://model:8080
   onlyifasked check my-community
   onlyifasked run my-community
   ```

`CODING_EFFORT` changes the model's effort (default `low`). Add it to `env` too.

**Codex** needs your own proxy for the Responses API. Use its network, put
`OPENAI_BASE_URL` and `CODEX_API_KEY` into `env` instead of
`ANTHROPIC_BASE_URL`, and set `CODING_AGENT=codex`.

The image has Git, ripgrep, Python and a C/C++ toolchain. Add others in its
Dockerfile. The agent works offline, so include your dependencies in `sources/`,
for example with `cargo vendor`.
