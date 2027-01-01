// The server returns one record per run, ordered by recent activity. Its
// parent links give the send order even if queued runs finish out of order.
function buildThreadIndex(rows) {
  const byId = new Map(rows.map((row) => [row.id, row]));
  const parents = new Set();
  for (const row of rows) {
    const parent = byId.get(row.parent_id);
    if (parent && parent.workspace === row.workspace) parents.add(parent.id);
  }

  const byTurn = new Map();
  const threads = [];
  for (const tail of rows) {
    if (parents.has(tail.id)) continue;

    // The backend serializes concurrent replies into a single chain. Walk
    // each chain once and share the same array between all its turn IDs.
    const turns = [];
    let turn = tail;
    while (turn && turn.workspace === tail.workspace && !byTurn.has(turn.id)) {
      turns.push(turn);
      byTurn.set(turn.id, turns);
      turn = byId.get(turn.parent_id);
    }
    turns.reverse();
    threads.push(turns);
  }
  return { byTurn, threads };
}

// Commands are identical across local runs. Keep the first failure as a
// stable thread title even after a successful repair, and retain the raw
// command for search, tooltips and reports.
function runTitle(turn, withTime = false) {
  if (!turn.delivery?.check_only) return turn.task;
  const suite = { node: 'Node.js', python: 'Python', cargo: 'Cargo' }[turn.delivery.suite];
  const diag = turn.last_check?.diagnostic;
  const name = diag?.case?.split(' (')[0] || diag?.location;
  const title = [suite, name].filter(Boolean).join(' · ') || turn.task;
  if (!withTime || !turn.created_at_ms) return title;
  const date = new Date(turn.created_at_ms);
  const clock = date.toTimeString().slice(0, 8);
  return clock + ' · ' + (name || title);
}

function matchesTurn(turn, query) {
  const diag = turn.last_check?.diagnostic;
  return [turn.task, diag?.case, diag?.location, turn.delivery?.suite].some((value) =>
    value?.toLowerCase().includes(query),
  );
}

// Pins and archives are keyed by the first turn. Clicking the entry always
// opens the last turn, even when a search matched an earlier question.
function sidebarGroups(threads, folders, query, pinned, archived) {
  const projects = new Map(folders.map((path) => [path, []]));
  const recent = [];
  const hidden = [];
  for (const turns of threads) {
    const first = turns[0];
    if (
      query &&
      !first.workspace.toLowerCase().includes(query) &&
      !turns.some((turn) => matchesTurn(turn, query))
    )
      continue;

    const latest = turns.at(-1);
    const running = turns.find((turn) => turn.status === 'running');
    const state = running || latest;
    const entry = {
      root: first.id,
      id: latest.id,
      task: runTitle(first, true),
      originalTask: first.task,
      workspace: first.workspace,
      status: state.status,
      delivery: state.delivery,
      last_check: state.last_check,
      phase: state.phase,
      // Keep scoped verification metadata from the turn that supplies status
      // so labels can distinguish targeted runs from generic verification.
      ...(state.verification_mode != null
        ? { verification_mode: state.verification_mode }
        : {}),
      ...(state.plan_status != null ? { plan_status: state.plan_status } : {}),
      ...(state.plan_revision != null ? { plan_revision: state.plan_revision } : {}),
    };
    if (archived.has(first.id)) hidden.push(entry);
    else (projects.get(first.workspace) || recent).push(entry);
  }

  // Preserve server recency within each group of pinned or unpinned chats.
  for (const entries of projects.values()) {
    entries.sort((a, b) => Number(pinned.has(b.root)) - Number(pinned.has(a.root)));
  }
  return { projects, recent, hidden };
}

// The workbench concatenates classic scripts. Node tests use the same code
// without loading the browser UI or requiring a bundler.
if (typeof module !== 'undefined') module.exports = { buildThreadIndex, sidebarGroups };
