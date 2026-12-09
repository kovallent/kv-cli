//! `kv-cli audit --changed-since <ref>` (ADR 0007, decision 6): the files that
//! changed on this branch, for a fast local or agent run.
//!
//! "Changed" means different between the merge base of `<ref>` and `HEAD`,
//! and the working tree - committed, staged or not - plus untracked files
//! that aren't ignored. With the merge base, `--changed-since origin/main`
//! means this branch's changes, not every difference from `main`'s tip.
//!
//! No rule reads a file other than the one it reports on, so a run over the
//! changed files finds exactly what a whole-tree run finds in them. Three
//! kinds of file decide how *other* files are read, though - the contract, a
//! `dbt_project.yml` (which `.sql` files are models) and a `databricks.yml`
//! (which YAML files are bundle files) - and when one of them changed, the
//! caller audits the whole tree instead. A future cross-file rule would have
//! to widen the set to the files it depends on.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What changed since a ref.
pub struct Changed {
    /// The merge base the files were compared against, as a full SHA.
    pub base: String,
    /// Changed files that still exist, by canonical path. Deleted files
    /// have nothing to audit.
    pub files: HashSet<PathBuf>,
}

impl Changed {
    /// The first changed file that decides how other files are read, if
    /// any: the contract, a `dbt_project.yml` or a `databricks.yml`.
    pub fn widening_file(&self, contract: Option<&Path>) -> Option<&Path> {
        let contract = contract.and_then(|c| c.canonicalize().ok());
        let mut hits: Vec<&PathBuf> = self
            .files
            .iter()
            .filter(|f| {
                contract.as_deref() == Some(f.as_path())
                    || f.file_name().is_some_and(|n| {
                        matches!(
                            n.to_string_lossy().as_ref(),
                            "dbt_project.yml"
                                | "dbt_project.yaml"
                                | "databricks.yml"
                                | "databricks.yaml"
                        )
                    })
            })
            .collect();
        hits.sort();
        hits.first().map(|p| p.as_path())
    }
}

/// The files changed since `refname`, in the repository holding `dir`.
/// Every failure is a tool error: a ref that doesn't resolve, a directory
/// outside a git repository, a shallow clone without the merge base.
pub fn since(dir: &Path, refname: &str) -> Result<Changed, String> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let top = git(dir, &["rev-parse", "--show-toplevel"]).map_err(|e| {
        format!(
            "--changed-since needs a git repository, and {} is not in one: {e}",
            dir.display()
        )
    })?;
    let top = PathBuf::from(top.trim_end_matches(['\n', '\r']));
    // Resolved to a commit first, with the ref after --end-of-options, so a
    // ref can never be read as an option. Everything after this uses the SHA.
    let spec = format!("{refname}^{{commit}}");
    let commit = git(
        &top,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )
    .map_err(|_| format!("--changed-since: {refname:?} is not a commit in this repository"))?;
    let commit = commit.trim().to_string();
    let base = git(&top, &["merge-base", &commit, "HEAD"]).map_err(|_| {
        format!(
            "--changed-since: {refname} and HEAD have no merge base; in a shallow clone, \
             fetch more history (e.g. `git fetch --unshallow`)"
        )
    })?;
    let base = base.trim().to_string();

    let tracked = git(
        &top,
        &["diff", "--name-only", "-z", "--no-renames", &base, "--"],
    )?;
    let untracked = git(&top, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let files = tracked
        .split('\0')
        .chain(untracked.split('\0'))
        .filter(|p| !p.is_empty())
        .filter_map(|p| top.join(p).canonicalize().ok())
        .filter(|p| p.is_file())
        .collect();
    Ok(Changed { base, files })
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            err
        });
    }
    String::from_utf8(out.stdout).map_err(|_| "git printed a path that is not UTF-8".to_string())
}
