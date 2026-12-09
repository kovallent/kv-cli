# Agent hooks

Client-hook configurations that run `kv-cli audit` on every file an AI coding agent edits and hand the findings back to the agent. They only report: they never run `kv-cli fix`, and CI stays the gate.

- [`claude-code/`](claude-code/): a Claude Code `PostToolUse` hook for the `Edit`, `Write` and `NotebookEdit` tools.

Setup, how each part works, and what each layer (hook, `kv-cli mcp`, pre-commit, CI) guarantees: [docs/agent-hooks.md](../../docs/agent-hooks.md). There is no Cursor configuration; that page says why and what to use instead.
