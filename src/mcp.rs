use crate::agent;
use crate::db::{self, AgentMeta, ToolCallInput};
use crate::git;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

const MAX_PATCH_CHARS: usize = 12_000;

fn value_to_string_opt(v: &Value) -> Option<String> {
    if v.is_null() {
        None
    } else if let Some(s) = v.as_str() {
        Some(s.to_string())
    } else {
        serde_json::to_string_pretty(v).ok()
    }
}

fn str_arg<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| args[*k].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn tool_list() -> Value {
    json!([
        {
            "name": "save_commit",
            "description": "Save a checkpoint (file snapshot) with steps and tool calls. Pass outcome pass/fail if you ran tests, or `check` to have Frog run a command and record pass/fail.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "msg": { "type": "string", "description": "What was built or fixed" },
                    "model": { "type": "string" },
                    "prompt": { "type": "string", "description": "User prompt or goal" },
                    "steps": { "type": "array", "items": { "type": "string" } },
                    "tools": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tool": { "type": "string" },
                                "args": {},
                                "output": { "type": "string" },
                                "status": { "type": "string" },
                                "duration_ms": { "type": "integer" }
                            },
                            "required": ["tool"]
                        }
                    },
                    "outcome": { "type": "string", "enum": ["pass", "fail"] },
                    "check": { "type": "string", "description": "Command to run, e.g. 'cargo test'" },
                    "rule": { "type": "string", "description": "Avoid-note" }
                },
                "required": ["msg"]
            }
        },
        {
            "name": "log_tool",
            "description": "Record a tool call (name, args, output, status, duration_ms). Returns loop and budget warnings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string" },
                    "args": {},
                    "output": { "type": "string" },
                    "status": { "type": "string", "description": "ok or error" },
                    "duration_ms": { "type": "integer" },
                    "model": { "type": "string" }
                },
                "required": ["tool"]
            }
        },
        {
            "name": "hold_action",
            "description": "Hold an outside request or risky command until the user approves it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["http", "cmd"] },
                    "target": { "type": "string", "description": "URL or command" },
                    "method": { "type": "string" },
                    "body": { "type": "string" },
                    "headers": { "type": "string" }
                },
                "required": ["kind", "target"]
            }
        },
        {
            "name": "list_commits",
            "description": "List checkpoints newest first with outcome, tool counts and which one is current.",
            "inputSchema": { "type": "object", "properties": { "limit": { "type": "integer" } } }
        },
        {
            "name": "get_diff",
            "description": "Unified diff of a checkpoint against its parent (or `compare` checkpoint).",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" }, "compare": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "undo",
            "description": "Restore files to checkpoint `id`. Defaults to preview=true, which only reports what would change.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" }, "preview": { "type": "boolean" } },
                "required": ["id"]
            }
        },
        {
            "name": "try_another",
            "description": "Rewind to checkpoint `id`, clear the failed work after it, start a new try, and save an avoid note ('auto' summarizes what failed).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "try_name": { "type": "string" },
                    "rule": { "type": "string" }
                },
                "required": ["id", "try_name"]
            }
        },
        {
            "name": "request_approval",
            "description": "Ask the user to approve: kind 'keep' (accept the run at checkpoint id), 'action' (run held action id) or 'budget'. Poll with check_approval.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["keep", "action", "budget"] },
                    "id": { "type": "string" },
                    "note": { "type": "string" }
                },
                "required": ["kind"]
            }
        },
        {
            "name": "check_approval",
            "description": "See whether the user approved or rejected a request, and the result.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "integer" } },
                "required": ["id"]
            }
        },
        {
            "name": "get_lessons",
            "description": "Avoid-notes from earlier tries plus the current goal.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "set_goal",
            "description": "Set the goal for this run.",
            "inputSchema": {
                "type": "object",
                "properties": { "goal": { "type": "string" } },
                "required": ["goal"]
            }
        },
        {
            "name": "check_status",
            "description": "Status: branch, try, checkpoint, unsaved files, approvals, budget, warnings. Pass id for one checkpoint's details.",
            "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } } }
        }
    ])
}

pub fn run_mcp_server(repo_root: &Path, frog_path: &Path) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    let mut session_agent: Option<String> = None;
    let mut session_agent_ver: Option<String> = None;
    let session_id = format!("mcp-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };

        let Some(id) = msg.get("id").cloned() else {
            continue;
        };
        let method = msg["method"].as_str().unwrap_or("");

        let response = match method {
            "initialize" => {
                if let Some(c_name) = msg["params"]["clientInfo"]["name"].as_str() {
                    session_agent = Some(c_name.to_string());
                }
                if let Some(c_ver) = msg["params"]["clientInfo"]["version"].as_str() {
                    session_agent_ver = Some(c_ver.to_string());
                }
                let _ = db::record_active_agent(
                    frog_path,
                    session_agent.as_deref(),
                    session_agent_ver.as_deref(),
                    None,
                );
                if let (Ok(dbc), Ok(branch)) = (db::open_db(frog_path), git::current_branch_name(repo_root)) {
                    let _ = agent::touch_session(&dbc, &session_id, &branch, session_agent.as_deref());
                }

                let client_ver = msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18");
                let ver = if client_ver.starts_with("2024-") || client_ver.starts_with("2025-") {
                    client_ver
                } else {
                    "2025-06-18"
                };
                let instructions = agent::session_context(repo_root, frog_path).unwrap_or_default();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": ver,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "frog", "version": env!("CARGO_PKG_VERSION") },
                        "instructions": instructions
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tool_list() } }),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("");
                let args = &msg["params"]["arguments"];
                let sid = Some(session_id.clone());
                let outcome: Result<String> = (|| -> Result<String> {
                    match name {
                        "save_commit" | "save_moment" | "checkpoint" | "canvas_checkpoint" => {
                            let summary = str_arg(args, &["msg", "summary"]).unwrap_or("Saved checkpoint");
                            let rule = str_arg(args, &["rule", "constraint"]);
                            let steps: Vec<String> = args["steps"]
                                .as_array()
                                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                                .unwrap_or_default();

                            let agent_override = args["agent"].as_str().map(String::from).or_else(|| session_agent.clone());
                            let model_opt = args["model"].as_str().map(String::from);

                            let tools: Vec<ToolCallInput> = args["tools"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|item| {
                                            let tname = item["tool"]
                                                .as_str()
                                                .or_else(|| item["tool_name"].as_str())
                                                .or_else(|| item["name"].as_str())?;
                                            Some(ToolCallInput {
                                                tool_name: tname.to_string(),
                                                args: value_to_string_opt(&item["args"]),
                                                output: value_to_string_opt(&item["output"]),
                                                status: item["status"].as_str().map(String::from),
                                                duration_ms: item["duration_ms"].as_i64(),
                                                agent_name: agent_override.clone(),
                                                agent_version: session_agent_ver.clone(),
                                                model: model_opt.clone(),
                                                session_id: sid.clone(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();

                            let check = str_arg(args, &["check"]).map(String::from);
                            let (outcome, check_output) = match check.as_deref() {
                                Some(c) => {
                                    let (o, text) = agent::run_check(repo_root, c)?;
                                    (Some(o), Some(text))
                                }
                                None => (str_arg(args, &["outcome"]).map(String::from), None),
                            };

                            let meta = AgentMeta {
                                agent_name: agent_override,
                                agent_version: session_agent_ver.clone(),
                                model: model_opt,
                                prompt: args["prompt"].as_str().map(String::from),
                                session_id: sid.clone(),
                                outcome: outcome.clone(),
                                check_cmd: check,
                                check_output: check_output.clone(),
                            };

                            let (cid, branch, attempt, adds, dels, tool_cnt) =
                                db::save_commit(repo_root, frog_path, summary, &steps, &tools, rule, &meta)?;
                            let mut text = format!(
                                "saved commit={} branch={} try=\"{}\" tools={} files=+{}/-{}",
                                cid, branch, attempt, tool_cnt, adds, dels
                            );
                            if let Some(o) = outcome {
                                text.push_str(&format!(" outcome={}", o));
                            }
                            if let (Some(out), Some("fail")) = (check_output, meta.outcome.as_deref()) {
                                text.push_str(&format!("\ncheck output:\n{}", out));
                            }
                            Ok(text)
                        }
                        "log_tool" => {
                            let tname = str_arg(args, &["tool", "tool_name"]).unwrap_or("");
                            let input = ToolCallInput {
                                tool_name: tname.to_string(),
                                args: value_to_string_opt(&args["args"]),
                                output: value_to_string_opt(&args["output"]),
                                status: args["status"].as_str().map(String::from),
                                duration_ms: args["duration_ms"].as_i64(),
                                agent_name: args["agent"].as_str().map(String::from).or_else(|| session_agent.clone()),
                                agent_version: session_agent_ver.clone(),
                                model: args["model"].as_str().map(String::from),
                                session_id: sid.clone(),
                            };
                            let tid = db::queue_tool_call(repo_root, frog_path, &input)?;
                            let dbc = db::open_db(frog_path)?;
                            let branch = git::current_branch_name(repo_root)?;
                            let mut text = format!("logged tool_id={} tool={}", tid, tname);
                            if let Some(w) = agent::loop_warning(&dbc, &branch, tname)? {
                                text.push_str(&format!("\nWARNING: {}", w));
                            }
                            if let Some(w) = agent::enforce_budget(&dbc, sid.as_deref())? {
                                text.push_str(&format!("\nSTOP: {}", w));
                            }
                            Ok(text)
                        }
                        "hold_action" | "effect" => {
                            let kind = args["kind"].as_str().unwrap_or("http");
                            let target = args["target"].as_str().unwrap_or("");
                            let method = args["method"].as_str().unwrap_or("POST");
                            let (act_id, mock_code, mock_body) = db::hold_external_action(
                                repo_root,
                                frog_path,
                                kind,
                                method,
                                target,
                                args["headers"].as_str(),
                                args["body"].as_str(),
                            )?;
                            Ok(format!(
                                "held id={} risk={} simulated_status={} reply={}\nTo run it for real, call request_approval with kind=\"action\" and id=\"{}\".",
                                act_id,
                                crate::sandbox::risk_label(kind, method, target),
                                mock_code,
                                mock_body,
                                act_id
                            ))
                        }
                        "list_commits" => {
                            let limit = args["limit"].as_u64().unwrap_or(20) as usize;
                            let list = db::list_commits(repo_root, frog_path, false)?;
                            let shown: Vec<_> = list.into_iter().take(limit).collect();
                            Ok(serde_json::to_string_pretty(&shown)?)
                        }
                        "get_diff" => {
                            let cid = str_arg(args, &["id", "commit_id"]).unwrap_or("");
                            let rep = db::get_changes_for_commits(repo_root, frog_path, cid, str_arg(args, &["compare"]))?;
                            let files = rep
                                .files
                                .iter()
                                .map(|f| format!("{} {} (+{}/-{})", f.status, f.path, f.additions, f.deletions))
                                .collect::<Vec<_>>()
                                .join("\n");
                            let mut patch = rep.patch.clone();
                            if patch.chars().count() > MAX_PATCH_CHARS {
                                patch = patch.chars().take(MAX_PATCH_CHARS).collect::<String>() + "\n…(patch truncated)";
                            }
                            Ok(format!(
                                "checkpoint={} files={} +{}/-{}\n{}\n\n{}",
                                cid,
                                rep.files.len(),
                                rep.total_additions,
                                rep.total_deletions,
                                files,
                                patch
                            ))
                        }
                        "undo" => {
                            let cid = str_arg(args, &["id", "commit_id"]).unwrap_or("");
                            if args["preview"].as_bool().unwrap_or(true) {
                                let v = agent::preview_undo(repo_root, frog_path, cid)?;
                                Ok(format!(
                                    "PREVIEW (no files changed). Call undo again with preview=false to apply.\n{}",
                                    serde_json::to_string_pretty(&v)?
                                ))
                            } else {
                                let (branch, attempt) = db::undo_to_commit(repo_root, frog_path, cid, false)?;
                                Ok(format!("restored files to commit={} branch={} try=\"{}\"", cid, branch, attempt))
                            }
                        }
                        "try_another" | "fork" | "canvas_fork" => {
                            let cid = str_arg(args, &["id", "commit_id", "moment_id", "node_id"]).unwrap_or("");
                            let try_name = str_arg(args, &["try_name", "fork", "branch"]).unwrap_or("New try");
                            let rule = str_arg(args, &["rule", "lesson"]);
                            let out = db::try_another_from_commit(repo_root, frog_path, cid, try_name, rule, false, false)?;
                            Ok(format!(
                                "ready commit={} branch={} try=\"{}\" cleared_steps={} cleared_tools={} dropped_held={} avoid={}",
                                cid,
                                out.branch,
                                out.new_attempt,
                                out.cleared_steps,
                                out.cleared_tools,
                                out.dropped_actions,
                                out.saved_lesson.unwrap_or_else(|| "none".into())
                            ))
                        }
                        "request_approval" | "keep_request" => {
                            let kind = if name == "keep_request" {
                                "keep"
                            } else {
                                str_arg(args, &["kind"]).unwrap_or("keep")
                            };
                            let dbc = db::open_db(frog_path)?;
                            let mut ref_id = str_arg(args, &["id", "commit_id", "action_id"]).map(String::from);
                            if kind == "keep" && ref_id.is_none() {
                                let branch = git::current_branch_name(repo_root)?;
                                let (_, cur) = db::get_branch_state(&dbc, &branch)?;
                                if cur.is_empty() {
                                    bail!("No checkpoint yet. Save one with save_commit first.");
                                }
                                ref_id = Some(cur);
                            }
                            let (a, created) = agent::request_approval(
                                &dbc,
                                kind,
                                ref_id.as_deref().unwrap_or(""),
                                str_arg(args, &["note"]),
                                sid.as_deref(),
                            )?;
                            Ok(format!(
                                "{} request id={} status={}: {}. The user decides in the Frog UI or with `frog approve {}`. Call check_approval with id={} to get the result.",
                                if created { "created" } else { "existing" },
                                a.id,
                                a.status,
                                a.label,
                                a.id,
                                a.id
                            ))
                        }
                        "check_approval" => {
                            let aid = args["id"]
                                .as_i64()
                                .or_else(|| args["id"].as_str().and_then(|s| s.trim().parse().ok()));
                            let Some(aid) = aid else { bail!("id is required") };
                            let dbc = db::open_db(frog_path)?;
                            let a = agent::get_approval(&dbc, aid)?;
                            Ok(format!(
                                "request id={} status={} {}{}",
                                a.id,
                                a.status,
                                a.label,
                                a.result.map(|r| format!("\nresult: {}", r)).unwrap_or_default()
                            ))
                        }
                        "get_lessons" => {
                            let rep = agent::status_report(repo_root, frog_path)?;
                            let mut s = format!("goal: {}\n", rep.goal.unwrap_or_else(|| "none".into()));
                            if rep.avoid_notes.is_empty() {
                                s.push_str("avoid: none");
                            } else {
                                for n in rep.avoid_notes {
                                    s.push_str(&format!("avoid: {}\n", n));
                                }
                            }
                            Ok(s)
                        }
                        "set_goal" => {
                            let goal = str_arg(args, &["goal", "text"]).unwrap_or("");
                            if goal.is_empty() {
                                bail!("goal is required");
                            }
                            let dbc = db::open_db(frog_path)?;
                            let branch = git::current_branch_name(repo_root)?;
                            agent::set_goal(&dbc, &branch, sid.as_deref(), goal, true)?;
                            Ok(format!("goal set: {}", goal))
                        }
                        "check_status" | "peek" | "canvas_status" => match str_arg(args, &["id"]) {
                            Some(cid) => db::build_compact_check(repo_root, frog_path, Some(cid)),
                            None => {
                                let rep = agent::status_report(repo_root, frog_path)?;
                                Ok(agent::format_status(&rep))
                            }
                        },
                        _ => bail!("unknown tool: {}", name),
                    }
                })();

                match outcome {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": text }], "isError": false }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": format!("could not complete: {:#}", e) }], "isError": true }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "Method not found" }
            }),
        };

        writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
        stdout.flush()?;
    }
    Ok(())
}
