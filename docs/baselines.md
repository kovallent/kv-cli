# Baselines: adopting kv-cli on a repository with existing findings

A gate that fails every pull request on findings nobody in it introduced gets switched off. A baseline records the findings a repository already has, so the gate fails only on new ones while the existing debt stays visible and keeps counting. [ADR 0007](adr/0007-suppressions-and-baselines.md) has the decisions and the alternatives behind this page.

## Adopt it in three commands

From the repository root, where `.kovallent.yaml` is (or will be):

```bash
kv-cli baseline write
git add .kovallent-baseline.json && git commit -m "Record kv-cli's existing findings"
kv-cli audit --strict --baseline .kovallent-baseline.json --expect-baseline <fingerprint>
```

`baseline write` audits the whole tree as `kv-cli audit` does, writes `.kovallent-baseline.json` beside the contract (or in the directory it was given, when there is no contract), and prints the file's fingerprint. This is its output on a copy of `samples/`:

```text
kv-cli baseline write  .kovallent-baseline.json  26 files
  · contract a6edcff00199c1cf
  · findings: 56 (KV001 15, KV002 24, KV003 17) in 56 entries
  · suppressions: 1 (KV002 1) in 1 entry
  · a new file
WROTE .kovallent-baseline.json
  fingerprint d22f0c3e21a2675a
  pin it: kv-cli audit --baseline .kovallent-baseline.json --expect-baseline d22f0c3e21a2675a
```

And the audit that follows, with every finding baselined:

```text
kv-cli audit  built-in defaults (run `kv-cli init`)  27 files
  · contract a6edcff00199c1cf
  · baseline d22f0c3e21a2675a  .kovallent-baseline.json
  · frameworks: airflow (1), databricks (1), dbt (1), flink (1), polars (1), snowpark (1)
  · functions: 15 in scope, 5 framework-exempt, 2 user-exempt, 3 out of scope

  · files: 11 failing, 7 warning-only, 9 clean, 0 skipped
  · suppressed: 1 (KV002 1)
  · baselined: 56 (KV001 15, KV002 24, KV003 17)
PASS no new findings
```

The baseline file matches the default `scan.include` (`**/*.json`), so it is audited too, as one more clean file. It holds no values to find.

In CI, set the `baseline` and `expect-baseline` inputs of the [GitHub Action, GitLab component or CircleCI orb](ci.md). Each wrapper then also passes `--fail-on-new-suppressions` (below), and no input turns it off.

## What the baseline holds

One entry per distinct finding [fingerprint](json-payload.md), with how many findings had it, and the same for suppressions:

```json
{
  "version": 1,
  "contract_sha256": "a6edcff00199c1cf",
  "findings": [
    {"fingerprint":"d57b2eb3882cd1ee","code":"KV003","path":"bundle/resources/jobs.yml","symbol":"resources.jobs.nightly.tasks[0].existing_cluster_id","subject":"key_pattern","count":1}
  ],
  "suppressions": []
}
```

- **No line numbers**, so editing code above a finding doesn't retire it, and **no values**, so a baselined credential never lands in the repository.
- **Counted.** A fingerprint has no line, so two identical KV002 findings on the same key in one file share one. With `count: 1`, a second one is new.
- **Deterministic.** Entries are sorted and the file has no timestamp or tool version, so writing it twice from the same tree gives the same bytes. A rewrite prints how many entries it added, removed and recounted, so the reviewer sees when it adopts new findings.
- **`contract_sha256`** is the contract it was taken against. A baseline taken against another contract is still applied, and the run says so and recommends rewriting it.

## How a baseline changes a run

`--baseline <file>` matches each finding against the file. For each fingerprint, the first `count` findings, in path and line order, are baselined, and any beyond are new.

- **New findings gate as they always have:** errors, or every finding under `--strict`. So do skipped files. A baselined finding never gates.
- **Text output** lists only new findings. Baselined ones are counted on a `· baselined:` line and listed with `--show-baselined`. The verdict counts what gates: `PASS no new findings`, or `FAIL 1 new error, 0 new warnings`.
- **The JSON report** keeps every finding, each with `baselined: true` or `false`, and adds `run.baseline_path`, `run.baseline_sha256`, `run.baseline_contract_sha256` and `run.baseline_resolved[]`. See [JSON payload](json-payload.md).
- **SARIF** results carry `baselineState`: `unchanged` for a baselined finding, `new` for any other.
- **A missing, unreadable or malformed baseline is exit `2`**, never a pass.

## Pin the baseline

The baseline is a file in the repository, so the pull request that adds a finding could add it to the baseline in the same commit. The pin closes that: `--expect-baseline` takes the fingerprint `baseline write` printed, and any other baseline fails the run with exit `3`. Here one entry was removed from the file to let a finding through:

```text
BASELINE DRIFT the local baseline is not the one this repository pins
  expected  d22f0c3e21a2675a
  local     2751d3334de3468b
  findings above were judged against the local baseline
  this is not a code failure - it escalates to whoever owns the pins
```

- **Store the fingerprint where the contract's is:** a CI variable that pull-request authors can't edit, such as a GitHub Actions organization variable (see [Contract pinning](contract-pinning.md)). Each repository has its own baseline, so give each its own variable, such as `KOVALLENT_BASELINE_SHA_ORDERS`, and limit the variable's repository access to that repository. On GitLab use a group CI/CD variable, and on CircleCI a project environment variable, as for `expect-contract` in [CI](ci.md).
- **Exit `3` is drift of either pin.** The payload's `run.drift_kind` is `"contract"` or `"baseline"`, the text verdict reads `CONTRACT DRIFT` or `BASELINE DRIFT`, and the SARIF log has a drift notification with the same `drift_kind`. Each wrapper prints which pin drifted. When both drift, the run reports contract drift: a baseline is taken against a contract, so it isn't evaluated under another one.
- **Drift outranks findings.** A run with new findings and a drifted baseline is exit `3`, not `1`.
- **An empty or malformed `--expect-baseline` is exit `2`**, and so is `--expect-baseline` without `--baseline`. In the wrappers, setting `baseline` without `expect-baseline`, or with an unset variable, is exit `2`, as for `expect-contract`.
- **Every legitimate change needs a new pin**, a prune included, because it changes the fingerprint. Update the pin in the same pull request, as for a contract change.

## Pay the debt down

When a baselined finding is fixed, its entry is resolved. Resolved entries don't fail the run; text output reports them on a line of their own:

```text
  · resolved: 3, run kv-cli baseline write --prune
```

`kv-cli baseline write --prune` drops entries the run no longer produces and lowers counts to what it has. It only removes: it never adds an entry or raises a count, so it can't adopt a new finding. It needs an existing baseline, and it prints the new fingerprint to pin.

Until the baseline is pruned, a fixed finding that comes back within its count is accepted. Prune regularly.

## A baselined finding still counts against the compliance rate

A baseline changes what gates, never what is true. A baselined finding keeps its severity and stays in the report's `findings[]`, and the scope counts, `run.errors`, `run.warnings` and each file's status are what they would be without a baseline.

That is deliberate. The compliance rate the Kovallent control plane shows is computed from the uploaded report: of the functions in scope (less report-only ones), the share without an error-severity KV001 finding. It doesn't read `baselined`. A baselined KV001 is still a function that doesn't take `target_environment`, and a baselined KV002 is still a credential in the code. If a baseline raised the rate, writing one would look like fixing everything, and the rate would stop measuring the code. `kv-cli audit --baseline` passing means "nothing new"; the rate says how much is left.

## Suppressions and the baseline

A suppression is a finding silenced with a marker such as `# kovallent:allow-secret`. Every run reports the markers it honoured, on a `· suppressed:` line and in `run.suppressions[]`; `--show-suppressed` lists them. They aren't SARIF results.

The baseline records suppressions in their own list. With `--fail-on-new-suppressions`, a suppression the baseline doesn't record gates like an error, exit `1`: it goes to the author who added the marker, for review. Without `--baseline` the flag is exit `2`, since nothing tells new from old. The wrappers pass it whenever `baseline` is set. A repository that wants every new marker to gate writes a baseline from a clean tree, whose lists are empty.

A marker added later to a baselined finding is a new suppression, not a match, and the finding's own entry is resolved.

## Locally and in agents: `--changed-since`

`kv-cli audit --changed-since origin/main` audits only the files changed since the merge base with that ref, including uncommitted and untracked files. It says so: the verdict ends `(changed files only)`, as in `FAIL 2 errors, 0 warnings (changed files only)`, and the payload records `run.scoped_to` with the merge base it used. When the contract, a `dbt_project.yml` or a `databricks.yml` changed, it audits the whole tree instead, because those decide how other files are judged. With `--baseline`, resolved entries are reported only for the files it audited. A ref that doesn't resolve, a directory outside git or a shallow clone without the merge base is exit `2`.

It is for quick local and agent runs. The CI wrappers never pass it: the gate audits the whole tree, with a baseline. `baseline write` refuses it, since a baseline is a snapshot of the whole tree.

The MCP server's `audit` tool applies `.kovallent-baseline.json` beside the contract, read-only, and reports no baseline verdict, as it reports no contract verdict. No tool writes, prunes or edits the baseline, and `fix_apply` refuses a fix that would touch it. See [AI agents (MCP)](mcp.md).
