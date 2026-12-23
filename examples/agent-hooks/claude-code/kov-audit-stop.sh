#!/usr/bin/env bash
# kov Stop hook for Claude Code: when the agent finishes responding, audit
# every file that differs from the last commit, whatever wrote it, and hand
# the findings back to the agent. It catches what kov-audit.sh can't see: a
# file rewritten by a shell command rather than by an edit tool.
#
# It reports; the agent decides; CI gates. The only command it runs is
# `kov audit --format json --changed-since HEAD`, or without --changed-since
# in a repository that has no commit yet: never `kov fix`, and never
# --baseline, --config or an expected fingerprint.
#
# Findings go to Claude as {"decision": "block", "reason": ...} on stdout with
# exit 0, which keeps the turn going. Exit 2 with stderr would do the same,
# except that Claude Code takes a Stop hook's stderr containing "No such file"
# for a missing script and drops it. A missing tool is reported the same way,
# so that Claude doesn't take silence for a clean audit. Exit 1 is a
# non-blocking error, which Claude isn't shown. See docs/agent-hooks.md.
#
# Needs bash, git, jq and kov on PATH.
set -uo pipefail

# True when Claude is already continuing because of a Stop hook. Reporting
# again could hold the turn open over something the agent can't resolve. Read
# without jq, so that it also guards the missing-tool report below. A quote
# inside a JSON string is escaped, so text that mentions the field can't match.
input="$(cat)"
active='"stop_hook_active"[[:space:]]*:[[:space:]]*true'
if [[ $input =~ $active ]]; then
  exit 0
fi

missing=""
for tool in jq git kov; do
  command -v "$tool" > /dev/null 2>&1 || missing="${missing:+$missing, }$tool"
done
if [ -n "$missing" ]; then
  # Written by hand because jq may be what is missing. Nothing in it needs
  # escaping: $missing holds only names from the list above.
  printf '{"decision": "block", "reason": "%s"}\n' \
    "kov hook: the changed files were NOT audited, because these tools are not on PATH: $missing. Tell the user, who has to install them. Do not report the changes as checked."
  exit 0
fi

# `cwd` is where Claude is working: a subdirectory after a `cd`, or another
# worktree than the one the session started in. Audit from that repository's
# root, as CI does, so the same contract applies.
cwd="$(printf '%s' "$input" | jq -r '.cwd // empty')"
root="$(git -C "${cwd:-.}" rev-parse --show-toplevel 2> /dev/null)" \
  || root="$(git -C "${CLAUDE_PROJECT_DIR:-.}" rev-parse --show-toplevel 2> /dev/null)" \
  || {
    echo "kov hook: not in a git repository, so the changed files were not audited." >&2
    exit 1
  }
cd "$root" || exit 1

tmp="$(mktemp -d)" || exit 1
trap 'rm -rf "$tmp"' EXIT

# --changed-since HEAD covers staged, unstaged and untracked files, and leaves
# out deleted and gitignored ones. With no commit there is no HEAD to compare
# with and every file is new, so audit them all, then drop the ignored ones.
: > "$tmp/ignored"
if git rev-parse --verify --quiet HEAD > /dev/null; then
  what="files changed since the last commit"
  rerun="kov audit --changed-since HEAD"
  report="$(kov audit --format json --changed-since HEAD 2> "$tmp/err")"
  code=$?
else
  what="this repository, which has no commit yet"
  rerun="kov audit"
  git ls-files -z --others --ignored --exclude-standard --directory > "$tmp/ignored"
  report="$(kov audit --format json 2> "$tmp/err")"
  code=$?
fi

block() {
  jq -n --arg reason "$1" '{decision: "block", reason: $reason}'
  exit 0
}

# 0 is nothing gating and 1 is findings; anything else means kov couldn't
# run the audit, for example because the contract is invalid. kov also
# refuses a run with no file to check, which here only means that nothing it
# reads has changed.
if [ "$code" -ne 0 ] && [ "$code" -ne 1 ]; then
  if grep -q '^error: no files to audit' "$tmp/err"; then
    exit 0
  fi
  block "kov could not audit $what (exit $code):
$(cat "$tmp/err")"
fi

# Every finding, warnings included, since CI usually runs --strict, then any
# file kov couldn't fully read. The list is cut at 50 so that a large one
# stays readable; the counts are of all of them.
reason="$(printf '%s' "$report" | jq -r \
  --rawfile ignored "$tmp/ignored" --arg what "$what" --arg rerun "$rerun" '
  ($ignored | split("\u0000") | map(select(. != ""))) as $ignored
  | def kept: .path as $p
      | any($ignored[]; . as $i | $p == $i or (($i | endswith("/")) and ($p | startswith($i)))) | not;
  def n($word): "\(length) \($word)" + (if length == 1 then "" else "s" end);
  def detail: if .detail then "\n" + (.detail | split("\n") | map("      " + .) | join("\n")) else "" end;
  [.findings[] | select(kept)] as $findings
  | [.run.skipped[]? | select(.reason != "not_analysed") | select(kept)] as $skipped
  | ([$findings[] | "  \(.path)" + (if (.line // 0) > 0 then ":\(.line)" else "" end)
        + "  \(.severity)  \(.code)  \(.message)\(detail)"]
      + [$skipped[] | "  \(.path)  not fully checked (\(.reason))\(detail)"]) as $lines
  | ($findings | map(.code) | unique | join(", ")) as $codes
  # A changed contract or project file widens the run to every file.
  | (if .run.scoped_to == null and ($rerun | test("--changed-since")) then
      "the whole tree (a file that decides how others are judged has changed)"
     else $what end) as $what
  | if ($lines | length) == 0 then empty else
      (if ($findings | length) == 0 then "kov audit could not fully check \($what):"
       else "kov audit found \($findings | map(select(.severity == "error")) | n("error")), "
         + "\($findings | map(select(.severity == "warning")) | n("warning")) in \($what):" end),
      $lines[:50][],
      (if ($lines | length) > 50 then "  ... and \(($lines | length) - 50) more: run `\($rerun)`." else empty end),
      (if $codes != "" then "What each rule checks and how to fix it: kov explain <code> (\($codes))." else empty end),
      (if ($codes | test("KV002|KV003")) then
        "Fix the code rather than adding a kovallent:allow-* marker: every marker is reported, and CI can fail on new ones."
       else empty end),
      "Some of these may not be yours: the audit covers every uncommitted change. Fix what you wrote and tell the user about the rest.",
      "This hook only reports and changed nothing. CI runs the gate."
    end
')" || {
  echo "kov hook: could not read kov's JSON report." >&2
  exit 1
}
if [ -n "$reason" ]; then
  block "$reason"
fi
