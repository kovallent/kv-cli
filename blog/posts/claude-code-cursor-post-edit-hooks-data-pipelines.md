---
title: Wiring Claude Code and Cursor hooks to catch pipeline environment bugs before git commit
subtitle: How to wire Claude Code PostToolUse hooks and Cursor stop hooks to catch Python data pipeline environment bugs before git commit.
description: How to wire Claude Code PostToolUse hooks and Cursor stop hooks to catch Python data pipeline environment bugs before git commit.
slug: claude-code-cursor-post-edit-hooks-data-pipelines
date: 2026-12-21
updated: 2026-12-22
tags: [python, dataengineering, ai, cursor]
draft: false
crosspost: true
---

When a coding agent edits a Python ETL job, a dbt model or a Databricks bundle, waiting until `git commit` or a red CI run to spot a hardcoded credential or a pinned production bucket costs context and CI minutes.

Writing "always run our linter" in `CLAUDE.md` or a system prompt works inconsistently over long sessions and after context compaction. Lifecycle hooks fire on tool or turn events, not the model's memory ([CircleCI, 2026-03-18](https://circleci.com/blog/test-hooks-ai-development/)).

*Updated 2026-12-22: a reader pointed out that the matcher in the first version missed notebooks, and that no edit-tool matcher sees files changed through the shell. Both are covered below.*

## How does Claude Code run a check after each edit?

A `PostToolUse` entry with the matcher `"Edit|Write|NotebookEdit"` in `.claude/settings.json` runs a shell command after every edit made with those three tools. Leave out `NotebookEdit` and notebook edits go unchecked.

The hook reads JSON from stdin. `Edit` and `Write` put the path in `tool_input.file_path`, `NotebookEdit` in `tool_input.notebook_path`, so this reads either and the hook checks only the file that changed:

```bash
jq -r '.tool_input.file_path // .tool_input.notebook_path // empty'
```

If the check fails, print the findings to stderr and exit with code 2: Claude Code shows them to Claude, which can fix the file in the same turn. `/hooks` shows which hooks are active ([hooks guide](https://code.claude.com/docs/en/hooks-guide); [hooks reference](https://code.claude.com/docs/en/hooks)).

## What does a post-edit hook miss?

It misses files changed through the shell. When Claude runs `sed -i`, `cat > file` or a one-off Python script, no edit tool is called, so the hook above never fires.

Claude Code's guide suggests a `Stop` hook that scans the working tree once per turn ([hooks guide](https://code.claude.com/docs/en/hooks-guide)). This one runs a check on every changed or untracked file, however it was written. Replace `./your-check` with a command that takes file paths and exits non-zero on findings:

```bash
#!/usr/bin/env bash
if [ "$(jq -r '.stop_hook_active')" = "true" ]; then
  exit 0
fi
cd "$CLAUDE_PROJECT_DIR" || exit 1
{
  git diff --name-only -z --relative --diff-filter=d HEAD
  git ls-files -z --others --exclude-standard
} | xargs -0 -r ./your-check >&2 || exit 2
```

- **`HEAD` matters:** plain `git diff --name-only` leaves out staged files.
- **`stop_hook_active` prevents a loop:** exit code 2 from a `Stop` hook sends Claude back to work. This field is `true` when Claude is already continuing because of a `Stop` hook, so the script asks for one round of fixes and then lets the turn end.
- **It still has gaps:** files committed during the turn no longer differ from `HEAD`, and files Git ignores aren't listed. CI catches what was committed.

Keep both hooks: the post-edit hook reports sooner, and the `Stop` hook covers more.

## How does Cursor feed check results back to the agent?

A `stop` hook runs verification after each turn and returns a `followup_message` with the captured output on failure, or `{}` when clean, so the agent can correct itself without a human pasting errors back ([lirantal.com](https://lirantal.com/blog/cursor-stop-hook-lint-build-verification)).

- **`PATH` mismatches:** a bundled tool binary can differ from your shell `PATH`.
- **Retry loops:** returning a `followup_message` when checks pass starts another turn, and the hook fires again. Return `{}` when clean, and keep `loop_limit` as a safety valve.
- **`sessionEnd` instead of `stop`:** a `sessionEnd` hook can't feed errors back into the turn.

## Which checks belong on every edit?

Fast local static checks belong on every edit; heavy integration tests belong at turn end or in CI. A check that runs after every edit must finish quickly, or it stalls the agent loop or hits a timeout ([CircleCI, 2026-03-18](https://circleci.com/blog/test-hooks-ai-development/); [Kovallent agent hooks docs](https://github.com/kovallent/kovallent/blob/main/docs/agent-hooks.md)). A check has to be fast enough to leave on.

## Where does Kovallent fit?

[Kovallent](https://github.com/kovallent/kovallent), a tool I've been building (open source, MIT; package `kovallent`, CLI `kov`), fits this loop for pipeline repos. `kov mcp` gives a coding agent seven local stdio tools (`audit`, `explain`, `contract_show`, `contract_check`, `frameworks`, `fix_preview`, `fix_apply`), with no socket, no network call and no telemetry. For Claude Code, it ships a checked `PostToolUse` hook example, `examples/agent-hooks/claude-code/kov-audit.sh` with a matching `settings.json`, which needs bash, `jq` and `kov` on `PATH`. The example already matches `Edit|Write|NotebookEdit`; like any edit-tool hook, it doesn't see shell writes ([docs/mcp.md](https://github.com/kovallent/kovallent/blob/main/docs/mcp.md); [docs/agent-hooks.md](https://github.com/kovallent/kovallent/blob/main/docs/agent-hooks.md)).

Kovallent ships no Cursor hook configuration; for Cursor, its docs pair `kov mcp` (`.cursor/mcp.json`) with the Open VSX extension (`kovallent.kv-cli-vscode`) ([docs/agent-hooks.md](https://github.com/kovallent/kovallent/blob/main/docs/agent-hooks.md); [docs/mcp.md](https://github.com/kovallent/kovallent/blob/main/docs/mcp.md)).

Its rules `KV001` to `KV004` run against the repo's contract file, `.kovallent.yaml`: a governed function missing a required parameter such as `target_environment`, a hardcoded credential in code, notebooks or config files, infrastructure pinned to one environment, and function names that break the contract's naming rules. It audits a 500-file repository in about 0.3s on 8 cores ([README.md](https://github.com/kovallent/kovallent/blob/main/README.md)).

```bash
pip install kovallent
kov audit
```

The MCP server doesn't control the agent's own shell and file tools, and anyone who controls the agent's settings can remove a hook or set `disableAllHooks`. A hook reports early, but the CI run on the pull request has the final say on what merges, with the same `kov` binary at the same version and a pinned contract as a required check ([docs/agent-hooks.md](https://github.com/kovallent/kovallent/blob/main/docs/agent-hooks.md); [docs/mcp.md](https://github.com/kovallent/kovallent/blob/main/docs/mcp.md)).

## What would I wire up first?

I'd hook a fast static check to the file that just changed, notebooks included. Then I'd add a `Stop` hook for whatever came in through the shell, and run that same check in CI on every pull request.

## Sources

- [What are test hooks in AI-native development? — CircleCI](https://circleci.com/blog/test-hooks-ai-development/) (2026-03-18)
- [Automate actions with hooks — Claude Code Docs](https://code.claude.com/docs/en/hooks-guide)
- [Hooks reference — Claude Code Docs](https://code.claude.com/docs/en/hooks)
- [Cursor Agent Hooks: Lint and Build Checks After Each Turn — lirantal.com](https://lirantal.com/blog/cursor-stop-hook-lint-build-verification)
- [kovallent/kovallent docs/agent-hooks.md](https://github.com/kovallent/kovallent/blob/main/docs/agent-hooks.md)
- [kovallent/kovallent docs/mcp.md](https://github.com/kovallent/kovallent/blob/main/docs/mcp.md)
- [kovallent/kovallent README.md](https://github.com/kovallent/kovallent/blob/main/README.md)

*Originally published at [kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines](https://www.kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines.html).*
