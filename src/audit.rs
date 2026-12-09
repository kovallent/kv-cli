//! The compliance engine: file discovery, contract checks, secret detection.

use crate::config::{self, Contract, Severity, FINGERPRINT_LEN};
use crate::configscan::{self, ConfigKind};
use crate::frameworks::{self, FrameworkProfile};
use crate::jinja;
use crate::notebook;
use crate::python::{self, Analysis, Binding, BindingSource, FunctionDef};
use crate::yamlscan;
use regex::Regex;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub const CODE_MISSING_PARAM: &str = "KV001";
pub const CODE_HARDCODED_SECRET: &str = "KV002";
pub const CODE_HARDCODED_INFRA: &str = "KV003";
pub const CODE_NAMING: &str = "KV004";

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FindingKind {
    MissingParameter {
        function: String,
        parameter: String,
    },
    HardcodedSecret {
        detector: String,
        /// The assignment target, when the finding came from a name rule.
        key: Option<String>,
        /// The literal itself, for scrubbing outputs; never serialized.
        #[serde(skip)]
        #[schemars(skip)]
        flagged: Flagged,
    },
    /// An environment-specific identifier written into the source.
    HardcodedInfrastructure {
        detector: String,
        key: Option<String>,
    },
    /// A function whose name does not match a naming rule.
    NamingConvention {
        function: String,
        /// The naming rule's `name`.
        rule: String,
    },
}

/// What a KV002 finding flagged, kept so that anything built from a scanned
/// file can be scrubbed of it before it leaves kv-cli - the MCP server's fix
/// previews above all (ADR 0006, decision 4).
///
/// Never serialized, and its `Debug` output is redacted, so a finding printed
/// in a panic or a test failure doesn't leak it either.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Flagged {
    /// The value as the detector read it: a concatenation's parts joined.
    pub text: String,
    /// The whole literal's byte range in the audited source, quotes
    /// included, when the finding has one.
    pub span: Option<Range<usize>>,
    /// Each part of an implicit concatenation as written; empty for a single
    /// literal.
    pub parts: Vec<String>,
}

impl std::fmt::Debug for Flagged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Flagged(<redacted>)")
    }
}

impl Flagged {
    fn of(text: &str, span: Option<Range<usize>>) -> Self {
        Self {
            text: text.trim().to_string(),
            span,
            parts: Vec::new(),
        }
    }

    /// A Python string literal: its joined text, its span, and its parts
    /// when there is more than one.
    fn literal(lit: &python::StringLiteral, source: &str) -> Self {
        Self {
            text: lit.text(source).trim().to_string(),
            span: Some(lit.span.clone()),
            parts: if lit.parts.len() > 1 {
                lit.parts
                    .iter()
                    .map(|p| source[p.clone()].to_string())
                    .collect()
            } else {
                Vec::new()
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Finding {
    /// Stable identity across runs. Excludes the line number on purpose - see
    /// [`finding_fingerprint`].
    pub fingerprint: String,
    /// Repository-relative, forward-slashed. Normalized before hashing so the
    /// same file yields the same identity however the scan was invoked.
    pub path: String,
    pub line: usize,
    pub code: &'static str,
    /// Intrinsic severity, as emitted. `--strict` is a gating policy applied
    /// by the consumer, not folded into this value or into the counts.
    #[serde(serialize_with = "ser_severity")]
    #[schemars(with = "String")]
    pub severity: Severity,
    /// The thing the finding is about, as data: the function name for KV001
    /// and KV004, the assignment target or key for KV002 and KV003. Empty
    /// when a value-pattern rule matched free-floating text with no binding.
    pub symbol: String,
    /// What about it: the required parameter for KV001, the detector name for
    /// KV002 and KV003, the naming rule's name for KV004.
    pub subject: String,
    pub message: String,
    pub detail: Option<String>,
    /// Framework profile that contributed the rule, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<&'static str>,
    /// KV001 only. True when the function is governed but report-only (counted in functions_report_only); false when it is enforced. Absent on other codes.
    //
    // Set from the same `classify()` decision that emits the finding and that
    // `scope()` tallies, so the flag and `functions_report_only` cannot
    // disagree. Never derive it from `framework` or `detail`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_only: Option<bool>,
    #[serde(flatten)]
    pub kind: FindingKind,
    /// Set only when a baseline was applied (`--baseline`): `true` when this
    /// finding is recorded in the baseline, within its count, and so does not
    /// gate; `false` when it is new. Absent otherwise. A baselined finding
    /// keeps its severity and counts in `run.errors`, `run.warnings` and each
    /// file's status like any other: the baseline changes what gates, never
    /// what is true (ADR 0007).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baselined: Option<bool>,
}

pub(crate) fn ser_severity<S: serde::Serializer>(s: &Severity, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_str(if s.is_error() { "error" } else { "warning" })
}

/// Why a function is, or is not, under the parameter contract.
///
/// `owns_signature` used to be consulted as a predicate and the answer thrown
/// away, so an exempt function was indistinguishable from one that complied.
/// Naming the decision is what lets a run carry evidence rather than a bare
/// green result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeDecision {
    /// Under the contract.
    Governed,
    /// Under the contract, but `fix` must not rewrite it.
    GovernedReportOnly,
    /// A framework owns the signature. **Our** exemption.
    ExemptFramework,
    /// Matched the contract's `exempt_name_patterns`. **The customer's**
    /// exemption - counted separately because it means something different.
    ExemptUser,
    /// No rule selects it.
    OutOfScope,
}

/// Tally of scope decisions across a run.
///
/// Without this a green result is a claim with no evidence: a repository where
/// every governed function is framework-owned looks identical to one that
/// fully complies.
#[derive(Debug, Clone, Copy, Default, Serialize, JsonSchema)]
pub struct Scope {
    pub functions_total: usize,
    /// Checked against the contract. Includes `functions_report_only`.
    pub functions_in_scope: usize,
    /// In scope, but a framework forbids auto-fixing them.
    pub functions_report_only: usize,
    /// Excluded because a framework owns the signature.
    pub functions_exempt_framework: usize,
    /// Excluded by the contract's `exempt_name_patterns`.
    pub functions_exempt_user: usize,
    /// Matched by no rule.
    pub functions_out_of_scope: usize,
}

impl Scope {
    pub fn add(&mut self, other: Scope) {
        self.functions_total += other.functions_total;
        self.functions_in_scope += other.functions_in_scope;
        self.functions_report_only += other.functions_report_only;
        self.functions_exempt_framework += other.functions_exempt_framework;
        self.functions_exempt_user += other.functions_exempt_user;
        self.functions_out_of_scope += other.functions_out_of_scope;
    }
}

/// Stable identity for a finding across runs.
///
/// The line number is excluded deliberately. Adding an import at the top of a
/// file shifts every line in it; if the line number were part of the identity,
/// that single edit would retire every finding in the file and create an equal
/// number of new ones.
///
/// Consequence, accepted: two findings of the same code on the same symbol and
/// subject within one file collapse to one fingerprint. For KV001 that cannot
/// happen - a parameter is either declared or not. For KV002 it can, if the
/// same key is assigned a secret twice in one file. An occurrence index would
/// fix it and reintroduce order sensitivity, so it is not pre-solved.
pub fn finding_fingerprint(path: &str, code: &str, symbol: &str, subject: &str) -> String {
    let material = format!("{path}\0{code}\0{symbol}\0{subject}");
    config::sha256_hex(material.as_bytes())[..FINGERPRINT_LEN].to_string()
}

/// Repository-relative, forward-slashed form of `file`.
///
/// `resolve_targets` preserves the caller's form, so `kv-cli audit .` and
/// `kv-cli audit jobs` otherwise yield different strings for the same file -
/// and a fingerprint built on that is not stable across invocations, let alone
/// between a laptop and CI.
pub fn normalize_path(base: &Path, file: &Path) -> String {
    // `Path::new("jobs").parent()` is `Some("")`, so a contract discovered one
    // level up hands us an empty base. Empty means the current directory.
    let base = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    let abs_base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let abs_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());

    match abs_file.strip_prefix(&abs_base) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("/"),
        // Outside the base there is no repository-relative form. Keep the
        // absolute path rather than inventing one - joining components by hand
        // would render the root as a second leading slash.
        Err(_) => abs_file.to_string_lossy().replace('\\', "/"),
    }
}

/// What a directory walk found.
///
/// Symlinks are followed only to a *file* that resolves inside the project.
/// A link committed to a repository stores a path, not content, so a target
/// outside the project is not this repository's code - and following one
/// would let an untrusted change point the scanner at `~/.aws/credentials`
/// on a CI runner. Linked directories are not followed either, which rules
/// out cycles; their contents are scanned through their real paths. What is
/// not followed is counted rather than silently dropped.
#[derive(Debug, Default)]
pub struct Collected {
    pub files: Vec<PathBuf>,
    pub symlinks_not_followed: usize,
    /// Files named on the command line that `scan.exclude` covers.
    pub named_excluded: usize,
    /// The files that are dbt SQL models, by canonical path. They are in
    /// `files` too; see `sql::discover`.
    pub sql_models: std::collections::HashSet<PathBuf>,
}

/// A framework profile with its regexes compiled.
struct CompiledFramework {
    profile: &'static FrameworkProfile,
    secret_values: Vec<(String, Regex)>,
    infra_values: Vec<(String, Regex)>,
}

/// Compiled, reusable view of a contract.
pub struct Engine {
    pub contract: Contract,
    /// The contract's value patterns, then those its detector set adds.
    secret_values: Vec<(String, Regex)>,
    /// Detector names and the provider-documented example values they never
    /// report; see [`config::BuiltinDetector`].
    documented_examples: Vec<(&'static str, &'static [&'static str])>,
    infra_values: Vec<(String, Regex)>,
    /// KV004: each naming rule's pattern, anchored to the whole name.
    naming: Vec<Regex>,
    frameworks: Vec<CompiledFramework>,
}

fn compile(patterns: &[(&str, &str)], owner: &str) -> Result<Vec<(String, Regex)>, String> {
    patterns
        .iter()
        .map(|(name, re)| {
            Regex::new(re)
                .map(|r| (name.to_string(), r))
                .map_err(|e| format!("{owner}: pattern '{name}' is invalid: {e}"))
        })
        .collect()
}

impl Engine {
    pub fn new(contract: Contract) -> Result<Self, String> {
        // Every check lives in `Contract::validate`, which `Contract::load`
        // has already run with line numbers; this covers a contract built in
        // code.
        let problems = contract.validate(None);
        if !problems.is_empty() {
            let all: Vec<String> = problems.iter().map(|p| p.to_string()).collect();
            return Err(all.join("; "));
        }
        let compile_list = |list: &[config::ValuePattern]| -> Vec<(String, Regex)> {
            list.iter()
                .map(|p| {
                    let re = Regex::new(&p.regex).expect("validate() compiled every pattern");
                    (p.name.clone(), re)
                })
                .collect()
        };
        let mut secret_values = if contract.secrets.enabled {
            compile_list(&contract.secrets.value_patterns)
        } else {
            Vec::new()
        };
        // The detector set's built-in shapes, after the contract's own. A
        // contract pattern of the same name wins: it was written on purpose.
        let mut documented_examples = Vec::new();
        if contract.secrets.enabled {
            for d in config::detector_set_additions(contract.secrets.detectors) {
                documented_examples.push((d.name, d.documented_examples));
                if secret_values.iter().any(|(n, _)| n == d.name) {
                    continue;
                }
                let re = Regex::new(d.regex).expect("built-in detector patterns compile");
                secret_values.push((d.name.to_string(), re));
            }
        }
        let infra_values = if contract.infrastructure.enabled {
            compile_list(&contract.infrastructure.value_patterns)
        } else {
            Vec::new()
        };

        // `pattern` is matched against the whole function name, so a rule
        // written without anchors still means the whole name.
        let naming = contract
            .naming
            .rules
            .iter()
            .map(|r| {
                Regex::new(&format!("^(?:{})$", r.pattern))
                    .expect("validate() compiled every naming pattern")
            })
            .collect();

        let mut compiled = Vec::new();
        for profile in frameworks::PROFILES {
            compiled.push(CompiledFramework {
                profile,
                secret_values: compile(profile.secret_values, profile.name)?,
                infra_values: compile(profile.infra_values, profile.name)?,
            });
        }

        Ok(Self {
            contract,
            secret_values,
            documented_examples,
            infra_values,
            naming,
            frameworks: compiled,
        })
    }

    /// Recursively collect files matching the contract's include/exclude globs.
    ///
    /// `project` is the canonical directory a symlinked file's target must
    /// resolve inside to be followed - see [`Collected`].
    ///
    /// `scan.include` and `scan.exclude` are matched against each path
    /// relative to `project`, so a contract selects the same files whichever
    /// folder is scanned: `kv-cli audit src` and `kv-cli audit .` agree on
    /// what `src/**/*.py` means. They used to be matched relative to the
    /// scanned folder, so `audit src` found nothing for `src/**/*.py`. A folder
    /// outside the project has no project-relative path and is matched
    /// relative to itself.
    pub fn collect_files(&self, root: &Path, project: &Path) -> Result<Collected, String> {
        let mut out = Collected::default();
        // Where `root` sits inside the project, e.g. `src`; empty for the
        // project root itself. Resolved once, not per file.
        let prefix = root
            .canonicalize()
            .ok()
            .and_then(|r| {
                r.strip_prefix(project)
                    .ok()
                    .map(|p| relative_slash(Path::new(""), p))
            })
            .unwrap_or_default();
        self.walk(root, root, &prefix, project, &mut out)?;
        out.files.sort();
        Ok(out)
    }

    fn walk(
        &self,
        root: &Path,
        dir: &Path,
        prefix: &str,
        project: &Path,
        out: &mut Collected,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("cannot read directory {}: {e}", dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|e| format!("cannot read entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            let rel = match relative_slash(root, &path) {
                r if prefix.is_empty() => r,
                r => format!("{prefix}/{r}"),
            };
            let file_type = entry.file_type().map_err(|e| format!("{e}"))?;

            if file_type.is_dir() {
                // Prune whole directories when an exclude covers their subtree.
                if self.is_excluded(&format!("{rel}/x")) || self.is_excluded(&rel) {
                    continue;
                }
                self.walk(root, &path, prefix, project, out)?;
                continue;
            }
            if !file_type.is_file() && !file_type.is_symlink() {
                continue;
            }
            if self.is_excluded(&rel) {
                continue;
            }
            let target = file_type
                .is_symlink()
                .then(|| std::fs::canonicalize(&path).ok());
            let is_dir_link = matches!(&target, Some(Some(t)) if t.is_dir());
            let included = self
                .contract
                .scan
                .include
                .iter()
                .any(|p| python::path_match(p, &rel));
            match target {
                // A regular file.
                None if included => out.files.push(path),
                // A link to a file inside the project.
                Some(Some(t)) if included && t.is_file() && t.starts_with(project) => {
                    out.files.push(path)
                }
                // A link that would have been scanned, or a linked directory
                // that might hold such files: not followed, but counted.
                Some(_) if included || is_dir_link => out.symlinks_not_followed += 1,
                _ => {}
            }
        }
        Ok(())
    }

    /// The contract's compiled infrastructure value pattern called `name`,
    /// when KV003 is on and the contract keeps one by that name.
    pub fn infra_value_pattern(&self, name: &str) -> Option<&Regex> {
        self.infra_values
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, re)| re)
    }

    /// True when `matched`, found by the detector `name`, is a value that
    /// detector's provider documents as an example. Applies to a framework
    /// profile's pattern of the same name too, so the example is silent
    /// whichever pattern finds it.
    fn documented_example(&self, name: &str, matched: &str) -> bool {
        self.documented_examples
            .iter()
            .filter(|(n, _)| *n == name)
            .any(|(_, examples)| examples.iter().any(|e| matched.contains(e)))
    }

    /// True when `rel`, a `/`-separated path relative to the project, is
    /// matched by `scan.exclude`.
    pub fn is_excluded(&self, rel: &str) -> bool {
        self.contract
            .scan
            .exclude
            .iter()
            .any(|p| python::path_match(p, rel))
    }

    fn explicitly_enabled(&self, f: &CompiledFramework) -> Option<bool> {
        let cfg = &self.contract.frameworks;
        if cfg.disable.iter().any(|d| d == f.profile.name) {
            return Some(false);
        }
        if cfg.enable.iter().any(|e| e == f.profile.name) {
            return Some(true);
        }
        None
    }

    /// Per-file view carrying the framework profiles that apply to it.
    pub fn context(&self, a: &Analysis) -> FileContext<'_> {
        let names = python::Names::of(a);
        let active = self
            .frameworks
            .iter()
            .filter(|f| match self.explicitly_enabled(f) {
                Some(decided) => decided,
                None => self.contract.frameworks.is_auto() && f.profile.detected(a, &names),
            })
            .collect();
        FileContext {
            engine: self,
            active,
            names,
        }
    }

    /// Context for a config file or notebook pass. There are no imports to
    /// detect from, so auto-detection falls back to recognising a framework's
    /// own config files by name: dbt's `profiles.yml` / `dbt_project.yml` and
    /// Airflow's `airflow.cfg`, where `fernet_key` and friends live.
    pub fn config_context(&self, path: &Path) -> FileContext<'_> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let detected = match name.as_str() {
            "profiles.yml" | "profiles.yaml" | "dbt_project.yml" | "dbt_project.yaml" => {
                Some("dbt")
            }
            "airflow.cfg" => Some("airflow"),
            _ => None,
        };
        let active = self
            .frameworks
            .iter()
            .filter(|f| match self.explicitly_enabled(f) {
                Some(decided) => decided,
                None => self.contract.frameworks.is_auto() && detected == Some(f.profile.name),
            })
            .collect();
        FileContext {
            engine: self,
            active,
            names: python::Names::default(),
        }
    }

    #[cfg(test)]
    pub fn audit_yaml(&self, path: &str, source: &str) -> Vec<Finding> {
        self.audit_config(path, source, ConfigKind::Yaml, None, false)
    }

    /// Audit a config file - YAML, `.env`, INI, TOML, JSON - for credentials,
    /// and a Databricks asset bundle file for pinned infrastructure too.
    ///
    /// `path` is the file's project-relative path, as findings report it.
    /// `location` is the file on disk, when there is one: it identifies a
    /// GitHub Actions workflow even when the project root is not the
    /// repository root, as when pre-commit names only a workflow file and
    /// no contract is found. `bundle` says the file belongs to an asset
    /// bundle (see [`crate::bundle::files`]).
    ///
    /// KV003 applies to bundle files only: other config files, dbt's
    /// `profiles.yml` above all, are exactly where per-environment values
    /// belong, while a bundle declares its per-target values under
    /// `targets:` and `variables:`.
    pub fn audit_config(
        &self,
        path: &str,
        source: &str,
        kind: ConfigKind,
        location: Option<&Path>,
        bundle: bool,
    ) -> Vec<Finding> {
        let mut out = self.credentials_in_config(path, source, kind, location);
        if bundle && kind == ConfigKind::Yaml && self.checks_bundles() {
            self.bundle_infra(path, source, &mut out);
            out.sort_by_key(|f| (f.line, f.code));
        }
        out
    }

    /// Whether bundle files get KV003: `infrastructure.enabled` and
    /// `infrastructure.bundle_files`.
    pub fn checks_bundles(&self) -> bool {
        self.contract.infrastructure.enabled && self.contract.infrastructure.bundle_files
    }

    fn credentials_in_config(
        &self,
        path: &str,
        source: &str,
        kind: ConfigKind,
        location: Option<&Path>,
    ) -> Vec<Finding> {
        let ctx = self.config_context(Path::new(path));
        let mut out = Vec::new();
        let secrets = &self.contract.secrets;
        if !secrets.enabled {
            return out;
        }

        // `.env` templates hold placeholders by design; value patterns still
        // apply to them below.
        let key_rule = !(kind == ConfigKind::Env && configscan::is_env_template(Path::new(path)));
        // In a GitHub Actions workflow, `permissions:` values are `read`,
        // `write` or `none`, never a credential - but `id-token: write`
        // matches `*token*`. The key rule skips exactly those scalars; value
        // patterns still read every line below. Fixed here rather than in the
        // contract defaults, which would change every default contract's
        // fingerprint (ADR 0001).
        let workflow = kind == ConfigKind::Yaml
            && (yamlscan::is_workflow_file(Path::new(path))
                || location
                    .and_then(|f| f.canonicalize().ok())
                    .is_some_and(|f| yamlscan::is_workflow_file(&f)));
        for scalar in kind.scalars(source).into_iter().filter(|_| key_rule) {
            if workflow && yamlscan::is_workflow_permission(&scalar) {
                continue;
            }
            // `{{ env_var(...) }}` and `${VAR}` are exactly what we want to
            // see. A Jinja template is judged by what it writes down, such as
            // the fallback in `env_var('X', 's3cr3t')`.
            let written = match jinja::literals(&scalar.value) {
                Some(literals) => literals,
                None if kind.is_templated(&scalar.value) || scalar.value.is_empty() => continue,
                None => vec![scalar.value.clone()],
            };
            let marked = !secrets.ignore_marker.is_empty()
                && scalar.comment.contains(&secrets.ignore_marker);
            if marked {
                continue;
            }
            let Some(value) = written.into_iter().find(|v| {
                v.chars().count() >= secrets.min_value_length
                    && !is_placeholder(v, &secrets.allow_values, &secrets.placeholder_patterns)
            }) else {
                continue;
            };
            let Some(fw) = ctx.matches_key(
                &scalar.key,
                |p| p.secret_keys,
                |c| &c.contract.secrets.key_patterns,
                |e| &e.contract.secrets.exempt_key_patterns,
            ) else {
                continue;
            };
            let advice = if kind == ConfigKind::Yaml {
                "use `{{ env_var('...') }}` or a secret store"
            } else {
                "load it from the environment or a secret store"
            };
            out.push(Finding {
                fingerprint: finding_fingerprint(
                    path,
                    CODE_HARDCODED_SECRET,
                    &scalar.key,
                    "key_pattern",
                ),
                path: path.to_string(),
                symbol: scalar.key.clone(),
                subject: "key_pattern".to_string(),
                line: scalar.line,
                code: CODE_HARDCODED_SECRET,
                severity: Severity::Error,
                message: format!("`{}` holds a plaintext credential", scalar.key),
                detail: Some(format!("value {} - {advice}", redact(&value))),
                framework: fw,
                report_only: None,
                baselined: None,
                kind: FindingKind::HardcodedSecret {
                    detector: "key_pattern".into(),
                    key: Some(scalar.key.clone()),
                    flagged: Flagged::of(&value, None),
                },
            });
        }

        self.raw_secret_values(path, source, &ctx, Some(kind), &|_| false, &mut out);
        out.sort_by_key(|f| (f.line, f.code));
        out
    }

    /// KV003 in a Databricks asset bundle file. A scalar is pinned when it is
    /// outside `targets:` and `variables:` (where a bundle declares what
    /// varies), is not a substitution such as `${var.x}`, and matches an
    /// infrastructure rule: a key in `key_patterns` or the databricks
    /// profile's infrastructure keys, or a value in `value_patterns`.
    /// `allow_values`, `exempt_key_patterns` and `min_value_length` apply to
    /// the key rule and the ignore marker to both, as in Python. A line
    /// already reported as a credential is reported once, as the credential.
    ///
    /// The finding's `symbol` is the scalar's dotted path, so the fingerprint
    /// survives a line shift and tells two `cluster_id`s apart.
    fn bundle_infra(&self, path: &str, source: &str, out: &mut Vec<Finding>) {
        let cfg = &self.contract.infrastructure;
        let ctx = self.bundle_context();
        let credentials: HashSet<usize> = out.iter().map(|f| f.line).collect();
        for e in yamlscan::entries(source) {
            if matches!(e.section(), Some("targets" | "variables")) {
                continue;
            }
            let value = e.value.trim();
            if value.is_empty() || value.contains("${") || credentials.contains(&e.line) {
                continue;
            }
            if !cfg.ignore_marker.is_empty() && e.comment.contains(&cfg.ignore_marker) {
                continue;
            }
            let symbol = e.dotted();
            let written = value.chars().count() >= cfg.min_value_length
                && !is_placeholder(value, &cfg.allow_values, &[]);
            let key_rule = e.key().filter(|_| written).and_then(|k| {
                ctx.matches_key(
                    k,
                    |p| p.infra_keys,
                    |e| &e.contract.infrastructure.key_patterns,
                    |e| &e.contract.infrastructure.exempt_key_patterns,
                )
            });
            let (subject, framework, message, shown) = if let Some(framework) = key_rule {
                (
                    "key_pattern".to_string(),
                    framework,
                    format!("`{symbol}` is pinned to `{}`", truncate(value)),
                    value,
                )
            } else if let Some((name, m)) = self
                .infra_values
                .iter()
                .find_map(|(name, re)| re.find(value).map(|m| (name, m.as_str())))
            {
                (
                    name.clone(),
                    None,
                    format!("environment-specific identifier ({name}) at `{symbol}`"),
                    m,
                )
            } else {
                continue;
            };
            out.push(Finding {
                fingerprint: finding_fingerprint(path, CODE_HARDCODED_INFRA, &symbol, &subject),
                path: path.to_string(),
                line: e.line,
                code: CODE_HARDCODED_INFRA,
                severity: cfg.severity,
                message,
                detail: Some(format!(
                    "`{}` should vary by target - set it under `targets:`, or declare a \
                     variable and use `${{var.<name>}}`",
                    truncate(shown)
                )),
                framework,
                report_only: None,
                baselined: None,
                kind: FindingKind::HardcodedInfrastructure {
                    key: (subject == "key_pattern")
                        .then(|| e.key().unwrap_or_default().to_string()),
                    detector: subject.clone(),
                },
                symbol,
                subject,
            });
        }
    }

    /// Context for a bundle file's KV003 pass: the databricks profile
    /// applies, since a bundle is Databricks configuration by definition,
    /// unless the contract turns the profile off.
    fn bundle_context(&self) -> FileContext<'_> {
        let active = self
            .frameworks
            .iter()
            .filter(|f| match self.explicitly_enabled(f) {
                Some(decided) => decided,
                None => self.contract.frameworks.is_auto() && f.profile.name == "databricks",
            })
            .collect();
        FileContext {
            engine: self,
            active,
            names: python::Names::default(),
        }
    }

    /// Audit a Jupyter notebook for credentials.
    ///
    /// Code cells get the full Python credential analysis. Value patterns
    /// also read everything else - markdown, outputs, metadata - because a
    /// token printed into a saved output is as committed as one in code.
    /// Returns, alongside the findings, why the file could not be read as a
    /// notebook, if it could not; the value-pattern pass runs regardless.
    pub fn audit_notebook(&self, path: &str, raw: &str) -> (Vec<Finding>, Option<String>) {
        let mut out = Vec::new();
        if !self.contract.secrets.enabled {
            return (out, None);
        }
        let (nb, error) = match notebook::extract(raw) {
            Ok(nb) => (Some(nb), None),
            Err(e) => (None, Some(e)),
        };
        if let Some(nb) = &nb {
            let a = python::analyze(&nb.python);
            for mut f in self.context(&a).audit(path, &nb.python, &a) {
                // Credentials only, as for config files: a notebook is neither
                // a governed entrypoint nor a deployment config.
                if f.code != CODE_HARDCODED_SECRET {
                    continue;
                }
                let (line, cell) = nb.locate(f.line);
                f.line = line;
                f.detail = Some(format!("cell {cell}: {}", f.detail.unwrap_or_default()));
                out.push(f);
            }
        }
        let ctx = self.config_context(Path::new(path));
        // Lines holding code-cell source were judged by the Python analysis,
        // including any ignore marker there.
        let is_code = |line: usize| nb.as_ref().is_some_and(|nb| nb.is_code_line(line));
        self.raw_secret_values(path, raw, &ctx, None, &is_code, &mut out);
        out.sort_by_key(|f| (f.line, f.code));
        (out, error)
    }

    /// Value-pattern credentials anywhere in a file's raw text - sequence
    /// items, flow mappings, block scalars, comments, notebook outputs - the
    /// same shapes rule 2 finds in Python. Key rules only see `key = value`
    /// scalars, so a `ghp_...` in a workflow's `env:` list or a PEM block under
    /// `|` used to pass unexamined.
    ///
    /// `kind` decides what counts as a comment for ignore markers (none, when
    /// `None`); lines for which `skip` is true are left to another pass.
    fn raw_secret_values(
        &self,
        path: &str,
        source: &str,
        ctx: &FileContext,
        kind: Option<ConfigKind>,
        skip: &dyn Fn(usize) -> bool,
        out: &mut Vec<Finding>,
    ) {
        let marker = &self.contract.secrets.ignore_marker;
        let lines: Vec<&str> = source.lines().collect();
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        // An earlier rule already reported these lines with a more precise message.
        let mut reported: HashSet<usize> = out.iter().map(|f| f.line).collect();

        let framework_values = ctx.active.iter().flat_map(|c| {
            c.secret_values
                .iter()
                .map(move |v| (Some(c.profile.name), v))
        });
        for (framework, (name, re)) in self
            .secret_values
            .iter()
            .map(|v| (None, v))
            .chain(framework_values)
        {
            for mat in re.find_iter(source) {
                if self.documented_example(name, mat.as_str()) {
                    continue;
                }
                let line = line_starts.partition_point(|&s| s <= mat.start());
                if skip(line) {
                    continue;
                }
                let text = lines.get(line - 1).copied().unwrap_or("");
                let comment = kind.map_or("", |k| k.comment_of(text));
                if !marker.is_empty() && comment.contains(marker.as_str()) {
                    continue;
                }
                if !reported.insert(line) {
                    continue;
                }
                out.push(Finding {
                    fingerprint: finding_fingerprint(path, CODE_HARDCODED_SECRET, "", name),
                    path: path.to_string(),
                    symbol: String::new(),
                    subject: name.clone(),
                    line,
                    code: CODE_HARDCODED_SECRET,
                    severity: Severity::Error,
                    message: format!("hardcoded credential detected ({name})"),
                    detail: Some(format!("matched {}", redact(mat.as_str()))),
                    framework,
                    report_only: None,
                    baselined: None,
                    kind: FindingKind::HardcodedSecret {
                        detector: name.clone(),
                        key: None,
                        flagged: Flagged::of(mat.as_str(), Some(mat.range())),
                    },
                });
            }
        }
    }
}

/// A file being audited, together with the framework profiles that apply.
pub struct FileContext<'e> {
    engine: &'e Engine,
    active: Vec<&'e CompiledFramework>,
    /// What the file binds each name to, so a framework's decorator is told
    /// apart from one that merely shares its name.
    names: python::Names,
}

impl FileContext<'_> {
    /// Names of the framework profiles applied to this file.
    pub fn frameworks(&self) -> Vec<&'static str> {
        self.active.iter().map(|f| f.profile.name).collect()
    }

    /// Match a key against the contract's patterns plus every active
    /// framework's, returning the contributing framework when one matched.
    fn matches_key(
        &self,
        key: &str,
        from_profile: fn(&'static FrameworkProfile) -> &'static [&'static str],
        from_contract: fn(&Engine) -> &Vec<String>,
        exempt: fn(&Engine) -> &Vec<String>,
    ) -> Option<Option<&'static str>> {
        // Judge the name in two spellings: lowercased as written, and as
        // snake_case. Patterns are written in snake_case (`*private_key*`,
        // `*_name`), so `privateKey` lowercased to `privatekey` slipped past a
        // key rule and `secretName` past its exemption; matching either form
        // keeps every match the lowercase form already had.
        let forms = [key.to_ascii_lowercase(), snake_case(key)];
        let hits = |p: &str| {
            let p = p.to_ascii_lowercase();
            forms.iter().any(|f| python::wildcard_match(&p, f))
        };
        // An exempt name refers to the thing rather than holding it, and that
        // is true whichever pattern - the contract's or a framework's - would
        // otherwise have matched.
        if exempt(self.engine).iter().any(|p| hits(p)) {
            return None;
        }
        if from_contract(self.engine).iter().any(|p| hits(p)) {
            return Some(None);
        }
        for f in &self.active {
            if from_profile(f.profile).iter().any(|p| hits(p)) {
                return Some(Some(f.profile.name));
            }
        }
        None
    }

    /// Is this function governed by the parameter contract?
    pub fn governs(&self, f: &FunctionDef) -> bool {
        matches!(
            self.classify(f),
            ScopeDecision::Governed | ScopeDecision::GovernedReportOnly
        )
    }

    /// Why this function is, or is not, under the contract.
    pub fn classify(&self, f: &FunctionDef) -> ScopeDecision {
        // A framework that owns the signature wins over every user rule: it
        // calls the function, so we cannot change how it is called.
        if self.owning_framework(f).is_some() {
            return ScopeDecision::ExemptFramework;
        }
        let rules = &self.engine.contract.applies_to;
        if rules
            .exempt_name_patterns
            .iter()
            .any(|p| name_match(p, &f.name))
        {
            return ScopeDecision::ExemptUser;
        }

        if self.selection_reason(f).is_none() {
            return ScopeDecision::OutOfScope;
        }
        if self.no_auto_fix_framework(f).is_some() {
            return ScopeDecision::GovernedReportOnly;
        }
        ScopeDecision::Governed
    }

    /// The rule that puts `f` under the contract, phrased for a finding: the
    /// first of `all_functions`, a name pattern, a decorator pattern, and a
    /// framework profile that matches. `None` when nothing selects it.
    ///
    /// `classify` decides scope with this same function, so a finding's
    /// explanation can never disagree with the decision it explains.
    /// Exemptions are not consulted here; `classify` applies them first.
    fn selection_reason(&self, f: &FunctionDef) -> Option<String> {
        let rules = &self.engine.contract.applies_to;
        if rules.all_functions {
            return Some("applies_to.all_functions is true".into());
        }
        if let Some(p) = rules.name_patterns.iter().find(|p| name_match(p, &f.name)) {
            return Some(format!("name matches applies_to.name_patterns {p:?}"));
        }
        for d in &f.decorators {
            // A pattern matches the dotted path or its final segment, so
            // `task` matches `@kovallent.task`.
            let hit = rules.decorators.iter().find(|p| {
                name_match(p, d) || d.rsplit('.').next().is_some_and(|last| name_match(p, last))
            });
            if let Some(p) = hit {
                return Some(format!(
                    "decorator @{d} matches applies_to.decorators {p:?}"
                ));
            }
        }
        self.active.iter().find_map(|c| {
            let d = c.profile.governing_decorator(f, &self.names)?;
            let note = if c.profile.governed_auto_fix {
                ""
            } else {
                " (reported, never auto-fixed)"
            };
            Some(format!(
                "@{d} is governed by the {} profile{note}",
                c.profile.name
            ))
        })
    }

    /// Tally scope decisions for one parsed file.
    pub fn scope(&self, a: &Analysis) -> Scope {
        let mut s = Scope::default();
        for f in &a.functions {
            s.functions_total += 1;
            match self.classify(f) {
                ScopeDecision::Governed => s.functions_in_scope += 1,
                ScopeDecision::GovernedReportOnly => {
                    s.functions_in_scope += 1;
                    s.functions_report_only += 1;
                }
                ScopeDecision::ExemptFramework => s.functions_exempt_framework += 1,
                ScopeDecision::ExemptUser => s.functions_exempt_user += 1,
                ScopeDecision::OutOfScope => s.functions_out_of_scope += 1,
            }
        }
        s
    }

    /// A governing framework that forbids auto-fixing this function, if any.
    /// `audit` still reports it; `fix` reports it as a `manual:` item.
    pub fn no_auto_fix_framework(&self, f: &FunctionDef) -> Option<&'static str> {
        self.active
            .iter()
            .find(|c| !c.profile.governed_auto_fix && c.profile.governs_signature(f, &self.names))
            .map(|c| c.profile.name)
    }

    /// The framework that puts this function under the parameter contract.
    pub fn governing_framework(&self, f: &FunctionDef) -> Option<&'static str> {
        self.active
            .iter()
            .find(|c| c.profile.governs_signature(f, &self.names))
            .map(|c| c.profile.name)
    }

    /// The framework that controls this function's signature, if any.
    pub fn owning_framework(&self, f: &FunctionDef) -> Option<&'static str> {
        self.active
            .iter()
            .find(|c| c.profile.owns_signature(f, &self.names))
            .map(|c| c.profile.name)
    }

    /// An ignore marker suppresses a line only when it is written in a
    /// comment. Anywhere else - inside a string literal, say - it is data a
    /// file could carry by accident or on purpose, and zero trust means it
    /// earns nothing.
    fn line_ignored(&self, source: &str, a: &Analysis, line: usize, marker: &str) -> bool {
        !marker.is_empty() && a.comment_on_line_contains(source, line, marker)
    }

    /// Bindings that rule 1 considers hardcoded secrets.
    ///
    /// `audit` reports these and `fix` rewrites exactly these, so the two can
    /// never disagree about what is a secret.
    pub fn flagged_secrets<'a>(&self, source: &str, a: &'a Analysis) -> Vec<&'a Binding> {
        let cfg = &self.engine.contract.secrets;
        if !cfg.enabled {
            return Vec::new();
        }
        a.bindings
            .iter()
            .filter(|b| {
                self.binding_passes_filters(
                    source,
                    a,
                    b,
                    &ValueFilter {
                        min_len: cfg.min_value_length,
                        allow: &cfg.allow_values,
                        placeholders: &cfg.placeholder_patterns,
                        marker: &cfg.ignore_marker,
                    },
                )
            })
            .filter(|b| {
                self.matches_key(
                    &b.key,
                    |p| p.secret_keys,
                    |e| &e.contract.secrets.key_patterns,
                    |e| &e.contract.secrets.exempt_key_patterns,
                )
                .is_some()
            })
            .collect()
    }

    /// Bindings that name environment-specific infrastructure (KV003).
    pub fn flagged_infra<'a>(&self, source: &str, a: &'a Analysis) -> Vec<&'a Binding> {
        let cfg = &self.engine.contract.infrastructure;
        if !cfg.enabled {
            return Vec::new();
        }
        // With no framework profile applied, the only key rules left are the
        // contract's `key_patterns`, which by default wait for a framework:
        // `warehouse` in a file that uses none is as likely a CLI option as a
        // deployment target. Value patterns are matched in `check_infra` and
        // still apply here.
        if cfg.global_key_patterns_require_framework && self.active.is_empty() {
            return Vec::new();
        }
        let secrets: HashSet<usize> = self
            .flagged_secrets(source, a)
            .iter()
            .map(|b| b.value.span.start)
            .collect();
        a.bindings
            .iter()
            .filter(|b| !secrets.contains(&b.value.span.start))
            // `if warehouse == "PROD_WH":` branches on the environment - the
            // opposite of pinning to it.
            .filter(|b| b.source != BindingSource::Comparison)
            .filter(|b| {
                self.binding_passes_filters(
                    source,
                    a,
                    b,
                    &ValueFilter {
                        min_len: cfg.min_value_length,
                        allow: &cfg.allow_values,
                        placeholders: &[],
                        marker: &cfg.ignore_marker,
                    },
                )
            })
            .filter(|b| {
                self.matches_key(
                    &b.key,
                    |p| p.infra_keys,
                    |e| &e.contract.infrastructure.key_patterns,
                    |e| &e.contract.infrastructure.exempt_key_patterns,
                )
                .is_some()
            })
            .collect()
    }

    fn binding_passes_filters(
        &self,
        source: &str,
        a: &Analysis,
        b: &Binding,
        filter: &ValueFilter,
    ) -> bool {
        let value = b.value.text(source);
        // An f-string with a substitution is computed, not hardcoded; a
        // `${VAR}` is a reference a renderer resolves, exactly as it is in a
        // config file. A Jinja template is judged by what it writes down.
        if b.value.has_interpolation || value.contains("${") {
            return false;
        }
        let written = jinja::literals(&value).unwrap_or_else(|| vec![value]);
        let hardcoded = written.iter().any(|v| {
            v.chars().count() >= filter.min_len
                && !is_placeholder(v, filter.allow, filter.placeholders)
        });
        hardcoded && !self.line_ignored(source, a, b.line, filter.marker)
    }

    /// Audit a parsed Python file.
    pub fn audit(&self, path: &str, source: &str, a: &Analysis) -> Vec<Finding> {
        let mut findings = Vec::new();
        // Source already reported, so a value-pattern hit on the same text is
        // not reported twice. Secrets go first: a literal that is both a
        // credential and an endpoint is reported as the credential.
        let mut covered = Covered::default();
        self.check_parameters(path, a, &mut findings);
        findings.extend(self.naming_findings(path, a));
        if self.engine.contract.secrets.enabled {
            self.check_secrets(path, source, a, &mut findings, &mut covered);
            self.check_concatenations(path, source, a, &mut findings, &mut covered);
        }
        if self.engine.contract.infrastructure.enabled {
            self.check_infra(path, source, a, &mut findings, &mut covered);
        }
        findings.sort_by_key(|f| (f.line, f.code));
        findings
    }

    fn check_parameters(&self, path: &str, a: &Analysis, out: &mut Vec<Finding>) {
        for f in &a.functions {
            // One decision both selects the function and says whether it is
            // report-only - the same `classify()` that `scope()` tallies.
            let report_only = match self.classify(f) {
                ScopeDecision::Governed => false,
                ScopeDecision::GovernedReportOnly => true,
                ScopeDecision::ExemptFramework
                | ScopeDecision::ExemptUser
                | ScopeDecision::OutOfScope => continue,
            };
            let framework = self.governing_framework(f);
            let reason = self
                .selection_reason(f)
                .expect("a governed function was selected by some rule");
            for required in &self.engine.contract.parameters {
                if f.has_param(&required.name) {
                    continue;
                }
                out.push(Finding {
                    fingerprint: finding_fingerprint(
                        path,
                        CODE_MISSING_PARAM,
                        &f.name,
                        &required.name,
                    ),
                    path: path.to_string(),
                    symbol: f.name.clone(),
                    subject: required.name.clone(),
                    line: f.line,
                    code: CODE_MISSING_PARAM,
                    severity: required.severity,
                    message: format!(
                        "`{}` is missing contract parameter `{}`",
                        f.name, required.name
                    ),
                    detail: Some(format!(
                        "expected signature to declare `{}`\nin scope: {reason}",
                        render_param(required)
                    )),
                    framework,
                    report_only: Some(report_only),
                    baselined: None,
                    kind: FindingKind::MissingParameter {
                        function: f.name.clone(),
                        parameter: required.name.clone(),
                    },
                });
            }
        }
    }

    /// KV004: functions whose names do not match a naming rule.
    ///
    /// `applies_to.exempt_name_patterns` always wins, so `_private` and
    /// `test_*` are never checked. `in_scope` checks the functions the scope
    /// block counts as in scope or framework-exempt: a framework owns a
    /// signature, not a name, so a dbt `model()` is still checked.
    /// `all_functions` checks every definition.
    ///
    /// `audit` reports these and `fix` lists the same list as `manual:`
    /// items, since a rename breaks every caller.
    pub fn naming_findings(&self, path: &str, a: &Analysis) -> Vec<Finding> {
        let naming = &self.engine.contract.naming;
        let mut out = Vec::new();
        if naming.rules.is_empty() {
            return out;
        }
        let exempt = &self.engine.contract.applies_to.exempt_name_patterns;
        for f in &a.functions {
            if exempt.iter().any(|p| name_match(p, &f.name)) {
                continue;
            }
            let in_scope = matches!(
                self.classify(f),
                ScopeDecision::Governed
                    | ScopeDecision::GovernedReportOnly
                    | ScopeDecision::ExemptFramework
            );
            for (rule, re) in naming.rules.iter().zip(&self.engine.naming) {
                if rule.applies_to == config::NamingScope::InScope && !in_scope {
                    continue;
                }
                if re.is_match(&f.name) {
                    continue;
                }
                let mut detail = format!("name must match `{}`", rule.pattern);
                if !rule.message.trim().is_empty() {
                    detail = format!("{detail}: {}", rule.message.trim());
                }
                out.push(Finding {
                    fingerprint: finding_fingerprint(path, CODE_NAMING, &f.name, &rule.name),
                    path: path.to_string(),
                    line: f.line,
                    code: CODE_NAMING,
                    severity: naming.severity,
                    symbol: f.name.clone(),
                    subject: rule.name.clone(),
                    message: format!("`{}` does not match naming rule `{}`", f.name, rule.name),
                    detail: Some(detail),
                    // The rule is the contract's, never a framework's, and
                    // `report_only` is a KV001 notion.
                    framework: None,
                    report_only: None,
                    baselined: None,
                    kind: FindingKind::NamingConvention {
                        function: f.name.clone(),
                        rule: rule.name.clone(),
                    },
                });
            }
        }
        out
    }

    fn check_secrets(
        &self,
        path: &str,
        source: &str,
        a: &Analysis,
        out: &mut Vec<Finding>,
        covered: &mut Covered,
    ) {
        let cfg = &self.engine.contract.secrets;

        // Rule 1: a suspiciously-named target bound to a string literal.
        for b in self.flagged_secrets(source, a) {
            covered.insert(b.value.span.clone());
            let framework = self
                .matches_key(
                    &b.key,
                    |p| p.secret_keys,
                    |e| &e.contract.secrets.key_patterns,
                    |e| &e.contract.secrets.exempt_key_patterns,
                )
                .flatten();
            out.push(Finding {
                fingerprint: finding_fingerprint(
                    path,
                    CODE_HARDCODED_SECRET,
                    &b.key,
                    "key_pattern",
                ),
                path: path.to_string(),
                symbol: b.key.clone(),
                subject: "key_pattern".to_string(),
                line: b.line,
                code: CODE_HARDCODED_SECRET,
                severity: Severity::Error,
                message: format!("`{}` is assigned a hardcoded literal", b.key),
                detail: Some(format!(
                    "value {} - load it from the environment or a secret store{}",
                    redact(&b.value.text(source)),
                    if b.source == BindingSource::Recovered {
                        " (read from a line that does not parse)"
                    } else {
                        ""
                    }
                )),
                framework,
                report_only: None,
                baselined: None,
                kind: FindingKind::HardcodedSecret {
                    detector: "key_pattern".into(),
                    key: Some(b.key.clone()),
                    flagged: Flagged::literal(&b.value, source),
                },
            });
        }

        // Rule 2: high-confidence credential shapes anywhere in the file.
        for (framework, (name, re)) in self.secret_value_patterns() {
            for mat in re.find_iter(source) {
                if self.engine.documented_example(name, mat.as_str()) {
                    continue;
                }
                let line = a.line_of(mat.start());
                if self.line_ignored(source, a, line, &cfg.ignore_marker) {
                    continue;
                }
                // Already reported - by rule 1 with a more precise message, or
                // by another value pattern. Judged by the text itself, not the
                // line: a second credential sharing a line with a reported one
                // is still a credential.
                if !covered.insert(mat.range()) {
                    continue;
                }
                out.push(Finding {
                    fingerprint: finding_fingerprint(path, CODE_HARDCODED_SECRET, "", name),
                    path: path.to_string(),
                    symbol: String::new(),
                    subject: name.clone(),
                    line,
                    code: CODE_HARDCODED_SECRET,
                    severity: Severity::Error,
                    message: format!("hardcoded credential detected ({name})"),
                    detail: Some(format!("matched {}", redact(mat.as_str()))),
                    framework,
                    report_only: None,
                    baselined: None,
                    kind: FindingKind::HardcodedSecret {
                        detector: name.clone(),
                        key: None,
                        flagged: Flagged::of(mat.as_str(), Some(mat.range())),
                    },
                });
            }
        }
    }

    /// The contract's credential shapes, then each active framework's, with
    /// the framework that contributed each.
    fn secret_value_patterns(&self) -> Vec<(Option<&'static str>, &(String, Regex))> {
        let framework_values = self.active.iter().flat_map(|c| {
            c.secret_values
                .iter()
                .map(move |v| (Some(c.profile.name), v))
        });
        self.engine
            .secret_values
            .iter()
            .map(|v| (None, v))
            .chain(framework_values)
            .collect()
    }

    /// Rule 2 over the joined text of each implicit concatenation:
    /// `"ghp_abc" "def"` spells one token that no raw-text match can see,
    /// under any name or none. Runs after rules 1 and 2, so a literal they
    /// already reported - whole or in part - is not reported again.
    fn check_concatenations(
        &self,
        path: &str,
        source: &str,
        a: &Analysis,
        out: &mut Vec<Finding>,
        covered: &mut Covered,
    ) {
        let marker = &self.engine.contract.secrets.ignore_marker;
        let patterns = self.secret_value_patterns();
        // An interpolated part is computed: the joined text is not the value.
        for lit in a.concatenations.iter().filter(|l| !l.has_interpolation) {
            let line = a.line_of(lit.span.start);
            if self.line_ignored(source, a, line, marker) {
                continue;
            }
            let text = lit.text(source);
            let Some((framework, (name, mat))) = patterns.iter().find_map(|(fw, (name, re))| {
                re.find(&text)
                    .filter(|m| !self.engine.documented_example(name, m.as_str()))
                    .map(|m| (*fw, (name, m)))
            }) else {
                continue;
            };
            if !covered.insert(lit.span.clone()) {
                continue;
            }
            out.push(Finding {
                fingerprint: finding_fingerprint(path, CODE_HARDCODED_SECRET, "", name),
                path: path.to_string(),
                symbol: String::new(),
                subject: name.clone(),
                line,
                code: CODE_HARDCODED_SECRET,
                severity: Severity::Error,
                message: format!("hardcoded credential detected ({name})"),
                detail: Some(format!(
                    "matched {} across a string concatenation",
                    redact(mat.as_str())
                )),
                framework,
                report_only: None,
                baselined: None,
                kind: FindingKind::HardcodedSecret {
                    detector: name.clone(),
                    key: None,
                    flagged: Flagged {
                        text: mat.as_str().trim().to_string(),
                        ..Flagged::literal(lit, source)
                    },
                },
            });
        }
    }

    fn check_infra(
        &self,
        path: &str,
        source: &str,
        a: &Analysis,
        out: &mut Vec<Finding>,
        covered: &mut Covered,
    ) {
        let cfg = &self.engine.contract.infrastructure;

        for b in self.flagged_infra(source, a) {
            covered.insert(b.value.span.clone());
            let framework = self
                .matches_key(
                    &b.key,
                    |p| p.infra_keys,
                    |e| &e.contract.infrastructure.key_patterns,
                    |e| &e.contract.infrastructure.exempt_key_patterns,
                )
                .flatten();
            out.push(Finding {
                fingerprint: finding_fingerprint(path, CODE_HARDCODED_INFRA, &b.key, "key_pattern"),
                path: path.to_string(),
                symbol: b.key.clone(),
                subject: "key_pattern".to_string(),
                line: b.line,
                code: CODE_HARDCODED_INFRA,
                severity: cfg.severity,
                message: format!(
                    "`{}` is pinned to `{}`",
                    b.key,
                    truncate(&b.value.text(source))
                ),
                detail: Some(
                    "this should vary by environment - derive it from target_environment".into(),
                ),
                framework,
                report_only: None,
                baselined: None,
                kind: FindingKind::HardcodedInfrastructure {
                    detector: "key_pattern".into(),
                    key: Some(b.key.clone()),
                },
            });
        }

        let framework_values = self.active.iter().flat_map(|c| {
            c.infra_values
                .iter()
                .map(move |v| (Some(c.profile.name), v))
        });
        for (framework, (name, re)) in self
            .engine
            .infra_values
            .iter()
            .map(|v| (None, v))
            .chain(framework_values)
        {
            for mat in re.find_iter(source) {
                let line = a.line_of(mat.start());
                if self.line_ignored(source, a, line, &cfg.ignore_marker) {
                    continue;
                }
                if !covered.insert(mat.range()) {
                    continue;
                }
                out.push(Finding {
                    fingerprint: finding_fingerprint(path, CODE_HARDCODED_INFRA, "", name),
                    path: path.to_string(),
                    symbol: String::new(),
                    subject: name.clone(),
                    line,
                    code: CODE_HARDCODED_INFRA,
                    severity: cfg.severity,
                    message: format!("environment-specific identifier ({name})"),
                    detail: Some(format!(
                        "`{}` should vary by environment",
                        truncate(mat.as_str())
                    )),
                    framework,
                    report_only: None,
                    baselined: None,
                    kind: FindingKind::HardcodedInfrastructure {
                        detector: name.clone(),
                        key: None,
                    },
                });
            }
        }
    }
}

/// Disjoint byte ranges of source already reported in this file.
///
/// Ordered by start so an overlap check is two lookups rather than a scan of
/// every earlier finding - a generated file can carry tens of thousands.
#[derive(Default)]
struct Covered(BTreeMap<usize, usize>);

impl Covered {
    /// Record `r` unless it overlaps a recorded range. Returns whether it was
    /// recorded, i.e. whether this text is newly reported.
    fn insert(&mut self, r: Range<usize>) -> bool {
        // Recorded ranges are disjoint, so only the nearest range starting at
        // or before `r.start` and the first one starting after it can overlap.
        let before = self.0.range(..=r.start).next_back();
        let after = self.0.range(r.start + 1..).next();
        let overlaps = before.is_some_and(|(_, &end)| end > r.start)
            || after.is_some_and(|(&start, _)| start < r.end.max(r.start + 1));
        if overlaps {
            return false;
        }
        self.0.insert(r.start, r.end);
        true
    }
}

/// A contract name pattern against a function or decorator name, ignoring
/// case - one rule for every name pattern in the contract, as key patterns
/// already were. `deploy*` governs `Deploy_app` as `*password*` catches
/// `DB_PASSWORD`.
fn name_match(pattern: &str, name: &str) -> bool {
    python::wildcard_match(&pattern.to_lowercase(), &name.to_lowercase())
}

/// A name in snake_case: `secretName` -> `secret_name`, `APIKey` ->
/// `api_key`, `self.dbPassword` -> `self.db_password`. A capital starts a new
/// word after a lowercase letter or digit, or at the end of an acronym
/// (`APIKey`: the `K` that is followed by lowercase). Existing separators are
/// kept, so `DB_PASSWORD` and `db-password` are unchanged apart from case.
fn snake_case(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    let mut out = String::with_capacity(key.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let ends_acronym =
                prev.is_uppercase() && chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || ends_acronym {
                out.push('_');
            }
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// What a bound literal must clear before a key rule may report it.
struct ValueFilter<'a> {
    min_len: usize,
    allow: &'a [String],
    placeholders: &'a [String],
    marker: &'a str,
}

/// An exact `allow_values` entry or a `placeholder_patterns` shape, both
/// compared case-insensitively.
fn is_placeholder(value: &str, allow: &[String], patterns: &[String]) -> bool {
    let v = value.trim();
    let lower = v.to_lowercase();
    allow.iter().any(|a| a.eq_ignore_ascii_case(v))
        || patterns
            .iter()
            .any(|p| python::wildcard_match(&p.to_lowercase(), &lower))
}

fn truncate(value: &str) -> String {
    let v = value.trim();
    if v.chars().count() <= 48 {
        return v.to_string();
    }
    let head: String = v.chars().take(45).collect();
    format!("{head}...")
}

/// Render a required parameter as Python source.
pub fn render_param(p: &crate::config::RequiredParameter) -> String {
    let mut s = p.name.clone();
    match (&p.annotation, &p.default) {
        (Some(a), Some(d)) => s.push_str(&format!(": {a} = {d}")),
        (Some(a), None) => s.push_str(&format!(": {a}")),
        (None, Some(d)) => s.push_str(&format!("={d}")),
        (None, None) => {}
    }
    s
}

/// Never echo a full credential back to the terminal or a CI log.
pub(crate) fn redact(value: &str) -> String {
    let v = value.trim();
    let n = v.chars().count();
    if n <= 4 {
        return format!("<redacted:{n} chars>");
    }
    let head: String = v.chars().take(2).collect();
    format!("\"{head}…\" (<redacted>, {n} chars)")
}

pub(crate) fn relative_slash(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> Engine {
        Engine::new(Contract::default()).unwrap()
    }

    fn run(src: &str) -> Vec<Finding> {
        let e = engine();
        let a = python::analyze(src);
        e.context(&a).audit("t.py", src, &a)
    }

    #[test]
    fn flags_missing_contract_parameter() {
        let f = run("def deploy_app(name):\n    pass\n");
        let codes: Vec<_> = f.iter().map(|x| x.code).collect();
        assert!(codes.contains(&CODE_MISSING_PARAM));
        assert!(f
            .iter()
            .any(|x| x.message.contains("target_environment") && x.severity.is_error()));
        assert!(f
            .iter()
            .any(|x| x.message.contains("dry_run") && !x.severity.is_error()));
    }

    #[test]
    fn compliant_function_is_clean() {
        let src = "def deploy_app(name, target_environment: str = \"dev\", dry_run: bool = False):\n    pass\n";
        assert!(run(src).is_empty());
    }

    #[test]
    fn out_of_scope_function_is_ignored() {
        assert!(run("def helper(x):\n    pass\n").is_empty());
    }

    #[test]
    fn exempt_patterns_win_over_name_patterns() {
        assert!(run("def test_deploy_app(x):\n    pass\n").is_empty());
        assert!(run("def _run_internal(x):\n    pass\n").is_empty());
    }

    #[test]
    fn decorator_brings_function_into_scope() {
        let f = run("@kovallent.task\ndef whatever(x):\n    pass\n");
        assert!(f.iter().any(|x| x.code == CODE_MISSING_PARAM));
    }

    #[test]
    fn detects_named_secret_assignment() {
        let f = run("DB_PASSWORD = \"sup3rs3cr3tvalue\"\n");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].code, CODE_HARDCODED_SECRET);
        // The literal must never be echoed in full.
        assert!(!f[0].detail.as_ref().unwrap().contains("sup3rs3cr3tvalue"));
    }

    #[test]
    fn detects_annotated_and_dict_secrets() {
        assert_eq!(run("api_key: str = \"abcd1234efgh\"\n").len(), 1);
        assert_eq!(run("cfg = {\"password\": \"abcd1234efgh\"}\n").len(), 1);
    }

    #[test]
    fn ignores_env_lookups_and_placeholders() {
        assert!(run("PASSWORD = os.environ[\"DB_PASSWORD\"]\n").is_empty());
        assert!(run("PASSWORD = \"changeme\"\n").is_empty());
        assert!(run("TOKEN = \"\"\n").is_empty());
    }

    /// A credential the code checks against is in the source as surely as
    /// one it assigns.
    #[test]
    fn comparisons_against_a_credential_literal_are_reported() {
        let f = run("if password == \"abcd1234efgh\":\n    pass\n");
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].code, f[0].symbol.as_str()),
            (CODE_HARDCODED_SECRET, "password")
        );
        assert_eq!(
            run("if \"abcd1234efgh\" != self.api_key:\n    pass\n").len(),
            1
        );
        // Placeholders, exempt names and markers behave as for assignments.
        assert!(run("if password == \"changeme\":\n    pass\n").is_empty());
        assert!(run("if token_type == \"Bearer\":\n    pass\n").is_empty());
        assert!(
            run("if password == \"abcd1234efgh\":  # kovallent:allow-secret\n    pass\n")
                .is_empty()
        );
        // Branching on an infrastructure value is not pinning it.
        assert!(run("if warehouse == \"PROD_WH\":\n    pass\n").is_empty());
    }

    #[test]
    fn ignores_marked_lines() {
        assert!(run("TOKEN = \"abcd1234efgh\"  # kovallent:allow-secret\n").is_empty());
    }

    /// A token split across a concatenation is one token, under any name -
    /// or none, as an argument.
    #[test]
    fn value_patterns_see_through_concatenation() {
        let token = "\"ghp_0123456789abcdef01\" \"23456789abcdef01234\"";
        for src in [
            format!("tokenizer = {token}\n"),
            format!("call({token})\n"),
            format!("x = ({token})\n"),
        ] {
            let f = run(&src);
            assert_eq!(f.len(), 1, "{src}: {f:#?}");
            assert_eq!(f[0].subject, "github_token");
            assert!(!f[0].detail.as_deref().unwrap().contains("0123456789"));
        }
        // A secret name already reports the whole literal once.
        assert_eq!(run(&format!("API_TOKEN = {token}\n")).len(), 1);
        // An interpolated part makes the joined text something else.
        assert!(run("x = \"ghp_0123456789abcdef01\" f\"{rest}\"\n").is_empty());
        assert!(run(&format!("x = {token}  # kovallent:allow-secret\n")).is_empty());
    }

    #[test]
    fn detects_credential_shapes_by_value() {
        let f = run("key = \"AKIAIOSFODNN7EXAMPLE\"\n");
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_SECRET));
        let f = run("h = {\"Authorization\": \"ghp_0123456789abcdef0123456789abcdef01234\"}\n");
        assert!(!f.is_empty());
    }

    #[test]
    fn one_finding_per_secret_line() {
        // Name rule and value rule both match; only the precise one survives.
        let f = run("AWS_SECRET = \"AKIAIOSFODNN7EXAMPLE\"\n");
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn fstring_with_substitution_is_not_hardcoded() {
        assert!(run("token = f\"{prefix}-{suffix}-value\"\n").is_empty());
    }

    // --- zero-trust credential scanning --------------------------------

    fn secrets_in(src: &str) -> usize {
        run(src)
            .iter()
            .filter(|f| f.code == CODE_HARDCODED_SECRET)
            .count()
    }

    /// Each of these used to pass unexamined.
    #[test]
    fn credential_forms_that_used_to_slip_through() {
        for src in [
            "DB_PASSWORD = \"s3cr3t\" \"-prod-pw\"\n",
            "DB_PASSWORD = (\"s3cr3t-prod-pw\")\n",
            "config[\"db_password\"] = \"s3cr3t-prod-pw\"\n",
            "os.environ[\"DB_PASSWORD\"] = \"s3cr3t-prod-pw\"\n",
            "pw = os.getenv(\"DB_PASSWORD\", \"s3cr3t-prod-pw\")\n",
            "pw = os.environ.get(\"API_TOKEN\", default=\"s3cr3t-prod-pw\")\n",
        ] {
            assert_eq!(secrets_in(src), 1, "{src}");
        }
    }

    /// A placeholder fallback and a non-secret variable are still fine.
    #[test]
    fn harmless_env_fallbacks_are_not_reported() {
        assert_eq!(secrets_in("pw = os.getenv(\"DB_PASSWORD\", \"\")\n"), 0);
        assert_eq!(secrets_in("h = os.getenv(\"DB_HOST\", \"localhost\")\n"), 0);
    }

    /// Regression: the marker anywhere on the line - even inside a string in
    /// another statement - suppressed every finding on it.
    #[test]
    fn ignore_marker_only_counts_in_a_comment() {
        assert_eq!(
            secrets_in("note = \"kovallent:allow-secret\"; DB_PASSWORD = \"s3cr3t-prod-pw\"\n"),
            1
        );
        assert_eq!(
            secrets_in("DB_PASSWORD = \"s3cr3t-prod-pw\"  # kovallent:allow-secret\n"),
            0
        );
        // Value-pattern hits follow the same rule.
        assert_eq!(
            secrets_in("k = \"AKIAIOSFODNN7EXAMPLE kovallent:allow-secret\"\n"),
            1
        );
        assert_eq!(
            secrets_in("k = \"AKIAIOSFODNN7EXAMPLE\"  # kovallent:allow-secret\n"),
            0
        );
    }

    /// Regression: deduplication was per line, so a second credential sharing
    /// a line with a reported one vanished.
    #[test]
    fn two_credentials_on_one_line_are_both_reported() {
        let src = "cfg = {\"password\": \"pw-1234567\", \"dsn\": \"postgres://admin:hunter2@db:5432/x\"}\n";
        assert_eq!(secrets_in(src), 2);
        // ...while one literal matched by both rules is still reported once.
        assert_eq!(secrets_in("AWS_SECRET = \"AKIAIOSFODNN7EXAMPLE\"\n"), 1);
    }

    /// Regression: any finding on a line - even KV001 on a `def` - hid a
    /// value-pattern KV003 there.
    #[test]
    fn a_contract_finding_does_not_hide_infrastructure_on_the_same_line() {
        let f = run("def deploy_x(path=\"s3://prod-bucket/x\"):\n    pass\n");
        assert!(f.iter().any(|x| x.code == CODE_MISSING_PARAM));
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_INFRA));
    }

    #[test]
    fn a_secret_endpoint_is_reported_once_as_the_secret() {
        let f = run("import polars\nuri = \"s3://AKIAIOSFODNN7EXAMPLE:x@bucket/k\"\n");
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].code, CODE_HARDCODED_SECRET);
    }

    #[test]
    fn covered_ranges_detect_overlap_exactly() {
        let mut c = Covered::default();
        assert!(c.insert(10..20));
        assert!(!c.insert(15..25), "overlaps the tail");
        assert!(!c.insert(5..11), "overlaps the head");
        assert!(!c.insert(12..14), "inside");
        assert!(!c.insert(0..30), "contains");
        assert!(c.insert(20..30), "adjacent after");
        assert!(c.insert(0..10), "adjacent before");
    }

    // --- finding fingerprints -------------------------------------------

    /// The one finding in `src` whose subject is `subject`.
    fn pick(src: &str, subject: &str) -> Finding {
        let matching: Vec<Finding> = run(src)
            .into_iter()
            .filter(|f| f.subject == subject)
            .collect();
        assert_eq!(matching.len(), 1, "expected exactly one {subject} finding");
        matching.into_iter().next().unwrap()
    }

    /// The fixture the golden value below is pinned to. Changing it changes
    /// the expected hash.
    const GOLDEN_SRC: &str = "def deploy_service(name):\n    return name\n";
    const GOLDEN_PATH: &str = "jobs/raw_ingest.py";

    /// **Intentionally brittle.** This asserts a literal fingerprint so that any
    /// change to the hashing algorithm, the separator, or the field order shows
    /// up as a visible diff and has to be a deliberate act. Stored fingerprints
    /// in the server become unverifiable if this value moves silently, so if
    /// this test fails, the question is not "what is the new value" but "was
    /// this change intended, and what happens to recorded history".
    #[test]
    fn golden_fingerprint() {
        let fp = finding_fingerprint(
            GOLDEN_PATH,
            CODE_MISSING_PARAM,
            "deploy_service",
            "target_environment",
        );
        // Verified against an independent SHA-256 of the documented material
        // string: path \0 code \0 symbol \0 subject, truncated to 16 chars.
        assert_eq!(fp, "4364552d1995beaf");
        assert_eq!(fp.len(), FINGERPRINT_LEN);
    }

    /// Every repository on the built-in defaults pins this value. Changing a
    /// default (`allow_values`, `exempt_key_patterns`, …) changes it, and every
    /// one of those repositories then fails `--expect-contract` with exit 3
    /// on upgrade - a breaking event under ADR 0001. A false positive is fixed
    /// in the scanner instead.
    #[test]
    fn the_default_contract_fingerprint_is_unchanged() {
        assert_eq!(Contract::default().fingerprint(), "a6edcff00199c1cf");
    }

    // --- report_only on KV001 ------------------------------------------------

    /// The bundled Airflow DAG: two `@task` functions, governed but report-only.
    const AIRFLOW_DAG: &str = include_str!("../samples/frameworks/airflow_dag.py");

    /// Every KV001 finding's `report_only` is the `classify()` decision for its
    /// function, and no other code carries the flag. The distinct report-only
    /// functions never outnumber `scope().functions_report_only`.
    #[test]
    fn kv001_report_only_follows_the_classify_decision() {
        let e = engine();
        let mut seen = [false; 2];
        for (path, src) in [
            ("frameworks/airflow_dag.py", AIRFLOW_DAG),
            (
                "jobs/deploy.py",
                "def deploy_service(name):\n    return name\n",
            ),
        ] {
            let a = python::analyze(src);
            let ctx = e.context(&a);
            let findings = ctx.audit(path, src, &a);
            let mut report_only_fns = std::collections::BTreeSet::new();
            for f in findings.iter().filter(|f| f.code == CODE_MISSING_PARAM) {
                let function = a
                    .functions
                    .iter()
                    .find(|d| d.name == f.symbol && d.line == f.line)
                    .expect("the finding's function");
                let expected = match ctx.classify(function) {
                    ScopeDecision::Governed => false,
                    ScopeDecision::GovernedReportOnly => true,
                    other => panic!("KV001 on a function classified {other:?}"),
                };
                assert_eq!(f.report_only, Some(expected), "{path}: {}", f.symbol);
                seen[usize::from(expected)] = true;
                if expected {
                    report_only_fns.insert((f.path.clone(), f.symbol.clone(), f.line));
                }
            }
            assert!(
                report_only_fns.len() <= ctx.scope(&a).functions_report_only,
                "{path}: {report_only_fns:?}"
            );
            for f in findings.iter().filter(|f| f.code != CODE_MISSING_PARAM) {
                assert_eq!(f.report_only, None, "{path}: {} {}", f.code, f.symbol);
            }
        }
        assert_eq!(seen, [true, true], "an enforced and a report-only KV001");
    }

    /// The case that motivated the field: an Airflow `@task` selected by the
    /// default contract's `applies_to.decorators: ["task"]`. Its `detail` names
    /// that rule and says nothing about report-only, so only the flag does.
    #[test]
    fn an_airflow_task_selected_by_a_default_decorator_is_report_only() {
        let a = python::analyze(AIRFLOW_DAG);
        let findings = engine()
            .context(&a)
            .audit("frameworks/airflow_dag.py", AIRFLOW_DAG, &a);
        let f = findings
            .iter()
            .find(|f| {
                f.code == CODE_MISSING_PARAM
                    && f.symbol == "extract_orders"
                    && f.subject == "target_environment"
            })
            .expect("KV001 on extract_orders");
        let detail = f.detail.as_deref().unwrap();
        assert!(
            detail.ends_with("in scope: decorator @task matches applies_to.decorators \"task\""),
            "{detail}"
        );
        assert!(!detail.contains("never auto-fixed"), "{detail}");
        assert_eq!(f.report_only, Some(true));
    }

    /// Adding an import shifts every line in the file. If the line number were
    /// part of the identity, that single edit would retire every finding in the
    /// file and create an equal number of new ones.
    #[test]
    fn fingerprint_survives_a_line_shift() {
        let before = pick(GOLDEN_SRC, "target_environment");
        let shifted = format!("{}{GOLDEN_SRC}", "\n".repeat(10));
        let after = pick(&shifted, "target_environment");

        assert_ne!(before.line, after.line, "the fixture should have moved");
        assert_eq!(before.fingerprint, after.fingerprint);
    }

    #[test]
    fn fingerprint_changes_when_the_symbol_is_renamed() {
        let before = pick(GOLDEN_SRC, "target_environment");
        let after = pick(
            &GOLDEN_SRC.replace("deploy_service", "deploy_gateway"),
            "target_environment",
        );
        assert_ne!(before.fingerprint, after.fingerprint);
        assert_eq!(after.symbol, "deploy_gateway");
    }

    #[test]
    fn fingerprint_changes_when_the_subject_changes() {
        // Same function, different required parameter.
        let a = finding_fingerprint("a.py", CODE_MISSING_PARAM, "deploy_service", "dry_run");
        let b = finding_fingerprint(
            "a.py",
            CODE_MISSING_PARAM,
            "deploy_service",
            "target_environment",
        );
        assert_ne!(a, b);
    }

    /// The same file reached through different invocation forms must produce
    /// one identity: `kv-cli audit .` and `kv-cli audit jobs` otherwise yield
    /// different path strings for the same file.
    #[test]
    fn fingerprint_is_invariant_across_invocation_forms() {
        let root = std::env::temp_dir().join(format!("kvcli-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        let file = root.join("jobs").join("raw_ingest.py");
        std::fs::write(&file, GOLDEN_SRC).unwrap();

        // `audit .` from the root, `audit jobs`, and an absolute path all
        // resolve against the directory holding the contract.
        let via_dot = normalize_path(&root, &root.join("./jobs/raw_ingest.py"));
        let via_subdir = normalize_path(&root, &root.join("jobs").join("raw_ingest.py"));
        let via_abs = normalize_path(&root, &file.canonicalize().unwrap());

        // A bare relative subdir makes `Contract::discover` return a contract
        // whose parent is the empty path; that must still mean "here".
        let via_bare = normalize_path(Path::new(""), Path::new("Cargo.toml"));
        assert_eq!(via_bare, "Cargo.toml");

        assert_eq!(via_dot, "jobs/raw_ingest.py");
        assert_eq!(via_dot, via_subdir);
        assert_eq!(via_dot, via_abs);

        let fp = |p: &str| finding_fingerprint(p, CODE_MISSING_PARAM, "deploy_service", "x");
        assert_eq!(fp(&via_dot), fp(&via_subdir));
        assert_eq!(fp(&via_dot), fp(&via_abs));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symbol_and_subject_are_structured_not_parsed_from_the_message() {
        let f = pick(GOLDEN_SRC, "target_environment");
        assert_eq!(f.symbol, "deploy_service");

        let f = pick("DB_PASSWORD = \"s3cr3tvalue\"\n", "key_pattern");
        assert_eq!(f.symbol, "DB_PASSWORD");

        // A value-pattern hit has no binding, so no symbol.
        let f = pick("key = \"AKIAIOSFODNN7EXAMPLE\"\n", "aws_access_key_id");
        assert_eq!(f.symbol, "");
    }

    // --- framework profiles ---------------------------------------------

    fn codes(src: &str) -> Vec<&'static str> {
        run(src).iter().map(|f| f.code).collect()
    }

    /// The safety property: a framework owns the signature, so KV001 must not
    /// fire even though `*_job` matches the user's name patterns.
    #[test]
    fn framework_owned_signatures_are_exempt_from_the_parameter_contract() {
        let src = "import dlt\n\n@dlt.table\ndef daily_sales_job():\n    return 1\n";
        assert!(!codes(src).contains(&CODE_MISSING_PARAM));

        // Same function without the decorator is still governed.
        let src = "import dlt\n\ndef daily_sales_job():\n    return 1\n";
        assert!(codes(src).contains(&CODE_MISSING_PARAM));
    }

    #[test]
    fn dbt_model_signature_is_exempt() {
        let src = "def model(dbt, session):\n    return session.table(\"raw\")\n";
        assert!(!codes(src).contains(&CODE_MISSING_PARAM));
    }

    #[test]
    fn flink_and_snowpark_udfs_are_exempt() {
        let src = "from pyflink.table import udf\n\n@udf(result_type=\"INT\")\ndef run_score(x):\n    return x\n";
        assert!(!codes(src).contains(&CODE_MISSING_PARAM));

        let src = "from snowflake.snowpark.functions import sproc\n\n@sproc\ndef run_load(session):\n    return 1\n";
        assert!(!codes(src).contains(&CODE_MISSING_PARAM));
    }

    /// Framework rules must not leak into files that do not use the framework.
    #[test]
    fn framework_rules_are_scoped_to_detected_files() {
        // `warehouse` is a Snowpark infra key.
        let with_snowpark =
            "from snowflake.snowpark import Session\ncfg = {\"warehouse\": \"PROD_WH\"}\n";
        assert!(codes(with_snowpark).contains(&CODE_HARDCODED_INFRA));

        // `role` is Snowpark-only and not in the global infra keys.
        let with_snowpark =
            "from snowflake.snowpark import Session\ncfg = {\"role\": \"SYSADMIN\"}\n";
        assert!(codes(with_snowpark).contains(&CODE_HARDCODED_INFRA));
        assert!(!codes("cfg = {\"role\": \"SYSADMIN\"}\n").contains(&CODE_HARDCODED_INFRA));
    }

    fn kv003(contract: Contract, src: &str) -> Vec<Finding> {
        let e = Engine::new(contract).unwrap();
        let a = python::analyze(src);
        e.context(&a)
            .audit("t.py", src, &a)
            .into_iter()
            .filter(|f| f.code == CODE_HARDCODED_INFRA)
            .collect()
    }

    /// The contract's own key patterns wait for a framework by default: in a
    /// file that imports none, `warehouse` is as likely a CLI option as a
    /// deployment target. The opt-out restores 0.9.0's behaviour.
    #[test]
    fn global_key_patterns_wait_for_a_framework() {
        let plain = "warehouse = \"PROD_WH\"\n";
        assert!(kv003(Contract::default(), plain).is_empty());

        let snowflake = "import snowflake.connector\nwarehouse = \"PROD_WH\"\n";
        let f = kv003(Contract::default(), snowflake);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].symbol, "warehouse");

        let opt_out = Contract::from_yaml(
            "version: 1\ninfrastructure:\n  global_key_patterns_require_framework: false\n",
        )
        .unwrap();
        let f = kv003(opt_out, plain);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].symbol, "warehouse");
        assert_eq!(f[0].subject, "key_pattern");
    }

    /// Value patterns are not key patterns: they apply in every Python file.
    /// A `bucket` holding an object-store URI is still reported, by the URI.
    #[test]
    fn value_patterns_apply_without_a_framework() {
        let f = kv003(
            Contract::default(),
            "df.write.parquet(\"s3://acme-prod-orders/\")\n",
        );
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].subject, "object_store_uri");

        let f = kv003(Contract::default(), "bucket = \"s3://acme-prod-orders/\"\n");
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].subject, "object_store_uri");
    }

    /// The opt-out is part of the contract only when it is not the default:
    /// the built-in contract serializes as it did before the field existed,
    /// so its fingerprint - which every repository on the defaults pins -
    /// does not move, and writing the default out changes nothing either.
    #[test]
    fn the_framework_opt_out_moves_the_fingerprint_only_when_set() {
        let default = Contract::default();
        assert_eq!(default.fingerprint(), "a6edcff00199c1cf");
        let yaml = serde_yaml::to_string(&default).unwrap();
        assert!(
            !yaml.contains("global_key_patterns_require_framework"),
            "{yaml}"
        );

        let explicit = Contract::from_yaml(
            "version: 1\ninfrastructure:\n  global_key_patterns_require_framework: true\n",
        )
        .unwrap();
        assert_eq!(explicit.fingerprint(), default.fingerprint());

        let opt_out = Contract::from_yaml(
            "version: 1\ninfrastructure:\n  global_key_patterns_require_framework: false\n",
        )
        .unwrap();
        assert_ne!(opt_out.fingerprint(), default.fingerprint());
    }

    /// A framework's bare decorator exempts its function only when the file
    /// imports it from that framework.
    #[test]
    fn owned_decorators_must_come_from_the_framework() {
        // Imported from dlt: Delta Live Tables calls it. Exempt.
        let dlt = "from dlt import table\n\n@table\ndef run_daily():\n    pass\n";
        assert!(!codes(dlt).contains(&CODE_MISSING_PARAM));

        // Through a module alias. Exempt.
        let alias = "import pyspark.sql.functions as F\n\n@F.pandas_udf(\"long\")\ndef run_scores(s):\n    return s\n";
        assert!(!codes(alias).contains(&CODE_MISSING_PARAM));

        // Flask's `@app.view`, with and without PySpark in the same file.
        for prelude in ["", "import pyspark\n"] {
            let flask = format!(
                "{prelude}from flask import Flask\napp = Flask(__name__)\n\n@app.view\ndef run_daily():\n    pass\n"
            );
            let f = run(&flask);
            assert!(
                f.iter().any(|x| x.code == CODE_MISSING_PARAM),
                "{flask}\n{f:#?}"
            );
        }

        // A locally defined `table` decorator.
        for prelude in ["", "import dlt\n"] {
            let local = format!(
                "{prelude}def table(f):\n    return f\n\n@table\ndef run_daily():\n    pass\n"
            );
            let f = run(&local);
            assert!(
                f.iter().any(|x| x.code == CODE_MISSING_PARAM),
                "{local}\n{f:#?}"
            );
        }
    }

    /// The same rule decides which `@task` the Airflow profile governs.
    #[test]
    fn governed_decorators_must_come_from_the_framework() {
        let e = engine();
        let check = |src: &str| {
            let a = python::analyze(src);
            let ctx = e.context(&a);
            ctx.governing_framework(a.functions.last().unwrap())
        };
        assert_eq!(
            check("from airflow.decorators import task\n@task\ndef extract():\n    pass\n"),
            Some("airflow")
        );
        assert_eq!(
            check("import airflow\nfrom celery import shared_task as task\n@task\ndef extract():\n    pass\n"),
            None
        );
    }

    #[test]
    fn databricks_pat_and_workspace_url() {
        let f = run("import databricks\nTOK = \"dapi1234567890abcdef1234567890abcdef\"\n");
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_SECRET));

        let f = run("import databricks\nurl = \"https://acme.cloud.databricks.com\"\n");
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_INFRA));
    }

    #[test]
    fn polars_object_store_path_is_infra() {
        let f = run("import polars as pl\ndf = pl.read_parquet(\"s3://prod-bucket/events/\")\n");
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_INFRA));
        // Local paths are not environment-specific.
        let f = run("import polars as pl\ndf = pl.read_parquet(\"data/events.parquet\")\n");
        assert!(f.is_empty());
    }

    #[test]
    fn infra_defaults_to_warning_and_secrets_stay_errors() {
        let f = run("import polars as pl\nbucket = \"s3://prod/x\"\n");
        assert!(f.iter().all(|x| !x.severity.is_error()));
        let f = run("DB_PASSWORD = \"s3cr3tvalue\"\n");
        assert!(f.iter().all(|x| x.severity.is_error()));
    }

    #[test]
    fn infra_ignore_marker() {
        let src = "import polars as pl\nbucket = \"s3://prod/x\"  # kovallent:allow-infra\n";
        assert!(run(src).is_empty());
    }

    #[test]
    fn findings_carry_framework_attribution() {
        let f = run("from snowflake.snowpark import Session\ncfg = {\"role\": \"SYSADMIN\"}\n");
        assert_eq!(f[0].framework, Some("snowpark"));
        // A rule from the base contract is not attributed to a framework.
        let f = run("DB_PASSWORD = \"s3cr3tvalue\"\n");
        assert_eq!(f[0].framework, None);
    }

    /// Regression for a mistake made while writing these defaults: `"***"`
    /// as a placeholder pattern matched every value and disabled the rule.
    #[test]
    fn a_match_everything_exemption_or_placeholder_is_rejected() {
        for yaml in [
            "version: 1\nsecrets:\n  placeholder_patterns: [\"***\"]\n",
            "version: 1\nsecrets:\n  exempt_key_patterns: [\"*\"]\n",
            "version: 1\ninfrastructure:\n  exempt_key_patterns: [\"**\"]\n",
        ] {
            let c = Contract::from_yaml(yaml).unwrap();
            let err = Engine::new(c)
                .err()
                .unwrap_or_else(|| panic!("accepted: {yaml}"));
            assert!(err.contains("matches everything"), "{err}");
        }
    }

    /// Names that refer to a credential are exempt from the key rule; value
    /// patterns still catch a real token under them.
    #[test]
    fn exempt_names_skip_the_key_rule_but_not_value_patterns() {
        for name in [
            "secret_name",
            "secret_arn",
            "credentials_path",
            "token_url",
            "api_key_header",
            "password_policy",
            "tokenizer",
            "max_tokens",
            "token_type",
            "self.secret_name",
        ] {
            assert!(
                run(&format!("{name} = \"Xk9vR2mQw7pLz4Ty\"\n")).is_empty(),
                "{name}"
            );
        }
        let f = run("secret_name = \"ghp_0123456789abcdef0123456789abcdef01234\"\n");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].subject, "github_token");
    }

    /// Exemptions win over framework key patterns too.
    #[test]
    fn exemptions_apply_to_framework_patterns() {
        // `*private_key*` is a Snowpark secret key; `private_key_path` names a file.
        let src = "from snowflake.snowpark import Session\nprivate_key_path = \"/keys/rsa.p8\"\n";
        assert!(codes(src).iter().all(|c| *c != CODE_HARDCODED_SECRET));
    }

    /// Function-name, exemption and decorator patterns ignore case, as key
    /// patterns do.
    #[test]
    fn name_patterns_ignore_case() {
        assert!(codes("def Deploy_App(a):\n    pass\n").contains(&CODE_MISSING_PARAM));
        assert!(codes("def RUN_backfill(a):\n    pass\n").contains(&CODE_MISSING_PARAM));
        assert!(codes("@Kovallent.Task\ndef x(a):\n    pass\n").contains(&CODE_MISSING_PARAM));
        // Exemptions too: `test_*` exempts `Test_deploy`.
        assert!(!codes("def Test_deploy(a):\n    pass\n").contains(&CODE_MISSING_PARAM));
    }

    fn kv001_detail(src: &str) -> String {
        run(src)
            .into_iter()
            .find(|f| f.code == CODE_MISSING_PARAM)
            .and_then(|f| f.detail)
            .expect("a KV001 finding")
    }

    /// A KV001 finding names the rule that put the function in scope.
    #[test]
    fn kv001_explains_why_the_function_is_governed() {
        for (src, why) in [
            (
                "def deploy_app(a):\n    pass\n",
                "in scope: name matches applies_to.name_patterns \"deploy*\"",
            ),
            (
                "@kovallent.task\ndef x(a):\n    pass\n",
                "in scope: decorator @kovallent.task matches applies_to.decorators \"kovallent.task\"",
            ),
            // The default contract lists `task` itself, and the contract's
            // own rules are reported before a framework's.
            (
                "from airflow.decorators import task\n\n@task\ndef extract(a):\n    pass\n",
                "in scope: decorator @task matches applies_to.decorators \"task\"",
            ),
        ] {
            let detail = kv001_detail(src);
            assert!(detail.ends_with(why), "{src}\n{detail}");
            assert!(detail.starts_with("expected signature to declare `"));
        }
        let detail_with = |c: Contract, src: &str| {
            let e = Engine::new(c).unwrap();
            let a = python::analyze(src);
            let f = e.context(&a).audit("t.py", src, &a);
            f[0].detail.clone().unwrap()
        };
        let mut c = Contract::default();
        c.applies_to.all_functions = true;
        assert!(detail_with(c, "def helper(a):\n    pass\n")
            .ends_with("in scope: applies_to.all_functions is true"));

        // With no user rule for it, the framework profile is the reason.
        let mut c = Contract::default();
        c.applies_to.decorators.clear();
        let src = "from airflow.decorators import task\n\n@task\ndef extract(a):\n    pass\n";
        assert!(detail_with(c, src).ends_with(
            "in scope: @task is governed by the airflow profile (reported, never auto-fixed)"
        ));
    }

    #[test]
    fn snake_case_spellings() {
        for (key, want) in [
            ("secretName", "secret_name"),
            ("APIKey", "api_key"),
            ("secretARN", "secret_arn"),
            ("self.dbPassword", "self.db_password"),
            ("DB_PASSWORD", "db_password"),
            ("db-password", "db-password"),
            ("oauth2Token", "oauth2_token"),
            ("password", "password"),
        ] {
            assert_eq!(snake_case(key), want, "{key}");
        }
    }

    /// Regression: names were only matched lowercased, so a camelCase
    /// reference name missed its snake_case exemption and a camelCase secret
    /// name missed a snake_case key pattern.
    #[test]
    fn camel_case_names_match_snake_case_patterns() {
        for name in [
            "secretName",
            "tokenUrl",
            "credentialsPath",
            "apiKeyHeader",
            "secretARN",
        ] {
            assert!(
                config("c.json", &format!("{{\"{name}\": \"Xk9vR2mQw7pLz4Ty\"}}")).is_empty(),
                "{name}"
            );
        }
        for name in ["privateKey", "dbPassword", "APIKey", "clientSecret"] {
            assert_eq!(
                run(&format!("{name} = \"Xk9vR2mQw7pLz4Ty\"\n")).len(),
                1,
                "{name}"
            );
        }
        // The finding names the key as written.
        assert_eq!(
            run("privateKey = \"Xk9vR2mQw7pLz4Ty\"\n")[0].symbol,
            "privateKey"
        );
    }

    #[test]
    fn placeholder_shapes_are_not_credentials() {
        for value in [
            "your-api-key-here",
            "YOUR_TOKEN",
            "<token>",
            "{api_key}",
            "replace-me",
            "CHANGE_ME",
            "xxxxxxxx",
            "insert-key",
            "token-goes-here",
        ] {
            assert!(
                run(&format!("API_KEY = \"{value}\"\n")).is_empty(),
                "{value}"
            );
            assert!(
                config(".env", &format!("API_KEY={value}\n")).is_empty(),
                "{value}"
            );
        }
        // A real-looking value under a secret name is still reported.
        assert_eq!(run("API_KEY = \"Xk9vR2mQw7pLz4Ty\"\n").len(), 1);
    }

    #[test]
    fn references_and_split_placeholders_in_python_are_not_credentials() {
        assert!(run("DB_PASSWORD = \"${VAULT_DB_PASSWORD}\"\n").is_empty());
        assert!(run("DB_PASSWORD = \"{{ vault('db') }}\"\n").is_empty());
        assert!(run("DB_PASSWORD = \"chan\" \"geme\"\n").is_empty());
        // ...but a split real value is judged whole.
        assert_eq!(run("DB_PASSWORD = \"Xk9vR2\" \"mQw7pLz4Ty\"\n").len(), 1);
    }

    #[test]
    fn unknown_framework_name_is_rejected() {
        let mut c = Contract::default();
        c.frameworks.enable = vec!["sparkle".into()];
        let err = match Engine::new(c) {
            Err(e) => e,
            Ok(_) => panic!("expected an unknown-framework error"),
        };
        assert!(err.contains("unknown framework 'sparkle'"));
        assert!(err.contains("snowpark"));
    }

    // --- airflow ---------------------------------------------------------

    const DAG_SRC: &str = "from airflow.decorators import dag, task\n\n\
        @dag(dag_id=\"revenue\")\n\
        def daily_revenue_pipeline():\n    \
            @task\n    \
            def extract_orders(bucket):\n        \
                return bucket\n";

    /// Airflow instantiates the DAG function and its parameters become DAG
    /// params, so `@dag` is owned. `@task` is governed by explicit choice.
    #[test]
    fn airflow_dag_is_owned_and_task_is_governed() {
        let f = run(DAG_SRC);
        let missing: Vec<&str> = f
            .iter()
            .filter(|x| x.code == CODE_MISSING_PARAM)
            .map(|x| match &x.kind {
                FindingKind::MissingParameter { function, .. } => function.as_str(),
                _ => unreachable!(),
            })
            .collect();
        // `daily_revenue_pipeline` matches `*_pipeline` but is owned by @dag.
        assert!(!missing.contains(&"daily_revenue_pipeline"));
        assert!(missing.contains(&"extract_orders"));
    }

    /// The profile declares `@task` governed, so it no longer depends on the
    /// user's contract happening to list a decorator called `task`.
    #[test]
    fn airflow_task_is_governed_without_a_matching_user_rule() {
        let mut c = Contract::default();
        c.applies_to.decorators.clear();
        c.applies_to.name_patterns.clear();
        let e = Engine::new(c).unwrap();
        let src = "from airflow.decorators import task\n\n@task\ndef extract_orders(bucket):\n    return bucket\n";
        let a = python::analyze(src);
        let f = e.context(&a).audit("t.py", src, &a);
        assert!(f.iter().any(|x| x.code == CODE_MISSING_PARAM));
        assert_eq!(f[0].framework, Some("airflow"));
    }

    #[test]
    fn airflow_conn_id_is_infrastructure() {
        let f = run("import airflow\nSNOWFLAKE_CONN_ID = \"snowflake_prod\"\n");
        assert!(f.iter().any(|x| x.code == CODE_HARDCODED_INFRA));
        // Not a rule outside Airflow files.
        assert!(run("SNOWFLAKE_CONN_ID = \"snowflake_prod\"\n").is_empty());
    }

    /// `dag_id` is deliberately not an infra key: every DAG has one.
    #[test]
    fn airflow_dag_id_is_not_flagged() {
        let f = run("import airflow\ndag_id = \"daily_revenue\"\n");
        assert!(f.iter().all(|x| x.code != CODE_HARDCODED_INFRA));
    }

    #[test]
    fn airflow_variable_get_is_the_correct_pattern() {
        let src = "import airflow\nfrom airflow.models import Variable\napi_key = Variable.get(\"orders_api_key\")\n";
        assert!(run(src).is_empty());
    }

    #[test]
    fn user_exemptions_still_beat_framework_governed_decorators() {
        let src =
            "from airflow.decorators import task\n\n@task\ndef _internal_step(x):\n    return x\n";
        assert!(run(src).iter().all(|x| x.code != CODE_MISSING_PARAM));
    }

    #[test]
    fn frameworks_can_be_disabled() {
        let mut c = Contract::default();
        c.frameworks.disable = vec!["databricks".into()];
        let e = Engine::new(c).unwrap();
        let src = "import dlt\n\n@dlt.table\ndef daily_sales_job():\n    return 1\n";
        let a = python::analyze(src);
        // With the profile off, nothing owns the signature, so KV001 applies.
        assert!(e
            .context(&a)
            .audit("t.py", src, &a)
            .iter()
            .any(|f| f.code == CODE_MISSING_PARAM));
    }

    // --- YAML config scanning -------------------------------------------

    fn yaml(name: &str, src: &str) -> Vec<Finding> {
        engine().audit_yaml(name, src)
    }

    #[test]
    fn dbt_profiles_plaintext_password() {
        let src =
            "acme:\n  outputs:\n    prod:\n      type: snowflake\n      password: s3cr3t-pw\n";
        let f = yaml("profiles.yml", src);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].code, CODE_HARDCODED_SECRET);
        assert_eq!(f[0].line, 5);
        assert!(!f[0].detail.as_ref().unwrap().contains("s3cr3t-pw"));
    }

    #[test]
    fn dbt_env_var_templating_is_the_correct_pattern() {
        let src =
            "acme:\n  outputs:\n    prod:\n      password: \"{{ env_var('DBT_PASSWORD') }}\"\n";
        assert!(yaml("profiles.yml", src).is_empty());
    }

    /// Regression: any value containing `{{` was skipped, so a hardcoded
    /// fallback inside the template passed. The fallback is as committed as a
    /// plain value; a placeholder fallback is still fine.
    #[test]
    fn a_literal_inside_jinja_is_still_hardcoded() {
        let profile =
            |value: &str| format!("acme:\n  outputs:\n    prod:\n      password: {value}\n");
        let hardcoded = profile("\"{{ env_var('DBT_PASSWORD', 's3cr3t-pw') }}\"");
        assert_eq!(yaml("profiles.yml", &hardcoded).len(), 1);
        let placeholder = profile("\"{{ env_var('DBT_PASSWORD', 'changeme') }}\"");
        assert!(yaml("profiles.yml", &placeholder).is_empty());
        // A broken template holds no credential.
        assert!(yaml("profiles.yml", &profile("\"env_var('DBT_PASSWORD') }}\"")).is_empty());
        // The same rule applies to a template in a Python string.
        assert_eq!(
            run("DB_PASSWORD = \"{{ env_var('DB_PASSWORD', 's3cr3t-pw') }}\"\n").len(),
            1
        );
    }

    /// A credential after a syntax error is still reported, and says it was
    /// read from a line that does not parse.
    #[test]
    fn a_credential_after_a_syntax_error_is_reported() {
        let f = run("import os\n\ndef model(dbt, session)\n    dbt.config(materialized=\"table\")\n    orders = dbt.ref(\"orders\")\n    return orders\n\ndef run_backfill(days):\n    return days\n\npassword = \"s3cr3t-1234\"\n");
        let hit = f.iter().find(|f| f.symbol == "password").expect("reported");
        assert_eq!(hit.line, 11);
        assert!(hit.detail.as_deref().unwrap().contains("does not parse"));
    }

    /// A per-target config file is where environment-specific values belong,
    /// so KV003 must not fire on YAML - only credentials do.
    #[test]
    fn yaml_reports_credentials_but_not_infrastructure() {
        let src =
            "acme:\n  outputs:\n    prod:\n      warehouse: PROD_WH\n      password: s3cr3t-pw\n";
        let f = yaml("profiles.yml", src);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].code, CODE_HARDCODED_SECRET);
    }

    /// Each of these used to pass unexamined.
    #[test]
    fn yaml_credential_forms_that_used_to_slip_through() {
        for src in [
            "password: &pw s3cr3t-prod-pw\n",
            "password: !!str s3cr3t-prod-pw\n",
            "aws_key: AKIAIOSFODNN7EXAMPLE\n",
            "env:\n  GH: ghp_0123456789abcdef0123456789abcdef01234\n",
            "tokens:\n  - ghp_0123456789abcdef0123456789abcdef01234\n",
            "creds: {gh: ghp_0123456789abcdef0123456789abcdef01234}\n",
            "private_key: |\n  -----BEGIN RSA PRIVATE KEY-----\n  MIIabc\n",
        ] {
            let f = yaml("ci.yml", src);
            assert_eq!(f.len(), 1, "{src}: {f:#?}");
            assert_eq!(f[0].code, CODE_HARDCODED_SECRET);
            assert!(!f[0].detail.as_deref().unwrap_or("").contains("0123456789"));
        }
    }

    #[test]
    fn yaml_key_and_value_rules_report_one_line_once() {
        let f = yaml(
            "ci.yml",
            "github_token: ghp_0123456789abcdef0123456789abcdef01234\n",
        );
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].subject, "key_pattern");
    }

    #[test]
    fn yaml_marker_only_counts_in_a_comment() {
        assert_eq!(
            yaml("ci.yml", "password: \"x-kovallent:allow-secret\"\n").len(),
            1
        );
        assert!(yaml(
            "ci.yml",
            "GH: ghp_0123456789abcdef0123456789abcdef01234  # kovallent:allow-secret\n"
        )
        .is_empty());
    }

    #[test]
    fn yaml_aliases_and_application_tags_are_not_reported() {
        assert!(yaml("ci.yml", "password: *pw\n").is_empty());
        assert!(yaml(
            "ci.yml",
            "password: !vault |\n  $ANSIBLE_VAULT;1.1;AES256\n"
        )
        .is_empty());
    }

    // --- GitHub Actions workflow permissions -----------------------------

    /// The workflow `docs/ci.md` documents, exactly as kovallent/gate-test ran
    /// it in a2f6b46 with `id-token: write` uncommented. It failed its own gate:
    /// KV002 on `id-token`, exit 1.
    const GATE_TEST_WORKFLOW: &str = include_str!("../tests/fixtures/gate-test-kovallent.yml");

    /// `ghp_` and 36 alphanumerics: what the `github_token` value pattern finds.
    fn ghp() -> String {
        format!("ghp_{}", &"a1B2c3D4e5".repeat(4)[..36])
    }

    fn kv002(findings: &[Finding]) -> Vec<(usize, String, String)> {
        findings
            .iter()
            .filter(|f| f.code == CODE_HARDCODED_SECRET)
            .map(|f| (f.line, f.symbol.clone(), f.subject.clone()))
            .collect()
    }

    #[test]
    fn the_documented_workflow_passes_its_own_gate() {
        assert_eq!(
            kv002(&yaml(".github/workflows/kovallent.yml", GATE_TEST_WORKFLOW)),
            []
        );
        // The same file as a non-workflow is still judged: `id-token: write`.
        assert_eq!(
            kv002(&yaml("config/kovallent.yml", GATE_TEST_WORKFLOW)),
            [(11, "id-token".into(), "key_pattern".into())]
        );
    }

    #[test]
    fn job_level_permissions_are_not_credentials() {
        let src = "\
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    permissions:
      id-token: write
      checks: write
    steps:
      - uses: actions/checkout@v4
";
        assert_eq!(kv002(&yaml(".github/workflows/ci.yaml", src)), []);
    }

    /// A token pasted under `permissions` is still reported. The key rule
    /// runs first and a line is reported once, so `id-token: ghp_…` is reported
    /// by the key rule (not one of the three values); `contents: ghp_…`, whose
    /// key no key pattern matches, shows the value pattern still applies
    /// there.
    #[test]
    fn a_credential_under_workflow_permissions_is_still_reported() {
        let token = ghp();
        let path = ".github/workflows/ci.yml";
        assert_eq!(
            kv002(&yaml(path, &format!("permissions:\n  id-token: {token}\n"))),
            [(2, "id-token".into(), "key_pattern".into())]
        );
        let by_value = yaml(path, &format!("permissions:\n  contents: {token}\n"));
        assert_eq!(by_value.len(), 1);
        assert_eq!(by_value[0].line, 2);
        assert_eq!(by_value[0].subject, "github_token");
        assert_eq!(
            kv002(&yaml(path, "permissions:\n  id-token: hunter2hunter2\n")),
            [(2, "id-token".into(), "key_pattern".into())]
        );
        assert_eq!(
            kv002(&yaml(
                path,
                "jobs:\n  b:\n    permissions:\n      id-token: hunter2hunter2\n"
            )),
            [(4, "id-token".into(), "key_pattern".into())]
        );
    }

    #[test]
    fn permissions_outside_a_workflow_are_judged_as_before() {
        let src = "permissions:\n  id-token: write\n";
        for path in [
            "config/app.yml",
            "profiles.yml",
            ".github/workflows/nested/ci.yml",
        ] {
            assert_eq!(
                kv002(&yaml(path, src)),
                [(2, "id-token".into(), "key_pattern".into())],
                "{path}"
            );
        }
        // In a workflow, only workflow- and job-level `permissions` count.
        assert_eq!(
            kv002(&yaml(
                ".github/workflows/ci.yml",
                "jobs:\n  b:\n    steps:\n      - uses: x\n        with:\n          permissions:\n            id-token: write\n"
            )),
            [(7, "id-token".into(), "key_pattern".into())]
        );
    }

    // --- other config files and notebooks --------------------------------

    fn config(name: &str, src: &str) -> Vec<Finding> {
        let kind = ConfigKind::of(Path::new(name)).expect("a config file name");
        engine().audit_config(name, src, kind, None, false)
    }

    #[test]
    fn credentials_in_each_config_format() {
        for (name, src, line) in [
            (".env", "HOST=db\nDB_PASSWORD=s3cr3t-prod-pw\n", 2),
            ("airflow.cfg", "[core]\nfernet_key = s3cr3t-prod-pw\n", 2),
            ("secrets.toml", "[db]\npassword = \"s3cr3t-prod-pw\"\n", 2),
            ("creds.json", "{\n  \"api_key\": \"s3cr3t-prod-pw\"\n}\n", 2),
        ] {
            let f = config(name, src);
            assert_eq!(f.len(), 1, "{name}: {f:#?}");
            assert_eq!(
                (f[0].code, f[0].line),
                (CODE_HARDCODED_SECRET, line),
                "{name}"
            );
            assert!(!f[0].detail.as_deref().unwrap().contains("s3cr3t-prod-pw"));
        }
    }

    #[test]
    fn config_value_patterns_cover_lines_the_key_rule_cannot_read() {
        // A connection string under an innocuous key, and a token in a JSON array.
        assert_eq!(
            config(
                "alembic.ini",
                "sqlalchemy.url = postgresql://u:hunter2@db/x\n"
            )
            .len(),
            1
        );
        assert_eq!(
            config(
                "c.json",
                "{\"tokens\": [\"ghp_0123456789abcdef0123456789abcdef01234\"]}"
            )
            .len(),
            1
        );
    }

    #[test]
    fn config_templating_markers_and_placeholders() {
        assert!(config(".env", "DB_PASSWORD=${VAULT_DB_PASSWORD}\n").is_empty());
        assert!(config("airflow.cfg", "[x]\npassword = %(base_pw)s\n").is_empty());
        assert!(config(
            ".env",
            "DB_PASSWORD=s3cr3t-prod-pw  # kovallent:allow-secret\n"
        )
        .is_empty());
        assert!(config(".env", "DB_PASSWORD=changeme\n").is_empty());
        // A marker inside the value is data, not a suppression.
        assert_eq!(
            config(".env", "DB_PASSWORD=\"kovallent:allow-secret\"\n").len(),
            1
        );
    }

    /// `.env.example` exists to hold placeholders: the name rule is off, but a
    /// real credential pasted into one is still caught.
    #[test]
    fn env_templates_get_value_patterns_only() {
        assert!(config(
            ".env.example",
            "API_KEY=your-api-key-here\nDB_PASSWORD=replace-me\n"
        )
        .is_empty());
        let f = config(
            ".env.example",
            "GH_TOKEN=ghp_0123456789abcdef0123456789abcdef01234\n",
        );
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].subject, "github_token");
    }

    /// The layout Jupyter writes, with a credential in a code cell and a
    /// different one printed into a saved output.
    const NOTEBOOK: &str = r##"{
 "cells": [
  {
   "cell_type": "code",
   "execution_count": 1,
   "metadata": {},
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": [
      "token ghp_0123456789abcdef0123456789abcdef01234\n"
     ]
    }
   ],
   "source": [
    "import os\n",
    "DB_PASSWORD = \"s3cr3t-prod-pw\"\n",
    "SAFE = \"abcd1234efgh\"  # kovallent:allow-secret"
   ]
  }
 ],
 "metadata": {},
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

    #[test]
    fn notebook_code_cells_and_outputs_are_both_scanned() {
        let (f, error) = engine().audit_notebook("nb.ipynb", NOTEBOOK);
        assert!(error.is_none());
        let got: Vec<(usize, &str)> = f.iter().map(|x| (x.line, x.subject.as_str())).collect();
        // Output line 12 by value pattern; code line 18 by the Python key rule,
        // at the notebook's own line number.
        assert_eq!(
            got,
            vec![(12, "github_token"), (18, "key_pattern")],
            "{f:#?}"
        );
        assert!(f[1].detail.as_deref().unwrap().starts_with("cell 1:"));
    }

    /// The Python pass owns code lines, ignore markers included: the raw pass
    /// must not re-report the line the marker suppressed.
    #[test]
    fn notebook_ignore_marker_holds_across_both_passes() {
        let (f, _) = engine().audit_notebook("nb.ipynb", NOTEBOOK);
        assert!(f.iter().all(|x| x.line != 19), "{f:#?}");
    }

    #[test]
    fn unreadable_notebook_still_gets_value_patterns() {
        let raw = "{ broken json ghp_0123456789abcdef0123456789abcdef01234";
        let (f, error) = engine().audit_notebook("nb.ipynb", raw);
        assert!(error.is_some());
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn notebook_cells_see_framework_imports_from_earlier_cells() {
        let raw = r#"{"cells":[
{"cell_type":"code","source":["import databricks"]},
{"cell_type":"code","source":["TOK = \"dapi1234567890abcdef1234567890abcdef\""]}
]}"#;
        let (f, _) = engine().audit_notebook("nb.ipynb", raw);
        assert!(f.iter().any(|x| x.subject == "databricks_pat"), "{f:#?}");
    }

    #[test]
    fn yaml_allow_marker_and_placeholders() {
        assert!(yaml(
            "profiles.yml",
            "password: hunter2  # kovallent:allow-secret\n"
        )
        .is_empty());
        assert!(yaml("profiles.yml", "password: changeme\n").is_empty());
    }

    // --- KV004: naming convention --------------------------------------------

    /// A contract with one naming rule, as YAML, so the tests read like the
    /// contracts users write.
    fn naming(rule: &str) -> Contract {
        Contract::from_yaml(&format!("version: 1\nnaming:\n  rules:\n{rule}")).unwrap()
    }

    const SNAKE: &str = "    - name: pipeline_functions\n      pattern: '^[a-z][a-z0-9_]*$'\n      message: pipeline entrypoints use snake_case\n";

    fn kv004(contract: Contract, src: &str) -> Vec<Finding> {
        let e = Engine::new(contract).unwrap();
        let a = python::analyze(src);
        e.context(&a)
            .audit("t.py", src, &a)
            .into_iter()
            .filter(|f| f.code == CODE_NAMING)
            .collect()
    }

    const TASKS: &str = "@task\ndef load_orders(target_environment: str = \"dev\", dry_run: bool = False):\n    pass\n\n@task\ndef LoadOrders(target_environment: str = \"dev\", dry_run: bool = False):\n    pass\n";

    #[test]
    fn the_default_contract_has_no_naming_rules() {
        assert!(Contract::default().naming.rules.is_empty());
        assert!(kv004(Contract::default(), TASKS).is_empty());
    }

    /// `LoadOrders` breaks the rule and `load_orders` keeps it. The finding
    /// is shaped like every other: the function as `symbol`, the rule as
    /// `subject`, the pattern and message as `detail`, and the usual
    /// fingerprint formula. No `framework`, and no `report_only`, which is
    /// KV001's alone.
    #[test]
    fn a_naming_rule_rejects_load_orders_and_accepts_load_orders() {
        let f = kv004(naming(SNAKE), TASKS);
        assert_eq!(f.len(), 1, "{f:#?}");
        let f = &f[0];
        assert_eq!(
            (f.symbol.as_str(), f.subject.as_str()),
            ("LoadOrders", "pipeline_functions")
        );
        assert_eq!(f.line, 6);
        assert_eq!(f.severity, Severity::Warning);
        assert_eq!(
            f.message,
            "`LoadOrders` does not match naming rule `pipeline_functions`"
        );
        assert_eq!(
            f.detail.as_deref(),
            Some("name must match `^[a-z][a-z0-9_]*$`: pipeline entrypoints use snake_case")
        );
        assert_eq!(
            f.fingerprint,
            finding_fingerprint("t.py", "KV004", "LoadOrders", "pipeline_functions")
        );
        assert_eq!(f.framework, None);
        assert_eq!(f.report_only, None);
        assert!(matches!(
            &f.kind,
            FindingKind::NamingConvention { function, rule }
                if function == "LoadOrders" && rule == "pipeline_functions"
        ));
    }

    /// The pattern is matched against the whole name, anchored or not.
    #[test]
    fn a_naming_pattern_must_match_the_whole_name() {
        let rule = "    - name: snake\n      pattern: '[a-z_]+'\n";
        let f = kv004(naming(rule), TASKS);
        assert_eq!(
            f.iter().map(|f| f.symbol.as_str()).collect::<Vec<_>>(),
            ["LoadOrders"]
        );
    }

    /// `exempt_name_patterns` wins under either scope, so `_private` and
    /// `test_*` are never checked, even by `all_functions`.
    #[test]
    fn an_exempt_name_is_never_checked() {
        let src = "def _LoadOrders():\n    pass\n\ndef test_LoadOrders():\n    pass\n\n@task\ndef _Private(target_environment: str = \"dev\", dry_run: bool = False):\n    pass\n";
        for scope in ["in_scope", "all_functions"] {
            let rule = format!("{SNAKE}      applies_to: {scope}\n");
            assert!(kv004(naming(&rule), src).is_empty(), "{scope}");
        }
    }

    /// `in_scope` checks governed and framework-exempt functions and skips
    /// the rest; `all_functions` checks every definition.
    #[test]
    fn in_scope_skips_ungoverned_functions_and_all_functions_does_not() {
        let src = "def HelperFn():\n    pass\n";
        assert!(kv004(naming(SNAKE), src).is_empty());
        let all = format!("{SNAKE}      applies_to: all_functions\n");
        assert_eq!(kv004(naming(&all), src).len(), 1);
    }

    /// A framework owns a signature, not a name: dbt's `model()` is
    /// framework-exempt from KV001 and still checked by an `in_scope` rule.
    #[test]
    fn a_dbt_model_is_checked_under_in_scope() {
        let src = "def model(dbt, session):\n    return session.table(\"raw\")\n";
        let e = engine();
        let a = python::analyze(src);
        assert_eq!(
            e.context(&a).classify(&a.functions[0]),
            ScopeDecision::ExemptFramework
        );
        let verb_first = "    - name: verb_first\n      pattern: '^(load|run)_[a-z_]+$'\n";
        let f = kv004(naming(verb_first), src);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!((f[0].symbol.as_str(), f[0].framework), ("model", None));
    }

    /// Every rule a function breaks is its own finding, with its own
    /// fingerprint, and `naming.severity` sets the severity of each.
    #[test]
    fn each_broken_rule_is_a_finding_at_the_sections_severity() {
        let c = Contract::from_yaml(&format!(
            "version: 1\nnaming:\n  severity: error\n  rules:\n{SNAKE}    - name: short\n      pattern: '^.{{1,12}}$'\n"
        ))
        .unwrap();
        let f = kv004(c, TASKS);
        assert_eq!(
            f.iter()
                .map(|f| (f.subject.as_str(), f.severity))
                .collect::<Vec<_>>(),
            [("pipeline_functions", Severity::Error)]
        );
        let long = "@task\ndef LoadAllTheOrders(target_environment: str = \"dev\", dry_run: bool = False):\n    pass\n";
        let c = Contract::from_yaml(&format!(
            "version: 1\nnaming:\n  rules:\n{SNAKE}    - name: short\n      pattern: '^.{{1,12}}$'\n"
        ))
        .unwrap();
        let f = kv004(c, long);
        assert_eq!(f.len(), 2);
        assert_ne!(f[0].fingerprint, f[1].fingerprint);
    }

    /// KV004 changes nothing in the scope block: naming rules don't move a
    /// function in or out of scope.
    #[test]
    fn naming_rules_leave_the_scope_block_alone() {
        let a = python::analyze(TASKS);
        let without = engine().context(&a).scope(&a);
        let with = Engine::new(naming(SNAKE)).unwrap();
        let with = with.context(&a).scope(&a);
        assert_eq!(format!("{without:?}"), format!("{with:?}"));
    }

    /// The fingerprint leaves out the line, so moving the function keeps it.
    #[test]
    fn a_kv004_fingerprint_survives_a_line_shift() {
        let before = kv004(naming(SNAKE), TASKS);
        let after = kv004(naming(SNAKE), &format!("import os\n\n\n{TASKS}"));
        assert_ne!(before[0].line, after[0].line);
        assert_eq!(before[0].fingerprint, after[0].fingerprint);
    }

    // --- KV003 in Databricks asset bundles -----------------------------------

    fn bundle_kv003(contract: Contract, src: &str) -> Vec<Finding> {
        Engine::new(contract)
            .unwrap()
            .audit_config("resources/jobs.yml", src, ConfigKind::Yaml, None, true)
            .into_iter()
            .filter(|f| f.code == CODE_HARDCODED_INFRA)
            .collect()
    }

    fn symbols(findings: &[Finding]) -> Vec<(&str, &str)> {
        findings
            .iter()
            .map(|f| (f.symbol.as_str(), f.subject.as_str()))
            .collect()
    }

    const JOBS: &str = "resources:\n  jobs:\n    nightly:\n      tasks:\n        - task_key: load\n          existing_cluster_id: 0923-164208-prdclstr\n          parameters:\n            - s3://prod-orders/raw/\n";

    /// Outside `targets:` and `variables:`, a key or value rule reports the
    /// scalar, by its dotted path; under them, and as a substitution, it is a
    /// declared per-target value.
    #[test]
    fn bundle_scalars_are_pinned_outside_targets_and_variables() {
        let src = format!(
            "{JOBS}targets:\n  dev:\n    resources:\n      jobs:\n        nightly:\n          tasks:\n            - existing_cluster_id: 0101-000000-devclstr\n              warehouse_bucket: s3://dev-orders/\nvariables:\n  landing:\n    default: s3://prod-landing/\n  warehouse_id:\n    lookup:\n      warehouse: Prod SQL\nother:\n  warehouse_id: ${{var.warehouse_id}}\n  bucket: s3://${{bundle.target}}-orders/\n"
        );
        let f = bundle_kv003(Contract::default(), &src);
        assert_eq!(
            symbols(&f),
            [
                (
                    "resources.jobs.nightly.tasks[0].existing_cluster_id",
                    "key_pattern"
                ),
                (
                    "resources.jobs.nightly.tasks[0].parameters[0]",
                    "object_store_uri"
                ),
            ]
        );
        assert!(f.iter().all(|f| f.severity == Severity::Warning));
        assert_eq!(f[0].framework, None);
        assert!(matches!(
            &f[0].kind,
            FindingKind::HardcodedInfrastructure { detector, key: Some(k) }
                if detector == "key_pattern" && k == "existing_cluster_id"
        ));
        assert_eq!(
            f[1].fingerprint,
            finding_fingerprint(
                "resources/jobs.yml",
                "KV003",
                "resources.jobs.nightly.tasks[0].parameters[0]",
                "object_store_uri"
            )
        );
    }

    /// `allow_values`, `exempt_key_patterns` and `min_value_length` filter
    /// the key rule, and the ignore marker silences either rule, as in Python.
    #[test]
    fn bundle_filters_apply_as_they_do_for_python() {
        let src = "jobs:\n  catalog: main\n  cluster_id_column: abc123\n  cluster_id: ab\n  warehouse_id: 4b9f1e2d7c3a5e60  # kovallent:allow-infra\n  path: s3://prod-orders/ # kovallent:allow-infra\n";
        assert_eq!(symbols(&bundle_kv003(Contract::default(), src)), []);
        let c = Contract::from_yaml("version: 1\ninfrastructure:\n  exempt_key_patterns: []\n  allow_values: []\n  min_value_length: 1\n  ignore_marker: ''\n").unwrap();
        assert_eq!(bundle_kv003(c, src).len(), 5);
    }

    /// The databricks profile's infrastructure keys apply in a bundle file,
    /// unless the contract turns the profile off.
    #[test]
    fn bundle_files_use_the_databricks_profile_keys() {
        let src = "jobs:\n  instance_pool_id: 0101-pool-abcdef\n";
        let f = bundle_kv003(Contract::default(), src);
        assert_eq!(symbols(&f), [("jobs.instance_pool_id", "key_pattern")]);
        assert_eq!(f[0].framework, Some("databricks"));
        let off =
            Contract::from_yaml("version: 1\nframeworks:\n  disable: [databricks]\n").unwrap();
        assert!(bundle_kv003(off, src).is_empty());
    }

    /// A value already reported as a credential is reported once, as the
    /// credential.
    #[test]
    fn a_bundle_credential_is_not_also_kv003() {
        let src = "jobs:\n  catalog_password: s3cr3t-value-1234\n";
        let all = Engine::new(Contract::default()).unwrap().audit_config(
            "databricks.yml",
            src,
            ConfigKind::Yaml,
            None,
            true,
        );
        assert_eq!(
            all.iter().map(|f| f.code).collect::<Vec<_>>(),
            [CODE_HARDCODED_SECRET]
        );
    }

    /// The fingerprint follows the dotted path, not the line: moving a job
    /// keeps it, and two `cluster_id`s in different jobs stay apart.
    #[test]
    fn a_bundle_fingerprint_survives_a_line_shift() {
        let before = bundle_kv003(Contract::default(), JOBS);
        let after = bundle_kv003(Contract::default(), &format!("# moved\n\n{JOBS}"));
        assert_ne!(before[0].line, after[0].line);
        assert_eq!(before[0].fingerprint, after[0].fingerprint);
        let two =
            "a:\n  cluster_id: 0923-164208-prdclstr\nb:\n  cluster_id: 0923-164208-prdclstr\n";
        let f = bundle_kv003(Contract::default(), two);
        assert_eq!(f.len(), 2);
        assert_ne!(f[0].fingerprint, f[1].fingerprint);
    }

    /// `bundle_files: false`, or KV003 turned off, leaves a bundle file
    /// credentials-only; a file that is not a bundle file never gets KV003.
    #[test]
    fn bundle_kv003_has_its_switches() {
        for yaml in [
            "version: 1\ninfrastructure:\n  bundle_files: false\n",
            "version: 1\ninfrastructure:\n  enabled: false\n",
        ] {
            let c = Contract::from_yaml(yaml).unwrap();
            assert!(!Engine::new(c.clone()).unwrap().checks_bundles(), "{yaml}");
            assert!(bundle_kv003(c, JOBS).is_empty(), "{yaml}");
        }
        let not_bundle = engine().audit_config("jobs.yml", JOBS, ConfigKind::Yaml, None, false);
        assert!(not_bundle.is_empty(), "{not_bundle:#?}");
    }

    // --- detector set 2 -------------------------------------------------

    /// Credential-shaped values, assembled at run time so the repository
    /// never holds one whole.
    fn fill(alphabet: &str, n: usize) -> String {
        alphabet.chars().cycle().take(n).collect()
    }
    /// 86 base64 characters and `==`: a 512-bit key.
    fn azure_key() -> String {
        format!("{}==", fill("R7c2Kq9Lm4Xv8Bn1Zt6Wy3Hs5Jd0Pf+/", 86))
    }
    fn azure_connection(key: &str) -> String {
        format!(
            "DefaultEndpointsProtocol=https;AccountName=acmeprodlake;AccountKey={key};\
             EndpointSuffix=core.windows.net"
        )
    }
    fn databricks_pat() -> String {
        format!("dapi{}", "7c2a9f4e8b1d6a3c5e0f7c2a9f4e8b1d")
    }
    /// `SG.`, 22 and 43 characters; ending in `-`, which `\b` can't follow.
    fn sendgrid_key() -> String {
        format!(
            "SG.{}.{}-",
            fill("R7c2Kq9Lm4Xv-8Bn1_Zt6W", 22),
            fill("Hs5Jd0Pf_R7c2Kq9Lm4Xv8Bn1Zt6Wy3", 42)
        )
    }

    fn engine_with(detectors: u32) -> Engine {
        let yaml = format!("version: 1\nsecrets:\n  detectors: {detectors}\n");
        Engine::new(Contract::from_yaml(&yaml).unwrap()).unwrap()
    }

    /// `(detector, line)` of each KV002 finding on Python `src`.
    fn kv002_py(e: &Engine, src: &str) -> Vec<(String, usize)> {
        let a = python::analyze(src);
        e.context(&a)
            .audit("t.py", src, &a)
            .into_iter()
            .filter(|f| f.code == CODE_HARDCODED_SECRET)
            .map(|f| match f.kind {
                FindingKind::HardcodedSecret { detector, .. } => (detector, f.line),
                _ => unreachable!(),
            })
            .collect()
    }

    fn kv002_cfg(e: &Engine, name: &str, src: &str, kind: ConfigKind) -> Vec<(String, usize)> {
        e.audit_config(name, src, kind, None, false)
            .into_iter()
            .filter(|f| f.code == CODE_HARDCODED_SECRET)
            .map(|f| match f.kind {
                FindingKind::HardcodedSecret { detector, .. } => (detector, f.line),
                _ => unreachable!(),
            })
            .collect()
    }

    fn one(detector: &str, line: usize) -> Vec<(String, usize)> {
        vec![(detector.to_string(), line)]
    }

    /// Under names no key rule matches, so only the value patterns can fire.
    fn positives() -> String {
        format!(
            "conn = \"{}\"\nhost_auth = \"{}\"\nmail_cfg = \"{}\"\n",
            azure_connection(&azure_key()),
            databricks_pat(),
            sendgrid_key()
        )
    }

    #[test]
    fn detector_set_1_adds_none_of_the_three() {
        assert!(kv002_py(&engine(), &positives()).is_empty());
        assert!(kv002_py(&engine_with(1), &positives()).is_empty());
    }

    #[test]
    fn detector_set_2_finds_each_shape_under_any_name() {
        assert_eq!(
            kv002_py(&engine_with(2), &positives()),
            vec![
                ("azure_storage_key".to_string(), 1),
                ("databricks_pat".to_string(), 2),
                ("sendgrid_api_key".to_string(), 3)
            ]
        );
        // Config files and .env, where connection strings usually live.
        let e = engine_with(2);
        let json = format!(
            "{{\n  \"ConnectionStrings\": {{\n    \"Lake\": \"{}\"\n  }}\n}}\n",
            azure_connection(&azure_key())
        );
        assert_eq!(
            kv002_cfg(&e, "appsettings.json", &json, ConfigKind::Json),
            one("azure_storage_key", 3)
        );
        let env = format!(
            "DATABRICKS_HOST_AUTH={}-2\nMAIL={}\n",
            databricks_pat(),
            sendgrid_key()
        );
        assert_eq!(
            kv002_cfg(&e, ".env", &env, ConfigKind::Env),
            vec![
                ("databricks_pat".to_string(), 1),
                ("sendgrid_api_key".to_string(), 2)
            ]
        );
        // A connection string written over lines, as the docs print some.
        let spread = format!(
            "conn = (\"AccountName=acmeprodlake;\"\n        \" AccountKey={}\")\n",
            azure_key()
        );
        assert_eq!(kv002_py(&e, &spread), one("azure_storage_key", 1));
    }

    #[test]
    fn detector_set_2_stays_silent_on_near_misses() {
        let e = engine_with(2);
        let key = azure_key();
        let near = [
            // An 88-character base64 blob outside a connection string.
            format!("blob = \"{key}\"\n"),
            // `AccountKey=` without the connection string around it.
            format!("cfg = \"AccountKey={key}\"\n"),
            // An 87-character value, not a 512-bit key.
            format!("conn = \"{}\"\n", azure_connection(&key[1..])),
            // `dapi` and 31 hex characters; and 33.
            format!("t = \"dapi{}\"\n", &databricks_pat()[4..35]),
            format!("t = \"{}a\"\n", databricks_pat()),
            // `SG.` with the wrong segment lengths.
            format!("k = \"SG.{}.{}\"\n", "a".repeat(21), "b".repeat(43)),
            format!("k = \"SG.{}.{}\"\n", "a".repeat(22), "b".repeat(42)),
            format!("k = \"SG.{}.{}\"\n", "a".repeat(22), "b".repeat(44)),
            // Each provider's documented placeholders.
            "conn = \"DefaultEndpointsProtocol=https;AccountName=myAccountName;AccountKey=myAccountKey\"\n"
                .to_string(),
            "conn = \"DefaultEndpointsProtocol=https;AccountName=storagesample;AccountKey=<account-key>\"\n"
                .to_string(),
            format!(
                "conn = \"DefaultEndpointsProtocol=http;AccountName=devstoreaccount1;AccountKey={};\"\n",
                concat!(
                    "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq",
                    "/K1SZFPTOtr/KBHBeksoGMGw=="
                )
            ),
            format!("t = \"{}\"\n", concat!("dapi", "12345678901234567890123456789012")),
            "k = \"SG.xxxxxxxx.yyyyyyyy\"\n".to_string(),
            "k = \"<<YOUR_API_KEY>>\"\n".to_string(),
        ];
        for src in &near {
            assert_eq!(kv002_py(&e, src), vec![], "{src}");
        }
    }

    /// The documented Databricks example is silent under set 2 even in a file
    /// the databricks profile applies to, whose own pattern also matches it.
    #[test]
    fn a_documented_example_is_silent_whichever_pattern_finds_it() {
        let src = format!(
            "from pyspark.sql import SparkSession\nhost_auth = \"{}\"\n",
            concat!("dapi", "12345678901234567890123456789012")
        );
        assert_eq!(kv002_py(&engine_with(2), &src), vec![]);
        // Set 1 is unchanged: the profile's pattern reports it, as before.
        assert_eq!(kv002_py(&engine_with(1), &src), one("databricks_pat", 2));
    }

    /// Redaction is the same as for every value pattern: two characters and
    /// a length, never the value.
    #[test]
    fn set_2_matches_are_redacted() {
        let e = engine_with(2);
        let src = positives();
        let a = python::analyze(&src);
        let found = e.context(&a).audit("t.py", &src, &a);
        let details: Vec<String> = found.iter().map(|f| f.detail.clone().unwrap()).collect();
        assert_eq!(
            details,
            [
                "matched \"Ac…\" (<redacted>, 124 chars)",
                "matched \"da…\" (<redacted>, 36 chars)",
                "matched \"SG…\" (<redacted>, 70 chars)"
            ]
        );
        let all = format!("{found:?}");
        for secret in [azure_key(), databricks_pat(), sendgrid_key()] {
            assert!(!all.contains(&secret[2..]), "a matched value leaked");
        }
    }

    /// A contract's own pattern of the same name replaces the built-in one.
    #[test]
    fn a_contract_pattern_of_the_same_name_wins() {
        let yaml = "version: 1\nsecrets:\n  detectors: 2\n  value_patterns:\n    - name: databricks_pat\n      regex: 'dapi_never'\n";
        let e = Engine::new(Contract::from_yaml(yaml).unwrap()).unwrap();
        assert_eq!(
            kv002_py(&e, &format!("t = \"{}\"\n", databricks_pat())),
            vec![]
        );
        assert_eq!(
            e.secret_values
                .iter()
                .filter(|(n, _)| n == "databricks_pat")
                .count(),
            1
        );
    }

    #[test]
    fn secrets_disabled_disables_set_2_too() {
        let yaml = "version: 1\nsecrets:\n  enabled: false\n  detectors: 2\n";
        let e = Engine::new(Contract::from_yaml(yaml).unwrap()).unwrap();
        assert!(kv002_py(&e, &positives()).is_empty());
    }
}
