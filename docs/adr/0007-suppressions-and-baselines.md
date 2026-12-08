# 0007 — Suppressions and baselines

- **Status:** Accepted
- **Date:** 2026-12-08
- **Deciders:** the owner; see [Owner decisions](#owner-decisions)
- **Supersedes:** none
- **Amends:** [ADR 0001](0001-contract-distribution.md), exit `3` (decision 5)
- **Extends:** [ADR 0006](0006-mcp-server.md), decision 3 (decisions 5 and 7)
- **Depends on:** ADR 0001: finding identity and the contract fingerprint

## Context

### A marker leaves no trace

kv-cli has two in-code suppression markers:

- A comment carrying `secrets.ignore_marker` (`kovallent:allow-secret` by default) silences KV002
  on its line.
- A comment carrying `infrastructure.ignore_marker` (`kovallent:allow-infra`) silences KV003, in
  Python, notebooks, config files, Databricks bundle files and, as `-- kovallent:allow-infra`, dbt
  SQL models.

KV001 and KV004 have no marker. A function is exempted in the contract, by
`applies_to.exempt_name_patterns`.

Every check tests for the marker before it builds a finding: eight places in `src/audit.rs` and one
in `src/sql/rules.rs` (as of `main` at 8dd18d1). So a honoured marker leaves no trace:

- the finding is not in the text output, the payload's `findings` or the SARIF log;
- the file's entry in `run.files` reads `clean` if that was its only finding;
- the scope block never counted it, since markers apply only to KV002 and KV003, which are not
  function counts.

Nothing records that a check fired and was silenced.

Agents, and people under deadline, "fix" a finding by adding a marker. It is the smallest change
that turns a failing run green. The contract pin (ADR 0001) catches a weakened contract: changing a
marker's text, `exempt_name_patterns`, `allow_values` or `scan.exclude` changes the contract's
fingerprint, and CI fails with exit `3`. A marker added to code changes no fingerprint, and nothing
catches it.

### Adoption is all or nothing

A repository adopting kv-cli with hundreds of existing findings can fix them all before turning the
gate on, exclude the files that hold them, or mark every one of them. It has no way to gate on
*new* findings only.

ADR 0001 anticipated this. A finding has a fingerprint so that "the same problem can be recognised
across runs", for suppression and for telling "still open" from "new". It leaves out the line
number, so a finding keeps its identity when lines above it move. ADR 0001 also accepts one
collision: two KV002 findings on the same key in one file share a fingerprint.

### What reads the payload

The control plane (`kovallent/platform-app`) reads the payload in two places this ADR affects:

- **The compliance rate** (`src/compliance/summary.ts`) is derived from the scope block and from
  the KV001 findings in `findings[]` with severity `error` and `report_only: false`.
- **The informational check run** (`src/github/check-run.ts`, `verdictFromPayload`) recomputes
  kv-cli's exit code from `run.contract_drift`, `run.strict`, `findings[]` and `run.skipped`.

It validates payloads against its vendored `findings.v1.json` with Ajv. The schema doesn't forbid
additional properties, so new optional fields validate there unchanged.

### Three rules this ADR keeps

1. Anything that can silence a finding is either in the pinned contract or reported in the run.
2. A baseline changes what gates, never what is true. Severities, scope counts, each file's
   `status` and the compliance rate are the same with or without one.
3. The payload changes additively, and `schema_version` stays `1`.

## Decision

### 1. Every honoured suppression is reported

**What counts.** A suppression is a finding that a check would have reported and an in-code marker
silenced. These are not suppressions:

- `exempt_name_patterns` and framework exemptions. They are contract-level, pinned with the
  contract, and already counted in the scope block (`functions_exempt_user`,
  `functions_exempt_framework`).
- The contract's other filters: `allow_values`, `exempt_key_patterns`, `placeholder_patterns`,
  `sql.allow_names` and `scan.exclude`. They are pinned with the contract too.

**Payload.** `run.suppressions[]` has one entry per suppressed finding, sorted by path and line:

```json
"suppressions": [
  {
    "path": "jobs/archive.py",
    "line": 4,
    "code": "KV003",
    "symbol": "LEGACY_BUCKET",
    "subject": "object_store_uri",
    "marker": "kovallent:allow-infra",
    "fingerprint": "…"
  }
]
```

- **`fingerprint`** is the one the finding would have had, by ADR 0001's formula, so a suppression
  can be recognised across runs and matched against a baseline (decision 3).
- **`marker`** is the marker text that matched, as the contract configures it.
- **Nothing else.** An entry has no `message`, no `detail` and no `severity`. A KV002 entry carries
  no value in any form, not even the redacted prefix.
- **Separate from `findings[]`.** A consumer that counts `findings` to recompute the gate, as the
  control plane does, gets the same answer as before.
- **On every run.** The field is `[]` when nothing was suppressed. It is optional in the schema, so
  `schema_version` stays `1` and earlier payloads still validate.

One marked line yields one entry per finding it would have produced, after the de-duplication the
checks already apply. A literal reported by the name rule isn't reported again by a value pattern,
so one marker over one secret is one entry, not two.

**Text.** One summary line, beside the other `·` lines, is always printed when the count is
non-zero:

```text
  · suppressed: 2 (KV002 1, KV003 1)
```

`--show-suppressed` lists them in the normal file-block format, each marked `suppressed` with its
marker, as `--show-clean` lists clean files.

**SARIF.** Suppressed results are left out of the SARIF log, as they are today. They are reported
only in `run.suppressions[]` and the text output.

The ADR first proposed emitting each suppression as a result with
`suppressions: [{ "kind": "inSource" }]` (SARIF 2.1.0, the `suppression` object), so that code
scanning would show it as dismissed. A test after acceptance (kovallent/gate-test, 2026-12-08)
showed that GitHub code scanning does not act on SARIF suppressions. A result with
`"suppressions": [{"kind": "inSource"}]`, and one with `"state": "accepted"` added, both remained
open alerts across four uploads under one category. Emitting them would have turned every reviewed
marker into an open alert, so this decision's fallback applies.

The consequence: when a marker is added to a finding that code scanning already shows, the next
upload closes the alert as "Fixed", the same as a real fix. The audit record of a suppression is
kv-cli's payload and the pinned baseline (decisions 2 and 5), not code scanning.

**Options:**

- **(a) Report every suppression, always.**
- **(b) Report them only when asked**, with a flag such as `--report-suppressions`. The run that
  needs it is the one where nobody passed the flag.
- **(c) A count only, without entries.** It shows that something was silenced but not what or
  where, and gives decision 3 nothing to match.

**Recommendation:** (a), unconditionally, with no option to turn it off. A marker stays a
legitimate tool: one that was reviewed and recorded in a baseline is not new (decision 3). What
changes is that nobody can add one without it showing.

**What would change it:**

- GitHub code scanning starting to act on SARIF suppressions, for example by showing an
  `inSource` result as dismissed. Suppressed results could then be emitted to SARIF again.
- Repositories with thousands of markers might need the payload to group entries rather than list
  them.

### 2. A baseline file

`kv-cli baseline write` audits the tree as `kv-cli audit` does. It writes `.kovallent-baseline.json`
next to the discovered contract, or at the invocation root when there is none:

```json
{
  "version": 1,
  "contract_sha256": "4bc0fc3192e4e992",
  "findings": [
    { "fingerprint": "…", "code": "KV001", "path": "jobs/load_orders.py",
      "symbol": "run_load", "subject": "target_environment", "count": 1 }
  ],
  "suppressions": [
    { "fingerprint": "…", "code": "KV003", "path": "jobs/archive.py",
      "symbol": "LEGACY_BUCKET", "subject": "object_store_uri", "count": 1 }
  ]
}
```

- **Entries.** There is one entry per distinct fingerprint, and `count` is how many findings, or
  suppressions, the run had with it. `count` matters because fingerprints exclude the line: two
  KV002 findings on the same key in one file share one (ADR 0001, "Collision, accepted"). With
  `count: 1`, a second one reads as new.
- **Two lists.** Findings and suppressions are kept apart. So a marker added later to a baselined
  finding is a new suppression, not a match. The finding's own entry is then resolved.
- **No line numbers and no values.** Line numbers would make every edit above a finding churn the
  file. Values would put credentials in the repository.
- **Sorted, with nothing volatile.** Entries are sorted by path, code, symbol, subject and
  fingerprint. The file holds no timestamp and no tool version, so writing the baseline twice from
  the same tree gives the same bytes.
- **`contract_sha256`** records the contract the baseline was taken against (decisions 3 and 5).
- **Its own fingerprint.** `baseline write` prints it, computed as ADR 0001 computes the
  contract's: parse the file, serialize it canonically (compact JSON of the fields above, entries
  in sorted order), take the SHA-256 and keep the first 16 hex characters. Reformatting the file
  leaves the fingerprint unchanged; adding, removing or recounting an entry changes it.
- **What changed.** `baseline write` also prints how many entries it added and removed compared
  with the file it replaces. A rewrite that adopts new findings says so, to whoever runs it and to
  the reviewer.

`kv-cli baseline write --prune` only removes. It drops entries the run no longer produces and
lowers counts to what the run has. It never adds an entry or raises a count, so it can't adopt a
new finding.

`baseline write` refuses `--changed-since` (decision 6) with exit `2`: a baseline is a snapshot of
the whole tree.

**Options:**

- **(a) A list of fingerprints with counts**, as above.
- **(b) Entries anchored to a line.** This is precise for duplicates. But every edit above a finding
  retires it and creates a new one, which is what ADR 0001 left the line out to avoid.
- **(c) A `baseline:` section in `.kovallent.yaml`.** The contract pin would cover it, and decision
  5 would need no second pin. But the contract is policy and a baseline is a snapshot of debt.
  Every fix that pays debt down would change the contract's fingerprint, so its owner would re-pin
  for each resolved finding, and `contract show` would print hundreds of entries.
- **(d) Code scanning's alert state** (GitHub dismissals). It is GitHub-only, it lives outside the
  exit code, and local runs can't see it.

**Recommendation:** (a).

**What would change it:**

- Duplicates that have to be told apart by more than a count.
- A change to the finding fingerprint. ADR 0001 calls the algorithm irreversible; a new one would
  need a baseline `version: 2`.

### 3. How a baseline changes a run

`kv-cli audit --baseline <file>` applies a baseline.

- **Matching.** For each fingerprint, the run's findings with it are taken in path and line order.
  The first `count` of them are `baselined`, and any beyond are new. Suppressions are matched
  against the baseline's `suppressions` list the same way. A suppression that isn't in the
  baseline is new and is reported as new; this is how CI catches a newly added marker (decision 4).
- **What gates.** These gate:
  - new findings, on today's terms: errors, or every finding under `--strict`;
  - skipped files, as today;
  - new suppressions, with `--fail-on-new-suppressions`.

  A baselined finding never gates.
- **What doesn't change.** A baselined finding keeps its severity and stays in `findings[]`. These
  are all computed as they would be without a baseline:
  - the scope counts;
  - `run.errors` and `run.warnings`;
  - each file's `status`.

  A baselined KV001 is still a failing function, so the compliance rate the control plane derives
  doesn't change. The baseline changes what gates, never what is true.
- **Payload.** All the new fields are optional, and `schema_version` stays `1`:
  - `findings[].baselined` and `run.suppressions[].baselined`: `true` or `false` when a baseline was
    applied, and absent otherwise;
  - `run.baseline_path`, `run.baseline_sha256` and `run.baseline_contract_sha256`: `null` without a
    baseline;
  - `run.baseline_resolved[]`: the baseline entries the run no longer produces, as
    `{fingerprint, code, path, symbol, subject, count}`, where `count` is how many fewer
    occurrences there are than the baseline allows;
  - `run.fail_on_new_suppressions`: whether decision 4's option applied.

  With these fields, a consumer can recompute the exit code without kv-cli. The gating count is
  the new findings, counted as today, plus the gating skipped files, plus the new suppressions
  when `fail_on_new_suppressions` is true.
- **Text.**
  - File blocks list new findings.
  - Baselined findings are counted on a summary line,
    `· baselined: 214 (KV001 12, KV002 180, KV003 22)`, and listed with `--show-baselined`.
  - Resolved entries get a line of their own: `· resolved: 3, run kv-cli baseline write --prune`.
  - The verdict counts only what gates: `FAIL 2 new errors`, or `PASS no new findings`.
- **SARIF.** With a baseline, every result carries `baselineState`: `"unchanged"` for a baselined
  finding and `"new"` for any other.
- **Resolved entries don't fail the run.** The risk, recorded: a fixed finding that comes back
  within its count is accepted silently until the baseline is pruned. Failing on resolved entries
  would close that gap. But then every fix would need a rewritten baseline in the same pull
  request, and, with decision 5, a new pin from whoever owns the pins. Paying down debt would cost
  more than keeping it.
- **A baseline taken against another contract is still applied.** This is the case where
  `baseline_contract_sha256` differs from `contract_sha256`. The text output says so, and
  recommends rewriting the baseline. Finding identity doesn't include the contract: a contract
  change that adds findings shows them as new, and one that removes findings shows resolved
  entries.
- **Errors.** A missing, unreadable or malformed baseline file, or an unknown `version`, is exit
  `2`, never a pass.

**Options for resolved entries:**

- **(a) Don't fail the run.**
- **(b) Fail the run.**
- **(c) Fail it only under `--strict`.**

**Recommendation:** (a).

**What would change it:** evidence that reintroduced findings slip through in practice. Then
resolved entries should fail under `--strict`, or the wrappers should report them on the pull
request.

### 4. New suppressions in CI

With `--fail-on-new-suppressions`, every suppression not in the baseline gates like an
error-severity finding. That is exit `1`, which goes to the pull-request author who added the
marker. Exit `3` doesn't fit: a marker is a change to the code, not a change to a pinned rule.
Without `--baseline` the flag is exit `2`. Nothing tells new from old then, and a flag that
silently does nothing is a gate that is off.

**Recommendation:**

- **The bare CLI:** off by default. Locally, the summary line already shows the suppression, and
  whether a new marker is acceptable is decided in review, where CI runs.
- **The GitHub Action, GitLab component and CircleCI orb:** on whenever a baseline is configured,
  through a new `baseline` input.
- **No debt at all:** a repository that wants every new marker to gate writes a baseline from a
  clean tree. Its lists are empty, so any suppression is new.

**What would change it:** markers added locally reaching review unnoticed. Then
`--fail-on-new-suppressions` should be on by default in the pre-commit hooks too.

### 5. Pinning the baseline: exit 3, with the two drifts told apart

**Decided by the owner, 2026-12-08.**

**Why a pin.** A baseline is a file in the repository, so the pull request that adds a finding can
add it to the baseline too. ADR 0001 rejected a committed lock file for the same reason: "whoever
weakens the contract can update the lock in the same commit." Without a pin, an agent that can't
edit the contract could launder a new finding into the baseline. So the expected fingerprint lives
where the contract's does: in an organization variable (ADR 0001, stage one).

**`--expect-baseline <fingerprint>`** follows `--expect-contract`'s rules: 16 hex characters, and
an empty or malformed value is exit `2`, never a pass. It is exit `2` without `--baseline`, too. A
mismatch is **baseline drift**.

**It reuses exit `3`.** Contract drift and baseline drift both mean "this run was not judged by the
pinned rules". Both go to whoever owns the pins in CI. A fifth code would have to be added to every
wrapper, the website and the editor extension for one case. The two drifts are told apart
everywhere except the number:

- **The verdict line** reads `CONTRACT DRIFT` or `BASELINE DRIFT`. Each names the expected and the
  actual fingerprint, as `CONTRACT DRIFT` does today, and says it is not a code failure.
- **The payload.**
  - `contract_drift` keeps its exact meaning: the contract only.
  - New fields: `baseline_drift` (boolean), `baseline_expected` and `baseline_sha256`.
  - New `run.drift_kind`: `"contract"`, `"baseline"` or `null`, so a script can branch on the
    cause without parsing text.
- **SARIF.** A run-level notification (`invocations[0].toolExecutionNotifications`) names which pin
  failed, with the expected and actual fingerprints. Its `properties.drift_kind` holds the same
  value as the payload's. Today's SARIF log has no drift notification at all, so this covers
  contract drift too. The wrappers read it from the log they wrote, before any upload, so it
  doesn't depend on what code scanning does with it.
- **The CI wrappers.** On exit `3`, each reads `drift_kind` and prints a cause-specific message:
  "Contract drift: .kovallent.yaml no longer matches the pinned fingerprint", or "Baseline drift:
  .kovallent-baseline.json no longer matches the pinned fingerprint".
  - The GitHub Action reads `drift_kind` from its JSON report with `jq`, which its summary step
    already uses.
  - The GitLab component and the CircleCI orb write only SARIF, and their images
    (`buildpack-deps`, `cimg/base`) have no JSON parser. They match the notification's
    `"drift_kind": "baseline"` line with `grep`. kv-cli pretty-prints SARIF with `serde_json`, one
    property per line, and a test pins that line's form.
- **If both pins fail, the run reports contract drift.** `drift_kind` is `"contract"`, and
  `baseline_drift` is `false` because it wasn't evaluated. A baseline is taken against a contract,
  so comparing it under a different contract is meaningless.
- **Precedence is unchanged.** `2` outranks `3`, and `3` outranks `1`. Today a malformed expected
  fingerprint or an invalid contract returns exit `2` before drift is checked, and drift returns
  before findings are counted (`src/main.rs`, `run_audit`).
- **The MCP `audit` tool** takes no expected baseline. So `baseline_drift` is always `false` there,
  `drift_kind` is always `null`, and there is no `BASELINE DRIFT` verdict. This extends ADR 0006,
  decision 3, which says the same of the contract.

**Every legitimate baseline change needs a new pin**, a prune included, because it changes the
fingerprint. The pin is updated in the same pull request, as a contract change's is
([Configuration](../configuration.md)).

**The amendment to ADR 0001.** This ADR widens exit `3` in ADR 0001's exit-code table:

| Code | Meaning | Escalates to |
| --- | --- | --- |
| `3` | drift: the run was not judged by the pinned contract or the pinned baseline | whoever owns the pins |

The wider meaning applies from the kv-cli release that adds `--expect-baseline`. Until then, exit
`3` can only be contract drift. Nothing changes for anyone who doesn't pin a baseline: their exit
`3` is still only contract drift. ADR 0001's own text is left as it is; this section is the
amendment.

**Surfaces that label exit `3`.** Each is reworded to "drift (contract or baseline)". These are
the ones in this repository, as of `main` at 8dd18d1:

- `src/main.rs`:
  - the exit-code table on `EXIT_DRIFT`;
  - the top-level `--help`;
  - the `Exit codes:` line in `audit --help`.

  The `--expect-contract` help stays as it is, and `--expect-baseline` gets its own.
- `README.md`, the exit-code table; and `docs/ci.md`, the exit-code table.
- The GitHub Action:
  - `action.yml`, the `exit-code` and `verdict` output descriptions;
  - `action/audit.sh`, the verdict mapping;
  - `action/summary.sh`, the exit-3 verdict and its row in the summary table.
- `templates/kv-cli.yml`, the verdict mapping.
- `orb/src/scripts/audit.sh`, the verdict mapping; and `orb/src/commands/audit.yml`, the
  description.
- `docs/mcp.md`, "There is no `CONTRACT DRIFT` verdict here", which gains `BASELINE DRIFT`.

Sentences that say a *contract* mismatch exits `3` stay true and are left alone:
`docs/contract-pinning.md`, `docs/configuration.md`, `docs/standards/workflows/kovallent.yml` and
the README's pinning section.

`kv-cli explain` lists no exit codes, so it has nothing to change. Outside this repository:

- **The website's exit-code list** is reworded.
- **The control plane** names its verdicts after kv-cli's exit codes. It needs baseline drift in
  `RunVerdict`, `verdictFromPayload` and the check run's title and headline
  (`src/github/check-run.ts`), and in the dashboard's drift text (`web/src/lib/run-text.ts`,
  `web/src/components/DriftNotice.tsx`).
- **The VS Code extension** never passes either expected fingerprint and treats exit `3` as a tool
  error, so its behaviour is unaffected. This is as the owner describes it: the extension's source
  isn't in this repository to check.

**Options:**

- **(a) Reuse exit `3`, with `drift_kind`.** Decided.
- **(b) A new exit `4` for baseline drift.** Rejected. It is more surface for one case: every
  wrapper, the website and the extension would learn a fifth code. And the cost it would avoid is
  already avoided by the verdict line and `drift_kind`.
- **(c) Baseline drift as exit `1`.** Rejected. It would send a change to a pinned file to the
  pull-request author rather than to whoever owns the pins.
- **(d) No pin, with the committed file trusted.** Rejected, for ADR 0001's reason: the same
  commit can change both.

**What would change it:** a third kind of pin. At that point a code of its own may cost less than a
third message on every surface.

### 6. `--changed-since <git-ref>`

`kv-cli audit --changed-since <ref>` audits only the files changed since a ref, for fast local runs
and for agents that run kv-cli in a shell.

- **Which files.** It takes the files that differ between the merge base of `<ref>` and `HEAD` and
  the working tree, plus untracked files that aren't ignored. Deleted files are skipped. The list
  is then narrowed by the paths given and by the contract's `scan.include` and `scan.exclude`. With
  the merge base, `--changed-since origin/main` means "this branch's changes", not "every
  difference from `main`'s tip".
- **Soundness.** No rule reads a file other than the one it reports on, so a changed-file run finds
  exactly what a whole-tree run finds in those files. Three other files decide *how* a file is
  read, though:
  - the contract;
  - the nearest `dbt_project.yml`, which decides which `.sql` files are dbt models
    (`src/sql/discover.rs`);
  - a bundle root's `databricks.yml`, whose `include:` decides which YAML files are bundle files
    (`src/bundle.rs`).

  When any of the three changed since the ref, the run audits the whole tree and says so.
- **A future cross-file rule would break this.** For example, a rule that follows a call into
  another module, or checks a dbt model against a YAML file that documents it. Such a rule would
  have to widen the changed set to the files it depends on, or `--changed-since` would have to go.
  Adding one is an amendment to this decision.
- **Errors.** A ref that doesn't resolve, a directory that isn't a git repository, or a shallow
  clone without the merge base is exit `2`. The ref is passed to git after `--end-of-options`.
- **Reporting.**
  - A scoped run's verdict names its scope: `PASS (changed files only)`,
    `FAIL 2 errors (changed files only)`.
  - The payload records `run.scoped_to: { "changed_since": "origin/main", "base": "<sha>" }`.
    `base` is the merge base it resolved to, since a ref moves. `scoped_to` is `null` on a
    whole-tree run.
  - With `--baseline`, resolved entries are reported only for files the run scanned.

**Options:**

- **(a) A git-based `--changed-since`.**
- **(b) Paths only.** This already works: the caller computes the list. But every caller gets the
  merge base and untracked files wrong in its own way.
- **(c) A cache of earlier results**, keyed by file hash. It is more machinery, and the result
  depends on state that CI doesn't have.

**Recommendation:** (a), for local and agent use. The CI wrappers never pass it: the gate audits
the whole tree, with a baseline.

**What would change it:** a cross-file rule, as above.

### 7. Agents

This extends ADR 0006, decision 3. It doesn't replace it.

- **No MCP tool writes or prunes a baseline.**
- **No tool takes a baseline path, an expected baseline, `--changed-since` or
  `--fail-on-new-suppressions` from the agent.** The `audit` tool already takes paths inside the
  workspace, so an agent can scope a run without a ref.
- **The `audit` tool applies the repository's baseline read-only, when there is one.** It uses
  `.kovallent-baseline.json` next to the discovered contract, as
  `kv-cli audit --baseline <that file>` would. The agent can't choose another file or turn it off.
  Results report `baselined`, `run.suppressions[]` and resolved entries as the CLI does.
- **No baseline verdict.** `baseline_expected` is always `null`, `baseline_drift` always `false`
  and `drift_kind` always `null`, and there is no `BASELINE DRIFT` verdict (decision 5).
- **`fix_apply` refuses `.kovallent-baseline.json`.** It joins `.kovallent.yaml` in
  `check_planned` (`src/mcp/tools.rs`), matched by file name. `fix` never plans a change to a JSON
  file, so this is a second line of defence, as the contract check is.
- **The tool's description says that a baselined finding is existing debt, not a pass.**

ADR 0006 says that "no tool waives, baselines, suppresses or acknowledges a finding". That still
holds: reporting a suppression or a baseline is not acknowledging one. No argument is added, so the
[Tools](0006-mcp-server.md#tools) table keeps its arguments; the `audit` row's description changes.

An agent with a shell can still run `kv-cli baseline write`, or edit the file. As with the contract
in ADR 0006, what catches it is the pin in CI (decision 5), not this server.

**Options:**

- **(a) Read-only reporting, with the baseline at the default path.**
- **(b) A `baseline` argument on `audit`.** An agent could point it at a file it wrote.
- **(c) Never apply a baseline in MCP.** Every old finding would read as gating, which isn't what
  CI decides. It pushes an agent toward fixing debt outside its task, or adding markers, which
  decision 1 now reports.

**Recommendation:** (a).

**What would change it:** an MCP tool that becomes part of the gate. ADR 0006 rules that out.

### 8. What this ADR does not do

- **No expiry dates** on baseline entries.
- **No justification text** on markers. A form such as `kovallent:allow-secret: <reason>` could
  come later.
- **No server-side storage** of baselines.
- **No baselining of skipped files.** An unreadable file always gates, and a syntax error gates
  under `--strict`, with or without a baseline. They have no fingerprint to match.

## Consequences

**A marker shows in the payload and the text output.** That is the point. It also means a
repository with many reviewed markers sees one more summary line on every run.

**Code scanning is not the record of a suppression.** GitHub code scanning doesn't act on SARIF
suppressions, so suppressed results are left out of SARIF (decision 1). When a marker is added, the
next upload closes the alert as "Fixed". The audit record of a suppression is kv-cli's payload
(`run.suppressions[]`) and the pinned baseline, not code scanning. Anyone who reviews alerts there
sees a closed alert, not why it closed.

**The control plane's check run will disagree with the gate until it learns baselines.**
`verdictFromPayload` counts every error finding as gating. Until it reads `baselined`,
`fail_on_new_suppressions` and `drift_kind`, it labels a passing baselined run "Findings", and a
baseline-drift run as findings or compliant. The dashboard's drift text reads only
`contract_drift`, so it doesn't show baseline drift either. The check run is informational, never
the gate, so nothing merges or blocks wrongly. The owner accepted this: the control plane's
check-run support is a backlog item, not a release blocker
([question 12](#owner-decisions)). The compliance rate needs no change.

**A scoped run is not a whole-tree claim.** Uploads normally come from the wrappers, which never
scope a run. But the control plane should ignore, or label, a payload whose `run.scoped_to` is set.

**Pins move more often.** Each baseline rewrite or prune needs the pin updated by whoever owns it.
That is the price of a baseline nobody can quietly widen, and it is why resolved entries don't
fail the run.

**A moved or renamed file's baselined findings read as new**, and the old entries as resolved,
because the path is part of the fingerprint. The pull request that moves the file rewrites the
baseline, and the pin is updated.

**Beyond a count, kv-cli can't tell which duplicate is new.** When a fingerprint has more
occurrences than its count, the last ones in line order are reported as new. The truly new one may
be earlier in the file. The reviewer sees every occurrence of the fingerprint, so nothing is
hidden, but the one marked new may not be the one that was added.

## Effort

Estimates are in engineer-days, tests and docs included.

| Decision | kv-cli | Elsewhere |
| --- | --- | --- |
| 1. Suppressions reported | 3–4: route the nine marker sites to suppressions through the existing de-duplication; payload field and schema; summary line and `--show-suppressed`; a test that suppressed results stay out of SARIF; a test that no KV002 suppression carries a value in any output | — |
| 2. Baseline file | 2–3: `baseline write` and `--prune`; the file format; the canonical fingerprint, with a golden test like ADR 0001's; the added and removed summary | — |
| 3. Baseline in a run | 3: matching with counts; payload fields; summary lines and `--show-baselined`; `baselineState`; resolved entries; the exit-2 cases | Control plane, backlog: `verdictFromPayload` reads `baselined`, 1 |
| 4. New suppressions | 1: the flag and its exit-2 case | Wrappers: `baseline` and `expect-baseline` inputs on all three, with their CI tests, 2 |
| 5. Baseline pin | 2: `--expect-baseline`; `drift_kind`; the `BASELINE DRIFT` verdict; the SARIF drift notification for both kinds; the rewording in `--help` and docs | Wrappers: cause-specific messages, 1. Control plane, backlog: verdict, check-run text and dashboard, 1–2. Website and extension docs: outside these repositories |
| 6. `--changed-since` | 2: file listing from git (merge base, untracked, deleted); the whole-tree fallback; the verdict suffix and `scoped_to`; the exit-2 cases | Control plane: ignore or label scoped uploads, 0.5 |
| 7. Agents | 1: the baseline in the `audit` tool; the `check_planned` refusal; the tool description; `docs/mcp.md`; tests | — |
| 8. Not done | — | — |

Plus 1–2 days for a new `docs/baselines.md` and the changes to `docs/json-payload.md`,
`docs/ci.md` and the README. That is about 15–18 days in kv-cli, and about 6 outside it. Of
those 6, the control plane's 2–3 days of baseline and baseline-drift work are backlog and don't
block the kv-cli release (question 12).

## Owner decisions

All were answered on 2026-12-08, before acceptance. Each answer is part of the decision it names,
and the numbering is kept so references stay valid.

**Decided with the brief:**

- **Decision 5.** Baseline drift reuses exit `3`. The two drifts are told apart by the verdict line,
  `drift_kind`, the SARIF notification and the wrappers' messages. Contract drift is reported when
  both pins fail. ADR 0001's exit `3` widens.

**Answered.** Questions 1 to 11 were decided as this ADR recommended:

1. **Decision 1.** Every honoured suppression is reported, with no way to turn it off.
2. **Decision 2.** The file is `.kovallent-baseline.json`, beside the contract. It keeps findings
   and suppressions in separate lists, and holds nothing volatile.
3. **Decision 3.** Resolved entries don't fail the run. The owner accepts the risk that a
   reintroduced finding passes until the baseline is pruned.
4. **Decision 3.** A baseline taken against another contract is applied, with a note. It is not
   refused with exit `2`.
5. **Decision 3.** Baselined findings are left out of the text file blocks by default, and listed
   with `--show-baselined`.
6. **Decisions 3 and 7.** `audit` applies a baseline only when `--baseline` names it, and doesn't
   discover the file on its own. With discovery, a pull request could add a baseline file and pass
   in any CI that doesn't pin one. Pre-commit users pass `--baseline` in `args`. The MCP `audit`
   tool is the exception (question 10).
7. **Decision 4.** The wrappers turn on `--fail-on-new-suppressions` whenever a baseline is
   configured, with no input to turn it off. They also require `expect-baseline` whenever
   `baseline` is set, and an empty value is exit `2`, as for `expect-contract`.
8. **Decision 5.** The Action's `verdict` output gains a `baseline-drift` value, and
   `contract-drift` keeps its meaning, as the payload's `contract_drift` does.
9. **Decision 5.** The GitLab component and the orb read `drift_kind` by matching its line in the
   SARIF log. Having kv-cli print the drift verdict to stderr whatever the `--format`, for the
   wrappers to rely on, was not chosen.
10. **Decision 7.** The MCP `audit` tool applies the baseline at the default path when one exists.
11. **Decision 6.** `--changed-since` uses merge-base semantics and includes untracked files. It
    falls back to the whole tree when the contract, a `dbt_project.yml` or a `databricks.yml`
    changed, and records the merge base in `scoped_to.base`.

Question 12 was answered against the recommendation:

12. **Sequencing.** No: the control plane's check-run support is a backlog item, not a release
    blocker. The kv-cli release that adds `--baseline` doesn't wait for it. Until it lands, the
    check run can disagree with the gate ([Consequences](#consequences)).

**Accepted as written.** These are the corrections this ADR made to the brief it was written from,
and the design details it added:

- **Corrections:**
  - A suppression was never part of the scope block. What it hides today is the finding, its SARIF
    result and the file's status ([Context](#context)).
  - `kv-cli explain` lists no exit codes. The website and the VS Code extension are outside this
    repository, and the extension's behaviour is recorded as the owner describes it (decision 5).
  - The GitLab component and the orb have no JSON parser, so they read `drift_kind` from the SARIF
    log. The log gains a drift notification for both kinds of drift (decision 5).
  - The control plane's check run and dashboard need changes; its compliance rate doesn't
    ([Consequences](#consequences)).
  - `--changed-since` falls back to the whole tree when a file that decides how other files are
    read has changed (decision 6).
- **Added design details:** questions 2, 4, 6, 7 and 8.

**Tested after acceptance (kovallent/gate-test, 2026-12-08).** GitHub code scanning does not act
on SARIF suppressions. A result with `"suppressions": [{"kind": "inSource"}]`, and one with
`"state": "accepted"` added, both remained open alerts across four uploads under one category.
Decision 1's fallback is adopted: suppressed results are left out of SARIF and reported only in
`run.suppressions[]` and the text output.
