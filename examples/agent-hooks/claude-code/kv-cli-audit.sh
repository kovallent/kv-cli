#!/usr/bin/env bash
# kv-cli PostToolUse hook for Claude Code: audit the file the agent just
# edited and hand the findings back to the agent.
#
# It reports; the agent decides; CI gates. The only command it runs is
# `kv-cli audit --format json -- <file>`: never `kv-cli fix`, and never
# --baseline, --changed-since, --config or an expected fingerprint.
#
# Claude Code passes the tool call as JSON on stdin. Exit 0 tells Claude
# nothing. Exit 2 shows stderr to Claude after the edit, which has already
# happened. Any other exit code is a non-blocking error, used here only for a
# missing jq or kv-cli, which is for a person to fix. See docs/agent-hooks.md.
#
# Needs bash, jq and kv-cli on PATH.
set -uo pipefail

if ! command -v jq > /dev/null 2>&1; then
  echo "kv-cli hook: jq is not installed, so the edited file was not audited." >&2
  exit 1
fi
if ! command -v kv-cli > /dev/null 2>&1; then
  echo "kv-cli hook: kv-cli is not on PATH, so the edited file was not audited." >&2
  exit 1
fi

# Edit and Write name the file in tool_input.file_path, and NotebookEdit in
# tool_input.notebook_path. Both are absolute.
file="$(jq -r '.tool_input.file_path // .tool_input.notebook_path // empty')"
if [ -z "$file" ] || [ ! -f "$file" ]; then
  exit 0
fi
shown="${file#"${CLAUDE_PROJECT_DIR:-}"/}"

err="$(mktemp)"
trap 'rm -f "$err"' EXIT
report="$(kv-cli audit --format json -- "$file" 2> "$err")"
code=$?

# 0 is nothing gating and 1 is findings; anything else means kv-cli couldn't
# check the file, for example because the contract is invalid.
if [ "$code" -ne 0 ] && [ "$code" -ne 1 ]; then
  {
    echo "kv-cli could not audit $shown (exit $code):"
    cat "$err"
  } >&2
  exit 2
fi

# Every finding, warnings included, since CI usually runs --strict. Then any
# part of the file kv-cli couldn't read; a file it has no reader for
# (`not_analysed`) has nothing to act on and is left out. kv-cli was given
# one file, so every line is about it: it is named by the path Claude used,
# not kv-cli's path relative to the contract.
lines="$(printf '%s' "$report" | jq -r --arg f "$shown" '
  def at: $f + (if (.line // 0) > 0 then ":\(.line)" else "" end);
  def detail: if .detail then "\n" + (.detail | split("\n") | map("      " + .) | join("\n")) else "" end;
  (.findings[] | "  \(at)  \(.severity)  \(.code)  \(.message)\(detail)"),
  (.run.skipped[]? | select(.reason != "not_analysed")
    | "  \($f)  not fully checked (\(.reason))\(detail)")
')" || {
  echo "kv-cli hook: could not read kv-cli's JSON report for $shown." >&2
  exit 1
}
if [ -z "$lines" ]; then
  exit 0
fi

counts="$(printf '%s' "$report" | jq -r '
  def n($word): "\(length) \($word)" + (if length == 1 then "" else "s" end);
  [.findings[] | .severity] as $s
  | if ($s | length) == 0 then ""
    else "\($s | map(select(. == "error")) | n("error")), \($s | map(select(. == "warning")) | n("warning"))"
    end')"
codes="$(printf '%s' "$report" | jq -r '[.findings[].code] | unique | join(", ")')"

{
  if [ -n "$counts" ]; then
    echo "kv-cli audit found $counts in $shown:"
  else
    echo "kv-cli audit could not fully check $shown:"
  fi
  echo "$lines"
  if [ -n "$codes" ]; then
    echo "What each rule checks and how to fix it: kv-cli explain <code> ($codes)."
  fi
  case "$codes" in
    *KV002* | *KV003*)
      echo "Fix the code rather than adding a kovallent:allow-* marker: every marker is reported, and CI can fail on new ones."
      ;;
  esac
  echo "This hook only reports and changed nothing. CI runs the gate."
} >&2
exit 2
