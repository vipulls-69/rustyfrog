use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct TempRepo {
    dir: PathBuf,
}

impl TempRepo {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("frog-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        TempRepo { dir }
    }

    fn started() -> Self {
        let repo = Self::new();
        repo.ok(&["start"]);
        repo
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_frog"));
        c.args(args)
            .current_dir(&self.dir)
            .env("GIT_AUTHOR_NAME", "Frog Test")
            .env("GIT_AUTHOR_EMAIL", "frog@test.local")
            .env("GIT_COMMITTER_NAME", "Frog Test")
            .env("GIT_COMMITTER_EMAIL", "frog@test.local")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("FROG_SESSION");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// Run with `input` on stdin, return stdout (asserting success)
    fn ok_stdin(&self, args: &[&str], input: &str) -> String {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "`frog {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let out = self.ok(&full);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("bad JSON from {args:?}: {e}\n{out}"))
    }

    fn hook(&self, payload: serde_json::Value) -> String {
        self.ok_stdin(&["hook"], &payload.to_string())
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "`frog {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "`frog {}` should have failed", args.join(" "));
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn write(&self, rel: &str, body: &str) {
        fs::write(self.dir.join(rel), body).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(rel)).ok()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// Save a commit and return its Frog id
    fn commit(&self, summary: &str) -> String {
        let out = self.ok(&["commit", "-s", summary]);
        commit_id(&out)
    }

    fn git_log_count(&self) -> usize {
        let out = Command::new("git")
            .args(["rev-list", "--count", "HEAD"])
            .current_dir(&self.dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn commit_id(stdout: &str) -> String {
    let start = stdout.find('[').expect("no commit id in output") + 1;
    let end = stdout[start..].find(']').unwrap() + start;
    stdout[start..end].to_string()
}

fn exists(p: &Path) -> bool {
    p.exists()
}

#[test]
fn refuses_to_run_in_folder_without_frog_start() {
    let repo = TempRepo::new();
    let err = repo.fails(&["history"]);
    assert!(err.contains("frog start"), "unexpected error: {err}");
    assert!(!exists(&repo.path(".frog")), "must not create .frog");
    assert!(!exists(&repo.path(".git")), "must not run git init");
}

#[test]
fn commit_then_undo_restores_files() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");

    repo.write("a.txt", "two\n");
    repo.write("b.txt", "new file\n");
    let _c2 = repo.commit("second");

    repo.ok(&["undo", &c1]);
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));
    assert!(repo.read("b.txt").is_none(), "file added after c1 should be removed");

    let history = repo.ok(&["history"]);
    assert!(history.contains(&c1));
}

#[test]
fn undo_refuses_unsaved_changes_unless_forced() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");
    repo.write("a.txt", "two\n");
    repo.commit("second");

    repo.write("a.txt", "unsaved edit\n");
    let err = repo.fails(&["undo", &c1]);
    assert!(err.contains("unsaved changes") && err.contains("a.txt"), "unexpected error: {err}");
    assert_eq!(repo.read("a.txt").as_deref(), Some("unsaved edit\n"), "file must be untouched");

    repo.ok(&["undo", &c1, "--force"]);
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));
}

#[test]
fn keep_creates_git_commit() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");

    repo.ok(&["keep", &c1]);
    assert_eq!(repo.git_log_count(), 1);
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));
}

#[test]
fn keep_refuses_unsaved_changes_unless_forced() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");
    repo.write("a.txt", "two\n");
    repo.commit("second");

    repo.write("a.txt", "unsaved edit\n");
    repo.write("stray.txt", "not saved\n");
    let err = repo.fails(&["keep", &c1]);
    assert!(err.contains("unsaved changes"), "unexpected error: {err}");
    assert_eq!(repo.read("a.txt").as_deref(), Some("unsaved edit\n"));
    assert_eq!(repo.git_log_count(), 0, "no Git commit should be made");

    repo.ok(&["keep", &c1, "--force"]);
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));
    assert!(repo.read("stray.txt").is_none());
    assert_eq!(repo.git_log_count(), 1);
}

#[test]
fn try_another_rewinds_and_clears_later_commits() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");
    repo.write("a.txt", "two\n");
    let c2 = repo.commit("second");

    let out = repo.ok(&["try-another", &c1, "--name", "Plan B", "--avoid", "do not use two"]);
    assert!(out.contains("Plan B"), "unexpected output: {out}");
    assert!(out.contains("across 1 checkpoint"), "unexpected output: {out}");
    assert_eq!(repo.read("a.txt").as_deref(), Some("one\n"));

    let history = repo.ok(&["history"]);
    let line_for = |id: &str| {
        let tag = format!("[{id}]");
        history.lines().find(|l| l.contains(&tag)).map(String::from)
    };
    let c2_line = line_for(&c2).expect("c2 missing from history");
    assert!(c2_line.contains("[CLEARED]"), "c2 should be marked cleared: {history}");
    let c1_line = line_for(&c1).expect("c1 missing from history");
    assert!(c1_line.contains("CURRENT"), "c1 should be current: {history}");
}

#[test]
fn try_another_refuses_unsaved_changes() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");
    repo.write("a.txt", "two\n");
    repo.commit("second");

    repo.write("a.txt", "unsaved edit\n");
    let err = repo.fails(&["try-another", &c1, "--name", "Plan B"]);
    assert!(err.contains("unsaved changes"), "unexpected error: {err}");
    assert_eq!(repo.read("a.txt").as_deref(), Some("unsaved edit\n"));
}

#[test]
fn mcp_survives_unknown_tool_and_reports_version() {
    let repo = TempRepo::started();
    let mut child = repo
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"nope","arguments":{{}}}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":3,"method":"ping"}}"#).unwrap();
    drop(stdin);

    let init: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(init["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));

    let bad: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(bad["result"]["isError"], true);

    let ping: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(ping["id"], 3);

    let _ = child.wait();
}

#[test]
fn start_installs_hooks_once() {
    let repo = TempRepo::started();
    repo.ok(&["start"]);
    let raw = repo.read(".claude/settings.local.json").expect("hooks file");
    let cfg: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(cfg["hooks"]["PostToolUse"].as_array().unwrap().len(), 1, "{raw}");
    assert!(raw.contains(" hook"), "{raw}");
    // The hooks file must not count as unsaved work
    let status = repo.json(&["status"]);
    assert_eq!(status["unsaved_files"].as_array().unwrap().len(), 0, "{status}");
}

#[test]
fn hook_records_tool_and_auto_checkpoints_edits() {
    let repo = TempRepo::started();
    repo.hook(serde_json::json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": "Add a greeting"
    }));
    repo.write("a.txt", "hello\n");
    let out = repo.hook(serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "s1",
        "tool_name": "Write",
        "tool_input": { "file_path": repo.path("a.txt").to_string_lossy() },
        "tool_response": { "success": true }
    }));
    assert!(out.trim().is_empty(), "unexpected hook output: {out}");

    let hist = repo.json(&["history"]);
    let commits = hist["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 1, "{hist}");
    assert_eq!(commits[0]["session_id"], "s1");
    assert_eq!(commits[0]["tool_calls"], 1);
    assert!(commits[0]["summary"].as_str().unwrap().contains("a.txt"), "{hist}");
    assert_eq!(repo.json(&["status"])["goal"], "Add a greeting");

    // A read-only tool is recorded but does not checkpoint
    repo.hook(serde_json::json!({
        "hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Read",
        "tool_input": { "file_path": "a.txt" }, "tool_response": "hello"
    }));
    assert_eq!(repo.json(&["history"])["commits"].as_array().unwrap().len(), 1);
    assert_eq!(repo.json(&["status"])["queued_tool_calls"], 1);
}

#[test]
fn repeated_failures_trigger_loop_warning() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let good = repo.commit("good start");
    let fail = || {
        repo.hook(serde_json::json!({
            "hook_event_name": "PostToolUseFailure", "session_id": "s1", "tool_name": "Bash",
            "tool_input": { "command": "cargo test" }, "error": "tests failed"
        }))
    };
    assert!(fail().trim().is_empty());
    assert!(fail().trim().is_empty());
    let third = fail();
    let v: serde_json::Value = serde_json::from_str(third.trim()).expect("block JSON");
    assert_eq!(v["decision"], "block");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("try_another") && reason.contains(&good), "{third}");

    let out = repo.json(&["record-tool", "--tool", "Bash", "--status", "error"]);
    assert!(out["warning"].is_string(), "{out}");
}

#[test]
fn budget_holds_tools_until_approved() {
    let repo = TempRepo::started();
    repo.ok(&["budget", "--tools", "1"]);
    let pre = || {
        repo.hook(serde_json::json!({
            "hook_event_name": "PreToolUse", "session_id": "s1", "tool_name": "Bash",
            "tool_input": { "command": "ls" }
        }))
    };
    assert!(pre().trim().is_empty(), "under budget must allow");
    repo.ok(&["record-tool", "--tool", "Bash"]);

    let denied = pre();
    assert!(denied.contains("\"deny\""), "expected deny: {denied}");
    let pending = repo.json(&["approvals"]);
    let list = pending["approvals"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{pending}");
    assert_eq!(list[0]["kind"], "budget");
    // Asking again must not create a duplicate request
    pre();
    assert_eq!(repo.json(&["approvals"])["approvals"].as_array().unwrap().len(), 1);

    let id = list[0]["id"].as_i64().unwrap().to_string();
    repo.ok(&["approve", &id]);
    assert!(pre().trim().is_empty(), "approved budget must allow again");
}

#[test]
fn run_records_command_and_passes_exit_code() {
    let repo = TempRepo::started();
    let out = repo.run(&["run", "--", "sh", "-c", "echo frog-out; exit 3"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stdout).contains("frog-out"));

    repo.write("a.txt", "x\n");
    let id = repo.commit("after run");
    let hist = repo.json(&["history"]);
    let c = &hist["commits"][0];
    assert_eq!(c["id"], id.as_str());
    assert_eq!(c["tool_calls"], 1);
    assert_eq!(c["failed_tools"], 1);
}

#[test]
fn commit_check_records_outcome() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let pass = commit_id(&repo.ok(&["commit", "-s", "good", "--check", "true"]));
    repo.write("a.txt", "two\n");
    let fail = commit_id(&repo.ok(&["commit", "-s", "bad", "--check", "echo broken; exit 1"]));

    let hist = repo.json(&["history"]);
    let by_id = |id: &str| {
        hist["commits"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap()
    };
    assert_eq!(by_id(&pass)["outcome"], "pass");
    assert_eq!(by_id(&fail)["outcome"], "fail");
    let text = repo.ok(&["history"]);
    assert!(text.contains("[PASS]") && text.contains("[FAIL]"), "{text}");
    assert!(repo.fails(&["commit", "-s", "x", "--outcome", "maybe"]).contains("pass' or 'fail"));
}

#[test]
fn mcp_history_tools_and_keep_approval() {
    let repo = TempRepo::started();
    repo.write("a.txt", "one\n");
    let c1 = repo.commit("first");
    repo.write("a.txt", "two\n");
    repo.commit("second");

    let mut child = repo
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |id: i64, name: &str, args: serde_json::Value| -> String {
        let req = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": args }
        });
        writeln!(stdin, "{req}").unwrap();
        let v: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(v["result"]["isError"], false, "{name} failed: {v}");
        v["result"]["content"][0]["text"].as_str().unwrap().to_string()
    };

    let list = call(1, "list_commits", serde_json::json!({}));
    assert!(list.contains(&c1) && list.contains("second"), "{list}");

    let diff = call(2, "get_diff", serde_json::json!({ "commit_id": c1 }));
    assert!(diff.contains("a.txt"), "{diff}");

    let preview = call(3, "undo", serde_json::json!({ "commit_id": c1 }));
    assert!(preview.contains("PREVIEW"), "{preview}");
    assert_eq!(repo.read("a.txt").as_deref(), Some("two\n"), "preview must not touch files");

    let req = call(4, "request_approval", serde_json::json!({ "kind": "keep" }));
    assert!(req.contains("created"), "{req}");
    drop(stdin);
    let _ = child.wait();

    let pending = repo.json(&["approvals"]);
    let id = pending["approvals"][0]["id"].as_i64().unwrap().to_string();
    repo.ok(&["approve", &id]);
    assert_eq!(repo.git_log_count(), 1);
    assert_eq!(repo.json(&["approvals"])["approvals"].as_array().unwrap().len(), 0);
}
