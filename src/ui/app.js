const LANE_PALETTES = {
  dark: ["#38bdf8", "#34d399", "#f59e0b", "#a78bfa", "#fb7185", "#2dd4bf"],
  light: ["#0369a1", "#047857", "#b45309", "#6d28d9", "#be123c", "#0f766e"]
};
const CARD_W = 300, CARD_H = 140, GAP_X = 370, GAP_Y = 190;

let state = {
  board: null,
  viewedBranch: null,
  selectedId: null,
  compareId: null,
  activeTab: "diff",
  changesCache: null,
  tryPreview: null,
  keepPreview: null,
  lastTryBanner: null,
  panX: 30,
  panY: 30,
  scale: 1,
  hasFitted: false,
  openSecs: {},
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

const TOOL_NAME_RE = /^(edit|write|multiedit|notebookedit|create_file|replace_string_in_file|multi_replace_string_in_file|insert_edit_into_file|edit_file|edit_notebook_file|apply_patch)\s+(\S.*)$/i;

// Turn machine-made checkpoint names ("Write /abs/path/x.py", "auto: edited x") into readable ones
function niceTitle(raw) {
  const s = String(raw ?? "").trim();
  if (!s) return "Checkpoint";
  const auto = /^auto:\s*edited\s+(.+)$/i.exec(s);
  if (auto) return `Updated ${auto[1]}`;
  const tool = TOOL_NAME_RE.exec(s);
  if (tool) {
    const verb = /^(write|create_file)$/i.test(tool[1]) ? "Wrote" : "Edited";
    return `${verb} ${tool[2].split(/[\\/]/).filter(Boolean).pop()}`;
  }
  return s;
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
  state.scale = Math.min(1, Math.max(0.85, Math.min(scaleX, scaleY)));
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
    data.commits.map(c => [c.id, c.cleared, c.lesson, c.kept_version, c.lesson_notes.length, c.held_count, c.tool_calls.length, c.outcome]),
    data.queued_steps.length,
    data.queued_tool_calls.length,
    data.held_actions.map(e => [e.id, e.status]),
    data.mock_rules.length,
    data.goal,
    data.sessions.map(s => [s.id, s.tool_calls, s.checkpoints]),
    data.approvals.map(a => [a.id, a.status]),
    data.budget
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
    repoEl.textContent = folderName;
    repoEl.title = data.repo_root;
  }

  const sel = document.getElementById("branch-select");
  sel.innerHTML = data.branches.map(b => {
    const marker = b === data.active_branch ? "● " : "  ";
    const selected = b === data.viewed_branch ? "selected" : "";
    return `<option value="${esc(b)}" ${selected}>${esc(marker + b)}</option>`;
  }).join("");

  document.getElementById("attempt-badge").textContent = data.current_attempt;
  document.getElementById("commit-badge").textContent = data.current_commit || "start";

  const hCount = data.ready_actions_count;
  const sPill = document.getElementById("sandbox-pill");
  document.getElementById("sandbox-text").textContent = `${hCount} held`;
  sPill.classList.toggle("active-fx", hCount > 0);
  document.getElementById("tab-sandbox-btn").innerHTML =
    hCount > 0 ? `Held &amp; budget <span class="tab-count">${hCount}</span>` : "Held &amp; budget";

  const cb = data.context_budget;
  const pill = document.getElementById("token-pill");
  document.getElementById("token-text").textContent = `~${cb.total_tokens_est} tok (${cb.active_tips_count}/${cb.max_tips} notes)`;
  pill.classList.toggle("warn", cb.total_tokens_est > 290);

  const b = data.budget;
  const bPill = document.getElementById("budget-pill");
  bPill.style.display = b.enabled ? "inline-flex" : "none";
  if (b.enabled) {
    const parts = [];
    if (b.max_tools != null) parts.push(`${b.used_tools}/${b.max_tools} tools`);
    if (b.max_checkpoints != null) parts.push(`${b.used_checkpoints}/${b.max_checkpoints} cp`);
    if (b.max_minutes != null) parts.push(`${b.used_minutes}/${b.max_minutes} min`);
    document.getElementById("budget-text").textContent = b.exceeded ? "Budget reached" : parts.join(" · ");
    bPill.classList.toggle("warn", b.exceeded);
  }
}

function riskChip(risk) {
  if (!risk) return "";
  const tips = {
    "read-only": "Only reads. Low risk.",
    "writes-files": "Changes files on disk.",
    "network": "Sends data to another service.",
    "destructive": "Deletes or overwrites things. Check carefully."
  };
  return `<span class="risk risk-${esc(risk)}" data-tip="${esc(tips[risk] || risk)}">${esc(risk)}</span>`;
}

function outcomeFlag(outcome, long = false) {
  if (outcome === "pass") return `<span class="outcome outcome-pass" data-tip="Check passed">✓${long ? " pass" : ""}</span>`;
  if (outcome === "fail") return `<span class="outcome outcome-fail" data-tip="Check failed">✗${long ? " fail" : ""}</span>`;
  return "";
}

function approvalKindLabel(kind) {
  return { keep: "Accept run", action: "Run held action", budget: "More budget" }[kind] || kind;
}

async function decideApproval(id, approve) {
  const res = await fetch("api/approval", { method: "POST", body: JSON.stringify({ id, approve }) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(`${approve ? "Approved" : "Rejected"} request #${id}${out.result ? ": " + out.result : ""}`);
  pollBoard(true);
}

function updateBanners(data) {
  const ab = document.getElementById("approval-banner");
  const pendingApprovals = data.approvals.filter(a => a.status === "pending");
  if (pendingApprovals.length > 0) {
    ab.style.display = "flex";
    ab.innerHTML = `
      <strong class="nowrap">The agent is waiting for you</strong>
      <div class="approval-list">
        ${pendingApprovals.map(a => `
          <div class="approval-row">
            <span class="truncate" data-tip="${esc(a.note || a.label)}">
              <span class="approval-kind">${esc(approvalKindLabel(a.kind))}</span>
              ${riskChip(a.risk)}
              ${esc(a.label)}${a.note ? ` — <em>${esc(a.note)}</em>` : ""}
            </span>
            <span class="row-actions">
              <button class="btn btn-sm btn-primary" onclick="decideApproval(${a.id}, true)">Approve</button>
              <button class="btn btn-sm" onclick="decideApproval(${a.id}, false)">Reject</button>
            </span>
          </div>`).join("")}
      </div>`;
  } else {
    ab.style.display = "none";
  }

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
        Start a <strong>new agent chat</strong> so old messages don't get in the way.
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
    pb.innerHTML = `<strong>Since last checkpoint (${data.queued_steps.length} step, ${data.queued_tool_calls.length} tool):</strong> ${toolChips} ${stepChips}`;
  } else {
    pb.style.display = "none";
  }

  const cb = document.getElementById("compare-banner");
  if (state.compareId && state.selectedId) {
    cb.style.display = "flex";
    cb.innerHTML = `<span>Comparing checkpoint <strong>#${esc(state.compareId)}</strong> → <strong>#${esc(state.selectedId)}</strong></span>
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
        <div class="sec-label">Waiting for the first checkpoint</div>
        <div style="font-size:17px;font-weight:600;margin-bottom:8px;">
          No checkpoints on branch <code>${esc(data.viewed_branch)}</code> yet
        </div>
        <div style="font-size:16px;color:var(--text-2);line-height:1.5;margin-bottom:14px;">
          Start your agent. With hooks from <code>frog start</code>, every edit is checkpointed automatically.
          You can also wrap commands with <code>frog run -- &lt;cmd&gt;</code> or press <kbd>N</kbd>.
        </div>
        <div style="display:grid;grid-template-columns:1fr 1fr;gap:8px;font-size:15px;color:var(--muted);">
          <div><kbd>N</kbd> Save a checkpoint</div>
          <div><kbd>L</kbd> Log a tool call</div>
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
        openSettings("diff");
      } else {
        state.selectedId = c.id;
      }
      updateBanners(state.board);
      renderBoard(state.board);
      await refreshCommitContextAndInspector();
    };

    const keptBadge = c.kept_version
      ? `<span class="merge-flag" data-tip="Accepted into your repo">✓ ${c.kept_version === "ready" ? "kept" : esc(c.kept_version)}</span> `
      : "";
    const clearedBadge = c.cleared ? `<span class="pruned-flag" data-tip="Cleared when trying another way">cleared</span> ` : "";
    const failedTools = c.tool_calls.filter(t => t.status !== "ok").length;
    const toolBadge = c.tool_calls.length > 0
      ? `<span class="tool-flag${failedTools ? " has-fail" : ""}" data-tip="${c.tool_calls.length} tool call(s)${failedTools ? `, ${failedTools} failed` : ""}">⚙${c.tool_calls.length}</span> `
      : "";
    const heldBadge = c.held_count > 0 ? `<span class="fx-flag" data-tip="Held outside actions">⛨${c.held_count}</span> ` : "";
    const totalNotes = (c.lesson ? 1 : 0) + c.lesson_notes.length;
    const noteBadge = totalNotes > 0 ? `<span class="rule-flag" data-tip="Avoid notes">⚡${totalNotes}</span> ` : "";

    card.innerHTML = `
      <div class="node-header">
        <span class="node-fork" style="color:${color}">
          <span class="fork-dot" style="background:${color}"></span>${esc(c.attempt)}
        </span>
        <span class="node-sha">${outcomeFlag(c.outcome)} #${esc(c.id)}</span>
      </div>
      <div class="node-title" data-tip="${esc(c.summary)}">${esc(niceTitle(c.summary))}</div>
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
  showToast(singleFile ? `Opening ${singleFile} in VS Code...` : `Opening checkpoint #${commitId} in VS Code...`);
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

const TAB_HINTS = {
  timeline: "The run at this checkpoint: goal, what the agent did, and Accept / Reject.",
  diff: "Files this checkpoint changed. Click a file to open it in VS Code.",
  tries: "Each try side by side: checkpoints, tool failures, test outcome.",
  sandbox: "Risky outside actions wait here. Approve requests and set the agent budget.",
  tokens: "What the agent reads from Frog, and notes that stop it repeating mistakes."
};

function sw(id, label, tip, checked, extra = "") {
  return `
    <label class="switch-row" data-tip="${esc(tip)}">
      <span>${label}</span>
      <span class="switch"><input type="checkbox" id="${id}" ${checked ? "checked" : ""} ${extra} /><span class="track"></span></span>
    </label>`;
}

function section(key, title, count, tip, content, opts = {}) {
  const open = state.openSecs[key] ?? (opts.defaultOpen ?? true);
  return `
    <details class="sec" data-sec="${key}" ${open ? "open" : ""}>
      <summary>
        <span class="sec-title">${title}${count != null ? ` <span class="sec-count">${count}</span>` : ""}</span>
        <span class="sec-right">
          ${opts.action || ""}
          <span class="info" data-tip="${esc(tip)}" onclick="event.preventDefault();event.stopPropagation();">i</span>
          <span class="chev">›</span>
        </span>
      </summary>
      <div class="sec-body">${content}</div>
    </details>`;
}

function emptyLine(text) {
  return `<div class="empty-line">${text}</div>`;
}

function renderToolCallCard(tc) {
  const isOk = tc.status === "ok";
  const meta = [tc.duration_ms != null ? `${tc.duration_ms}ms` : "", [tc.agent_name, tc.model].filter(Boolean).join(" / ")]
    .filter(Boolean).join(" · ");
  return `
    <details class="row-card">
      <summary>
        <span class="row-main">
          <span class="dot ${isOk ? "dot-ok" : "dot-err"}" data-tip="${isOk ? "Succeeded" : "Failed"}"></span>
          <code>${esc(tc.tool_name)}</code>
        </span>
        <span class="row-meta">${esc(meta)}</span>
      </summary>
      <div class="row-body">
        <div class="mini-label">Input</div>
        <pre class="diff-pre" style="max-height:180px;">${esc(tc.args_json || "(none)")}</pre>
        <div class="mini-label">Output</div>
        <pre class="diff-pre" style="max-height:200px;">${esc(tc.output_text || "(none)")}</pre>
      </div>
    </details>`;
}

function renderActionCard(e) {
  const outcome = e.result_note
    ? esc(e.result_note)
    : `Replies ${e.mock_status} while held`;
  return `
    <div class="row-card plain ${e.status === "dropped" ? "discarded" : ""}">
      <div class="row-head">
        <span class="row-main">
          <span class="fx-status fx-${esc(e.status)}">${esc(e.status)}</span>
          ${riskChip(e.risk)}
          <code class="truncate" data-tip="${esc(e.target)}">${e.kind === "cmd" ? "" : esc(e.method) + " "}${esc(e.target)}</code>
        </span>
        ${e.status === "held" ? `
          <span class="row-actions">
            <button class="btn btn-sm" data-tip="Run it now, without accepting the run" onclick="heldActionCmd(${e.id}, 'run')">Run</button>
            <button class="btn btn-sm btn-ghost" data-tip="Never run this action" onclick="heldActionCmd(${e.id}, 'drop')">Drop</button>
          </span>` : ""}
      </div>
      <div class="row-meta" style="margin-top:6px;">${outcome}${e.payload ? ` · <span data-tip="${esc(e.payload)}">body</span>` : ""}</div>
    </div>`;
}

function renderInspector() {
  const data = state.board;
  if (!data) return;
  renderRun(document.getElementById("inspector-body"), data);
  if (isSettingsOpen()) renderSettings(data);
}

const SETTINGS_TITLES = { diff: "Files", tries: "Tries", sandbox: "Held actions & budget", tokens: "Context" };

function isSettingsOpen() {
  return document.getElementById("modal-settings").style.display === "flex";
}

function openSettings(tab) {
  if (tab && tab !== "timeline") state.activeTab = tab;
  document.getElementById("modal-settings").style.display = "flex";
  syncTabButtons();
  if (state.board) renderSettings(state.board);
}

function closeSettings() {
  document.getElementById("modal-settings").style.display = "none";
}

function renderSettings(data) {
  const body = document.getElementById("settings-body");
  document.getElementById("settings-title").textContent = SETTINGS_TITLES[state.activeTab] || "";
  document.getElementById("tab-hint").textContent = TAB_HINTS[state.activeTab] || "";
  if (state.activeTab === "sandbox") return renderSafeHoldTab(body, data);
  if (state.activeTab === "tokens") return renderCopilotTab(body, data);
  if (state.activeTab === "tries") return renderTriesTab(body, data);
  renderFilesTab(body, data);
}

function renderFilesTab(body, data) {
  const commit = data.commits.find(c => c.id === state.selectedId);
  if (!commit) {
    body.innerHTML = `<div class="empty-state">No checkpoint selected yet.</div>`;
    return;
  }
  const ch = state.changesCache || { files: [], patch: "", total_additions: 0, total_deletions: 0 };
  const hasChanges = ch.files.length > 0;
  {
    const colored = (ch.patch || "No changes.")
      .split("\n")
      .map(line => {
        const e = esc(line);
        if (line.startsWith("+") && !line.startsWith("+++")) return `<span class="d-add">${e}</span>`;
        if (line.startsWith("-") && !line.startsWith("---")) return `<span class="d-del">${e}</span>`;
        if (line.startsWith("@@")) return `<span class="d-hunk">${e}</span>`;
        return e;
      }).join("\n");
    const base = state.compareId || commit.parent_id || "start";

    body.innerHTML = `
      <div class="head-row">
        <div>
          <div class="big-stat">
            ${ch.files.length} file${ch.files.length === 1 ? "" : "s"}
            <span class="stat-add">+${ch.total_additions}</span>
            <span class="stat-del">−${ch.total_deletions}</span>
          </div>
          <div class="row-meta" data-tip="Shift+click another checkpoint on the board to compare against it">
            #${esc(base)} → #${esc(commit.id)}${state.compareId ? " (comparing)" : ""}
          </div>
        </div>
        <button class="btn btn-primary" ${hasChanges ? "" : "disabled"} data-tip="Open these changes side by side in VS Code (D)" onclick="openVsCodeCompare('${commit.id}')">Open in VS Code</button>
      </div>

      <div class="list">
        ${!hasChanges
          ? emptyLine("No tracked files changed.")
          : ch.files.map((f, idx) => `
            <div class="file-pill clickable" data-tip="Open ${esc(f.path)} in VS Code" onclick="openVsCodeFileByIndex(${idx})">
              <span class="truncate"><span class="file-status">${esc(f.status)}</span>${esc(f.path)}</span>
              <span class="nowrap"><span class="stat-add">+${f.additions}</span> <span class="stat-del">−${f.deletions}</span> <span class="open-tag">↗</span></span>
            </div>`).join("")}
      </div>

      ${section("rawdiff", "Raw diff", null, "Plain line-by-line changes, for a quick read without VS Code.", `<pre class="diff-pre">${colored}</pre>`, { defaultOpen: false })}
    `;
    return;
  }
}

function renderRun(body, data) {
  const commit = data.commits.find(c => c.id === state.selectedId);
  if (!commit) {
    body.innerHTML = `${goalBlock(data)}<div class="empty-state">No checkpoint selected yet.</div>`;
    return;
  }
  const canChange = data.viewed_branch === data.active_branch;
  const roTip = "View-only: switch to this branch to use this";
  const fileCount = state.changesCache?.files?.length ?? 0;

  const tp = state.tryPreview || { cleared_commit_ids: [], cleared_steps_count: 0, cleared_tools_count: 0, dropped_actions_count: 0, suggested_lesson: "" };
  const kp = state.keepPreview || { ready_actions: [], skipped_other_actions_count: 0 };
  const commitActions = data.held_actions.filter(e => e.commit_id === commit.id);
  const notes = [
    ...commit.lesson_notes.map(ln => ({ text: ln.note, del: `deleteLessonNote(${ln.id})` })),
    ...(commit.lesson ? [{ text: commit.lesson, del: `saveLesson('${commit.id}', '')` }] : [])
  ];

  const statusTag = commit.kept_version
    ? `<span class="tag tag-green" data-tip="Accepted into your git branch${commit.kept_version === "ready" ? "" : " as " + esc(commit.kept_version)}">Accepted</span>`
    : commit.cleared
      ? `<span class="tag tag-muted" data-tip="Cleared when you retried from an earlier checkpoint">Cleared</span>`
      : commit.id === data.current_commit
        ? `<span class="tag tag-blue" data-tip="Your files currently match this checkpoint">Current</span>`
        : "";

  const session = commit.session_id ? data.sessions.find(s => s.id === commit.session_id) : null;
  const metaChips = [commit.agent_name, commit.model].filter(Boolean)
    .map(x => `<span class="chip-soft">${esc(x)}</span>`).join("") +
    (commit.session_id ? `<span class="chip-soft" data-tip="Agent session ${esc(commit.session_id)}">session ${esc(session?.short_id || commit.session_id.slice(0, 8))}</span>` : "");

  const tryClears = tp.cleared_commit_ids.length + tp.cleared_steps_count + tp.cleared_tools_count > 0
    ? `Clears ${tp.cleared_commit_ids.length} later checkpoint(s), ${tp.cleared_steps_count} step(s), ${tp.cleared_tools_count} tool call(s)${tp.dropped_actions_count ? `, ${tp.dropped_actions_count} held action(s)` : ""}.`
    : "Nothing after this checkpoint to clear.";

  const actBtn = (cls, label, tip, onclick, enabled = true, disabledTip = roTip) =>
    `<button class="btn ${cls}" ${enabled ? "" : "disabled"} data-tip="${esc(enabled ? tip : disabledTip)}" onclick="${onclick}">${label}</button>`;

  const checkBlock = commit.check_cmd || commit.check_output
    ? section("check", `Check ${outcomeFlag(commit.outcome, true)}`, null, "The command Frog ran to decide pass / fail, and the end of its output.",
      `${commit.check_cmd ? `<code class="truncate">$ ${esc(commit.check_cmd)}</code>` : ""}
       <pre class="diff-pre" style="max-height:220px;">${esc(commit.check_output || "(no output)")}</pre>`,
      { defaultOpen: commit.outcome === "fail" })
    : "";

  body.innerHTML = `
    ${goalBlock(data)}
    <div>
      <div class="title-row">
        <h2 class="commit-title" data-tip="${esc(commit.summary)}">${esc(niceTitle(commit.summary))}</h2>
        <span class="nowrap">${outcomeFlag(commit.outcome, true)} ${statusTag}</span>
      </div>
      <div class="row-meta">
        <span data-tip="Checkpoint ID">#${esc(commit.id)}</span> ·
        <span data-tip="Which try this checkpoint belongs to">${esc(commit.attempt)}</span> ·
        <span class="stat-add">+${commit.additions}</span> <span class="stat-del">−${commit.deletions}</span> ·
        <span>${esc(commit.created_at)}</span>
      </div>
      ${metaChips ? `<div class="chip-row">${metaChips}</div>` : ""}
      <button class="link-btn" style="margin-top:6px;" data-tip="See every file this checkpoint changed (2)" onclick="openSettings('diff')">${fileCount} file${fileCount === 1 ? "" : "s"} changed →</button>
      ${commit.prompt && commit.prompt !== data.goal ? `<div class="prompt-line" data-tip="${esc(commit.prompt)}">“${esc(commit.prompt)}”</div>` : ""}
    </div>

    <div class="action-grid">
      ${actBtn("btn-primary", "Accept run", "Keep these files in your git branch and run any held actions (M)", "toggleExclusiveDrawer('keep-drawer')", canChange)}
      ${actBtn("btn-danger", "Reject run", `Put your files back to the checkpoint before this one (#${commit.parent_id || ""}) (X)`, `rejectRun('${commit.id}')`, canChange && !!commit.parent_id, canChange ? "Nothing before this checkpoint to go back to" : roTip)}
      ${actBtn("", "Retry from here", "Go back to this checkpoint and try a different approach. Later checkpoints get cleared (F)", "toggleExclusiveDrawer('try-drawer')", canChange)}
      ${actBtn("", "Restore files", "Put your files back exactly as they were at this checkpoint (R)", `undoCommit('${commit.id}')`, canChange)}
    </div>

    <div id="keep-drawer" class="drawer-form">
      <div class="drawer-title">Accept this run</div>
      <input id="keep-note" value="${esc(niceTitle(commit.summary))}" placeholder="Commit message" data-tip="Git commit message" />
      ${sw("keep-version-chk", "Create a git commit", "Off: only copy the files into your folder, no git commit", true, `onchange="updateKeepBtnLabel()"`)}
      ${kp.ready_actions.length > 0
        ? sw("keep-run-chk", `Run ${kp.ready_actions.length} held action(s)`, kp.ready_actions.map(e => `${e.method} ${e.target}`).join("\n"), true)
        : ""}
      ${sw("keep-fresh-chk", "Start a fresh board", "Clear the board after accepting, so the next task starts clean", false)}
      <button class="btn btn-primary" id="keep-submit-btn" onclick="submitKeep('${commit.id}')">Accept &amp; commit to repo</button>
    </div>

    <div id="try-drawer" class="drawer-form">
      <div class="drawer-title">Retry from #${esc(commit.id)}</div>
      <div class="row-meta">${tryClears}</div>
      <input id="try-name" placeholder="Name this try, e.g. Simpler approach" />
      ${sw("try-inject-chk", "Tell Copilot what to avoid", "Adds a short note so Copilot doesn't repeat the cleared approach", !!tp.suggested_lesson,
        `onchange="document.getElementById('try-rule-wrap').style.display = this.checked ? 'flex' : 'none'"`)}
      <div id="try-rule-wrap" style="display:${tp.suggested_lesson ? "flex" : "none"};gap:8px;">
        <input id="try-rule" value="${esc(tp.suggested_lesson || "")}" placeholder="What didn't work?" />
        ${tp.suggested_lesson ? `<button class="btn" type="button" data-tip="Fill in a summary of the cleared checkpoints" onclick="fillSuggestedNote()">Auto</button>` : ""}
      </div>
      <button class="btn btn-primary" onclick="submitTryAnother('${commit.id}')">Start new try</button>
    </div>

    <div id="rule-drawer" class="drawer-form">
      <div class="drawer-title">Add an avoid note</div>
      <input id="rule-input" value="${esc(commit.lesson || "")}" maxlength="120" placeholder="e.g. Don't reload the whole page on errors" />
      <button class="btn btn-primary" onclick="saveLesson('${commit.id}', document.getElementById('rule-input').value)">Save note</button>
    </div>

    ${checkBlock}

    ${section("tools", "Tool calls", commit.tool_calls.length, "Each tool the agent ran, with its input and output. Click one to expand.",
      commit.tool_calls.length === 0 ? emptyLine("No tool calls recorded.") : commit.tool_calls.map(renderToolCallCard).join(""))}

    ${section("steps", "Steps", commit.steps.length, "Short notes of what the agent did, in order.",
      commit.steps.length === 0 ? emptyLine("No steps recorded.") : commit.steps.map(s => `
        <div class="step-row">
          <span class="step-kind kind-${esc(s.action_type)}">${esc(s.action_type)}</span>
          <span>${esc(s.detail)}</span>
        </div>`).join(""), { defaultOpen: commit.steps.length > 0 })}

    ${section("notes", "Avoid notes", notes.length, "Tips the agent reads so it doesn't repeat a mistake.",
      notes.length === 0 ? emptyLine("No notes.") : notes.map(n => `
        <div class="note-row">
          <span>${esc(n.text)}</span>
          <button class="btn btn-sm btn-ghost" data-tip="Remove note" onclick="${n.del}">✕</button>
        </div>`).join(""),
      { action: `<button class="link-btn" data-tip="Add an avoid note" onclick="event.preventDefault();event.stopPropagation();toggleExclusiveDrawer('rule-drawer')">+ Add</button>` })}

    ${commitActions.length > 0
      ? section("commit-held", "Held actions", commitActions.length, "Outside calls made at this checkpoint. They run when you accept the run.", commitActions.map(renderActionCard).join(""))
      : ""}
  `;
}

function goalBlock(data) {
  const canEdit = data.viewed_branch === data.active_branch;
  return `
    <div class="goal-block">
      <span class="mini-label">Goal</span>
      <span class="goal-text ${data.goal ? "" : "muted"}" data-tip="${esc(data.goal || "Set from the first prompt of an agent session, or by you")}">${esc(data.goal || "No goal yet")}</span>
      ${canEdit ? `<button class="link-btn" data-tip="Change the goal the agent sees" onclick="editGoal()">Edit</button>` : ""}
    </div>`;
}

async function editGoal() {
  const next = window.prompt("Goal for this branch (the agent sees it at session start):", state.board?.goal || "");
  if (next === null) return;
  const res = await fetch("api/goal", { method: "POST", body: JSON.stringify({ goal: next.trim() }) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(next.trim() ? "Goal updated" : "Goal cleared");
  pollBoard(true);
}

async function rejectRun(commit_id) {
  const commit = state.board?.commits.find(c => c.id === commit_id);
  if (!commit?.parent_id) return showToast("Nothing before this checkpoint to go back to");
  const res = await fetch("api/undo", { method: "POST", body: JSON.stringify({ commit_id: commit.parent_id, force: false }) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  state.selectedId = commit.parent_id;
  showToast(`Rejected #${commit_id}: files are back at #${commit.parent_id}`);
  pollBoard(true);
}

function selectTry(commitId) {
  if (!commitId) return;
  state.selectedId = commitId;
  setActiveTab("timeline");
  renderBoard(state.board);
  refreshCommitContextAndInspector();
}

function renderTriesTab(body, data) {
  const tries = data.tries;
  const best = tries.filter(t => t.passes > 0).sort((a, b) => a.failed_tools - b.failed_tools)[0];
  const cards = tries.map(t => `
    <div class="try-card ${t.is_current ? "is-current" : ""}">
      <div class="try-head">
        <span class="try-name truncate" data-tip="${esc(t.name)}">${esc(t.name)}</span>
        <span class="nowrap">${outcomeFlag(t.outcome, true)}${t.kept ? ' <span class="tag tag-green">Accepted</span>' : ""}${t.is_current ? ' <span class="tag tag-blue">Now</span>' : ""}</span>
      </div>
      <div class="try-stats">
        <div><strong>${t.checkpoints}</strong><span>checkpoints</span></div>
        <div><strong>${t.tool_calls}</strong><span>tools</span></div>
        <div class="${t.failed_tools ? "stat-del" : ""}"><strong>${t.failed_tools}</strong><span>failed</span></div>
        <div><strong><span class="stat-add">+${t.additions}</span> <span class="stat-del">−${t.deletions}</span></strong><span>lines</span></div>
      </div>
      <div class="row-meta">
        ${t.passes || t.fails ? `${t.passes} pass · ${t.fails} fail · ` : ""}${t.cleared ? `${t.cleared} cleared · ` : ""}${esc(t.last_at || "")}
      </div>
      ${t.lessons.length ? `<div class="try-lessons">${t.lessons.map(l => `<div class="truncate" data-tip="${esc(l)}">⚡ ${esc(l)}</div>`).join("")}</div>` : ""}
      ${t.last_commit ? `<button class="btn btn-sm" onclick="selectTry('${esc(t.last_commit)}')">Open last checkpoint</button>` : ""}
    </div>`).join("");

  const sessions = data.sessions.map(s => `
    <div class="row-card plain">
      <div class="row-head">
        <span class="row-main">
          <code data-tip="${esc(s.id)}">${esc(s.short_id)}</code>
          <span class="chip-soft">${esc(s.agent_name || "agent")}</span>
        </span>
        <span class="row-meta nowrap">${s.checkpoints} cp · ${s.tool_calls} tools${s.failed_tools ? ` · <span class="stat-del">${s.failed_tools} failed</span>` : ""}</span>
      </div>
      ${s.goal ? `<div class="prompt-line" data-tip="${esc(s.goal)}">“${esc(s.goal)}”</div>` : ""}
      <div class="row-meta" style="margin-top:4px;">${esc(s.started_at)} → ${esc(s.last_seen)}</div>
    </div>`).join("");

  body.innerHTML = `
    ${goalBlock(data)}
    ${tries.length === 0 ? `<div class="empty-state">No tries yet.</div>` : `
      ${best && tries.length > 1 ? `<div class="row-meta">Best so far: <strong>${esc(best.name)}</strong> (tests pass, fewest failed tools).</div>` : ""}
      <div class="tries-grid">${cards}</div>`}
    ${section("sessions", "Agent sessions", data.sessions.length, "Each agent chat gets a session id. Checkpoints and tool calls are tagged with it.",
      data.sessions.length === 0 ? emptyLine("No sessions yet. Hooks from frog start or the MCP server create them.") : sessions)}
  `;
}

function renderGuardrails(data) {
  const b = data.budget;
  const decided = data.approvals.filter(a => a.status !== "pending");
  const val = v => (v == null ? "" : v);
  return `
    ${section("budget", "Budget", b.enabled ? (b.exceeded ? "reached" : "on") : "off",
      "Limits for the agent. When one is reached, tools are held and you get an approval request.",
      `<div class="budget-grid">
        <label>Tools <input id="budget-tools" type="number" min="1" value="${val(b.max_tools)}" placeholder="—" /></label>
        <label>Checkpoints <input id="budget-cps" type="number" min="1" value="${val(b.max_checkpoints)}" placeholder="—" /></label>
        <label>Minutes <input id="budget-min" type="number" min="1" value="${val(b.max_minutes)}" placeholder="—" /></label>
      </div>
      ${b.enabled ? `<div class="row-meta">Used: ${b.used_tools} tools · ${b.used_checkpoints} checkpoints · ${b.used_minutes} min${b.exceeded ? ` — <span class="stat-del">${esc(b.reason || "reached")}</span>` : ""}</div>` : ""}
      <div class="row-actions">
        <button class="btn btn-sm btn-primary" onclick="setBudget()">Set</button>
        ${b.enabled ? `<button class="btn btn-sm" data-tip="Start counting from zero again" onclick="budgetCmd('reset')">Reset count</button>
        <button class="btn btn-sm btn-ghost" onclick="budgetCmd('off')">Turn off</button>` : ""}
      </div>`,
      { defaultOpen: b.enabled })}

    ${section("approvals", "Past requests", decided.length, "Requests the agent made and what you decided.",
      decided.length === 0 ? emptyLine("None yet.") : decided.map(a => `
        <div class="row-card plain">
          <div class="row-head">
            <span class="row-main truncate"><span class="fx-status ${a.status === "approved" ? "fx-completed" : "fx-dropped"}">${esc(a.status)}</span> ${esc(approvalKindLabel(a.kind))}: ${esc(a.label)}</span>
          </div>
          ${a.result ? `<div class="row-meta" style="margin-top:4px;">${esc(a.result)}</div>` : ""}
        </div>`).join(""), { defaultOpen: false })}`;
}

async function setBudget() {
  const num = id => {
    const v = document.getElementById(id)?.value.trim();
    return v ? parseInt(v, 10) : null;
  };
  const body = { max_tools: num("budget-tools"), max_checkpoints: num("budget-cps"), max_minutes: num("budget-min") };
  if (body.max_tools == null && body.max_checkpoints == null && body.max_minutes == null) {
    return budgetCmd("off");
  }
  const res = await fetch("api/budget", { method: "POST", body: JSON.stringify(body) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast("Budget set");
  pollBoard(true);
}

async function budgetCmd(cmd) {
  const res = await fetch("api/budget", { method: "POST", body: JSON.stringify({ [cmd]: true }) });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  showToast(cmd === "off" ? "Budget turned off" : "Budget count reset");
  pollBoard(true);
}

const RISK_ORDER = { destructive: 0, network: 1, "writes-files": 2, "read-only": 3 };

function renderSafeHoldTab(body, data) {
  const proxyBase = `${window.location.origin}/hold/`;
  const waiting = data.held_actions.filter(e => e.status === "held" && e.in_current_path)
    .sort((a, b) => (RISK_ORDER[a.risk] ?? 9) - (RISK_ORDER[b.risk] ?? 9));
  const past = data.held_actions.filter(e => !(e.status === "held" && e.in_current_path));

  body.innerHTML = `
    <div class="action-grid two">
      <button class="btn" data-tip="Hold a web call or command so it only runs when you accept the run" onclick="toggleExclusiveDrawer('fx-form')">+ Hold action</button>
      <button class="btn" data-tip="Choose what a held web call returns while it waits, so the agent can continue" onclick="toggleExclusiveDrawer('mock-form')">+ Fake reply</button>
    </div>
    <button class="link-btn" style="align-self:flex-start;" data-tip="Prefix any URL with this so the call is held instead of sent: ${esc(proxyBase)}https://example.com" onclick="navigator.clipboard.writeText('${esc(proxyBase)}');showToast('Copied hold URL prefix')">Copy hold URL prefix</button>

    <div id="fx-form" class="drawer-form">
      <div class="drawer-title">Hold an action</div>
      <div style="display:flex;gap:8px;">
        <select id="fx-kind" style="width:auto;" onchange="document.getElementById('fx-method').style.display = this.value==='cmd' ? 'none' : 'block'">
          <option value="http" selected>Web call</option>
          <option value="cmd">Command</option>
        </select>
        <select id="fx-method" style="width:auto;">
          <option value="POST" selected>POST</option>
          <option value="PUT">PUT</option>
          <option value="PATCH">PATCH</option>
          <option value="DELETE">DELETE</option>
        </select>
      </div>
      <input id="fx-target" placeholder="https://api.example.com/hook  or  a shell command" />
      <textarea id="fx-payload" rows="2" placeholder="Body (optional)"></textarea>
      <button class="btn btn-primary" onclick="submitHeldAction()">Hold</button>
    </div>

    <div id="mock-form" class="drawer-form">
      <div class="drawer-title">Fake reply</div>
      <div style="display:flex;gap:8px;">
        <input id="mock-pattern" placeholder="URL contains, e.g. hooks.slack.com" />
        <input id="mock-code" value="200" style="width:80px;" data-tip="HTTP status code" />
      </div>
      <input id="mock-body" value='{"ok":true}' placeholder="Reply body" />
      <button class="btn btn-primary" onclick="submitMockRule()">Save</button>
    </div>

    ${section("waiting", "Waiting", waiting.length, "These run when you accept the run. Riskiest first.",
      waiting.length === 0 ? emptyLine("Nothing waiting.") : waiting.map(renderActionCard).join(""))}

    ${data.mock_rules.length > 0 ? section("mocks", "Fake replies", data.mock_rules.length, "Replies returned to held web calls that match the URL.",
      data.mock_rules.map(m => `
        <div class="note-row">
          <code class="truncate">${esc(m.pattern)} → ${m.status_code}</code>
          <button class="btn btn-sm btn-ghost" data-tip="Remove" onclick="deleteMockRule(${m.id})">✕</button>
        </div>`).join("")) : ""}

    ${section("held-history", "History", past.length, "Actions that already ran, failed, or were dropped.",
      past.length === 0 ? emptyLine("Nothing yet.") : past.map(renderActionCard).join(""), { defaultOpen: false })}

    ${renderGuardrails(data)}
  `;
}

function renderCopilotTab(body, data) {
  const cb = data.context_budget;
  const pct = Math.min(100, Math.round((cb.total_tokens_est / 340) * 100));
  const activeNotes = data.commits.flatMap(c => c.lesson_notes).filter(r => r.in_current_path);
  const activeCommitTips = data.commits.filter(c => c.in_current_path && c.lesson);
  const total = activeNotes.length + activeCommitTips.length;

  body.innerHTML = `
    <div data-tip="Helper note ~${cb.prompt_tokens_est} tok + MCP tools ~${cb.mcp_tokens_est} tok. ${cb.cleared_commits_count} cleared checkpoint(s) left out.">
      <div class="head-row" style="margin-bottom:0;">
        <div class="big-stat">~${cb.total_tokens_est} <span class="row-meta">tokens of context</span></div>
        ${data.last_agent_name || data.last_model ? `<span class="chip-soft">${esc(data.last_agent_name || "MCP")}${data.last_model ? " · " + esc(data.last_model) : ""}</span>` : ""}
      </div>
      <div class="meter-bar"><div class="meter-fill" style="width:${pct}%"></div></div>
    </div>

    ${section("active-notes", "Avoid notes", total, "Notes the agent sees at session start so it doesn't repeat a mistake. Remove ones that no longer apply.",
      total === 0 ? emptyLine("No notes.") : [
        ...activeNotes.map(ln => `
          <div class="note-row">
            <span>${esc(ln.note)}</span>
            <button class="btn btn-sm btn-ghost" data-tip="Remove note" onclick="deleteLessonNote(${ln.id})">✕</button>
          </div>`),
        ...activeCommitTips.map(c => `
          <div class="note-row">
            <span>${esc(c.lesson)}</span>
            <button class="btn btn-sm btn-ghost" data-tip="Remove note" onclick="saveLesson('${c.id}', '')">✕</button>
          </div>`)
      ].join(""))}

    ${section("starter", "Fresh chat starter", null, "Paste this into a new agent chat after retrying, so old messages don't confuse it.",
      `<pre class="diff-pre">${esc(data.fresh_chat_starter)}</pre>`,
      { defaultOpen: false, action: `<button class="link-btn" onclick="event.preventDefault();event.stopPropagation();copyFreshStarter()">Copy</button><button class="link-btn" onclick="event.preventDefault();event.stopPropagation();openFreshChatInVsCode()">Open</button>` })}

    ${section("instr", "Copilot instructions", null, "The block Frog keeps in .github/copilot-instructions.md.",
      `<pre class="diff-pre">${esc(data.copilot_note_preview)}</pre>`,
      { defaultOpen: false, action: `<button class="link-btn" onclick="event.preventDefault();event.stopPropagation();copyCopilotNote()">Copy</button>` })}
  `;
}

function setupTooltips() {
  const tip = document.createElement("div");
  tip.className = "tip";
  document.body.appendChild(tip);
  let current = null;
  const hide = () => { current = null; tip.classList.remove("show"); };

  document.addEventListener("mouseover", (e) => {
    const el = e.target.closest?.("[data-tip]");
    if (el === current) return;
    current = el;
    if (!el || !el.dataset.tip) return hide();
    tip.textContent = el.dataset.tip;
    tip.classList.add("show");
    const r = el.getBoundingClientRect();
    const tw = tip.offsetWidth, th = tip.offsetHeight;
    let left = Math.min(Math.max(8, r.left + r.width / 2 - tw / 2), window.innerWidth - tw - 8);
    let top = r.bottom + 8;
    if (top + th > window.innerHeight - 8) top = r.top - th - 8;
    tip.style.left = `${left}px`;
    tip.style.top = `${top}px`;
  });
  document.addEventListener("mousedown", hide);
  document.addEventListener("scroll", hide, true);

  document.addEventListener("toggle", (e) => {
    const d = e.target;
    if (d.matches?.("details.sec")) state.openSecs[d.dataset.sec] = d.open;
  }, true);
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
    btn.textContent = chk.checked ? "Accept & commit to repo" : "Apply files to repo";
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
    ? `Accepted #${commit_id} on '${out.branch}' (${out.version_label})${fxNote}`
    : `Applied #${commit_id} on '${out.branch}'${fxNote}`;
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
  showToast(`Restored files to checkpoint #${commit_id}`);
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
  showToast("Copied agent helper note");
}

function setActiveTab(tabName) {
  if (tabName === "timeline") return closeSettings();
  openSettings(tabName);
}

function syncTabButtons() {
  document.querySelectorAll(".snav-item").forEach(btn => {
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
    (c.session_id || "").toLowerCase().includes(term) ||
    (c.lesson || "").toLowerCase().includes(term) ||
    c.lesson_notes.some(r => r.note.toLowerCase().includes(term)) ||
    c.tool_calls.some(t => t.tool_name.toLowerCase().includes(term) || (t.args_json || "").toLowerCase().includes(term)) ||
    c.steps.some(s => s.detail.toLowerCase().includes(term))
  );
  box.innerHTML = matches.map(c => `
    <div class="palette-item" onclick="jumpToCommit('${c.id}')">
      <div>
        <strong>#${esc(c.id)}</strong> ${outcomeFlag(c.outcome)}
        <span style="color:var(--cyan)">(${esc(c.attempt)})</span>
        ${c.tool_calls.length > 0 ? `<span class="tool-flag">⚙${c.tool_calls.length}</span>` : ""}
        ${c.cleared ? '<span class="pruned-flag">cleared</span>' : ""} — ${esc(niceTitle(c.summary))}
      </div>
      <span style="font-family:var(--font-mono);font-size:14px;color:var(--muted);">+${c.additions}/-${c.deletions}</span>
    </div>
  `).join("") || `<div style="padding:10px;color:var(--muted);font-size:15px;">No matching checkpoints.</div>`;
}

function jumpToCommit(id) {
  document.getElementById("modal-palette").style.display = "none";
  state.selectedId = id;
  renderBoard(state.board);
  refreshCommitContextAndInspector();
}

document.getElementById("branch-select").onchange = (e) => switchViewedBranch(e.target.value);
document.getElementById("token-pill").onclick = () => openSettings("tokens");
document.getElementById("sandbox-pill").onclick = () => openSettings("sandbox");
document.getElementById("budget-pill").onclick = () => { state.openSecs.budget = true; openSettings("sandbox"); };
document.getElementById("btn-settings").onclick = () => openSettings(state.activeTab);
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

document.querySelectorAll(".snav-item").forEach(btn => {
  btn.onclick = () => openSettings(btn.dataset.tab);
});

document.getElementById("cp-submit").onclick = async () => {
  const summary = document.getElementById("cp-summary").value.trim();
  if (!summary) return showToast("Enter a checkpoint summary");
  const agent_name = document.getElementById("cp-agent").value.trim() || null;
  const model = document.getElementById("cp-model").value.trim() || null;
  const prompt = document.getElementById("cp-prompt").value.trim() || null;
  const steps = document.getElementById("cp-steps").value.split("\n").map(s => s.trim()).filter(Boolean);
  const lesson = document.getElementById("cp-rule").value.trim() || null;
  const outcome = document.getElementById("cp-outcome").value || null;

  const res = await fetch("api/commit", {
    method: "POST",
    body: JSON.stringify({ summary, agent_name, model, prompt, steps, lesson, outcome })
  });
  const out = await res.json();
  if (out.error) return showToast(out.error);
  document.getElementById("cp-summary").value = "";
  document.getElementById("cp-prompt").value = "";
  document.getElementById("cp-steps").value = "";
  document.getElementById("cp-rule").value = "";
  document.getElementById("cp-outcome").value = "";
  document.getElementById("modal-cp").style.display = "none";
  state.selectedId = out.commit_id;
  showToast(`Saved checkpoint #${out.commit_id}`);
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
  else if (key === "3") setActiveTab("tries");
  else if (key === "4" || key === "s") setActiveTab("sandbox");
  else if (key === "5") setActiveTab("tokens");
  else if (key === "t") toggleTheme();
  else if (key === "n") { e.preventDefault(); document.getElementById("btn-open-cp").click(); }
  else if (key === "l") { e.preventDefault(); document.getElementById("btn-open-tool").click(); }
  else if (key === "e") { e.preventDefault(); document.getElementById("btn-open-step").click(); }
  else if (key === "d" && state.selectedId) { e.preventDefault(); openVsCodeCompare(state.selectedId); }
  else if (key === "m" && state.selectedId) { e.preventDefault(); setActiveTab("timeline"); toggleExclusiveDrawer("keep-drawer"); }
  else if (key === "f" && state.selectedId) { e.preventDefault(); setActiveTab("timeline"); toggleExclusiveDrawer("try-drawer"); }
  else if (key === "r" && state.selectedId) { e.preventDefault(); undoCommit(state.selectedId); }
  else if (key === "x" && state.selectedId) { e.preventDefault(); rejectRun(state.selectedId); }
  else if (key === "0") { e.preventDefault(); fitBoard(); }
});

syncThemeButton();
setupTooltips();
setupPanZoom();
pollBoard(true);
setInterval(() => pollBoard(false), 1500);