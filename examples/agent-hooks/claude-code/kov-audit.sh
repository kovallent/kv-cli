#!/usr/bin/env bash
# kov PostToolUse hook for Claude Code: audit the file the agent just
# edited and hand the findings back to the agent.
#
# It reports; the agent decides; CI gates. The only command it runs is
# `kov audit --format json -- <file>`: never `kov fix`, and never
# --baseline, --changed-since, --config or an expected fingerprint.
#
# Claude Code passes the tool call as JSON on stdin. Exit 0 tells Claude
# nothing. Exit 2 shows stderr to Claude after the edit, which has already
# happened. A missing jq or kov exits 2 as well, so that Claude doesn't take
# silence for a clean audit. Any other exit code is a non-blocking error, which
# Claude isn't shown. See docs/agent-hooks.md.
#
# Needs bash, jq and kov on PATH.
set -uo pipefail

missing=""
for tool in jq kov; do
  command -v "$tool" > /dev/null 2>&1 || missing="${missing:+$missing, }$tool"
done
if [ -n "$missing" ]; then
  echo "kov hook: the edited file was NOT audited, because these tools are not on PATH: $missing. Tell the user, who has to install them. Do not report the edit as checked." >&2
  exit 2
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
report="$(kov audit --format json -- "$file" 2> "$err")"
code=$?

# 0 is nothing gating and 1 is findings; anything else means kov couldn't
# check the file, for example because the contract is invalid.
if [ "$code" -ne 0 ] && [ "$code" -ne 1 ]; then
  {
    echo "kov could not audit $shown (exit $code):"
    cat "$err"
  } >&2
  exit 2
fi

# Every finding, warnings included, since CI usually runs --strict. Then any
# part of the file kov couldn't read; a file it has no reader for
# (`not_analysed`) has nothing to act on and is left out. kov was given
# one file, so every line is about it: it is named by the path Claude used,
# not kov's path relative to the contract.
lines="$(printf '%s' "$report" | jq -r --arg f "$shown" '
  def at: $f + (if (.line // 0) > 0 then ":\(.line)" else "" end);
  def detail: if .detail then "\n" + (.detail | split("\n") | map("      " + .) | join("\n")) else "" end;
  (.findings[] | "  \(at)  \(.severity)  \(.code)  \(.message)\(detail)"),
  (.run.skipped[]? | select(.reason != "not_analysed")
    | "  \($f)  not fully checked (\(.reason))\(detail)")
')" || {
  echo "kov hook: could not read kov's JSON report for $shown." >&2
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
    echo "kov audit found $counts in $shown:"
  else
    echo "kov audit could not fully check $shown:"
  fi
  echo "$lines"
  if [ -n "$codes" ]; then
    echo "What each rule checks and how to fix it: kov explain <code> ($codes)."
  fi
  case "$codes" in
    *KV002* | *KV003*)
      echo "Fix the code rather than adding a kovallent:allow-* marker: every marker is reported, and CI can fail on new ones."
      ;;
  esac
  echo "This hook only reports and changed nothing. CI runs the gate."
} >&2
exit 2
