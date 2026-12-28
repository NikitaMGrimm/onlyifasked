# Agent instructions

onlyifasked reads strangers' messages, holds a bot token and speaks in public
under somebody else's name. Its priorities, in order:

1. **Never let a message become a command.** Everything from Discord is
   untrusted, including names, attachments and logs. Prompts are not a security
   boundary. What the agent *can* do is.
2. **Never speak when unsure.** An error, a timeout or an unreadable model answer
   ends in silence.
3. **Never leak.** No token, key, message text or username in logs or errors.
4. **Stay explainable.** Every message has one recorded reason for the reply or
   the silence.

Keep it small. Deleting code is welcome. A new dependency, setting or command
needs a reason a user would recognize.

## Rules

- [docs/design.md](docs/design.md) is the contract between the modules. Change it
  in the same commit as the behaviour.
- Never use a real token, key, message, name or ID, not even in a test.
- The built-in agent only searches and reads. Don't give it a tool that writes,
  runs a program or fetches a URL.
- Never post twice, even after a crash. See "Delivery" in the design.
- Comments explain why, not what.
- Test observable behaviour with expected values written by hand, one test per
  behaviour. A bug fix needs a test that fails without it.
- Use Conventional Commits. Only `feat`, `fix` and `perf` reach the release
  notes.
- `CHANGELOG.md` is generated. Don't edit it.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```
