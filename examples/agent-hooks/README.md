# Agent hooks

Client-hook configurations that run `kov audit` on the files an AI coding agent changes and hand the findings back to the agent. They only report: they never run `kov fix`, and CI stays the gate.

- [`claude-code/`](claude-code/): a Claude Code `PostToolUse` hook for the `Edit`, `Write` and `NotebookEdit` tools, and a `Stop` hook that audits every uncommitted change at the end of a turn, including files a shell command rewrote.

Setup, how each part works, and what each layer (hook, `kov mcp`, pre-commit, CI) guarantees: [docs/agent-hooks.md](../../docs/agent-hooks.md). There is no Cursor configuration; that page says why and what to use instead.

Kovallent's CI runs ShellCheck on every script here, and [`tests/agent_hooks.rs`](../../tests/agent_hooks.rs) runs the Claude Code hook with Claude Code's documented `PostToolUse` input on a clean file, `samples/deploy.py` and a file Kovallent doesn't read, checking the exit code, what reaches the agent and that no file changes. It runs the `Stop` hook with the documented `Stop` input in scratch git repositories.
