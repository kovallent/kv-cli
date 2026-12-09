# Agent hooks

Client-hook configurations that run `kv-cli audit` on every file an AI coding agent edits and hand the findings back to the agent. They only report: they never run `kv-cli fix`, and CI stays the gate.

- [`claude-code/`](claude-code/): a Claude Code `PostToolUse` hook for the `Edit`, `Write` and `NotebookEdit` tools.

Setup, how each part works, and what each layer (hook, `kv-cli mcp`, pre-commit, CI) guarantees: [docs/agent-hooks.md](../../docs/agent-hooks.md). There is no Cursor configuration; that page says why and what to use instead.

kv-cli's CI runs ShellCheck on every script here, and [`tests/agent_hooks.rs`](../../tests/agent_hooks.rs) runs the Claude Code hook with Claude Code's documented `PostToolUse` input on a clean file, `samples/deploy.py` and a file kv-cli doesn't read, checking the exit code, what reaches the agent and that no file changes.
