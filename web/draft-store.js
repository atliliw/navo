// Durable local draft storage for the workbench (P0-03).
//
// The workbench keeps an immediate in-memory draft cache and mirrors it to
// IndexedDB with one record per page writer. Every record is keyed by schema
// version, local service instance, project and conversation scope, so two
// projects, two windows or two conversations never share or overwrite each
// other's drafts. Only an explicit whitelist of composer data is persisted:
// no approved files, handoff snapshots, connection secrets or execution
// authorization. The module is dependency-free so Node tests can drive the
// controller with an injected IndexedDB implementation.
(function () {
  'use strict';

  const SCHEMA_VERSION = 1;
  const DB_NAME = 'navo-drafts';
  const DB_VERSION = 1;
  const STORE_NAME = 'drafts';
  const LOCAL_SAVE_KEY = 'navo.drafts.localSave';
  const DISCLOSURE_KEY = 'navo.drafts.disclosureSeen';
  const WRITER_KEY = 'navo.drafts.writerId';
  const FALLBACK_INSTANCE_KEY = 'navo.drafts.fallbackInstance';
  const DEFAULT_DEBOUNCE_MS = 300;
  const MAX_WORKERS = 8;
  const LIMIT_KEYS = ['max_seconds', 'max_agent_calls', 'max_reported_tokens'];
  const SELECTION_DIRECTIONS = new Set(['forward', 'backward', 'none']);
  const MODES = new Set(['single', 'team', 'parallel', 'parallel-coding', 'workflow']);

  // --- Small helpers -------------------------------------------------------

  function randomId(prefix) {
    const bytes = new Uint8Array(12);
    if (typeof crypto !== 'undefined' && crypto && typeof crypto.getRandomValues === 'function') {
      crypto.getRandomValues(bytes);
    } else {
      for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
    }
    let text = '';
    for (const byte of bytes) text += byte.toString(16).padStart(2, '0');
    return (prefix || 'id-') + text;
  }

  function storageOrNull(storage) {
    if (storage && typeof storage.getItem === 'function') return storage;
    return null;
  }

  // Prefer the server's stable instance string. Without one, use a random id
  // kept in this browser profile; never guess ownership from location/port.
  function resolveInstanceId(config, storage) {
    const stable = config && typeof config.instance_id === 'string' ? config.instance_id.trim() : '';
    if (stable) return stable;
    const box = storageOrNull(storage);
    if (box) {
      try {
        const existing = box.getItem(FALLBACK_INSTANCE_KEY);
        if (typeof existing === 'string' && existing) return existing;
        const created = randomId('local-');
        box.setItem(FALLBACK_INSTANCE_KEY, created);
        return created;
      } catch {
        // Storage can be unavailable in private or restricted windows.
      }
    }
    return randomId('local-');
  }

  // One writer id per tab/session. sessionStorage survives refresh in the same
  // tab while every other window gets an independent writer id.
  function resolveWriterId(storage) {
    const box = storageOrNull(storage);
    if (box) {
      try {
        const existing = box.getItem(WRITER_KEY);
        if (typeof existing === 'string' && existing) return existing;
        const created = randomId('w-');
        box.setItem(WRITER_KEY, created);
        return created;
      } catch {
        // Fall back to a page-lifetime id below.
      }
    }
    return randomId('w-');
  }

  function targetKey({
    schemaVersion = SCHEMA_VERSION,
    instanceId = '',
    project = '',
    scope = 'new',
  } = {}) {
    const version = Number.isFinite(Number(schemaVersion))
      ? Math.floor(Number(schemaVersion))
      : SCHEMA_VERSION;
    return JSON.stringify([version, String(instanceId || ''), String(project || ''), String(scope || 'new')]);
  }

  function recordId(target, writerId) {
    return String(target || '') + '\u0000' + String(writerId || '');
  }

  function readLocalSaveEnabled(storage) {
    const box = storageOrNull(storage);
    if (!box) return true;
    try {
      const value = box.getItem(LOCAL_SAVE_KEY);
      return value === null ? true : value !== 'false';
    } catch {
      return true;
    }
  }

  function writeLocalSaveEnabled(storage, enabled) {
    const box = storageOrNull(storage);
    if (!box) return;
    try {
      box.setItem(LOCAL_SAVE_KEY, enabled ? 'true' : 'false');
    } catch {
      // The in-memory state still reflects the user's choice for this page.
    }
  }

  function disclosureSeen(storage) {
    const box = storageOrNull(storage);
    if (!box) return false;
    try {
      return box.getItem(DISCLOSURE_KEY) === 'true';
    } catch {
      return false;
    }
  }

  function markDisclosureSeen(storage) {
    const box = storageOrNull(storage);
    if (!box) return;
    try {
      box.setItem(DISCLOSURE_KEY, 'true');
    } catch {
      // A restricted window simply shows the notice again next time.
    }
  }

  // --- Whitelist sanitizing ------------------------------------------------

  function stringOr(value, fallback = '') {
    return typeof value === 'string' ? value : fallback;
  }

  function clampInt(value, min, max, fallback) {
    const number = typeof value === 'number' || typeof value === 'string' ? Number(value) : NaN;
    if (!Number.isFinite(number)) return fallback;
    return Math.min(max, Math.max(min, Math.floor(number)));
  }

  // References are never persisted: no id, title, source or quoted body. The
  // draft only remembers whether reference hints existed so restoring can warn
  // that they must be selected again.
  function hasReferenceHints(list) {
    return Array.isArray(list)
      ? list.some((item) => item && typeof item === 'object')
      : false;
  }

  function sanitizeLimits(limits) {
    if (!limits || typeof limits !== 'object') return null;
    const out = {};
    for (const key of LIMIT_KEYS) {
      const value = limits[key];
      out[key] =
        typeof value === 'string'
          ? value
          : typeof value === 'number' && Number.isFinite(value)
            ? String(value)
            : '';
    }
    return out;
  }

  // Keep exact text (including newlines, trailing spaces and emoji) and the
  // explicit settings whitelist. Unknown keys such as handoff, apiFiles,
  // secrets or approval flags are dropped.
  function sanitizeDraftPayload(raw) {
    const source = raw && typeof raw === 'object' ? raw : {};
    const text = typeof source.text === 'string' ? source.text : '';
    const length = text.length;
    const selectionStart = clampInt(source.selectionStart, 0, length, 0);
    const selectionEnd = clampInt(source.selectionEnd, 0, length, selectionStart);
    const payload = {
      text,
      selectionStart,
      selectionEnd,
      selectionDirection: SELECTION_DIRECTIONS.has(source.selectionDirection)
        ? source.selectionDirection
        : 'none',
      scrollTop:
        typeof source.scrollTop === 'number' && Number.isFinite(source.scrollTop) && source.scrollTop > 0
          ? source.scrollTop
          : 0,
      mode: MODES.has(source.mode) ? source.mode : '',
      lead: stringOr(source.lead),
      review: source.review === true,
      reviewer: stringOr(source.reviewer),
      workflow: stringOr(source.workflow),
      suite: stringOr(source.suite),
      repairs: stringOr(source.repairs),
      isolate: source.isolate !== false,
      limits: sanitizeLimits(source.limits),
      parallel: source.parallel === true,
      parallelCoding: source.parallel === true && source.parallelCoding === true,
      parallelWorkers: Array.isArray(source.parallelWorkers)
        ? source.parallelWorkers.filter((id) => typeof id === 'string' && id).slice(0, MAX_WORKERS)
        : [],
      // Keep the coordinate contract for callers: an empty list plus a flag
      // that reference hints were missing. Execution authority such as
      // baselineReset is intentionally not persisted.
      references: [],
      // Preserve an explicit stored hint as well as detecting references on
      // input, so the missing-reference prompt survives reloads.
      hadReferences: source.hadReferences === true || hasReferenceHints(source.references),
    };
    if (typeof source.reviewPlan === 'boolean') payload.reviewPlan = source.reviewPlan;
    return payload;
  }

  function sanitizeStoredRecord(raw) {
    if (!raw || typeof raw !== 'object') return null;
    if (raw.schemaVersion !== SCHEMA_VERSION) return null;
    if (typeof raw.instanceId !== 'string' || !raw.instanceId) return null;
    if (typeof raw.project !== 'string' || !raw.project) return null;
    if (typeof raw.scope !== 'string' || !raw.scope) return null;
    if (typeof raw.writerId !== 'string' || !raw.writerId) return null;
    const revision = Number(raw.revision);
    if (!Number.isFinite(revision) || revision < 0) return null;
    const expectedKey = targetKey({
      schemaVersion: raw.schemaVersion,
      instanceId: raw.instanceId,
      project: raw.project,
      scope: raw.scope,
    });
    if (typeof raw.targetKey === 'string' && raw.targetKey !== expectedKey) return null;
    const payload = sanitizeDraftPayload(raw);
    const updatedAt =
      typeof raw.updatedAt === 'number' && Number.isFinite(raw.updatedAt) && raw.updatedAt > 0
        ? raw.updatedAt
        : 0;
    return {
      ...payload,
      schemaVersion: SCHEMA_VERSION,
      instanceId: raw.instanceId,
      project: raw.project,
      scope: raw.scope,
      writerId: raw.writerId,
      targetKey: expectedKey,
      revision: Math.floor(revision),
      updatedAt,
      id: recordId(expectedKey, raw.writerId),
    };
  }

  function settingParts(payload) {
    const clean = sanitizeDraftPayload(payload);
    return [
      clean.mode,
      clean.lead,
      clean.review,
      clean.reviewer,
      clean.workflow,
      clean.suite,
      clean.repairs,
      clean.isolate,
      clean.limits,
      clean.parallel,
      clean.parallelCoding,
      clean.parallelWorkers,
      clean.reviewPlan === undefined ? null : clean.reviewPlan,
      clean.references,
      clean.hadReferences,
    ];
  }

  // Version identity distinguishes identical text with different team or
  // verification settings, while ignoring caret/scroll-only differences.
  function draftContentSignature(payload) {
    const clean = sanitizeDraftPayload(payload);
    return JSON.stringify([clean.text, ...settingParts(clean)]);
  }

  // Full signature detects any persisted field change, including selection.
  function draftFullSignature(payload) {
    const clean = sanitizeDraftPayload(payload);
    return JSON.stringify([
      clean.text,
      clean.selectionStart,
      clean.selectionEnd,
      clean.selectionDirection,
      clean.scrollTop,
      ...settingParts(clean),
    ]);
  }

  // Collapse identical payloads from different writer ids into one version,
  // keeping the newest representative and the list of contributing writers.
  function groupDraftVersions(records) {
    const groups = new Map();
    for (const raw of Array.isArray(records) ? records : []) {
      const record = sanitizeStoredRecord(raw);
      if (!record) continue;
      const signature = draftContentSignature(record);
      const existing = groups.get(signature);
      if (!existing) {
        groups.set(signature, {
          signature,
          record,
          writers: new Set([record.writerId]),
          updatedAt: record.updatedAt,
          revision: record.revision,
        });
        continue;
      }
      existing.writers.add(record.writerId);
      const newer =
        record.updatedAt > existing.record.updatedAt ||
        (record.updatedAt === existing.record.updatedAt &&
          record.revision > existing.record.revision);
      if (newer) {
        existing.record = record;
        existing.updatedAt = record.updatedAt;
        existing.revision = record.revision;
      }
    }
    return [...groups.values()]
      .map((entry) => ({ ...entry, writers: [...entry.writers] }))
      .sort(
        (left, right) =>
          (right.updatedAt || 0) - (left.updatedAt || 0) ||
          (right.revision || 0) - (left.revision || 0) ||
          left.signature.localeCompare(right.signature),
      );
  }

  // --- IndexedDB backend ---------------------------------------------------

  function createIndexedDbBackend({
    indexedDB: injected = typeof globalThis !== 'undefined' ? globalThis.indexedDB : undefined,
    dbName = DB_NAME,
  } = {}) {
    const idb = injected || null;
    let dbPromise = null;

    function openDb() {
      if (!idb || typeof idb.open !== 'function')
        return Promise.reject(new Error('IndexedDB is unavailable'));
      if (!dbPromise) {
        dbPromise = new Promise((resolve, reject) => {
          let request;
          try {
            request = idb.open(dbName, DB_VERSION);
          } catch (error) {
            reject(error);
            return;
          }
          request.onupgradeneeded = () => {
            const db = request.result;
            // Drafts are expected to be few; one key-value store keyed by the
            // composite record id keeps older browsers and tests simple.
            if (!db.objectStoreNames || !db.objectStoreNames.contains(STORE_NAME)) {
              db.createObjectStore(STORE_NAME, { keyPath: 'id' });
            }
          };
          request.onsuccess = () => {
            const db = request.result;
            if (db && typeof db === 'object') {
              db.onversionchange = () => {
                try {
                  db.close();
                } catch {
                  // Ignore close failures while another tab upgrades.
                }
                dbPromise = null;
              };
            }
            resolve(db);
          };
          request.onerror = () => reject(request.error || new Error('Could not open local drafts'));
          request.onblocked = () => reject(new Error('Local draft storage is blocked'));
        }).catch((error) => {
          dbPromise = null;
          throw error;
        });
      }
      return dbPromise;
    }

    function transactionError(tx, request) {
      return (
        (tx && tx.error) ||
        (request && request.error) ||
        new Error('Local draft storage transaction failed')
      );
    }

    async function loadTarget(target) {
      const db = await openDb();
      return new Promise((resolve, reject) => {
        let rows = [];
        let tx;
        try {
          tx = db.transaction(STORE_NAME, 'readonly');
          const request = tx.objectStore(STORE_NAME).getAll();
          request.onsuccess = () => {
            rows = Array.isArray(request.result) ? request.result : [];
          };
          request.onerror = () => reject(transactionError(tx, request));
          tx.oncomplete = () => resolve(rows.filter((row) => row && row.targetKey === target));
          tx.onerror = () => reject(transactionError(tx));
          tx.onabort = () => reject(transactionError(tx));
        } catch (error) {
          reject(error);
        }
      });
    }

    async function put(record) {
      const db = await openDb();
      return new Promise((resolve, reject) => {
        let request;
        let tx;
        try {
          tx = db.transaction(STORE_NAME, 'readwrite');
          request = tx.objectStore(STORE_NAME).put(record);
          tx.oncomplete = () => resolve(true);
          tx.onerror = () => reject(transactionError(tx, request));
          tx.onabort = () => reject(transactionError(tx, request));
        } catch (error) {
          reject(error);
        }
      });
    }

    // Delete only when the stored revision is not newer than the submitted or
    // cleared revision. A newer draft written by this same writer survives.
    async function deleteIfNotNewer(id, revision) {
      const db = await openDb();
      return new Promise((resolve, reject) => {
        let removed = false;
        let tx;
        try {
          tx = db.transaction(STORE_NAME, 'readwrite');
          const store = tx.objectStore(STORE_NAME);
          const get = store.get(id);
          get.onsuccess = () => {
            const current = get.result;
            if (!current) return;
            const storedRevision = Number(current.revision);
            if (Number.isFinite(storedRevision) && storedRevision > revision) return;
            store.delete(id);
            removed = true;
          };
          get.onerror = () => reject(transactionError(tx, get));
          tx.oncomplete = () => resolve(removed);
          tx.onerror = () => reject(transactionError(tx, get));
          tx.onabort = () => reject(transactionError(tx, get));
        } catch (error) {
          reject(error);
        }
      });
    }

    async function clear() {
      const db = await openDb();
      return new Promise((resolve, reject) => {
        let tx;
        try {
          tx = db.transaction(STORE_NAME, 'readwrite');
          tx.objectStore(STORE_NAME).clear();
          tx.oncomplete = () => resolve(true);
          tx.onerror = () => reject(transactionError(tx));
          tx.onabort = () => reject(transactionError(tx));
        } catch (error) {
          reject(error);
        }
      });
    }

    function close() {
      if (!dbPromise) return;
      const pending = dbPromise;
      dbPromise = null;
      pending.then((db) => {
        try {
          if (db && typeof db.close === 'function') db.close();
        } catch {
          // Ignore close failures.
        }
      }, () => {});
    }

    return {
      supported: !!idb && typeof idb.open === 'function',
      loadTarget,
      put,
      deleteIfNotNewer,
      clear,
      close,
    };
  }

  // --- Persistence controller ----------------------------------------------

  // Serializes writes per writer record, coalesces debounced edits, reports
  // saved only after the backend transaction completes, and blocks queued old
  // writes from resurrecting a draft after a confirmed send deleted it.
  function createDraftController({
    backend,
    instanceId = '',
    writerId = '',
    clock = () => Date.now(),
    debounceMs = DEFAULT_DEBOUNCE_MS,
    scheduler = null,
    onStatus = null,
  } = {}) {
    const setTimer =
      scheduler && typeof scheduler.setTimeout === 'function'
        ? scheduler.setTimeout.bind(scheduler)
        : typeof setTimeout === 'function'
          ? setTimeout
          : (fn) => Promise.resolve().then(fn);
    const clearTimer =
      scheduler && typeof scheduler.clearTimeout === 'function'
        ? scheduler.clearTimeout.bind(scheduler)
        : typeof clearTimeout === 'function'
          ? clearTimeout
          : () => {};
    let enabled = true;
    // Incremented whenever outstanding state is invalidated (clear or disable).
    // Operations capture the value when queued so stale work can settle without
    // writing, resolving or emitting status for the new lifecycle.
    let generation = 0;
    // Serializes clear() with operations queued after it started.
    let clearBarrier = Promise.resolve();
    const latest = new Map(); // record id -> pending record
    const timers = new Map(); // record id -> debounce timer
    const chains = new Map(); // record id -> serialized operation promise
    const highest = new Map(); // record id -> newest known revision
    const tombstones = new Map(); // record id -> deleted revision
    const failed = new Map(); // record id -> failed record for retry
    const waiters = new Map(); // record id -> [{revision, generation, resolve}]
    const opSeq = new Map(); // record id -> newest enqueued operation token

    function targetOf(record) {
      return record && typeof record.targetKey === 'string' ? record.targetKey : '';
    }

    function emit(status, record, extra = {}) {
      if (typeof onStatus !== 'function') return;
      try {
        onStatus({
          status,
          record: record || null,
          targetKey: targetOf(record) || extra.targetKey || '',
          revision: record && Number.isFinite(record.revision) ? record.revision : extra.revision,
          ...extra,
        });
      } catch {
        // A UI callback failure must never break persistence itself.
      }
    }

    function addWaiter(id, revision) {
      return new Promise((resolve) => {
        const list = waiters.get(id) || [];
        list.push({ revision, generation, resolve });
        waiters.set(id, list);
      });
    }

    function resolveWaiters(id, maxRevision, result, token = generation) {
      const list = waiters.get(id) || [];
      if (!list.length) return;
      const rest = [];
      for (const item of list) {
        if (item.revision <= maxRevision && item.generation === token) item.resolve(result);
        else rest.push(item);
      }
      if (rest.length) waiters.set(id, rest);
      else waiters.delete(id);
    }

    // Resolve only the waiters for one exact revision, leaving older in-flight
    // operations to settle themselves.
    function resolveRecordWaiters(id, revision, result, token = generation) {
      const list = waiters.get(id) || [];
      if (!list.length) return;
      const rest = [];
      for (const item of list) {
        if (item.revision === revision && item.generation === token) item.resolve(result);
        else rest.push(item);
      }
      if (rest.length) waiters.set(id, rest);
      else waiters.delete(id);
    }

    function resolveAllWaiters(result) {
      for (const list of waiters.values()) {
        for (const item of list) item.resolve(result);
      }
      waiters.clear();
    }

    function enqueue(id, operation) {
      // Capture the barrier and generation synchronously: an operation queued
      // after clear() must run after the clear finishes, while an operation
      // already queued before clear() is awaited by that clear and must not
      // wait on it (which would deadlock).
      const barrier = clearBarrier;
      const token = generation;
      const previous = chains.get(id) || Promise.resolve();
      const next = previous
        .catch(() => {})
        .then(() => operation({ barrier, token }))
        .finally(() => {
          if (chains.get(id) === next) chains.delete(id);
        });
      chains.set(id, next);
      return next;
    }

    function isCurrentRecord(id, record) {
      const top = highest.get(id);
      if (top !== undefined && record.revision < top) return false;
      const tomb = tombstones.get(id);
      if (tomb !== undefined && record.revision <= tomb) return false;
      return true;
    }

    // Settle a record that was invalidated before its backend mutation could
    // run. Waiters were already resolved by clear/disable when applicable.
    function invalidatedResult() {
      return { ok: false, status: enabled ? 'cleared' : 'disabled' };
    }

    function flushRecord(id) {
      const timer = timers.get(id);
      if (timer !== undefined) {
        clearTimer(timer);
        timers.delete(id);
      }
      const record = latest.get(id);
      if (!record) return Promise.resolve({ ok: true, status: 'idle' });
      latest.delete(id);
      if (!enabled) {
        const result = { ok: false, status: 'disabled' };
        resolveRecordWaiters(id, record.revision, result);
        emit('disabled', record);
        return Promise.resolve(result);
      }
      const tomb = tombstones.get(id);
      if (tomb !== undefined && record.revision <= tomb) {
        const result = { ok: true, status: 'deleted' };
        resolveRecordWaiters(id, record.revision, result);
        emit('deleted', record);
        return Promise.resolve(result);
      }
      const top = highest.get(id);
      if (top !== undefined && record.revision < top) {
        const result = { ok: false, status: 'superseded' };
        resolveRecordWaiters(id, record.revision, result);
        return Promise.resolve(result);
      }
      const seq = (opSeq.get(id) || 0) + 1;
      opSeq.set(id, seq);
      const op = enqueue(id, async ({ barrier, token }) => {
        const isLatestOp = () => opSeq.get(id) === seq;
        await barrier.catch(() => {});
        // A clear or disable invalidated this write before it started.
        if (token !== generation) return invalidatedResult();
        // Re-check state once this operation reaches the head of the queue.
        if (!enabled) {
          const result = { ok: false, status: 'disabled' };
          resolveRecordWaiters(id, record.revision, result, token);
          emit('disabled', record);
          return result;
        }
        const currentTomb = tombstones.get(id);
        if (currentTomb !== undefined && record.revision <= currentTomb) {
          const result = { ok: true, status: 'deleted' };
          resolveRecordWaiters(id, record.revision, result, token);
          emit('deleted', record);
          return result;
        }
        try {
          if (!backend || backend.supported === false)
            throw new Error('Local draft storage is unavailable');
          await backend.put(record);
          // A clear/disable that arrived while the transaction was in flight
          // has already resolved waiters; never emit or retry its status.
          if (token !== generation) return invalidatedResult();
          if (failed.get(id) && failed.get(id).revision <= record.revision) failed.delete(id);
          // A deletion or newer revision may have superseded this in-flight
          // write; report the terminal state instead of "saved".
          const tombAfter = tombstones.get(id);
          if (tombAfter !== undefined && record.revision <= tombAfter) {
            const result = { ok: true, status: 'deleted' };
            resolveRecordWaiters(id, record.revision, result, token);
            return result;
          }
          const topAfter = highest.get(id);
          if (topAfter !== undefined && record.revision < topAfter) {
            const result = { ok: false, status: 'superseded' };
            resolveRecordWaiters(id, record.revision, result, token);
            return result;
          }
          const result = { ok: true, status: 'saved', record };
          resolveRecordWaiters(id, record.revision, result, token);
          // Only report saved when no newer edit, deletion or queued
          // operation superseded this transaction.
          if (enabled && isCurrentRecord(id, record) && isLatestOp() && !latest.has(id))
            emit('saved', record);
          return result;
        } catch (error) {
          if (token !== generation) return invalidatedResult();
          if (!failed.has(id) || failed.get(id).revision <= record.revision)
            failed.set(id, record);
          const result = { ok: false, status: 'error', error };
          resolveRecordWaiters(id, record.revision, result, token);
          if (enabled && isCurrentRecord(id, record) && isLatestOp())
            emit('error', record, { error });
          return result;
        }
      });
      return op;
    }

    function schedule(input, { delay = debounceMs, immediate = false } = {}) {
      const record = sanitizeStoredRecord(input);
      if (!record) return Promise.resolve({ ok: false, status: 'invalid' });
      const id = record.id;
      if (!enabled) {
        emit('disabled', record);
        return Promise.resolve({ ok: false, status: 'disabled' });
      }
      // Reject stale revisions against both the queued/in-flight highest
      // revision and deletions, even after the latest pending record flushed.
      const tomb = tombstones.get(id);
      if (tomb !== undefined && record.revision <= tomb) {
        const result = { ok: true, status: 'deleted' };
        emit('deleted', record);
        return Promise.resolve(result);
      }
      const previousTop = highest.get(id);
      if (previousTop !== undefined && record.revision < previousTop)
        return Promise.resolve({ ok: false, status: 'superseded' });
      const pending = latest.get(id);
      if (pending && pending.revision > record.revision)
        return Promise.resolve({ ok: false, status: 'superseded' });
      const failedRecord = failed.get(id);
      if (failedRecord && failedRecord.revision > record.revision)
        return Promise.resolve({ ok: false, status: 'superseded' });
      if (pending && pending.revision < record.revision) {
        // A newer edit replaces the debounced one; settle the old waiter.
        resolveRecordWaiters(id, pending.revision, { ok: false, status: 'superseded' });
      }
      failed.delete(id);
      latest.set(id, record);
      if (previousTop === undefined || record.revision > previousTop)
        highest.set(id, record.revision);
      const waiter = addWaiter(id, record.revision);
      emit('saving', record);
      const existingTimer = timers.get(id);
      if (existingTimer !== undefined) {
        clearTimer(existingTimer);
        timers.delete(id);
      }
      if (immediate || delay <= 0) {
        flushRecord(id);
      } else {
        const timer = setTimer(() => {
          timers.delete(id);
          flushRecord(id);
        }, delay);
        timers.set(id, timer);
      }
      return waiter;
    }

    // Delete a submitted (or explicitly cleared) version. The tombstone stops
    // a queued older write from resurrecting it, and a newer revision written
    // by this same page is preserved.
    function deleteVersion({ targetKey: target, writerId: writer = writerId, revision, reason = 'sent' } = {}) {
      if (typeof target !== 'string' || !target)
        return Promise.resolve({ ok: false, status: 'invalid' });
      const id = recordId(target, writer);
      const rev = Number.isFinite(Number(revision)) ? Math.max(0, Math.floor(Number(revision))) : 0;
      const previousTomb = tombstones.get(id);
      if (previousTomb === undefined || rev > previousTomb) tombstones.set(id, rev);
      const top = highest.get(id);
      if (top === undefined || rev > top) highest.set(id, rev);
      const pending = latest.get(id);
      if (pending && pending.revision <= rev) {
        latest.delete(id);
        const timer = timers.get(id);
        if (timer !== undefined) {
          clearTimer(timer);
          timers.delete(id);
        }
        resolveWaiters(id, rev, { ok: true, status: 'deleted' });
      }
      const failedRecord = failed.get(id);
      if (failedRecord && failedRecord.revision <= rev) failed.delete(id);
      const seq = (opSeq.get(id) || 0) + 1;
      opSeq.set(id, seq);
      return enqueue(id, async ({ barrier, token }) => {
        const isLatestOp = () => opSeq.get(id) === seq;
        // A delete queued during a clear must run after the clear transaction.
        await barrier.catch(() => {});
        try {
          if (!backend || backend.supported === false)
            throw new Error('Local draft storage is unavailable');
          // Delete is still safe to run when a concurrent clear/disable
          // invalidated the queue: it only removes data, never writes it.
          await backend.deleteIfNotNewer(id, rev);
          if (token !== generation) return invalidatedResult();
          const result = { ok: true, status: 'deleted' };
          resolveWaiters(id, rev, result, token);
          if (isLatestOp())
            emit('deleted', { id, targetKey: target, revision: rev, writerId: writer }, {
              reason,
            });
          return result;
        } catch (error) {
          if (token !== generation) return invalidatedResult();
          const result = { ok: false, status: 'error', error };
          resolveWaiters(id, rev, result, token);
          if (isLatestOp())
            emit('error', { id, targetKey: target, revision: rev, writerId: writer }, {
              error,
              operation: 'delete',
            });
          return result;
        }
      });
    }

    function flush() {
      const ids = [...latest.keys()];
      const flushes = ids.map((id) => flushRecord(id));
      return Promise.all(flushes).then(async (results) => {
        await Promise.all([...chains.values()].map((promise) => promise.catch(() => {})));
        return results;
      });
    }

    function retry(id = null) {
      const records = [];
      if (id) {
        const record = failed.get(id);
        if (record) records.push(record);
      } else {
        records.push(...failed.values());
      }
      const ids = id ? [id] : [...failed.keys()];
      for (const key of ids) failed.delete(key);
      if (!records.length) return Promise.resolve([]);
      return Promise.all(records.map((record) => schedule(record, { immediate: true, delay: 0 })));
    }

    function clear() {
      const token = ++generation;
      for (const timer of timers.values()) clearTimer(timer);
      timers.clear();
      latest.clear();
      failed.clear();
      tombstones.clear();
      highest.clear();
      opSeq.clear();
      resolveAllWaiters({ ok: false, status: 'cleared' });
      // Snapshot chains synchronously: a write scheduled during clear() waits
      // on the new barrier and must not be awaited by this clear transaction.
      const pendingChains = [...chains.values()];
      const barrier = clearBarrier;
      const task = barrier.catch(() => {}).then(async () => {
        await Promise.all(pendingChains.map((promise) => promise.catch(() => {})));
        if (backend && backend.supported !== false) await backend.clear();
        if (generation === token) emit('cleared', null);
        return { ok: true, status: 'cleared' };
      });
      clearBarrier = task.catch(() => {});
      return task;
    }

    function setEnabled(value) {
      const next = value !== false;
      if (next === enabled) return;
      enabled = next;
      if (!enabled) {
        // Invalidate outstanding operations and drop queued writes; the
        // in-memory draft remains the source.
        generation += 1;
        for (const timer of timers.values()) clearTimer(timer);
        timers.clear();
        latest.clear();
        failed.clear();
        resolveAllWaiters({ ok: false, status: 'disabled' });
        emit('disabled', null);
      }
    }

    async function loadTarget(target) {
      if (!enabled || !backend || backend.supported === false) return [];
      // Let queued saves and deletes settle first so a just-sent version can
      // never reappear in the recovery preview.
      await Promise.all([...chains.values()].map((promise) => promise.catch(() => {})));
      await clearBarrier.catch(() => {});
      const rows = await backend.loadTarget(target);
      const out = [];
      for (const row of Array.isArray(rows) ? rows : []) {
        const record = sanitizeStoredRecord(row);
        if (!record) continue;
        if (record.instanceId !== instanceId || record.targetKey !== target) continue;
        const tomb = tombstones.get(record.id);
        if (tomb !== undefined && record.revision <= tomb) continue;
        out.push(record);
      }
      return out;
    }

    function close() {
      if (backend && typeof backend.close === 'function') backend.close();
    }

    return {
      instanceId,
      writerId,
      schedule,
      flush,
      retry,
      clear,
      setEnabled,
      isEnabled: () => enabled,
      loadTarget,
      deleteVersion,
      close,
      // Test/diagnostic accessors.
      _state: () => ({
        enabled,
        generation,
        latest: new Map(latest),
        tombstones: new Map(tombstones),
        failed: new Map(failed),
        highest: new Map(highest),
      }),
    };
  }

  const exported = {
    SCHEMA_VERSION,
    DB_NAME,
    DB_VERSION,
    STORE_NAME,
    LOCAL_SAVE_KEY,
    DISCLOSURE_KEY,
    WRITER_KEY,
    FALLBACK_INSTANCE_KEY,
    DEFAULT_DEBOUNCE_MS,
    MAX_WORKERS,
    randomId,
    resolveInstanceId,
    resolveWriterId,
    targetKey,
    recordId,
    readLocalSaveEnabled,
    writeLocalSaveEnabled,
    disclosureSeen,
    markDisclosureSeen,
    hasReferenceHints,
    sanitizeDraftPayload,
    sanitizeStoredRecord,
    draftContentSignature,
    draftFullSignature,
    groupDraftVersions,
    createIndexedDbBackend,
    createDraftController,
  };

  globalThis.NavoDrafts = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})();
