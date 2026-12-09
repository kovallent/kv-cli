//! The machine-readable payload: `kv-cli audit --format json`.
//!
//! These types are the wire contract. `schema/findings.v1.json` is generated
//! from them, so the document cannot drift from the code.

use crate::audit::{ser_severity, Finding, Scope};
use crate::config::Severity;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Why a file contributed nothing to `findings`.
///
/// Different concerns, kept distinct rather than folded into one
/// human-readable string: a syntax error is a claim about the *code* - the
/// file exists and was read, but only a partial parse was possible, which may
/// itself hide findings. An unreadable file is a claim about the *tool run* -
/// kv-cli could not open it at all, which is not a matter of degree. A file
/// not analysed is a claim about *coverage* - kv-cli was given a file it has
/// no reader for, so nothing in it was checked, and nothing is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    SyntaxError,
    /// A dbt SQL model that no dialect parses, or whose Jinja can't be
    /// neutralised. Read through its tokens instead; handled like
    /// `syntax_error`. Usually kv-cli's limit, not the author's syntax.
    SqlNotParsed,
    Unreadable,
    /// A file kv-cli was given but has no reader for, named on the command
    /// line or matched by a custom `scan.include`: a `.sql` file that is not
    /// a dbt model, or a file type kv-cli does not read. Nothing in it was
    /// checked, and `detail` says why. A warning that never gates, even
    /// under `--strict`: the file is not broken, it is outside what kv-cli
    /// covers.
    NotAnalysed,
}

/// A file that was resolved for scanning but produced no findings because it
/// was not fully analysed. Every resolved file appears either represented in
/// `findings` (implicitly, via `files_scanned`) or explicitly here - a file
/// can never simply vanish from the payload.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SkipReason,
    /// Whether this counts toward the gate, on the same terms as a finding:
    /// intrinsic, not altered by `--strict`. A syntax error is a warning by
    /// default - it does not fail CI on day one, matching how KV003 was
    /// introduced - and is promoted to gating under `--strict`. An unreadable
    /// file is always an error: there is no lenient reading of "the tool
    /// could not check this file". `not_analysed` is the one exception to
    /// `--strict`: a warning that never gates, because the file is not
    /// broken, just not one kv-cli reads.
    #[serde(serialize_with = "ser_severity")]
    #[schemars(with = "String")]
    pub severity: Severity,
    /// Human-readable elaboration - not to be parsed. `reason` is what a
    /// server should key on.
    pub detail: Option<String>,
}

impl SkippedFile {
    pub fn syntax_error(path: String) -> Self {
        Self {
            path,
            reason: SkipReason::SyntaxError,
            severity: Severity::Warning,
            detail: Some("audited on a partial parse; some findings may be hidden".into()),
        }
    }

    /// A dbt SQL model that couldn't be parsed. Like a syntax error, a
    /// warning that gates under `--strict`. `cause` says why and what was
    /// checked instead.
    pub fn sql_not_parsed(path: String, cause: String) -> Self {
        Self {
            path,
            reason: SkipReason::SqlNotParsed,
            severity: Severity::Warning,
            detail: Some(cause),
        }
    }

    pub fn unreadable(path: String, detail: String) -> Self {
        Self {
            path,
            reason: SkipReason::Unreadable,
            severity: Severity::Error,
            detail: Some(detail),
        }
    }

    /// A named file kv-cli has no reader for. `why` names what it is, such
    /// as "not under a dbt project's model or snapshot paths".
    pub fn not_analysed(path: String, why: String) -> Self {
        Self {
            path,
            reason: SkipReason::NotAnalysed,
            severity: Severity::Warning,
            detail: Some(why),
        }
    }

    /// Whether this file counts toward the exit code. An error always does
    /// and a warning does under `--strict`, except `not_analysed`, which
    /// never does.
    pub fn gates(&self, strict: bool) -> bool {
        match self.reason {
            SkipReason::NotAnalysed => false,
            _ => strict || self.severity.is_error(),
        }
    }
}

/// What a run concluded about one file. Intrinsic, like a finding's severity:
/// `--strict` never changes it, because applying strictness is the reader's
/// decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// At least one error-severity finding.
    Fail,
    /// Warning-severity findings only.
    Warn,
    /// No findings, and fully read. Not a compliance claim on its own: read it
    /// with `analysis` and `scope`, since a file can be clean because nothing
    /// in it was enforced.
    Clean,
    /// Listed in `skipped`, with no findings.
    Skipped,
}

/// How much of a file kv-cli could check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileAnalysis {
    /// Python: every rule applied.
    Full,
    /// YAML, `.env*`, TOML, INI/cfg, JSON and notebooks: scanned for
    /// credentials only, so the scope is always zero.
    CredentialsOnly,
    /// A Databricks asset bundle file: scanned for credentials and, outside
    /// `targets:` and `variables:`, pinned infrastructure (KV003). The scope
    /// is always zero.
    CredentialsAndInfrastructure,
    /// A dbt SQL model, parsed in full. The scope is always zero: SQL adds
    /// nothing to the function counts.
    Sql,
    /// A syntax error, or a SQL model no dialect parses: audited on a
    /// partial parse or its tokens. Also listed in `skipped`.
    Partial,
    /// Nothing in the file was checked: it could not be read
    /// (`unreadable`), or kv-cli has no reader for it (`not_analysed`). Also
    /// listed in `skipped`.
    #[serde(rename = "none")]
    NotRead,
}

/// One resolved file and what the run concluded about it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FileResult {
    /// Normalized and forward-slashed, as in `findings`.
    pub path: String,
    /// The worst of this file's findings; `skipped` or `clean` when it has none.
    pub status: FileStatus,
    /// This file's findings whose intrinsic severity is error.
    pub errors: usize,
    /// This file's findings whose intrinsic severity is warning.
    pub warnings: usize,
    pub analysis: FileAnalysis,
    /// The run's scope counts for this file alone. They sum to `run.scope`.
    pub scope: Scope,
}

impl FileResult {
    /// Status from this file's own findings and skip. A finding outranks a
    /// skip: a file audited on a partial parse that still produced an error is
    /// failing, and `analysis` says the parse was partial.
    pub fn new(
        path: String,
        findings: &[Finding],
        skipped: bool,
        analysis: FileAnalysis,
        scope: Scope,
    ) -> Self {
        let errors = findings.iter().filter(|f| f.severity.is_error()).count();
        let warnings = findings.len() - errors;
        let status = if errors > 0 {
            FileStatus::Fail
        } else if warnings > 0 {
            FileStatus::Warn
        } else if skipped {
            FileStatus::Skipped
        } else {
            FileStatus::Clean
        };
        Self {
            path,
            status,
            errors,
            warnings,
            analysis,
            scope,
        }
    }
}

/// A finding an in-code marker silenced (ADR 0007, decision 1): one that a
/// check would have reported, on a line carrying `secrets.ignore_marker`
/// (KV002) or `infrastructure.ignore_marker` (KV003) in a comment. Reported
/// on every run, apart from `findings`, so a consumer that counts `findings`
/// to recompute the gate gets the same answer as before.
///
/// It carries no message, no detail and no severity. A KV002 entry carries
/// no value in any form, not even the redacted prefix a finding's detail has.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Suppression {
    /// Normalized and forward-slashed, as in `findings`.
    pub path: String,
    pub line: usize,
    pub code: &'static str,
    pub symbol: String,
    pub subject: String,
    /// The marker text that matched, as the contract configures it.
    pub marker: String,
    /// The fingerprint the finding would have had, so a suppression is
    /// recognised across runs and matched against a baseline.
    pub fingerprint: String,
    /// Set only when a baseline was applied: `true` when the baseline records
    /// this suppression, `false` when it is new.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baselined: Option<bool>,
    /// The finding's message, for `--show-suppressed`. Never serialized.
    #[serde(skip)]
    #[schemars(skip)]
    pub message: String,
}

/// Which pin a drifted run failed (ADR 0007, decision 5). Both are exit 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// The contract is not the one `--expect-contract` pins.
    Contract,
    /// The baseline is not the one `--expect-baseline` pins.
    Baseline,
}

/// What a `--changed-since` run was narrowed to.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ScopedTo {
    /// The ref as given, e.g. `origin/main`.
    pub changed_since: String,
    /// The merge base of that ref and `HEAD` the run compared against: the
    /// changed files are those that differ between it and the working tree,
    /// plus untracked files that aren't ignored.
    pub base: String,
}

/// Version of the payload shape, independent of the tool version.
///
/// Bump only on a breaking payload change. The tool version moves every
/// release and says nothing about whether a consumer still parses.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Serialize, JsonSchema)]
pub struct Payload<'a> {
    pub run: RunMeta,
    pub findings: &'a [Finding],
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunMeta {
    /// Payload shape. Bumped only on a breaking change.
    pub schema_version: u32,
    /// The binary that produced this run.
    pub tool_version: String,

    // --- run identity ---------------------------------------------------
    /// `owner/name`, when known. The CLI cannot invent it.
    pub repo: Option<String>,
    /// Full commit SHA, when known.
    pub commit: Option<String>,
    pub branch: Option<String>,
    /// RFC 3339, UTC.
    pub timestamp: String,
    /// Where each identity field came from, so an absent value is
    /// distinguishable from a wrongly-guessed one.
    pub identity_source: IdentitySource,

    // --- policy ---------------------------------------------------------
    /// Whether the run was told to treat warnings as gating. Severities below
    /// are reported as emitted; applying this is the server's decision.
    pub strict: bool,

    // --- contract provenance --------------------------------------------
    pub contract_sha256: String,
    /// `null` means the run used built-in defaults.
    pub contract_path: Option<String>,
    pub contract_expected: Option<String>,
    pub contract_drift: bool,

    // --- results --------------------------------------------------------
    pub files_scanned: usize,
    /// Findings whose *intrinsic* severity is error, regardless of `strict`.
    /// Counts only `findings` - a skipped file's severity is on the entry
    /// itself in `skipped`, not folded in here.
    pub errors: usize,
    /// Findings whose *intrinsic* severity is warning, regardless of `strict`.
    pub warnings: usize,
    /// Files resolved for scanning that produced no findings because they
    /// were not fully analysed. See [`SkippedFile`].
    pub skipped: Vec<SkippedFile>,
    /// Framework profiles detected, and in how many files.
    pub frameworks_detected: BTreeMap<String, usize>,
    pub scope: Scope,
    /// Every resolved file, sorted by path, so `files.len() == files_scanned`:
    /// the files that passed are listed, not only the ones that failed. Absent
    /// from payloads before 0.9.0, so not required.
    #[serde(default)]
    pub files: Vec<FileResult>,

    // --- suppressions and baselines (ADR 0007) --------------------------
    // Absent from payloads before 0.17.0, so none is required.
    /// Every finding an in-code marker silenced, sorted by path and line.
    /// `[]` when nothing was. Not counted in `errors` or `warnings`, and
    /// never gating unless `fail_on_new_suppressions` is true.
    #[serde(default)]
    pub suppressions: Vec<Suppression>,
    /// The baseline file applied, as given to `--baseline`; `null` when the
    /// run had none.
    #[serde(default)]
    pub baseline_path: Option<String>,
    /// The applied baseline's fingerprint.
    #[serde(default)]
    pub baseline_sha256: Option<String>,
    /// The contract fingerprint the applied baseline was taken against. When
    /// it differs from `contract_sha256`, the baseline is still applied.
    #[serde(default)]
    pub baseline_contract_sha256: Option<String>,
    /// The fingerprint `--expect-baseline` pinned, when one was given.
    #[serde(default)]
    pub baseline_expected: Option<String>,
    /// The baseline is not the pinned one. `false` when nothing was pinned,
    /// and when the contract drifted too: a baseline is not compared under a
    /// contract other than the pinned one.
    #[serde(default)]
    pub baseline_drift: bool,
    /// Baseline entries the run no longer produces, in files it scanned, with
    /// `count` the number of occurrences fewer than the baseline allows.
    /// `kv-cli baseline write --prune` removes them.
    #[serde(default)]
    pub baseline_resolved: Vec<crate::baseline::Entry>,
    /// Whether a suppression the baseline doesn't record gated the run.
    #[serde(default)]
    pub fail_on_new_suppressions: bool,
    /// Which pin failed when the run exited 3: `contract` or `baseline`.
    /// `null` when neither did. Contract drift is reported when both did.
    #[serde(default)]
    pub drift_kind: Option<DriftKind>,
    /// Set when `--changed-since` narrowed the run to changed files. `null`
    /// on a whole-tree run, including one `--changed-since` widened because
    /// the contract, a `dbt_project.yml` or a `databricks.yml` changed.
    #[serde(default)]
    pub scoped_to: Option<ScopedTo>,
}

/// Provenance of each run-identity field: `"flag"`, `"env:NAME"`, or absent.
#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct IdentitySource {
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub branch: Option<String>,
}

/// Environment variables consulted for run identity, most specific first.
const REPO_VARS: &[&str] = &["GITHUB_REPOSITORY", "CI_PROJECT_PATH", "BUILDKITE_REPO"];
const COMMIT_VARS: &[&str] = &["GITHUB_SHA", "CI_COMMIT_SHA", "BUILDKITE_COMMIT"];
const BRANCH_VARS: &[&str] = &["GITHUB_REF_NAME", "CI_COMMIT_REF_NAME", "BUILDKITE_BRANCH"];

/// Resolve one identity field: an explicit flag wins, then the environment.
///
/// Returns the value and a note of where it came from. Guessing is never an
/// option - an absent value must stay absent rather than become a plausible
/// wrong one.
fn resolve(
    flag: Option<&str>,
    vars: &[&str],
    env: &dyn Fn(&str) -> Option<String>,
) -> (Option<String>, Option<String>) {
    if let Some(v) = flag {
        let v = v.trim();
        if !v.is_empty() {
            return (Some(v.to_string()), Some("flag".to_string()));
        }
    }
    for name in vars {
        if let Some(v) = env(name) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return (Some(v), Some(format!("env:{name}")));
            }
        }
    }
    (None, None)
}

/// What the caller supplied on the command line.
#[derive(Debug, Default, Clone)]
pub struct IdentityFlags<'a> {
    pub repo: Option<&'a str>,
    pub commit: Option<&'a str>,
    pub branch: Option<&'a str>,
}

pub struct Identity {
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub source: IdentitySource,
}

impl Identity {
    pub fn resolve(flags: &IdentityFlags) -> Self {
        Self::resolve_with(flags, &|name| std::env::var(name).ok())
    }

    /// Injectable environment, so the precedence rules are testable without
    /// mutating process state.
    pub fn resolve_with(flags: &IdentityFlags, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let (repo, repo_src) = resolve(flags.repo, REPO_VARS, env);
        let (commit, commit_src) = resolve(flags.commit, COMMIT_VARS, env);
        let (branch, branch_src) = resolve(flags.branch, BRANCH_VARS, env);
        Self {
            repo,
            commit,
            branch,
            source: IdentitySource {
                repo: repo_src,
                commit: commit_src,
                branch: branch_src,
            },
        }
    }
}

/// RFC 3339 UTC timestamp, e.g. `2026-08-11T09:14:22Z`.
pub fn utc_now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_rfc3339(secs)
}

pub fn format_rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since the Unix epoch to a
/// proleptic Gregorian date. Hand-rolled rather than pulling a date crate into
/// a binary that only needs to stamp one timestamp per run.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    /// `not_analysed` is a warning that never gates; every other skip gates
    /// as its severity says, and a warning under `--strict`.
    #[test]
    fn a_file_not_analysed_never_gates() {
        let na = SkippedFile::not_analysed("notes.txt".into(), "why".into());
        assert_eq!(na.severity, Severity::Warning);
        assert!(!na.gates(false));
        assert!(!na.gates(true));
        let syntax = SkippedFile::syntax_error("a.py".into());
        assert!(!syntax.gates(false));
        assert!(syntax.gates(true));
        let sql = SkippedFile::sql_not_parsed("m.sql".into(), "cause".into());
        assert!(!sql.gates(false));
        assert!(sql.gates(true));
        let unreadable = SkippedFile::unreadable("b.py".into(), "denied".into());
        assert!(unreadable.gates(false));
        assert!(unreadable.gates(true));
    }

    #[test]
    fn timestamps_match_known_instants() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(1_000_000_000), "2001-09-09T01:46:40Z");
        // Leap day.
        assert_eq!(format_rfc3339(1_709_164_800), "2024-02-29T00:00:00Z");
        // Century non-leap boundary.
        assert_eq!(format_rfc3339(951_868_800), "2000-03-01T00:00:00Z");
        assert_eq!(format_rfc3339(1_767_225_599), "2025-12-31T23:59:59Z");
    }

    #[test]
    fn now_is_well_formed() {
        let t = utc_now_rfc3339();
        assert_eq!(t.len(), 20, "{t}");
        assert!(t.ends_with('Z'));
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], "T");
    }

    #[test]
    fn a_flag_beats_the_environment() {
        let env = env_of(&[("GITHUB_REPOSITORY", "from/env")]);
        let id = Identity::resolve_with(
            &IdentityFlags {
                repo: Some("from/flag"),
                ..Default::default()
            },
            &env,
        );
        assert_eq!(id.repo.as_deref(), Some("from/flag"));
        assert_eq!(id.source.repo.as_deref(), Some("flag"));
    }

    #[test]
    fn the_environment_is_recorded_by_name() {
        let env = env_of(&[
            ("GITHUB_REPOSITORY", "acme/data"),
            ("GITHUB_SHA", "abc123"),
            ("GITHUB_REF_NAME", "main"),
        ]);
        let id = Identity::resolve_with(&IdentityFlags::default(), &env);
        assert_eq!(id.repo.as_deref(), Some("acme/data"));
        assert_eq!(id.source.repo.as_deref(), Some("env:GITHUB_REPOSITORY"));
        assert_eq!(id.source.commit.as_deref(), Some("env:GITHUB_SHA"));
        assert_eq!(id.source.branch.as_deref(), Some("env:GITHUB_REF_NAME"));
    }

    #[test]
    fn gitlab_variables_are_understood() {
        let env = env_of(&[("CI_PROJECT_PATH", "grp/proj"), ("CI_COMMIT_SHA", "def456")]);
        let id = Identity::resolve_with(&IdentityFlags::default(), &env);
        assert_eq!(id.repo.as_deref(), Some("grp/proj"));
        assert_eq!(id.source.repo.as_deref(), Some("env:CI_PROJECT_PATH"));
    }

    /// An unknown value stays absent rather than becoming a plausible guess.
    #[test]
    fn nothing_is_invented() {
        let env = env_of(&[]);
        let id = Identity::resolve_with(&IdentityFlags::default(), &env);
        assert!(id.repo.is_none() && id.commit.is_none() && id.branch.is_none());
        assert!(id.source.repo.is_none());
    }

    // --- schema freeze ---------------------------------------------------

    /// Path of the committed schema, relative to the crate root.
    const SCHEMA_PATH: &str = "schema/findings.v1.json";

    fn committed_schema() -> serde_json::Value {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/schema/findings.v1.json"
        ))
        .expect("schema/findings.v1.json is committed");
        serde_json::from_str(&raw).expect("committed schema is valid JSON")
    }

    /// **The freeze.** The committed document is generated from the Rust types,
    /// so a field rename, a reordering, or a type change makes this fail with a
    /// visible diff. Regenerate deliberately with `kv-cli schema >` the path
    /// below - never by editing the document, which is a description, not a
    /// source.
    #[test]
    fn committed_schema_matches_the_types() {
        let generated = crate::payload_schema();
        let committed = committed_schema();
        assert_eq!(
            serde_json::to_string_pretty(&committed).unwrap(),
            serde_json::to_string_pretty(&generated).unwrap(),
            "{SCHEMA_PATH} is stale; regenerate with `cargo run -- schema > {SCHEMA_PATH}`"
        );
    }

    /// A real audit run must validate against the frozen schema.
    #[test]
    fn a_real_run_validates_against_the_schema() {
        let src = "def deploy_service(name):\n    PASSWORD = \"abcd1234efgh\"\n    return name\n";
        let engine =
            crate::audit::Engine::new(crate::config::Contract::default()).expect("engine builds");
        let analysis = crate::python::analyze(src);
        let ctx = engine.context(&analysis);
        let findings = ctx.audit("jobs/raw_ingest.py", src, &analysis);
        assert!(!findings.is_empty(), "fixture should produce findings");

        let payload = Payload {
            run: RunMeta {
                schema_version: SCHEMA_VERSION,
                tool_version: env!("CARGO_PKG_VERSION").to_string(),
                repo: Some("acme/data-platform".into()),
                commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                branch: Some("main".into()),
                timestamp: utc_now_rfc3339(),
                identity_source: IdentitySource {
                    repo: Some("env:GITHUB_REPOSITORY".into()),
                    commit: Some("env:GITHUB_SHA".into()),
                    branch: Some("flag".into()),
                },
                strict: true,
                contract_sha256: crate::config::Contract::default().fingerprint(),
                contract_path: Some(".kovallent.yaml".into()),
                contract_expected: None,
                contract_drift: false,
                files_scanned: 2,
                errors: findings.iter().filter(|f| f.severity.is_error()).count(),
                warnings: findings.iter().filter(|f| !f.severity.is_error()).count(),
                skipped: vec![SkippedFile::syntax_error("jobs/broken.py".into())],
                frameworks_detected: BTreeMap::new(),
                scope: ctx.scope(&analysis),
                files: vec![
                    FileResult::new(
                        "jobs/broken.py".into(),
                        &[],
                        true,
                        FileAnalysis::Partial,
                        Scope::default(),
                    ),
                    FileResult::new(
                        "jobs/raw_ingest.py".into(),
                        &findings,
                        false,
                        FileAnalysis::Full,
                        ctx.scope(&analysis),
                    ),
                ],
                suppressions: vec![Suppression {
                    path: "jobs/raw_ingest.py".into(),
                    line: 9,
                    code: "KV002",
                    symbol: "LEGACY_TOKEN".into(),
                    subject: "key_pattern".into(),
                    marker: "kovallent:allow-secret".into(),
                    fingerprint: "fde68dd3f7dafe15".into(),
                    baselined: Some(true),
                    message: String::new(),
                }],
                baseline_path: Some(".kovallent-baseline.json".into()),
                baseline_sha256: Some("d22f0c3e21a2675a".into()),
                baseline_contract_sha256: Some("a6edcff00199c1cf".into()),
                baseline_expected: Some("d22f0c3e21a2675a".into()),
                baseline_drift: false,
                baseline_resolved: vec![crate::baseline::Entry {
                    fingerprint: "8c1a9712d335f3b0".into(),
                    code: "KV001".into(),
                    path: "jobs/a.py".into(),
                    symbol: "run".into(),
                    subject: "dry_run".into(),
                    count: 1,
                }],
                fail_on_new_suppressions: true,
                drift_kind: Some(DriftKind::Baseline),
                scoped_to: Some(ScopedTo {
                    changed_since: "origin/main".into(),
                    base: "0123456789abcdef0123456789abcdef01234567".into(),
                }),
            },
            findings: &findings,
        };

        let instance = serde_json::to_value(&payload).expect("payload serializes");
        let schema = crate::payload_schema();
        let validator = jsonschema::validator_for(&schema).expect("schema compiles");
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "payload failed validation: {errors:#?}");
    }

    /// The freeze must actually bite: a renamed field fails validation.
    #[test]
    fn a_renamed_field_fails_validation() {
        let mut instance = serde_json::json!({
            "run": {
                "schema_version": 1,
                "tool_version": "0.4.0",
                "repo": null, "commit": null, "branch": null,
                "timestamp": "2026-08-11T00:00:00Z",
                "identity_source": { "repo": null, "commit": null, "branch": null },
                "strict": false,
                "contract_sha256": "0123456789abcdef",
                "contract_path": null, "contract_expected": null, "contract_drift": false,
                "files_scanned": 0, "errors": 0, "warnings": 0,
                "skipped": [], "frameworks_detected": {},
                "scope": {
                    "functions_total": 0, "functions_in_scope": 0,
                    "functions_report_only": 0, "functions_exempt_framework": 0,
                    "functions_exempt_user": 0, "functions_out_of_scope": 0
                }
            },
            "findings": []
        });
        let schema = crate::payload_schema();
        let validator = jsonschema::validator_for(&schema).expect("schema compiles");
        assert!(validator.is_valid(&instance), "baseline must be valid");

        // Rename `contract_sha256` -> `contract_hash`, as a careless refactor
        // would. The required-property constraint must reject it.
        let run = instance["run"].as_object_mut().unwrap();
        let v = run.remove("contract_sha256").unwrap();
        run.insert("contract_hash".into(), v);
        assert!(
            !validator.is_valid(&instance),
            "a renamed field must fail validation"
        );
    }

    /// An unset CI variable expands to an empty string, which is not a value.
    #[test]
    fn empty_values_are_treated_as_absent() {
        let env = env_of(&[("GITHUB_REPOSITORY", "  ")]);
        let id = Identity::resolve_with(
            &IdentityFlags {
                repo: Some(""),
                ..Default::default()
            },
            &env,
        );
        assert!(id.repo.is_none());
        assert!(id.source.repo.is_none());
    }
}
