//! The Claude Code hook in `examples/agent-hooks/claude-code/`, run the way
//! Claude Code runs it (docs/agent-hooks.md): the documented `PostToolUse`
//! input on stdin, the project root as the working directory and in
//! `CLAUDE_PROJECT_DIR`, and this build's `kv-cli` first on `PATH`.
//!
//! It pins what the doc promises the agent: exit 0 and nothing at all for a
//! clean file or one kv-cli doesn't read, exit 2 with the findings on stderr,
//! credentials redacted, for a file with findings, and no file changed either
//! way. The hook is a bash script, so this runs on Unix only.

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

/// jq is the hook's one dependency besides kv-cli. CI's Linux and macOS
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

    let bin_dir = Path::new(env!("CARGO_BIN_EXE_kv-cli")).parent().unwrap();
    let path = std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();

    let mut child = Command::new(repo().join("examples/agent-hooks/claude-code/kv-cli-audit.sh"))
        .current_dir(project)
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
        Some(&"kv-cli audit found 13 errors, 6 warnings in samples/deploy.py:"),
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
    // the agent; its length does, as kv-cli prints it.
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

/// A file kv-cli has no reader for: exit 0 and nothing, like a clean file.
#[test]
fn a_file_kv_cli_does_not_read_tells_the_agent_nothing() {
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
