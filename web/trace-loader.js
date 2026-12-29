// Bounded session-chain loader for the Activity trace. It discovers the
// connected session chain for the selected run, keeps a workspace-scoped cache
// of session records and only fetches missing records or the active leaf.
// This classic script shares scope with the other trace modules.

const TRACE_LOADER_MAX_CACHE = 48;
const TRACE_LOADER_TERMINAL = new Set(['completed', 'failed', 'cancelled']);

const runTraceLoaderState = {
  workspace: '',
  cache: new Map(),
  cacheLimit: TRACE_LOADER_MAX_CACHE,
  pending: new Map(),
  // Incremented whenever the cache is cleared so late responses from an
  // earlier workspace selection cannot repopulate the cache.
  generation: 0,
};

let traceLoaderChainRowsFn = null;

// Resolve traceChainRows from the classic-script global or, in Node tests,
// from the trace-chain module.
function traceLoaderChainRows(scoped, focusId) {
  if (typeof traceChainRows === 'function') return traceChainRows(scoped, focusId);
  if (typeof globalThis !== 'undefined' && typeof globalThis.traceChainRows === 'function') {
    return globalThis.traceChainRows(scoped, focusId);
  }
  if (!traceLoaderChainRowsFn && typeof require === 'function') {
    traceLoaderChainRowsFn = require('./trace-chain.js').traceChainRows;
  }
  return traceLoaderChainRowsFn ? traceLoaderChainRowsFn(scoped, focusId) : [];
}

function traceLoaderWorkspace() {
  if (typeof config !== 'undefined' && config && typeof config.workspace === 'string') {
    return config.workspace;
  }
  return '';
}

function traceLoaderTerminal(status) {
  return TRACE_LOADER_TERMINAL.has(String(status || '').toLowerCase());
}

function traceLoaderCacheKey(workspace, id) {
  return String(workspace || '') + '\u0000' + String(id || '');
}

function traceLoaderClearWorkspace() {
  runTraceLoaderState.cache.clear();
  runTraceLoaderState.pending.clear();
  runTraceLoaderState.cacheLimit = TRACE_LOADER_MAX_CACHE;
  runTraceLoaderState.generation += 1;
}

// Switching projects must never serve records cached for another workspace.
function traceLoaderSyncWorkspace(workspace) {
  const next = String(workspace || '');
  if (runTraceLoaderState.workspace !== next) {
    runTraceLoaderState.workspace = next;
    traceLoaderClearWorkspace();
    return true;
  }
  return false;
}

function traceLoaderTouch(cache, key, entry) {
  cache.delete(key);
  cache.set(key, entry);
}

function traceLoaderCachePut(workspace, row, record) {
  const state = runTraceLoaderState;
  if (!row || !row.id || state.workspace !== workspace) return;
  // Never store a record that belongs to another workspace.
  const recordWorkspace = record && typeof record.workspace === 'string' ? record.workspace : '';
  if (recordWorkspace && recordWorkspace !== workspace) return;
  const cache = state.cache;
  const key = traceLoaderCacheKey(workspace, row.id);
  const status = String(record?.status || row.status || '').toLowerCase();
  cache.delete(key);
  cache.set(key, {
    record,
    status,
    terminal: traceLoaderTerminal(status),
    rowStatus: String(row.status || '').toLowerCase(),
    updatedAtMs: Number.isFinite(Number(row.updated_at_ms)) ? Number(row.updated_at_ms) : null,
  });
  // Evict least recently used records so long-lived sessions stay bounded.
  while (cache.size > state.cacheLimit) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

function traceLoaderCacheGet(workspace, row) {
  if (!row || !row.id) return null;
  const cache = runTraceLoaderState.cache;
  const key = traceLoaderCacheKey(workspace, row.id);
  const entry = cache.get(key);
  if (!entry) return null;
  if (String(entry.record?.workspace || workspace) !== workspace) {
    cache.delete(key);
    return null;
  }
  traceLoaderTouch(cache, key, entry);
  return entry;
}

// Drop cached sessions removed from the workspace list and refresh entries
// whose non-terminal summary changed so the next load fetches fresh detail.
function traceLoaderPrune(workspace, rows) {
  if (workspace !== runTraceLoaderState.workspace || !Array.isArray(rows)) return;
  const known = new Set(rows.map((row) => row && row.id).filter(Boolean));
  for (const key of [...runTraceLoaderState.cache.keys()]) {
    if (!key.startsWith(String(workspace) + '\u0000')) continue;
    const id = key.slice(String(workspace).length + 1);
    if (!known.has(id)) runTraceLoaderState.cache.delete(key);
  }
  for (const row of rows) {
    if (!row || !row.id) continue;
    const entry = traceLoaderCacheGet(workspace, row);
    if (!entry) continue;
    const rowStatus = String(row.status || '').toLowerCase();
    const updatedAtMs = Number.isFinite(Number(row.updated_at_ms))
      ? Number(row.updated_at_ms)
      : null;
    const statusChanged = rowStatus && rowStatus !== entry.rowStatus;
    const changedWhileActive =
      !entry.terminal && updatedAtMs !== null && entry.updatedAtMs !== null
        ? updatedAtMs !== entry.updatedAtMs
        : false;
    if (statusChanged || changedWhileActive) {
      // Keep the stale record available for display, but force a new fetch.
      entry.stale = true;
    }
  }
}

function traceLoaderWorkspaceRows(rows, workspace) {
  const list = Array.isArray(rows) ? rows : [];
  return list.filter(
    (row) => row && row.id && (!workspace || !row.workspace || row.workspace === workspace),
  );
}

// Delegate chain discovery to traceChainRows so only the selected handoff
// branch is loaded and the chain keeps its exact chronological order. Scoped
// rows are passed as-is; no other filtering, discovery or sorting happens here.
function traceLoaderFindChain(rows, focusId, workspace) {
  const scoped = traceLoaderWorkspaceRows(rows, workspace);
  const chainRows = traceLoaderChainRows(scoped, focusId);
  const leaf = traceLoaderActiveLeaf(chainRows);
  return {
    rows: chainRows,
    ids: chainRows.map((row) => String(row.id)),
    activeLeafId: leaf ? String(leaf.id) : '',
  };
}

// A leaf has no child in the chain. Prefer a running leaf, then a running
// ancestor, then a queued leaf so live output keeps updating.
function traceLoaderActiveLeaf(chainRows) {
  const rows = Array.isArray(chainRows) ? chainRows : [];
  if (!rows.length) return null;
  const hasChild = new Set();
  for (const row of rows) {
    if (row && row.parent_id) hasChild.add(String(row.parent_id));
  }
  const leaves = rows.filter((row) => row && !hasChild.has(String(row.id)));
  const active = (row) =>
    row && ['running', 'queued'].includes(String(row.status || '').toLowerCase());
  const running = (row) => row && String(row.status || '').toLowerCase() === 'running';
  const byRecent = (left, right) =>
    Number(right?.updated_at_ms || right?.created_at_ms || 0) -
    Number(left?.updated_at_ms || left?.created_at_ms || 0);
  const runningLeaf = leaves.filter(running).sort(byRecent)[0];
  if (runningLeaf) return runningLeaf;
  const runningRow = rows.filter(running).sort(byRecent)[0];
  if (runningRow) return runningRow;
  return leaves.filter(active).sort(byRecent)[0] || null;
}

// Build a synchronous plan from cache. Cached terminal sessions are reused;
// the current active leaf is refreshed on every plan call while it runs.
function traceLoaderPlan({ workspace, rows, focusId, force = false }) {
  const activeWorkspace =
    typeof workspace === 'string' && workspace !== '' ? workspace : traceLoaderWorkspace();
  traceLoaderSyncWorkspace(activeWorkspace);
  traceLoaderPrune(activeWorkspace, rows);
  const chain = traceLoaderFindChain(rows, focusId, activeWorkspace);
  // Keep every chain session cached without growing beyond that chain's size;
  // the fixed minimum still retains recently viewed unrelated sessions.
  runTraceLoaderState.cacheLimit = Math.max(TRACE_LOADER_MAX_CACHE, chain.rows.length);
  const records = new Map();
  const missing = [];
  const missingIds = new Set();
  for (const row of chain.rows) {
    const id = String(row.id);
    const entry = traceLoaderCacheGet(activeWorkspace, row);
    if (entry) records.set(id, entry.record);
    const activeLeaf = id === chain.activeLeafId;
    const rowStatus = String(row.status || '').toLowerCase();
    const terminalRow = traceLoaderTerminal(rowStatus);
    let needsFetch = false;
    if (!entry) {
      needsFetch = true;
    } else if (entry.terminal) {
      // Terminal records are immutable; keep them cached even on retry unless
      // the summary changed or says the session is no longer terminal.
      needsFetch = entry.stale === true || !terminalRow;
    } else {
      needsFetch = force || entry.stale === true || rowStatus !== entry.rowStatus;
    }
    if (activeLeaf && !terminalRow) needsFetch = true;
    // In-flight requests are deduplicated in traceLoaderFetchRow, so a caller
    // that still needs this row can attach to the same fetch.
    if (needsFetch && !missingIds.has(id)) {
      missing.push(row);
      missingIds.add(id);
    }
  }
  while (runTraceLoaderState.cache.size > runTraceLoaderState.cacheLimit) {
    const oldest = runTraceLoaderState.cache.keys().next().value;
    if (oldest === undefined) break;
    runTraceLoaderState.cache.delete(oldest);
  }
  return {
    workspace: activeWorkspace,
    chainRows: chain.rows,
    chainIds: chain.ids,
    activeLeafId: chain.activeLeafId,
    records,
    missing,
    ready: chain.rows.length > 0 && chain.rows.every((row) => records.has(String(row.id))),
  };
}

// Fetch one session with in-flight deduplication. Stale workspace responses
// are discarded instead of being written back into a cleared cache.
function traceLoaderFetchRow(workspace, row) {
  const state = runTraceLoaderState;
  const id = String(row.id);
  const key = traceLoaderCacheKey(workspace, id);
  const existing = state.pending.get(key);
  if (existing) return existing;
  const generation = state.generation;
  const promise = api('sessions/' + encodeURIComponent(id))
    .then((data) => {
      if (!data || typeof data !== 'object') {
        throw new Error(t('Could not load trace.'));
      }
      // Drop responses from a cleared workspace, even if the same workspace
      // was selected again while the request was still in flight.
      if (state.workspace === workspace && state.generation === generation) {
        traceLoaderCachePut(workspace, row, data);
      }
      return data;
    })
    .finally(() => {
      if (state.pending.get(key) === promise) state.pending.delete(key);
    });
  state.pending.set(key, promise);
  return promise;
}

// Fetch all missing chain sessions with a small fixed worker pool so a large
// chain never opens unbounded requests.
function traceLoaderFetchMissing(workspace, rows) {
  const list = Array.isArray(rows) ? rows.slice() : [];
  if (!list.length) return Promise.resolve({ records: new Map(), failed: null });
  const results = new Map();
  let cursor = 0;
  let failed = null;
  const worker = async () => {
    while (cursor < list.length && !failed) {
      const row = list[cursor];
      cursor += 1;
      try {
        const record = await traceLoaderFetchRow(workspace, row);
        results.set(String(row.id), record);
      } catch (error) {
        failed = { error, id: String(row.id) };
        return;
      }
    }
  };
  const size = Math.min(4, list.length);
  const workers = [];
  for (let index = 0; index < size; index += 1) workers.push(worker());
  return Promise.all(workers).then(() => ({ records: results, failed }));
}

function traceLoaderReset() {
  traceLoaderClearWorkspace();
}
