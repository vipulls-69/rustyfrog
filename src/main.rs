mod db;
mod git;
mod mcp;
mod sandbox;
mod server;

use crate::db::{AgentMeta, ToolCallInput};
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "frog", about = "Frog — Builder workspace & complete flight recorder for AI coding agents")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Set up Frog strictly inside the current folder and connect Copilot
    Start,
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
    /// Hold an outside request or command safely until you keep the commit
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
    /// Save a working commit snapshot + steps + recorded tool calls
    #[command(visible_alias = "save")]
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
    },
    /// Show what changed in this commit inside VS Code (ignores .gitignore files)
    Changes {
        commit_id: String,
        #[arg(short, long)]
        compare_to: Option<String>,
        #[arg(short, long)]
        file: Option<String>,
    },
    /// Keep this commit's work on your repo branch and run any held actions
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
        #[arg(long)]
        force: bool,
    },
    /// Go back to an earlier commit, clear messy steps/tools after it, and start a fresh try
    TryAnother {
        commit_id: String,
        #[arg(short, long)]
        name: String,
        #[arg(short, long)]
        avoid: Option<String>,
        #[arg(long)]
        auto_note: bool,
    },
    /// Restore repo files back to a saved commit
    Undo {
        commit_id: String,
        #[arg(long)]
        force: bool,
    },
    /// Open the visual Frog board for this folder's repo
    Ui {
        #[arg(short, long, default_value_t = 3333)]
        port: u16,
        #[arg(long)]
        ui_dir: Option<PathBuf>,
    },
    /// Start the Copilot MCP server for this folder
    Mcp,
    /// List saved commits on the current branch (or --all branches)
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

fn main() -> Result<()> {
    let cli = Cli::parse();
    let repo_root = git::current_folder_repo()?;
    let frog_path = repo_root.join(db::FROG_DIR);

    match cli.command {
        Commands::Start => {
            db::start_frog(&repo_root, &frog_path)?;
            println!("Frog initialized for repo folder {}", repo_root.display());
        }
        Commands::Step { action, detail } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let idx = db::queue_step(&repo_root, &frog_path, &action, &detail)?;
            println!("Noted step #{}: [{}] {}", idx, action, detail);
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
            db::ensure_started(&repo_root, &frog_path)?;
            let input = if stdin_json {
                let mut raw = String::new();
                std::io::stdin().read_to_string(&mut raw)?;
                let v: Value = serde_json::from_str(&raw).unwrap_or_else(|_| Value::Null);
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
                    agent_version: None,
                    model,
                }
            } else {
                ToolCallInput {
                    tool_name: tool.unwrap_or_else(|| "manual_tool".to_string()),
                    args,
                    output,
                    status: Some(status),
                    duration_ms,
                    agent_name: agent,
                    agent_version: None,
                    model,
                }
            };
            let id = db::queue_tool_call(&repo_root, &frog_path, &input)?;
            println!("Recorded tool call #{}: {}", id, input.tool_name);
        }
        Commands::Hold { kind, target, method, body } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let (id, code, mock) =
                db::hold_external_action(&repo_root, &frog_path, &kind, &method, &target, None, body.as_deref())?;
            println!("Held action #{} safely (simulated {}): {}", id, code, mock);
        }
        Commands::Commit { summary, steps, avoid, agent, model, prompt } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let meta = AgentMeta {
                agent_name: agent,
                agent_version: None,
                model,
                prompt,
            };
            let (id, branch, attempt, adds, dels, tool_cnt) =
                db::save_commit(&repo_root, &frog_path, &summary, &steps, &[], avoid.as_deref(), &meta)?;
            println!(
                "Saved commit [{}] on branch '{}' (try \"{}\", tools:{}, +{} / -{} lines) — {}",
                id, branch, attempt, tool_cnt, adds, dels, summary
            );
        }
        Commands::Changes { commit_id, compare_to, file } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let (count, reused) = db::open_changes_in_vscode(
                &repo_root,
                &frog_path,
                &commit_id,
                compare_to.as_deref(),
                file.as_deref(),
                false,
            )?;
            let win = if reused { "your open VS Code window" } else { "a new VS Code window" };
            println!("Opened {} changed file(s) for commit [{}] in {}.", count, commit_id, win);
        }
        Commands::Keep { commit_id, note, no_save_version, skip_held, fresh_board, force } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let out = db::keep_commit_work(
                &repo_root,
                &frog_path,
                &commit_id,
                note.as_deref(),
                !no_save_version,
                !skip_held,
                fresh_board,
                force,
            )?;
            if let Some(lbl) = out.version_label {
                println!("Kept commit [{}] on branch '{}' (Git commit {}).", out.commit_id, out.branch, lbl);
            } else {
                println!("Applied commit [{}] to repo files on branch '{}'.", out.commit_id, out.branch);
            }
            if out.ran_actions > 0 || out.failed_actions > 0 {
                println!(
                    "Held actions: {} ran, {} had trouble, {} from other tries dropped.",
                    out.ran_actions, out.failed_actions, out.dropped_actions
                );
                for n in out.action_notes {
                    println!("  {}", n);
                }
            }
            if out.fresh_board {
                println!("Started a fresh Frog board on branch '{}'.", out.branch);
            }
        }
        Commands::TryAnother { commit_id, name, avoid, auto_note } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let out = db::try_another_from_commit(
                &repo_root,
                &frog_path,
                &commit_id,
                &name,
                avoid.as_deref(),
                auto_note,
            )?;
            println!(
                "Switched to try \"{}\" from commit [{}] on branch '{}': cleared {} step(s), {} tool call(s) across {} commit(s), dropped {} held action(s).",
                out.new_attempt, out.commit_id, out.branch, out.cleared_steps, out.cleared_tools, out.cleared_commits, out.dropped_actions
            );
            if let Some(tip) = out.saved_lesson {
                println!("Note to avoid: {}", tip);
            }
        }
        Commands::Undo { commit_id, force } => {
            db::ensure_started(&repo_root, &frog_path)?;
            let (branch, attempt) = db::undo_to_commit(&repo_root, &frog_path, &commit_id, force)?;
            println!("Undid files back to commit [{}] on branch '{}' (try \"{}\").", commit_id, branch, attempt);
        }
        Commands::Ui { port, ui_dir } => {
            db::ensure_started(&repo_root, &frog_path)?;
            server::run_web_ui(&repo_root, &frog_path, port, ui_dir.as_deref())?;
        }
        Commands::Mcp => {
            db::ensure_started(&repo_root, &frog_path)?;
            mcp::run_mcp_server(&repo_root, &frog_path)?;
        }
        Commands::History { all } => {
            db::ensure_started(&repo_root, &frog_path)?;
            db::print_history(&repo_root, &frog_path, all)?;
        }
    }
    Ok(())
}