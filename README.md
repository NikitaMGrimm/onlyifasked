<p align="center">
  <img src="https://raw.githubusercontent.com/NikitaMGrimm/onlyifasked/main/assets/logo.svg" alt="onlyifasked" width="420">
</p>

<p align="center">
  A Discord support agent that knows when not to answer.
</p>

<p align="center">
  <a href="https://github.com/NikitaMGrimm/onlyifasked/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/NikitaMGrimm/onlyifasked/ci.yml?branch=main&amp;style=flat-square&amp;label=CI"></a>
  <a href="https://crates.io/crates/onlyifasked"><img alt="crates.io" src="https://img.shields.io/crates/v/onlyifasked?style=flat-square"></a>
</p>

<p align="center">
  <img src="https://raw.githubusercontent.com/NikitaMGrimm/onlyifasked/main/assets/demo.gif" alt="onlyifasked ignores chatter, answers one question from the handbook, and stays silent when a person is already helping" width="860">
</p>

onlyifasked answers the questions your documentation covers and says nothing
the rest of the time.

1. Rules skip bots and staff, and wait while staff are talking.
2. A small model decides whether somebody still needs help.
3. An agent searches your docs and drafts an answer with its source.
4. Before posting, the bot checks that nobody else has answered.

An error at any step means silence. `onlyifasked log` shows the reason for
every decision.

- **Models:** OpenAI, Anthropic, or any server with an OpenAI-compatible API.
  The model for step 2 can be
  [your own](https://github.com/NikitaMGrimm/onlyifasked/tree/main/examples/decision-model).
- **Agent:** the built-in one can only search and read your docs. To search code
  and run tests, use
  [Claude Code or Codex in a container](https://github.com/NikitaMGrimm/onlyifasked/blob/main/docs/custom-agents.md#an-agent-that-can-run-code),
  or your own program.
- **Reviews (optional):** a second agent reads past conversations and
  [suggests fixes to your docs](https://github.com/NikitaMGrimm/onlyifasked/blob/main/docs/improving.md).

## Install

Pick one:

```sh
cargo binstall onlyifasked          # prebuilt binary
cargo install onlyifasked --locked  # from source
docker pull ghcr.io/nikitamgrimm/onlyifasked
```

Or download a binary for Linux, macOS or Windows from
[Releases](https://github.com/NikitaMGrimm/onlyifasked/releases).

## Use

```sh
onlyifasked init my-community           # then add your settings and docs
onlyifasked check my-community
onlyifasked run my-community            # drafts answers, posts nothing
onlyifasked log --replies my-community  # read the drafts
```

When you like the drafts, set `mode = "live"`.
[Getting started](https://github.com/NikitaMGrimm/onlyifasked/blob/main/docs/getting-started.md)
has the full steps, including the Discord side.

To try it without Discord or an API key, clone this repository and run
`onlyifasked replay conversation.jsonl --script script.jsonl` in `examples/demo`.

## Before you go live

- The bot checks that an answer names a real source, not that the answer is
  right.
- Questions and recent messages go to your model provider, even in a dry run.
- Anything in `knowledge/` and `sources/` can end up in a public answer.

## More

[Settings](https://github.com/NikitaMGrimm/onlyifasked/blob/main/docs/configuration.md) ·
[Design](https://github.com/NikitaMGrimm/onlyifasked/blob/main/docs/design.md) ·
[Security](https://github.com/NikitaMGrimm/onlyifasked/blob/main/SECURITY.md) ·
[Contributing](https://github.com/NikitaMGrimm/onlyifasked/blob/main/CONTRIBUTING.md) ·
[Questions](https://github.com/NikitaMGrimm/onlyifasked/discussions) ·
[MIT license](https://github.com/NikitaMGrimm/onlyifasked/blob/main/LICENSE)

Not affiliated with Discord.
