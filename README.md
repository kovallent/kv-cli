# Kovallent

**Agents audit Python data pipeline code over MCP.** Local contract guardrails for Python data pipelines. Airflow, dbt, Databricks, Snowpark, Flink, Polars.

`kov mcp` is the same binary. It serves a coding agent `audit`, `explain`, `contract_show`, `contract_check`, `frameworks`, `fix_preview` and `fix_apply` over the [Model Context Protocol](https://modelcontextprotocol.io), on stdin and stdout, with no network call. Those are the same checks [pre-commit](#pre-commit) and [CI](#use-it-in-ci) run. The MCP server isn't a sandbox. CI decides the pass: a pull request passes only when Kovallent exits `0` in CI.

[![CI](https://github.com/kovallent/kovallent/actions/workflows/ci.yml/badge.svg)](https://github.com/kovallent/kovallent/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/kovallent/kovallent)](https://github.com/kovallent/kovallent/releases/latest)
[![PyPI](https://img.shields.io/pypi/v/kovallent)](https://pypi.org/project/kovallent/)
[![MCP Registry](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fregistry.modelcontextprotocol.io%2Fv0.1%2Fservers%2Fio.github.kovallent%252Fkovallent%2Fversions%2Flatest&query=%24.server.version&prefix=v&label=MCP%20Registry)](https://registry.modelcontextprotocol.io/?q=io.github.kovallent%2Fkov)
[![Glama MCP Server](https://glama.ai/mcp/servers/kovallent/kovallent/badges/score.svg)](https://glama.ai/mcp/servers/kovallent/kovallent)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-linux%20%7C%20macos%20%7C%20windows-lightgrey)](https://github.com/kovallent/kovallent/releases)
[![Discussions](https://img.shields.io/badge/discussions-open-purple)](https://github.com/kovallent/kovallent/discussions)

![Kovallent kov 0.18.0 terminal demo on pipeline.py. kov audit fails with 2 errors and 2 warnings: a hardcoded DB_PASSWORD shown redacted, a production s3:// path, and run_load missing target_environment and dry_run. kov fix adds the missing parameters and moves the password to os.environ. kov audit then passes with one KV003 warning left for the s3:// path. The footer notes the checks run locally with no network call, the same checks in kov mcp and CI, and that CI stays the gate.](docs/media/kov-readme-demo.gif)

> **kv-cli is now `kov`.** From 0.18.0 the package is `kovallent` and the command is `kov`. The rules, the contract file (`.kovallent.yaml`), every fingerprint, the JSON payload and the exit codes are unchanged. `pip install -U kv-cli` and `brew upgrade kv-cli` move you over, and a `kv-cli` command keeps working for now with a note on stderr. [Migrating from kv-cli](docs/migrating-from-kv-cli.md) lists every name that changed.

## Quickstart

```bash
pip install kovallent
# or: pipx install kovallent
kov audit
```

`kov audit` works with built-in defaults. Exit `0` means compliant and `1` means findings. `kov init` writes `.kovallent.yaml` when you want to tune the rules. Homebrew, the release archives and a source build are under [Install](#install).

## Use with AI agents

<!-- mcp-name: io.github.kovallent/kovallent -->

The server is listed on [Glama](https://glama.ai/mcp/servers/kovallent/kovallent), with its tools and quality scores.

[![Kovallent MCP Server on Glama](https://glama.ai/mcp/servers/kovallent/kovallent/badge)](https://glama.ai/mcp/servers/kovallent/kovallent)

In Claude Code:

```bash
claude mcp add --transport stdio kov -- kov mcp
```

Cursor and Claude Code's `.mcp.json` use this shape:

```json
{
  "mcpServers": {
    "kov": {
      "type": "stdio",
      "command": "kov",
      "args": ["mcp"]
    }
  }
}
```

[docs/mcp.md](docs/mcp.md) has the setup for Claude Code, Cursor and VS Code, what each tool returns and why an agent's reach stops where it does.

An agent can audit, read the rules and the contract, and preview a fix, then apply that preview. It can't edit the contract, read the fingerprint pinned in CI or declare a check passed, and every result redacts credentials, fix diffs included.

An MCP server only answers the tools an agent chooses to call. To audit every file the agent edits, whether it asks or not, add a client hook: [docs/agent-hooks.md](docs/agent-hooks.md) has a Claude Code `PostToolUse` hook that runs `kov audit` on the edited file and returns the findings to the agent, and a `Stop` hook that audits every uncommitted change when the agent finishes, including files a shell command rewrote. They only report, never fix, and CI stays the gate.

## Rules

Some pipeline bugs are syntactically fine and pass their tests. They break only when the code runs somewhere other than the author's laptop. `kov` catches three kinds before the code leaves the workstation, and checks function names against your own conventions if your contract sets any:

| Rule | Catches | Severity |
| --- | --- | --- |
| [`KV001`](docs/rules/KV001.md) | A governed function missing a required parameter such as `target_environment` | per parameter |
| [`KV002`](docs/rules/KV002.md) | A hardcoded credential, in code, notebooks or config | error |
| [`KV003`](docs/rules/KV003.md) | Infrastructure pinned to one environment: a warehouse, bucket, cluster ID or endpoint | warning |
| [`KV004`](docs/rules/KV004.md) | A function name that breaks a naming rule in the contract. There are none by default. | warning |

It is a single binary with no runtime dependencies. It parses your code locally with tree-sitter, needs no account and makes no network call. Run `kov explain KV002` for any rule's reference, offline.

## What a run looks like

The recording at the top is a 15-second `kov` 0.18.0 session on `pipeline.py`: `kov audit` fails, `kov fix` applies the standard fixes, and `kov audit` runs again. The text below is a longer session against [`samples/deploy.py`](samples/deploy.py), shortened where marked `…`:

```text
$ kov init
created ./.kovallent.yaml
  · required parameters: target_environment, dry_run
  · secret detectors: 9 name patterns, 15 value patterns (detector set 2)
  · contract 4bc0fc3192e4e992
  · framework profiles: dbt, polars, flink, databricks, snowpark, airflow (auto-detected per file)

Next: kov audit

In your editor: the Kovallent extension for VS Code and Cursor shows findings as you save.
  https://marketplace.visualstudio.com/items?itemName=kovallent.kv-cli-vscode

$ kov audit --strict samples/deploy.py
kov audit  .kovallent.yaml  1 file
  · contract 4bc0fc3192e4e992
  · functions: 7 in scope, 0 framework-exempt, 2 user-exempt, 1 out of scope

samples/deploy.py
    11  error  KV002  `DB_PASSWORD` is assigned a hardcoded literal
        value "s3…" (<redacted>, 20 chars) - load it from the environment or a secret store
    20  error  KV001  `deploy_service` is missing contract parameter `target_environment`
        expected signature to declare `target_environment: str = "dev"`
        in scope: name matches applies_to.name_patterns "deploy*"
    …

  · files: 1 failing, 0 warning-only, 0 clean, 0 skipped
  · suppressed: 1 (KV002 1)
FAIL 13 errors, 6 warnings (19 gating under --strict)

$ kov fix samples/deploy.py
kov fix

samples/deploy.py
  + added `target_environment` to deploy_service()
  ~ `DB_PASSWORD` now reads os.environ["DB_PASSWORD"]
    …

  manual: samples/deploy.py:90 `password` has a hardcoded default; move the lookup into the body so it is read per call, not at import time
FIXED applied 18 changes across 1 file
    …
```

- **The secret is redacted** in the output. A tool that prints credentials into CI logs has moved the leak, not closed it.
- **`fix` rewrites code rather than describing it.** It inserts missing parameters and moves credentials to `os.environ`. It leaves a hardcoded *default* as a `manual:` item, because `os.environ[...]` in a default is read once, at import time.
- **The run states its scope.** `7 in scope, 0 framework-exempt, …` is the denominator behind the result. Without it, a repository where every function is framework-owned would look identical to one that complies.

## Install

From PyPI, with pip, pipx or uv:

```bash
pip install kovallent
pipx install kovallent
uv tool install kovallent
```

Each one installs the prebuilt binary from a wheel, with no Rust toolchain needed. There are wheels for Linux x86-64 and ARM64 (glibc and musl), macOS Apple silicon and Intel, and Windows x86-64. On any other platform, pip builds from source, which needs Rust and a C compiler.

On macOS or Linux with Homebrew:

```bash
brew install kovallent/tap/kovallent
```

It installs the prebuilt binary too, and `brew upgrade kovallent` picks up new releases.

Or download your platform's archive from the [latest release](https://github.com/kovallent/kovallent/releases/latest) and unpack it:

| Platform | Archive |
| --- | --- |
| macOS, Apple silicon | `kovallent-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `kovallent-x86_64-apple-darwin.tar.gz` |
| Linux x86-64 | `kovallent-x86_64-unknown-linux-gnu.tar.gz` |
| Linux ARM64 | `kovallent-aarch64-unknown-linux-gnu.tar.gz` |
| Windows x86-64 | `kovallent-x86_64-pc-windows-msvc.tar.gz` (contains `kov.exe`) |

```bash
# macOS / Linux: set TARGET to the archive name for your platform, minus kovallent- and .tar.gz
TARGET=aarch64-apple-darwin
curl -sSL "https://github.com/kovallent/kovallent/releases/latest/download/kovallent-$TARGET.tar.gz" | tar xz
sudo mv kov /usr/local/bin/
kov --version
```

On Windows 10 and later, unpack with the built-in `tar -xzf kovallent-x86_64-pc-windows-msvc.tar.gz` and put `kov.exe` on your `PATH`.

Each release ships `SHA256SUMS`. To verify a download, run `grep "$TARGET" SHA256SUMS | shasum -a 256 -c` (or `sha256sum -c` on Linux).

> **macOS says the app "cannot be opened"?** The binary is not notarized, and archives downloaded through a browser are quarantined. Run `xattr -d com.apple.quarantine kov`. Downloads made with `curl`, as above, are not affected.

Run it on a pipeline repository.

```bash
cd ~/your-pipeline-repo
kov audit            # works with built-in defaults
kov init             # optional: write .kovallent.yaml to tune the rules
```

Exit `0` means compliant and `1` means findings. A 500-file repository takes about 0.3s on 8 cores.

### Try it on the bundled samples first

`samples/` ships pipelines that trip every rule, so you can read real output before trusting the tool with your own code:

```bash
git clone https://github.com/kovallent/kovallent && cd kovallent
kov init                           # created ./.kovallent.yaml
kov audit --strict samples/        # FAIL 31 errors, 25 warnings — by design
kov audit --show-clean samples/    # also lists each clean file, with its scope
kov fix samples/deploy.py          # FIXED applied 18 changes across 1 file
kov audit samples/compliant.py     # PASS — must always be clean
```

`samples/deploy.py` exercises every detector and suppression. `samples/frameworks/` has one file per supported stack. `samples/credentials.py` shows every form a hardcoded credential takes, next to names that are *not* credentials. `samples/configs/` and `samples/notebooks/` cover `.env`, `airflow.cfg`, TOML, JSON and a notebook whose saved output printed a token. `samples/bundle/` is a Databricks asset bundle with two values pinned outside `targets:` and `variables:`. `samples/dbt_sql/` is a dbt project in SQL: four models pin a table, a warehouse, a database or a bucket, and three stay clean. A test checks the counts above against the real output.

### It found nothing. Is it working?

1. **Your SQL pins nothing stage 1 checks, or isn't a dbt model.** dbt SQL models, the `.sql` files under a `dbt_project.yml`'s model and snapshot paths, are checked for pinned infrastructure (`KV003`): hardcoded three-part relations such as `ANALYTICS_PROD.RAW.ORDERS`, `USE WAREHOUSE` and `USE DATABASE`, and object-store paths in `COPY INTO` and `LOCATION`. Stage 1 doesn't check names built in Jinja, hooks, `config()` arguments, analyses, singular tests, `USE SCHEMA` or `USE ROLE`, JDBC URLs, credentials in SQL, or `.sql` files outside a dbt project. See [`KV003`](docs/rules/KV003.md#dbt-sql-models). Python gets the full audit; notebooks and config files (YAML, `.env`, TOML, INI/`.cfg`, JSON) are scanned for credentials only. A Databricks asset bundle (`databricks.yml` and the files it includes) is checked for pinned infrastructure too.
2. **Your functions are not governed.** By default, `KV001` covers functions named like `deploy*`, `run_*`, `*_pipeline`, `*_job` or `main`, or decorated with `@task`. Run `kov init` and edit `applies_to`, or see [`KV001`](docs/rules/KV001.md).
3. **A framework owns your signatures.** Check the scope line. A low `in scope` count with a high `framework-exempt` count means the exemption is working, not missing things. See [frameworks](docs/frameworks.md).

`kov audit --show-clean` names each clean file with its own scope, so you can confirm a specific file was checked. A file reads `nothing enforced` when none of its functions were under the contract, `credentials only` when it is a config file or notebook, `credentials and infrastructure checked` when it belongs to a Databricks asset bundle, and `SQL model, parsed` when it is a dbt model.

If no file matched at all, that is not a pass. The run exits `2` with `no files to audit` and names the patterns it tried.

### Other ways to install

```bash
cargo install --git https://github.com/kovallent/kovallent --tag v0.18.0
```

Building from source (`cargo install`, `make release`) needs a C compiler for the tree-sitter grammar: Xcode Command Line Tools on macOS, `build-essential` on Debian/Ubuntu. The first compile takes a few minutes.

## Use it in CI

### With the GitHub Action

`uses: kovallent/kovallent@<tag>` installs the release binary for the runner, verifies it against the release's `SHA256SUMS`, annotates each finding on the pull request, writes a job summary with the scope block, and exits with Kovallent's exit code. The gate is that exit code, computed on the runner, so it works without any Kovallent service:

```yaml
name: kovallent
on:
  pull_request:
  push:
    branches: [main]

jobs:
  gate:
    name: Kovallent gate
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: kovallent/kovallent@v0.18.0
        with:
          expect-contract: ${{ vars.KOVALLENT_CONTRACT_SHA }}
```

To upload the JSON report, set `upload-url`. The Action authenticates with a GitHub Actions OIDC token, so **the calling workflow needs `permissions: id-token: write`**. The upload is best-effort and never changes the result. [CI](docs/ci.md) covers every input, making the job a required status check, and protecting `.github/workflows/` with `CODEOWNERS`.

### With GitLab CI/CD or CircleCI

A [GitLab CI/CD component](docs/ci.md#gitlab-cicd) and a [CircleCI orb](docs/ci.md#circleci) do what the Action does: they install the release binary, verify it against `SHA256SUMS`, run `kov audit --format sarif`, keep the SARIF log as an artifact, and exit with Kovallent's exit code. They have no upload.

### Without the Action

Add this as `.github/workflows/kovallent.yml`. It installs a pinned release, verifies its checksum and fails the pull request on any finding:

```yaml
name: kovallent
on: [pull_request]

jobs:
  audit:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install kov
        env:
          KV_VERSION: v0.18.0
          TARGET: x86_64-unknown-linux-gnu
        run: |
          cd "$RUNNER_TEMP"
          base="https://github.com/kovallent/kovallent/releases/download/$KV_VERSION"
          curl -sSLO "$base/kovallent-$TARGET.tar.gz"
          curl -sSLO "$base/SHA256SUMS"
          grep "kovallent-$TARGET.tar.gz" SHA256SUMS | sha256sum -c -
          tar -xzf "kovallent-$TARGET.tar.gz"
          echo "$RUNNER_TEMP" >> "$GITHUB_PATH"
      - run: kov audit --strict
```

`--strict` fails on warnings too, `KV003` and `KV004` included. Drop it to gate on errors only.

Exit codes are a stable interface, and each one is a problem for a different owner:

| Code | Meaning | Escalates to |
| --- | --- | --- |
| **0** | Compliant | — |
| **1** | Findings | The pull-request author |
| **2** | Tool error, including "no files to audit" | Whoever operates the gate |
| **3** | Drift (contract or baseline): `--expect-contract` or `--expect-baseline` doesn't match | Whoever owns the pins |

After a successful run in a terminal or CI log, `kov` prints one dimmed line to stderr asking for a GitHub star. It never appears in stdout, alongside `--format json` or `--format sarif`, after a failing run, or after `kov init`, which ends with a pointer to the editor extension instead, and it makes no network call.

### Stop a pull request from weakening the contract

The contract is the policy, so a pull request that edits `.kovallent.yaml` could switch off the very checks meant to stop it. Pin the contract's fingerprint where pull-request authors can't edit it, and any change to a rule fails the gate with exit `3`, while reformatting or editing a comment does not.

```diff
 # .kovallent.yaml, changed in the pull request
 secrets:
-  enabled: true
+  enabled: false
```

```text
$ kov audit --expect-contract a6edcff00199c1cf
…
CONTRACT DRIFT the local contract is not the one this repository pins
  expected  a6edcff00199c1cf
  local     8e556afd14a4f728
  findings above were computed against the local contract
  this is not a code failure - it escalates to whoever owns the contract
```

With the Action, that is the `expect-contract` input; in the workflow without it, `kov audit --strict --expect-contract ${{ vars.KOVALLENT_CONTRACT_SHA }}`. Either way the value comes from `kov contract show` and is stored as an organization variable. [Contract pinning](docs/contract-pinning.md) covers why the pin must live outside the repository and how to close the remaining gaps. For machine-readable output, `--format json` emits a [documented payload](docs/json-payload.md), with `run.contract_drift` set and `run.drift_kind` set to `"contract"` on a mismatch.

### Adopt it on a repository with existing findings

A gate that fails every pull request on findings nobody introduced gets switched off. Record what is there today in a baseline, and gate only on what is new:

```bash
kov baseline write                 # writes .kovallent-baseline.json and prints its fingerprint
git add .kovallent-baseline.json && git commit -m "kov baseline"
kov audit --strict --baseline .kovallent-baseline.json --expect-baseline <fingerprint>
```

A baselined finding is still a finding: it stays in the report and still counts against the compliance rate. Pin the baseline's fingerprint as you pin the contract's, so a pull request can't add its own findings to it; a mismatch is `BASELINE DRIFT`, exit `3`. The Action, the GitLab component and the orb take `baseline` and `expect-baseline` inputs. [Baselines](docs/baselines.md) covers pinning, pruning what has been fixed, and why the baseline doesn't change the rate.

---

## Pre-commit

```yaml
repos:
  - repo: https://github.com/kovallent/kovallent-pre-commit
    rev: v0.18.0
    hooks:
      - id: kov            # audits staged Python, notebooks and config files
      - id: kov-contract   # validates .kovallent.yaml when it changes
      - id: kov-strict     # manual stage: pre-commit run kov-strict --hook-stage manual --all-files
```

[kovallent-pre-commit](https://github.com/kovallent/kovallent-pre-commit) declares the same hooks as `language: python` and pins `kovallent` to the same version, which pip installs from the prebuilt wheels: no contributor needs a Rust toolchain, and nothing compiles.

`repo: https://github.com/kovallent/kovallent` still works as a hook repository too, as `language: rust`: pre-commit builds Kovallent from source on first run, which needs Rust and a C compiler.

To use an installed binary instead:

```yaml
repos:
  - repo: local
    hooks:
      - id: kov
        name: kov contract audit
        entry: kov audit
        language: system
        types: [text]
        files: '(\.(py|ipynb|ya?ml|toml|ini|cfg|json|env)|(^|/)\.env(\.[^/]*)?)$'
```

A hook is advisory: `--no-verify` skips it, and a fresh clone installs none. It is where a finding is cheapest to fix. The CI gate is what guarantees compliance. To run Kovallent next to Ruff, see [How Kovallent fits alongside Ruff and pre-commit](#how-kovallent-fits-alongside-ruff-and-pre-commit).

---

## Commands

| Command | Purpose |
| --- | --- |
| `kov init` | Write a commented `.kovallent.yaml` and report what it enables. `--force` overwrites. |
| `kov audit [PATHS]` | Scan for violations. `--strict`, `--format json` or `sarif`, `--config`, `--expect-contract`, `--baseline`, `--expect-baseline`, `--changed-since`, `--show-suppressed`. |
| `kov baseline write [DIR]` | Record the current findings and suppressions in `.kovallent-baseline.json`. `--prune` only removes what has been fixed. See [Baselines](docs/baselines.md). |
| `kov fix [PATHS]` | Apply the standard fixes, backing up each file to `.kvbak`. `--dry-run`, `--no-backup`. |
| `kov explain [CODE]` | Print a rule's reference: what it catches, how to fix it, how to suppress it. |
| `kov contract check` | Validate the contract without scanning code, listing every problem with its line. |
| `kov contract show` | Print the effective contract, with every default marked, and its fingerprint. |
| `kov contract schema` | Print the JSON Schema for `.kovallent.yaml`, for editor validation. |
| `kov frameworks` | Show the built-in framework profiles and what each contributes. |
| `kov schema` | Print the JSON Schema of the `--format json` payload. |
| `kov mcp` | Serve these checks to AI coding agents over MCP, on stdin and stdout. See [docs/mcp.md](docs/mcp.md). |

Every command takes `--help`, with examples.

To suppress one finding, add a trailing `# kovallent:allow-secret` (`KV002`) or `# kovallent:allow-infra` (`KV003`). Every marker the run honours is counted on a `· suppressed:` line and listed in the JSON report's `run.suppressions[]`; `--show-suppressed` lists them in text too. With a baseline, `--fail-on-new-suppressions` gates on a marker the baseline doesn't record. To exempt a function from `KV001` and `KV004`, add its name to `applies_to.exempt_name_patterns`.

---

## Framework support

Each profile applies only to files that use the framework, detected from imports. That scoping is what makes aggressive rules safe: `warehouse` would be noisy everywhere, but in a file that imports `snowflake` it is precise.

| Profile | Detected by | Contributes |
| --- | --- | --- |
| **dbt** | `def model(dbt, session)` | Owns the model signature; `profiles.yml` credentials |
| **polars** | `import polars` | `storage_options` credentials; object-store paths |
| **flink** | `import pyflink` | Owns `@udf`/`@udtf`/`@udaf`; broker and JDBC endpoints |
| **databricks** | `import dlt` / `databricks` / `pyspark` | Owns `@dlt.table`/`@dlt.view`; PATs; workspace URLs, cluster IDs, DBFS paths |
| **snowpark** | `import snowflake` | Owns `@sproc`/`@udf`; account, warehouse, role |
| **airflow** | `import airflow` | Owns `@dag`/`@task_group`/`@setup`/`@teardown`; governs `@task` (report-only); Fernet keys; `conn_id`, pool, queue |

A signature the framework owns is exempt from `KV001`, because the framework calls it and adding a parameter would break the pipeline. [Frameworks](docs/frameworks.md) covers the details, including why Airflow's `@task` is reported but never auto-fixed.

## Stack compatibility

* **Python:** source written for any Python 3 release through 3.14. `kov` never runs Python; it parses source with tree-sitter, so no interpreter is needed and the version installed does not matter. Covered syntax includes `:=` and `/` parameters (3.8), `match` (3.10), `except*` (3.11), `type` aliases, generic `def f[T]` / `class C[T]` and nested-quote f-strings (3.12), and `t"…"` template strings and unparenthesised `except A, B:` (3.14).
  * **Known gap:** type-parameter defaults (`def f[T = int]`, 3.13) do not parse. Such a file is audited on a partial parse and listed as `syntax_error` (a warning; an error under `--strict`); findings elsewhere in the file are still reported, and `fix` will not rewrite it.
* **Files:** Python gets all three rules. Notebooks and config files (YAML, `.env`, TOML, INI/`.cfg`, JSON) get `KV002`. Files must be UTF-8; anything else is reported as unreadable rather than guessed at. A file of a type Kovallent doesn't read, or a `.sql` file that isn't a dbt model, named on the command line is listed as `not_analysed`, a warning that never gates, rather than parsed as Python.

---

## How Kovallent fits alongside Ruff and pre-commit

pre-commit is the runner: it decides when checks run and on which staged files, and Kovallent is one of the hooks it runs, as Ruff is. Ruff checks that Python is well-formed and consistently styled, with lint rules and a formatter. Kovallent checks that pipeline code is portable across environments, against your contract: required parameters (`KV001`), credentials (`KV002`), pinned infrastructure (`KV003`) and the naming rules your contract sets (`KV004`).

| Concern | Ruff | Kovallent |
| --- | --- | --- |
| Formatting, import order, unused code, style | Yes: `ruff format`, and lint rules such as `I001` (import order), `F401` and `F841` (unused code) | No |
| Python syntax errors | Yes: always reported, whichever rules are selected | No. A file it can't fully parse is listed as `syntax_error`, a warning, and audited on a partial parse; `fix` won't rewrite it |
| A function missing a parameter your contract requires | No | `KV001` |
| A hardcoded credential | `S105`, `S106` and `S107`, not on by default: hardcoded passwords in strings, function calls and argument defaults | `KV002`, an error: a literal assigned to a name your contract forbids, or shaped like a known token. The value is redacted in the output |
| A warehouse, bucket, cluster ID or endpoint pinned to one environment | No | `KV003`, a warning by default |
| Function naming | `N802`, not on by default: function names in PEP 8 `snake_case` | `KV004`: the naming rules your contract sets. There are none by default |
| Notebooks and config files (YAML, `.env`, TOML, INI/`.cfg`, JSON) | Notebooks are linted and formatted by default. Config files: no, apart from `RUF200`, which checks `pyproject.toml` against the schema in the relevant PEPs | `KV002` in notebooks and in each of those config files, and `KV003` in Databricks bundle files |
| dbt SQL models | No | `KV003`. Credentials aren't checked in SQL |
| Framework awareness (Airflow, dbt, Databricks, Snowpark, Flink, Polars) | Airflow, with the `AIR` rules. None for the other five | A profile for each of the six, applied only to files that use the framework |
| Rewrites code | Yes: `ruff check --fix` applies safe fixes, and `ruff format` reformats | `kov fix` inserts missing parameters and moves credentials to `os.environ`, adding `import os` when needed. It never formats, never reorders imports, and never changes code for a `KV003` or `KV004` finding |

The credential rules overlap. Ruff's `S105`, `S106` and `S107` flag hardcoded passwords in Python code. `KV002` also scans config files and notebook outputs, matches the names your contract forbids as well as known token shapes, redacts the value in its output, and in Python files `kov fix` moves the credential to `os.environ`.

The naming rules don't overlap: use `N802` for PEP 8 style everywhere, and `KV004` for a convention your project sets, such as one for its pipeline functions.

### One pre-commit config for both

```yaml
repos:
  - repo: https://github.com/astral-sh/ruff-pre-commit
    # Ruff version.
    rev: v0.17.6
    hooks:
      # Run the linter.
      - id: ruff-check
      # Run the formatter.
      - id: ruff-format
  - repo: https://github.com/kovallent/kovallent-pre-commit
    rev: v0.18.0
    hooks:
      - id: kov            # audits staged Python, notebooks and config files
      - id: kov-contract   # validates .kovallent.yaml when it changes
```

Set Ruff's `rev` to the version your project already uses. Kovallent comes after Ruff's lint and format hooks because it reports findings by line, and running it after the formatter means the lines it reports are the lines that get committed.

### After `kov fix`

`fix` edits files and doesn't reformat them. If you use Ruff's formatter, run it after `fix`, before committing:

```bash
kov fix
ruff format
```

Ruff decides whether the code is well-formed. Kovallent decides whether it will behave the same in every environment. pre-commit runs both before the commit, and the CI gate runs Kovallent again where it can't be skipped.

---

## How this differs from other tools

| | Linters (Ruff, Flake8, SQLFluff) | Secret scanners (detect-secrets, gitleaks) | AppSec (CodeQL) | **Kovallent** |
| --- | --- | --- | --- | --- |
| Checks the code is **well-formed** | yes | — | partial | — |
| Checks the code is **portable across environments** | no | no | no | **yes** |
| Data-stack aware (Airflow, dbt, Databricks, Snowpark) | no | no | no | **yes** |
| Enforces a **required-parameter contract** | no | no | no | **yes** |
| Runs locally with nothing transmitted | yes | yes | usually not | **yes** |

`detect-secrets` finds high-entropy strings. `KV002` also finds a literal assigned to a name your contract forbids, which catches `password = "dev"`. Neither has any concept of "this function must accept `target_environment`."

---

## Documentation

- **Rules:** [KV001](docs/rules/KV001.md), [KV002](docs/rules/KV002.md), [KV003](docs/rules/KV003.md), [KV004](docs/rules/KV004.md), also available offline as `kov explain <code>`.
- [Configuration](docs/configuration.md): the contract file, how patterns match, editor validation, upgrading.
- [Frameworks](docs/frameworks.md): profiles, owned signatures, governed decorators.
- [Standards](docs/standards/): copy-pasteable contract presets for Airflow, dbt and Databricks, with example CI and pre-commit configs.
- [CI](docs/ci.md): the GitHub Action's inputs, required status checks, protecting the workflow, uploading with OIDC, code scanning with SARIF, and the GitLab CI/CD component and CircleCI orb.
- [Contract pinning](docs/contract-pinning.md): stopping a pull request from weakening the contract.
- [Baselines](docs/baselines.md): adopting Kovallent on a repository with existing findings, pinning the baseline, and why baselined findings still count.
- [JSON payload](docs/json-payload.md): the `--format json` schema.
- [AI agents (MCP)](docs/mcp.md): `kov mcp`, its tools, client setup, and what an agent can't do.
- [Agent hooks](docs/agent-hooks.md): running Kovallent after every file an agent edits, and what each layer, from the hook to CI, guarantees.
- [How it works](docs/how-it-works.md): the AST scanner, config scanners and what `fix` changes.
- [Development](docs/development.md): building, testing and the labelled corpus.
- [Blog cross-posting](docs/blog-crosspost.md): Dev.to sync from `blog/posts/`, dry runs, and Hashnode copy-paste export. Automated sync needs the `DEVTO_API_KEY` secret.
- [Migrating from kv-cli](docs/migrating-from-kv-cli.md): every name that changed in 0.18.0, and what still works under the old one.
- [Architecture decisions](docs/adr/) and the [changelog](CHANGELOG.md).

---

## Contributing

Contributions are welcome: a new rule, a parsing improvement, a bug fix.

1. Fork and branch (`git checkout -b feature/new-rule`).
2. Open a thread in [Discussions](https://github.com/kovallent/kovallent/discussions) if you want to talk it through first.
3. Run `make check` and open a pull request. [Development](docs/development.md) explains the test suite.

Released under the [MIT License](LICENSE).

## Community

* [Announcements](https://github.com/kovallent/kovallent/discussions/categories/announcements): release notes and roadmap.
* [Ideas and feature requests](https://github.com/kovallent/kovallent/discussions/categories/ideas-feature-requests): propose a rule or a framework profile.
* [Q&A](https://github.com/kovallent/kovallent/discussions/categories/q-a): setup, rules, custom configuration.
* [Kovallent Enterprise waitlist](https://www.kovallent.com): team-wide policy governance and scorecards.
