use crate::db::{self, AgentMeta, ToolCallInput};
use crate::{agent, git, sandbox};
use anyhow::{bail, Result};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;
use tiny_http::{Header, Method, Response, Server};

const EMBED_HTML: &str = include_str!("ui/index.html");
const EMBED_CSS: &str = include_str!("ui/styles.css");
const EMBED_JS: &str = include_str!("ui/app.js");

fn url_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'+' {
            bytes.push(b' ');
            i += 1;
        } else if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
            bytes.push(raw[i]);
            i += 1;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    let prefix = format!("{}=", key);
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix(&prefix))
        .map(url_decode)
}

fn load_ui_asset(dev_ui_dir: Option<&Path>, filename: &str, embedded: &'static str) -> String {
    if let Some(dir) = dev_ui_dir {
        if let Ok(content) = fs::read_to_string(dir.join(filename)) {
            return content;
        }
    }
    embedded.to_string()
}

pub fn run_web_ui(
    repo_root: &Path,
    frog_path: &Path,
    port: u16,
    dev_ui_dir: Option<&Path>,
) -> Result<()> {
    // Bind to 0.0.0.0 so local browsers, WSL, Containers, and VS Code Dev Tunnels all connect cleanly
    let addr = format!("0.0.0.0:{}", port);
    let server = Server::http(&addr).map_err(|e| anyhow::anyhow!("{}", e))?;

    let local_dev = repo_root.join("src/ui");
    let effective_ui_dir =
        dev_ui_dir.or_else(|| if local_dev.is_dir() { Some(local_dev.as_path()) } else { None });

    println!("Frog running for repo {} at http://localhost:{}", repo_root.display(), port);
    println!("Safe Hold proxy ready at http://localhost:{}/hold/<url>", port);

    for mut req in server.incoming_requests() {
        let full_url = req.url().to_string();
        let method_str = req.method().as_str().to_uppercase();

        if full_url == "/hold" || full_url.starts_with("/hold/") || full_url.starts_with("/hold?") {
            if method_str == "OPTIONS" {
                let resp = Response::from_string("")
                    .with_status_code(204)
                    .with_header(Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap())
                    .with_header(Header::from_bytes(&b"Access-Control-Allow-Methods"[..], &b"*"[..]).unwrap())
                    .with_header(Header::from_bytes(&b"Access-Control-Allow-Headers"[..], &b"*"[..]).unwrap());
                let _ = req.respond(resp);
                continue;
            }

            let mut header_target: Option<String> = None;
            let mut captured_headers = Map::new();
            for h in req.headers() {
                let k = h.field.to_string();
                let v = h.value.to_string();
                if k.eq_ignore_ascii_case("x-hold-target") || k.eq_ignore_ascii_case("x-target-url") {
                    header_target = Some(v);
                } else if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("content-length") {
                    captured_headers.insert(k, Value::String(v));
                }
            }

            let target_url = if let Some(rest) = full_url.strip_prefix("/hold/") {
                rest.to_string()
            } else if let Some((_, q)) = full_url.split_once('?') {
                query_param(q, "target").or(header_target).unwrap_or_default()
            } else {
                header_target.unwrap_or_default()
            };

            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let headers_json = if captured_headers.is_empty() {
                None
            } else {
                serde_json::to_string(&Value::Object(captured_headers)).ok()
            };

            let proxy_res: Result<(u16, String, &str)> = (|| {
                if target_url.trim().is_empty() {
                    bail!("Missing target URL. Use /hold/https://example.com/api");
                }
                if method_str == "GET" || method_str == "HEAD" {
                    let conn = db::open_db(frog_path)?;
                    let (code, mock_body) = sandbox::match_mock_reply(&conn, &target_url);
                    let effective_code = if code == 202 { 200 } else { code as u16 };
                    Ok((effective_code, mock_body, "simulated-read"))
                } else {
                    let (_, code, mock_body) = db::hold_external_action(
                        repo_root,
                        frog_path,
                        "http",
                        &method_str,
                        &target_url,
                        headers_json.as_deref(),
                        Some(&body),
                    )?;
                    Ok((code as u16, mock_body, "held-until-keep"))
                }
            })();

            let (status, payload, mode) = match proxy_res {
                Ok(t) => t,
                Err(e) => (400, serde_json::to_string(&json!({ "error": e.to_string() }))?, "error"),
            };

            let resp = Response::from_string(payload)
                .with_status_code(status)
                .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
                .with_header(Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap())
                .with_header(Header::from_bytes(&b"X-Frog-Hold"[..], mode.as_bytes()).unwrap());
            let _ = req.respond(resp);
            continue;
        }

        let (path, query) = full_url.split_once('?').unwrap_or((&full_url, ""));
        let mut body = String::new();
        let _ = req.as_reader().read_to_string(&mut body);

        let result: Result<(u16, &str, String)> = (|| match (req.method(), path) {
            (&Method::Get | &Method::Head, "/") => Ok((
                200,
                "text/html; charset=utf-8",
                load_ui_asset(effective_ui_dir, "index.html", EMBED_HTML),
            )),
            (&Method::Get | &Method::Head, "/styles.css") => Ok((
                200,
                "text/css; charset=utf-8",
                load_ui_asset(effective_ui_dir, "styles.css", EMBED_CSS),
            )),
            (&Method::Get | &Method::Head, "/app.js") => Ok((
                200,
                "application/javascript; charset=utf-8",
                load_ui_asset(effective_ui_dir, "app.js", EMBED_JS),
            )),
            (&Method::Get | &Method::Head, "/api/board") => {
                let br = query_param(query, "branch");
                let payload = db::build_board_payload(repo_root, frog_path, br.as_deref())?;
                Ok((200, "application/json", serde_json::to_string(&payload)?))
            }
            (&Method::Get, "/api/changes") => {
                let id = query_param(query, "id").unwrap_or_default();
                let compare = query_param(query, "compare");
                let report = db::get_changes_for_commits(repo_root, frog_path, &id, compare.as_deref())?;
                Ok((200, "application/json", serde_json::to_string(&report)?))
            }
            (&Method::Get, "/api/try-preview") => {
                let id = query_param(query, "id").unwrap_or_default();
                let preview = db::preview_try_another(repo_root, frog_path, &id)?;
                Ok((200, "application/json", serde_json::to_string(&preview)?))
            }
            (&Method::Get, "/api/keep-preview") => {
                let id = query_param(query, "id").unwrap_or_default();
                let preview = db::preview_keep(repo_root, frog_path, &id)?;
                Ok((200, "application/json", serde_json::to_string(&preview)?))
            }
            (&Method::Post, "/api/vscode-compare") => {
                let v: Value = serde_json::from_str(&body)?;
                let commit_id = v["commit_id"].as_str().or_else(|| v["moment_id"].as_str()).unwrap_or("");
                let compare_id = v["compare_id"].as_str();
                let file = v["file"].as_str();
                let (count, reused) =
                    db::open_changes_in_vscode(repo_root, frog_path, commit_id, compare_id, file, true)?;
                Ok((
                    200,
                    "application/json",
                    serde_json::to_string(&json!({
                        "ok": true, "opened_files": count, "reused_window": reused
                    }))?,
                ))
            }
            (&Method::Post, "/api/open-fresh-chat") => {
                let starter_file = frog_path.join("fresh-chat.md");
                let reused = git::open_file_in_vscode(repo_root, &starter_file)?;
                Ok((
                    200,
                    "application/json",
                    serde_json::to_string(&json!({ "ok": true, "reused_window": reused }))?,
                ))
            }
            (&Method::Post, "/api/keep") => {
                let v: Value = serde_json::from_str(&body)?;
                let commit_id = v["commit_id"].as_str().or_else(|| v["moment_id"].as_str()).unwrap_or("");
                let note = v["note"].as_str();
                let record_history = v["record_history"].as_bool().unwrap_or(true);
                let run_held = v["run_held"].as_bool().unwrap_or(true);
                let fresh_board = v["fresh_board"].as_bool().unwrap_or(false);
                let force = v["force"].as_bool().unwrap_or(false);
                let outcome = db::keep_commit_work(
                    repo_root,
                    frog_path,
                    commit_id,
                    note,
                    record_history,
                    run_held,
                    fresh_board,
                    force,
                )?;
                Ok((200, "application/json", serde_json::to_string(&outcome)?))
            }
            (&Method::Post, "/api/step") => {
                let v: Value = serde_json::from_str(&body)?;
                let action = v["action_type"].as_str().unwrap_or("did");
                let detail = v["detail"].as_str().unwrap_or("");
                let idx = db::queue_step(repo_root, frog_path, action, detail)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true, "step_order": idx }))?))
            }
            (&Method::Post, "/api/tool-call") => {
                let v: Value = serde_json::from_str(&body)?;
                let input = ToolCallInput {
                    tool_name: v["tool_name"].as_str().unwrap_or("").to_string(),
                    args: v["args"].as_str().map(String::from),
                    output: v["output"].as_str().map(String::from),
                    status: v["status"].as_str().map(String::from),
                    duration_ms: v["duration_ms"].as_i64(),
                    agent_name: v["agent_name"].as_str().map(String::from),
                    model: v["model"].as_str().map(String::from),
                    ..Default::default()
                };
                let id = db::queue_tool_call(repo_root, frog_path, &input)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true, "tool_call_id": id }))?))
            }
            (&Method::Post, "/api/commit" | "/api/moment") => {
                let v: Value = serde_json::from_str(&body)?;
                let summary = v["summary"].as_str().unwrap_or("Saved commit");
                let lesson = v["lesson"].as_str();
                let steps: Vec<String> = v["steps"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let meta = AgentMeta {
                    agent_name: v["agent_name"].as_str().map(String::from),
                    model: v["model"].as_str().map(String::from),
                    prompt: v["prompt"].as_str().map(String::from),
                    outcome: v["outcome"].as_str().filter(|s| !s.is_empty()).map(String::from),
                    ..Default::default()
                };
                let (id, branch, attempt, adds, dels, tool_cnt) =
                    db::save_commit(repo_root, frog_path, summary, &steps, &[], lesson, &meta)?;
                Ok((
                    200,
                    "application/json",
                    serde_json::to_string(&json!({
                        "ok": true,
                        "commit_id": id,
                        "branch": branch,
                        "attempt": attempt,
                        "additions": adds,
                        "deletions": dels,
                        "tool_calls": tool_cnt
                    }))?,
                ))
            }
            (&Method::Post, "/api/undo") => {
                let v: Value = serde_json::from_str(&body)?;
                let commit_id = v["commit_id"].as_str().or_else(|| v["moment_id"].as_str()).unwrap_or("");
                let force = v["force"].as_bool().unwrap_or(false);
                db::undo_to_commit(repo_root, frog_path, commit_id, force)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
            }
            (&Method::Post, "/api/try-another") => {
                let v: Value = serde_json::from_str(&body)?;
                let commit_id = v["commit_id"].as_str().or_else(|| v["moment_id"].as_str()).unwrap_or("");
                let attempt = v["attempt"].as_str().unwrap_or("New try");
                let lesson = v["lesson"].as_str();
                let auto_note = v["auto_note"].as_bool().unwrap_or(false);
                let force = v["force"].as_bool().unwrap_or(false);
                let out = db::try_another_from_commit(repo_root, frog_path, commit_id, attempt, lesson, auto_note, force)?;
                Ok((200, "application/json", serde_json::to_string(&out)?))
            }
            (&Method::Post, "/api/lesson") => {
                let v: Value = serde_json::from_str(&body)?;
                let commit_id = v["commit_id"].as_str().or_else(|| v["moment_id"].as_str()).unwrap_or("");
                let lesson = v["lesson"].as_str();
                db::update_commit_lesson(repo_root, frog_path, commit_id, lesson)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
            }
            (&Method::Post, "/api/delete-lesson-note") => {
                let v: Value = serde_json::from_str(&body)?;
                let note_id = v["note_id"].as_i64().unwrap_or(0);
                db::delete_lesson_note(repo_root, frog_path, note_id)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
            }
            (&Method::Post, "/api/hold") => {
                let v: Value = serde_json::from_str(&body)?;
                let kind = v["kind"].as_str().unwrap_or("http");
                let method = v["method"].as_str().unwrap_or("POST");
                let target = v["target"].as_str().unwrap_or("");
                let headers = v["headers"].as_str();
                let payload = v["payload"].as_str();
                let (id, mock_status, mock_response) =
                    db::hold_external_action(repo_root, frog_path, kind, method, target, headers, payload)?;
                Ok((
                    200,
                    "application/json",
                    serde_json::to_string(&json!({
                        "ok": true, "action_id": id, "mock_status": mock_status, "mock_response": mock_response
                    }))?,
                ))
            }
            (&Method::Post, "/api/hold-action") => {
                let v: Value = serde_json::from_str(&body)?;
                let action_id = v["action_id"].as_i64().unwrap_or(0);
                let action = v["action"].as_str().unwrap_or("");
                let conn = db::open_db(frog_path)?;
                match action {
                    "drop" => {
                        sandbox::drop_single_action(&conn, action_id)?;
                        let branch = git::current_branch_name(repo_root)?;
                        db::sync_copilot_helper(&conn, repo_root, frog_path, &branch)?;
                        Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
                    }
                    "run" => {
                        let rec = sandbox::run_single_action_by_id(repo_root, &conn, action_id)?;
                        let branch = git::current_branch_name(repo_root)?;
                        db::sync_copilot_helper(&conn, repo_root, frog_path, &branch)?;
                        Ok((200, "application/json", serde_json::to_string(&rec)?))
                    }
                    _ => bail!("Unknown action '{}'", action),
                }
            }
            (&Method::Post, "/api/approval") => {
                let v: Value = serde_json::from_str(&body)?;
                let id = v["id"].as_i64().unwrap_or(0);
                let approve = v["approve"].as_bool().unwrap_or(false);
                let a = agent::decide_approval(repo_root, frog_path, id, approve)?;
                Ok((200, "application/json", serde_json::to_string(&a)?))
            }
            (&Method::Post, "/api/budget") => {
                let v: Value = serde_json::from_str(&body)?;
                let conn = db::open_db(frog_path)?;
                if v["off"].as_bool().unwrap_or(false) {
                    agent::clear_budget(&conn)?;
                } else if v["reset"].as_bool().unwrap_or(false) {
                    agent::reset_budget_baseline(&conn)?;
                } else {
                    agent::set_budget(
                        &conn,
                        v["max_tools"].as_i64(),
                        v["max_checkpoints"].as_i64(),
                        v["max_minutes"].as_i64(),
                    )?;
                }
                Ok((200, "application/json", serde_json::to_string(&agent::budget_status(&conn)?)?))
            }
            (&Method::Post, "/api/goal") => {
                let v: Value = serde_json::from_str(&body)?;
                let conn = db::open_db(frog_path)?;
                let branch = git::current_branch_name(repo_root)?;
                agent::set_goal(&conn, &branch, None, v["goal"].as_str().unwrap_or(""), true)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
            }
            (&Method::Post, "/api/mock-rule") => {
                let v: Value = serde_json::from_str(&body)?;
                let pattern = v["pattern"].as_str().unwrap_or("");
                let status_code = v["status_code"].as_i64().unwrap_or(200);
                let response_body = v["response_body"].as_str().unwrap_or("");
                let conn = db::open_db(frog_path)?;
                let id = sandbox::add_mock_rule(&conn, pattern, status_code, response_body)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true, "id": id }))?))
            }
            (&Method::Post, "/api/delete-mock-rule") => {
                let v: Value = serde_json::from_str(&body)?;
                let id = v["id"].as_i64().unwrap_or(0);
                let conn = db::open_db(frog_path)?;
                sandbox::delete_mock_rule(&conn, id)?;
                Ok((200, "application/json", serde_json::to_string(&json!({ "ok": true }))?))
            }
            _ => Ok((404, "application/json", r#"{"error":"not found"}"#.to_string())),
        })();

        let (status, ctype, payload) = match result {
            Ok(ok) => ok,
            Err(e) => (500, "application/json", serde_json::to_string(&json!({ "error": e.to_string() }))?),
        };
        let header = Header::from_bytes(&b"Content-Type"[..], ctype.as_bytes()).unwrap();
        let _ = req.respond(Response::from_string(payload).with_status_code(status).with_header(header));
    }
    Ok(())
}