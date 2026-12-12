const LANE_PALETTES = {
  dark: ["#38bdf8", "#34d399", "#f59e0b", "#a78bfa", "#fb7185", "#2dd4bf"],
  light: ["#0369a1", "#047857", "#b45309", "#6d28d9", "#be123c", "#0f766e"]
};
const CARD_W = 238, CARD_H = 112, GAP_X = 298, GAP_Y = 152;

let state = {
  board: null,
  viewedBranch: null,
  selectedId: null,
  compareId: null,
  activeTab: "timeline",
  changesCache: null,
  tryPreview: null,
  keepPreview: null,
  lastTryBanner: null,
  panX: 30,
  panY: 30,
  scale: 1,
  hasFitted: false,
  lastSig: ""
};

function currentTheme() {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

function syncThemeButton() {
  const isLight = currentTheme() === "light";
  document.getElementById("theme-icon").textContent = isLight ? "☀" : "☾";
  document.getElementById("theme-label").textContent = isLight ? "Light" : "Dark";
}

function toggleTheme() {
  const next = currentTheme() === "light" ? "dark" : "light";
  document.documentElement.dataset.theme = next;
  localStorage.setItem("frog-theme", next);
  syncThemeButton();
  if (state.board) renderBoard(state.board);
  showToast(`Switched to ${next === "light" ? "Light" : "Dark"} theme`);
}

function cssVar(name, fallback) {
  const val = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return val || fallback;
}

function showToast(msg) {
  const el = document.getElementById("toast");
  el.textContent = msg;
  el.classList.add("show");
  setTimeout(() => el.classList.remove("show"), 2600);
}

function esc(s) {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function attemptColor(attempts, name) {
  const palette = LANE_PALETTES[currentTheme()];
  const idx = Math.max(0, attempts.indexOf(name));
  return palette[idx % palette.length];
}

function applyTransform() {
  const canvas = document.getElementById("dag-canvas");
  canvas.style.transform = `translate(${state.panX}px, ${state.panY}px) scale(${state.scale})`;
  document.getElementById("zoom-reset").textContent = `${Math.round(state.scale * 100)}%`;
}

function setupPanZoom() {
  const vp = document.getElementById("dag-viewport");
  let dragging = false, startX = 0, startY = 0;

  vp.addEventListener("mousedown", (e) => {
    if (e.target.closest(".node-card") || e.target.closest(".empty-canvas-card")) return;
    dragging = true;
    startX = e.clientX - state.panX;
    startY = e.clientY - state.panY;
    vp.classList.add("dragging");
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    state.panX = e.clientX - startX;
    state.panY = e.clientY - startY;
    applyTransform();
  });
  window.addEventListener("mouseup", () => {
    dragging = false;
    vp.classList.remove("dragging");
  });

  vp.addEventListener("wheel", (e) => {
    e.preventDefault();
    if (e.ctrlKey || e.metaKey) {
      const factor = e.deltaY < 0 ? 1.1 : 0.9;
      state.scale = Math.min(1.8, Math.max(0.45, state.scale * factor));
    } else {
      state.panX -= e.deltaX;
      state.panY -= e.deltaY;
    }
    applyTransform();
  }, { passive: false });

  document.getElementById("zoom-in").onclick = () => { state.scale = Math.min(1.8, state.scale + 0.15); applyTransform(); };
  document.getElementById("zoom-out").onclick = () => { state.scale = Math.max(0.45, state.scale - 0.15); applyTransform(); };
  document.getElementById("zoom-reset").onclick = () => { state.scale = 1; applyTransform(); };
  document.getElementById("zoom-fit").onclick = fitBoard;
}

function fitBoard() {
  const vp = document.getElementById("dag-viewport");
  const svg = document.getElementById("dag-svg");
  const w = parseFloat(svg.getAttribute("width") || 800);
  const h = parseFloat(svg.getAttribute("height") || 400);
  const scaleX = (vp.clientWidth - 60) / w;
  const scaleY = (vp.clientHeight - 80) / h;
  state.scale = Math.min(1.05, Math.max(0.5, Math.min(scaleX, scaleY)));
  state.panX = 24;
  state.panY = 24;
  applyTransform();
}

async function pollBoard(forceRender = false) {
  const q = state.viewedBranch ? `?branch=${encodeURIComponent(state.viewedBranch)}` : "";
  const res = await fetch(`api/board${q}`);
  const data = await res.json();

  if (state.board && state.viewedBranch === state.board.active_branch && data.active_branch !== state.viewedBranch) {
    state.viewedBranch = data.active_branch;
    state.selectedId = null;
    state.compareId = null;
    return pollBoard(true);
  }

  state.board = data;
  if (!state.viewedBranch) state.viewedBranch = data.viewed_branch;

  updateTopbar(data);
  updateBanners(data);

  const sig = JSON.stringify([
    data.viewed_branch,
    data.active_branch,
    data.current_commit,
    data.current_attempt,
    data.commits.map(c => [c.id, c.cleared, c.lesson, c.kept_version, c.lesson_notes.length, c.held_count, c.tool_calls.length]),
    data.queued_steps.length,
    data.queued_tool_calls.length,
    data.held_actions.map(e => [e.id, e.status]),
    data.mock_rules.length
  ]);

  if (forceRender || sig !== state.lastSig) {
    state.lastSig = sig;
    if (!state.selectedId || !data.commits.some(c => c.id === state.selectedId)) {
      state.selectedId = data.current_commit || (data.commits[data.commits.length - 1]?.id ?? null);
    }
    renderBoard(data);
    if (!state.hasFitted && data.commits.length > 0) {
      state.hasFitted = true;
      fitBoard();
    }
    await refreshCommitContextAndInspector();
  }
}

function updateTopbar(data) {
  const repoEl = document.getElementById("repo-badge");
  if (repoEl && data.repo_root) {
    const folderName = data.repo_root.split(/[\\/]/).filter(Boolean).pop() || data.repo_root;
    repoEl.textContent = `repo: ${folderName}`;
    repoEl.title = data.repo_root;
  }

  const sel = document.getElementById("branch-select");
  sel.innerHTML = data.branches.map(b => {
    const marker = b === data.active_branch ? "● " : "  ";
    const selected = b === data.viewed_branch ? "selected" : "";
    return `<option value="${esc(b)}" ${selected}>${esc(marker + b)}</option>`;
  }).join("");

  document.getElementById("attempt-badge").textContent = `try: ${data.current_attempt}`;
  document.getElementById("commit-badge").textContent = `commit: ${data.current_commit || "start"}`;

  const hCount = data.ready_actions_count;
  const sPill = document.getElementById("sandbox-pill");
  document.getElementById("sandbox-text").textContent = `${hCount} held`;
  sPill.classList.toggle("active-fx", hCount > 0);
  document.getElementById("tab-sandbox-btn").innerHTML =
    `${hCount > 0 ? `Safe Hold (${hCount})` : "Safe Hold"} <kbd>3</kbd>`;

  const cb = data.context_budget;
  const pill = document.getElementById("token-pill");
  document.getElementById("token-text").textContent = `~${cb.total_tokens_est} tok (${cb.active_tips_count}/${cb.max_tips} notes)`;
  pill.classList.toggle("warn", cb.total_tokens_est > 290);
}

function updateBanners(data) {
  const ro = document.getElementById("readonly-banner");
  if (data.viewed_branch !== data.active_branch) {
    ro.style.display = "flex";
    ro.innerHTML = `<span>Viewing branch <strong>${esc(data.viewed_branch)}</strong> (view-only). Your repo is currently on branch <strong>${esc(data.active_branch)}</strong>.</span>
      <button class="btn" onclick="switchViewedBranch('${esc(data.active_branch)}')">Go to ${esc(data.active_branch)}</button>`;
  } else {
    ro.style.display = "none";
  }

  const fb = document.getElementById("fork-handoff-banner");
  if (state.lastTryBanner) {
    const info = state.lastTryBanner;
    fb.style.display = "flex";
    fb.innerHTML = `
      <span>
        <strong>Fresh Try "${esc(info.new_attempt)}" Ready on branch '${esc(info.branch)}':</strong>
        Cleared <strong>${info.cleared_steps}</strong> step(s), <strong>${info.cleared_tools}</strong> tool call(s), &amp; dropped <strong>${info.dropped_actions}</strong> held action(s).
        Start a <strong>New Copilot Chat</strong> so old chat messages don't get in the way.
      </span>
      <div style="display:flex;gap:7px;">
        <button class="btn btn-vscode" onclick="openFreshChatInVsCode()">Open Chat Starter in VS Code</button>
        <button class="btn" onclick="copyFreshStarter()">Copy Starter</button>
        <button class="btn btn-ghost" onclick="dismissTryBanner()">✕</button>
      </div>`;
  } else {
    fb.style.display = "none";
  }

  const pb = document.getElementById("pending-banner");
  const totalQueued = data.queued_steps.length + data.queued_tool_calls.length;
  if (totalQueued > 0) {
    pb.style.display = "flex";
    const stepChips = data.queued_steps.map(s => `<span class="chip">${esc(s.action_type)}: ${esc(s.detail)}</span>`).join("");
    const toolChips = data.queued_tool_calls.map(t => `<span class="chip">⚙ ${esc(t.tool_name)} (${esc(t.status)})</span>`).join("");
    pb.innerHTML = `<strong>Queued for Next Commit (${data.queued_steps.length} step, ${data.queued_tool_calls.length} tool):</strong> ${toolChips} ${stepChips}`;
  } else {
    pb.style.display = "none";
  }

  const cb = document.getElementById("compare-banner");
  if (state.compareId && state.selectedId) {
    cb.style.display = "flex";
    cb.innerHTML = `<span>Comparing Earlier Commit <strong>#${esc(state.compareId)}</strong> → Later Commit <strong>#${esc(state.selectedId)}</strong></span>
      <div style="display:flex;gap:8px;">
        <button class="btn btn-vscode" onclick="openVsCodeCompare('${esc(state.selectedId)}')">Show in VS Code</button>
        <button class="btn" onclick="clearCompare()">Done Comparing <kbd>Esc</kbd></button>
      </div>`;
  } else {
    cb.style.display = "none";
  }
}

function dismissTryBanner() {
  state.lastTryBanner = null;
  if (state.board) updateBanners(state.board);
}

function renderBoard(data) {
  const nodesEl = document.getElementById("dag-nodes");
  const svgEl = document.getElementById("dag-svg");
  nodesEl.innerHTML = "";
  svgEl.innerHTML = "";

  if (data.commits.length === 0) {
    nodesEl.innerHTML = `
      <div class="empty-canvas-card">
        <div class="sec-label">Ready for Your First Commit</div>
        <div style="font-size:14px;font-weight:600;margin-bottom:8px;">
          No saved commits on branch <code>${esc(data.viewed_branch)}</code> yet
        </div>
        <div style="font-size:12.5px;color:var(--text-2);line-height:1.5;margin-bottom:14px;">
          Ask Copilot to build something and call <code>save_commit</code>, or press <kbd>N</kbd> to save a commit yourself.
        </div>
        <div style="display:grid;grid-template-columns:1fr 1fr;gap:8px;font-size:11.5px;color:var(--muted);">
          <div><kbd>N</kbd> Save a Commit</div>
          <div><kbd>L</kbd> Log Tool Execution</div>
          <div><kbd>T</kbd> Light / Dark Theme</div>
          <div><kbd>?</kbd> All Shortcuts</div>
        </div>
      </div>`;
    svgEl.setAttribute("width", 620);
    svgEl.setAttribute("height", 340);
    return;
  }

  const laneGuideColor = cssVar("--lane-guide", "rgba(128,128,128,0.08)");
  const edgeMutedColor = cssVar("--edge-muted", "#64748b");
  const edgePrunedColor = cssVar("--edge-pruned", "#64748b");

  const attempts = [];
  data.commits.forEach(c => { if (!attempts.includes(c.attempt)) attempts.push(c.attempt); });

  const depth = {};
  const pos = {};
  data.commits.forEach(c => {
    const pCol = (c.parent_id && depth[c.parent_id] !== undefined) ? depth[c.parent_id] : -1;
    let col = pCol + 1;
    const lane = attempts.indexOf(c.attempt);
    while (Object.values(pos).some(p => p.col === col && p.lane === lane)) col++;
    depth[c.id] = col;
    pos[c.id] = { col, lane, x: 40 + col * GAP_X, y: 36 + lane * GAP_Y };
  });

  let maxX = 760, maxY = 380;
  Object.values(pos).forEach(p => {
    maxX = Math.max(maxX, p.x + CARD_W + 90);
    maxY = Math.max(maxY, p.y + CARD_H + 80);
  });
  svgEl.setAttribute("width", maxX);
  svgEl.setAttribute("height", maxY);

  attempts.forEach((_a, idx) => {
    const y = 36 + idx * GAP_Y + CARD_H / 2;
    const line = document.createElementNS("http://www.w3.org/2000/svg", "line");
    line.setAttribute("x1", "16");
    line.setAttribute("y1", y);
    line.setAttribute("x2", maxX - 24);
    line.setAttribute("y2", y);
    line.setAttribute("stroke", laneGuideColor);
    line.setAttribute("stroke-dasharray", "5 5");
    svgEl.appendChild(line);
  });

  data.commits.forEach(c => {
    if (c.parent_id && pos[c.parent_id]) {
      const p1 = pos[c.parent_id], p2 = pos[c.id];
      const x1 = p1.x + CARD_W, y1 = p1.y + CARD_H / 2;
      const x2 = p2.x, y2 = p2.y + CARD_H / 2;
      const cx = (x1 + x2) / 2;
      const color = attemptColor(attempts, c.attempt);

      const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
      path.setAttribute("d", `M ${x1} ${y1} C ${cx} ${y1}, ${cx} ${y2}, ${x2} ${y2}`);
      path.setAttribute("fill", "none");
      if (c.cleared) {
        path.setAttribute("stroke", edgePrunedColor);
        path.setAttribute("stroke-dasharray", "4 4");
        path.setAttribute("opacity", "0.5");
      } else {
        path.setAttribute("stroke", c.in_current_path ? color : edgeMutedColor);
      }
      path.setAttribute("stroke-width", c.in_current_path ? "2.4" : "1.8");
      svgEl.appendChild(path);

      const dot = document.createElementNS("http://www.w3.org/2000/svg", "circle");
      dot.setAttribute("cx", x2);
      dot.setAttribute("cy", y2);
      dot.setAttribute("r", "3.5");
      dot.setAttribute("fill", c.cleared ? edgePrunedColor : color);
      svgEl.appendChild(dot);
    }
  });

  data.commits.forEach(c => {
    const p = pos[c.id];
    const color = attemptColor(attempts, c.attempt);
    const card = document.createElement("div");
    card.className = "node-card" +
      (c.id === state.selectedId ? " selected" : "") +
      (c.id === state.compareId ? " compared" : "") +
      (c.id === data.current_commit ? " is-head" : "") +
      (c.cleared ? " is-pruned" : "");
    card.style.left = `${p.x}px`;
    card.style.top = `${p.y}px`;

    card.onclick = async (e) => {
      if (e.shiftKey && state.selectedId && state.selectedId !== c.id) {
        state.compareId = state.selectedId;
        state.selectedId = c.id;
        state.activeTab = "diff";
        syncTabButtons();
      } else {
        state.selectedId = c.id;
      }
      updateBanners(state.board);
      renderBoard(state.board);
      await refreshCommitContextAndInspector();
    };

    const keptBadge = c.kept_version
      ? `<span class="merge-flag" title="Kept in repo">✓ ${c.kept_version === "ready" ? "kept" : esc(c.kept_version)}</span> `
      : "";
    const clearedBadge = c.cleared ? `<span class="pruned-flag" title="Cleared when trying another way">cleared</span> ` : "";
    const toolBadge = c.tool_calls.length > 0 ? `<span class="tool-flag" title="Recorded tool calls">⚙${c.tool_calls.length}</span> ` : "";
    const heldBadge = c.held_count > 0 ? `<span class="fx-flag" title="Held outside actions">⛨${c.held_count}</span> ` : "";
    const totalNotes = (c.lesson ? 1 : 0) + c.lesson_notes.length;
    const noteBadge = totalNotes > 0 ? `<span class="rule-flag" title="Avoid notes">⚡${totalNotes}</span> ` : "";

    card.innerHTML = `
      <div class="node-header">
        <span class="node-fork" style="color:${color}">
          <span class="fork-dot" style="background:${color}"></span>${esc(c.attempt)}
        </span>
        <span class="node-sha">#${esc(c.id)}</span>
      </div>
      <div class="node-title">${esc(c.summary)}</div>
      <div class="node-footer">
        <span>
          <span class="stat-add">+${c.additions}</span>
          <span class="stat-del">-${c.deletions}</span>
          · ${c.steps.length}st
        </span>
        <span>
          ${clearedBadge}${toolBadge}${heldBadge}${keptBadge}${noteBadge}
          ${c.id === data.current_commit ? '<span class="head-flag">● NOW</span>' : ""}
        </span>
      </div>
    `;
    nodesEl.appendChild(card);
  });
}

async function traverseCommit(direction) {
  if (!state.board || !state.selectedId) return;
  const current = state.board.commits.find(c => c.id === state.selectedId);
  if (!current) return;

  let next = null;
  if (direction === "prev" && current.parent_id) {
    next = state.board.commits.find(c => c.id === current.parent_id);
  } else if (direction === "next") {
    const children = state.board.commits.filter(c => c.parent_id === current.id);
    next = children.find(c => c.in_current_path) || children.find(c => !c.cleared) || children[0];
  }

  if (next) {
    state.selectedId = next.id;
    renderBoard(state.board);
    await refreshCommitContextAndInspector();
  }
}

async function openVsCodeCompare(commitId, singleFile = null) {
  if (!commitId) return;
  showToast(singleFile ? `Opening ${singleFile} in VS Code...` : `Opening commit #${commitId} in VS Code...`);
  const res = await fetch("api/vscode-compare", {
    method: "POST",
    body: JSON.stringify({ commit_id: commitId, compare_id: state.compareId || null, file: singleFile })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  const where = out.reused_window ? "your open VS Code window" : "a new VS Code window";
  showToast(`Opened ${out.opened_files} file(s) in ${where}`);
}

async function openFreshChatInVsCode() {
  const res = await fetch("api/open-fresh-chat", { method: "POST" });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(out.reused_window ? "Opened chat starter in VS Code" : "Opened chat starter in a new VS Code window");
}

async function copyFreshStarter() {
  if (!state.board) return;
  await navigator.clipboard.writeText(state.board.fresh_chat_starter);
  showToast("Copied fresh chat starter — paste into a New Copilot Chat!");
}

function openVsCodeFileByIndex(idx) {
  const f = state.changesCache?.files?.[idx];
  if (f && state.selectedId) openVsCodeCompare(state.selectedId, f.path);
}

async function refreshCommitContextAndInspector() {
  if (!state.board) return;
  if (state.selectedId) {
    const cmpParam = state.compareId ? `&compare=${encodeURIComponent(state.compareId)}` : "";
    const [chRes, tryRes, keepRes] = await Promise.all([
      fetch(`api/changes?id=${encodeURIComponent(state.selectedId)}${cmpParam}`),
      fetch(`api/try-preview?id=${encodeURIComponent(state.selectedId)}`),
      fetch(`api/keep-preview?id=${encodeURIComponent(state.selectedId)}`)
    ]);
    state.changesCache = await chRes.json();
    state.tryPreview = await tryRes.json();
    state.keepPreview = await keepRes.json();
  } else {
    state.changesCache = null;
    state.tryPreview = null;
    state.keepPreview = null;
  }
  renderInspector();
}

function renderToolCallCard(tc) {
  const isOk = tc.status === "ok";
  const dur = tc.duration_ms != null ? ` · ${tc.duration_ms}ms` : "";
  const agentTag = [tc.agent_name, tc.model].filter(Boolean).join(" / ");
  return `
    <details class="tool-details">
      <summary>
        <span>
          <strong>#${tc.call_order}</strong> <code>${esc(tc.tool_name)}</code>
          <span style="color:var(--muted);font-size:10.5px;">${esc(dur)}${agentTag ? " · " + esc(agentTag) : ""}</span>
        </span>
        <span class="${isOk ? "tool-status-ok" : "tool-status-err"}">${esc(tc.status)}</span>
      </summary>
      <div style="display:flex;flex-direction:column;gap:8px;font-size:11.5px;">
        <div>
          <div class="sec-label" style="margin-bottom:3px;">Arguments</div>
          <pre class="diff-pre" style="max-height:180px;">${esc(tc.args_json || "(no arguments recorded)")}</pre>
        </div>
        <div>
          <div class="sec-label" style="margin-bottom:3px;">Output / Result</div>
          <pre class="diff-pre" style="max-height:200px;">${esc(tc.output_text || "(no output recorded)")}</pre>
        </div>
      </div>
    </details>
  `;
}

function renderInspector() {
  const body = document.getElementById("inspector-body");
  const data = state.board;
  if (!data) return;

  if (state.activeTab === "sandbox") {
    renderSafeHoldTab(body, data);
    return;
  }

  if (state.activeTab === "tokens") {
    renderCopilotTab(body, data);
    return;
  }

  const commit = data.commits.find(c => c.id === state.selectedId);
  if (!commit) {
    body.innerHTML = `
      <div class="card-box" style="margin-top:12px;">
        <div class="sec-label">Commit Details</div>
        <div style="font-size:12.5px;color:var(--text-2);line-height:1.5;">
          Pick any saved commit on the board to see its agent metadata, complete tool calls, steps, and changed files.
        </div>
      </div>`;
    return;
  }

  const canChange = data.viewed_branch === data.active_branch;
  const ch = state.changesCache || { files: [], patch: "", total_additions: 0, total_deletions: 0 };
  const hasChanges = ch.files.length > 0;
  const baseLabel = state.compareId || commit.parent_id || "start";

  if (state.activeTab === "diff") {
    const colored = (ch.patch || "No tracked file changes in this commit (.gitignore files excluded).")
      .split("\n")
      .map(line => {
        const e = esc(line);
        if (line.startsWith("+") && !line.startsWith("+++")) return `<span class="d-add">${e}</span>`;
        if (line.startsWith("-") && !line.startsWith("---")) return `<span class="d-del">${e}</span>`;
        if (line.startsWith("@@")) return `<span class="d-hunk">${e}</span>`;
        return e;
      }).join("\n");

    body.innerHTML = `
      <div class="card-box" style="display:flex;flex-direction:column;gap:10px;">
        <div style="display:flex;justify-content:space-between;align-items:center;">
          <div>
            <div class="sec-label" style="margin-bottom:2px;">What Changed</div>
            <div style="font-family:var(--font-mono);font-size:12px;">
              #${esc(baseLabel)} → <strong>#${esc(commit.id)}</strong>
              (<span class="stat-add">+${ch.total_additions}</span> / <span class="stat-del">-${ch.total_deletions}</span> lines)
            </div>
          </div>
          <button class="btn btn-primary" ${hasChanges ? "" : "disabled"} onclick="openVsCodeCompare('${commit.id}')">
            Show in VS Code <kbd>D</kbd>
          </button>
        </div>
        <div style="font-size:11.5px;color:var(--muted);">
          Opens only this commit's changed files in VS Code (<code>.gitignore</code> files excluded automatically).
        </div>
      </div>

      <div>
        <div class="sec-label">Touched Files (${ch.files.length}) — Click any file to open in VS Code</div>
        <div class="card-box" style="padding:4px 6px;">
          ${!hasChanges
            ? `<div style="font-size:11.5px;color:var(--muted);padding:6px;">No tracked files changed in this commit.</div>`
            : ch.files.map((f, idx) => `
              <div class="file-pill clickable" onclick="openVsCodeFileByIndex(${idx})">
                <span><strong>${esc(f.status)}</strong> ${esc(f.path)}</span>
                <span>
                  <span class="stat-add">+${f.additions}</span>
                  <span class="stat-del">-${f.deletions}</span>
                  <span class="open-tag">VS Code ↗</span>
                </span>
              </div>
            `).join("")}
        </div>
      </div>

      <details class="patch-details">
        <summary>Raw line changes (for quick reading)</summary>
        <pre class="diff-pre">${colored}</pre>
      </details>
    `;
    return;
  }

  const tp = state.tryPreview || { cleared_commit_ids: [], cleared_steps_count: 0, cleared_tools_count: 0, dropped_actions_count: 0, suggested_lesson: "" };
  const kp = state.keepPreview || { ready_actions: [], skipped_other_actions_count: 0 };
  const commitActions = data.held_actions.filter(e => e.commit_id === commit.id);

  const agentChips = [];
  if (commit.agent_name) {
    const ver = commit.agent_version ? ` v${commit.agent_version}` : "";
    agentChips.push(`<span class="agent-chip">agent: ${esc(commit.agent_name + ver)}</span>`);
  }
  if (commit.model) {
    agentChips.push(`<span class="agent-chip">model: ${esc(commit.model)}</span>`);
  }
  agentChips.push(`<span class="agent-chip">tools: ${commit.tool_calls.length}</span>`);

  body.innerHTML = `
    <div class="card-box">
      <div style="display:flex;justify-content:space-between;font-family:var(--font-mono);font-size:11px;color:var(--muted);margin-bottom:5px;">
        <span>commit #${esc(commit.id)} · branch:${esc(commit.branch)} · try:"${esc(commit.attempt)}"</span>
        <span>${commit.in_current_path ? '<span style="color:var(--green);font-weight:600;">● current path</span>' : (commit.cleared ? '<span style="color:var(--rose);font-weight:600;">cleared try</span>' : 'other try')}</span>
      </div>
      <div style="font-size:14px;font-weight:600;margin-bottom:4px;">${esc(commit.summary)}</div>
      <div style="font-size:11px;color:var(--muted);font-family:var(--font-mono);">
        ${esc(commit.created_at)} · <span class="stat-add">+${commit.additions}</span> / <span class="stat-del">-${commit.deletions}</span> lines
      </div>
      <div class="agent-meta-row">${agentChips.join("")}</div>
      ${commit.prompt ? `
        <div style="margin-top:8px;padding-top:8px;border-top:1px solid var(--border);font-size:11.5px;color:var(--text-2);">
          <span class="label-muted">Prompt:</span> ${esc(commit.prompt)}
        </div>` : ""}
    </div>

    ${commit.kept_version ? `
      <div class="merge-callout">
        ✓ Kept on repo branch '${esc(data.viewed_branch)}' (${commit.kept_version === "ready" ? "files applied" : "Git commit " + esc(commit.kept_version)})
      </div>
    ` : ""}

    <div style="display:flex;gap:6px;flex-wrap:wrap;">
      <button class="btn btn-vscode" ${hasChanges ? "" : "disabled"} onclick="openVsCodeCompare('${commit.id}')">
        Changes <kbd>D</kbd>
      </button>
      <button class="btn btn-merge" ${canChange ? "" : "disabled"} onclick="toggleExclusiveDrawer('keep-drawer')">
        Keep Commit <kbd>M</kbd>
      </button>
      <button class="btn btn-primary" ${canChange ? "" : "disabled"} onclick="toggleExclusiveDrawer('try-drawer')">
        Try Another <kbd>F</kbd>
      </button>
      <button class="btn" ${canChange ? "" : "disabled"} onclick="undoCommit('${commit.id}')">
        Undo <kbd>R</kbd>
      </button>
      <button class="btn" onclick="toggleExclusiveDrawer('rule-drawer')">+ Avoid Note</button>
    </div>

    <!-- Try Another Way Drawer -->
    <div id="try-drawer" class="drawer-form">
      <div class="sec-label" style="margin:0;">Try Another Way from Commit #${esc(commit.id)}</div>
      <div class="wipe-preview-box">
        ${tp.cleared_commit_ids.length > 0 || tp.cleared_steps_count > 0 || tp.cleared_tools_count > 0
          ? `<strong>Clean Reset:</strong> Clears <strong>${tp.cleared_steps_count}</strong> step(s) and <strong>${tp.cleared_tools_count}</strong> tool call(s) across <strong>${tp.cleared_commit_ids.length}</strong> later commit(s) (${tp.cleared_commit_ids.map(x => "#" + esc(x)).join(", ")}) and drops <strong>${tp.dropped_actions_count}</strong> held action(s).`
          : `Starts a clean new try from commit #${esc(commit.id)}.`}
      </div>
      <input id="try-name" placeholder="Name this new try (e.g. Simpler form validation)" />
      <label class="check-row">
        <input type="checkbox" id="try-inject-chk" ${tp.suggested_lesson ? "checked" : ""} />
        <span>Leave a short "what to avoid" note from the cleared commits</span>
      </label>
      <div style="display:flex;gap:6px;">
        <input id="try-rule" value="${esc(tp.suggested_lesson || "")}" placeholder="Short note on what didn't work..." />
        ${tp.suggested_lesson ? `<button class="btn" type="button" onclick="fillSuggestedNote()">Auto</button>` : ""}
      </div>
      <button class="btn btn-primary" onclick="submitTryAnother('${commit.id}')">
        Clear Mess &amp; Start New Try
      </button>
    </div>

    <!-- Keep Commit Drawer -->
    <div id="keep-drawer" class="drawer-form">
      <div class="sec-label" style="margin:0;">Keep Commit #${esc(commit.id)} on branch '${esc(data.active_branch)}'</div>
      <input id="keep-note" value="${esc(commit.summary)}" placeholder="Git commit message..." />

      <div class="card-box" style="padding:8px 10px;font-size:11.5px;">
        <div style="font-weight:700;color:var(--violet);margin-bottom:4px;">
          ⛨ Held Outside Actions: ${kp.ready_actions.length} ready to run
          ${kp.skipped_other_actions_count > 0 ? `<span style="color:var(--muted);font-weight:400;">(${kp.skipped_other_actions_count} from other tries skipped)</span>` : ""}
        </div>
        ${kp.ready_actions.length === 0
          ? `<div style="color:var(--muted);">No outside actions waiting on this path.</div>`
          : kp.ready_actions.map(e => `
            <div style="font-family:var(--font-mono);font-size:10.5px;padding:2px 0;">
              • [${esc(e.method)}] ${esc(e.target)}
            </div>
          `).join("")}
      </div>

      ${kp.ready_actions.length > 0 ? `
        <label class="check-row">
          <input type="checkbox" id="keep-run-chk" checked />
          <span>Run ${kp.ready_actions.length} held outside action(s) now</span>
        </label>
      ` : ""}

      <label class="check-row">
        <input type="checkbox" id="keep-version-chk" checked onchange="updateKeepBtnLabel()" />
        <span>Create real Git commit on branch '${esc(data.active_branch)}'</span>
      </label>
      <label class="check-row">
        <input type="checkbox" id="keep-fresh-chk" />
        <span>Start a fresh Frog board after keeping</span>
      </label>
      <button class="btn btn-merge" id="keep-submit-btn" onclick="submitKeep('${commit.id}')">
        Keep Commit &amp; Save to Repo
      </button>
    </div>

    <!-- Avoid Note Drawer -->
    <div id="rule-drawer" class="drawer-form">
      <div class="sec-label" style="margin:0;">Note for Copilot to Avoid (max 120 chars)</div>
      <input id="rule-input" value="${esc(commit.lesson || "")}" placeholder="What should Copilot avoid here?" />
      <div style="display:flex;gap:6px;">
        <button class="btn btn-primary" onclick="saveLesson('${commit.id}', document.getElementById('rule-input').value)">Save Note</button>
        ${commit.lesson ? `<button class="btn btn-danger" onclick="saveLesson('${commit.id}', '')">Remove</button>` : ""}
      </div>
    </div>

    ${(commit.lesson_notes.length > 0 || commit.lesson) ? `
      <div>
        <div class="sec-label">Things to Avoid</div>
        ${commit.lesson_notes.map(ln => `
          <div class="rule-callout" style="margin-bottom:6px;display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <div>
              <div style="font-family:var(--font-mono);font-size:10px;opacity:0.85;">
                After clearing ${ln.cleared_steps} step(s) in "${esc(ln.dropped_attempt || "earlier try")}"
              </div>
              <div>⚡ ${esc(ln.note)}</div>
            </div>
            <button class="btn btn-danger" onclick="deleteLessonNote(${ln.id})">Remove</button>
          </div>
        `).join("")}
        ${commit.lesson ? `<div class="rule-callout">⚡ ${esc(commit.lesson)}</div>` : ""}
      </div>
    ` : ""}

    <div>
      <div class="sec-label">Recorded Tool Calls (${commit.tool_calls.length}) — Click to expand full Args &amp; Output</div>
      ${commit.tool_calls.length === 0
        ? `<div style="font-size:12px;color:var(--muted);">No structured tool calls logged on this commit yet.</div>`
        : commit.tool_calls.map(renderToolCallCard).join("")}
    </div>

    ${commitActions.length > 0 ? `
      <div>
        <div class="sec-label">Held Actions at Commit #${esc(commit.id)} (${commitActions.length})</div>
        ${commitActions.map(renderActionCard).join("")}
      </div>
    ` : ""}

    <div>
      <div class="sec-label">Execution Steps (${commit.steps.length})</div>
      ${commit.steps.map(s => `
        <div class="step-row">
          <span class="step-idx">${s.step_order}.</span>
          <span class="step-kind kind-${esc(s.action_type)}">${esc(s.action_type)}</span>
          <span>${esc(s.detail)}</span>
        </div>
      `).join("")}
    </div>
  `;
}

function renderActionCard(e) {
  return `
    <div class="fx-card ${e.status === "dropped" ? "discarded" : ""}">
      <div style="display:flex;justify-content:space-between;align-items:center;">
        <span style="font-family:var(--font-mono);font-weight:700;">
          #${e.id} [${esc(e.method)}] <span style="color:var(--muted);font-weight:400;">try:"${esc(e.attempt)}" ${e.commit_id ? "· #" + esc(e.commit_id) : "· waiting"}</span>
        </span>
        <span class="fx-status fx-${esc(e.status)}">${esc(e.status)}</span>
      </div>
      <div style="font-family:var(--font-mono);word-break:break-all;color:var(--cyan);">${esc(e.target)}</div>
      ${e.payload ? `<div style="font-family:var(--font-mono);font-size:10.5px;color:var(--muted);word-break:break-all;">sent: ${esc(e.payload)}</div>` : ""}
      ${e.result_note
        ? `<div style="font-family:var(--font-mono);font-size:10.5px;color:var(--green);">outcome: ${esc(e.result_note)}</div>`
        : `<div style="font-family:var(--font-mono);font-size:10.5px;color:var(--muted);">simulated (${e.mock_status}): ${esc(e.mock_response)}</div>`}
      ${e.status === "held" ? `
        <div style="display:flex;gap:6px;margin-top:2px;">
          <button class="btn btn-merge" onclick="heldActionCmd(${e.id}, 'run')">Run Now</button>
          <button class="btn btn-danger" onclick="heldActionCmd(${e.id}, 'drop')">Drop</button>
        </div>
      ` : ""}
    </div>
  `;
}

function renderSafeHoldTab(body, data) {
  const proxyBase = `${window.location.origin}/hold/`;
  const readyHeld = data.held_actions.filter(e => e.status === "held" && e.in_current_path);
  const pastOrDropped = data.held_actions.filter(e => !(e.status === "held" && e.in_current_path));

  body.innerHTML = `
    <div class="card-box">
      <div class="sec-label">Safe Hold (Outside Actions)</div>
      <div style="font-size:12px;line-height:1.45;margin-bottom:8px;color:var(--text-2);">
        External calls (webhooks, emails, API mutations) stay safely on hold while you experiment—and only run when you click <strong>Keep Commit</strong>.
      </div>
      <div style="font-family:var(--font-mono);font-size:11px;background:var(--surface-2);padding:7px 9px;border-radius:6px;border:1px solid var(--border);word-break:break-all;">
        Hold URL prefix: <span style="color:var(--cyan)">${esc(proxyBase)}https://example.com/...</span>
      </div>
      <div style="display:flex;gap:7px;margin-top:8px;">
        <button class="btn" onclick="toggleExclusiveDrawer('fx-form')">+ Hold an Action</button>
        <button class="btn" onclick="toggleExclusiveDrawer('mock-form')">+ Add Fake Reply</button>
      </div>
    </div>

    <div id="fx-form" class="drawer-form">
      <div class="sec-label" style="margin:0;">Hold an External Request or Command</div>
      <div style="display:flex;gap:6px;">
        <select id="fx-kind" style="width:110px;" onchange="document.getElementById('fx-method').style.display = this.value==='cmd' ? 'none' : 'block'">
          <option value="http" selected>Web Call</option>
          <option value="cmd">Command</option>
        </select>
        <select id="fx-method" style="width:105px;">
          <option value="POST" selected>POST</option>
          <option value="PUT">PUT</option>
          <option value="PATCH">PATCH</option>
          <option value="DELETE">DELETE</option>
        </select>
      </div>
      <input id="fx-target" placeholder="https://httpbin.org/post  or  echo 'hello' > note.txt" />
      <textarea id="fx-payload" rows="2" placeholder="Optional message or JSON body"></textarea>
      <button class="btn btn-primary" onclick="submitHeldAction()">Put on Safe Hold</button>
    </div>

    <div id="mock-form" class="drawer-form">
      <div class="sec-label" style="margin:0;">Fake Reply While Held</div>
      <div style="display:flex;gap:6px;">
        <input id="mock-pattern" placeholder="URL part (e.g. hooks.slack.com)" />
        <input id="mock-code" value="200" style="width:80px;" />
      </div>
      <input id="mock-body" value='{"ok":true,"simulated":true}' placeholder="Fake reply returned while held" />
      <button class="btn btn-primary" onclick="submitMockRule()">Save Fake Reply</button>
    </div>

    <div>
      <div class="sec-label">Waiting for Keep Commit (${readyHeld.length})</div>
      ${readyHeld.length === 0
        ? `<div style="font-size:12px;color:var(--muted);">No outside actions waiting right now.</div>`
        : readyHeld.map(renderActionCard).join("")}
    </div>

    ${data.mock_rules.length > 0 ? `
      <div>
        <div class="sec-label">Fake Replies (${data.mock_rules.length})</div>
        ${data.mock_rules.map(m => `
          <div class="step-row" style="justify-content:space-between;align-items:center;">
            <div style="font-family:var(--font-mono);font-size:11px;">
              <strong style="color:var(--cyan)">${esc(m.pattern)}</strong> → ${m.status_code} <code>${esc(m.response_body)}</code>
            </div>
            <button class="btn btn-danger" onclick="deleteMockRule(${m.id})">✕</button>
          </div>
        `).join("")}
      </div>
    ` : ""}

    <div>
      <div class="sec-label">Completed &amp; Dropped (${pastOrDropped.length})</div>
      ${pastOrDropped.length === 0
        ? `<div style="font-size:12px;color:var(--muted);">Nothing completed or dropped yet.</div>`
        : pastOrDropped.map(renderActionCard).join("")}
    </div>
  `;
}

function renderCopilotTab(body, data) {
  const cb = data.context_budget;
  const pct = Math.min(100, Math.round((cb.total_tokens_est / 340) * 100));
  const activeNotes = data.commits.flatMap(c => c.lesson_notes).filter(r => r.in_current_path);
  const activeCommitTips = data.commits.filter(c => c.in_current_path && c.lesson);

  body.innerHTML = `
    <div class="card-box">
      <div class="sec-label">Copilot Context Size (branch: ${esc(data.viewed_branch)})</div>
      <div style="display:flex;justify-content:space-between;font-size:13px;font-weight:700;">
        <span>~${cb.total_tokens_est} tokens</span>
        <span style="color:var(--green);font-weight:600;">${cb.cleared_commits_count} cleared commit(s) left out</span>
      </div>
      <div class="meter-bar"><div class="meter-fill" style="width:${pct}%"></div></div>
      <div style="font-size:11.5px;color:var(--muted);display:flex;justify-content:space-between;font-family:var(--font-mono);">
        <span>Helper note: ~${cb.prompt_tokens_est} tok</span>
        <span>5 MCP tools: ~${cb.mcp_tokens_est} tok</span>
      </div>
      ${data.last_agent_name || data.last_model ? `
        <div style="margin-top:8px;font-family:var(--font-mono);font-size:11px;color:var(--cyan);">
          Last Connected Agent: ${esc(data.last_agent_name || "MCP Client")}${data.last_model ? " (" + esc(data.last_model) + ")" : ""}
        </div>` : ""}
    </div>

    <div>
      <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
        <span class="sec-label" style="margin:0;">Fresh Chat Starter</span>
        <div style="display:flex;gap:6px;">
          <button class="btn btn-vscode" onclick="openFreshChatInVsCode()">Open in VS Code</button>
          <button class="btn" onclick="copyFreshStarter()">Copy</button>
        </div>
      </div>
      <pre class="diff-pre">${esc(data.fresh_chat_starter)}</pre>
    </div>

    <div>
      <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
        <span class="sec-label" style="margin:0;">Copilot Instructions Block</span>
        <button class="btn" onclick="copyCopilotNote()">Copy</button>
      </div>
      <pre class="diff-pre">${esc(data.copilot_note_preview)}</pre>
    </div>

    <div>
      <div class="sec-label">Active Avoid-Notes (${activeNotes.length + activeCommitTips.length})</div>
      ${activeNotes.length === 0 && activeCommitTips.length === 0
        ? `<div style="font-size:12px;color:var(--muted);">No avoid-notes active right now.</div>`
        : ""}
      ${activeNotes.map(ln => `
        <div class="step-row" style="justify-content:space-between;align-items:center;">
          <div>
            <div style="font-family:var(--font-mono);font-size:10.5px;color:var(--amber);">After commit #${esc(ln.commit_id)} (${ln.cleared_steps} steps cleared)</div>
            <div>${esc(ln.note)}</div>
          </div>
          <button class="btn btn-danger" onclick="deleteLessonNote(${ln.id})">Remove</button>
        </div>
      `).join("")}
      ${activeCommitTips.map(c => `
        <div class="step-row" style="justify-content:space-between;align-items:center;">
          <div>
            <div style="font-family:var(--font-mono);font-size:10.5px;color:var(--amber);">Commit #${esc(c.id)}</div>
            <div>${esc(c.lesson)}</div>
          </div>
          <button class="btn btn-danger" onclick="saveLesson('${c.id}', '')">Remove</button>
        </div>
      `).join("")}
    </div>
  `;
}

function fillSuggestedNote() {
  const inp = document.getElementById("try-rule");
  if (inp && state.tryPreview) {
    inp.value = state.tryPreview.suggested_lesson || "";
    const chk = document.getElementById("try-inject-chk");
    if (chk) chk.checked = true;
  }
}

function toggleExclusiveDrawer(targetId) {
  ["keep-drawer", "try-drawer", "rule-drawer", "fx-form", "mock-form"].forEach(id => {
    const el = document.getElementById(id);
    if (!el) return;
    el.style.display = id === targetId ? (el.style.display === "flex" ? "none" : "flex") : "none";
  });
}

function updateKeepBtnLabel() {
  const chk = document.getElementById("keep-version-chk");
  const btn = document.getElementById("keep-submit-btn");
  if (chk && btn) {
    btn.textContent = chk.checked ? "Keep Commit & Save to Repo" : "Apply Files to Repo";
  }
}

async function submitKeep(commit_id) {
  const note = document.getElementById("keep-note")?.value.trim() || "";
  const record_history = document.getElementById("keep-version-chk")?.checked ?? true;
  const run_held = document.getElementById("keep-run-chk")?.checked ?? true;
  const fresh_board = document.getElementById("keep-fresh-chk")?.checked ?? false;

  const res = await fetch("api/keep", {
    method: "POST",
    body: JSON.stringify({ commit_id, note, record_history, run_held, fresh_board })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);

  if (out.fresh_board) {
    state.selectedId = null;
    state.compareId = null;
  }
  const fxNote = out.ran_actions > 0 ? ` + ran ${out.ran_actions} held action(s)` : "";
  const msg = out.saved_version
    ? `Kept commit #${commit_id} on '${out.branch}' (${out.version_label})${fxNote}`
    : `Applied commit #${commit_id} on '${out.branch}'${fxNote}`;
  showToast(msg);
  pollBoard(true);
}

async function submitTryAnother(commit_id) {
  const attempt = document.getElementById("try-name")?.value.trim();
  if (!attempt) return showToast("Give this new try a name");
  const inject = document.getElementById("try-inject-chk")?.checked ?? false;
  const rawRule = document.getElementById("try-rule")?.value.trim() || "";
  const lesson = inject ? rawRule : null;

  const res = await fetch("api/try-another", {
    method: "POST",
    body: JSON.stringify({ commit_id, attempt, lesson, auto_note: false })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);

  state.lastTryBanner = out;
  showToast(`Started "${out.new_attempt}" (cleared ${out.cleared_steps} step(s), ${out.cleared_tools} tool(s))`);
  pollBoard(true);
}

async function deleteLessonNote(note_id) {
  await fetch("api/delete-lesson-note", { method: "POST", body: JSON.stringify({ note_id }) });
  showToast("Avoid-note removed");
  pollBoard(true);
}

async function submitHeldAction() {
  const kind = document.getElementById("fx-kind").value;
  const method = document.getElementById("fx-method").value;
  const target = document.getElementById("fx-target").value.trim();
  const payload = document.getElementById("fx-payload").value.trim() || null;
  if (!target) return showToast("Enter a web address or command");

  const res = await fetch("api/hold", {
    method: "POST",
    body: JSON.stringify({ kind, method, target, payload })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(`Held action #${out.action_id} safely`);
  pollBoard(true);
}

async function heldActionCmd(action_id, action) {
  const res = await fetch("api/hold-action", {
    method: "POST",
    body: JSON.stringify({ action_id, action })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(action === "drop" ? `Dropped action #${action_id}` : `Ran action #${action_id} (${out.status})`);
  pollBoard(true);
}

async function submitMockRule() {
  const pattern = document.getElementById("mock-pattern").value.trim();
  const status_code = parseInt(document.getElementById("mock-code").value || "200", 10);
  const response_body = document.getElementById("mock-body").value.trim();
  if (!pattern) return showToast("Enter a URL part to match");

  const res = await fetch("api/mock-rule", {
    method: "POST",
    body: JSON.stringify({ pattern, status_code, response_body })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(`Saved fake reply for '${pattern}'`);
  pollBoard(true);
}

async function deleteMockRule(id) {
  await fetch("api/delete-mock-rule", { method: "POST", body: JSON.stringify({ id }) });
  showToast("Removed fake reply");
  pollBoard(true);
}

function switchViewedBranch(branch) {
  state.viewedBranch = branch;
  state.selectedId = null;
  state.compareId = null;
  state.hasFitted = false;
  pollBoard(true);
}

function clearCompare() {
  state.compareId = null;
  updateBanners(state.board);
  renderBoard(state.board);
  refreshCommitContextAndInspector();
}

async function undoCommit(commit_id) {
  const res = await fetch("api/undo", { method: "POST", body: JSON.stringify({ commit_id, force: false }) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(`Undid files back to commit #${commit_id}`);
  pollBoard(true);
}

async function saveLesson(commit_id, lesson) {
  await fetch("api/lesson", { method: "POST", body: JSON.stringify({ commit_id, lesson }) });
  showToast(lesson ? "Avoid-note saved" : "Avoid-note removed");
  pollBoard(true);
}

async function copyCopilotNote() {
  if (!state.board) return;
  await navigator.clipboard.writeText(state.board.copilot_note_preview);
  showToast("Copied Copilot helper note!");
}

function setActiveTab(tabName) {
  state.activeTab = tabName;
  syncTabButtons();
  renderInspector();
}

function syncTabButtons() {
  document.querySelectorAll(".tab").forEach(btn => {
    btn.classList.toggle("active", btn.dataset.tab === state.activeTab);
  });
}

function openPalette() {
  const modal = document.getElementById("modal-palette");
  const input = document.getElementById("palette-input");
  modal.style.display = "flex";
  input.value = "";
  renderPaletteResults("");
  input.focus();
}

function toggleShortcutsModal() {
  const modal = document.getElementById("modal-shortcuts");
  modal.style.display = modal.style.display === "flex" ? "none" : "flex";
}

function renderPaletteResults(q) {
  const box = document.getElementById("palette-results");
  if (!state.board) return;
  const term = q.toLowerCase();
  const matches = state.board.commits.filter(c =>
    c.id.includes(term) ||
    c.attempt.toLowerCase().includes(term) ||
    c.summary.toLowerCase().includes(term) ||
    (c.agent_name || "").toLowerCase().includes(term) ||
    (c.model || "").toLowerCase().includes(term) ||
    (c.lesson || "").toLowerCase().includes(term) ||
    c.lesson_notes.some(r => r.note.toLowerCase().includes(term)) ||
    c.tool_calls.some(t => t.tool_name.toLowerCase().includes(term) || (t.args_json || "").toLowerCase().includes(term)) ||
    c.steps.some(s => s.detail.toLowerCase().includes(term))
  );
  box.innerHTML = matches.map(c => `
    <div class="palette-item" onclick="jumpToCommit('${c.id}')">
      <div>
        <strong>#${esc(c.id)}</strong>
        <span style="color:var(--cyan)">(${esc(c.attempt)})</span>
        ${c.tool_calls.length > 0 ? `<span class="tool-flag">⚙${c.tool_calls.length}</span>` : ""}
        ${c.cleared ? '<span class="pruned-flag">cleared</span>' : ""} — ${esc(c.summary)}
      </div>
      <span style="font-family:var(--font-mono);font-size:11px;color:var(--muted);">+${c.additions}/-${c.deletions}</span>
    </div>
  `).join("") || `<div style="padding:10px;color:var(--muted);font-size:12px;">No matching commits found.</div>`;
}

function jumpToCommit(id) {
  document.getElementById("modal-palette").style.display = "none";
  state.selectedId = id;
  renderBoard(state.board);
  refreshCommitContextAndInspector();
}

document.getElementById("branch-select").onchange = (e) => switchViewedBranch(e.target.value);
document.getElementById("token-pill").onclick = () => setActiveTab("tokens");
document.getElementById("sandbox-pill").onclick = () => setActiveTab("sandbox");
document.getElementById("btn-theme").onclick = toggleTheme;
document.getElementById("btn-shortcuts").onclick = toggleShortcutsModal;
document.getElementById("hud-shortcuts-btn").onclick = toggleShortcutsModal;
document.getElementById("btn-palette").onclick = openPalette;
document.getElementById("palette-input").oninput = (e) => renderPaletteResults(e.target.value);

document.getElementById("btn-open-cp").onclick = () => {
  if (state.board?.last_agent_name && !document.getElementById("cp-agent").value) {
    document.getElementById("cp-agent").value = state.board.last_agent_name;
  }
  if (state.board?.last_model && !document.getElementById("cp-model").value) {
    document.getElementById("cp-model").value = state.board.last_model;
  }
  document.getElementById("modal-cp").style.display = "flex";
  document.getElementById("cp-summary").focus();
};
document.getElementById("btn-open-tool").onclick = () => {
  document.getElementById("modal-tool").style.display = "flex";
  document.getElementById("tool-name").focus();
};
document.getElementById("btn-open-step").onclick = () => {
  document.getElementById("modal-step").style.display = "flex";
  document.getElementById("step-detail").focus();
};

document.querySelectorAll("[data-close]").forEach(btn => {
  btn.onclick = () => { document.getElementById(btn.dataset.close).style.display = "none"; };
});

document.querySelectorAll(".modal-backdrop").forEach(backdrop => {
  backdrop.addEventListener("mousedown", (e) => {
    if (e.target === backdrop) backdrop.style.display = "none";
  });
});

document.querySelectorAll(".tab").forEach(btn => {
  btn.onclick = () => setActiveTab(btn.dataset.tab);
});

document.getElementById("cp-submit").onclick = async () => {
  const summary = document.getElementById("cp-summary").value.trim();
  if (!summary) return showToast("Enter a commit summary");
  const agent_name = document.getElementById("cp-agent").value.trim() || null;
  const model = document.getElementById("cp-model").value.trim() || null;
  const prompt = document.getElementById("cp-prompt").value.trim() || null;
  const steps = document.getElementById("cp-steps").value.split("\n").map(s => s.trim()).filter(Boolean);
  const lesson = document.getElementById("cp-rule").value.trim() || null;

  const res = await fetch("api/commit", {
    method: "POST",
    body: JSON.stringify({ summary, agent_name, model, prompt, steps, lesson })
  });
  const out = await res.json();
  document.getElementById("cp-summary").value = "";
  document.getElementById("cp-prompt").value = "";
  document.getElementById("cp-steps").value = "";
  document.getElementById("cp-rule").value = "";
  document.getElementById("modal-cp").style.display = "none";
  state.selectedId = out.commit_id;
  showToast(`Saved commit #${out.commit_id}`);
  pollBoard(true);
};

document.getElementById("tool-submit").onclick = async () => {
  const tool_name = document.getElementById("tool-name").value.trim();
  if (!tool_name) return showToast("Enter a tool name");
  const status = document.getElementById("tool-status").value;
  const durRaw = document.getElementById("tool-duration").value.trim();
  const duration_ms = durRaw ? parseInt(durRaw, 10) : null;
  const args = document.getElementById("tool-args").value.trim() || null;
  const output = document.getElementById("tool-output").value.trim() || null;

  const res = await fetch("api/tool-call", {
    method: "POST",
    body: JSON.stringify({ tool_name, status, duration_ms, args, output })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  document.getElementById("tool-name").value = "";
  document.getElementById("tool-duration").value = "";
  document.getElementById("tool-args").value = "";
  document.getElementById("tool-output").value = "";
  document.getElementById("modal-tool").style.display = "none";
  showToast(`Logged tool call #${out.tool_call_id}`);
  pollBoard(true);
};

document.getElementById("step-submit").onclick = async () => {
  const action_type = document.getElementById("step-action").value;
  const detail = document.getElementById("step-detail").value.trim();
  if (!detail) return showToast("Enter what happened");
  await fetch("api/step", { method: "POST", body: JSON.stringify({ action_type, detail }) });
  document.getElementById("step-detail").value = "";
  document.getElementById("modal-step").style.display = "none";
  showToast("Step noted");
  pollBoard(true);
};

window.addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    openPalette();
    return;
  }

  if (e.key === "Escape") {
    const openModals = Array.from(document.querySelectorAll(".modal-backdrop"))
      .filter(m => m.style.display === "flex");
    if (openModals.length > 0) {
      openModals.forEach(m => { m.style.display = "none"; });
    } else if (state.compareId) {
      clearCompare();
    }
    return;
  }

  if (["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName)) return;
  if (e.metaKey || e.ctrlKey || e.altKey) return;

  if (e.key === "?") {
    e.preventDefault();
    toggleShortcutsModal();
    return;
  }

  if (e.key === "ArrowLeft") {
    e.preventDefault();
    traverseCommit("prev");
    return;
  }
  if (e.key === "ArrowRight") {
    e.preventDefault();
    traverseCommit("next");
    return;
  }
  if (e.key === "+" || e.key === "=") {
    e.preventDefault();
    state.scale = Math.min(1.8, state.scale + 0.15);
    applyTransform();
    return;
  }
  if (e.key === "-" || e.key === "_") {
    e.preventDefault();
    state.scale = Math.max(0.45, state.scale - 0.15);
    applyTransform();
    return;
  }

  const key = e.key.toLowerCase();
  if (key === "1") setActiveTab("timeline");
  else if (key === "2") setActiveTab("diff");
  else if (key === "3" || key === "s") setActiveTab("sandbox");
  else if (key === "4") setActiveTab("tokens");
  else if (key === "t") toggleTheme();
  else if (key === "n") { e.preventDefault(); document.getElementById("btn-open-cp").click(); }
  else if (key === "l") { e.preventDefault(); document.getElementById("btn-open-tool").click(); }
  else if (key === "e") { e.preventDefault(); document.getElementById("btn-open-step").click(); }
  else if (key === "d" && state.selectedId) { e.preventDefault(); openVsCodeCompare(state.selectedId); }
  else if (key === "m" && state.selectedId) { e.preventDefault(); setActiveTab("timeline"); toggleExclusiveDrawer("keep-drawer"); }
  else if (key === "f" && state.selectedId) { e.preventDefault(); setActiveTab("timeline"); toggleExclusiveDrawer("try-drawer"); }
  else if (key === "r" && state.selectedId) { e.preventDefault(); undoCommit(state.selectedId); }
  else if (key === "0") { e.preventDefault(); fitBoard(); }
});

syncThemeButton();
setupPanZoom();
pollBoard(true);
setInterval(() => pollBoard(false), 1500);