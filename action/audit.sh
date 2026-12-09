#!/usr/bin/env bash
# Run `kv-cli audit --format json` and record its exit code. This step itself
# always succeeds so the annotation, summary and upload steps run; the final
# step of the Action exits with the recorded code, unchanged.
#
# In:  KV_BIN, INPUT_EXPECT_CONTRACT, INPUT_STRICT, INPUT_PATHS, INPUT_BASELINE,
#      INPUT_EXPECT_BASELINE, RUNNER_TEMP, GITHUB_OUTPUT
# Out: exit-code, verdict, report, workdir, first-path in GITHUB_OUTPUT
set -euo pipefail

out="$(mktemp -d "${RUNNER_TEMP:-/tmp}/kv-cli-report.XXXXXX")"
out="$(cd "$out" && pwd -P)" # Git Bash on Windows: /d/a/_temp/... rather than D:\a\_temp\...
report="$out/report.json"
: > "$report"

# Paths are separated by whitespace (spaces or newlines). `read` neither globs
# nor expands anything.
paths=()
read -r -d '' -a paths <<< "${INPUT_PATHS:-}" || true
if [ "${#paths[@]}" -eq 0 ]; then
  paths=(.)
fi

record() {
  {
    echo "exit-code=$1"
    echo "verdict=$2"
    echo "report=$report"
    echo "workdir=$(pwd -P)"
    echo "first-path=${paths[0]}"
  } >> "$GITHUB_OUTPUT"
}

case "${INPUT_STRICT:-}" in
  true) strict=(--strict) ;;
  false) strict=() ;;
  *)
    # A typo must not quietly weaken the gate: treat it as a tool error.
    echo "::error title=kv-cli::the 'strict' input must be true or false, got '${INPUT_STRICT:-}'"
    record 2 tool-error
    exit 0
    ;;
esac

# The baseline is optional. When it is set, expect-baseline is passed through
# even when empty, so kv-cli exits 2 as it does for expect-contract, and new
# suppressions always gate: a baselined gate has no way to turn that off
# (ADR 0007). An expect-baseline without a baseline is passed through too, and
# kv-cli refuses it.
pin=()
if [ -n "${INPUT_BASELINE:-}" ]; then
  pin=(--baseline "$INPUT_BASELINE" --expect-baseline "${INPUT_EXPECT_BASELINE-}" --fail-on-new-suppressions)
elif [ -n "${INPUT_EXPECT_BASELINE:-}" ]; then
  pin=(--expect-baseline "$INPUT_EXPECT_BASELINE")
fi

# expect-contract is passed through even when empty: kv-cli exits 2 on an
# empty value, which is what a gate whose organization variable was never set
# should do.
# ${strict[@]+...} keeps an empty array safe under `set -u` in bash 3.2 (macOS).
args=(audit --format json --expect-contract "${INPUT_EXPECT_CONTRACT-}" ${strict[@]+"${strict[@]}"} ${pin[@]+"${pin[@]}"} -- "${paths[@]}")
echo "kv-cli ${args[*]}"

# Not piped: a pipe would report the exit code of its last command, not
# kv-cli's. stdout is the JSON report; stderr stays in the log.
set +e
NO_COLOR=1 "$KV_BIN" "${args[@]}" > "$report"
code=$?
set -e

# Exit 3 is drift of either pin; the report's run.drift_kind says which.
drift_kind() {
  if command -v jq > /dev/null 2>&1; then
    jq -r '.run.drift_kind // empty' "$report" 2> /dev/null
  elif grep -q '"drift_kind": *"baseline"' "$report"; then
    echo baseline
  else
    echo contract
  fi
}

case "$code" in
  0) verdict=compliant ;;
  1) verdict=findings ;;
  3)
    if [ "$(drift_kind)" = baseline ]; then
      verdict=baseline-drift
      echo "::error title=kv-cli baseline drift::Baseline drift: ${INPUT_BASELINE:-.kovallent-baseline.json} no longer matches the pinned fingerprint. This is not a code failure: it escalates to whoever owns the pins."
    else
      verdict=contract-drift
      echo "::error title=kv-cli contract drift::Contract drift: .kovallent.yaml no longer matches the pinned fingerprint. This is not a code failure: it escalates to whoever owns the pins."
    fi
    ;;
  *) verdict=tool-error ;;
esac
echo "kv-cli exited $code ($verdict)."
record "$code" "$verdict"
