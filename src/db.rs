use crate::agent;
use crate::git::{self, DiffReport};
use crate::sandbox::{self, HeldActionRecord, MockReplyRule};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use uuid::Uuid;

pub const FROG_DIR: &str = ".frog";
const MARKER_START: &str = "<!-- FROG:START -->";
const MARKER_END: &str = "<!-- FROG:END -->";
const MAX_ACTIVE_TIPS: usize = 5;
const MAX_TIP_CHARS: usize = 120;
pub const MCP_SCHEMA_TOKENS_EST: usize = 720;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct StepItem {
    pub step_order: i64,
    pub action_type: String,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ToolCallInput {
    pub tool_name: String,
    pub args: Option<String>,
    pub output: Option<String>,
    pub status: Option<String>,
    pub duration_ms: Option<i64>,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ToolCallRecord {
    pub id: i64,
    pub commit_id: Option<String>,
    pub branch: String,
    pub attempt: String,
    pub call_order: i64,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub tool_name: String,
    pub args_json: Option<String>,
    pub output_text: Option<String>,
    pub status: String,
    pub duration_ms: Option<i64>,
    pub created_at: String,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentMeta {
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub session_id: Option<String>,
    /// "pass" or "fail"
    pub outcome: Option<String>,
    pub check_cmd: Option<String>,
    pub check_output: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LessonNote {
    pub id: i64,
    pub commit_id: String,
    pub dropped_attempt: Option<String>,
    pub new_attempt: Option<String>,
    pub cleared_steps: i64,
    pub note: String,
    pub in_current_path: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct CommitNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub branch: String,
    pub attempt: String,
    pub snap_tree: String,
    pub summary: String,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub lesson: Option<String>,
    pub kept_version: Option<String>,
    pub cleared: bool,
    pub in_current_path: bool,
    pub additions: i64,
    pub deletions: i64,
    pub held_count: usize,
    pub lesson_notes: Vec<LessonNote>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub created_at: String,
    pub steps: Vec<StepItem>,
    pub session_id: Option<String>,
    pub outcome: Option<String>,
    pub check_cmd: Option<String>,
    pub check_output: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ContextBudget {
    pub prompt_chars: usize,
    pub prompt_tokens_est: usize,
    pub mcp_tokens_est: usize,
    pub total_tokens_est: usize,
    pub active_tips_count: usize,
    pub max_tips: usize,
    pub cleared_commits_count: usize,
}

#[derive(Debug, Serialize)]
pub struct TryAnotherPreview {
    pub commit_id: String,
    pub cleared_commit_ids: Vec<String>,
    pub cleared_steps_count: usize,
    pub cleared_tools_count: usize,
    pub dropped_actions_count: usize,
    pub suggested_lesson: String,
}

#[derive(Debug, Serialize)]
pub struct TryAnotherResult {
    pub commit_id: String,
    pub branch: String,
    pub new_attempt: String,
    pub cleared_commits: usize,
    pub cleared_steps: usize,
    pub cleared_tools: usize,
    pub dropped_actions: usize,
    pub saved_lesson: Option<String>,
    pub fresh_chat_starter: String,
}

#[derive(Debug, Serialize)]
pub struct KeepPreview {
    pub commit_id: String,
    pub branch: String,
    pub attempt: String,
    pub ready_actions: Vec<HeldActionRecord>,
    pub skipped_other_actions_count: usize,
}

#[derive(Debug, Serialize)]
pub struct KeepOutcome {
    pub commit_id: String,
    pub branch: String,
    pub attempt: String,
    pub saved_version: bool,
    pub version_label: Option<String>,
    pub ran_actions: usize,
    pub failed_actions: usize,
    pub dropped_actions: usize,
    pub action_notes: Vec<String>,
    pub fresh_board: bool,
}

#[derive(Debug, Serialize)]
pub struct BoardPayload {
    pub repo_root: String,
    pub active_branch: String,
    pub viewed_branch: String,
    pub branches: Vec<String>,
    pub current_attempt: String,
    pub current_commit: String,
    pub current_path: Vec<String>,
    pub last_agent_name: Option<String>,
    pub last_model: Option<String>,
    pub commits: Vec<CommitNode>,
    pub queued_steps: Vec<StepItem>,
    pub queued_tool_calls: Vec<ToolCallRecord>,
    pub held_actions: Vec<HeldActionRecord>,
    pub mock_rules: Vec<MockReplyRule>,
    pub ready_actions_count: usize,
    pub copilot_note_preview: String,
    pub fresh_chat_starter: String,
    pub context_budget: ContextBudget,
    pub sessions: Vec<agent::SessionInfo>,
    pub tries: Vec<agent::TrySummary>,
    pub approvals: Vec<agent::Approval>,
    pub budget: agent::BudgetStatus,
    pub goal: Option<String>,
}

fn has_table(db: &Connection, table: &str) -> bool {
    db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![table],
        |r| r.get::<_, i64>(0),
    )
    .map(|c| c > 0)
    .unwrap_or(false)
}

fn has_column(db: &Connection, table: &str, col: &str) -> Result<bool> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({})", table))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .collect();
    Ok(cols.iter().any(|c| c == col))
}

pub fn open_db(frog_path: &Path) -> Result<Connection> {
    let db = Connection::open(frog_path.join("frog.db"))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS commits (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            branch TEXT NOT NULL DEFAULT 'main',
            attempt TEXT NOT NULL,
            snap_tree TEXT NOT NULL,
            snap_id TEXT NOT NULL,
            summary TEXT NOT NULL,
            agent_name TEXT,
            agent_version TEXT,
            model TEXT,
            prompt TEXT,
            lesson TEXT,
            kept_version TEXT,
            cleared INTEGER NOT NULL DEFAULT 0,
            additions INTEGER NOT NULL DEFAULT 0,
            deletions INTEGER NOT NULL DEFAULT 0,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS steps (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_id TEXT,
            branch TEXT NOT NULL DEFAULT 'main',
            step_order INTEGER NOT NULL,
            action_type TEXT NOT NULL,
            detail TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS tool_calls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_id TEXT,
            branch TEXT NOT NULL DEFAULT 'main',
            attempt TEXT NOT NULL DEFAULT 'First try',
            call_order INTEGER NOT NULL,
            agent_name TEXT,
            agent_version TEXT,
            model TEXT,
            tool_name TEXT NOT NULL,
            args_json TEXT,
            output_text TEXT,
            status TEXT NOT NULL DEFAULT 'ok',
            duration_ms INTEGER,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS lesson_notes (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            branch TEXT NOT NULL DEFAULT 'main',
            commit_id TEXT NOT NULL DEFAULT '',
            dropped_attempt TEXT,
            new_attempt TEXT,
            cleared_steps INTEGER NOT NULL DEFAULT 0,
            note TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS branch_state (
            branch TEXT PRIMARY KEY,
            current_attempt TEXT NOT NULL,
            current_commit TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS agent_session (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )?;

    sandbox::init_hold_tables(&db)?;
    agent::init_agent_tables(&db)?;

    // Seamless migration from earlier `moments` schema if upgrading an existing repo
    if has_table(&db, "moments") {
        let count_commits: i64 = db.query_row("SELECT COUNT(*) FROM commits", [], |r| r.get(0)).unwrap_or(0);
        if count_commits == 0 {
            let _ = db.execute(
                "INSERT OR IGNORE INTO commits (id, parent_id, branch, attempt, snap_tree, snap_id, summary, lesson, kept_version, cleared, additions, deletions, created_at)
                 SELECT id, parent_id, branch, attempt, snap_tree, snap_id, summary, lesson, kept_version, cleared, additions, deletions, created_at FROM moments",
                [],
            );
        }
    }

    for (col, def) in [
        ("agent_name", "TEXT"),
        ("agent_version", "TEXT"),
        ("model", "TEXT"),
        ("prompt", "TEXT"),
        ("session_id", "TEXT"),
        ("outcome", "TEXT"),
        ("check_cmd", "TEXT"),
        ("check_output", "TEXT"),
    ] {
        if !has_column(&db, "commits", col)? {
            db.execute(&format!("ALTER TABLE commits ADD COLUMN {} {}", col, def), [])?;
        }
    }

    if !has_column(&db, "tool_calls", "session_id")? {
        db.execute("ALTER TABLE tool_calls ADD COLUMN session_id TEXT", [])?;
    }

    if !has_column(&db, "steps", "commit_id")? {
        db.execute("ALTER TABLE steps ADD COLUMN commit_id TEXT", [])?;
        if has_column(&db, "steps", "moment_id")? {
            let _ = db.execute("UPDATE steps SET commit_id = moment_id", []);
        }
    }

    if !has_column(&db, "lesson_notes", "commit_id")? {
        db.execute("ALTER TABLE lesson_notes ADD COLUMN commit_id TEXT NOT NULL DEFAULT ''", [])?;
        if has_column(&db, "lesson_notes", "moment_id")? {
            let _ = db.execute("UPDATE lesson_notes SET commit_id = moment_id", []);
        }
    }

    if !has_column(&db, "branch_state", "current_commit")? {
        db.execute("ALTER TABLE branch_state ADD COLUMN current_commit TEXT NOT NULL DEFAULT ''", [])?;
        if has_column(&db, "branch_state", "current_moment")? {
            let _ = db.execute("UPDATE branch_state SET current_commit = current_moment", []);
        }
    }

    Ok(db)
}

pub fn record_active_agent(
    frog_path: &Path,
    agent_name: Option<&str>,
    agent_version: Option<&str>,
    model: Option<&str>,
) -> Result<()> {
    let db = open_db(frog_path)?;
    if let Some(name) = agent_name.map(str::trim).filter(|s| !s.is_empty()) {
        db.execute(
            "INSERT INTO agent_session (key, value) VALUES ('agent_name', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![name],
        )?;
    }
    if let Some(ver) = agent_version.map(str::trim).filter(|s| !s.is_empty()) {
        db.execute(
            "INSERT INTO agent_session (key, value) VALUES ('agent_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![ver],
        )?;
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        db.execute(
            "INSERT INTO agent_session (key, value) VALUES ('model', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![m],
        )?;
    }
    Ok(())
}

pub(crate) fn read_session_key(db: &Connection, key: &str) -> Option<String> {
    db.query_row(
        "SELECT value FROM agent_session WHERE key = ?1",
        params![key],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .filter(|s| !s.trim().is_empty())
}

pub fn ensure_started(repo_root: &Path, frog_path: &Path) -> Result<()> {
    if !frog_path.join("frog.db").exists() || !repo_root.join(".git").exists() {
        bail!(
            "Frog isn't set up in {}. Run `frog start` in this folder first.",
            repo_root.display()
        );
    }
    let db = open_db(frog_path)?;
    let active_branch = git::current_branch_name(repo_root)?;
    let _ = get_branch_state(&db, &active_branch)?;
    Ok(())
}

/// Files changed since the branch's current checkpoint (or HEAD, or an empty tree).
/// Returns the changed paths and a human label for what they're compared against.
pub fn unsaved_files(
    db: &Connection,
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
) -> Result<(Vec<String>, String)> {
    let (_, cur_commit) = get_branch_state(db, branch)?;
    let base_tree: Option<String> = if cur_commit.is_empty() {
        git::head_tree(repo_root)
    } else {
        db.query_row(
            "SELECT snap_tree FROM commits WHERE id = ?1",
            params![cur_commit],
            |r| r.get(0),
        )
        .optional()?
    };
    let since = if !cur_commit.is_empty() {
        format!("commit [{}]", cur_commit)
    } else if base_tree.is_some() {
        "your last Git commit".to_string()
    } else {
        "an empty repo".to_string()
    };
    let base_tree = base_tree.unwrap_or_else(|| git::EMPTY_TREE_HASH.to_string());
    let changed = git::unsaved_changes(repo_root, frog_path, branch, &base_tree)?;
    Ok((changed, since))
}

/// Refuse to overwrite working files that changed since the branch's current commit
fn guard_unsaved_changes(db: &Connection, repo_root: &Path, frog_path: &Path, branch: &str) -> Result<()> {
    let (_, cur_commit) = get_branch_state(db, branch)?;
    if cur_commit.is_empty() && git::head_tree(repo_root).is_none() {
        return Ok(());
    }
    let (changed, since) = unsaved_files(db, repo_root, frog_path, branch)?;
    if changed.is_empty() {
        return Ok(());
    }
    let mut list = changed.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if changed.len() > 5 {
        list.push_str(&format!(" (+{} more)", changed.len() - 5));
    }
    bail!(
        "You have unsaved changes since {}: {}. Save them with `frog commit -s \"...\"`, or pass --force to discard them.",
        since,
        list
    );
}

pub fn get_branch_state(db: &Connection, branch: &str) -> Result<(String, String)> {
    if let Some(row) = db
        .query_row(
            "SELECT current_attempt, current_commit FROM branch_state WHERE branch = ?1",
            params![branch],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Ok(row);
    }

    let latest: Option<(String, String)> = db
        .query_row(
            "SELECT attempt, id FROM commits WHERE branch = ?1 AND cleared = 0 ORDER BY rowid DESC LIMIT 1",
            params![branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (attempt, commit) = latest.unwrap_or_else(|| ("First try".to_string(), String::new()));
    set_branch_state(db, branch, &attempt, &commit)?;
    Ok((attempt, commit))
}

fn set_branch_state(db: &Connection, branch: &str, attempt: &str, commit_id: &str) -> Result<()> {
    db.execute(
        "INSERT INTO branch_state (branch, current_attempt, current_commit)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(branch) DO UPDATE SET
            current_attempt = excluded.current_attempt,
            current_commit = excluded.current_commit",
        params![branch, attempt, commit_id],
    )?;
    Ok(())
}

/// Set `path` (nested keys) inside a JSON file to `value`, keeping everything else.
/// Skips the write if already correct. Leaves the file alone if it isn't plain JSON (e.g. has comments).
fn merge_json_entry(file: &Path, path: &[&str], value: Value) -> Result<()> {
    let mut root: Value = match fs::read_to_string(file) {
        Ok(s) if s.trim().is_empty() => json!({}),
        Ok(s) => match serde_json::from_str(&s) {
            Ok(v) => v,
            Err(_) => return Ok(()),
        },
        Err(_) => json!({}),
    };
    if !root.is_object() {
        return Ok(());
    }
    let mut cur = &mut root;
    for (i, key) in path.iter().enumerate() {
        let obj = match cur.as_object_mut() {
            Some(o) => o,
            None => return Ok(()),
        };
        if i + 1 == path.len() {
            if obj.get(*key) == Some(&value) {
                return Ok(());
            }
            obj.insert((*key).to_string(), value);
            break;
        }
        cur = obj.entry((*key).to_string()).or_insert_with(|| json!({}));
    }
    fs::write(file, serde_json::to_string_pretty(&root)?)?;
    Ok(())
}

pub fn start_frog(repo_root: &Path, frog_path: &Path, with_hooks: bool) -> Result<bool> {
    git::ensure_local_repo_ready(repo_root)?;
    fs::create_dir_all(frog_path)?;

    let exclude_path = repo_root.join(".git/info/exclude");
    if let Some(parent) = exclude_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    for entry in [FROG_DIR, ".claude/settings.local.json"] {
        if !existing.lines().any(|l| l.trim() == entry) {
            existing = format!("{}\n{}\n", existing.trim_end(), entry);
            let _ = fs::write(&exclude_path, &existing);
        }
    }

    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let _ = get_branch_state(&db, &branch)?;

    let bin_cmd = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(String::from))
        .unwrap_or_else(|| "frog".to_string());

    let vscode_dir = repo_root.join(".vscode");
    fs::create_dir_all(&vscode_dir)?;
    merge_json_entry(
        &vscode_dir.join("mcp.json"),
        &["servers", "frog"],
        json!({ "type": "stdio", "command": bin_cmd, "args": ["mcp"] }),
    )?;
    // Let VS Code start the Frog MCP server on its own, without a manual click
    merge_json_entry(&vscode_dir.join("settings.json"), &["chat.mcp.autostart"], json!("newAndOutdated"))?;

    merge_json_entry(
        &repo_root.join(".mcp.json"),
        &["mcpServers", "frog"],
        json!({ "type": "stdio", "command": bin_cmd, "args": ["mcp"], "tools": ["*"] }),
    )?;

    let hooks_changed = if with_hooks {
        agent::install_hooks(repo_root, &bin_cmd)?
    } else {
        false
    };

    sync_copilot_helper(&db, repo_root, frog_path, &branch)?;
    Ok(hooks_changed)
}

fn parse_step_tag(raw: &str) -> (&str, &str) {
    if let Some((prefix, rest)) = raw.split_once(':') {
        let p = prefix.trim();
        let r = rest.trim();
        if !p.is_empty() && p.len() <= 10 && p.chars().all(|c| c.is_ascii_alphabetic()) && !r.is_empty() {
            return (p, r);
        }
    }
    ("did", raw.trim())
}

pub(crate) fn shorten_line(s: &str, max_chars: usize) -> String {
    let single_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let cut: String = single_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut)
    }
}

pub fn compute_current_path(db: &Connection, target_commit: &str) -> Result<Vec<String>> {
    if target_commit.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(target_commit.trim().to_string());

    while let Some(cid) = cur {
        if cid.is_empty() || !seen.insert(cid.clone()) {
            break;
        }
        let parent: Option<Option<String>> = db
            .query_row("SELECT parent_id FROM commits WHERE id = ?1", params![cid], |r| r.get(0))
            .optional()?;
        match parent {
            Some(p) => {
                chain.push(cid);
                cur = p;
            }
            None => break,
        }
    }
    chain.reverse();
    Ok(chain)
}

pub fn queue_step(repo_root: &Path, frog_path: &Path, action_type: &str, detail: &str) -> Result<i64> {
    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let next_order: i64 = db.query_row(
        "SELECT COALESCE(MAX(step_order), 0) + 1 FROM steps WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;
    db.execute(
        "INSERT INTO steps (commit_id, branch, step_order, action_type, detail) VALUES (NULL, ?1, ?2, ?3, ?4)",
        params![branch, next_order, action_type.trim(), detail.trim()],
    )?;
    Ok(next_order)
}

/// Queue a complete tool call execution record (with full arguments, output, status, duration, and agent/model)
pub fn queue_tool_call(
    repo_root: &Path,
    frog_path: &Path,
    input: &ToolCallInput,
) -> Result<i64> {
    if input.tool_name.trim().is_empty() {
        bail!("Tool name cannot be empty.");
    }
    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let (attempt, _) = get_branch_state(&db, &branch)?;

    let agent_name = input
        .agent_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "agent_name"));
    let agent_version = input
        .agent_version
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "agent_version"));
    let model = input
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "model"));

    if input.model.is_some() || input.agent_name.is_some() {
        let _ = record_active_agent(
            frog_path,
            agent_name.as_deref(),
            agent_version.as_deref(),
            model.as_deref(),
        );
    }

    let next_order: i64 = db.query_row(
        "SELECT COALESCE(MAX(call_order), 0) + 1 FROM tool_calls WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;

    let clean_status = input
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ok");

    let session_id = input
        .session_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(agent::env_session);
    if let Some(ref sid) = session_id {
        agent::touch_session(&db, sid, &branch, agent_name.as_deref())?;
    }

    db.execute(
        "INSERT INTO tool_calls (
            commit_id, branch, attempt, call_order, agent_name, agent_version, model,
            tool_name, args_json, output_text, status, duration_ms, session_id
         ) VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            branch,
            attempt,
            next_order,
            agent_name,
            agent_version,
            model,
            input.tool_name.trim(),
            input.args.as_deref().filter(|s| !s.is_empty()),
            input.output.as_deref().filter(|s| !s.is_empty()),
            clean_status,
            input.duration_ms,
            session_id
        ],
    )?;

    let id = db.last_insert_rowid();
    agent::note_tool_call(&db)?;
    Ok(id)
}

pub fn hold_external_action(
    repo_root: &Path,
    frog_path: &Path,
    kind: &str,
    method: &str,
    target: &str,
    headers: Option<&str>,
    payload: Option<&str>,
) -> Result<(i64, i64, String)> {
    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let (attempt, _) = get_branch_state(&db, &branch)?;
    let res = sandbox::hold_action(&db, &branch, &attempt, kind, method, target, headers, payload)?;
    sync_copilot_helper(&db, repo_root, frog_path, &branch)?;
    Ok(res)
}

/// True for empty or machine-made names such as "auto: edited x" or "Write /abs/path"
fn is_generic_summary(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.to_lowercase().starts_with("auto:") {
        return true;
    }
    const TOOLS: &[&str] = &[
        "edit", "write", "multiedit", "notebookedit", "create_file", "replace_string_in_file",
        "multi_replace_string_in_file", "insert_edit_into_file", "edit_file", "edit_notebook_file", "apply_patch",
    ];
    s.split_whitespace().next().map(|w| TOOLS.contains(&w.to_lowercase().as_str())).unwrap_or(false)
}

/// Readable checkpoint name from what actually changed, e.g. "Added determinant.py" or "Updated a.rs, b.rs +2 more"
fn describe_changes(changes: &DiffReport) -> String {
    if changes.files.is_empty() {
        return "Checkpoint (no file changes)".to_string();
    }
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let mut parts: Vec<String> = Vec::new();
    for status in ["Added", "Updated", "Removed"] {
        let names: Vec<String> = changes.files.iter().filter(|f| f.status == status).map(|f| base(&f.path)).collect();
        if names.is_empty() {
            continue;
        }
        let more = if names.len() > 2 { format!(" +{} more", names.len() - 2) } else { String::new() };
        parts.push(format!("{} {}{}", status, names.iter().take(2).cloned().collect::<Vec<_>>().join(", "), more));
    }
    if parts.is_empty() {
        parts.push(format!("Changed {} file(s)", changes.files.len()));
    }
    shorten_line(&parts.join(" · "), 80)
}

pub fn save_commit(
    repo_root: &Path,
    frog_path: &Path,
    summary: &str,
    explicit_steps: &[String],
    explicit_tools: &[ToolCallInput],
    lesson: Option<&str>,
    meta: &AgentMeta,
) -> Result<(String, String, String, usize, usize, usize)> {
    let outcome = match meta.outcome.as_deref().map(str::trim) {
        None | Some("") => None,
        Some("pass") => Some("pass"),
        Some("fail") => Some("fail"),
        Some(other) => bail!("Outcome must be 'pass' or 'fail', got '{}'", other),
    };
    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let (attempt, cur_commit) = get_branch_state(&db, &branch)?;

    let effective_agent = meta
        .agent_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "agent_name"));
    let effective_ver = meta
        .agent_version
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "agent_version"));
    let effective_model = meta
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_session_key(&db, "model"));

    if meta.agent_name.is_some() || meta.model.is_some() {
        let _ = record_active_agent(
            frog_path,
            effective_agent.as_deref(),
            effective_ver.as_deref(),
            effective_model.as_deref(),
        );
    }

    let parent_meta: Option<(String, String)> = if cur_commit.is_empty() {
        None
    } else {
        db.query_row(
            "SELECT snap_tree, snap_id FROM commits WHERE id = ?1",
            params![cur_commit],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };

    let parent_tree = parent_meta.as_ref().map(|(t, _)| t.as_str());
    let parent_snap = parent_meta.as_ref().map(|(_, s)| s.as_str());

    let (tree_id, snap_id) =
        git::capture_files(repo_root, frog_path, &branch, summary, parent_snap)?;

    let changes = git::changes_between_trees(repo_root, parent_tree, &tree_id, Some(&snap_id))?;
    let summary = if is_generic_summary(summary) { describe_changes(&changes) } else { summary.trim().to_string() };
    let summary = summary.as_str();
    let commit_id = Uuid::new_v4().simple().to_string()[..8].to_string();
    git::pin_commit_ref(repo_root, &branch, &commit_id, &snap_id)?;

    let parent_id_opt = if cur_commit.is_empty() { None } else { Some(cur_commit) };
    let clean_lesson = lesson
        .map(|l| shorten_line(l, MAX_TIP_CHARS))
        .filter(|l| !l.is_empty());

    // Session: explicit, then FROG_SESSION, then whoever logged the pending tool calls
    let session_id: Option<String> = meta
        .session_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(agent::env_session)
        .or_else(|| {
            db.query_row(
                "SELECT session_id FROM tool_calls WHERE commit_id IS NULL AND branch = ?1 AND session_id IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                params![branch],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
        });

    db.execute(
        "INSERT INTO commits (
            id, parent_id, branch, attempt, snap_tree, snap_id, summary,
            agent_name, agent_version, model, prompt, lesson, cleared, additions, deletions,
            session_id, outcome, check_cmd, check_output
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            commit_id,
            parent_id_opt,
            branch,
            attempt,
            tree_id,
            snap_id,
            summary.trim(),
            effective_agent,
            effective_ver,
            effective_model,
            meta.prompt.as_deref().filter(|s| !s.trim().is_empty()),
            clean_lesson,
            changes.total_additions as i64,
            changes.total_deletions as i64,
            session_id,
            outcome,
            meta.check_cmd.as_deref().filter(|s| !s.trim().is_empty()),
            meta.check_output.as_deref().filter(|s| !s.is_empty())
        ],
    )?;
    agent::note_checkpoint(&db)?;
    if let Some(ref sid) = session_id {
        agent::touch_session(&db, sid, &branch, effective_agent.as_deref())?;
    }

    let claimed_steps = db.execute(
        "UPDATE steps SET commit_id = ?1 WHERE commit_id IS NULL AND branch = ?2",
        params![commit_id, branch],
    )?;

    let mut claimed_tools = db.execute(
        "UPDATE tool_calls SET commit_id = ?1 WHERE commit_id IS NULL AND branch = ?2",
        params![commit_id, branch],
    )?;

    let mut next_tool_order: i64 = db.query_row(
        "SELECT COALESCE(MAX(call_order), 0) FROM tool_calls WHERE commit_id = ?1",
        params![commit_id],
        |r| r.get(0),
    )?;

    for t in explicit_tools {
        if !t.tool_name.trim().is_empty() {
            next_tool_order += 1;
            claimed_tools += 1;
            let st = t.status.as_deref().filter(|s| !s.is_empty()).unwrap_or("ok");
            let t_agent = t.agent_name.clone().or_else(|| effective_agent.clone());
            let t_ver = t.agent_version.clone().or_else(|| effective_ver.clone());
            let t_model = t.model.clone().or_else(|| effective_model.clone());

            db.execute(
                "INSERT INTO tool_calls (
                    commit_id, branch, attempt, call_order, agent_name, agent_version, model,
                    tool_name, args_json, output_text, status, duration_ms, session_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    commit_id,
                    branch,
                    attempt,
                    next_tool_order,
                    t_agent,
                    t_ver,
                    t_model,
                    t.tool_name.trim(),
                    t.args.as_deref().filter(|s| !s.is_empty()),
                    t.output.as_deref().filter(|s| !s.is_empty()),
                    st,
                    t.duration_ms,
                    t.session_id.clone().or_else(|| session_id.clone())
                ],
            )?;
        }
    }

    let attached_held = sandbox::attach_pending_actions_to_commit(&db, &branch, &commit_id)?;

    let mut next_order: i64 = db.query_row(
        "SELECT COALESCE(MAX(step_order), 0) FROM steps WHERE commit_id = ?1",
        params![commit_id],
        |r| r.get(0),
    )?;

    for raw in explicit_steps {
        if !raw.trim().is_empty() {
            let (kind, text) = parse_step_tag(raw);
            next_order += 1;
            db.execute(
                "INSERT INTO steps (commit_id, branch, step_order, action_type, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![commit_id, branch, next_order, kind, text],
            )?;
        }
    }

    if attached_held > 0 {
        next_order += 1;
        db.execute(
            "INSERT INTO steps (commit_id, branch, step_order, action_type, detail)
             VALUES (?1, ?2, ?3, 'hold', ?4)",
            params![
                commit_id,
                branch,
                next_order,
                format!("Held {} outside action(s) until you keep this commit", attached_held)
            ],
        )?;
    }

    if claimed_steps == 0 && next_order == 0 {
        if changes.files.is_empty() {
            db.execute(
                "INSERT INTO steps (commit_id, branch, step_order, action_type, detail)
                 VALUES (?1, ?2, 1, 'saved', ?3)",
                params![commit_id, branch, summary.trim()],
            )?;
        } else {
            for (i, f) in changes.files.iter().take(12).enumerate() {
                let detail = format!("{} {} (+{}/-{})", f.status, f.path, f.additions, f.deletions);
                db.execute(
                    "INSERT INTO steps (commit_id, branch, step_order, action_type, detail)
                     VALUES (?1, ?2, ?3, 'file', ?4)",
                    params![commit_id, branch, (i + 1) as i64, detail],
                )?;
            }
        }
    }

    set_branch_state(&db, &branch, &attempt, &commit_id)?;
    sync_copilot_helper(&db, repo_root, frog_path, &branch)?;

    Ok((
        commit_id,
        branch,
        attempt,
        changes.total_additions,
        changes.total_deletions,
        claimed_tools,
    ))
}

fn find_dropped_commits(
    db: &Connection,
    branch: &str,
    cur_commit: &str,
    cur_attempt: &str,
    target_commit_id: &str,
) -> Result<Vec<String>> {
    let old_path = compute_current_path(db, cur_commit)?;
    let new_path = compute_current_path(db, target_commit_id)?;
    let new_set: HashSet<&str> = new_path.iter().map(String::as_str).collect();

    let mut dropped: Vec<String> = old_path
        .into_iter()
        .filter(|id| !new_set.contains(id.as_str()))
        .collect();

    let mut stmt = db.prepare(
        "SELECT id, parent_id, attempt FROM commits
         WHERE branch = ?1 AND cleared = 0 AND kept_version IS NULL",
    )?;
    let branch_commits: Vec<(String, Option<String>, String)> = stmt
        .query_map(params![branch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .filter_map(Result::ok)
        .collect();

    let mut changed = true;
    while changed {
        changed = false;
        for (id, pid_opt, c_attempt) in &branch_commits {
            if id == target_commit_id || new_set.contains(id.as_str()) || dropped.contains(id) {
                continue;
            }
            if let Some(pid) = pid_opt {
                let on_dropped = dropped.contains(pid);
                let after_undo =
                    cur_commit == target_commit_id && pid == target_commit_id && c_attempt == cur_attempt;
                if on_dropped || after_undo {
                    dropped.push(id.clone());
                    changed = true;
                }
            }
        }
    }

    Ok(dropped)
}

fn summarize_dropped_try(
    db: &Connection,
    branch: &str,
    abandoned_attempt: &str,
    dropped_ids: &[String],
) -> Result<(usize, usize, usize, String)> {
    let queued_steps: i64 = db.query_row(
        "SELECT COUNT(*) FROM steps WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;
    let queued_tools: i64 = db.query_row(
        "SELECT COUNT(*) FROM tool_calls WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;
    let queued_fx: i64 = db.query_row(
        "SELECT COUNT(*) FROM held_actions WHERE commit_id IS NULL AND branch = ?1 AND status = 'held'",
        params![branch],
        |r| r.get(0),
    )?;

    let recent_failure = recent_failure_note(db, branch, abandoned_attempt)?;
    if dropped_ids.is_empty() {
        let note = recent_failure
            .map(|s| shorten_line(&format!("Don't repeat: {}", s), MAX_TIP_CHARS))
            .unwrap_or_default();
        return Ok((queued_steps as usize, queued_tools as usize, queued_fx as usize, note));
    }

    let mut goals = Vec::new();
    let mut step_total = queued_steps as usize;
    let mut tool_total = queued_tools as usize;
    let mut fx_total = queued_fx as usize;
    let mut snag: Option<String> = None;
    let mut file_hint: Option<String> = None;

    for cid in dropped_ids {
        if let Some(s) = db
            .query_row("SELECT summary FROM commits WHERE id = ?1", params![cid], |r| r.get::<_, String>(0))
            .optional()?
        {
            goals.push(s);
        }

        let c_fx: i64 = db.query_row(
            "SELECT COUNT(*) FROM held_actions WHERE commit_id = ?1 AND status = 'held'",
            params![cid],
            |r| r.get(0),
        )?;
        fx_total += c_fx as usize;

        let c_tools: i64 = db.query_row(
            "SELECT COUNT(*) FROM tool_calls WHERE commit_id = ?1",
            params![cid],
            |r| r.get(0),
        )?;
        tool_total += c_tools as usize;

        if snag.is_none() {
            if let Some((tname, out_opt)) = db
                .query_row(
                    "SELECT tool_name, output_text FROM tool_calls WHERE commit_id = ?1 AND status != 'ok' LIMIT 1",
                    params![cid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?
            {
                let msg = out_opt.map(|o| shorten_line(&o, 32)).unwrap_or_else(|| "error".into());
                snag = Some(format!("{} failed: {}", tname, msg));
            }
        }

        let mut s_stmt = db.prepare("SELECT action_type, detail FROM steps WHERE commit_id = ?1 ORDER BY step_order ASC")?;
        let c_steps: Vec<(String, String)> = s_stmt
            .query_map(params![cid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();

        step_total += c_steps.len();
        for (kind, det) in c_steps {
            let lower = det.to_lowercase();
            if snag.is_none()
                && (lower.contains("fail")
                    || lower.contains("err")
                    || lower.contains("broken")
                    || lower.contains("conflict")
                    || lower.contains("stuck"))
            {
                snag = Some(shorten_line(&det, 44));
            }
            if file_hint.is_none() && (kind == "file" || kind == "edit" || kind == "did") {
                file_hint = Some(shorten_line(&det, 34));
            }
        }
    }

    let first_goal = goals
        .first()
        .map(|s| shorten_line(s, 42))
        .unwrap_or_else(|| abandoned_attempt.to_string());

    let snag = snag.or(recent_failure);
    let draft = if let Some(err_txt) = snag {
        format!("Skip '{}' ({}); hit trouble across {} cleared step(s).", first_goal, err_txt, step_total)
    } else if let Some(f_txt) = file_hint {
        format!(
            "Skip '{}' via {} ({} cleared step(s)); try a simpler way.",
            first_goal, f_txt, step_total
        )
    } else {
        format!(
            "Skip abandoned '{}' try ('{}', {} step(s) cleared).",
            abandoned_attempt, first_goal, step_total
        )
    };

    Ok((step_total, tool_total, fx_total, shorten_line(&draft, MAX_TIP_CHARS)))
}

/// Most recent failing tool call in this try, as a short "tool failed: reason" line
fn recent_failure_note(db: &Connection, branch: &str, attempt: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT tool_name, output_text FROM tool_calls
             WHERE branch = ?1 AND attempt = ?2 AND status != 'ok' ORDER BY id DESC LIMIT 1",
            params![branch, attempt],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .map(|(tool, out)| {
            let msg = out.map(|o| shorten_line(&o, 48)).unwrap_or_else(|| "error".into());
            format!("{} failed: {}", tool, msg)
        }))
}

pub fn preview_try_another(
    _repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
) -> Result<TryAnotherPreview> {
    let db = open_db(frog_path)?;
    let branch: String = db
        .query_row("SELECT branch FROM commits WHERE id = ?1", params![commit_id], |r| r.get(0))
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let (cur_attempt, cur_commit) = get_branch_state(&db, &branch)?;
    let dropped_ids = find_dropped_commits(&db, &branch, &cur_commit, &cur_attempt, commit_id)?;
    let (cleared_steps, cleared_tools, dropped_actions, suggested) =
        summarize_dropped_try(&db, &branch, &cur_attempt, &dropped_ids)?;

    Ok(TryAnotherPreview {
        commit_id: commit_id.to_string(),
        cleared_commit_ids: dropped_ids,
        cleared_steps_count: cleared_steps,
        cleared_tools_count: cleared_tools,
        dropped_actions_count: dropped_actions,
        suggested_lesson: suggested,
    })
}

pub fn undo_to_commit(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    force: bool,
) -> Result<(String, String)> {
    let (branch, attempt, _) = undo_impl(repo_root, frog_path, commit_id, force, !force)?;
    Ok((branch, attempt))
}

fn undo_impl(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    force: bool,
    check_unsaved: bool,
) -> Result<(String, String, usize)> {
    let db = open_db(frog_path)?;
    let (target_tree, node_branch, attempt_name): (String, String, String) = db
        .query_row(
            "SELECT snap_tree, branch, attempt FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let active_branch = git::current_branch_name(repo_root)?;
    if node_branch != active_branch && !force {
        bail!(
            "Commit [{}] is on branch '{}', while your repo is currently on branch '{}'. Switch branches (`git switch {}`) or pass --force.",
            commit_id,
            node_branch,
            active_branch,
            node_branch
        );
    }

    if check_unsaved {
        guard_unsaved_changes(&db, repo_root, frog_path, &active_branch)?;
    }

    git::restore_files_to_snapshot(repo_root, frog_path, &active_branch, &target_tree)?;
    db.execute("DELETE FROM steps WHERE commit_id IS NULL AND branch = ?1", params![active_branch])?;
    db.execute("DELETE FROM tool_calls WHERE commit_id IS NULL AND branch = ?1", params![active_branch])?;
    let dropped = sandbox::drop_actions_for_commits(&db, &active_branch, &[], true)?;
    db.execute("UPDATE commits SET cleared = 0 WHERE id = ?1", params![commit_id])?;
    set_branch_state(&db, &active_branch, &attempt_name, commit_id)?;
    sync_copilot_helper(&db, repo_root, frog_path, &active_branch)?;
    Ok((active_branch, attempt_name, dropped))
}

pub fn try_another_from_commit(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    new_attempt: &str,
    lesson: Option<&str>,
    auto_note: bool,
    force: bool,
) -> Result<TryAnotherResult> {
    let active_branch = git::current_branch_name(repo_root)?;
    let preview = preview_try_another(repo_root, frog_path, commit_id)?;

    let db = open_db(frog_path)?;
    let node_branch: String = db
        .query_row("SELECT branch FROM commits WHERE id = ?1", params![commit_id], |r| r.get(0))
        .with_context(|| format!("Commit '{}' not found", commit_id))?;
    if node_branch != active_branch && !force {
        bail!(
            "Commit [{}] is on branch '{}', while your repo is currently on branch '{}'. Switch branches (`git switch {}`) or pass --force.",
            commit_id,
            node_branch,
            active_branch,
            node_branch
        );
    }
    if !force {
        guard_unsaved_changes(&db, repo_root, frog_path, &active_branch)?;
    }
    let (old_attempt, _) = get_branch_state(&db, &active_branch)?;

    for dead_id in &preview.cleared_commit_ids {
        db.execute("UPDATE commits SET cleared = 1 WHERE id = ?1", params![dead_id])?;
    }
    let dropped_fx =
        sandbox::drop_actions_for_commits(&db, &active_branch, &preview.cleared_commit_ids, true)?;

    drop(db);
    let (_, _, dropped_pending) = undo_impl(repo_root, frog_path, commit_id, true, false)?;
    let dropped_fx = dropped_fx + dropped_pending;

    let db = open_db(frog_path)?;
    let clean_attempt = new_attempt.trim();
    set_branch_state(&db, &active_branch, clean_attempt, commit_id)?;

    let effective_lesson: Option<String> = match lesson.map(str::trim) {
        Some("auto") => Some(preview.suggested_lesson.clone()).filter(|s| !s.is_empty()),
        Some(explicit) if !explicit.is_empty() => Some(shorten_line(explicit, MAX_TIP_CHARS)),
        _ if auto_note => Some(preview.suggested_lesson.clone()).filter(|s| !s.is_empty()),
        _ => None,
    };

    if let Some(ref note_text) = effective_lesson {
        db.execute(
            "INSERT INTO lesson_notes (branch, commit_id, dropped_attempt, new_attempt, cleared_steps, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                active_branch,
                commit_id,
                old_attempt,
                clean_attempt,
                preview.cleared_steps_count as i64,
                note_text
            ],
        )?;
    }

    sync_copilot_helper(&db, repo_root, frog_path, &active_branch)?;
    let starter = build_fresh_chat_starter(&db, &active_branch)?;

    Ok(TryAnotherResult {
        commit_id: commit_id.to_string(),
        branch: active_branch,
        new_attempt: clean_attempt.to_string(),
        cleared_commits: preview.cleared_commit_ids.len(),
        cleared_steps: preview.cleared_steps_count,
        cleared_tools: preview.cleared_tools_count,
        dropped_actions: dropped_fx,
        saved_lesson: effective_lesson,
        fresh_chat_starter: starter,
    })
}

pub fn delete_lesson_note(repo_root: &Path, frog_path: &Path, note_id: i64) -> Result<()> {
    let db = open_db(frog_path)?;
    db.execute("DELETE FROM lesson_notes WHERE id = ?1", params![note_id])?;
    let active_branch = git::current_branch_name(repo_root)?;
    sync_copilot_helper(&db, repo_root, frog_path, &active_branch)?;
    Ok(())
}

pub fn update_commit_lesson(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    lesson: Option<&str>,
) -> Result<()> {
    let db = open_db(frog_path)?;
    let cleaned = lesson
        .map(|s| shorten_line(s, MAX_TIP_CHARS))
        .filter(|s| !s.is_empty());
    db.execute(
        "UPDATE commits SET lesson = ?1 WHERE id = ?2",
        params![cleaned, commit_id],
    )?;
    let active_branch = git::current_branch_name(repo_root)?;
    sync_copilot_helper(&db, repo_root, frog_path, &active_branch)?;
    Ok(())
}

pub fn preview_keep(
    _repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
) -> Result<KeepPreview> {
    let db = open_db(frog_path)?;
    let (branch, attempt_name): (String, String) = db
        .query_row(
            "SELECT branch, attempt FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let (_, cur_commit) = get_branch_state(&db, &branch)?;
    let path = compute_current_path(&db, commit_id)?;
    let ready = sandbox::list_kept_held_actions(
        &db,
        &branch,
        &path,
        &attempt_name,
        cur_commit == commit_id,
    )?;

    let all_branch_fx = sandbox::list_branch_actions(&db, &branch, &path, &attempt_name)?;
    let ready_ids: HashSet<i64> = ready.iter().map(|e| e.id).collect();
    let skipped_count = all_branch_fx
        .iter()
        .filter(|e| !ready_ids.contains(&e.id) && (e.status == "held" || e.status == "dropped"))
        .count();

    Ok(KeepPreview {
        commit_id: commit_id.to_string(),
        branch,
        attempt: attempt_name,
        ready_actions: ready,
        skipped_other_actions_count: skipped_count,
    })
}

pub fn keep_commit_work(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    note: Option<&str>,
    record_commit: bool,
    run_held: bool,
    fresh_board: bool,
    force: bool,
) -> Result<KeepOutcome> {
    let db = open_db(frog_path)?;
    let (target_tree, node_branch, attempt_name, summary): (String, String, String, String) = db
        .query_row(
            "SELECT snap_tree, branch, attempt, summary FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let active_branch = git::current_branch_name(repo_root)?;
    if node_branch != active_branch && !force {
        bail!(
            "Commit [{}] is on branch '{}', while your repo is currently on branch '{}'. Switch branches (`git switch {}`) or pass --force.",
            commit_id,
            node_branch,
            active_branch,
            node_branch
        );
    }

    if !force {
        guard_unsaved_changes(&db, repo_root, frog_path, &active_branch)?;
    }

    let (_, cur_commit) = get_branch_state(&db, &active_branch)?;
    let path = compute_current_path(&db, commit_id)?;
    let ready_actions = sandbox::list_kept_held_actions(
        &db,
        &active_branch,
        &path,
        &attempt_name,
        cur_commit == commit_id,
    )?;

    let save_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&summary);

    let save_res = git::keep_snapshot_in_repo(
        repo_root,
        frog_path,
        &active_branch,
        &target_tree,
        record_commit,
        save_note,
    )?;

    let exec_summary = if run_held && !ready_actions.is_empty() {
        sandbox::run_held_actions(repo_root, &db, &ready_actions)?
    } else {
        sandbox::RunActionsSummary::default()
    };

    let dropped_fx = if run_held || fresh_board {
        sandbox::drop_other_path_actions(&db, &active_branch)?
    } else {
        0
    };

    db.execute("DELETE FROM steps WHERE commit_id IS NULL AND branch = ?1", params![active_branch])?;
    db.execute("DELETE FROM tool_calls WHERE commit_id IS NULL AND branch = ?1", params![active_branch])?;

    if fresh_board {
        db.execute("DELETE FROM steps WHERE branch = ?1", params![active_branch])?;
        db.execute("DELETE FROM tool_calls WHERE branch = ?1", params![active_branch])?;
        db.execute("DELETE FROM lesson_notes WHERE branch = ?1", params![active_branch])?;
        db.execute("DELETE FROM held_actions WHERE branch = ?1", params![active_branch])?;
        db.execute("DELETE FROM commits WHERE branch = ?1", params![active_branch])?;
        set_branch_state(&db, &active_branch, "First try", "")?;
        git::clear_branch_snapshots(repo_root, frog_path, &active_branch);
    } else {
        let badge = save_res
            .snapshot_label
            .clone()
            .unwrap_or_else(|| "ready".to_string());
        db.execute(
            "UPDATE commits SET kept_version = ?1, cleared = 0 WHERE id = ?2",
            params![badge, commit_id],
        )?;
        set_branch_state(&db, &active_branch, &attempt_name, commit_id)?;
    }
    let _ = agent::close_approvals(&db, "keep", commit_id, true, "Kept");

    sync_copilot_helper(&db, repo_root, frog_path, &active_branch)?;

    Ok(KeepOutcome {
        commit_id: commit_id.to_string(),
        branch: active_branch,
        attempt: attempt_name,
        saved_version: save_res.saved_snapshot,
        version_label: save_res.snapshot_label,
        ran_actions: exec_summary.completed,
        failed_actions: exec_summary.failed,
        dropped_actions: dropped_fx,
        action_notes: exec_summary.notes,
        fresh_board,
    })
}

pub(crate) fn collect_path_tips(db: &Connection, branch: &str, path: &[String]) -> Result<Vec<String>> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let path_set: HashSet<&str> = path.iter().map(String::as_str).collect();
    let mut tips: Vec<String> = Vec::new();

    let mut l_stmt = db.prepare(
        "SELECT commit_id, note FROM lesson_notes WHERE branch = ?1 ORDER BY id DESC",
    )?;
    let l_rows: Vec<(String, String)> = l_stmt
        .query_map(params![branch], |r| Ok((r.get(0)?, r.get(1)?)))?
        .filter_map(Result::ok)
        .collect();

    for (cid, note) in l_rows {
        if path_set.contains(cid.as_str()) && !tips.contains(&note) {
            tips.push(note);
            if tips.len() >= MAX_ACTIVE_TIPS {
                return Ok(tips);
            }
        }
    }

    for cid in path.iter().rev() {
        if let Some(Some(l)) = db
            .query_row(
                "SELECT lesson FROM commits WHERE id = ?1",
                params![cid],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
        {
            if !l.is_empty() && !tips.contains(&l) {
                tips.push(l);
                if tips.len() >= MAX_ACTIVE_TIPS {
                    break;
                }
            }
        }
    }

    Ok(tips)
}

fn build_copilot_block(db: &Connection, branch: &str) -> Result<(String, usize)> {
    let (attempt, cur_commit) = get_branch_state(db, branch)?;
    let path = compute_current_path(db, &cur_commit)?;

    let summary: String = if cur_commit.is_empty() {
        "starting fresh".to_string()
    } else {
        db.query_row("SELECT summary FROM commits WHERE id = ?1", params![cur_commit], |r| r.get(0))
            .map(|s: String| shorten_line(&s, 80))
            .unwrap_or_else(|_| "in progress".to_string())
    };

    let held_cnt = sandbox::list_kept_held_actions(db, branch, &path, &attempt, true)?.len();
    let tips = collect_path_tips(db, branch, &path)?;
    let tips_count = tips.len();

    let tips_section = if tips.is_empty() {
        String::new()
    } else {
        let bullets = tips.iter().map(|t| format!("- {}", t)).collect::<Vec<_>>().join("\n");
        format!("\nThings to avoid from earlier tries:\n{}", bullets)
    };

    let commit_label = if cur_commit.is_empty() { "start" } else { &cur_commit };
    let block = format!(
        "{start}\n\
         ## Frog Helper [branch:{branch} | try:{attempt} | commit:{commit} | held:{held}]\n\
         Current progress: {summary}\n\
         How to work: Call `save_commit` when a step works (pass `outcome` pass/fail if you ran tests). Call `hold_action` before outside requests or risky commands. Use `list_commits`/`get_diff` to review, `undo` (preview first) to roll back, `try_another` when stuck, and `request_approval` to ask the user to keep the run.{tips}\n\
         {end}",
        start = MARKER_START,
        branch = branch,
        attempt = attempt,
        commit = commit_label,
        held = held_cnt,
        summary = summary,
        tips = tips_section,
        end = MARKER_END
    );

    Ok((block, tips_count))
}

fn build_fresh_chat_starter(db: &Connection, branch: &str) -> Result<String> {
    let (attempt, cur_commit) = get_branch_state(db, branch)?;
    let path = compute_current_path(db, &cur_commit)?;

    let mut recent_lines = Vec::new();
    for cid in path.iter().rev().take(3).rev() {
        if let Some(s) = db
            .query_row("SELECT summary FROM commits WHERE id = ?1", params![cid], |r| r.get::<_, String>(0))
            .optional()?
        {
            recent_lines.push(format!("  - [{}] {}", cid, shorten_line(&s, 70)));
        }
    }

    let tips = collect_path_tips(db, branch, &path)?;
    let tips_block = if tips.is_empty() {
        "  - None".to_string()
    } else {
        tips.iter().map(|t| format!("  - {}", t)).collect::<Vec<_>>().join("\n")
    };

    Ok(format!(
        "Let's continue on repo branch `{branch}` in Frog try \"{attempt}\" (from commit {commit}).\n\
         Messy steps after this commit were cleared and files were restored.\n\
         Saved commits so far:\n{recent}\n\
         Notes to avoid repeating:\n{tips}\n\
         Next, let's ",
        branch = branch,
        attempt = attempt,
        commit = if cur_commit.is_empty() { "start" } else { &cur_commit },
        recent = if recent_lines.is_empty() { "  - Fresh start".to_string() } else { recent_lines.join("\n") },
        tips = tips_block
    ))
}

pub fn sync_copilot_helper(
    db: &Connection,
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
) -> Result<()> {
    let (block, _) = build_copilot_block(db, branch)?;
    fs::write(frog_path.join("current-progress.md"), &block)?;

    let starter = build_fresh_chat_starter(db, branch)?;
    fs::write(frog_path.join("fresh-chat.md"), &starter)?;

    let github_dir = repo_root.join(".github");
    fs::create_dir_all(&github_dir)?;
    let instructions_path = github_dir.join("copilot-instructions.md");

    let updated = if let Ok(existing) = fs::read_to_string(&instructions_path) {
        if let (Some(s_idx), Some(e_idx)) = (existing.find(MARKER_START), existing.find(MARKER_END)) {
            let mut buf = String::new();
            buf.push_str(&existing[..s_idx]);
            buf.push_str(&block);
            buf.push_str(&existing[e_idx + MARKER_END.len()..]);
            buf
        } else {
            format!("{}\n\n{}\n", existing.trim_end(), block)
        }
    } else {
        format!("{}\n", block)
    };

    fs::write(instructions_path, updated)?;
    Ok(())
}

pub fn get_changes_for_commits(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    compare_commit_id: Option<&str>,
) -> Result<DiffReport> {
    let db = open_db(frog_path)?;
    let (parent_id, target_tree, target_snap): (Option<String>, String, String) = db
        .query_row(
            "SELECT parent_id, snap_tree, snap_id FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let base_tree: Option<String> = if let Some(explicit_base) = compare_commit_id.filter(|s| !s.is_empty()) {
        db.query_row("SELECT snap_tree FROM commits WHERE id = ?1", params![explicit_base], |r| r.get(0))
            .optional()?
    } else if let Some(pid) = parent_id {
        db.query_row("SELECT snap_tree FROM commits WHERE id = ?1", params![pid], |r| r.get(0))
            .optional()?
    } else {
        None
    };

    git::changes_between_trees(repo_root, base_tree.as_deref(), &target_tree, Some(&target_snap))
}

pub fn open_changes_in_vscode(
    repo_root: &Path,
    frog_path: &Path,
    commit_id: &str,
    compare_commit_id: Option<&str>,
    only_file: Option<&str>,
    async_multi: bool,
) -> Result<(usize, bool)> {
    let db = open_db(frog_path)?;
    let (parent_id, target_tree, target_snap): (Option<String>, String, String) = db
        .query_row(
            "SELECT parent_id, snap_tree, snap_id FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .with_context(|| format!("Commit '{}' not found", commit_id))?;

    let (before_label, before_tree): (String, Option<String>) =
        if let Some(explicit_base) = compare_commit_id.map(str::trim).filter(|s| !s.is_empty()) {
            let tree: Option<String> = db
                .query_row("SELECT snap_tree FROM commits WHERE id = ?1", params![explicit_base], |r| r.get(0))
                .optional()?;
            if tree.is_none() {
                bail!("Comparison commit '{}' not found", explicit_base);
            }
            (explicit_base.to_string(), tree)
        } else if let Some(pid) = parent_id {
            let tree: Option<String> = db
                .query_row("SELECT snap_tree FROM commits WHERE id = ?1", params![pid], |r| r.get(0))
                .optional()?;
            (pid, tree)
        } else {
            ("start".to_string(), None)
        };

    git::launch_vscode_comparison(
        repo_root,
        frog_path,
        &before_label,
        commit_id,
        before_tree.as_deref(),
        &target_tree,
        Some(&target_snap),
        only_file,
        async_multi,
    )
}

fn map_tool_row(r: &rusqlite::Row) -> rusqlite::Result<ToolCallRecord> {
    Ok(ToolCallRecord {
        id: r.get(0)?,
        commit_id: r.get(1)?,
        branch: r.get(2)?,
        attempt: r.get(3)?,
        call_order: r.get(4)?,
        agent_name: r.get(5)?,
        agent_version: r.get(6)?,
        model: r.get(7)?,
        tool_name: r.get(8)?,
        args_json: r.get(9)?,
        output_text: r.get(10)?,
        status: r.get(11)?,
        duration_ms: r.get(12)?,
        created_at: r.get(13)?,
        session_id: r.get(14)?,
    })
}

pub fn build_board_payload(
    repo_root: &Path,
    frog_path: &Path,
    requested_branch: Option<&str>,
) -> Result<BoardPayload> {
    let db = open_db(frog_path)?;
    let active_branch = git::current_branch_name(repo_root)?;
    let mut branches = git::list_branches(repo_root, &active_branch);

    let mut b_stmt = db.prepare("SELECT DISTINCT branch FROM commits")?;
    let recorded_branches: Vec<String> = b_stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .filter_map(Result::ok)
        .collect();
    for rb in recorded_branches {
        if !branches.contains(&rb) {
            branches.push(rb);
        }
    }

    let viewed_branch = requested_branch
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&active_branch)
        .to_string();

    let _ = sync_copilot_helper(&db, repo_root, frog_path, &active_branch);

    let (current_attempt, current_commit) = get_branch_state(&db, &viewed_branch)?;
    let current_path = compute_current_path(&db, &current_commit)?;
    let path_set: HashSet<&str> = current_path.iter().map(String::as_str).collect();

    let held_actions = sandbox::list_branch_actions(&db, &viewed_branch, &current_path, &current_attempt)?;
    let ready_actions_count = held_actions
        .iter()
        .filter(|e| e.status == "held" && e.in_current_path)
        .count();

    let mut action_counts_by_commit: HashMap<String, usize> = HashMap::new();
    for act in &held_actions {
        if let Some(ref cid) = act.commit_id {
            *action_counts_by_commit.entry(cid.clone()).or_insert(0) += 1;
        }
    }

    let mut ln_stmt = db.prepare(
        "SELECT id, commit_id, dropped_attempt, new_attempt, cleared_steps, note
         FROM lesson_notes WHERE branch = ?1 ORDER BY id DESC",
    )?;
    let mut notes_by_commit: HashMap<String, Vec<LessonNote>> = HashMap::new();
    let ln_rows = ln_stmt.query_map(params![viewed_branch], |r| {
        let cid: String = r.get(1)?;
        let in_p = path_set.contains(cid.as_str());
        Ok(LessonNote {
            id: r.get(0)?,
            commit_id: cid,
            dropped_attempt: r.get(2)?,
            new_attempt: r.get(3)?,
            cleared_steps: r.get(4)?,
            note: r.get(5)?,
            in_current_path: in_p,
        })
    })?;
    for ln in ln_rows.flatten() {
        notes_by_commit.entry(ln.commit_id.clone()).or_default().push(ln);
    }

    let mut tc_stmt = db.prepare(
        "SELECT id, commit_id, branch, attempt, call_order, agent_name, agent_version, model,
                tool_name, args_json, output_text, status, duration_ms, created_at, session_id
         FROM tool_calls WHERE branch = ?1 ORDER BY call_order ASC, id ASC",
    )?;
    let mut tools_by_commit: HashMap<String, Vec<ToolCallRecord>> = HashMap::new();
    let mut queued_tool_calls: Vec<ToolCallRecord> = Vec::new();
    for tc in tc_stmt.query_map(params![viewed_branch], map_tool_row)?.flatten() {
        if let Some(ref cid) = tc.commit_id {
            tools_by_commit.entry(cid.clone()).or_default().push(tc);
        } else {
            queued_tool_calls.push(tc);
        }
    }

    let mut stmt = db.prepare(
        "SELECT id, parent_id, branch, attempt, snap_tree, summary, agent_name, agent_version, model, prompt,
                lesson, kept_version, cleared, additions, deletions, created_at
         FROM commits WHERE branch = ?1 ORDER BY rowid ASC",
    )?;
    let raw_commits: Vec<(
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
        i64,
        i64,
        String,
    )> = stmt
        .query_map(params![viewed_branch], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
                r.get(15)?,
            ))
        })?
        .filter_map(Result::ok)
        .collect();

    let mut step_stmt = db.prepare(
        "SELECT step_order, action_type, detail, created_at FROM steps WHERE commit_id = ?1 ORDER BY step_order ASC",
    )?;
    type Extra = (Option<String>, Option<String>, Option<String>, Option<String>);
    let mut extra_stmt = db.prepare(
        "SELECT id, session_id, outcome, check_cmd, check_output FROM commits WHERE branch = ?1",
    )?;
    let mut extras: HashMap<String, Extra> = extra_stmt
        .query_map(params![viewed_branch], |r| {
            Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        })?
        .filter_map(Result::ok)
        .collect();
    let mut commits = Vec::new();
    let mut cleared_commits_count = 0usize;

    for (
        id,
        parent_id,
        c_branch,
        attempt,
        snap_tree,
        summary,
        agent_name,
        agent_version,
        model,
        prompt,
        lesson,
        kept_version,
        cleared_int,
        additions,
        deletions,
        created_at,
    ) in raw_commits
    {
        let steps: Vec<StepItem> = step_stmt
            .query_map(params![id], |r| {
                Ok(StepItem {
                    step_order: r.get(0)?,
                    action_type: r.get(1)?,
                    detail: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        let in_path = path_set.contains(id.as_str());
        let is_cleared = cleared_int != 0 && !in_path;
        if is_cleared {
            cleared_commits_count += 1;
        }

        let held_count = action_counts_by_commit.get(&id).copied().unwrap_or(0);
        let l_notes = notes_by_commit.remove(&id).unwrap_or_default();
        let t_calls = tools_by_commit.remove(&id).unwrap_or_default();
        let (session_id, outcome, check_cmd, check_output) = extras.remove(&id).unwrap_or_default();

        commits.push(CommitNode {
            id,
            parent_id,
            branch: c_branch,
            attempt,
            snap_tree,
            summary,
            agent_name,
            agent_version,
            model,
            prompt,
            lesson,
            kept_version,
            cleared: is_cleared,
            in_current_path: in_path,
            additions,
            deletions,
            held_count,
            lesson_notes: l_notes,
            tool_calls: t_calls,
            created_at,
            steps,
            session_id,
            outcome,
            check_cmd,
            check_output,
        });
    }

    let mut q_stmt = db.prepare(
        "SELECT step_order, action_type, detail, created_at FROM steps
         WHERE commit_id IS NULL AND branch = ?1 ORDER BY step_order ASC",
    )?;
    let queued_steps: Vec<StepItem> = q_stmt
        .query_map(params![viewed_branch], |r| {
            Ok(StepItem {
                step_order: r.get(0)?,
                action_type: r.get(1)?,
                detail: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?
        .filter_map(Result::ok)
        .collect();

    let mock_rules = sandbox::list_mock_rules(&db)?;
    let (preview, tips_count) = build_copilot_block(&db, &viewed_branch)?;
    let starter = build_fresh_chat_starter(&db, &viewed_branch)?;
    let prompt_chars = preview.len();
    let prompt_tokens_est = (prompt_chars + 3) / 4;
    let sessions = agent::list_sessions(&db, &viewed_branch)?;
    let tries = agent::compare_tries(&db, &viewed_branch)?;
    let goal = agent::current_goal(&db, &viewed_branch);

    Ok(BoardPayload {
        repo_root: repo_root.to_string_lossy().to_string(),
        active_branch,
        viewed_branch,
        branches,
        current_attempt,
        current_commit,
        current_path,
        last_agent_name: read_session_key(&db, "agent_name"),
        last_model: read_session_key(&db, "model"),
        commits,
        queued_steps,
        queued_tool_calls,
        held_actions,
        mock_rules,
        ready_actions_count,
        copilot_note_preview: preview,
        fresh_chat_starter: starter,
        context_budget: ContextBudget {
            prompt_chars,
            prompt_tokens_est,
            mcp_tokens_est: MCP_SCHEMA_TOKENS_EST,
            total_tokens_est: prompt_tokens_est + MCP_SCHEMA_TOKENS_EST,
            active_tips_count: tips_count,
            max_tips: MAX_ACTIVE_TIPS,
            cleared_commits_count,
        },
        sessions,
        tries,
        approvals: agent::list_approvals(&db, false)?,
        budget: agent::budget_status(&db)?,
        goal,
    })
}

pub fn build_compact_check(
    repo_root: &Path,
    frog_path: &Path,
    target_commit_id: Option<&str>,
) -> Result<String> {
    let db = open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;

    if let Some(cid) = target_commit_id.filter(|s| !s.trim().is_empty()) {
        let (attempt, summary, agent, model, lesson, cleared, adds, dels): (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            i64,
            i64,
        ) = db
            .query_row(
                "SELECT attempt, summary, agent_name, model, lesson, cleared, additions, deletions FROM commits WHERE id = ?1",
                params![cid],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .with_context(|| format!("Commit '{}' not found", cid))?;

        let mut s_stmt = db.prepare("SELECT action_type, detail FROM steps WHERE commit_id = ?1 ORDER BY step_order ASC")?;
        let steps: Vec<String> = s_stmt
            .query_map(params![cid], |r| Ok(format!("{}:{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .collect();

        let mut t_stmt = db.prepare("SELECT tool_name, status FROM tool_calls WHERE commit_id = ?1 ORDER BY call_order ASC")?;
        let tools: Vec<String> = t_stmt
            .query_map(params![cid], |r| Ok(format!("{}({})", r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .collect();

        let mut out = format!(
            "commit={} try=\"{}\" agent=\"{}\" model=\"{}\" cleared={} files=+{}/-{} msg=\"{}\"\nsteps={}\ntools={}",
            cid,
            attempt,
            agent.unwrap_or_else(|| "unknown".into()),
            model.unwrap_or_else(|| "unknown".into()),
            cleared != 0,
            adds,
            dels,
            summary,
            steps.join(" | "),
            if tools.is_empty() { "none".into() } else { tools.join(", ") }
        );
        if let Some(l) = lesson {
            out.push_str(&format!("\navoid={}", l));
        }
        return Ok(out);
    }

    let (attempt, cur) = get_branch_state(&db, &branch)?;
    let path = compute_current_path(&db, &cur)?;
    let held_cnt = sandbox::list_kept_held_actions(&db, &branch, &path, &attempt, true)?.len();
    let queued_tools: i64 = db.query_row(
        "SELECT COUNT(*) FROM tool_calls WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;

    let mut recent = Vec::new();
    for cid in path.iter().rev().take(4) {
        if let Some((a, s, add_c, del_c)) = db
            .query_row(
                "SELECT attempt, summary, additions, deletions FROM commits WHERE id = ?1",
                params![cid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)),
            )
            .optional()?
        {
            recent.push(format!("{}[\"{}\",\"{}\",+{}/-{}]", cid, a, shorten_line(&s, 34), add_c, del_c));
        }
    }

    let tips = collect_path_tips(&db, &branch, &path)?;

    Ok(format!(
        "branch={} try=\"{}\" active_commit={} queued_tools={} held={}\npath: {}\navoid: {}",
        branch,
        attempt,
        if cur.is_empty() { "start" } else { &cur },
        queued_tools,
        held_cnt,
        if recent.is_empty() { "start".into() } else { recent.join(" → ") },
        if tips.is_empty() { "none".into() } else { tips.join(" ; ") }
    ))
}

#[derive(Debug, Serialize, Clone)]
pub struct CommitSummary {
    pub id: String,
    pub parent_id: Option<String>,
    pub branch: String,
    pub attempt: String,
    pub summary: String,
    pub agent_name: Option<String>,
    pub model: Option<String>,
    pub lesson: Option<String>,
    pub kept_version: Option<String>,
    pub cleared: bool,
    pub current: bool,
    pub in_current_path: bool,
    pub additions: i64,
    pub deletions: i64,
    pub tool_calls: i64,
    pub failed_tools: i64,
    pub session_id: Option<String>,
    pub outcome: Option<String>,
    pub created_at: String,
}

/// Checkpoints newest-first, for the current branch (or every branch)
pub fn list_commits(repo_root: &Path, frog_path: &Path, all_branches: bool) -> Result<Vec<CommitSummary>> {
    let db = open_db(frog_path)?;
    let active_branch = git::current_branch_name(repo_root)?;
    let (_, cur_commit) = get_branch_state(&db, &active_branch)?;
    let path = compute_current_path(&db, &cur_commit)?;
    let path_set: HashSet<&str> = path.iter().map(String::as_str).collect();

    let cols = "c.id, c.parent_id, c.branch, c.attempt, c.summary, c.agent_name, c.model, c.lesson, c.kept_version,
                c.cleared, c.additions, c.deletions, c.session_id, c.outcome, c.created_at,
                (SELECT COUNT(*) FROM tool_calls t WHERE t.commit_id = c.id),
                (SELECT COUNT(*) FROM tool_calls t WHERE t.commit_id = c.id AND t.status != 'ok')";
    let sql = if all_branches {
        format!("SELECT {} FROM commits c ORDER BY c.rowid DESC", cols)
    } else {
        format!("SELECT {} FROM commits c WHERE c.branch = ?1 ORDER BY c.rowid DESC", cols)
    };
    let mut stmt = db.prepare(&sql)?;
    let mapper = |r: &rusqlite::Row| {
        let id: String = r.get(0)?;
        let branch: String = r.get(2)?;
        let cleared_raw: i64 = r.get(9)?;
        let on_path = branch == active_branch && path_set.contains(id.as_str());
        Ok(CommitSummary {
            current: id == cur_commit && branch == active_branch,
            in_current_path: on_path,
            cleared: cleared_raw != 0 && !on_path,
            id,
            parent_id: r.get(1)?,
            branch,
            attempt: r.get(3)?,
            summary: r.get(4)?,
            agent_name: r.get(5)?,
            model: r.get(6)?,
            lesson: r.get(7)?,
            kept_version: r.get(8)?,
            additions: r.get(10)?,
            deletions: r.get(11)?,
            session_id: r.get(12)?,
            outcome: r.get(13)?,
            created_at: r.get(14)?,
            tool_calls: r.get(15)?,
            failed_tools: r.get(16)?,
        })
    };
    let rows: Vec<CommitSummary> = if all_branches {
        stmt.query_map([], mapper)?.filter_map(Result::ok).collect()
    } else {
        stmt.query_map(params![active_branch], mapper)?.filter_map(Result::ok).collect()
    };
    Ok(rows)
}

pub fn format_history(repo_root: &Path, frog_path: &Path, all_branches: bool) -> Result<String> {
    let active_branch = git::current_branch_name(repo_root)?;
    let rows = list_commits(repo_root, frog_path, all_branches)?;
    let mut out = format!(
        "--- Frog Commit Log [repo: {} | branch: {}] ---\n",
        repo_root.display(),
        active_branch
    );
    for c in rows {
        let cur_tag = if c.current { " <-- CURRENT" } else { "" };
        let kept_tag = c.kept_version.map(|v| format!(" [KEPT: {}]", v)).unwrap_or_default();
        let cleared_tag = if c.cleared { " [CLEARED]" } else { "" };
        let outcome_tag = match c.outcome.as_deref() {
            Some("pass") => " [PASS]",
            Some("fail") => " [FAIL]",
            _ => "",
        };
        let agent_str = match (c.agent_name, c.model) {
            (Some(a), Some(m)) => format!(" agent:{}/{}", a, m),
            (Some(a), None) => format!(" agent:{}", a),
            (None, Some(m)) => format!(" model:{}", m),
            _ => String::new(),
        };
        out.push_str(&format!(
            "* [{}] branch:{} try:\"{}\" after:{}{} tools:{} (+{}/-{} lines){}{}{}{}\n    {}\n",
            c.id,
            c.branch,
            c.attempt,
            c.parent_id.unwrap_or_else(|| "start".into()),
            agent_str,
            c.tool_calls,
            c.additions,
            c.deletions,
            outcome_tag,
            kept_tag,
            cleared_tag,
            cur_tag,
            c.summary
        ));
        if let Some(l) = c.lesson {
            out.push_str(&format!("    Avoid: {}\n", l));
        }
    }
    Ok(out)
}