# 0008 — Rename kv-cli to kov (package kovallent)

- **Status:** Accepted
- **Date:** 2026-12-21
- **Deciders:** the owner
- **Supersedes:** none

## Context

The tool shipped as `kv-cli`: the PyPI package, the command, the Homebrew formula, the release
archives, the repository and its Action, the pre-commit mirror and the CI wrappers. The owner wanted
a name that is easier to say and type and that carries the brand. `kovallent` and `kov` were both
unclaimed on PyPI on 2026-12-21.

## Decisions

1. **The package is `kovallent` and the command is `kov`.** PyPI, Homebrew (`kovallent/tap/kovallent`)
   and the release archives (`kovallent-<target>.tar.gz`) use the package name; everything a person
   types to run it uses `kov`. The Cargo package is `kovallent`, with the binary `kov`.
2. **The wheel also ships a `kovallent` command,** a launcher that runs the `kov` beside it (exec on
   Unix). `uvx kovallent` and `pipx run kovallent` run the command named after the package, and
   the MCP Registry starts the server as `uvx kovallent mcp`. The launcher links none of kov's code,
   so it adds little to the wheel.
3. **Nothing a repository pins changes.** `.kovallent.yaml`, `.kovallent-baseline.json`, the
   markers, the contract and finding fingerprints, the JSON payload and the exit codes are exactly
   as in 0.17.1. A rename must not make any repository's gate fail with exit `3`.
4. **The repositories are renamed too:** `kovallent/kovallent`, `kovallent/kovallent-pre-commit`,
   `kovallent/kovallent-vscode`. The Action becomes `kovallent/kovallent@vX.Y.Z`, the GitLab
   component `gitlab.com/kovallent/kovallent/kovallent`, the orb `kovallent/kovallent`.
5. **The old name keeps working for a while, and says so.** A `kv-cli` package on PyPI at the same
   version depends on `kovallent` and keeps a `kv-cli` command; Homebrew renames the formula with
   `formula_renames.json` and links `kv-cli` to `kov`; the old pre-commit hook ids stay as aliases.
   Each prints one note on stderr and otherwise behaves as `kov`. They are removed in a later minor
   release, announced in the changelog first.
6. **The editor extension keeps its ID,** `kovallent.kv-cli-vscode`. A Marketplace ID can't be
   renamed; publishing a new one would strand every installed copy on the last old version. Its
   display name and everything it shows use the new names.
7. **Machine-visible names move with the rename,** each listed in the changelog: the SARIF tool
   name (`kov`), the MCP server name and results field (`kov_version`), the GitLab job (`kov-audit`).
   They are small, one-time changes for consumers, and leaving them on the old name would keep it
   alive indefinitely.
8. **History is not rewritten.** CHANGELOG entries before 0.18.0, ADRs 0001 to 0007, design notes
   and the demo recordings keep the name they were written under.

## Consequences

- The owner renames the three repositories, adds a PyPI trusted publisher for `kovallent` (and
  updates the one for `kv-cli` to the new repository name), and updates Open VSX and Marketplace
  trusted publishing and the tap token if they are scoped by repository name.
- The demo recordings (`docs/media/kv-cli-demo*.gif`) still show `kv-cli` until they are re-recorded.
