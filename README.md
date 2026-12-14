# Frog

Builder workspace and flight recorder for AI coding agents. Frog records runs (checkpoints, steps and tool calls) made by an agent inside a git repo, lets you review and compare tries, accept or reject runs, and exposes everything through a CLI, a local web board, agent hooks, and an MCP server.

## Requirements

- Rust (stable, 2021 edition) and Cargo: https://rustup.rs
- `git`
- A C compiler (SQLite is bundled via `rusqlite`, so no system SQLite is needed)

## Build

```bash
cargo build --release
```

The binary is produced at `target/release/frog`. To install it on your `PATH`:

```bash
cargo install --path .
```

For development: `cargo run -- <command>`.

Run the tests (they create throwaway git repos in your temp folder):

```bash
cargo test
```

## Usage

The normal workflow uses the web board (UI). The CLI is only needed occasionally.

### Quick start with the UI

1. In your git repository, set Frog up once:

   ```bash
   frog start
   ```

   This creates Frog's data, installs agent hooks, and writes the MCP config (`.vscode/mcp.json` and `.mcp.json`).

2. Open the board:

   ```bash
   frog ui            # http://localhost:3333
   frog ui --port 4000
   ```

3. Let your AI agent work as usual. Checkpoints, steps and tool calls appear on the board automatically.
4. In the board:
   - Click a checkpoint to see the run, its files (diff) and tries.
   - Use **Accept run** to commit the result to your branch, or **Reject run** to discard it.
   - Approve or reject agent requests from the banner at the top or the **Held** tab.
   - Compare attempts in the **Tries** tab and start another try from a good checkpoint.
   - Check or change the goal and budget from the **Run** and **Held** tabs.

### Starting the MCP server

The MCP server runs over stdio and is normally started by your editor or agent, not by hand.

- **VS Code (Copilot):** `frog start` writes `.vscode/mcp.json`:

  ```json
  { "servers": { "frog": { "type": "stdio", "command": "frog", "args": ["mcp"] } } }
  ```

  Open the file and click **Start** above the `frog` server, or run **MCP: List Servers** from the Command Palette and start `frog`.
- **Other agents (Claude Code, etc.):** `.mcp.json` is written with the same command; the agent starts it itself.
- **Manually:** run `frog mcp` inside the repository (it waits for JSON-RPC on stdin).

Frog must have been set up with `frog start` in that repository first.

### CLI (occasional use)

Run inside a git repository:

```bash
frog start [--no-hooks]                      # set up Frog, connect Copilot, install agent hooks
frog status                                  # goal, current checkpoint, unsaved files, budget, approvals
frog run -- cargo test                       # run a command and record it as a tool call
frog step -a did -d "added login form"       # note a step
frog record-tool -t edit_file -a '{...}'     # record a tool call (or --stdin-json from agent hooks)
frog commit -s "Add login" --check "cargo test"  # save a checkpoint, mark it pass/fail (aliases: save, checkpoint)
frog history [--all]                         # list checkpoints with [PASS]/[FAIL] (alias: log)
frog tries                                   # compare tries side by side
frog changes <id>                            # view changes in VS Code
frog keep <id>                               # accept the run: commit to your branch, run held actions
frog try-another <id> -n "attempt 2"         # roll back to a checkpoint and start a fresh try
frog undo <id> [--preview]                   # restore files to a checkpoint (or just show what would change)
frog hold -t <target>                        # hold an outside request until you accept the run
frog approvals / approve <n> / reject <n>    # answer requests from the agent
frog budget --tools 50 --minutes 30          # limit the agent; --reset, --off
frog goal "Add a login page"                 # set the goal the agent sees
frog ui --port 3333                          # open the visual board (default port 3333)
frog mcp                                     # start the MCP server over stdio
```

Add `--json` to any command for machine-readable output (`{"ok": true, ...}` or `{"ok": false, "error": ...}`).

Run `frog --help` or `frog <command> --help` for all options.

### Agent integration

`frog start` adds hooks to `.claude/settings.local.json` (kept out of git and out of checkpoints). With them, Frog works without the agent doing anything:

- **Session start:** the agent gets the goal, avoid notes from earlier tries, and any warnings.
- **First prompt:** becomes the goal if none is set.
- **Every tool call:** recorded with its input, output, status and session id.
- **Every file edit:** saved as a checkpoint automatically.
- **Loop check:** if the same tool fails 3 times in a row, the agent is told to stop and to `try_another` from the last passing checkpoint.
- **Budget:** when a limit is reached, tool calls are denied and an approval request appears. Approve it in the UI or with `frog approve <n>`.

Other agents can call `frog hook` with the same JSON on stdin, or use `FROG_SESSION=<id>` with the CLI.

The MCP server (`frog mcp`) gives agents: `save_commit`, `log_tool`, `hold_action`, `list_commits`, `get_diff`, `undo` (preview by default), `try_another`, `request_approval` / `keep_request`, `check_approval`, `get_lessons`, `set_goal`, `check_status`.

Held actions get a risk label (`read-only`, `writes-files`, `network`, `destructive`); the riskiest are shown first.

### The board

`frog ui` shows every checkpoint on a graph. The side panel has five tabs:

1. **Run:** goal, what the agent did, test outcome, and **Accept run** / **Reject run**.
2. **Files:** the diff.
3. **Tries:** each try side by side, plus agent sessions.
4. **Held:** held actions, the budget, and past approval requests.
5. **Context:** what the agent reads from Frog.

Pending approval requests appear in a banner at the top with Approve / Reject buttons.

### Safety rules

- Every command except `frog start` refuses to run in a folder where `frog start` hasn't been run, so nothing gets created by accident.
- `undo`, `keep` and `try-another` refuse to overwrite files that changed since the current checkpoint. They list the changed files. Save the changes with `frog commit`, or pass `--force` to discard them.
- Hooks never break the agent: `frog hook` always exits 0 and does nothing in folders without `frog start`.

## Project layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | CLI entry point |
| `src/agent.rs` | Hooks, sessions, goal, budget, loop check, approvals, tries |
| `src/db.rs` | SQLite storage |
| `src/git.rs` | Git helpers |
| `src/mcp.rs` | MCP server |
| `src/sandbox.rs` | Sandboxing of held actions |
| `src/server.rs` | HTTP server for the board and API |
| `src/ui/` | Web board (HTML/JS/CSS) |
