#!/usr/bin/env bash
# kov CI wrapper. The GitLab component (templates/kovallent.yml) and the
# CircleCI orb (orb/) both run exactly this script; tests/cli.rs checks that
# the copy in templates/kovallent.yml stays byte-identical.
#
# It does what action.yml does, minus the GitHub-only steps: install a
# released kov binary, verified against the release's SHA256SUMS before it
# is extracted, run `kov audit`, and exit with kov's exit code, which is
# the gate. The report is a SARIF log, kept by the CI as an artifact.
#
# In: KV_VERSION, KV_PATHS, KV_STRICT, KV_SARIF, and either
#     KV_EXPECT_CONTRACT (the fingerprint) or KV_EXPECT_CONTRACT_VAR (the name
#     of the environment variable holding it, for CircleCI). Optionally
#     KV_BASELINE (the baseline file) with, in the same two forms,
#     KV_EXPECT_BASELINE or KV_EXPECT_BASELINE_VAR.
set -euo pipefail

repo="kovallent/kovallent"

# Anything that fails before kov runs is a tool error: exit 2, never 1,
# which would read as findings.
fail() {
  echo "kov: error: $1" >&2
  exit 2
}

# --- Inputs -----------------------------------------------------------------
version="$(printf '%s' "${KV_VERSION:-}" | tr -d '[:space:]')"
case "$version" in
  [0-9]*) version="v$version" ;;
esac
if [ -z "$version" ]; then
  fail "no kov version: set the 'version' input, for example v0.11.0."
fi
if ! [[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]]; then
  fail "'$version' is not a kov release tag; expected something like v0.11.0."
fi

case "${KV_STRICT:-}" in
  true) strict=(--strict) ;;
  false) strict=() ;;
  # A typo must not quietly weaken the gate.
  *) fail "the 'strict' input must be true or false, got '${KV_STRICT:-}'." ;;
esac

# CircleCI parameters cannot read an environment variable, so the orb passes
# the variable's name instead of its value. Either way an unset or empty value
# is passed through: kov exits 2, so a gate whose variable was never set
# fails instead of passing.
if [ -n "${KV_EXPECT_CONTRACT_VAR:-}" ]; then
  if ! [[ "$KV_EXPECT_CONTRACT_VAR" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
    fail "'$KV_EXPECT_CONTRACT_VAR' is not an environment variable name."
  fi
  expect="${!KV_EXPECT_CONTRACT_VAR-}"
else
  expect="${KV_EXPECT_CONTRACT-}"
fi

# The baseline is optional. When it is set, its fingerprint is passed through
# even when unset or empty, so kov exits 2 as it does for the contract, and
# new suppressions always gate: a baselined gate has no way to turn that off
# (ADR 0007). An expected fingerprint without a baseline is passed through
# too, and kov refuses it.
baseline="${KV_BASELINE:-}"
if [ -n "${KV_EXPECT_BASELINE_VAR:-}" ]; then
  if ! [[ "$KV_EXPECT_BASELINE_VAR" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
    fail "'$KV_EXPECT_BASELINE_VAR' is not an environment variable name."
  fi
  expect_baseline="${!KV_EXPECT_BASELINE_VAR-}"
else
  expect_baseline="${KV_EXPECT_BASELINE-}"
fi
pin=()
if [ -n "$baseline" ]; then
  pin=(--baseline "$baseline" --expect-baseline "$expect_baseline" --fail-on-new-suppressions)
elif [ -n "$expect_baseline" ]; then
  pin=(--expect-baseline "$expect_baseline")
fi

# Paths are separated by whitespace (spaces or newlines), with globbing off.
set -f
# shellcheck disable=SC2206
paths=(${KV_PATHS:-})
set +f
if [ "${#paths[@]}" -eq 0 ]; then
  paths=(.)
fi

sarif="${KV_SARIF:-kov.sarif}"

# --- Which asset ------------------------------------------------------------
case "$(uname -s)/$(uname -m)" in
  Linux/x86_64 | Linux/amd64) target="x86_64-unknown-linux-gnu" ;;
  Linux/aarch64 | Linux/arm64) target="aarch64-unknown-linux-gnu" ;;
  Darwin/x86_64) target="x86_64-apple-darwin" ;;
  Darwin/arm64) target="aarch64-apple-darwin" ;;
  *) fail "kov publishes no release asset for $(uname -s) on $(uname -m)." ;;
esac
asset="kovallent-$target.tar.gz"
base="https://github.com/$repo/releases/download/$version"

dir="$(mktemp -d "${TMPDIR:-/tmp}/kov-install.XXXXXX")"
fetch() {
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --retry-delay 2 -o "$dir/$1" "$base/$1"
}
fetch SHA256SUMS || fail "could not download SHA256SUMS from release $version of $repo. Does that release exist?"
# Releases before v0.18.0 were named kv-cli: kv-cli-<target>.tar.gz holding
# a kv-cli binary. The release's own SHA256SUMS says which naming it uses.
exe="kov"
if ! tr -d '\r' < "$dir/SHA256SUMS" | awk -v f="$asset" '$2 == f || $2 == "*" f { found = 1 } END { exit !found }'; then
  legacy="kv-cli-$target.tar.gz"
  if tr -d '\r' < "$dir/SHA256SUMS" | awk -v f="$legacy" '$2 == f || $2 == "*" f { found = 1 } END { exit !found }'; then
    asset="$legacy"
    exe="kv-cli"
  fi
fi
fetch "$asset" || fail "could not download $asset from release $version of $repo."

# --- Verify before extracting -----------------------------------------------
expected="$(tr -d '\r' < "$dir/SHA256SUMS" | awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }')"
matches="$(printf '%s' "$expected" | grep -c . || true)"
if [ "$matches" -ne 1 ]; then
  fail "SHA256SUMS in release $version has $matches entries for $asset; expected exactly one. Not extracting."
fi
expected="$(printf '%s' "$expected" | tr 'A-F' 'a-f')"
if ! [[ "$expected" =~ ^[0-9a-f]{64}$ ]]; then
  fail "SHA256SUMS in release $version has a malformed entry for $asset. Not extracting."
fi
if command -v sha256sum > /dev/null 2>&1; then
  actual="$(sha256sum "$dir/$asset" | awk '{ print $1 }')"
elif command -v shasum > /dev/null 2>&1; then
  actual="$(shasum -a 256 "$dir/$asset" | awk '{ print $1 }')"
else
  fail "neither sha256sum nor shasum is available, so $asset cannot be verified. Not extracting."
fi
actual="$(printf '%s' "$actual" | tr 'A-F' 'a-f')"
if [ "$actual" != "$expected" ]; then
  fail "checksum mismatch for $asset in release $version: SHA256SUMS says $expected, the download is $actual. Not extracting."
fi
echo "Verified $asset against SHA256SUMS ($actual)."

tar -xzf "$dir/$asset" -C "$dir"
bin="$dir/$exe"
[ -f "$bin" ] || fail "$asset does not contain $exe."
chmod +x "$bin"
installed="$("$bin" --version)" || fail "could not run kov from $asset. The Linux release binaries are built against glibc, so an Alpine (musl) image cannot run them."
echo "Installed $installed from release $version."

# --- Audit ------------------------------------------------------------------
# ${strict[@]+...} keeps an empty array safe under `set -u` in bash 3.2 (macOS).
args=(audit --format sarif --expect-contract "$expect" ${strict[@]+"${strict[@]}"} ${pin[@]+"${pin[@]}"} -- "${paths[@]}")
echo "kov ${args[*]}"

# Not piped: a pipe would report the exit code of its last command, not
# kov's. stdout is the SARIF log; stderr stays in the job log.
set +e
NO_COLOR=1 "$bin" "${args[@]}" > "$sarif"
code=$?
set -e

case "$code" in
  0) verdict=compliant ;;
  1) verdict=findings ;;
  3)
    # Exit 3 is drift of either pin. The SARIF log's drift notification says
    # which: kov pretty-prints it one property per line, and these images
    # have no JSON parser, so the line is matched as text.
    if grep -q '"drift_kind": "baseline"' "$sarif"; then
      verdict=baseline-drift
      echo "Baseline drift: ${baseline:-.kovallent-baseline.json} no longer matches the pinned fingerprint. This is not a code failure: it escalates to whoever owns the pins."
    else
      verdict=contract-drift
      echo "Contract drift: .kovallent.yaml no longer matches the pinned fingerprint. This is not a code failure: it escalates to whoever owns the pins."
    fi
    ;;
  *) verdict=tool-error ;;
esac
echo "kov exited $code ($verdict). SARIF log: $sarif"
exit "$code"
