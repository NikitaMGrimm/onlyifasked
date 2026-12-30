# Settings

Settings live in `onlyifasked.toml`. Restart the bot after a change.
`onlyifasked check --offline` finds mistakes without contacting anything.

## General

| Setting | Meaning |
| --- | --- |
| `mode` | `dry-run` (default) only records answers. `live` posts them. |
| `database` | The SQLite file, inside the community folder. |

## `[discord]`

| Setting | Meaning |
| --- | --- |
| `guild` | Your server's ID, in quotes. |
| `token_env` | The environment variable with the bot token. |
| `staff_roles`, `staff_users` | IDs of the people who help. The bot leaves questions to them. |

## `[channels]`

List channel IDs with a mode. `default` covers the rest. Threads use their
channel's mode unless you list them.

| Mode | The bot considers |
| --- | --- |
| `off` | Nothing. |
| `mention` | Mentions of the bot and replies to it. |
| `filter` | Mentions, and messages that the filter model thinks need help. For busy chats. |
| `first-post` | Forum post openings, mentions of the bot and replies to it. |
| `first-post-only` | Only the opening message of a forum post. The bot ignores follow-ups and stays silent in text channels and their threads, even when mentioned. |
| `always` | Everything except staff and bots. For support forums. |

Staff can ask the bot by mentioning it wherever the mode allows mentions.

## `[timing]`

The value shown is the one `init` writes.

| Setting | Value | Meaning |
| --- | --- | --- |
| `burst_seconds` | 15 | Wait for this much quiet, so a question split over several messages is read as one. |
| `burst_max_seconds` | 45 | Never wait longer than this. |
| `staff_mute_seconds` | 120 | After a staff message, hold questions in that channel for this long. Mentions aren't held. |
| `max_age_minutes` | 45 | Never answer older questions. |
| `channel_gap_seconds` | 4 | Time between two posts in a channel. |

## `[limits]`

| Setting | Value | Meaning |
| --- | --- | --- |
| `tickets_per_user_per_hour` | 6 | Questions per person that reach the agent. Each person gets five times as many filter calls. |
| `filter_calls_per_day` | 2000 | Filter calls in 24 hours. Caps your cost. |
| `agent_runs_per_day` | 200 | Agent runs in 24 hours. Caps your cost. |
| `reply_chars` | 600 | Longest reply, up to 2000. |
| `channel_reply_chars` | none | Other lengths for single channels, such as `{ "100000000000000003" = 1000 }`. |
| `context_messages` | 15 | Earlier messages the models see, up to 100. |
| `attachments_per_ticket` | 4 | Images and text files passed to the agent. |
| `attachment_mb` | 4 | Largest file in MiB, up to 64. Larger images are scaled down where Discord can do that. |
| `retention_days` | 30 | When stored messages and decisions are deleted. |

## `[filter]`

| Setting | Meaning |
| --- | --- |
| `provider` | `openai`, `anthropic`, `typesafe` or `http`. |
| `model` | The model's name. |
| `api_key_env` | The environment variable with its key. |
| `base_url` | Optional: another server with the same API. |
| `api` | Optional, for `openai`: `"responses"` or `"chat"`. By default, OpenAI gets `responses` and other servers get `chat`. |
| `threshold` | From 0 to 1. Higher means fewer answers. |
| `question` | Optional: what the model decides, in your own words. |

Scores differ between models. After you change `model` or `question`, check
`threshold` with `onlyifasked replay --scores`.

| To use | Set |
| --- | --- |
| OpenRouter | `provider = "openai"`, `base_url = "https://openrouter.ai/api/v1"` |
| Ollama | `provider = "openai"`, `base_url = "http://localhost:11434/v1"`, any non-empty key |
| Your own model | `provider = "http"` and your `base_url`, without `model`. See the [example](../examples/decision-model/). |

Servers on other machines need HTTPS.

## `[agent]`

`kind = "builtin"` takes `provider` (`openai` or `anthropic`), `model`,
`api_key_env`, `base_url` and `api` as above. The model must support tool calls.

| Setting | Value | Meaning |
| --- | --- | --- |
| `timeout_seconds` | 180 | Time per question. |
| `max_steps` | 12 | Model calls per question. |
| `require_source` | true | Only answer from a file it read. |

`kind = "command"` runs [your own program](custom-agents.md) in Docker.

| Setting | Default | Meaning |
| --- | --- | --- |
| `command` | required | The program and its arguments, as a list. |
| `image` | required | A local Docker image. |
| `timeout_seconds` | required | Time per question. |
| `require_source` | required | Only accept answers that name a file. |
| `env` | none | Environment variables to pass on. |
| `network` | `"bridge"` | Has Internet access. Use `"none"` or the name of a Docker network to restrict it. |
| `memory_mb` | 256 | Memory, including the workspace. |
| `workspace_mb` | 0 | Size of a temporary, writable `/workspace`. |
| `cpus` | 1.0 | CPU cores. |
| `pids` | 64 | Processes and threads. |
| `isolation` | `"docker"` | `"none"` runs the program without a container and with all your rights. |

## `[improve]`

Turns on [reviews](improving.md).

| Setting | Default | Meaning |
| --- | --- | --- |
| `mode` | `"propose"` | `"apply"` changes your files without asking. |
| `interval_hours` | 3 | Hours between reviews. Longer after failures. |
| `runs_per_day` | 8 | Reviews in 24 hours. |

Reviews use the model from `[agent]`. For another one, add a complete
`[improve.agent]` section with the same settings.

## Secrets

A `*_env` setting names an environment variable. To read the secret from a file,
add `_FILE` to that variable's name and set it to the path.

## Posting from other programs

A running bot in live mode also posts replies that other programs leave in
`outbox/`, for example to say that a bug is fixed:

```json
{"channel":"100000000000000003","message":"300000000000000002","text":"Fixed in 1.2."}
```

Write the file under another extension, then rename it to `.json`. The bot moves
it to `outbox/done/` and adds `sent` or `failed`. It never retries. Limit who can
write to this folder.
