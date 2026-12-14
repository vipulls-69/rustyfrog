use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Files managed by Frog/IDE or ignore rules that must NEVER pollute moment diffs or be overwritten on undo
pub const PROTECTED_FILES: &[&str] = &[
    ".gitignore",
    ".github/copilot-instructions.md",
    ".vscode/mcp.json",
    ".vscode/settings.json",
    ".mcp.json",
    ".claude/settings.local.json",
];
pub const EMPTY_TREE_HASH: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const MAX_VSCODE_DIFF_TABS: usize = 12;

#[derive(Debug, Serialize, Clone, Default)]
pub struct FileStat {
    pub path: String,
    pub status: String, // "Added" | "Updated" | "Removed"
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct DiffReport {
    pub total_additions: usize,
    pub total_deletions: usize,
    pub files: Vec<FileStat>,
    pub patch: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct SaveResult {
    pub saved_snapshot: bool,
    pub snapshot_label: Option<String>,
    pub branch: String,
}

/// Strictly return the exact folder where the user ran `frog` (never climbs up to parent Git repos)
pub fn current_folder_repo() -> Result<PathBuf> {
    std::env::current_dir().context("Could not determine the current folder.")
}

/// Helper that pins every Git command strictly to `repo_root/.git` and `repo_root`
fn git_cmd(repo_root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_root)
        .env("GIT_DIR", repo_root.join(".git"))
        .env("GIT_WORK_TREE", repo_root);
    cmd
}

/// Initialize a local `.git` repo strictly inside `repo_root` if it does not directly have one
pub fn ensure_local_repo_ready(repo_root: &Path) -> Result<()> {
    let dot_git = repo_root.join(".git");
    if dot_git.exists() {
        return Ok(());
    }
    let init_out = Command::new("git")
        .current_dir(repo_root)
        .args(["init", "-b", "main"])
        .output()
        .or_else(|_| Command::new("git").current_dir(repo_root).arg("init").output())
        .context("Failed to initialize repo in current folder. Make sure Git is installed.")?;

    if !init_out.status.success() {
        bail!(
            "Could not initialize repo in {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&init_out.stderr).trim()
        );
    }
    Ok(())
}

pub fn current_branch_name(repo_root: &Path) -> Result<String> {
    if !repo_root.join(".git").exists() {
        return Ok("main".to_string());
    }

    let sym = git_cmd(repo_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()?;
    if sym.status.success() {
        let name = String::from_utf8_lossy(&sym.stdout).trim().to_string();
        if !name.is_empty() {
            return Ok(name);
        }
    }

    let rev = git_cmd(repo_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()?;
    if rev.status.success() {
        let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        if !sha.is_empty() {
            return Ok(format!("detached-{}", sha));
        }
    }
    Ok("main".to_string())
}

pub fn list_branches(repo_root: &Path, active: &str) -> Vec<String> {
    let mut branches = Vec::new();
    if repo_root.join(".git").exists() {
        if let Ok(out) = git_cmd(repo_root)
            .args(["for-each-ref", "--format=%(refname:short)", "refs/heads/"])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let b = line.trim();
                if !b.is_empty() && !branches.iter().any(|x| x == b) {
                    branches.push(b.to_string());
                }
            }
        }
    }
    if !branches.iter().any(|x| x == active) {
        branches.insert(0, active.to_string());
    }
    branches
}

pub fn sanitize_segment(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn has_base_commit(repo_root: &Path) -> bool {
    repo_root.join(".git").exists()
        && git_cmd(repo_root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
}

fn is_ignored_or_protected(repo_root: &Path, rel_path: &str) -> bool {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed == ".gitignore"
        || trimmed.ends_with("/.gitignore")
        || trimmed.starts_with(".frog")
        || PROTECTED_FILES.contains(&trimmed)
    {
        return true;
    }
    // Double-check against .gitignore rules so previously-tracked newly-ignored files also stay out of diffs
    git_cmd(repo_root)
        .args(["check-ignore", "-q", "--no-index", trimmed])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Remove `.gitignore`, protected config files, and any newly `.gitignore`-matched paths from a shadow index
fn strip_excluded_from_index(repo_root: &Path, index_file: &Path, has_base: bool) {
    if has_base {
        let _ = git_cmd(repo_root)
            .env("GIT_INDEX_FILE", index_file)
            .args(["reset", "-q", "HEAD", "--"])
            .args(PROTECTED_FILES)
            .output();
    }
    // Always remove `.gitignore` and protected files from snapshot trees so `.gitignore` itself is never diffed
    let _ = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", index_file)
        .args(["rm", "--cached", "-q", "--ignore-unmatch", "--"])
        .args(PROTECTED_FILES)
        .output();

    // Also strip any files matching `.gitignore` rules (even if previously tracked in HEAD)
    if let Ok(ignored_out) = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", index_file)
        .args(["ls-files", "-i", "-c", "--exclude-standard"])
        .output()
    {
        let ignored_files: Vec<String> = String::from_utf8_lossy(&ignored_out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();

        if !ignored_files.is_empty() {
            let _ = git_cmd(repo_root)
                .env("GIT_INDEX_FILE", index_file)
                .args(["rm", "--cached", "-q", "--ignore-unmatch", "--"])
                .args(&ignored_files)
                .output();
        }
    }
}

/// Write the current working files (minus ignored/protected files) as a Git tree and return its id
fn snapshot_tree(repo_root: &Path, frog_path: &Path, branch: &str) -> Result<String> {
    let work_table = frog_path.join(format!("work_table_{}", sanitize_segment(branch)));
    let has_base = has_base_commit(repo_root);

    if !work_table.exists() && has_base {
        let _ = git_cmd(repo_root)
            .env("GIT_INDEX_FILE", &work_table)
            .args(["read-tree", "HEAD"])
            .output();
    }

    // `git add -A` automatically obeys `.gitignore` for untracked files
    let add_out = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &work_table)
        .args(["add", "-A"])
        .output()?;
    if !add_out.status.success() {
        bail!("Could not read repo files for moment snapshot");
    }

    strip_excluded_from_index(repo_root, &work_table, has_base);

    let tree_out = git_cmd(repo_root)
        .env("GIT_INDEX_FILE", &work_table)
        .arg("write-tree")
        .output()?;
    if !tree_out.status.success() {
        bail!("Could not save file snapshot");
    }
    Ok(String::from_utf8(tree_out.stdout)?.trim().to_string())
}

/// Tree id of the repo's HEAD commit, if there is one
pub fn head_tree(repo_root: &Path) -> Option<String> {
    if !has_base_commit(repo_root) {
        return None;
    }
    let out = git_cmd(repo_root).args(["rev-parse", "HEAD^{tree}"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// Files whose working copy differs from `base_tree` (ignored and protected files are skipped)
pub fn unsaved_changes(
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
    base_tree: &str,
) -> Result<Vec<String>> {
    let current_tree = snapshot_tree(repo_root, frog_path, branch)?;
    if current_tree == base_tree {
        return Ok(Vec::new());
    }
    let out = git_cmd(repo_root)
        .args(["diff-tree", "-r", "--name-only", base_tree, &current_tree])
        .output()?;
    if !out.status.success() {
        bail!("Could not compare working files to the saved commit");
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && !is_ignored_or_protected(repo_root, p))
        .map(String::from)
        .collect())
}

pub fn capture_files(
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
    summary: &str,
    parent_ref: Option<&str>,
) -> Result<(String, String)> {
    let tree_id = snapshot_tree(repo_root, frog_path, branch)?;

    let mut commit_cmd = git_cmd(repo_root);
    commit_cmd.args(["commit-tree", &tree_id, "-m", summary]);
    if let Some(p) = parent_ref {
        if !p.is_empty() {
            commit_cmd.args(["-p", p]);
        }
    }
    let commit_out = commit_cmd.output()?;
    if !commit_out.status.success() {
        bail!("Could not record moment snapshot");
    }
    let snap_id = String::from_utf8(commit_out.stdout)?.trim().to_string();

    Ok((tree_id, snap_id))
}

    pub fn pin_commit_ref(repo_root: &Path, branch: &str, commit_id: &str, snap_id: &str) -> Result<()> {
        let ref_name = format!("refs/frog/{}/{}", sanitize_segment(branch), commit_id);
        let _ = git_cmd(repo_root)
            .args(["update-ref", &ref_name, snap_id])
            .output()?;
        Ok(())
    }

pub fn clear_branch_snapshots(repo_root: &Path, frog_path: &Path, branch: &str) {
    let prefix = format!("refs/frog/{}/", sanitize_segment(branch));
    if let Ok(out) = git_cmd(repo_root)
        .args(["for-each-ref", "--format=%(refname)", &prefix])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let r = line.trim();
            if !r.is_empty() {
                let _ = git_cmd(repo_root)
                    .args(["update-ref", "-d", r])
                    .output();
            }
        }
    }
    let work_table = frog_path.join(format!("work_table_{}", sanitize_segment(branch)));
    let _ = fs::remove_file(work_table);
}

pub fn restore_files_to_snapshot(
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
    target_tree: &str,
) -> Result<()> {
    let saved_protected: Vec<(&str, Option<Vec<u8>>)> = PROTECTED_FILES
        .iter()
        .map(|rel| (*rel, fs::read(repo_root.join(rel)).ok()))
        .collect();

    let (current_tree, _) =
        capture_files(repo_root, frog_path, branch, "before-undo", None)?;

    if target_tree != EMPTY_TREE_HASH {
        let checkout_out = git_cmd(repo_root)
            .args(["checkout", target_tree, "--", "."])
            .output()?;
        if !checkout_out.status.success() {
            bail!("Could not restore files to that moment");
        }
    }

    let diff_out = git_cmd(repo_root)
        .args(["diff-tree", "-r", "--name-only", "--diff-filter=D", &current_tree, target_tree])
        .output()?;

    for rel in String::from_utf8_lossy(&diff_out.stdout).lines() {
        let trimmed = rel.trim();
        if !is_ignored_or_protected(repo_root, trimmed) {
            let full = repo_root.join(trimmed);
            if full.is_file() {
                let _ = fs::remove_file(full);
            }
        }
    }

    // Restore live `.gitignore` and Frog/IDE configs untouched
    for (rel, content_opt) in saved_protected {
        if let Some(bytes) = content_opt {
            let full = repo_root.join(rel);
            if let Some(parent) = full.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(full, bytes);
        }
    }

    let work_table = frog_path.join(format!("work_table_{}", sanitize_segment(branch)));
    let _ = fs::remove_file(work_table);
    let _ = git_cmd(repo_root).arg("reset").output();
    Ok(())
}

pub fn keep_snapshot_in_repo(
    repo_root: &Path,
    frog_path: &Path,
    branch: &str,
    target_tree: &str,
    record_commit: bool,
    note: &str,
) -> Result<SaveResult> {
    restore_files_to_snapshot(repo_root, frog_path, branch, target_tree)?;

    let add_out = git_cmd(repo_root)
        .args(["add", "-A"])
        .output()
        .context("Failed to stage repo files")?;
    if !add_out.status.success() {
        bail!(
            "Could not stage repo files: {}",
            String::from_utf8_lossy(&add_out.stderr).trim()
        );
    }

    let _ = git_cmd(repo_root)
        .args(["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--", ".frog"])
        .output();

    // Keep Frog/Copilot helper files out of real repo commits (while allowing user's .gitignore if they modified it)
    let internal_configs: Vec<&str> = PROTECTED_FILES.iter().copied().filter(|f| *f != ".gitignore").collect();
    let has_base = has_base_commit(repo_root);
    if has_base {
        let _ = git_cmd(repo_root)
            .args(["reset", "-q", "HEAD", "--"])
            .args(&internal_configs)
            .output();
    } else {
        let _ = git_cmd(repo_root)
            .args(["rm", "--cached", "-q", "--ignore-unmatch", "--"])
            .args(&internal_configs)
            .output();
    }

    let work_table = frog_path.join(format!("work_table_{}", sanitize_segment(branch)));
    let _ = fs::remove_file(&work_table);

    if !record_commit {
        return Ok(SaveResult {
            saved_snapshot: false,
            snapshot_label: None,
            branch: branch.to_string(),
        });
    }

    let has_changes = if has_base {
        let diff_status = git_cmd(repo_root)
            .args(["diff", "--cached", "--quiet"])
            .status()?;
        !diff_status.success()
    } else {
        let names = git_cmd(repo_root)
            .args(["diff", "--cached", "--name-only"])
            .output()?;
        !String::from_utf8_lossy(&names.stdout).trim().is_empty()
    };

    if !has_changes {
        bail!("Your repo files on branch '{}' already match this saved state.", branch);
    }

    let commit_out = git_cmd(repo_root)
        .args(["commit", "-m", note])
        .output()
        .context("Failed to save version to repo")?;
    if !commit_out.status.success() {
        let stderr = String::from_utf8_lossy(&commit_out.stderr);
        let stdout = String::from_utf8_lossy(&commit_out.stdout);
        bail!("Could not save version: {} {}", stderr.trim(), stdout.trim());
    }

    let sha_out = git_cmd(repo_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()?;
    let short_sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();

    Ok(SaveResult {
        saved_snapshot: true,
        snapshot_label: Some(short_sha),
        branch: branch.to_string(),
    })
}

fn friendly_change_label(code: &str) -> String {
    match code {
        "A" => "Added".to_string(),
        "D" => "Removed".to_string(),
        "R" => "Renamed".to_string(),
        _ => "Updated".to_string(),
    }
}

/// Filter unified patch hunks so `.gitignore` and `.gitignore`-matched paths never show up in diffs
fn filter_patch_excluded(repo_root: &Path, raw_patch: &str) -> String {
    let mut out = String::new();
    let mut skip_section = false;

    for line in raw_patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // Format: `a/<path> b/<path>`
            let path = rest
                .rsplit(" b/")
                .next()
                .unwrap_or("")
                .trim_matches('"');
            skip_section = is_ignored_or_protected(repo_root, path);
        }
        if !skip_section {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub fn changes_between_trees(
    repo_root: &Path,
    base_tree: Option<&str>,
    target_tree: &str,
    target_snap: Option<&str>,
) -> Result<DiffReport> {
    let effective_base: Option<String> = match base_tree {
        Some(b) if !b.is_empty() => Some(b.to_string()),
        _ if has_base_commit(repo_root) => Some("HEAD".to_string()),
        _ => None,
    };

    let (status_out, num_out, patch_out) = if let Some(base) = effective_base {
        let s = git_cmd(repo_root)
            .args(["diff-tree", "-r", "--name-status", &base, target_tree])
            .output()?;
        let n = git_cmd(repo_root)
            .args(["diff-tree", "-r", "--numstat", &base, target_tree])
            .output()?;
        let p = git_cmd(repo_root)
            .args(["diff-tree", "-r", "-p", "--unified=3", &base, target_tree])
            .output()?;
        (s, n, p)
    } else if let Some(snap) = target_snap {
        let s = git_cmd(repo_root)
            .args(["diff-tree", "-r", "--root", "--name-status", snap])
            .output()?;
        let n = git_cmd(repo_root)
            .args(["diff-tree", "-r", "--root", "--numstat", snap])
            .output()?;
        let p = git_cmd(repo_root)
            .args(["diff-tree", "-r", "--root", "-p", "--unified=3", snap])
            .output()?;
        (s, n, p)
    } else {
        return Ok(DiffReport::default());
    };

    let mut status_map: HashMap<String, String> = HashMap::new();
    for line in String::from_utf8_lossy(&status_out.stdout).lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 2 {
            let code = parts[0].chars().next().unwrap_or('M').to_string();
            let path = parts.last().unwrap_or(&"").trim().to_string();
            if !is_ignored_or_protected(repo_root, &path) {
                status_map.insert(path, friendly_change_label(&code));
            }
        }
    }

    let mut files = Vec::new();
    let mut total_additions = 0usize;
    let mut total_deletions = 0usize;

    for line in String::from_utf8_lossy(&num_out.stdout).lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 3 {
            let path = parts[2..].join("\t").trim().to_string();
            if is_ignored_or_protected(repo_root, &path) {
                continue;
            }
            let additions = parts[0].parse::<usize>().unwrap_or(0);
            let deletions = parts[1].parse::<usize>().unwrap_or(0);
            total_additions += additions;
            total_deletions += deletions;
            let status = status_map.remove(&path).unwrap_or_else(|| "Updated".to_string());
            files.push(FileStat { path, status, additions, deletions });
        }
    }

    for (path, status) in status_map {
        files.push(FileStat { path, status, additions: 0, deletions: 0 });
    }

    let raw_patch = String::from_utf8_lossy(&patch_out.stdout);
    let patch = filter_patch_excluded(repo_root, &raw_patch);
    Ok(DiffReport { total_additions, total_deletions, files, patch })
}

fn is_safe_rel_path(rel: &str) -> bool {
    let p = Path::new(rel);
    !rel.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
}

fn clear_readonly_recursive(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    clear_readonly_recursive(&entry.path());
                }
            }
        }
    }
}

fn set_file_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(path, perms);
    }
}

fn read_blob_bytes(repo_root: &Path, tree_or_ref: &str, rel_path: &str) -> Vec<u8> {
    let spec = format!("{}:{}", tree_or_ref, rel_path);
    git_cmd(repo_root)
        .args(["cat-file", "blob", &spec])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default()
}

fn find_vscode_cli() -> Result<PathBuf> {
    if let Ok(custom) = std::env::var("FROG_EDITOR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let candidates: &[&str] = if cfg!(target_os = "windows") {
        &["code.cmd", "code.exe", "code-insiders.cmd", "codium.cmd"]
    } else {
        &["code", "code-insiders", "codium"]
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for cand in candidates {
                let full = dir.join(cand);
                if full.is_file() {
                    return Ok(full);
                }
            }
        }
    }

    if cfg!(target_os = "macos") {
        let mac_app =
            PathBuf::from("/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code");
        if mac_app.is_file() {
            return Ok(mac_app);
        }
    } else if cfg!(target_os = "windows") {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let win_user =
                PathBuf::from(local_app).join("Programs/Microsoft VS Code/bin/code.cmd");
            if win_user.is_file() {
                return Ok(win_user);
            }
        }
        let win_sys = PathBuf::from("C:/Program Files/Microsoft VS Code/bin/code.cmd");
        if win_sys.is_file() {
            return Ok(win_sys);
        }
    }

    bail!(
        "VS Code wasn't found automatically. Open VS Code, press Ctrl+Shift+P (Cmd+Shift+P on Mac), and run: Shell Command: Install 'code' command in PATH"
    )
}

fn is_vscode_running() -> bool {
    if std::env::var_os("VSCODE_IPC_HOOK").is_some()
        || std::env::var_os("VSCODE_PID").is_some()
        || std::env::var("TERM_PROGRAM").map(|v| v == "vscode").unwrap_or(false)
    {
        return true;
    }

    if cfg!(target_os = "windows") {
        return Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq Code.exe", "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("Code.exe"))
            .unwrap_or(false);
    }

    if cfg!(target_os = "macos") {
        return Command::new("pgrep")
            .args(["-f", "Visual Studio Code|Code - Insiders|VSCodium"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }

    let linux_running = Command::new("pgrep")
        .args(["-f", "/code|code-insiders|codium|vscode-server"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if linux_running {
        return true;
    }

    if fs::read_to_string("/proc/version")
        .map(|v| v.to_lowercase().contains("microsoft"))
        .unwrap_or(false)
    {
        if let Ok(out) = Command::new("tasklist.exe")
            .args(["/FI", "IMAGENAME eq Code.exe", "/NH"])
            .output()
        {
            if String::from_utf8_lossy(&out.stdout).contains("Code.exe") {
                return true;
            }
        }
    }

    false
}

fn prune_old_diff_sessions(stage_root: &Path, keep_name: &str) {
    let Ok(entries) = fs::read_dir(stage_root) else { return };
    let mut dirs: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_dir() || e.file_name().to_string_lossy() == keep_name {
                return None;
            }
            let mtime = e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            Some((mtime, p))
        })
        .collect();

    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_dir) in dirs.into_iter().skip(6) {
        clear_readonly_recursive(&old_dir);
        let _ = fs::remove_dir_all(&old_dir);
    }
}

pub fn launch_vscode_comparison(
    repo_root: &Path,
    frog_path: &Path,
    before_label: &str,
    after_label: &str,
    before_tree: Option<&str>,
    after_tree: &str,
    after_snap: Option<&str>,
    only_file: Option<&str>,
    async_multi: bool,
) -> Result<(usize, bool)> {
    let effective_before: Option<String> = match before_tree {
        Some(b) if !b.is_empty() => Some(b.to_string()),
        _ if has_base_commit(repo_root) => Some("HEAD".to_string()),
        _ => None,
    };

    let report = changes_between_trees(
        repo_root,
        effective_before.as_deref(),
        after_tree,
        after_snap,
    )?;

    let filtered: Vec<&FileStat> = match only_file.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target_path) => report.files.iter().filter(|f| f.path == target_path).collect(),
        None => report.files.iter().collect(),
    };

    if filtered.is_empty() {
        bail!("No tracked non-ignored file changes in this moment to compare.");
    }

    let vscode_bin = find_vscode_cli()?;
    let already_open = is_vscode_running();

    let stage_root = frog_path.join("compare-view");
    fs::create_dir_all(&stage_root)?;

    let session_name = format!(
        "{}_to_{}",
        sanitize_segment(before_label),
        sanitize_segment(after_label)
    );
    prune_old_diff_sessions(&stage_root, &session_name);

    let session_dir = stage_root.join(&session_name);
    if session_dir.exists() {
        clear_readonly_recursive(&session_dir);
        let _ = fs::remove_dir_all(&session_dir);
    }

    let before_root = session_dir.join(format!("before_{}", sanitize_segment(before_label)));
    let after_root = session_dir.join(format!("after_{}", sanitize_segment(after_label)));

    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for f in filtered.into_iter().take(MAX_VSCODE_DIFF_TABS) {
        if !is_safe_rel_path(&f.path) || is_ignored_or_protected(repo_root, &f.path) {
            continue;
        }
        let left = before_root.join(&f.path);
        let right = after_root.join(&f.path);

        if let Some(p) = left.parent() {
            fs::create_dir_all(p)?;
        }
        if let Some(p) = right.parent() {
            fs::create_dir_all(p)?;
        }

        let before_bytes = if f.status == "Added" {
            Vec::new()
        } else if let Some(ref b_ref) = effective_before {
            read_blob_bytes(repo_root, b_ref, &f.path)
        } else {
            Vec::new()
        };

        let after_bytes = if f.status == "Removed" {
            Vec::new()
        } else {
            read_blob_bytes(repo_root, after_tree, &f.path)
        };

        fs::write(&left, before_bytes)?;
        fs::write(&right, after_bytes)?;
        set_file_readonly(&left);
        set_file_readonly(&right);

        pairs.push((left, right));
    }

    if pairs.is_empty() {
        bail!("No changed files available to open in VS Code.");
    }

    let opened_count = pairs.len();
    let (first_left, first_right) = &pairs[0];

    let first_out = Command::new(&vscode_bin)
        .current_dir(repo_root)
        .args([
            "--reuse-window",
            "--skip-add-to-recently-opened",
            "--diff",
        ])
        .arg(first_left)
        .arg(first_right)
        .output()
        .context("Could not open VS Code")?;

    if !first_out.status.success() {
        let stderr = String::from_utf8_lossy(&first_out.stderr);
        bail!("VS Code reported an error: {}", stderr.trim());
    }

    if pairs.len() > 1 {
        let rest = pairs[1..].to_vec();
        let root_clone = repo_root.to_path_buf();
        let initial_wait_ms = if already_open { 120 } else { 900 };

        let open_remaining = move || {
            thread::sleep(Duration::from_millis(initial_wait_ms));
            for (left, right) in rest {
                let _ = Command::new(&vscode_bin)
                    .current_dir(&root_clone)
                    .args([
                        "--reuse-window",
                        "--skip-add-to-recently-opened",
                        "--diff",
                    ])
                    .arg(&left)
                    .arg(&right)
                    .output();
                thread::sleep(Duration::from_millis(100));
            }
        };

        if async_multi {
            thread::spawn(open_remaining);
        } else {
            open_remaining();
        }
    }

    Ok((opened_count, already_open))
}

pub fn open_file_in_vscode(repo_root: &Path, target_file: &Path) -> Result<bool> {
    let vscode_bin = find_vscode_cli()?;
    let already_open = is_vscode_running();

    let out = Command::new(&vscode_bin)
        .current_dir(repo_root)
        .args(["--reuse-window", "--skip-add-to-recently-opened"])
        .arg(target_file)
        .output()
        .context("Could not open VS Code")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("VS Code reported an error: {}", stderr.trim());
    }
    Ok(already_open)
}