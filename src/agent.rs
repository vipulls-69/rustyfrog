//! Agent-facing features: sessions, goals, hooks, `frog run`, loop detection,
//! budgets, approvals, try comparison and status reports.

use crate::db::{self, AgentMeta, ToolCallInput};
use crate::git;
use crate::sandbox;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_RECORDED_CHARS: usize = 4000;
const LOOP_FAILS: usize = 3;
const HOOK_EVENTS: &[(&str, bool)] = &[
    ("SessionStart", false),
    ("UserPromptSubmit", false),
    ("PreToolUse", true),
    ("PostToolUse", true),
];

pub fn init_agent_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            branch TEXT NOT NULL DEFAULT 'main',
            agent_name TEXT,
            goal TEXT,
            started_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            last_seen DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS approvals (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL,
            ref_id TEXT NOT NULL DEFAULT '',
            note TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            result TEXT,
            session_id TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            decided_at DATETIME
        );",
    )?;
    Ok(())
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn set_key(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO agent_session (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn key_i64(db: &Connection, key: &str) -> Option<i64> {
    db::read_session_key(db, key).and_then(|v| v.parse().ok())
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{}\n…(truncated)", cut)
    }
}

fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().skip(n - max).collect();
        format!("…{}", cut)
    }
}

// ---------------------------------------------------------------- sessions

#[derive(Debug, Serialize, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub short_id: String,
    pub agent_name: Option<String>,
    pub goal: Option<String>,
    pub started_at: String,
    pub last_seen: String,
    pub tool_calls: i64,
    pub failed_tools: i64,
    pub checkpoints: i64,
}

/// Session id for CLI commands, taken from `FROG_SESSION`
pub fn env_session() -> Option<String> {
    std::env::var("FROG_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn touch_session(db: &Connection, id: &str, branch: &str, agent_name: Option<&str>) -> Result<()> {
    db.execute(
        "INSERT INTO sessions (id, branch, agent_name) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET last_seen = CURRENT_TIMESTAMP, branch = excluded.branch,
             agent_name = COALESCE(excluded.agent_name, sessions.agent_name)",
        params![id, branch, agent_name],
    )?;
    Ok(())
}

/// Set the goal for a run. The branch-level goal is what the UI shows; the
/// session goal is kept per agent chat. With `overwrite=false` only empty goals are filled.
pub fn set_goal(db: &Connection, branch: &str, session_id: Option<&str>, goal: &str, overwrite: bool) -> Result<()> {
    let goal = db::shorten_line(goal, 200);
    if goal.is_empty() {
        return Ok(());
    }
    let key = format!("goal.{}", branch);
    if overwrite || db::read_session_key(db, &key).is_none() {
        set_key(db, &key, &goal)?;
    }
    if let Some(sid) = session_id {
        touch_session(db, sid, branch, None)?;
        db.execute(
            "UPDATE sessions SET goal = ?1 WHERE id = ?2 AND (?3 OR goal IS NULL OR goal = '')",
            params![goal, sid, overwrite],
        )?;
    }
    Ok(())
}

pub fn current_goal(db: &Connection, branch: &str) -> Option<String> {
    db::read_session_key(db, &format!("goal.{}", branch))
}

pub fn list_sessions(db: &Connection, branch: &str) -> Result<Vec<SessionInfo>> {
    let mut stmt = db.prepare(
        "SELECT s.id, s.agent_name, s.goal, s.started_at, s.last_seen,
                (SELECT COUNT(*) FROM tool_calls t WHERE t.session_id = s.id),
                (SELECT COUNT(*) FROM tool_calls t WHERE t.session_id = s.id AND t.status != 'ok'),
                (SELECT COUNT(*) FROM commits c WHERE c.session_id = s.id)
         FROM sessions s WHERE s.branch = ?1 ORDER BY s.last_seen DESC LIMIT 20",
    )?;
    let rows = stmt
        .query_map(params![branch], |r| {
            let id: String = r.get(0)?;
            let short_id = id
                .trim_start_matches("mcp-")
                .chars()
                .take(8)
                .collect::<String>();
            Ok(SessionInfo {
                short_id,
                id,
                agent_name: r.get(1)?,
                goal: r.get(2)?,
                started_at: r.get(3)?,
                last_seen: r.get(4)?,
                tool_calls: r.get(5)?,
                failed_tools: r.get(6)?,
                checkpoints: r.get(7)?,
            })
        })?
        .filter_map(Result::ok)
        .collect();
    Ok(rows)
}

// ---------------------------------------------------------------- budget

#[derive(Debug, Serialize, Clone, Default)]
pub struct BudgetStatus {
    pub enabled: bool,
    pub max_tools: Option<i64>,
    pub max_checkpoints: Option<i64>,
    pub max_minutes: Option<i64>,
    pub used_tools: i64,
    pub used_checkpoints: i64,
    pub used_minutes: i64,
    pub exceeded: bool,
    pub reason: Option<String>,
    pub pending_approval: Option<i64>,
}

pub fn note_tool_call(db: &Connection) -> Result<()> {
    let n = key_i64(db, "budget.used_tools").unwrap_or(0) + 1;
    set_key(db, "budget.used_tools", &n.to_string())
}

pub fn note_checkpoint(db: &Connection) -> Result<()> {
    let n = key_i64(db, "budget.used_checkpoints").unwrap_or(0) + 1;
    set_key(db, "budget.used_checkpoints", &n.to_string())
}

pub fn reset_budget_baseline(db: &Connection) -> Result<()> {
    set_key(db, "budget.used_tools", "0")?;
    set_key(db, "budget.used_checkpoints", "0")?;
    set_key(db, "budget.since_ts", &now_secs().to_string())
}

pub fn set_budget(db: &Connection, tools: Option<i64>, checkpoints: Option<i64>, minutes: Option<i64>) -> Result<()> {
    for (key, val) in [
        ("budget.max_tools", tools),
        ("budget.max_checkpoints", checkpoints),
        ("budget.max_minutes", minutes),
    ] {
        if let Some(v) = val {
            if v <= 0 {
                bail!("Budget limits must be positive numbers.");
            }
            set_key(db, key, &v.to_string())?;
        }
    }
    reset_budget_baseline(db)
}

pub fn clear_budget(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM agent_session WHERE key LIKE 'budget.max_%'", [])?;
    db.execute(
        "UPDATE approvals SET status = 'rejected', result = 'Budget turned off', decided_at = CURRENT_TIMESTAMP
         WHERE kind = 'budget' AND status = 'pending'",
        [],
    )?;
    Ok(())
}

pub fn budget_status(db: &Connection) -> Result<BudgetStatus> {
    let max_tools = key_i64(db, "budget.max_tools");
    let max_checkpoints = key_i64(db, "budget.max_checkpoints");
    let max_minutes = key_i64(db, "budget.max_minutes");
    let enabled = max_tools.is_some() || max_checkpoints.is_some() || max_minutes.is_some();
    let used_tools = key_i64(db, "budget.used_tools").unwrap_or(0);
    let used_checkpoints = key_i64(db, "budget.used_checkpoints").unwrap_or(0);
    let used_minutes = key_i64(db, "budget.since_ts")
        .map(|t| (now_secs() - t).max(0) / 60)
        .unwrap_or(0);

    let mut reason = None;
    if let Some(m) = max_tools.filter(|m| used_tools >= *m) {
        reason = Some(format!("{} of {} tool calls used", used_tools, m));
    } else if let Some(m) = max_checkpoints.filter(|m| used_checkpoints >= *m) {
        reason = Some(format!("{} of {} checkpoints used", used_checkpoints, m));
    } else if let Some(m) = max_minutes.filter(|m| used_minutes >= *m) {
        reason = Some(format!("{} of {} minutes used", used_minutes, m));
    }
    let pending_approval = db
        .query_row(
            "SELECT id FROM approvals WHERE kind = 'budget' AND status = 'pending' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(BudgetStatus {
        enabled,
        max_tools,
        max_checkpoints,
        max_minutes,
        used_tools,
        used_checkpoints,
        used_minutes,
        exceeded: enabled && reason.is_some(),
        reason,
        pending_approval,
    })
}

/// If the budget is used up, make sure an approval request exists and return
/// the message the agent should see. Returns None when the agent may continue.
pub fn enforce_budget(db: &Connection, session_id: Option<&str>) -> Result<Option<String>> {
    let status = budget_status(db)?;
    if !status.exceeded {
        return Ok(None);
    }
    let reason = status.reason.unwrap_or_default();
    let since = key_i64(db, "budget.since_ts").unwrap_or(0);
    let declined: bool = db
        .query_row(
            "SELECT COUNT(*) FROM approvals WHERE kind = 'budget' AND status = 'rejected'
               AND decided_at IS NOT NULL AND CAST(strftime('%s', decided_at) AS INTEGER) >= ?1",
            params![since],
            |r| r.get::<_, i64>(0),
        )
        .map(|c| c > 0)
        .unwrap_or(false);
    if declined {
        return Ok(Some(format!(
            "Frog budget reached ({}) and the user declined to extend it. Stop, summarize your progress, and save a checkpoint.",
            reason
        )));
    }
    let (appr, _) = request_approval(db, "budget", "", Some(&reason), session_id)?;
    Ok(Some(format!(
        "Frog budget reached ({}). Further actions are held until the user approves request #{} (Frog UI, or `frog approve {}`). Call `check_approval` with id {} to see the answer.",
        reason, appr.id, appr.id, appr.id
    )))
}

// ---------------------------------------------------------------- loops

/// If the last `LOOP_FAILS` calls of `tool_name` in the current try all failed,
/// tell the agent to stop and rewind.
pub fn loop_warning(db: &Connection, branch: &str, tool_name: &str) -> Result<Option<String>> {
    let (attempt, cur_commit) = db::get_branch_state(db, branch)?;
    let mut stmt = db.prepare(
        "SELECT status FROM tool_calls WHERE branch = ?1 AND attempt = ?2 AND tool_name = ?3
         ORDER BY id DESC LIMIT ?4",
    )?;
    let statuses: Vec<String> = stmt
        .query_map(params![branch, attempt, tool_name, LOOP_FAILS as i64], |r| r.get(0))?
        .filter_map(Result::ok)
        .collect();
    if statuses.len() < LOOP_FAILS || statuses.iter().any(|s| s == "ok") {
        return Ok(None);
    }

    // Prefer the newest checkpoint on the current path that passed its check
    let path = db::compute_current_path(db, &cur_commit)?;
    let mut target: Option<String> = None;
    for cid in path.iter().rev() {
        let outcome: Option<String> = db
            .query_row("SELECT outcome FROM commits WHERE id = ?1", params![cid], |r| r.get(0))
            .optional()?
            .flatten();
        if outcome.as_deref() == Some("pass") {
            target = Some(cid.clone());
            break;
        }
    }
    let target = target.or_else(|| path.last().cloned());

    let advice = match target {
        Some(t) => format!(
            "Rewind with the `try_another` tool (id=\"{t}\", try_name=\"<new approach>\", rule=\"auto\") or `frog try-another {t} --name \"<new approach>\" --avoid auto`. Frog will record what to avoid.",
            t = t
        ),
        None => "There is no checkpoint to rewind to yet; change approach before calling it again.".to_string(),
    };
    Ok(Some(format!(
        "Frog loop check: `{}` failed {} times in a row in try \"{}\". Stop repeating it. {}",
        tool_name, LOOP_FAILS, attempt, advice
    )))
}

// ---------------------------------------------------------------- approvals

#[derive(Debug, Serialize, Clone)]
pub struct Approval {
    pub id: i64,
    pub kind: String,
    pub ref_id: String,
    pub note: Option<String>,
    pub status: String,
    pub result: Option<String>,
    pub session_id: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub label: String,
    pub risk: Option<String>,
}

fn map_approval(db: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Approval> {
    let kind: String = r.get(1)?;
    let ref_id: String = r.get(2)?;
    let (label, risk) = approval_label(db, &kind, &ref_id);
    Ok(Approval {
        id: r.get(0)?,
        kind,
        ref_id,
        note: r.get(3)?,
        status: r.get(4)?,
        result: r.get(5)?,
        session_id: r.get(6)?,
        created_at: r.get(7)?,
        decided_at: r.get(8)?,
        label,
        risk,
    })
}

fn approval_label(db: &Connection, kind: &str, ref_id: &str) -> (String, Option<String>) {
    match kind {
        "keep" => {
            let summary: Option<String> = db
                .query_row("SELECT summary FROM commits WHERE id = ?1", params![ref_id], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            (
                format!(
                    "Accept run at checkpoint [{}]{}",
                    ref_id,
                    summary.map(|s| format!(": {}", db::shorten_line(&s, 60))).unwrap_or_default()
                ),
                None,
            )
        }
        "action" => {
            let row: Option<(String, String, String)> = ref_id.parse::<i64>().ok().and_then(|id| {
                db.query_row(
                    "SELECT kind, method, target FROM held_actions WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten()
            });
            match row {
                Some((k, m, t)) => {
                    let risk = sandbox::risk_label(&k, &m, &t).to_string();
                    let what = if k == "cmd" { t.clone() } else { format!("{} {}", m, t) };
                    (format!("Run held action #{}: {}", ref_id, db::shorten_line(&what, 70)), Some(risk))
                }
                None => (format!("Run held action #{}", ref_id), None),
            }
        }
        "budget" => ("Let the agent continue past its budget".to_string(), None),
        other => (other.to_string(), None),
    }
}

const APPROVAL_COLS: &str = "id, kind, ref_id, note, status, result, session_id, created_at, decided_at";

pub fn get_approval(db: &Connection, id: i64) -> Result<Approval> {
    db.query_row(
        &format!("SELECT {} FROM approvals WHERE id = ?1", APPROVAL_COLS),
        params![id],
        |r| map_approval(db, r),
    )
    .optional()?
    .with_context(|| format!("Approval request #{} not found", id))
}

/// Ask the user to approve something. Returns the request and whether it is new.
pub fn request_approval(
    db: &Connection,
    kind: &str,
    ref_id: &str,
    note: Option<&str>,
    session_id: Option<&str>,
) -> Result<(Approval, bool)> {
    let ref_id = ref_id.trim();
    match kind {
        "keep" => {
            let exists: i64 = db.query_row("SELECT COUNT(*) FROM commits WHERE id = ?1", params![ref_id], |r| r.get(0))?;
            if exists == 0 {
                bail!("Checkpoint '{}' not found", ref_id);
            }
        }
        "action" => {
            let id: i64 = ref_id.parse().with_context(|| format!("Held action id '{}' is not a number", ref_id))?;
            let status: Option<String> = db
                .query_row("SELECT status FROM held_actions WHERE id = ?1", params![id], |r| r.get(0))
                .optional()?;
            match status.as_deref() {
                None => bail!("Held action #{} not found", id),
                Some("held") => {}
                Some(s) => bail!("Held action #{} is already {}", id, s),
            }
        }
        "budget" => {}
        other => bail!("Unknown approval kind '{}': use keep, action or budget", other),
    }

    if let Some(existing) = db
        .query_row(
            "SELECT id FROM approvals WHERE kind = ?1 AND ref_id = ?2 AND status = 'pending' ORDER BY id DESC LIMIT 1",
            params![kind, ref_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok((get_approval(db, existing)?, false));
    }
    db.execute(
        "INSERT INTO approvals (kind, ref_id, note, session_id) VALUES (?1, ?2, ?3, ?4)",
        params![kind, ref_id, note.map(str::trim).filter(|s| !s.is_empty()), session_id],
    )?;
    Ok((get_approval(db, db.last_insert_rowid())?, true))
}

/// Pending requests first, then the most recent decisions
pub fn list_approvals(db: &Connection, pending_only: bool) -> Result<Vec<Approval>> {
    // Held actions can be dropped in bulk (undo / try another); expire their requests
    db.execute(
        "UPDATE approvals SET status = 'rejected', result = 'The action is no longer held',
                decided_at = CURRENT_TIMESTAMP
         WHERE status = 'pending' AND kind = 'action'
           AND ref_id NOT IN (SELECT CAST(id AS TEXT) FROM held_actions WHERE status = 'held')",
        [],
    )?;
    let sql = if pending_only {
        format!("SELECT {} FROM approvals WHERE status = 'pending' ORDER BY id ASC", APPROVAL_COLS)
    } else {
        format!(
            "SELECT {} FROM approvals ORDER BY (status = 'pending') DESC, id DESC LIMIT 20",
            APPROVAL_COLS
        )
    };
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map([], |r| map_approval(db, r))?
        .filter_map(Result::ok)
        .collect();
    Ok(rows)
}

/// Resolve any pending requests for `kind`/`ref_id` (e.g. the user kept a run directly)
pub fn close_approvals(db: &Connection, kind: &str, ref_id: &str, approved: bool, result: &str) -> Result<()> {
    db.execute(
        "UPDATE approvals SET status = ?1, result = ?2, decided_at = CURRENT_TIMESTAMP
         WHERE kind = ?3 AND ref_id = ?4 AND status = 'pending'",
        params![if approved { "approved" } else { "rejected" }, result, kind, ref_id],
    )?;
    Ok(())
}

pub fn decide_approval(repo_root: &Path, frog_path: &Path, id: i64, approve: bool) -> Result<Approval> {
    let db = db::open_db(frog_path)?;
    let appr = get_approval(&db, id)?;
    if appr.status != "pending" {
        bail!("Request #{} was already {}", id, appr.status);
    }

    let result = if approve {
        match appr.kind.as_str() {
            "keep" => {
                drop(db);
                let out = db::keep_commit_work(repo_root, frog_path, &appr.ref_id, None, true, true, false, false)?;
                let mut msg = match out.version_label {
                    Some(lbl) => format!("Kept checkpoint [{}] as Git commit {}", out.commit_id, lbl),
                    None => format!("Applied checkpoint [{}] to the repo", out.commit_id),
                };
                if out.ran_actions + out.failed_actions > 0 {
                    msg.push_str(&format!(
                        "; held actions: {} ran, {} failed",
                        out.ran_actions, out.failed_actions
                    ));
                }
                msg
            }
            "action" => {
                let aid: i64 = appr.ref_id.parse()?;
                let status: Option<String> = db
                    .query_row("SELECT status FROM held_actions WHERE id = ?1", params![aid], |r| r.get(0))
                    .optional()?;
                if status.as_deref() != Some("held") {
                    close_approvals(&db, "action", &appr.ref_id, false, "The action is no longer held")?;
                    bail!(
                        "Held action #{} is {}, so it can't be run",
                        aid,
                        status.unwrap_or_else(|| "gone".into())
                    );
                }
                let rec = sandbox::run_single_action_by_id(repo_root, &db, aid)?;
                format!("{}: {}", rec.status, rec.result_note.unwrap_or_default())
            }
            "budget" => {
                reset_budget_baseline(&db)?;
                "Budget counters reset; the agent may continue".to_string()
            }
            _ => "approved".to_string(),
        }
    } else {
        match appr.kind.as_str() {
            "action" => {
                if let Ok(aid) = appr.ref_id.parse::<i64>() {
                    let _ = sandbox::drop_single_action(&db, aid);
                }
                "Rejected; the held action was dropped".to_string()
            }
            "keep" => "Rejected; the run was not kept".to_string(),
            "budget" => "Rejected; the agent should stop".to_string(),
            _ => "rejected".to_string(),
        }
    };

    let db = db::open_db(frog_path)?;
    db.execute(
        "UPDATE approvals SET status = ?1, result = ?2, decided_at = CURRENT_TIMESTAMP WHERE id = ?3",
        params![if approve { "approved" } else { "rejected" }, result, id],
    )?;
    get_approval(&db, id)
}

// ---------------------------------------------------------------- tries

#[derive(Debug, Serialize, Clone, Default)]
pub struct TrySummary {
    pub name: String,
    pub checkpoints: i64,
    pub cleared: i64,
    pub steps: i64,
    pub tool_calls: i64,
    pub failed_tools: i64,
    pub additions: i64,
    pub deletions: i64,
    pub first_at: Option<String>,
    pub last_at: Option<String>,
    pub last_commit: Option<String>,
    pub outcome: Option<String>,
    pub passes: i64,
    pub fails: i64,
    pub kept: bool,
    pub is_current: bool,
    pub lessons: Vec<String>,
}

pub fn compare_tries(db: &Connection, branch: &str) -> Result<Vec<TrySummary>> {
    let (cur_attempt, _) = db::get_branch_state(db, branch)?;
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, TrySummary> = HashMap::new();

    let mut stmt = db.prepare(
        "SELECT id, attempt, cleared, additions, deletions, created_at, outcome, kept_version,
                (SELECT COUNT(*) FROM steps s WHERE s.commit_id = c.id)
         FROM commits c WHERE branch = ?1 ORDER BY rowid ASC",
    )?;
    let rows: Vec<(String, String, i64, i64, i64, String, Option<String>, Option<String>, i64)> = stmt
        .query_map(params![branch], |r| {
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
            ))
        })?
        .filter_map(Result::ok)
        .collect();

    for (id, attempt, cleared, adds, dels, created, outcome, kept, steps) in rows {
        if !map.contains_key(&attempt) {
            order.push(attempt.clone());
        }
        let t = map.entry(attempt.clone()).or_insert_with(|| TrySummary {
            name: attempt.clone(),
            ..Default::default()
        });
        t.checkpoints += 1;
        t.cleared += cleared;
        t.additions += adds;
        t.deletions += dels;
        t.steps += steps;
        if t.first_at.is_none() {
            t.first_at = Some(created.clone());
        }
        t.last_at = Some(created);
        t.last_commit = Some(id);
        match outcome.as_deref() {
            Some("pass") => t.passes += 1,
            Some("fail") => t.fails += 1,
            _ => {}
        }
        if outcome.is_some() {
            t.outcome = outcome;
        }
        if kept.is_some() {
            t.kept = true;
        }
    }

    if !map.contains_key(&cur_attempt) {
        order.push(cur_attempt.clone());
        map.insert(
            cur_attempt.clone(),
            TrySummary {
                name: cur_attempt.clone(),
                ..Default::default()
            },
        );
    }

    let mut out = Vec::new();
    for name in order {
        let mut t = map.remove(&name).unwrap_or_default();
        let (calls, failed): (i64, i64) = db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(status != 'ok'), 0) FROM tool_calls WHERE branch = ?1 AND attempt = ?2",
            params![branch, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        t.tool_calls = calls;
        t.failed_tools = failed;
        let mut l_stmt = db.prepare(
            "SELECT note FROM lesson_notes WHERE branch = ?1 AND dropped_attempt = ?2 ORDER BY id ASC",
        )?;
        t.lessons = l_stmt
            .query_map(params![branch, name], |r| r.get(0))?
            .filter_map(Result::ok)
            .collect();
        t.is_current = t.name == cur_attempt;
        out.push(t);
    }
    Ok(out)
}

// ---------------------------------------------------------------- checks + `frog run`

/// Run a check command (e.g. tests) and return ("pass"|"fail", output tail)
pub fn run_check(repo_root: &Path, cmd: &str) -> Result<(String, String)> {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("Could not run check `{}`", cmd))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let outcome = if out.status.success() { "pass" } else { "fail" };
    Ok((outcome.to_string(), tail_chars(&text, 2000)))
}

#[derive(Debug, Serialize)]
pub struct RunRecord {
    pub tool_call_id: i64,
    pub tool_name: String,
    pub command: String,
    pub exit_code: i32,
    pub duration_ms: i64,
    pub output: String,
    pub warning: Option<String>,
}

/// Run a command, stream its output, and record it as a tool call
pub fn run_and_record(repo_root: &Path, frog_path: &Path, argv: &[String], quiet: bool) -> Result<RunRecord> {
    if argv.is_empty() {
        bail!("Nothing to run. Usage: frog run -- <command> [args...]");
    }
    {
        let db = db::open_db(frog_path)?;
        if let Some(msg) = enforce_budget(&db, env_session().as_deref())? {
            bail!(msg);
        }
    }

    let (mut cmd, shown) = if argv.len() == 1 {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&argv[0]);
        (c, argv[0].clone())
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        (c, argv.join(" "))
    };
    let program = shown.split_whitespace().next().unwrap_or("cmd").to_string();
    let program = Path::new(&program)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or(program);

    let started = Instant::now();
    let mut child = cmd
        .current_dir(std::env::current_dir().unwrap_or_else(|_| repo_root.to_path_buf()))
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not start `{}`", shown))?;

    fn pump<R: Read + Send + 'static>(mut src: R, to_stderr: bool, quiet: bool) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                match src.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        all.extend_from_slice(&buf[..n]);
                        if !quiet {
                            if to_stderr {
                                let _ = std::io::stderr().write_all(&buf[..n]);
                            } else {
                                let mut so = std::io::stdout();
                                let _ = so.write_all(&buf[..n]);
                                let _ = so.flush();
                            }
                        }
                    }
                }
            }
            all
        })
    }
    let out_h = pump(child.stdout.take().context("no stdout")?, false, quiet);
    let err_h = pump(child.stderr.take().context("no stderr")?, true, quiet);
    let status = child.wait()?;
    let out_bytes = out_h.join().unwrap_or_default();
    let err_bytes = err_h.join().unwrap_or_default();
    let duration_ms = started.elapsed().as_millis() as i64;

    let mut output = String::from_utf8_lossy(&out_bytes).to_string();
    output.push_str(&String::from_utf8_lossy(&err_bytes));
    let exit_code = status.code().unwrap_or(-1);
    let tool_name = format!("run {}", program);

    let input = ToolCallInput {
        tool_name: tool_name.clone(),
        args: Some(json!({ "cmd": shown, "exit_code": exit_code }).to_string()),
        output: Some(tail_chars(&output, MAX_RECORDED_CHARS)),
        status: Some(if status.success() { "ok" } else { "error" }.to_string()),
        duration_ms: Some(duration_ms),
        agent_name: Some("frog run".to_string()),
        ..Default::default()
    };
    let tool_call_id = db::queue_tool_call(repo_root, frog_path, &input)?;
    let db = db::open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let warning = loop_warning(&db, &branch, &tool_name)?;

    Ok(RunRecord {
        tool_call_id,
        tool_name,
        command: shown,
        exit_code,
        duration_ms,
        output: tail_chars(&output, MAX_RECORDED_CHARS),
        warning,
    })
}

// ---------------------------------------------------------------- hooks

fn pick<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    for k in keys {
        let x = &v[*k];
        if !x.is_null() {
            return x;
        }
    }
    &Value::Null
}

fn is_frog_tool(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("mcp__frog") || n.starts_with("frog_") || n.starts_with("frog.") || n.starts_with("frog/")
}

fn is_edit_tool(name: &str) -> bool {
    const EDIT_TOOLS: &[&str] = &[
        "Edit",
        "Write",
        "MultiEdit",
        "NotebookEdit",
        "create_file",
        "replace_string_in_file",
        "multi_replace_string_in_file",
        "insert_edit_into_file",
        "edit_file",
        "edit_notebook_file",
        "apply_patch",
    ];
    if EDIT_TOOLS.contains(&name) {
        return true;
    }
    let n = name.to_lowercase();
    !n.starts_with("mcp__") && (n.contains("edit") || n.contains("write"))
}

fn response_failed(resp: &Value) -> bool {
    if resp.is_null() {
        return false;
    }
    if resp["is_error"].as_bool() == Some(true)
        || resp["isError"].as_bool() == Some(true)
        || resp["success"].as_bool() == Some(false)
        || resp["interrupted"].as_bool() == Some(true)
    {
        return true;
    }
    if let Some(e) = resp.get("error") {
        if !e.is_null() && e != &Value::Bool(false) && e.as_str() != Some("") {
            return true;
        }
    }
    for k in ["exit_code", "exitCode", "returncode"] {
        if let Some(c) = resp[k].as_i64() {
            if c != 0 {
                return true;
            }
        }
    }
    false
}

fn response_text(resp: &Value) -> Option<String> {
    if resp.is_null() {
        return None;
    }
    if let Some(s) = resp.as_str() {
        return Some(s.to_string());
    }
    let so = resp["stdout"].as_str().unwrap_or("");
    let se = resp["stderr"].as_str().unwrap_or("");
    if !so.is_empty() || !se.is_empty() {
        return Some(format!("{}{}{}", so, if se.is_empty() { "" } else { "\n" }, se));
    }
    serde_json::to_string(resp).ok()
}

fn edited_path(repo_root: &Path, input: &Value) -> Option<String> {
    let raw = pick(input, &["file_path", "filePath", "path", "notebook_path"]).as_str()?;
    let p = Path::new(raw);
    let rel = p.strip_prefix(repo_root).unwrap_or(p);
    Some(rel.to_string_lossy().to_string())
}

/// Context printed at the start of an agent session
pub fn session_context(repo_root: &Path, frog_path: &Path) -> Result<String> {
    let rep = status_report(repo_root, frog_path)?;
    let mut s = format!(
        "Frog is recording this session (branch {}, try \"{}\", checkpoint {}).",
        rep.branch,
        rep.attempt,
        rep.current_commit.as_deref().unwrap_or("none yet")
    );
    if let Some(g) = &rep.goal {
        s.push_str(&format!("\nGoal: {}", g));
    }
    if !rep.avoid_notes.is_empty() {
        s.push_str("\nAvoid (from earlier tries):");
        for n in &rep.avoid_notes {
            s.push_str(&format!("\n- {}", n));
        }
    }
    if let Some(w) = &rep.loop_warning {
        s.push_str(&format!("\n{}", w));
    }
    if rep.budget.exceeded {
        s.push_str(&format!(
            "\nBudget reached: {}. Wait for approval.",
            rep.budget.reason.clone().unwrap_or_default()
        ));
    }
    s.push_str("\nEdits are checkpointed automatically. Use the frog MCP tools (list_commits, get_diff, undo, try_another, request_approval) to review or rewind.");
    Ok(s)
}

/// Handle one agent hook event (Claude Code format). Returns what to print on stdout.
pub fn handle_hook(repo_root: &Path, frog_path: &Path, payload: &Value, auto_checkpoint: bool) -> Result<Option<String>> {
    let event = pick(payload, &["hook_event_name", "hookEventName", "event"]).as_str().unwrap_or("");
    let session_id = pick(payload, &["session_id", "sessionId"]).as_str().map(String::from);
    let agent_name = "claude-code";
    let db = db::open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    if let Some(sid) = &session_id {
        touch_session(&db, sid, &branch, Some(agent_name))?;
    }

    match event {
        "SessionStart" => Ok(Some(session_context(repo_root, frog_path)?)),
        "UserPromptSubmit" => {
            if let Some(p) = payload["prompt"].as_str() {
                set_goal(&db, &branch, session_id.as_deref(), p, false)?;
            }
            Ok(None)
        }
        "PreToolUse" => {
            let tool = pick(payload, &["tool_name", "toolName"]).as_str().unwrap_or("");
            if is_frog_tool(tool) {
                return Ok(None);
            }
            if let Some(msg) = enforce_budget(&db, session_id.as_deref())? {
                return Ok(Some(
                    json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "deny",
                            "permissionDecisionReason": msg
                        }
                    })
                    .to_string(),
                ));
            }
            Ok(None)
        }
        "PostToolUse" | "PostToolUseFailure" => {
            let tool = pick(payload, &["tool_name", "toolName"]).as_str().unwrap_or("").to_string();
            if tool.is_empty() || is_frog_tool(&tool) {
                return Ok(None);
            }
            let input = pick(payload, &["tool_input", "toolInput"]);
            let resp = pick(payload, &["tool_response", "toolResponse", "tool_result"]);
            let failed = event == "PostToolUseFailure" || response_failed(resp) || !payload["error"].is_null();
            let mut output = response_text(resp);
            if output.is_none() {
                output = payload["error"].as_str().map(String::from);
            }
            let rec = ToolCallInput {
                tool_name: tool.clone(),
                args: if input.is_null() { None } else { Some(truncate_chars(&input.to_string(), MAX_RECORDED_CHARS)) },
                output: output.map(|o| truncate_chars(&o, MAX_RECORDED_CHARS)),
                status: Some(if failed { "error" } else { "ok" }.to_string()),
                duration_ms: payload["duration_ms"].as_i64(),
                agent_name: Some(agent_name.to_string()),
                session_id: session_id.clone(),
                ..Default::default()
            };
            drop(db);
            db::queue_tool_call(repo_root, frog_path, &rec)?;
            let db = db::open_db(frog_path)?;

            if auto_checkpoint && !failed && is_edit_tool(&tool) {
                let (changed, _) = db::unsaved_files(&db, repo_root, frog_path, &branch)?;
                if !changed.is_empty() {
                    let what = edited_path(repo_root, input).unwrap_or_else(|| changed.join(", "));
                    let meta = AgentMeta {
                        agent_name: Some(agent_name.to_string()),
                        prompt: current_goal(&db, &branch),
                        session_id: session_id.clone(),
                        ..Default::default()
                    };
                    let summary = db::shorten_line(&format!("{} {}", tool, what), 100);
                    drop(db);
                    db::save_commit(repo_root, frog_path, &summary, &[], &[], None, &meta)?;
                    let db = db::open_db(frog_path)?;
                    return loop_block(&db, &branch, &tool);
                }
            }
            loop_block(&db, &branch, &tool)
        }
        _ => Ok(None),
    }
}

fn loop_block(db: &Connection, branch: &str, tool: &str) -> Result<Option<String>> {
    Ok(loop_warning(db, branch, tool)?.map(|w| json!({ "decision": "block", "reason": w }).to_string()))
}

/// Merge Frog's hook commands into `.claude/settings.local.json`. Returns true if anything changed.
pub fn install_hooks(repo_root: &Path, bin_cmd: &str) -> Result<bool> {
    let dir = repo_root.join(".claude");
    let path = dir.join("settings.local.json");
    let mut cfg: Value = if path.exists() {
        let raw = fs::read_to_string(&path)?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw)
                .with_context(|| format!("{} is not valid JSON; fix it or pass --no-hooks", path.display()))?
        }
    } else {
        json!({})
    };
    if !cfg.is_object() {
        bail!("{} must contain a JSON object", path.display());
    }
    let command = format!("\"{}\" hook", bin_cmd);
    if !cfg["hooks"].is_object() {
        cfg["hooks"] = json!({});
    }
    let mut changed = false;
    for (event, with_matcher) in HOOK_EVENTS {
        let list = &mut cfg["hooks"][*event];
        if !list.is_array() {
            *list = json!([]);
        }
        let arr = list.as_array_mut().expect("array");
        let already = arr.iter().any(|entry| {
            entry["hooks"].as_array().map_or(false, |hs| {
                hs.iter().any(|h| {
                    h["command"]
                        .as_str()
                        .map_or(false, |c| c.contains("frog") && c.trim_end().ends_with(" hook"))
                })
            })
        });
        if already {
            continue;
        }
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command }] });
        if *with_matcher {
            entry["matcher"] = json!("*");
        }
        arr.push(entry);
        changed = true;
    }
    if changed {
        fs::create_dir_all(&dir)?;
        fs::write(&path, serde_json::to_string_pretty(&cfg)? + "\n")?;
    }
    Ok(changed)
}

// ---------------------------------------------------------------- status + undo preview

#[derive(Debug, Serialize)]
pub struct StatusReport {
    pub branch: String,
    pub attempt: String,
    pub goal: Option<String>,
    pub current_commit: Option<String>,
    pub current_summary: Option<String>,
    pub current_outcome: Option<String>,
    pub unsaved_files: Vec<String>,
    pub unsaved_since: String,
    pub queued_steps: i64,
    pub queued_tool_calls: i64,
    pub held_waiting: usize,
    pub pending_approvals: Vec<Approval>,
    pub avoid_notes: Vec<String>,
    pub budget: BudgetStatus,
    pub loop_warning: Option<String>,
}

pub fn status_report(repo_root: &Path, frog_path: &Path) -> Result<StatusReport> {
    let db = db::open_db(frog_path)?;
    let branch = git::current_branch_name(repo_root)?;
    let (attempt, cur) = db::get_branch_state(&db, &branch)?;
    let (summary, outcome): (Option<String>, Option<String>) = if cur.is_empty() {
        (None, None)
    } else {
        db.query_row(
            "SELECT summary, outcome FROM commits WHERE id = ?1",
            params![cur],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((None, None))
    };
    let (unsaved, since) = db::unsaved_files(&db, repo_root, frog_path, &branch)?;
    let queued_steps: i64 = db.query_row(
        "SELECT COUNT(*) FROM steps WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;
    let queued_tool_calls: i64 = db.query_row(
        "SELECT COUNT(*) FROM tool_calls WHERE commit_id IS NULL AND branch = ?1",
        params![branch],
        |r| r.get(0),
    )?;
    let path = db::compute_current_path(&db, &cur)?;
    let held_waiting = sandbox::list_kept_held_actions(&db, &branch, &path, &attempt, true)?.len();
    let avoid_notes = db::collect_path_tips(&db, &branch, &path)?;
    let last_failed: Option<String> = db
        .query_row(
            "SELECT tool_name FROM tool_calls WHERE branch = ?1 AND attempt = ?2 ORDER BY id DESC LIMIT 1",
            params![branch, attempt],
            |r| r.get(0),
        )
        .optional()?;
    let loop_warning = match last_failed {
        Some(t) => loop_warning(&db, &branch, &t)?,
        None => None,
    };
    Ok(StatusReport {
        goal: current_goal(&db, &branch),
        current_commit: if cur.is_empty() { None } else { Some(cur) },
        current_summary: summary,
        current_outcome: outcome,
        unsaved_files: unsaved,
        unsaved_since: since,
        queued_steps,
        queued_tool_calls,
        held_waiting,
        pending_approvals: list_approvals(&db, true)?,
        avoid_notes,
        budget: budget_status(&db)?,
        loop_warning,
        branch,
        attempt,
    })
}

pub fn format_status(r: &StatusReport) -> String {
    let mut s = format!(
        "Branch {} · try \"{}\" · checkpoint {}{}\n",
        r.branch,
        r.attempt,
        r.current_commit.as_deref().unwrap_or("none"),
        match r.current_outcome.as_deref() {
            Some("pass") => " [PASS]",
            Some("fail") => " [FAIL]",
            _ => "",
        }
    );
    if let Some(sm) = &r.current_summary {
        s.push_str(&format!("  {}\n", sm));
    }
    if let Some(g) = &r.goal {
        s.push_str(&format!("Goal: {}\n", g));
    }
    if r.unsaved_files.is_empty() {
        s.push_str("Unsaved changes: none\n");
    } else {
        s.push_str(&format!(
            "Unsaved changes since {}: {}\n",
            r.unsaved_since,
            r.unsaved_files.join(", ")
        ));
    }
    s.push_str(&format!(
        "Queued: {} step(s), {} tool call(s) · Held actions waiting: {}\n",
        r.queued_steps, r.queued_tool_calls, r.held_waiting
    ));
    if r.budget.enabled {
        s.push_str(&format!(
            "Budget: {}/{} tools, {}/{} checkpoints, {}/{} min{}\n",
            r.budget.used_tools,
            r.budget.max_tools.map(|v| v.to_string()).unwrap_or_else(|| "∞".into()),
            r.budget.used_checkpoints,
            r.budget.max_checkpoints.map(|v| v.to_string()).unwrap_or_else(|| "∞".into()),
            r.budget.used_minutes,
            r.budget.max_minutes.map(|v| v.to_string()).unwrap_or_else(|| "∞".into()),
            if r.budget.exceeded { " — REACHED" } else { "" }
        ));
    }
    for a in &r.pending_approvals {
        s.push_str(&format!("Waiting for approval #{}: {}\n", a.id, a.label));
    }
    for n in &r.avoid_notes {
        s.push_str(&format!("Avoid: {}\n", n));
    }
    if let Some(w) = &r.loop_warning {
        s.push_str(&format!("{}\n", w));
    }
    s
}

/// What `undo` would do, without touching any files
pub fn preview_undo(repo_root: &Path, frog_path: &Path, commit_id: &str) -> Result<Value> {
    let db = db::open_db(frog_path)?;
    let (tree, node_branch, summary): (String, String, String) = db
        .query_row(
            "SELECT snap_tree, branch, summary FROM commits WHERE id = ?1",
            params![commit_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .with_context(|| format!("Commit '{}' not found", commit_id))?;
    let branch = git::current_branch_name(repo_root)?;
    let files_restored = git::unsaved_changes(repo_root, frog_path, &branch, &tree)?;
    let (unsaved, since) = db::unsaved_files(&db, repo_root, frog_path, &branch)?;
    let (_, cur) = db::get_branch_state(&db, &branch)?;
    let has_base = !cur.is_empty() || git::head_tree(repo_root).is_some();
    let reason = if node_branch != branch {
        Some(format!("checkpoint is on branch '{}', repo is on '{}'", node_branch, branch))
    } else if has_base && !unsaved.is_empty() {
        Some(format!("unsaved changes since {}: {}", since, unsaved.join(", ")))
    } else {
        None
    };
    Ok(json!({
        "commit_id": commit_id,
        "summary": summary,
        "branch": branch,
        "files_restored": files_restored,
        "unsaved_files": unsaved,
        "will_refuse": reason.is_some(),
        "reason": reason,
    }))
}
