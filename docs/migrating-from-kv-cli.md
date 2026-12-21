# Migrating from kv-cli

From 0.18.0, kv-cli is **Kovallent**: the PyPI package is `kovallent` and the command is `kov`. The
repositories moved with it, to `kovallent/kovallent`, `kovallent/kovallent-pre-commit` and
`kovallent/kovallent-vscode`. [ADR 0008](adr/0008-rename-to-kov.md) records why.

**What does not change:** the rules (KV001 to KV004), the contract file `.kovallent.yaml`, the
baseline file `.kovallent-baseline.json`, the suppression markers (`kovallent:allow-secret`,
`kovallent:allow-infra`), every contract and baseline fingerprint, every finding fingerprint, the
JSON payload (`schema_version` 1) and the exit codes. A pinned `KOVALLENT_CONTRACT_SHA` stays valid.

## What to change

| Where | Before (0.17.x) | From 0.18.0 |
| --- | --- | --- |
| Command | `kv-cli audit` | `kov audit` |
| pip, pipx, uv | `pip install kv-cli` | `pip install kovallent` |
| uvx, pipx run | `uvx kv-cli mcp` | `uvx kovallent mcp` |
| Homebrew | `brew install kovallent/tap/kv-cli` | `brew install kovallent/tap/kovallent` |
| Release archives | `kv-cli-<target>.tar.gz`, holding `kv-cli` | `kovallent-<target>.tar.gz`, holding `kov` |
| GitHub Action | `uses: kovallent/kv-cli@v0.17.1` | `uses: kovallent/kovallent@v0.18.0` |
| pre-commit repo | `https://github.com/kovallent/kv-cli-pre-commit` | `https://github.com/kovallent/kovallent-pre-commit` |
| pre-commit hook ids | `kv-cli`, `kv-cli-contract`, `kv-cli-strict` | `kov`, `kov-contract`, `kov-strict` |
| GitLab component | `gitlab.com/kovallent/kv-cli/kv-cli@0.17.1` | `gitlab.com/kovallent/kovallent/kovallent@0.18.0` |
| GitLab job | `kv-cli-audit` | `kov-audit` |
| CircleCI orb | `kovallent/kv-cli@0.17.1` | `kovallent/kovallent@0.18.0` |
| SARIF tool name | `kv-cli` | `kov` |
| MCP Registry server | `io.github.kovallent/kv-cli` | `io.github.kovallent/kovallent` |
| MCP results | `kv_cli_version` | `kov_version` |
| Agent hook example | `kv-cli-audit.sh` | `kov-audit.sh` |
| Binary, from a source build | `target/release/kv-cli` | `target/release/kov` (and `kovallent`) |

## What keeps working for now

- **`kv-cli` as a command.** `pip install -U kv-cli` installs `kv-cli` 0.18.0, which installs
  `kovallent` at the same version and keeps a `kv-cli` command that runs `kov`. `brew upgrade`
  moves a `kv-cli` install to the `kovallent` formula, which links `kv-cli` to `kov`. Either way
  `kv-cli` prints one note on stderr and then behaves exactly as `kov`: same stdout, same exit code.
  The `kv-cli` name will be removed in a later release.
- **The old pre-commit hook ids.** `kv-cli`, `kv-cli-contract` and `kv-cli-strict` are still
  declared, as deprecated aliases of the new hooks, so `pre-commit autoupdate` does not break a
  config that names them.
- **Old URLs.** GitHub redirects `kovallent/kv-cli`, `kovallent/kv-cli-pre-commit` and
  `kovallent/kv-cli-vscode` to the new names, as long as no new repository takes an old name. Update
  them anyway: a `uses:` or `repo:` line is clearer under the name it really has.
- **Older releases.** The Action, the orb and the GitLab component still install a release from
  before the rename when `version` names one: they read the release's `SHA256SUMS` and take the
  `kv-cli-<target>.tar.gz` archive when that is what it lists.
- **The editor extension.** Its ID stays `kovallent.kv-cli-vscode`, so installed copies keep
  updating. From 0.2.0 it runs `kov`, and falls back to `kv-cli` on `PATH`.

## GitHub code scanning

The SARIF tool name is now `kov`. GitHub tracks alerts per tool and category, so after the first
upload under the new name, alerts from the old `kv-cli` analysis stay open until that analysis is
deleted: **Security → Code scanning → Tool status → kv-cli → Delete**. The next `kov` upload opens
the same alerts again under the new tool.
