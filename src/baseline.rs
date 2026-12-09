//! The baseline file: `.kovallent-baseline.json` (ADR 0007, decision 2).
//!
//! A snapshot of a run's findings and suppressions, by fingerprint and count,
//! so a repository with existing findings can gate on new ones only. It holds
//! no line numbers - fingerprints leave the line out, so an edit above a
//! finding doesn't retire it - and no values.
//!
//! `count` matters because fingerprints leave the line out: two KV002
//! findings on the same key in one file share one fingerprint (ADR 0001,
//! "Collision, accepted"). With `count: 1`, a second one reads as new.
//!
//! The file's own fingerprint is computed as the contract's is (ADR 0001):
//! parse it, serialize it canonically, hash it and keep the first 16 hex
//! characters. Reformatting the file leaves it unchanged; adding, removing or
//! recounting an entry changes it. `--expect-baseline` pins it.

use crate::audit::{finding_fingerprint, Finding};
use crate::config::{self, FINGERPRINT_LEN};
use crate::payload::Suppression;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// The file `kv-cli baseline write` writes, next to the contract.
pub const BASELINE_FILE: &str = ".kovallent-baseline.json";

/// The baseline format this build reads and writes.
pub const BASELINE_VERSION: u32 = 1;

const CODES: [&str; 4] = ["KV001", "KV002", "KV003", "KV004"];

/// One fingerprint and how many findings, or suppressions, have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub fingerprint: String,
    pub code: String,
    /// Normalized and forward-slashed, as in `findings`.
    pub path: String,
    pub symbol: String,
    pub subject: String,
    /// How many occurrences of this fingerprint the baseline accepts. In
    /// `run.baseline_resolved`, how many fewer the run had than that.
    pub count: usize,
}

impl Entry {
    fn sort_key(&self) -> (&str, &str, &str, &str, &str) {
        (
            &self.path,
            &self.code,
            &self.symbol,
            &self.subject,
            &self.fingerprint,
        )
    }
}

/// A parsed baseline file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub version: u32,
    /// The contract fingerprint the baseline was taken against.
    pub contract_sha256: String,
    pub findings: Vec<Entry>,
    pub suppressions: Vec<Entry>,
}

/// What one fingerprinted item contributes to a baseline.
pub struct Item<'a> {
    pub fingerprint: &'a str,
    pub code: &'a str,
    pub path: &'a str,
    pub symbol: &'a str,
    pub subject: &'a str,
}

impl<'a> From<&'a Finding> for Item<'a> {
    fn from(f: &'a Finding) -> Self {
        Self {
            fingerprint: &f.fingerprint,
            code: f.code,
            path: &f.path,
            symbol: &f.symbol,
            subject: &f.subject,
        }
    }
}

impl<'a> From<&'a Suppression> for Item<'a> {
    fn from(s: &'a Suppression) -> Self {
        Self {
            fingerprint: &s.fingerprint,
            code: s.code,
            path: &s.path,
            symbol: &s.symbol,
            subject: &s.subject,
        }
    }
}

/// One entry per distinct fingerprint, counted, sorted.
fn entries<'a>(items: impl IntoIterator<Item = Item<'a>>) -> Vec<Entry> {
    let mut by_fp: BTreeMap<&str, Entry> = BTreeMap::new();
    for i in items {
        by_fp
            .entry(i.fingerprint)
            .and_modify(|e| e.count += 1)
            .or_insert_with(|| Entry {
                fingerprint: i.fingerprint.to_string(),
                code: i.code.to_string(),
                path: i.path.to_string(),
                symbol: i.symbol.to_string(),
                subject: i.subject.to_string(),
                count: 1,
            });
    }
    let mut out: Vec<Entry> = by_fp.into_values().collect();
    sort(&mut out);
    out
}

fn sort(entries: &mut [Entry]) {
    entries.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
}

/// How a rewrite changed the baseline, for `baseline write` to print.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Fingerprints in the new file that the old one didn't have.
    pub added: usize,
    /// Fingerprints in the old file that the new one doesn't have.
    pub removed: usize,
    /// Fingerprints in both, with a different count.
    pub recounted: usize,
}

impl Baseline {
    /// The baseline for a run: its findings and suppressions, counted.
    pub fn from_run(
        contract_sha256: &str,
        findings: &[Finding],
        suppressions: &[Suppression],
    ) -> Self {
        Self {
            version: BASELINE_VERSION,
            contract_sha256: contract_sha256.to_string(),
            findings: entries(findings.iter().map(Item::from)),
            suppressions: entries(suppressions.iter().map(Item::from)),
        }
    }

    /// Read and check a baseline file. Every problem is a tool error: a
    /// baseline that can't be read must never let a run pass.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read baseline {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("baseline {}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        // The version first, so a newer format says so rather than failing
        // on a field this build doesn't know.
        let raw: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
        match raw.get("version").and_then(serde_json::Value::as_u64) {
            Some(v) if v == u64::from(BASELINE_VERSION) => {}
            Some(v) => {
                return Err(format!(
                    "version {v} is not one this kv-cli reads (it reads version {BASELINE_VERSION})"
                ))
            }
            None => return Err("no \"version\"".into()),
        }
        let mut b: Self = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        check_fingerprint("contract_sha256", &b.contract_sha256)?;
        for (list, entries) in [("findings", &b.findings), ("suppressions", &b.suppressions)] {
            let mut seen = HashSet::new();
            for (i, e) in entries.iter().enumerate() {
                let at = format!("{list}[{i}]");
                check_fingerprint(&format!("{at}.fingerprint"), &e.fingerprint)?;
                if !CODES.contains(&e.code.as_str()) {
                    return Err(format!("{at}.code: {:?} is not a kv-cli rule", e.code));
                }
                if e.count == 0 {
                    return Err(format!("{at}.count must be at least 1"));
                }
                if finding_fingerprint(&e.path, &e.code, &e.symbol, &e.subject) != e.fingerprint {
                    return Err(format!(
                        "{at}: the fingerprint does not match its path, code, symbol and subject"
                    ));
                }
                if !seen.insert(e.fingerprint.as_str()) {
                    return Err(format!(
                        "{at}: fingerprint {} is listed twice in {list}",
                        e.fingerprint
                    ));
                }
            }
        }
        sort(&mut b.findings);
        sort(&mut b.suppressions);
        Ok(b)
    }

    /// The canonical form the fingerprint is computed from: compact JSON of
    /// the version, the contract fingerprint and both lists, in sorted order.
    fn canonical(&self) -> String {
        let mut c = self.clone();
        sort(&mut c.findings);
        sort(&mut c.suppressions);
        serde_json::to_string(&c).expect("a baseline serializes")
    }

    /// The baseline's fingerprint, as `--expect-baseline` takes it.
    pub fn fingerprint(&self) -> String {
        config::sha256_hex(self.canonical().as_bytes())[..FINGERPRINT_LEN].to_string()
    }

    /// The file as `baseline write` writes it: one entry per line, so a
    /// review shows each adopted or removed finding as one line. Nothing in
    /// it is volatile, so writing it twice from the same tree gives the same
    /// bytes.
    pub fn to_file_string(&self) -> String {
        let list = |entries: &[Entry]| -> String {
            if entries.is_empty() {
                return "[]".into();
            }
            let lines: Vec<String> = entries
                .iter()
                .map(|e| {
                    format!(
                        "    {}",
                        serde_json::to_string(e).expect("an entry serializes")
                    )
                })
                .collect();
            format!("[\n{}\n  ]", lines.join(",\n"))
        };
        let mut c = self.clone();
        sort(&mut c.findings);
        sort(&mut c.suppressions);
        format!(
            "{{\n  \"version\": {},\n  \"contract_sha256\": {},\n  \"findings\": {},\n  \"suppressions\": {}\n}}\n",
            c.version,
            serde_json::to_string(&c.contract_sha256).expect("a string serializes"),
            list(&c.findings),
            list(&c.suppressions),
        )
    }

    /// `baseline write --prune`: this baseline with only what `run` still
    /// produces. It only removes - drops an entry the run doesn't have and
    /// lowers a count to the run's - and never adds an entry or raises a
    /// count, so it can't adopt a new finding.
    pub fn pruned(&self, run: &Baseline) -> Self {
        let keep = |old: &[Entry], now: &[Entry]| -> Vec<Entry> {
            let counts: BTreeMap<&str, usize> = now
                .iter()
                .map(|e| (e.fingerprint.as_str(), e.count))
                .collect();
            old.iter()
                .filter_map(|e| {
                    let n = *counts.get(e.fingerprint.as_str())?;
                    Some(Entry {
                        count: e.count.min(n),
                        ..e.clone()
                    })
                })
                .collect()
        };
        Self {
            version: BASELINE_VERSION,
            contract_sha256: run.contract_sha256.clone(),
            findings: keep(&self.findings, &run.findings),
            suppressions: keep(&self.suppressions, &run.suppressions),
        }
    }

    /// How `self` differs from the `previous` file it replaces.
    pub fn change_from(&self, previous: &Baseline) -> Change {
        let mut change = Change::default();
        for (now, before) in [
            (&self.findings, &previous.findings),
            (&self.suppressions, &previous.suppressions),
        ] {
            let old: BTreeMap<&str, usize> = before
                .iter()
                .map(|e| (e.fingerprint.as_str(), e.count))
                .collect();
            let new: BTreeMap<&str, usize> = now
                .iter()
                .map(|e| (e.fingerprint.as_str(), e.count))
                .collect();
            for (fp, n) in &new {
                match old.get(fp) {
                    None => change.added += 1,
                    Some(m) if m != n => change.recounted += 1,
                    Some(_) => {}
                }
            }
            change.removed += old.keys().filter(|fp| !new.contains_key(*fp)).count();
        }
        change
    }

    /// Mark each finding and suppression `baselined` or new, and return the
    /// entries the run no longer produces.
    ///
    /// For each fingerprint, occurrences are taken in path and line order:
    /// the first `count` are baselined and any beyond are new. A resolved
    /// entry is reported only for a file in `scanned`, so a run over part of
    /// the tree doesn't read everything else as fixed.
    pub fn apply(
        &self,
        findings: &mut [Finding],
        suppressions: &mut [Suppression],
        scanned: &HashSet<&str>,
    ) -> Vec<Entry> {
        let mut resolved = Vec::new();
        let mut left: BTreeMap<&str, usize> = self
            .findings
            .iter()
            .map(|e| (e.fingerprint.as_str(), e.count))
            .collect();
        for f in findings.iter_mut() {
            f.baselined = Some(take(&mut left, &f.fingerprint));
        }
        resolved.extend(remaining(&self.findings, &left, scanned));

        let mut left: BTreeMap<&str, usize> = self
            .suppressions
            .iter()
            .map(|e| (e.fingerprint.as_str(), e.count))
            .collect();
        for s in suppressions.iter_mut() {
            s.baselined = Some(take(&mut left, &s.fingerprint));
        }
        resolved.extend(remaining(&self.suppressions, &left, scanned));
        sort(&mut resolved);
        resolved
    }
}

/// Take one occurrence of `fp` from what the baseline has left.
fn take(left: &mut BTreeMap<&str, usize>, fp: &str) -> bool {
    match left.get_mut(fp) {
        Some(n) if *n > 0 => {
            *n -= 1;
            true
        }
        _ => false,
    }
}

fn remaining(
    entries: &[Entry],
    left: &BTreeMap<&str, usize>,
    scanned: &HashSet<&str>,
) -> Vec<Entry> {
    entries
        .iter()
        .filter(|e| scanned.contains(e.path.as_str()))
        .filter_map(|e| {
            let n = *left.get(e.fingerprint.as_str())?;
            (n > 0).then(|| Entry {
                count: n,
                ..e.clone()
            })
        })
        .collect()
}

fn check_fingerprint(what: &str, value: &str) -> Result<(), String> {
    if value.len() == FINGERPRINT_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        Ok(())
    } else {
        Err(format!(
            "{what}: expected {FINGERPRINT_LEN} lowercase hex characters, got {value:?}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, code: &str, symbol: &str, subject: &str, count: usize) -> Entry {
        Entry {
            fingerprint: finding_fingerprint(path, code, symbol, subject),
            code: code.into(),
            path: path.into(),
            symbol: symbol.into(),
            subject: subject.into(),
            count,
        }
    }

    fn sample() -> Baseline {
        Baseline {
            version: 1,
            contract_sha256: "a6edcff00199c1cf".into(),
            findings: vec![
                entry("jobs/b.py", "KV002", "TOKEN", "key_pattern", 2),
                entry("jobs/a.py", "KV001", "run", "dry_run", 1),
            ],
            suppressions: vec![entry("jobs/a.py", "KV003", "BUCKET", "object_store_uri", 1)],
        }
    }

    /// The file round-trips, and reformatting or reordering it leaves the
    /// fingerprint as it was.
    #[test]
    fn the_fingerprint_ignores_formatting_and_order() {
        let b = sample();
        let text = b.to_file_string();
        let back = Baseline::parse(&text).unwrap();
        assert_eq!(back.fingerprint(), b.fingerprint());
        let pretty = serde_json::to_string_pretty(&b).unwrap();
        assert_eq!(
            Baseline::parse(&pretty).unwrap().fingerprint(),
            b.fingerprint()
        );
        assert_eq!(back.to_file_string(), text, "a rewrite is byte-identical");
        assert_eq!(b.fingerprint().len(), FINGERPRINT_LEN);
    }

    /// Pinned: the canonical form and the hash must not move, or every
    /// pinned baseline would read as drifted after an upgrade.
    #[test]
    fn the_fingerprint_is_stable() {
        assert_eq!(
            sample().canonical(),
            concat!(
                r#"{"version":1,"contract_sha256":"a6edcff00199c1cf","findings":["#,
                r#"{"fingerprint":"8c1a9712d335f3b0","code":"KV001","path":"jobs/a.py","symbol":"run","subject":"dry_run","count":1},"#,
                r#"{"fingerprint":"594e9f4656addb40","code":"KV002","path":"jobs/b.py","symbol":"TOKEN","subject":"key_pattern","count":2}],"#,
                r#""suppressions":[{"fingerprint":"a735b0901d1d1679","code":"KV003","path":"jobs/a.py","symbol":"BUCKET","subject":"object_store_uri","count":1}]}"#
            )
        );
        // An independent computation: sha256 of the string above, first 16.
        assert_eq!(sample().fingerprint(), "ea6631c5b3404b73");
    }

    #[test]
    fn any_change_to_an_entry_changes_the_fingerprint() {
        let b = sample();
        let mut recounted = b.clone();
        recounted.findings[0].count += 1;
        assert_ne!(recounted.fingerprint(), b.fingerprint());
        let mut fewer = b.clone();
        fewer.suppressions.clear();
        assert_ne!(fewer.fingerprint(), b.fingerprint());
        let mut moved = b.clone();
        moved.contract_sha256 = "4bc0fc3192e4e992".into();
        assert_ne!(moved.fingerprint(), b.fingerprint());
    }

    #[test]
    fn malformed_files_are_refused() {
        let good = sample().to_file_string();
        assert!(Baseline::parse(&good).is_ok());
        for (bad, why) in [
            (
                good.replace("\"version\": 1", "\"version\": 2"),
                "version 2",
            ),
            ("{}".to_string(), "no \"version\""),
            ("not json".to_string(), "not valid JSON"),
            (good.replace("\"count\":2", "\"count\":0"), "at least 1"),
            (good.replace("\"KV001\"", "\"KV009\""), "not a kv-cli rule"),
            (
                good.replace(
                    "jobs/a.py\",\"symbol\":\"run\"",
                    "jobs/z.py\",\"symbol\":\"run\"",
                ),
                "does not match",
            ),
            (
                good.replace("\"version\": 1,", "\"version\": 1, \"extra\": true,"),
                "unknown field",
            ),
            (
                good.replace("a6edcff00199c1cf", "A6EDCFF00199C1CF"),
                "lowercase hex",
            ),
        ] {
            let err = Baseline::parse(&bad).unwrap_err();
            assert!(err.contains(why), "{why:?} not in {err:?}");
        }
        let mut twice = sample();
        twice.findings.push(twice.findings[0].clone());
        let err = Baseline::parse(&twice.to_file_string()).unwrap_err();
        assert!(err.contains("listed twice"), "{err}");
    }

    #[test]
    fn prune_only_removes_and_lowers() {
        let old = sample();
        let mut run = sample();
        run.findings[0].count = 1; // TOKEN: 2 -> 1
        run.findings.remove(1); // KV001 fixed
        run.findings
            .push(entry("jobs/c.py", "KV002", "KEY", "key_pattern", 1)); // new
        run.suppressions[0].count = 5; // more than the baseline allows
        let pruned = old.pruned(&run);
        assert_eq!(pruned.findings.len(), 1);
        assert_eq!(pruned.findings[0].symbol, "TOKEN");
        assert_eq!(pruned.findings[0].count, 1);
        assert_eq!(pruned.suppressions[0].count, 1, "never raised");
        assert_eq!(
            pruned.change_from(&old),
            Change {
                added: 0,
                removed: 1,
                recounted: 1
            }
        );
    }
}
