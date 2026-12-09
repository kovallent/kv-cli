# Run kv-cli after every agent edit (client hooks)

[`kv-cli mcp`](mcp.md) answers only the tools an agent chooses to call. A client hook is different: the agent's client runs it after every file the agent edits, whether or not the agent cooperates. The hook below runs `kv-cli audit` on the file the agent just changed and hands the findings back to the agent, so a hardcoded credential or a missing contract parameter is in front of the agent the moment it writes it, not at review.

**It reports; the agent decides; CI gates.**

- The hook runs one command, `kv-cli audit --format json -- <edited file>`. It **never runs `kv-cli fix`**, so it changes no file.
- It never passes `--baseline`, `--changed-since`, `--config`, `--expect-contract` or `--expect-baseline`. It audits with the contract `kv-cli audit` finds, as CI does, and it reports every finding in the file, including ones a [baseline](baselines.md) records: the agent is editing that file, so it sees all of it.
- It can't block or undo the edit: it runs after the edit has happened. What to do with the findings is the agent's call, and whether the change passes is CI's.

## What each layer guarantees

| Layer | Runs | Guarantees | Can be skipped by |
| --- | --- | --- | --- |
| Agent hook (this page) | After every file edit the agent makes | The agent sees the findings for the file it just changed, without asking | Whoever controls the agent's settings: removing the entry, or `disableAllHooks` |
| [`kv-cli mcp`](mcp.md) | When the agent calls a tool | Audits, rule pages and fix previews when the agent asks for them | The agent, by not calling it |
| [pre-commit](../README.md#pre-commit) | On `git commit` | No commit with findings, on a machine that has the hook installed | Anyone, with `git commit --no-verify` |
| [CI](ci.md) | On every pull request | **The gate**: kv-cli's exit code, with the pinned contract and, optionally, a pinned baseline | Only whoever can edit the workflow; protect it with code-owner review and a required check |

Only CI is a gate. The other three are early warnings: each makes a failing pull request less likely, and none can make a pull request pass.

## Claude Code

Checked against Claude Code's [hooks reference](https://code.claude.com/docs/en/hooks) and [hooks guide](https://code.claude.com/docs/en/hooks-guide) on 2026-12-09, and run with Claude Code 2.1.340. Follow those pages if they have changed since.

The example is two files in [`examples/agent-hooks/claude-code/`](../examples/agent-hooks/claude-code/):

- [`kv-cli-audit.sh`](../examples/agent-hooks/claude-code/kv-cli-audit.sh), the hook. It needs bash, `jq` and `kv-cli` on `PATH`.
- [`settings.json`](../examples/agent-hooks/claude-code/settings.json), the hook's entry for Claude Code's settings.

### Install

1. Copy the script into the repository and make it executable:

   ```bash
   mkdir -p .claude/hooks
   ```

   ```bash
   cp path/to/kv-cli/examples/agent-hooks/claude-code/kv-cli-audit.sh .claude/hooks/
   ```

   ```bash
   chmod +x .claude/hooks/kv-cli-audit.sh
   ```

2. Add the `hooks` entry from `settings.json` to `.claude/settings.json`, merging it with any hooks already there. That file is for the whole project and can be committed, so everyone's agent runs the hook. Use `.claude/settings.local.json` to try it on your own first; Claude Code gitignores that file when it saves a setting to it.

   ```json
   {
     "hooks": {
       "PostToolUse": [
         {
           "matcher": "Edit|Write|NotebookEdit",
           "hooks": [
             {
               "type": "command",
               "command": "${CLAUDE_PROJECT_DIR}/.claude/hooks/kv-cli-audit.sh",
               "args": [],
               "timeout": 60
             }
           ]
         }
       ]
     }
   }
   ```

3. In Claude Code, type `/hooks` to check that the hook is listed.

### How it works

Each part follows the hooks reference:

- **The event.** `PostToolUse` runs after the tool call, so the hook audits the file as the edit left it.
- **The matcher.** `Edit|Write|NotebookEdit` names the three tools that edit files. A matcher of only letters, digits, `_`, `-`, spaces, `,` and `|` is an "exact string, or list of exact strings separated by `|` or `,`", not a regular expression, so it matches those three tools and nothing else.
- **The edited path.** Claude Code passes the tool call as JSON on the hook's stdin. `tool_input` holds the tool's arguments: `Edit` and `Write` name the file in `tool_input.file_path`, which "is always absolute", and `NotebookEdit` names it in `tool_input.notebook_path`. The script reads it with `jq` and audits that one file.
- **The command.** The `args` array makes Claude Code run the script directly rather than through a shell, which the reference recommends for a command that uses a path placeholder. `${CLAUDE_PROJECT_DIR}` is "the project root where the session started".
- **The exit code.** "Claude never sees stderr from a hook that exits 0." For `PostToolUse`, the reference says to "exit 2 instead so Claude sees the stderr even though the tool already ran". So the script exits `0`, silently, when kv-cli finds nothing, and exits `2` with the findings on stderr when it finds something. It does the same, with kv-cli's error, when kv-cli can't check the file, for example because the agent has made `.kovallent.yaml` invalid. It exits `1` when `jq` or `kv-cli` isn't installed: a non-blocking error, since that is for you to fix, not the agent.

A file kv-cli has no reader for, such as a Markdown file, or one the contract's `scan.exclude` covers, produces nothing. A Python file kv-cli could only partly parse is reported as not fully checked.

### What the agent sees

After an edit to `samples/deploy.py`, Claude Code showed the agent this (abridged; the real run listed all 19 findings):

```text
kv-cli audit found 13 errors, 6 warnings in samples/deploy.py:
  samples/deploy.py:11  error  KV002  `DB_PASSWORD` is assigned a hardcoded literal
      value "s3…" (<redacted>, 20 chars) - load it from the environment or a secret store
  samples/deploy.py:20  error  KV001  `deploy_service` is missing contract parameter `target_environment`
      expected signature to declare `target_environment: str = "dev"`
      in scope: name matches applies_to.name_patterns "deploy*"
  …
What each rule checks and how to fix it: kv-cli explain <code> (KV001, KV002).
Fix the code rather than adding a kovallent:allow-* marker: every marker is reported, and CI can fail on new ones.
This hook only reports and changed nothing. CI runs the gate.
```

Credentials are redacted exactly as in kv-cli's terminal output, so no value reaches the model's context or the session transcript.

### Limits

- **Whoever controls the agent's settings can turn it off.** Deleting the entry does it, and so does `"disableAllHooks": true` in a settings file. An organization can deploy the hook in Claude Code's managed policy settings instead: the reference says `disableAllHooks` set in user, project or local settings "can't disable those managed hooks", and `allowManagedHooksOnly` blocks every hook that isn't managed.
- **Not every write is an edit.** The reference notes that Claude Code doesn't run a `PostToolUse` hook matching `Edit|Write` when a `Bash` command, or a process outside Claude Code, rewrites the file. Those changes reach pre-commit and CI unaudited by the hook.
- **One file at a time.** The hook audits the file the agent edited, as kv-cli's rules are per file. A file that is fine on its own still goes through the whole-tree audit in CI.
- **Existing findings come back on every edit.** In a file with findings the agent didn't write, each edit replays them. That is deliberate (the agent is changing that file), but it is noise in a file with a lot of debt.

## Cursor

kv-cli doesn't ship a Cursor hook configuration. When this page was written, Cursor's hooks documentation couldn't be read and checked from here, and a configuration that isn't checked against the client's own documentation could quietly never run. Until one is, use the two things that work in Cursor today:

- [`kv-cli mcp`](mcp.md#cursor), so the agent can audit, read the rules and preview fixes when it asks.
- The kv-cli editor extension, `kovallent.kv-cli-vscode` on [Open VSX](https://open-vsx.org/extension/kovallent/kv-cli-vscode), which shows kv-cli's findings in the editor whenever a file is saved.

Neither runs on every agent edit the way a hook does, and neither is a gate: CI is.
