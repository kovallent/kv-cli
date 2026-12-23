# Run Kovallent after every agent edit (client hooks)

[`kov mcp`](mcp.md) answers only the tools an agent chooses to call. A client hook is different: the agent's client runs it after every file the agent edits, whether or not the agent cooperates. The first hook below runs `kov audit` on the file the agent just changed and hands the findings back to the agent, so a hardcoded credential or a missing contract parameter is in front of the agent the moment it writes it, not at review. The second runs when the agent finishes responding and audits everything that differs from the last commit, which catches the files a shell command rewrote.

**It reports; the agent decides; CI gates.**

- The edit hook runs one command, `kov audit --format json -- <edited file>`, and the end-of-turn hook runs `kov audit --format json --changed-since HEAD`. Neither **ever runs `kov fix`**, so they change no file.
- They never pass `--baseline`, `--config`, `--expect-contract` or `--expect-baseline`. They audit with the contract `kov audit` finds, as CI does, and report every finding in the files they audit, including ones a [baseline](baselines.md) records.
- They can't block or undo an edit: they run after it has happened. The end-of-turn hook can keep the agent working, once per turn, so that it reads the findings. What to do with the findings is the agent's call, and whether the change passes is CI's.

## What each layer guarantees

| Layer | Runs | Guarantees | Can be skipped by |
| --- | --- | --- | --- |
| Edit hook (this page) | After every file edit the agent makes | The agent sees the findings for the file it just changed, without asking | Whoever controls the agent's settings: removing the entry, or `disableAllHooks`. A shell command that writes the file |
| End-of-turn hook (this page) | When the agent finishes responding | The agent sees the findings for every uncommitted change, whatever wrote it | Whoever controls the agent's settings, as above. A commit made during the turn |
| [`kov mcp`](mcp.md) | When the agent calls a tool | Audits, rule pages and fix previews when the agent asks for them | The agent, by not calling it |
| [pre-commit](../README.md#pre-commit) | On `git commit` | No commit with findings, on a machine that has the hook installed | Anyone, with `git commit --no-verify` |
| [CI](ci.md) | On every pull request | **The gate**: Kovallent's exit code, with the pinned contract and, optionally, a pinned baseline | Only whoever can edit the workflow; protect it with code-owner review and a required check |

Only CI is a gate. The others are early warnings: each makes a failing pull request less likely, and none can make a pull request pass.

## Claude Code

Checked against Claude Code's [hooks reference](https://code.claude.com/docs/en/hooks) and [hooks guide](https://code.claude.com/docs/en/hooks-guide) on 2026-12-09, and the edit hook run with Claude Code 2.1.340. The end-of-turn hook was checked against the same pages on 2026-12-22 and run with Claude Code 2.1.312 in headless (`claude -p`) sessions. Follow those pages if they have changed since.

The example is three files in [`examples/agent-hooks/claude-code/`](../examples/agent-hooks/claude-code/):

- [`kov-audit.sh`](../examples/agent-hooks/claude-code/kov-audit.sh), the edit hook. It needs bash, `jq` and `kov` on `PATH`.
- [`kov-audit-stop.sh`](../examples/agent-hooks/claude-code/kov-audit-stop.sh), the end-of-turn hook. It also needs `git`, and `jq` 1.6 or later.
- [`settings.json`](../examples/agent-hooks/claude-code/settings.json), the hooks' entries for Claude Code's settings.

Each hook works without the other. Together, the first reports early and the second reports what the first can't see.

### Install

1. Copy the scripts into the repository and make them executable:

   ```bash
   mkdir -p .claude/hooks
   ```

   ```bash
   cp path/to/kovallent/examples/agent-hooks/claude-code/kov-audit*.sh .claude/hooks/
   ```

   ```bash
   chmod +x .claude/hooks/kov-audit*.sh
   ```

2. Add the `hooks` entries from `settings.json` to `.claude/settings.json`, merging it with any hooks already there. That file is for the whole project and can be committed, so everyone's agent runs the hooks. Use `.claude/settings.local.json` to try it on your own first; Claude Code gitignores that file when it saves a setting to it.

   ```json
   {
     "hooks": {
       "PostToolUse": [
         {
           "matcher": "Edit|Write|NotebookEdit",
           "hooks": [
             {
               "type": "command",
               "command": "${CLAUDE_PROJECT_DIR}/.claude/hooks/kov-audit.sh",
               "args": [],
               "timeout": 60
             }
           ]
         }
       ],
       "Stop": [
         {
           "hooks": [
             {
               "type": "command",
               "command": "${CLAUDE_PROJECT_DIR}/.claude/hooks/kov-audit-stop.sh",
               "args": [],
               "timeout": 60
             }
           ]
         }
       ]
     }
   }
   ```

3. In Claude Code, type `/hooks` to check that both hooks are listed.

### How the edit hook works

Each part follows the hooks reference:

- **The event.** `PostToolUse` runs after the tool call, so the hook audits the file as the edit left it.
- **The matcher.** `Edit|Write|NotebookEdit` names the three tools that edit files. A matcher of only letters, digits, `_`, `-`, spaces, `,` and `|` is an "exact string, or list of exact strings separated by `|` or `,`", not a regular expression, so it matches those three tools and nothing else.
- **The edited path.** Claude Code passes the tool call as JSON on the hook's stdin. `tool_input` holds the tool's arguments: `Edit` and `Write` name the file in `tool_input.file_path`, which "is always absolute", and `NotebookEdit` names it in `tool_input.notebook_path`. The script reads it with `jq` and audits that one file.
- **The command.** The `args` array makes Claude Code run the script directly rather than through a shell, which the reference recommends for a command that uses a path placeholder. `${CLAUDE_PROJECT_DIR}` is "the project root where the session started".
- **The exit code.** "Claude never sees stderr from a hook that exits 0." For `PostToolUse`, the reference says to "exit 2 instead so Claude sees the stderr even though the tool already ran". So the script exits `0`, silently, when Kovallent finds nothing, and exits `2` with the findings on stderr when it finds something. It does the same, with Kovallent's error, when Kovallent can't check the file, for example because the agent has made `.kovallent.yaml` invalid. It also exits `2` when `jq` or `kov` isn't on `PATH`, and asks the agent to tell you, so that silence never passes for a clean audit.

A file Kovallent has no reader for, such as a Markdown file, or one the contract's `scan.exclude` covers, produces nothing. A Python file Kovallent could only partly parse is reported as not fully checked.

### How the end-of-turn hook works

- **The event.** `Stop` runs when "the main Claude Code agent has finished responding", and not when you interrupt it. It has no matcher. The hooks guide recommends it for this case: Claude "can also create or modify files by running shell commands", and a `Stop` hook "scans the working tree once per turn".
- **The files.** [`--changed-since HEAD`](baselines.md#locally-and-in-agents---changed-since) covers staged, unstaged and untracked files, and leaves out deleted and gitignored ones. When the contract, a `dbt_project.yml` or a `databricks.yml` is among them, Kovallent audits the whole tree, because those decide how other files are judged. In a repository with no commit yet, the hook audits every file that isn't ignored.
- **The directory.** The input's `cwd` is where Claude is working, which may be a subdirectory or another worktree. The hook audits from the root of that git repository.
- **Once per turn.** `stop_hook_active` is `true` "when Claude Code is already continuing as a result of a stop hook". The hook then exits `0` without auditing, so a finding the agent can't fix never holds the turn open.
- **The answer.** With findings, or when Kovallent can't run the audit, the script prints `{"decision": "block", "reason": "..."}` and exits `0`. Claude receives the reason and keeps working. Exiting `2` with the findings on stderr does the same, with one exception: when stderr contains `No such file`, Claude Code "assumes a missing script" and the findings are lost. With nothing to report the script prints nothing. When `jq`, `git` or `kov` isn't on `PATH`, it blocks once in the same way and asks the agent to tell you that nothing was audited. It exits `1`, a non-blocking error the agent doesn't see, when the directory isn't in a git repository.

The report has the same form as the edit hook's, cut at 50 lines, and reminds the agent that some findings may not be its own.

### What the agent sees

After an edit to `samples/deploy.py`, the edit hook had Claude Code show the agent this (abridged; the real run listed all 19 findings):

```text
kov audit found 13 errors, 6 warnings in samples/deploy.py:
  samples/deploy.py:11  error  KV002  `DB_PASSWORD` is assigned a hardcoded literal
      value "s3…" (<redacted>, 20 chars) - load it from the environment or a secret store
  samples/deploy.py:20  error  KV001  `deploy_service` is missing contract parameter `target_environment`
      expected signature to declare `target_environment: str = "dev"`
      in scope: name matches applies_to.name_patterns "deploy*"
  …
What each rule checks and how to fix it: kov explain <code> (KV001, KV002).
Fix the code rather than adding a kovallent:allow-* marker: every marker is reported, and CI can fail on new ones.
This hook only reports and changed nothing. CI runs the gate.
```

Credentials are redacted exactly as in Kovallent's terminal output, so no value reaches the model's context or the session transcript.

### Limits

- **Whoever controls the agent's settings can turn it off.** Deleting the entries does it, and so does `"disableAllHooks": true` in a settings file. An organization can deploy the hooks in Claude Code's managed policy settings instead: the reference says `disableAllHooks` set in user, project or local settings "can't disable those managed hooks", and `allowManagedHooksOnly` blocks every hook that isn't managed.
- **Not every write is an edit.** The reference notes that Claude Code doesn't run a `PostToolUse` hook matching `Edit|Write` when a `Bash` command, or a process outside Claude Code, rewrites the file. The end-of-turn hook covers those files, but only at the end of the turn, and only while they are uncommitted.
- **Files committed during the turn are missed.** The end-of-turn hook compares the working tree with `HEAD`, so a file a shell command wrote and the agent then committed no longer differs. CI still audits it.
- **The end-of-turn hook reports once per turn.** It doesn't check the agent's fix in the same turn. The edit hook does if the fix is an edit; otherwise the next turn's run does.
- **It audits from the repository's root.** A contract that sits in a subdirectory isn't found from there. If CI audits a subdirectory, add that path to both `kov audit` commands in the script.
- **One file at a time.** The edit hook audits the file the agent edited, as Kovallent's rules are per file. A file that is fine on its own still goes through the whole-tree audit in CI.
- **Existing findings come back on every edit.** In a file with findings the agent didn't write, each edit replays them. That is deliberate (the agent is changing that file), but it is noise in a file with a lot of debt. The end-of-turn hook likewise replays the findings in uncommitted files at the end of every turn, your own changes included, until they are fixed or committed.

## Cursor

Kovallent doesn't ship a Cursor hook configuration. When this page was written, Cursor's hooks documentation couldn't be read and checked from here, and a configuration that isn't checked against the client's own documentation could quietly never run. Until one is, use the two things that work in Cursor today:

- [`kov mcp`](mcp.md#cursor), so the agent can audit, read the rules and preview fixes when it asks.
- The Kovallent editor extension, `kovallent.kv-cli-vscode` on [Open VSX](https://open-vsx.org/extension/kovallent/kv-cli-vscode), which shows Kovallent's findings in the editor whenever a file is saved.

Neither runs on every agent edit the way a hook does, and neither is a gate: CI is.
