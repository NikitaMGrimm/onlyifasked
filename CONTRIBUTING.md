# Contributing

Small fixes can go straight to a pull request. Propose larger changes, new
settings and dependencies in
[Discussions](https://github.com/NikitaMGrimm/onlyifasked/discussions) first.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny --locked check
```

For workflow changes, also run `python3 .github/scripts/test_workflows.py`.

- Use invented examples. Never use real messages, IDs, tokens or keys, even in a
  private test.
- A bug fix needs a test that fails without it.
- Update [the design](docs/design.md) when behaviour changes.
- Title the pull request as a
  [Conventional Commit](https://www.conventionalcommits.org), such as
  `fix(delivery): skip edited questions`. `feat`, `fix` and `perf` titles become
  the release notes.
- Say which AI model and tool you used, or write "No AI assistance."

[AGENTS.md](AGENTS.md) has the priorities behind the code.

## Releases

[Release-plz](https://release-plz.dev) opens a pull request with the next version
and changelog. Merging it publishes the crate, the binaries and the image.
