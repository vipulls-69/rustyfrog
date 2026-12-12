use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct HeldActionRecord {
    pub id: i64,
    pub commit_id: Option<String>,
    pub branch: String,
    pub attempt: String,
    pub kind: String,
    pub method: String,
    pub target: String,
    pub headers: Option<String>,
    pub payload: Option<String>,
    pub status: String,
    pub mock_status: i64,
    pub mock_response: String,
    pub result_note: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub in_current_path: bool,
    pub risk: String,
}

/// Rough risk class so people know which held actions to review first:
/// `destructive` > `network` > `writes-files` > `read-only`
pub fn risk_label(kind: &str, method: &str, target: &str) -> &'static str {
    if kind != "cmd" {
        return match method.to_uppercase().as_str() {
            "GET" | "HEAD" | "OPTIONS" => "read-only",
            "DELETE" => "destructive",
            _ => "network",
        };
    }
    let t = format!(" {} ", target.to_lowercase());
    const DESTRUCTIVE: &[&str] = &[
        " rm ", " rmdir ", " del ", "drop ", "delete", "truncate", "--force", " -f ", "push -f",
        "reset --hard", "mkfs", " dd ", "shutdown", "reboot", " kill", "clean -fd",
    ];
    const NETWORK: &[&str] = &[
        "curl", "wget", "http://", "https://", " ssh ", " scp ", "git push", "publish", "deploy",
        "kubectl", "docker push", "terraform apply", "aws ", "gcloud ", "az ",
    ];
    const READ_ONLY: &[&str] = &[" ls ", " cat ", " echo ", "git status", "git log", "git diff", " grep ", " pwd "];
    if DESTRUCTIVE.iter().any(|k| t.contains(k)) {
        "destructive"
    } else if NETWORK.iter().any(|k| t.contains(k)) {
        "network"
    } else if READ_ONLY.iter().any(|k| t.starts_with(k)) {
        "read-only"
    } else {
        "writes-files"
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MockReplyRule {
    pub id: i64,
    pub pattern: String,
    pub status_code: i64,
    pub response_body: String,
}

#[derive(Debug, Serialize, Default, Clone)]
pub struct RunActionsSummary {
    pub completed: usize,
    pub failed: usize,
    pub notes: Vec<String>,
}

fn has_col(db: &Connection, table: &str, col: &str) -> bool {
    db.prepare(&format!("PRAGMA table_info({})", table))
        .and_then(|mut s| {
            let names: Vec<String> = s
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(names.iter().any(|n| n == col))
        })
        .unwrap_or(false)
}

pub fn init_hold_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS held_actions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_id TEXT,
            branch TEXT NOT NULL DEFAULT 'main',
            attempt TEXT NOT NULL,
            kind TEXT NOT NULL,
            method TEXT NOT NULL,
            target TEXT NOT NULL,
            headers TEXT,
            payload TEXT,
            status TEXT NOT NULL DEFAULT 'held',
            mock_status INTEGER NOT NULL DEFAULT 202,
            mock_response TEXT NOT NULL,
            result_note TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            completed_at DATETIME
        );
        CREATE TABLE IF NOT EXISTS mock_reply_rules (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            pattern TEXT NOT NULL UNIQUE,
            status_code INTEGER NOT NULL DEFAULT 200,
            response_body TEXT NOT NULL
        );",
    )?;

    if !has_col(db, "held_actions", "commit_id") {
        let _ = db.execute("ALTER TABLE held_actions ADD COLUMN commit_id TEXT", []);
        if has_col(db, "held_actions", "moment_id") {
            let _ = db.execute("UPDATE held_actions SET commit_id = moment_id", []);
        }
    }
    Ok(())
}

pub fn match_mock_reply(db: &Connection, target: &str) -> (i64, String) {
    if let Ok(mut stmt) = db.prepare(
        "SELECT pattern, status_code, response_body FROM mock_reply_rules ORDER BY LENGTH(pattern) DESC",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            let target_lower = target.to_lowercase();
            for row in rows.flatten() {
                let (pat, code, body) = row;
                if target_lower.contains(&pat.to_lowercase()) {
                    return (code, body);
                }
            }
        }
    }
    (
        202,
        r#"{"ok":true,"held_safely":true,"runs_when":"you keep this commit"}"#.to_string(),
    )
}

pub fn hold_action(
    db: &Connection,
    branch: &str,
    attempt: &str,
    kind: &str,
    method: &str,
    target: &str,
    headers: Option<&str>,
    payload: Option<&str>,
) -> Result<(i64, i64, String)> {
    let clean_kind = if kind.eq_ignore_ascii_case("cmd") { "cmd" } else { "http" };
    let clean_method = if clean_kind == "cmd" {
        "RUN".to_string()
    } else {
        let m = method.trim().to_uppercase();
        if m.is_empty() { "POST".to_string() } else { m }
    };
    let clean_target = target.trim();
    if clean_target.is_empty() {
        bail!("Please provide a URL or command to hold safely.");
    }

    let (mock_status, mock_response) = if clean_kind == "cmd" {
        (
            0,
            r#"{"ok":true,"held_command":true,"runs_when":"you keep this commit"}"#.to_string(),
        )
    } else {
        match_mock_reply(db, clean_target)
    };

    db.execute(
        "INSERT INTO held_actions (commit_id, branch, attempt, kind, method, target, headers, payload, status, mock_status, mock_response)
         VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'held', ?8, ?9)",
        params![
            branch,
            attempt,
            clean_kind,
            clean_method,
            clean_target,
            headers.filter(|s| !s.trim().is_empty()),
            payload.filter(|s| !s.is_empty()),
            mock_status,
            mock_response
        ],
    )?;

    Ok((db.last_insert_rowid(), mock_status, mock_response))
}

pub fn attach_pending_actions_to_commit(
    db: &Connection,
    branch: &str,
    commit_id: &str,
) -> Result<usize> {
    let updated = db.execute(
        "UPDATE held_actions SET commit_id = ?1
         WHERE commit_id IS NULL AND branch = ?2 AND status = 'held'",
        params![commit_id, branch],
    )?;
    Ok(updated)
}

pub fn drop_actions_for_commits(
    db: &Connection,
    branch: &str,
    dropped_commit_ids: &[String],
    include_pending: bool,
) -> Result<usize> {
    let mut count = 0usize;
    if include_pending {
        count += db.execute(
            "UPDATE held_actions SET status = 'dropped', result_note = 'Cleared when undoing or trying another way'
             WHERE commit_id IS NULL AND branch = ?1 AND status = 'held'",
            params![branch],
        )?;
    }
    for cid in dropped_commit_ids {
        count += db.execute(
            "UPDATE held_actions SET status = 'dropped', result_note = 'Dropped from abandoned try'
             WHERE commit_id = ?1 AND status = 'held'",
            params![cid],
        )?;
    }
    Ok(count)
}

pub fn drop_other_path_actions(db: &Connection, branch: &str) -> Result<usize> {
    let count = db.execute(
        "UPDATE held_actions SET status = 'dropped', result_note = 'Not part of the kept commit path'
         WHERE branch = ?1 AND status = 'held'",
        params![branch],
    )?;
    Ok(count)
}

pub fn drop_single_action(db: &Connection, action_id: i64) -> Result<()> {
    db.execute(
        "UPDATE held_actions SET status = 'dropped', result_note = 'Dropped by you'
         WHERE id = ?1 AND status = 'held'",
        params![action_id],
    )?;
    let _ = crate::agent::close_approvals(db, "action", &action_id.to_string(), false, "Dropped");
    Ok(())
}

pub fn list_branch_actions(
    db: &Connection,
    branch: &str,
    current_path_ids: &[String],
    active_attempt: &str,
) -> Result<Vec<HeldActionRecord>> {
    let path_set: HashSet<&str> = current_path_ids.iter().map(String::as_str).collect();
    let mut stmt = db.prepare(
        "SELECT id, commit_id, branch, attempt, kind, method, target, headers, payload,
                status, mock_status, mock_response, result_note, created_at, completed_at
         FROM held_actions WHERE branch = ?1 ORDER BY id DESC",
    )?;

    let rows = stmt.query_map(params![branch], |r| {
        let commit_id: Option<String> = r.get(1)?;
        let attempt: String = r.get(3)?;
        let in_path = match commit_id.as_deref() {
            Some(cid) => path_set.contains(cid),
            None => attempt == active_attempt,
        };
        let kind: String = r.get(4)?;
        let method: String = r.get(5)?;
        let target: String = r.get(6)?;
        Ok(HeldActionRecord {
            id: r.get(0)?,
            commit_id,
            branch: r.get(2)?,
            attempt,
            risk: risk_label(&kind, &method, &target).to_string(),
            kind,
            method,
            target,
            headers: r.get(7)?,
            payload: r.get(8)?,
            status: r.get(9)?,
            mock_status: r.get(10)?,
            mock_response: r.get(11)?,
            result_note: r.get(12)?,
            created_at: r.get(13)?,
            completed_at: r.get(14)?,
            in_current_path: in_path,
        })
    })?;

    Ok(rows.filter_map(Result::ok).collect())
}

pub fn list_kept_held_actions(
    db: &Connection,
    branch: &str,
    path_ids: &[String],
    target_attempt: &str,
    include_pending: bool,
) -> Result<Vec<HeldActionRecord>> {
    let all = list_branch_actions(db, branch, path_ids, target_attempt)?;
    let path_set: HashSet<&str> = path_ids.iter().map(String::as_str).collect();

    let mut kept: Vec<HeldActionRecord> = all
        .into_iter()
        .filter(|e| {
            if e.status != "held" {
                return false;
            }
            match e.commit_id.as_deref() {
                Some(cid) => path_set.contains(cid),
                None => include_pending && e.attempt == target_attempt,
            }
        })
        .collect();

    kept.sort_by_key(|e| e.id);
    Ok(kept)
}

fn truncate_note(s: &str, max_len: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_len {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(max_len).collect();
        format!("{}…", cut)
    }
}

fn execute_one_action(repo_root: &Path, action: &HeldActionRecord) -> (bool, String) {
    if action.kind == "cmd" {
        let out = if cfg!(target_os = "windows") {
            Command::new("cmd")
                .current_dir(repo_root)
                .args(["/C", &action.target])
                .output()
        } else {
            Command::new("sh")
                .current_dir(repo_root)
                .args(["-c", &action.target])
                .output()
        };

        return match out {
            Ok(o) => {
                let code = o.status.code().unwrap_or(-1);
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                let note = if combined.trim().is_empty() {
                    format!("finished (code {})", code)
                } else {
                    format!("code {}: {}", code, truncate_note(&combined, 200))
                };
                (o.status.success(), note)
            }
            Err(e) => (false, format!("could not run: {}", e)),
        };
    }

    let mut cmd = Command::new("curl");
    cmd.current_dir(repo_root).args([
        "-sS",
        "-L",
        "--max-time",
        "20",
        "-X",
        &action.method,
        "-w",
        "\n__FROG_HTTP_CODE__:%{http_code}",
    ]);

    let mut has_content_type = false;
    if let Some(ref h_str) = action.headers {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str(h_str) {
            for (k, v) in map {
                if k.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                }
                if let Some(val_str) = v.as_str() {
                    cmd.args(["-H", &format!("{}: {}", k, val_str)]);
                }
            }
        }
    }

    if let Some(ref body) = action.payload {
        if !body.is_empty() {
            if !has_content_type && (body.trim_start().starts_with('{') || body.trim_start().starts_with('[')) {
                cmd.args(["-H", "Content-Type: application/json"]);
            }
            cmd.args(["--data-raw", body]);
        }
    }

    cmd.arg(&action.target);

    match cmd.output() {
        Ok(o) => {
            if !o.status.success() {
                let err = String::from_utf8_lossy(&o.stderr);
                return (false, format!("request error: {}", truncate_note(&err, 200)));
            }
            let stdout = String::from_utf8_lossy(&o.stdout);
            let (body_part, code_str) = stdout
                .rsplit_once("\n__FROG_HTTP_CODE__:")
                .unwrap_or((&stdout, "0"));
            let code = code_str.trim().parse::<u16>().unwrap_or(0);
            let ok = (200..400).contains(&code);
            let note = if body_part.trim().is_empty() {
                format!("status {}", code)
            } else {
                format!("status {}: {}", code, truncate_note(body_part, 200))
            };
            (ok, note)
        }
        Err(e) => (false, format!("could not send request: {}", e)),
    }
}

pub fn run_held_actions(
    repo_root: &Path,
    db: &Connection,
    actions: &[HeldActionRecord],
) -> Result<RunActionsSummary> {
    let mut summary = RunActionsSummary::default();
    for act in actions {
        let (ok, note) = execute_one_action(repo_root, act);
        let next_status = if ok { "completed" } else { "failed" };
        db.execute(
            "UPDATE held_actions
             SET status = ?1, result_note = ?2, completed_at = CURRENT_TIMESTAMP
             WHERE id = ?3",
            params![next_status, note, act.id],
        )?;
        if ok {
            summary.completed += 1;
        } else {
            summary.failed += 1;
        }
        let _ = crate::agent::close_approvals(
            db,
            "action",
            &act.id.to_string(),
            true,
            &format!("{}: {}", next_status, note),
        );
        summary.notes.push(format!("[#{} {} {}] → {}", act.id, act.method, act.target, note));
    }
    Ok(summary)
}

pub fn run_single_action_by_id(
    repo_root: &Path,
    db: &Connection,
    action_id: i64,
) -> Result<HeldActionRecord> {
    let act: HeldActionRecord = db
        .query_row(
            "SELECT id, commit_id, branch, attempt, kind, method, target, headers, payload,
                    status, mock_status, mock_response, result_note, created_at, completed_at
             FROM held_actions WHERE id = ?1",
            params![action_id],
            |r| {
                let kind: String = r.get(4)?;
                let method: String = r.get(5)?;
                let target: String = r.get(6)?;
                Ok(HeldActionRecord {
                    id: r.get(0)?,
                    commit_id: r.get(1)?,
                    branch: r.get(2)?,
                    attempt: r.get(3)?,
                    risk: risk_label(&kind, &method, &target).to_string(),
                    kind,
                    method,
                    target,
                    headers: r.get(7)?,
                    payload: r.get(8)?,
                    status: r.get(9)?,
                    mock_status: r.get(10)?,
                    mock_response: r.get(11)?,
                    result_note: r.get(12)?,
                    created_at: r.get(13)?,
                    completed_at: r.get(14)?,
                    in_current_path: true,
                })
            },
        )
        .with_context(|| format!("Held action #{} not found", action_id))?;

    let _ = run_held_actions(repo_root, db, &[act.clone()])?;
    let updated = db.query_row(
        "SELECT status, result_note, completed_at FROM held_actions WHERE id = ?1",
        params![action_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)),
    )?;

    Ok(HeldActionRecord {
        status: updated.0,
        result_note: updated.1,
        completed_at: updated.2,
        ..act
    })
}

pub fn list_mock_rules(db: &Connection) -> Result<Vec<MockReplyRule>> {
    let mut stmt = db.prepare("SELECT id, pattern, status_code, response_body FROM mock_reply_rules ORDER BY id DESC")?;
    let rows = stmt.query_map([], |r| {
        Ok(MockReplyRule {
            id: r.get(0)?,
            pattern: r.get(1)?,
            status_code: r.get(2)?,
            response_body: r.get(3)?,
        })
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

pub fn add_mock_rule(db: &Connection, pattern: &str, status_code: i64, response_body: &str) -> Result<i64> {
    let pat = pattern.trim();
    if pat.is_empty() {
        bail!("Enter a URL or service name to match.");
    }
    let body = if response_body.trim().is_empty() {
        r#"{"ok":true,"simulated":true}"#
    } else {
        response_body.trim()
    };
    db.execute(
        "INSERT INTO mock_reply_rules (pattern, status_code, response_body)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(pattern) DO UPDATE SET
            status_code = excluded.status_code,
            response_body = excluded.response_body",
        params![pat, status_code, body],
    )?;
    Ok(db.last_insert_rowid())
}

pub fn delete_mock_rule(db: &Connection, rule_id: i64) -> Result<()> {
    db.execute("DELETE FROM mock_reply_rules WHERE id = ?1", params![rule_id])?;
    Ok(())
}