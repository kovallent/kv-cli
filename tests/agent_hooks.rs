//! The Claude Code hooks in `examples/agent-hooks/claude-code/`, run the way
//! Claude Code runs them (docs/agent-hooks.md): the documented `PostToolUse`
//! or `Stop` input on stdin, the project root as the working directory and in
//! `CLAUDE_PROJECT_DIR`, and this build's `kov` first on `PATH`.
//!
//! For the `PostToolUse` hook it pins what the doc promises the agent: exit 0
//! and nothing at all for a clean file or one kov doesn't read, exit 2 with
//! the findings on stderr, credentials redacted, for a file with findings, and
//! no file changed either way. For the `Stop` hook, further down, it pins which
//! files are audited and that it can't hold a turn open. The hooks are bash
//! scripts, so this runs on Unix only.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// A scratch project holding one file at `rel`, the file an agent has just
/// written. Each test gets its own so they can run in parallel.
fn project(tag: &str, rel: &str, content: &[u8]) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("kvcli-agent-hook-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join(rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, content).unwrap();
    (dir, file)
}

/// Every file under `dir`, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// The hook only reports: the edited file is byte-identical afterwards, and
/// nothing else in the project was written or removed.
fn assert_unchanged(dir: &Path, file: &Path, before: &BTreeMap<PathBuf, Vec<u8>>) {
    let after = snapshot(dir);
    assert!(
        after.get(file) == before.get(file),
        "the hook changed {}",
        file.display()
    );
    assert!(
        after == *before,
        "the hook wrote or removed a file: {:?} became {:?}",
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// jq is the hook's one dependency besides kov. CI's Linux and macOS
/// runners have it, and there a missing jq fails the test; elsewhere the test
/// is skipped with a note rather than failing on a missing tool.
fn jq_available() -> bool {
    let found = Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(
        found || std::env::var_os("CI").is_none(),
        "jq is needed to run the agent hook, and CI must have it"
    );
    if !found {
        eprintln!("skipping: jq is not installed, and the agent hook needs it");
    }
    found
}

#[derive(Debug)]
struct Hook {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs the hook as if Claude Code's `Write` tool had just written `file`.
fn run_hook(project: &Path, file: &Path) -> Hook {
    // The "PostToolUse input" example from Claude Code's hooks reference
    // (https://code.claude.com/docs/en/hooks), with this project and file in
    // place of its placeholder paths and content.
    let content = String::from_utf8(std::fs::read(file).unwrap()).unwrap();
    let input = serde_json::json!({
        "session_id": "abc123",
        "transcript_path": "/Users/.../.claude/projects/.../00893aaf-19fa-41d2-8238-13269b9b3ca0.jsonl",
        "cwd": project,
        "permission_mode": "default",
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {
            "file_path": file,
            "content": content
        },
        "tool_response": {
            "filePath": file,
            "type": "create"
        },
        "tool_use_id": "toolu_01ABC123...",
        "duration_ms": 12
    });

    run_script("kov-audit.sh", project, project, &input)
}

/// Runs one of the example scripts with `input` on stdin, from `cwd`.
fn run_script(script: &str, project: &Path, cwd: &Path, input: &serde_json::Value) -> Hook {
    run_script_on_path(script, project, cwd, input, &kov_first_path())
}

/// This build's `kov`, then the test's own `PATH`.
fn kov_first_path() -> std::ffi::OsString {
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_kov")).parent().unwrap();
    std::env::join_paths(
        std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )
    .unwrap()
}

fn run_script_on_path(
    script: &str,
    project: &Path,
    cwd: &Path,
    input: &serde_json::Value,
    path: &std::ffi::OsStr,
) -> Hook {
    let mut child = Command::new(repo().join("examples/agent-hooks/claude-code").join(script))
        .current_dir(cwd)
        .env("PATH", path)
        .env("CLAUDE_PROJECT_DIR", project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the hook script runs");
    // A hook that exits before reading all of its input is judged by its exit
    // code and output below, so a closed pipe here is not an error in itself.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes());
    let out = child.wait_with_output().unwrap();
    Hook {
        code: out.status.code(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

/// A file with nothing to report: exit 0, which Claude Code shows the agent
/// nothing for, and the hook prints nothing besides.
#[test]
fn a_compliant_file_tells_the_agent_nothing() {
    if !jq_available() {
        return;
    }
    let source = std::fs::read(repo().join("samples/compliant.py")).unwrap();
    let (dir, file) = project("compliant", "samples/compliant.py", &source);
    let before = snapshot(&dir);

    let hook = run_hook(&dir, &file);
    assert_eq!(hook.code, Some(0), "{hook:#?}");
    assert_eq!(hook.stdout, "", "{hook:#?}");
    assert_eq!(hook.stderr, "", "{hook:#?}");
    assert_unchanged(&dir, &file, &before);
}

/// The walkthrough's `samples/deploy.py`: exit 2, which shows stderr to the
/// agent after the edit, with every finding named by the path the agent used
/// and every flagged credential redacted.
#[test]
fn findings_reach_the_agent_on_stderr_with_values_redacted() {
    if !jq_available() {
        return;
    }
    let source = std::fs::read(repo().join("samples/deploy.py")).unwrap();
    let (dir, file) = project("deploy", "samples/deploy.py", &source);
    let before = snapshot(&dir);

    let hook = run_hook(&dir, &file);
    assert_eq!(hook.code, Some(2), "{hook:#?}");
    assert_eq!(hook.stdout, "", "{hook:#?}");
    let lines: Vec<&str> = hook.stderr.lines().collect();
    assert_eq!(
        lines.first(),
        Some(&"kov audit found 13 errors, 6 warnings in samples/deploy.py:"),
        "{}",
        hook.stderr
    );
    assert!(
        lines.contains(
            &"  samples/deploy.py:11  error  KV002  `DB_PASSWORD` is assigned a hardcoded literal"
        ),
        "{}",
        hook.stderr
    );
    assert!(
        lines.contains(
            &"  samples/deploy.py:20  error  KV001  `deploy_service` is missing contract parameter `target_environment`"
        ),
        "{}",
        hook.stderr
    );
    assert_eq!(
        lines.last(),
        Some(&"This hook only reports and changed nothing. CI runs the gate."),
        "{}",
        hook.stderr
    );

    // Each credential finding is followed by its detail line. The value
    // assigned on the flagged line, its last string literal, never reaches
    // the agent; its length does, as kov prints it.
    let source = String::from_utf8(source).unwrap();
    let source_lines: Vec<&str> = source.lines().collect();
    let mut credentials = 0;
    for (i, line) in lines.iter().enumerate() {
        let Some(rest) = line.strip_prefix("  samples/deploy.py:") else {
            continue;
        };
        if !rest.contains("  KV002  ") {
            continue;
        }
        let n: usize = rest.split_once("  ").unwrap().0.parse().unwrap();
        let quoted: Vec<&str> = source_lines[n - 1].split('"').collect();
        assert!(quoted.len() >= 3, "no string literal on line {n}");
        let value = quoted[quoted.len() - 2];
        assert!(
            !hook.stderr.contains(value),
            "the value on line {n} reached the agent unredacted"
        );
        let detail = lines[i + 1];
        assert!(
            detail.contains(&format!("(<redacted>, {} chars)", value.chars().count())),
            "line {n}: {detail}"
        );
        credentials += 1;
    }
    assert!(credentials > 0, "no KV002 finding: {}", hook.stderr);
    assert_unchanged(&dir, &file, &before);
}

/// A file kov has no reader for: exit 0 and nothing, like a clean file.
#[test]
fn a_file_kov_does_not_read_tells_the_agent_nothing() {
    if !jq_available() {
        return;
    }
    let (dir, file) = project(
        "not-read",
        "NOTES.md",
        b"# Notes\n\nThe agent edits this file too.\n",
    );
    let before = snapshot(&dir);

    let hook = run_hook(&dir, &file);
    assert_eq!(hook.code, Some(0), "{hook:#?}");
    assert_eq!(hook.stdout, "", "{hook:#?}");
    assert_eq!(hook.stderr, "", "{hook:#?}");
    assert_unchanged(&dir, &file, &before);
}

// The `Stop` hook, `kov-audit-stop.sh`.

/// A file with one finding: a hardcoded credential.
const BAD: &str = "DB_PASSWORD = \"s3cr3t-Pa55-w0rd-xyz\"\n";
const CLEAN: &str = "x = 1\n";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn write(dir: &Path, rel: &str, content: &str) {
    let file = dir.join(rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

/// A git repository with `files` committed, or with no commit when empty.
fn repository(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kvcli-stop-hook-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    for (rel, content) in files {
        write(&dir, rel, content);
    }
    if !files.is_empty() {
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "init"]);
    }
    dir
}

/// Runs the hook as Claude Code does at the end of a turn, with Claude's
/// working directory at `cwd`: the "Stop input" example from the hooks
/// reference with this project in place of its placeholders.
fn run_stop_hook(project: &Path, cwd: &Path, stop_hook_active: bool) -> Hook {
    let input = stop_input(cwd, stop_hook_active);
    run_script("kov-audit-stop.sh", project, cwd, &input)
}

fn stop_input(cwd: &Path, stop_hook_active: bool) -> serde_json::Value {
    serde_json::json!({
        "session_id": "abc123",
        "transcript_path": "~/.claude/projects/.../00893aaf-19fa-41d2-8238-13269b9b3ca0.jsonl",
        "cwd": cwd,
        "permission_mode": "default",
        "hook_event_name": "Stop",
        "stop_hook_active": stop_hook_active,
        "last_assistant_message": "I've completed the refactoring. Here's a summary...",
        "background_tasks": [],
        "session_crons": []
    })
}

/// A `PATH` holding only what the hooks use, without the tools in `missing`.
fn path_without(dir: &Path, missing: &[&str]) -> std::ffi::OsString {
    let bin = dir.join(format!("bin-without-{}", missing.join("-")));
    std::fs::create_dir_all(&bin).unwrap();
    let path = kov_first_path();
    for tool in ["bash", "cat", "grep", "mktemp", "rm", "git", "jq", "kov"] {
        if missing.contains(&tool) {
            continue;
        }
        let found = std::env::split_paths(&path)
            .map(|d| d.join(tool))
            .find(|p| p.is_file());
        if let Some(found) = found {
            std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
        }
    }
    bin.into_os_string()
}

/// The reason the hook gives Claude for continuing. It must come as a `block`
/// decision on stdout with exit 0: Claude Code drops exit 2 when stderr
/// happens to contain "No such file".
fn reason(hook: &Hook) -> String {
    assert_eq!(hook.code, Some(0), "{hook:#?}");
    assert_eq!(hook.stderr, "", "{hook:#?}");
    let out: serde_json::Value = serde_json::from_str(&hook.stdout)
        .unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}): {hook:#?}"));
    assert_eq!(out["decision"], "block", "{hook:#?}");
    out["reason"].as_str().unwrap().to_string()
}

fn assert_silent(hook: &Hook) {
    assert_eq!(hook.code, Some(0), "{hook:#?}");
    assert_eq!(hook.stdout, "", "{hook:#?}");
    assert_eq!(hook.stderr, "", "{hook:#?}");
}

/// Staged, unstaged and untracked files are audited, a name with a space
/// included. A committed file that didn't change, a deleted one and an
/// ignored one are not. The value is redacted and nothing is written.
#[test]
fn stop_audits_every_uncommitted_change_and_nothing_else() {
    if !jq_available() {
        return;
    }
    let dir = repository(
        "changed",
        &[
            (".gitignore", "ignored.py\n"),
            ("untouched.py", BAD),
            ("deleted.py", BAD),
            ("staged.py", CLEAN),
            ("unstaged.py", CLEAN),
        ],
    );
    std::fs::remove_file(dir.join("deleted.py")).unwrap();
    write(&dir, "staged.py", BAD);
    git(&dir, &["add", "staged.py"]);
    write(&dir, "unstaged.py", BAD);
    write(&dir, "new dir/with space.py", BAD);
    write(&dir, "ignored.py", BAD);
    let before = snapshot(&dir);

    let reason = reason(&run_stop_hook(&dir, &dir, false));
    assert!(
        reason.starts_with(
            "kov audit found 3 errors, 0 warnings in files changed since the last commit:\n"
        ),
        "{reason}"
    );
    for path in ["staged.py", "unstaged.py", "new dir/with space.py"] {
        assert!(
            reason.contains(&format!("\n  {path}:1  error  KV002  ")),
            "{path}: {reason}"
        );
    }
    assert!(!reason.contains("s3cr3t"), "{reason}");
    assert_unchanged(&dir, &dir.join("staged.py"), &before);
}

/// Once Claude is continuing because of a Stop hook, this one lets it stop,
/// findings or not, so it can't loop.
#[test]
fn stop_reports_once_per_turn() {
    if !jq_available() {
        return;
    }
    let dir = repository("active", &[("a.py", CLEAN)]);
    write(&dir, "a.py", BAD);
    reason(&run_stop_hook(&dir, &dir, false));
    assert_silent(&run_stop_hook(&dir, &dir, true));
    let _ = std::fs::remove_dir_all(dir);
}

/// kov exits 2 for a run with no file to check. At the end of a turn that is
/// the ordinary case, not an error to hand to the agent.
#[test]
fn stop_is_silent_when_nothing_kov_reads_changed() {
    if !jq_available() {
        return;
    }
    let dir = repository("nothing", &[("a.py", BAD)]);
    assert_silent(&run_stop_hook(&dir, &dir, false));
    write(&dir, "NOTES.md", "# Notes\n");
    assert_silent(&run_stop_hook(&dir, &dir, false));
    write(&dir, "b.py", CLEAN);
    assert_silent(&run_stop_hook(&dir, &dir, false));
    let _ = std::fs::remove_dir_all(dir);

    // The same with no Python or config file in the repository at all.
    let dir = repository("nothing-at-all", &[("README.md", "# Readme\n")]);
    assert_silent(&run_stop_hook(&dir, &dir, false));
    let _ = std::fs::remove_dir_all(dir);
}

/// With no commit there is no HEAD to compare with: every file is audited,
/// except the ignored ones, such as a developer's own `.env`.
#[test]
fn stop_audits_a_repository_with_no_commit() {
    if !jq_available() {
        return;
    }
    let dir = repository("unborn", &[]);
    assert_silent(&run_stop_hook(&dir, &dir, false));
    write(&dir, ".gitignore", "ignored.py\nout/\n");
    write(&dir, "ignored.py", BAD);
    write(&dir, "out/generated.py", BAD);
    assert_silent(&run_stop_hook(&dir, &dir, false));
    write(&dir, "jobs/a.py", BAD);

    let reason = reason(&run_stop_hook(&dir, &dir, false));
    assert!(
        reason.starts_with("kov audit found 1 error, 0 warnings in this repository"),
        "{reason}"
    );
    assert!(
        reason.contains("\n  jobs/a.py:1  error  KV002  "),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// After a `cd`, a change elsewhere in the repository is still found, and
/// named by its path from the root.
#[test]
fn stop_audits_the_whole_repository_from_a_subdirectory() {
    if !jq_available() {
        return;
    }
    let dir = repository("subdir", &[("docs/x.md", "x\n"), ("jobs/a.py", CLEAN)]);
    write(&dir, "jobs/a.py", BAD);
    let reason = reason(&run_stop_hook(&dir, &dir.join("docs"), false));
    assert!(
        reason.contains("\n  jobs/a.py:1  error  KV002  "),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A contract the agent has broken goes back to the agent as kov's error.
#[test]
fn stop_reports_an_invalid_contract() {
    if !jq_available() {
        return;
    }
    let dir = repository("contract", &[("a.py", CLEAN)]);
    write(&dir, ".kovallent.yaml", "no_such_key: [\n");
    let reason = reason(&run_stop_hook(&dir, &dir, false));
    assert!(
        reason.starts_with(
            "kov could not audit files changed since the last commit (exit 2):\nerror: "
        ),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A changed contract can change the verdict on any file, so kov widens the
/// run, and the report says so instead of calling every file changed.
#[test]
fn stop_says_when_a_changed_contract_widened_the_audit() {
    if !jq_available() {
        return;
    }
    let dir = repository("widened", &[("untouched.py", BAD)]);
    write(&dir, ".kovallent.yaml", "version: 1\n");
    let reason = reason(&run_stop_hook(&dir, &dir, false));
    assert!(
        reason.starts_with("kov audit found 1 error, 0 warnings in the whole tree ("),
        "{reason}"
    );
    assert!(
        reason.contains("\n  untouched.py:1  error  KV002  "),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Outside git there is nothing to compare with: a non-blocking error for a
/// person, never a reason for the agent to continue.
#[test]
fn stop_outside_git_is_a_non_blocking_error() {
    if !jq_available() {
        return;
    }
    let (dir, _) = project("no-git", "a.py", BAD.as_bytes());
    let hook = run_stop_hook(&dir, &dir, false);
    assert_eq!(hook.code, Some(1), "{hook:#?}");
    assert_eq!(hook.stdout, "", "{hook:#?}");
    assert!(hook.stderr.contains("not in a git repository"), "{hook:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A long list is cut at 50 lines, with the full count kept.
#[test]
fn stop_cuts_a_long_report() {
    if !jq_available() {
        return;
    }
    let dir = repository("long", &[("a.py", CLEAN)]);
    write(&dir, "a.py", &BAD.repeat(60));
    let reason = reason(&run_stop_hook(&dir, &dir, false));
    assert!(reason.starts_with("kov audit found 60 errors"), "{reason}");
    assert_eq!(reason.matches("  error  KV002  ").count(), 50, "{reason}");
    assert!(
        reason.contains("... and 10 more: run `kov audit --changed-since HEAD`."),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// With a tool missing the hook can't audit. It says so to Claude, not only on
/// stderr that Claude never sees, and still only once per turn: neither the
/// report nor the loop guard may need jq.
#[test]
fn stop_tells_the_agent_when_a_tool_is_missing() {
    let dir = repository("missing", &[("a.py", CLEAN)]);
    write(&dir, "a.py", BAD);
    for missing in [&["jq"][..], &["git"], &["kov"], &["jq", "kov"]] {
        let path = path_without(&dir, missing);
        let run = |input: &serde_json::Value| {
            run_script_on_path("kov-audit-stop.sh", &dir, &dir, input, &path)
        };
        let reason = reason(&run(&stop_input(&dir, false)));
        assert!(
            reason.contains(&format!(
                "NOT audited, because these tools are not on PATH: {}.",
                missing.join(", ")
            )),
            "{reason}"
        );
        assert_silent(&run(&stop_input(&dir, true)));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The loop guard reads the field, not text that mentions it: Claude's last
/// message may quote it.
#[test]
fn stop_is_not_silenced_by_a_message_that_quotes_the_loop_guard() {
    let dir = repository("quoted", &[("a.py", CLEAN)]);
    let path = path_without(&dir, &["jq"]);
    let mut input = stop_input(&dir, false);
    input["last_assistant_message"] = r#"The input has {"stop_hook_active": true} in it."#.into();
    reason(&run_script_on_path(
        "kov-audit-stop.sh",
        &dir,
        &dir,
        &input,
        &path,
    ));
    let _ = std::fs::remove_dir_all(dir);
}

/// The edit hook says so too, on the exit code whose stderr Claude reads.
#[test]
fn the_edit_hook_tells_the_agent_when_a_tool_is_missing() {
    let (dir, file) = project("edit-missing", "a.py", BAD.as_bytes());
    let input = serde_json::json!({"tool_input": {"file_path": file}});
    for tool in ["jq", "kov"] {
        let path = path_without(&dir, &[tool]);
        let hook = run_script_on_path("kov-audit.sh", &dir, &dir, &input, &path);
        assert_eq!(hook.code, Some(2), "{hook:#?}");
        assert_eq!(hook.stdout, "", "{hook:#?}");
        assert!(
            hook.stderr.contains(&format!(
                "NOT audited, because these tools are not on PATH: {tool}."
            )),
            "{hook:#?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
