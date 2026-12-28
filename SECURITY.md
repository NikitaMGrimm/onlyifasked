# Security

[Report vulnerabilities privately](https://github.com/NikitaMGrimm/onlyifasked/security/advisories/new),
with the version and steps to reproduce. Leave out tokens, keys and real messages.

## Running it safely

- Keep the Discord token and model keys outside the community folder.
- The database holds message text and private decisions. Protect it and its
  backups.
- Put only public material into `knowledge/` and `sources/`.
- Never mount the Docker socket into the onlyifasked image. If you use a
  [custom agent](docs/custom-agents.md), run onlyifasked directly on the host.
