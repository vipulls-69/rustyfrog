mod agent;
mod db;
mod git;
mod mcp;
mod sandbox;
mod server;
mod watch;

use crate::db::{AgentMeta, ToolCallInput};
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "frog", about = "Frog — Builder workspace & complete flight recorder for AI coding agents")]
struct Cli {
    /// Print machine-readable JSON instead of text
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Set up Frog strictly inside the current folder and connect Copilot / Claude Code
    Start {
        /// Don't add Frog hooks to .claude/settings.local.json
        #[arg(long)]
        no_hooks: bool,
    },
    /// Show where you are: checkpoint, unsaved files, approvals, budget, warnings
    Status,
    /// Note a step the agent just did on the current branch
    Step {
        #[arg(short, long, default_value = "did")]
        action: String,
        #[arg(short, long)]
        detail: String,
    },
    /// Record a complete tool execution (supports CLI flags or --stdin-json from agent hooks)
    RecordTool {
        #[arg(short, long)]
        tool: Option<String>,
        #[arg(short, long)]
        args: Option<String>,
        #[arg(short, long)]
        output: Option<String>,
        #[arg(short, long, default_value = "ok")]
        status: String,
        #[arg(short, long)]
        duration_ms: Option<i64>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Read raw hook JSON payload from stdin (Claude Code / Cursor PostToolUse hooks)
        #[arg(long)]
        stdin_json: bool,
    },
    /// Run a command and record its output, exit code and duration as a tool call
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        cmd: Vec<String>,
    },
    /// Handle an agent hook event from stdin (installed by `frog start`)
    Hook {
        /// Record tool calls but don't save checkpoints after edits
        #[arg(long)]
        no_checkpoint: bool,
    },
    /// Hold an outside request or command safely until you keep the checkpoint
    Hold {
        #[arg(short, long, default_value = "http")]
        kind: String,
        #[arg(short, long)]
        target: String,
        #[arg(short, long, default_value = "POST")]
        method: String,
        #[arg(short, long)]
        body: Option<String>,
    },
    /// Save a checkpoint: file snapshot + steps + recorded tool calls
    #[command(visible_aliases = ["save", "checkpoint"])]
    Commit {
        #[arg(short, long)]
        summary: String,
        #[arg(short = 't', long = "step")]
        steps: Vec<String>,
        #[arg(short, long)]
        avoid: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        /// Run this command (e.g. tests) and record pass/fail on the checkpoint
        #[arg(long)]
        check: Option<String>,
        /// Record the outcome yourself: pass or fail
        #[arg(long)]
        outcome: Option<String>,
    },
    /// Show what changed in a checkpoint inside VS Code (or as JSON with --json)
    Changes {
        commit_id: String,
        #[arg(short, long)]
        compare_to: Option<String>,
        #[arg(short, long)]
        file: Option<String>,
    },
    /// Keep this checkpoint's work on your repo branch and run any held actions
    Keep {
        commit_id: String,
        #[arg(short, long)]
        note: Option<String>,
        #[arg(long)]
        no_save_version: bool,
        #[arg(long)]
        skip_held: bool,
        #[arg(long)]
        fresh_board: bool,
        /// Discard unsaved file changes and ignore branch mismatch
        #[arg(long)]
        force: bool,
    },
    /// Go back to an earlier checkpoint, clear messy steps/tools after it, and start a fresh try
    TryAnother {
        commit_id: String,
        #[arg(short, long)]
        name: String,
        #[arg(short, long)]
        avoid: Option<String>,
        #[arg(long)]
        auto_note: bool,
        /// Discard unsaved file changes and ignore branch mismatch
        #[arg(long)]
        force: bool,
    },
    /// Restore repo files back to a saved checkpoint
    Undo {
        commit_id: String,
        /// Discard unsaved file changes and ignore branch mismatch
        #[arg(long)]
        force: bool,
        /// Only show what would change
        #[arg(long)]
        preview: bool,
    },
    /// Compare tries side by side: checkpoints, tool calls, failures, outcome
    Tries,
    /// List approval requests (pending by default)
    Approvals {
        #[arg(short, long)]
        all: bool,
    },
    /// Approve a request from the agent (accept run, run held action, extend budget)
    Approve { id: i64 },
    /// Reject a request from the agent
    Reject { id: i64 },
    /// Limit how much the agent may do before it must ask you
    Budget {
        #[arg(long)]
        tools: Option<i64>,
        #[arg(long, visible_alias = "steps")]
        checkpoints: Option<i64>,
        #[arg(long)]
        minutes: Option<i64>,
        /// Turn the budget off
        #[arg(long)]
        off: bool,
        /// Reset the counters (same as approving a budget request)
        #[arg(long)]
        reset: bool,
    },
    /// Show or set the goal for the current run
    Goal { text: Option<String> },
    /// Open the visual Frog board for this folder's repo
    Ui {
        #[arg(short, long, default_value_t = 3333)]
        port: u16,
        #[arg(long)]
        ui_dir: Option<PathBuf>,
    },
    /// Start the MCP server for this folder
    Mcp {
        /// Don't auto-save checkpoints when files change
        #[arg(long)]
        no_watch: bool,
    },
    /// Watch the folder and auto-save checkpoints whenever files change (any agent or editor)
    Watch,
    /// List saved checkpoints on the current branch (or --all branches)
    #[command(visible_alias = "log")]
    History {
        #[arg(short, long)]
        all: bool,
    },
}

fn val_str(v: &Value) -> Option<String> {
    if v.is_null() {
        None
    } else if let Some(s) = v.as_str() {
        Some(s.to_string())
    } else {
        serde_json::to_string_pretty(v).ok()
    }
}

/// Write to stdout, quietly stopping if the reader went away (e.g. `| head`)
fn out(text: &str) {
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(text.as_bytes());
    if !text.ends_with('\n') {
        let _ = so.write_all(b"\n");
    }
    let _ = so.flush();
}

struct Printer {
    json: bool,
}

impl Printer {
    /// Print `text` normally, or `value` merged with {"ok":true} in JSON mode
    fn emit<T: Serialize>(&self, value: &T, text: impl FnOnce() -> String) {
        if self.json {
            let mut v = serde_json::to_value(value).unwrap_or(Value::Null);
            if let Value::Object(ref mut m) = v {
                m.entry("ok").or_insert(Value::Bool(true));
            } else {
                v = json!({ "ok": true, "data": v });
            }
            out(&serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            out(&text());
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let json_mode = cli.json;

    // Hooks must never break the agent: always exit 0, errors go to stderr
    if let Commands::Hook { no_checkpoint } = cli.command {
        if let Err(e) = run_hook(!no_checkpoint) {
            eprintln!("frog hook: {:#}", e);
        }
        return;
    }

    match run(cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            if json_mode {
                out(&json!({ "ok": false, "error": format!("{:#}", e) }).to_string());
            } else {
                eprintln!("Error: {:#}", e);
            }
            std::process::exit(1);
        }
    }
}

fn run_hook(auto_checkpoint: bool) -> Result<()> {
    let repo_root = match std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|s| !s.trim().is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => git::current_folder_repo()?,
    };
    let frog_path = repo_root.join(db::FROG_DIR);
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    if db::ensure_started(&repo_root, &frog_path).is_err() {
        return Ok(());
    }
    let payload: Value = serde_json::from_str(&raw)?;
    if let Some(text) = agent::handle_hook(&repo_root, &frog_path, &payload, auto_checkpoint)? {
        out(&text);
    }
    Ok(())
}

fn run(cli: Cli) -> Result<i32> {
    let repo_root = git::current_folder_repo()?;
    let frog_path = repo_root.join(db::FROG_DIR);
    let p = Printer { json: cli.json };
    let started = |r: &Path| db::ensure_started(r, &frog_path);

    match cli.command {
        Commands::Hook { .. } => unreachable!(),
        Commands::Start { no_hooks } => {
            let hooks = db::start_frog(&repo_root, &frog_path, !no_hooks)?;
            p.emit(
                &json!({ "repo": repo_root, "hooks_installed": hooks }),
                || {
                    let mut s = format!("Frog initialized for repo folder {}", repo_root.display());
                    if hooks {
                        s.push_str("\nAdded agent hooks to .claude/settings.local.json (tool calls are recorded and edits are checkpointed automatically).");
                    }
                    s
                },
            );
        }
        Commands::Status => {
            started(&repo_root)?;
            let rep = agent::status_report(&repo_root, &frog_path)?;
            p.emit(&rep, || agent::format_status(&rep));
        }
        Commands::Step { action, detail } => {
            started(&repo_root)?;
            let idx = db::queue_step(&repo_root, &frog_path, &action, &detail)?;
            p.emit(&json!({ "step": idx }), || format!("Noted step #{}: [{}] {}", idx, action, detail));
        }
        Commands::RecordTool {
            tool,
            args,
            output,
            status,
            duration_ms,
            agent,
            model,
            stdin_json,
        } => {
            started(&repo_root)?;
            let input = if stdin_json {
                let mut raw = String::new();
                std::io::stdin().read_to_string(&mut raw)?;
                let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                let parsed_tool = tool
                    .or_else(|| v["tool_name"].as_str().map(String::from))
                    .or_else(|| v["tool"].as_str().map(String::from))
                    .unwrap_or_else(|| "hook_tool".to_string());
                let parsed_args = args
                    .or_else(|| val_str(&v["tool_input"]))
                    .or_else(|| val_str(&v["args"]));
                let parsed_out = output
                    .or_else(|| val_str(&v["tool_response"]))
                    .or_else(|| val_str(&v["output"]));
                ToolCallInput {
                    tool_name: parsed_tool,
                    args: parsed_args,
                    output: parsed_out,
                    status: Some(status),
                    duration_ms,
                    agent_name: agent.or_else(|| Some("Hook Agent".to_string())),
                    model,
                    session_id: v["session_id"].as_str().map(String::from),
                    ..Default::default()
                }
            } else {
                ToolCallInput {
                    tool_name: tool.unwrap_or_else(|| "manual_tool".to_string()),
                    args,
                    output,
                    status: Some(status),
                    duration_ms,
                    agent_name: agent,
                    model,
                    ..Default::default()
                }
            };
            let id = db::queue_tool_call(&repo_root, &frog_path, &input)?;
            let dbc = db::open_db(&frog_path)?;
            let branch = git::current_branch_name(&repo_root)?;
            let warning = agent::loop_warning(&dbc, &branch, &input.tool_name)?;
            p.emit(&json!({ "tool_call_id": id, "warning": warning }), || {
                let mut s = format!("Recorded tool call #{}: {}", id, input.tool_name);
                if let Some(w) = &warning {
                    s.push_str(&format!("\n{}", w));
                }
                s
            });
        }
        Commands::Run { cmd } => {
            started(&repo_root)?;
            let rec = agent::run_and_record(&repo_root, &frog_path, &cmd, p.json)?;
            if p.json {
                p.emit(&rec, String::new);
            } else if let Some(w) = &rec.warning {
                eprintln!("{}", w);
            }
            return Ok(rec.exit_code.clamp(0, 255));
        }
        Commands::Hold { kind, target, method, body } => {
            started(&repo_root)?;
            let (id, code, mock) =
                db::hold_external_action(&repo_root, &frog_path, &kind, &method, &target, None, body.as_deref())?;
            let risk = sandbox::risk_label(&kind, &method, &target);
            p.emit(
                &json!({ "action_id": id, "simulated_status": code, "simulated_reply": mock, "risk": risk }),
                || format!("Held action #{} safely [{}] (simulated {}): {}", id, risk, code, mock),
            );
        }
        Commands::Commit { summary, steps, avoid, agent, model, prompt, check, outcome } => {
            started(&repo_root)?;
            let (outcome, check_output) = match check.as_deref() {
                Some(c) => {
                    let (o, text) = agent::run_check(&repo_root, c)?;
                    (Some(o), Some(text))
                }
                None => (outcome, None),
            };
            let meta = AgentMeta {
                agent_name: agent,
                model,
                prompt,
                outcome: outcome.clone(),
                check_cmd: check,
                check_output,
                ..Default::default()
            };
            let (id, branch, attempt, adds, dels, tool_cnt) =
                db::save_commit(&repo_root, &frog_path, &summary, &steps, &[], avoid.as_deref(), &meta)?;
            p.emit(
                &json!({
                    "commit_id": id, "branch": branch, "attempt": attempt,
                    "additions": adds, "deletions": dels, "tool_calls": tool_cnt, "outcome": outcome
                }),
                || {
                    format!(
                        "Saved checkpoint [{}] on branch '{}' (try \"{}\", tools:{}, +{} / -{} lines){} — {}",
                        id,
                        branch,
                        attempt,
                        tool_cnt,
                        adds,
                        dels,
                        match outcome.as_deref() {
                            Some("pass") => " [PASS]",
                            Some("fail") => " [FAIL]",
                            _ => "",
                        },
                        summary
                    )
                },
            );
        }
        Commands::Changes { commit_id, compare_to, file } => {
            started(&repo_root)?;
            if p.json {
                let rep = db::get_changes_for_commits(&repo_root, &frog_path, &commit_id, compare_to.as_deref())?;
                p.emit(&rep, String::new);
            } else {
                let (count, reused) = db::open_changes_in_vscode(
                    &repo_root,
                    &frog_path,
                    &commit_id,
                    compare_to.as_deref(),
                    file.as_deref(),
                    false,
                )?;
                let win = if reused { "your open VS Code window" } else { "a new VS Code window" };
                out(&format!("Opened {} changed file(s) for checkpoint [{}] in {}.", count, commit_id, win));
            }
        }
        Commands::Keep { commit_id, note, no_save_version, skip_held, fresh_board, force } => {
            started(&repo_root)?;
            let res = db::keep_commit_work(
                &repo_root,
                &frog_path,
                &commit_id,
                note.as_deref(),
                !no_save_version,
                !skip_held,
                fresh_board,
                force,
            )?;
            p.emit(&res, || {
                let mut s = match &res.version_label {
                    Some(lbl) => format!("Kept checkpoint [{}] on branch '{}' (Git commit {}).", res.commit_id, res.branch, lbl),
                    None => format!("Applied checkpoint [{}] to repo files on branch '{}'.", res.commit_id, res.branch),
                };
                if res.ran_actions > 0 || res.failed_actions > 0 {
                    s.push_str(&format!(
                        "\nHeld actions: {} ran, {} had trouble, {} from other tries dropped.",
                        res.ran_actions, res.failed_actions, res.dropped_actions
                    ));
                    for n in &res.action_notes {
                        s.push_str(&format!("\n  {}", n));
                    }
                }
                if res.fresh_board {
                    s.push_str(&format!("\nStarted a fresh Frog board on branch '{}'.", res.branch));
                }
                s
            });
        }
        Commands::TryAnother { commit_id, name, avoid, auto_note, force } => {
            started(&repo_root)?;
            let res = db::try_another_from_commit(
                &repo_root,
                &frog_path,
                &commit_id,
                &name,
                avoid.as_deref(),
                auto_note,
                force,
            )?;
            p.emit(&res, || {
                let mut s = format!(
                    "Switched to try \"{}\" from checkpoint [{}] on branch '{}': cleared {} step(s), {} tool call(s) across {} checkpoint(s), dropped {} held action(s).",
                    res.new_attempt, res.commit_id, res.branch, res.cleared_steps, res.cleared_tools, res.cleared_commits, res.dropped_actions
                );
                if let Some(tip) = &res.saved_lesson {
                    s.push_str(&format!("\nNote to avoid: {}", tip));
                }
                s
            });
        }
        Commands::Undo { commit_id, force, preview } => {
            started(&repo_root)?;
            if preview {
                let v = agent::preview_undo(&repo_root, &frog_path, &commit_id)?;
                p.emit(&v, || {
                    let files = v["files_restored"].as_array().map(|a| a.len()).unwrap_or(0);
                    match v["reason"].as_str() {
                        Some(r) => format!("Undo to [{}] would restore {} file(s), but would be refused: {}", commit_id, files, r),
                        None => format!("Undo to [{}] would restore {} file(s).", commit_id, files),
                    }
                });
            } else {
                let (branch, attempt) = db::undo_to_commit(&repo_root, &frog_path, &commit_id, force)?;
                p.emit(&json!({ "commit_id": commit_id, "branch": branch, "attempt": attempt }), || {
                    format!("Undid files back to checkpoint [{}] on branch '{}' (try \"{}\").", commit_id, branch, attempt)
                });
            }
        }
        Commands::Tries => {
            started(&repo_root)?;
            let dbc = db::open_db(&frog_path)?;
            let branch = git::current_branch_name(&repo_root)?;
            let tries = agent::compare_tries(&dbc, &branch)?;
            p.emit(&json!({ "branch": branch, "tries": tries }), || {
                let mut s = String::new();
                for t in &tries {
                    s.push_str(&format!(
                        "{} \"{}\": {} checkpoint(s), {} tool call(s) ({} failed), +{}/-{}{}{}\n",
                        if t.is_current { "*" } else { " " },
                        t.name,
                        t.checkpoints,
                        t.tool_calls,
                        t.failed_tools,
                        t.additions,
                        t.deletions,
                        match t.outcome.as_deref() {
                            Some("pass") => " [PASS]",
                            Some("fail") => " [FAIL]",
                            _ => "",
                        },
                        if t.kept { " [KEPT]" } else { "" }
                    ));
                    for l in &t.lessons {
                        s.push_str(&format!("    Avoid: {}\n", l));
                    }
                }
                s
            });
        }
        Commands::Approvals { all } => {
            started(&repo_root)?;
            let dbc = db::open_db(&frog_path)?;
            let list = agent::list_approvals(&dbc, !all)?;
            p.emit(&json!({ "approvals": list }), || {
                if list.is_empty() {
                    return "No approval requests waiting.".to_string();
                }
                list.iter()
                    .map(|a| {
                        format!(
                            "#{} [{}] {}{}{}",
                            a.id,
                            a.status,
                            a.label,
                            a.note.as_ref().map(|n| format!(" — {}", n)).unwrap_or_default(),
                            a.result.as_ref().map(|r| format!(" → {}", r)).unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        Commands::Approve { id } => {
            started(&repo_root)?;
            let a = agent::decide_approval(&repo_root, &frog_path, id, true)?;
            p.emit(&a, || format!("Approved #{}: {}", a.id, a.result.clone().unwrap_or_default()));
        }
        Commands::Reject { id } => {
            started(&repo_root)?;
            let a = agent::decide_approval(&repo_root, &frog_path, id, false)?;
            p.emit(&a, || format!("Rejected #{}: {}", a.id, a.result.clone().unwrap_or_default()));
        }
        Commands::Budget { tools, checkpoints, minutes, off, reset } => {
            started(&repo_root)?;
            let dbc = db::open_db(&frog_path)?;
            if off {
                agent::clear_budget(&dbc)?;
            } else if tools.is_some() || checkpoints.is_some() || minutes.is_some() {
                agent::set_budget(&dbc, tools, checkpoints, minutes)?;
            } else if reset {
                agent::reset_budget_baseline(&dbc)?;
            }
            let b = agent::budget_status(&dbc)?;
            p.emit(&b, || {
                if !b.enabled {
                    return "No budget set. Example: frog budget --tools 50 --minutes 30".to_string();
                }
                let lim = |v: Option<i64>| v.map(|x| x.to_string()).unwrap_or_else(|| "∞".into());
                format!(
                    "Budget: {}/{} tool calls, {}/{} checkpoints, {}/{} minutes{}",
                    b.used_tools,
                    lim(b.max_tools),
                    b.used_checkpoints,
                    lim(b.max_checkpoints),
                    b.used_minutes,
                    lim(b.max_minutes),
                    b.reason.as_ref().map(|r| format!(" — reached: {}", r)).unwrap_or_default()
                )
            });
        }
        Commands::Goal { text } => {
            started(&repo_root)?;
            let dbc = db::open_db(&frog_path)?;
            let branch = git::current_branch_name(&repo_root)?;
            if let Some(t) = text.as_deref() {
                agent::set_goal(&dbc, &branch, agent::env_session().as_deref(), t, true)?;
            }
            let g = agent::current_goal(&dbc, &branch);
            p.emit(&json!({ "branch": branch, "goal": g }), || match &g {
                Some(g) => format!("Goal: {}", g),
                None => "No goal set. Example: frog goal \"Add login rate limiting\"".to_string(),
            });
        }
        Commands::Watch => {
            started(&repo_root)?;
            eprintln!("Frog is watching {} and will auto-save checkpoints. Ctrl+C to stop.", repo_root.display());
            watch::run(&repo_root, &frog_path);
        }
        Commands::Ui { port, ui_dir } => {
            // Self-initialize: write MCP config + hooks so no manual `frog start` is needed
            db::start_frog(&repo_root, &frog_path, true)?;
            started(&repo_root)?;
            eprintln!("Frog MCP server configured in .vscode/mcp.json (VS Code starts it automatically).");
            watch::spawn(&repo_root, &frog_path);
            server::run_web_ui(&repo_root, &frog_path, port, ui_dir.as_deref())?;
        }
        Commands::Mcp { no_watch } => {
            if !frog_path.join("frog.db").exists() {
                db::start_frog(&repo_root, &frog_path, true)?;
            }
            started(&repo_root)?;
            if !no_watch {
                watch::spawn(&repo_root, &frog_path);
            }
            mcp::run_mcp_server(&repo_root, &frog_path)?;
        }
        Commands::History { all } => {
            started(&repo_root)?;
            if p.json {
                let list = db::list_commits(&repo_root, &frog_path, all)?;
                p.emit(&json!({ "commits": list }), String::new);
            } else {
                out(&db::format_history(&repo_root, &frog_path, all)?);
            }
        }
    }
    Ok(0)
}
