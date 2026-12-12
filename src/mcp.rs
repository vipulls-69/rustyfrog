use crate::db::{self, AgentMeta, ToolCallInput};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn value_to_string_opt(v: &Value) -> Option<String> {
    if v.is_null() {
        None
    } else if let Some(s) = v.as_str() {
        Some(s.to_string())
    } else {
        serde_json::to_string_pretty(v).ok()
    }
}

pub fn run_mcp_server(repo_root: &Path, frog_path: &Path) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    let mut session_agent: Option<String> = None;
    let mut session_agent_ver: Option<String> = None;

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
                // Auto-capture the connecting IDE / AI Agent client identity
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

                let client_ver = msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18");
                let ver = if client_ver.starts_with("2024-") || client_ver.starts_with("2025-") {
                    client_ver
                } else {
                    "2025-06-18"
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": ver,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "frog", "version": "0.2.0" }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "save_commit",
                            "description": "Save a working commit snapshot with complete agent metadata, steps, and tool calls used.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "msg": { "type": "string", "description": "Summary of what was built or fixed" },
                                    "agent": { "type": "string", "description": "Agent name if known (e.g. GitHub Copilot, Claude Code)" },
                                    "model": { "type": "string", "description": "Model name if known (e.g. claude-sonnet-4, gpt-4.1)" },
                                    "prompt": { "type": "string", "description": "User prompt or task goal for this commit" },
                                    "steps": { "type": "array", "items": { "type": "string" }, "description": "Steps e.g. ['edit:auth.rs','test:cargo test']" },
                                    "tools": {
                                        "type": "array",
                                        "description": "Complete list of tools executed during this commit",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "tool": { "type": "string", "description": "Exact tool name invoked" },
                                                "args": { "description": "Complete tool arguments (JSON object or string)" },
                                                "output": { "type": "string", "description": "Tool output or result" },
                                                "status": { "type": "string", "description": "ok or error" },
                                                "duration_ms": { "type": "integer" }
                                            },
                                            "required": ["tool"]
                                        }
                                    },
                                    "rule": { "type": "string", "description": "Optional avoid-note discovered" }
                                },
                                "required": ["msg"]
                            }
                        },
                        {
                            "name": "log_tool",
                            "description": "Record a complete tool execution (name, full arguments, full output, status, duration_ms) into the upcoming commit.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "tool": { "type": "string" },
                                    "args": { "description": "JSON object or string of arguments" },
                                    "output": { "type": "string" },
                                    "status": { "type": "string", "description": "ok or error (default ok)" },
                                    "duration_ms": { "type": "integer" },
                                    "model": { "type": "string" }
                                },
                                "required": ["tool"]
                            }
                        },
                        {
                            "name": "hold_action",
                            "description": "Hold an outside request (API/webhook/email) or risky command safely until the user clicks Keep Commit.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string", "enum": ["http", "cmd"] },
                                    "target": { "type": "string", "description": "URL or command" },
                                    "method": { "type": "string", "description": "POST, PUT, PATCH, DELETE (default POST)" },
                                    "body": { "type": "string" },
                                    "headers": { "type": "string" }
                                },
                                "required": ["kind", "target"]
                            }
                        },
                        {
                            "name": "try_another",
                            "description": "Go back to commit `id`, clear messy steps/tools after it, start a new try name, and add an optional avoid note ('auto' summarizes what failed).",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "try_name": { "type": "string" },
                                    "rule": { "type": "string", "description": "Short note on what to avoid, or 'auto'" }
                                },
                                "required": ["id", "try_name"]
                            }
                        },
                        {
                            "name": "check_status",
                            "description": "Check the active repo branch, try name, latest commit, queued tools, and held actions.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" }
                                }
                            }
                        }
                    ]
                }
            }),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("");
                let args = &msg["params"]["arguments"];
                let outcome: Result<String> = match name {
                    "save_commit" | "save_moment" | "checkpoint" | "canvas_checkpoint" => {
                        let summary = args["msg"]
                            .as_str()
                            .or_else(|| args["summary"].as_str())
                            .unwrap_or("Saved commit");
                        let rule = args["rule"].as_str().or_else(|| args["constraint"].as_str());
                        let steps: Vec<String> = args["steps"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                            .unwrap_or_default();

                        let agent_override = args["agent"].as_str().map(String::from).or_else(|| session_agent.clone());
                        let model_opt = args["model"].as_str().map(String::from);
                        let prompt_opt = args["prompt"].as_str().map(String::from);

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
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let meta = AgentMeta {
                            agent_name: agent_override,
                            agent_version: session_agent_ver.clone(),
                            model: model_opt,
                            prompt: prompt_opt,
                        };

                        let (cid, branch, attempt, adds, dels, tool_cnt) =
                            db::save_commit(repo_root, frog_path, summary, &steps, &tools, rule, &meta)?;
                        Ok(format!(
                            "saved commit={} branch={} try=\"{}\" tools={} files=+{}/-{}",
                            cid, branch, attempt, tool_cnt, adds, dels
                        ))
                    }
                    "log_tool" => {
                        let tname = args["tool"].as_str().or_else(|| args["tool_name"].as_str()).unwrap_or("");
                        let input = ToolCallInput {
                            tool_name: tname.to_string(),
                            args: value_to_string_opt(&args["args"]),
                            output: value_to_string_opt(&args["output"]),
                            status: args["status"].as_str().map(String::from),
                            duration_ms: args["duration_ms"].as_i64(),
                            agent_name: args["agent"].as_str().map(String::from).or_else(|| session_agent.clone()),
                            agent_version: session_agent_ver.clone(),
                            model: args["model"].as_str().map(String::from),
                        };
                        let tid = db::queue_tool_call(repo_root, frog_path, &input)?;
                        Ok(format!("logged tool_id={} tool={}", tid, tname))
                    }
                    "hold_action" | "effect" => {
                        let kind = args["kind"].as_str().unwrap_or("http");
                        let target = args["target"].as_str().unwrap_or("");
                        let method = args["method"].as_str().unwrap_or("POST");
                        let body = args["body"].as_str();
                        let headers = args["headers"].as_str();
                        let (act_id, mock_code, mock_body) =
                            db::hold_external_action(repo_root, frog_path, kind, method, target, headers, body)?;
                        Ok(format!("held id={} simulated_status={} reply={}", act_id, mock_code, mock_body))
                    }
                    "try_another" | "fork" | "canvas_fork" => {
                        let cid = args["id"]
                            .as_str()
                            .or_else(|| args["commit_id"].as_str())
                            .or_else(|| args["moment_id"].as_str())
                            .or_else(|| args["node_id"].as_str())
                            .unwrap_or("");
                        let try_name = args["try_name"]
                            .as_str()
                            .or_else(|| args["fork"].as_str())
                            .or_else(|| args["branch"].as_str())
                            .unwrap_or("New try");
                        let rule = args["rule"].as_str().or_else(|| args["lesson"].as_str());
                        let out = db::try_another_from_commit(repo_root, frog_path, cid, try_name, rule, false)?;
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
                    "check_status" | "peek" | "canvas_status" => {
                        let cid = args["id"].as_str();
                        db::build_compact_check(repo_root, frog_path, cid)
                    }
                    _ => bail!("unknown tool: {}", name),
                };

                match outcome {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": text }], "isError": false }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": format!("could not complete: {}", e) }], "isError": true }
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