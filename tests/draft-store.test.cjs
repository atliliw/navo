// Cover P0-03 draft storage: whitelist sanitizing, key isolation, durable
// write/delete ordering, version grouping, failure recovery, toggle/clear and
// the IndexedDB backend contract.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const store = require('../web/draft-store.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function memoryStorage() {
  const values = new Map();
  return {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
    dump: () => Object.fromEntries(values),
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeScheduler() {
  const timers = new Map();
  let nextId = 1;
  return {
    setTimeout(fn, ms) {
      const id = nextId++;
      timers.set(id, { fn, ms, canceled: false });
      return id;
    },
    clearTimeout(id) {
      const timer = timers.get(id);
      if (timer) timer.canceled = true;
    },
    pending() {
      return [...timers.values()].filter((timer) => !timer.canceled).length;
    },
    runNext() {
      for (const [id, timer] of timers) {
        if (timer.canceled) continue;
        timers.delete(id);
        timer.fn();
        return true;
      }
      return false;
    },
    runAll() {
      let ran = 0;
      while (this.runNext()) ran++;
      return ran;
    },
  };
}

function memoryBackend({ gatedPut = null, failPut = null, failDelete = false } = {}) {
  const rows = new Map();
  const state = {
    rows,
    puts: [],
    deletes: [],
    clears: 0,
    calls: { load: 0 },
  };
  return {
    state,
    supported: true,
    async loadTarget(target) {
      state.calls.load += 1;
      return [...rows.values()].filter((row) => row.targetKey === target).map(plain);
    },
    async put(record) {
      state.puts.push(record.revision);
      if (gatedPut) await gatedPut(record);
      if (failPut && failPut(record)) throw new Error('disk full');
      rows.set(record.id, plain(record));
      return true;
    },
    async deleteIfNotNewer(id, revision) {
      state.deletes.push({ id, revision });
      if (failDelete) throw new Error('delete failed');
      const current = rows.get(id);
      if (!current) return false;
      if (Number(current.revision) > revision) return false;
      rows.delete(id);
      return true;
    },
    async clear() {
      state.clears += 1;
      rows.clear();
      return true;
    },
    close() {},
  };
}

function baseRecord(overrides = {}) {
  return {
    schemaVersion: store.SCHEMA_VERSION,
    instanceId: 'inst-1',
    project: 'C:/work',
    scope: 'new',
    writerId: 'w-1',
    text: 'hello',
    selectionStart: 2,
    selectionEnd: 4,
    selectionDirection: 'forward',
    scrollTop: 0,
    mode: 'single',
    lead: 'claude',
    review: false,
    reviewer: '',
    workflow: '',
    suite: '',
    repairs: '1',
    isolate: true,
    baselineReset: false,
    limits: null,
    parallel: false,
    parallelCoding: false,
    parallelWorkers: [],
    references: [],
    revision: 1,
    updatedAt: 1000,
    targetKey: store.targetKey({
      instanceId: overrides.instanceId || 'inst-1',
      project: overrides.project || 'C:/work',
      scope: overrides.scope || 'new',
    }),
    ...overrides,
  };
}

test('draft whitelist preserves exact text and strips secrets, files, handoffs and authority', () => {
  const text = '\u4F60\u597D\uFF0C\u4E16\u754C \uD83D\uDE00\n  indented line with trailing spaces   \n\nlast line  ';
  const raw = {
    text,
    selectionStart: 4,
    selectionEnd: 99999,
    selectionDirection: 'backward',
    scrollTop: 73.5,
    mode: 'parallel-coding',
    lead: 'claude',
    review: true,
    reviewer: 'codex',
    workflow: '',
    suite: 'node',
    repairs: '2',
    isolate: false,
    baselineReset: true,
    limits: { max_seconds: '60', max_agent_calls: 4, max_reported_tokens: null, extra: 'drop' },
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['w1', 'w2', 'w3', 'w4', 'w5', 'w6', 'w7', 'w8', 'w9', 'w10'],
    references: [
      { id: 'r1', part: 2, title: 'Memory title', engine: 'claude', text: 'SECRET BODY' },
      { id: '', title: 'missing id' },
      { id: 'r2', part: 'part-a', title: 'Second', engine: 'codex', body: 'SECRET' },
      { id: 'r3' },
      { id: 'r4' },
    ],
    reviewPlan: true,
    // Everything below must be dropped from persisted records.
    handoff: { parentId: 'parent', task: 'authorized handoff' },
    apiFiles: { workspace: 'C:/work', paths: ['shipping.js'], previews: [{ content: 'file body' }] },
    apiKey: 'sk-secret',
    connection_key: 'secret-connection',
    connection_revisions: { conn: 3 },
    approved_paths: ['shipping.js'],
    authorization: { apply: true },
    baseline_commit: 'a'.repeat(40),
  };
  const clean = store.sanitizeDraftPayload(raw);
  assert.equal(clean.text, text, 'exact text including emoji, newlines and trailing spaces');
  assert.equal(clean.selectionStart, 4);
  assert.equal(clean.selectionEnd, text.length, 'selection is clamped to text length');
  assert.equal(clean.selectionDirection, 'backward');
  assert.equal(clean.scrollTop, 73.5);
  assert.equal(clean.mode, 'parallel-coding');
  assert.equal(clean.review, true);
  assert.equal(clean.isolate, false);
  assert.deepEqual(clean.limits, {
    max_seconds: '60',
    max_agent_calls: '4',
    max_reported_tokens: '',
  });
  assert.equal(clean.parallelWorkers.length, store.MAX_WORKERS);
  assert.equal(clean.reviewPlan, true);
  assert.deepEqual(clean.references, [], 'reference hints are never persisted');
  assert.equal(clean.hadReferences, true, 'restore still knows references are missing');
  assert.equal(Object.hasOwn(clean, 'baselineReset'), false, 'no execution authority is stored');
  const allowed = new Set([
    'text',
    'selectionStart',
    'selectionEnd',
    'selectionDirection',
    'scrollTop',
    'mode',
    'lead',
    'review',
    'reviewer',
    'workflow',
    'suite',
    'repairs',
    'isolate',
    'limits',
    'parallel',
    'parallelCoding',
    'parallelWorkers',
    'references',
    'hadReferences',
    'reviewPlan',
  ]);
  for (const key of Object.keys(clean)) assert.ok(allowed.has(key), key + ' is whitelisted');
  const serialized = JSON.stringify(clean);
  for (const banned of [
    'SECRET BODY',
    'file body',
    'sk-secret',
    'secret-connection',
    'authorized handoff',
    'approved_paths',
    'authorization',
    'connection_revisions',
    'shipping.js',
    'Memory title',
    'Second',
    'part-a',
    '"r1"',
    'baselineReset',
  ]) {
    assert.ok(!serialized.includes(banned), 'persisted payload must not include ' + banned);
  }
  // Missing reviewPlan is omitted rather than defaulted.
  const withoutReviewPlan = store.sanitizeDraftPayload({ text: 'x' });
  assert.equal(Object.hasOwn(withoutReviewPlan, 'reviewPlan'), false);
  assert.equal(withoutReviewPlan.isolate, true);
  assert.deepEqual(withoutReviewPlan.references, []);
  assert.equal(withoutReviewPlan.hadReferences, false);
  assert.equal(
    store.sanitizeDraftPayload({ references: [{ id: 'a' }, { id: 'b' }] }).hadReferences,
    true,
  );
});

test('draft keys isolate instance, project, scope and writer without port guessing', () => {
  const storage = memoryStorage();
  assert.equal(store.resolveInstanceId({ instance_id: 'server-alpha' }, storage), 'server-alpha');
  assert.equal(storage.getItem(store.FALLBACK_INSTANCE_KEY), null, 'stable server id wins');

  const fallback = store.resolveInstanceId({}, storage);
  assert.match(fallback, /^local-[0-9a-f]+$/);
  assert.equal(store.resolveInstanceId({}, storage), fallback, 'fallback is stable in this profile');
  const otherStorage = memoryStorage();
  const otherFallback = store.resolveInstanceId({}, otherStorage);
  assert.notEqual(otherFallback, fallback);
  assert.ok(!fallback.includes(':'), 'never derived from host or port');
  assert.ok(!fallback.includes('http'));
  assert.equal(store.resolveInstanceId({ instance_id: 'server-beta' }, storage), 'server-beta');

  const writer = store.resolveWriterId(storage);
  assert.match(writer, /^w-[0-9a-f]+$/);
  assert.equal(store.resolveWriterId(storage), writer);
  assert.notEqual(store.resolveWriterId(memoryStorage()), writer);

  const keyNewA = store.targetKey({ instanceId: 'inst-1', project: 'C:/a', scope: 'new' });
  const keyNewB = store.targetKey({ instanceId: 'inst-1', project: 'C:/b', scope: 'new' });
  const keySession = store.targetKey({ instanceId: 'inst-1', project: 'C:/a', scope: 'root-1' });
  const keyOtherInstance = store.targetKey({ instanceId: 'inst-2', project: 'C:/a', scope: 'new' });
  assert.equal(new Set([keyNewA, keyNewB, keySession, keyOtherInstance]).size, 4);
  assert.notEqual(
    store.recordId(keyNewA, writer),
    store.recordId(keyNewA, writer + '-other'),
    'each page writer stores its own copy',
  );
  assert.equal(
    store.targetKey({ schemaVersion: 2, instanceId: 'inst-1', project: 'C:/a', scope: 'new' }) !==
      keyNewA,
    true,
  );
});

test('version signatures distinguish same text with different team settings', () => {
  const base = baseRecord();
  const sameTextDifferentTeam = baseRecord({
    writerId: 'w-2',
    lead: 'codex',
    review: true,
    reviewer: 'claude',
    updatedAt: 2000,
    revision: 3,
  });
  const sameContentOtherWriter = baseRecord({
    writerId: 'w-3',
    selectionStart: 0,
    selectionEnd: 0,
    updatedAt: 500,
    revision: 1,
  });
  assert.notEqual(
    store.draftContentSignature(base),
    store.draftContentSignature(sameTextDifferentTeam),
  );
  assert.equal(
    store.draftContentSignature(base),
    store.draftContentSignature(sameContentOtherWriter),
    'selection-only differences do not create a separate conflict',
  );
  const groups = store.groupDraftVersions([base, sameTextDifferentTeam, sameContentOtherWriter]);
  assert.equal(groups.length, 2);
  const teamGroup = groups.find((group) => group.record.lead === 'codex');
  assert.ok(teamGroup);
  assert.equal(teamGroup.record.writerId, 'w-2');
  const baseGroup = groups.find((group) => group.record.lead === 'claude');
  assert.deepEqual(plain(baseGroup.writers).sort(), ['w-1', 'w-3']);
  // Invalid records and target tampering are rejected.
  assert.equal(store.sanitizeStoredRecord(baseRecord({ schemaVersion: 99 })), null);
  assert.equal(
    store.sanitizeStoredRecord(baseRecord({ targetKey: '["1","inst-1","C:/other","new"]' })),
    null,
  );
  assert.equal(store.sanitizeStoredRecord(baseRecord({ writerId: '' })), null);
  assert.equal(store.groupDraftVersions([base, { schemaVersion: 1 }]).length, 1);
});

test('controller shows saved only after the durable transaction commits', async () => {
  const putStarted = deferred();
  const gate = deferred();
  const backend = memoryBackend({
    gatedPut: () => {
      putStarted.resolve();
      return gate.promise;
    },
  });
  const scheduler = makeScheduler();
  const statuses = [];
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    scheduler,
    debounceMs: 150,
    onStatus: (event) => statuses.push(event.status),
  });
  const record = store.sanitizeStoredRecord(baseRecord());
  const pending = controller.schedule(record);
  assert.deepEqual(statuses, ['saving']);
  assert.equal(scheduler.pending(), 1, 'write is debounced');
  assert.equal(backend.state.puts.length, 0);
  scheduler.runAll();
  await putStarted.promise;
  assert.equal(controller._state().failed.size, 0);
  assert.equal(backend.state.puts.length, 1);
  assert.ok(!statuses.includes('saved'), 'not saved while transaction is pending');
  gate.resolve();
  const result = await pending;
  assert.equal(result.ok, true);
  assert.equal(statuses.at(-1), 'saved');
  assert.equal(backend.state.rows.size, 1);
  assert.equal(backend.state.rows.values().next().value.text, 'hello');
});

test('failed writes keep memory and expose retry that succeeds later', async () => {
  let fail = true;
  const backend = memoryBackend({ failPut: () => fail });
  const statuses = [];
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    debounceMs: 0,
    onStatus: (event) => statuses.push(event),
  });
  const record = store.sanitizeStoredRecord(baseRecord());
  const result = await controller.schedule(record, { immediate: true });
  assert.equal(result.ok, false);
  assert.equal(result.status, 'error');
  assert.equal(statuses.at(-1).status, 'error');
  assert.equal(statuses.at(-1).targetKey, record.targetKey);
  assert.equal(backend.state.rows.size, 0);
  fail = false;
  const retried = await controller.retry();
  assert.equal(retried[0].ok, true);
  assert.equal(backend.state.rows.size, 1);
  assert.equal(statuses.at(-1).status, 'saved');
});

test('out-of-order completions never overwrite a newer revision or emit a stale saved state', async () => {
  const gates = { 1: deferred(), 2: deferred() };
  const backend = memoryBackend({ gatedPut: (record) => gates[record.revision]?.promise });
  const statuses = [];
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    debounceMs: 0,
    onStatus: (event) => statuses.push({ status: event.status, revision: event.revision }),
  });
  const first = controller.schedule(store.sanitizeStoredRecord(baseRecord({ revision: 1 })), {
    immediate: true,
  });
  const second = controller.schedule(
    store.sanitizeStoredRecord(baseRecord({ revision: 2, text: 'newer' })),
    { immediate: true },
  );
  const stale = controller.schedule(store.sanitizeStoredRecord(baseRecord({ revision: 1 })), {
    immediate: true,
  });
  assert.equal((await stale).status, 'superseded');
  gates[1].resolve();
  await first;
  assert.equal(
    statuses.some((event) => event.status === 'saved' && event.revision === 1),
    false,
    'stale revision 1 must not report saved while revision 2 is pending',
  );
  gates[2].resolve();
  const result = await second;
  assert.equal(result.ok, true);
  assert.equal(statuses.at(-1).status, 'saved');
  assert.equal(statuses.at(-1).revision, 2);
  assert.equal(backend.state.rows.values().next().value.text, 'newer');
  assert.deepEqual(backend.state.puts, [1, 2], 'writes are serialized per writer');
});

test('confirmed send deletes only the submitted version and blocks queued old writes', async () => {
  const gate = deferred();
  const backend = memoryBackend({ gatedPut: (record) => (record.revision === 1 ? gate.promise : null) });
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    debounceMs: 0,
  });
  const record = store.sanitizeStoredRecord(baseRecord({ revision: 1 }));
  const saving = controller.schedule(record, { immediate: true });
  const deleting = controller.deleteVersion({
    targetKey: record.targetKey,
    writerId: 'w-1',
    revision: 1,
    reason: 'sent',
  });
  gate.resolve();
  await saving;
  const deleted = await deleting;
  assert.equal(deleted.ok, true);
  assert.equal(backend.state.rows.size, 0, 'submitted revision is removed after the save completes');

  // A queued old write for the sent revision cannot resurrect the draft.
  const resurrected = await controller.schedule(record, { immediate: true });
  assert.equal(resurrected.status, 'deleted');
  assert.equal(backend.state.rows.size, 0);

  // New content typed while the response was pending has revision 2 and stays.
  const newer = store.sanitizeStoredRecord(baseRecord({ revision: 2, text: 'typed while waiting' }));
  const secondSave = controller.schedule(newer, { immediate: true });
  const deleteOlder = controller.deleteVersion({
    targetKey: record.targetKey,
    writerId: 'w-1',
    revision: 1,
    reason: 'sent',
  });
  await Promise.all([secondSave, deleteOlder]);
  assert.equal(backend.state.rows.size, 1);
  assert.equal(backend.state.rows.values().next().value.revision, 2);
  assert.equal(backend.state.rows.values().next().value.text, 'typed while waiting');

  // Deleting an older revision never removes a newer stored one.
  await controller.deleteVersion({ targetKey: record.targetKey, writerId: 'w-1', revision: 1 });
  assert.equal(backend.state.rows.size, 1);

  // Loading waits for queued deletes and filters tombstoned revisions.
  const loaded = await (async () => {
    const remove = controller.deleteVersion({
      targetKey: record.targetKey,
      writerId: 'w-1',
      revision: 2,
      reason: 'sent',
    });
    const rowsPromise = controller.loadTarget(record.targetKey);
    await remove;
    return rowsPromise;
  })();
  assert.equal(loaded.length, 0);
  assert.equal(backend.state.rows.size, 0);
});

test('clear during an in-flight write settles waiters and leaves no stored draft', async () => {
  const putStarted = deferred();
  const gate = deferred();
  const statuses = [];
  const backend = memoryBackend({
    gatedPut: () => {
      putStarted.resolve();
      return gate.promise;
    },
  });
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    debounceMs: 0,
    onStatus: (event) => statuses.push({ status: event.status, revision: event.revision }),
  });
  const first = store.sanitizeStoredRecord(baseRecord({ revision: 1 }));
  const second = store.sanitizeStoredRecord(baseRecord({ revision: 2, text: 'queued' }));
  const saving = controller.schedule(first, { immediate: true });
  const queued = controller.schedule(second, { immediate: true });
  await putStarted.promise;
  const clearing = controller.clear();
  const afterClear = controller.schedule(
    store.sanitizeStoredRecord(baseRecord({ revision: 3, text: 'after clear' })),
    { immediate: true },
  );
  gate.resolve();
  const [savedResult, queuedResult, cleared, afterResult] = await Promise.all([
    saving,
    queued,
    clearing,
    afterClear,
  ]);
  assert.equal(savedResult.status, 'cleared');
  assert.equal(queuedResult.status, 'cleared');
  assert.equal(cleared.ok, true);
  assert.equal(afterResult.ok, true);
  assert.equal(afterResult.status, 'saved');
  assert.deepEqual(backend.state.puts, [1, 3], 'the queued pre-clear write is skipped');
  assert.equal(backend.state.clears, 1);
  assert.equal(backend.state.rows.size, 1);
  assert.equal(backend.state.rows.values().next().value.revision, 3);
  assert.equal(
    statuses.some((event) => event.status === 'saved' && event.revision < 3),
    false,
    'invalidated pre-clear writes never report saved',
  );
  assert.ok(statuses.some((event) => event.status === 'saved' && event.revision === 3));
});

test('delete during an in-flight write settles the save and does not report saved', async () => {
  const putStarted = deferred();
  const gate = deferred();
  const statuses = [];
  const backend = memoryBackend({
    gatedPut: (record) => {
      if (record.revision !== 1) return null;
      putStarted.resolve();
      return gate.promise;
    },
  });
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    debounceMs: 0,
    onStatus: (event) => statuses.push(event.status),
  });
  const record = store.sanitizeStoredRecord(baseRecord({ revision: 1 }));
  const saving = controller.schedule(record, { immediate: true });
  await putStarted.promise;
  const deleting = controller.deleteVersion({
    targetKey: record.targetKey,
    writerId: 'w-1',
    revision: 1,
    reason: 'sent',
  });
  gate.resolve();
  const [savedResult, deletedResult] = await Promise.all([saving, deleting]);
  assert.equal(savedResult.status, 'deleted');
  assert.equal(deletedResult.ok, true);
  assert.equal(backend.state.rows.size, 0);
  assert.equal(statuses.includes('saved'), false);
});

test('multiple windows keep independent versions and loading filters foreign records', async () => {
  const backend = memoryBackend();
  const target = baseRecord().targetKey;
  const first = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-a',
    debounceMs: 0,
  });
  const second = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-b',
    debounceMs: 0,
  });
  await first.schedule(store.sanitizeStoredRecord(baseRecord({ writerId: 'w-a', text: 'window A' })), {
    immediate: true,
  });
  await second.schedule(
    store.sanitizeStoredRecord(
      baseRecord({ writerId: 'w-b', text: 'window B', lead: 'codex', updatedAt: 2000 }),
    ),
    { immediate: true },
  );
  // Wrong instance and wrong project rows are stored but must not load.
  backend.state.rows.set('foreign-instance', baseRecord({ id: 'foreign-instance', instanceId: 'inst-9' }));
  backend.state.rows.set('foreign-project', baseRecord({ id: 'foreign-project', project: 'C:/other' }));
  const loaded = await first.loadTarget(target);
  assert.equal(loaded.length, 2);
  const versions = store.groupDraftVersions(loaded);
  assert.equal(versions.length, 2);
  assert.deepEqual(plain(versions.map((entry) => entry.record.text)).sort(), ['window A', 'window B']);
  // Same text with different settings also conflicts.
  await second.schedule(
    store.sanitizeStoredRecord(
      baseRecord({ writerId: 'w-b', text: 'window A', suite: 'node', updatedAt: 3000 }),
    ),
    { immediate: true },
  );
  const conflicted = store.groupDraftVersions(await first.loadTarget(target));
  assert.equal(conflicted.length, 2);
  assert.ok(conflicted.some((entry) => entry.record.suite === 'node'));
});

test('disabling local saving keeps writes in memory, clearing removes stored drafts and cancels timers', async () => {
  const backend = memoryBackend();
  const scheduler = makeScheduler();
  const statuses = [];
  const controller = store.createDraftController({
    backend,
    instanceId: 'inst-1',
    writerId: 'w-1',
    scheduler,
    debounceMs: 200,
    onStatus: (event) => statuses.push(event.status),
  });
  const record = store.sanitizeStoredRecord(baseRecord());
  controller.setEnabled(false);
  const skipped = await controller.schedule(record);
  assert.equal(skipped.status, 'disabled');
  assert.equal(backend.state.puts.length, 0);
  assert.equal((await controller.loadTarget(record.targetKey)).length, 0);
  assert.equal(statuses.at(-1), 'disabled');

  controller.setEnabled(true);
  await controller.schedule(record, { immediate: true });
  assert.equal(backend.state.rows.size, 1);
  assert.equal(statuses.at(-1), 'saved');

  // Pending debounce is dropped when disabled.
  const pending = controller.schedule(store.sanitizeStoredRecord(baseRecord({ revision: 2 })));
  controller.setEnabled(false);
  assert.equal(scheduler.runAll(), 0);
  const disabledResult = await pending;
  assert.equal(disabledResult.status, 'disabled');
  assert.equal(backend.state.rows.size, 1);
  controller.setEnabled(true);

  // Clear cancels queued writes and empties the store.
  controller.schedule(store.sanitizeStoredRecord(baseRecord({ revision: 3 })));
  const cleared = await controller.clear();
  assert.equal(cleared.ok, true);
  assert.equal(scheduler.pending(), 0);
  assert.equal(backend.state.rows.size, 0);
  assert.equal(backend.state.clears, 1);
  assert.ok(statuses.includes('cleared'));
  // A later revision can still be saved after clear.
  await controller.schedule(store.sanitizeStoredRecord(baseRecord({ revision: 4 })), {
    immediate: true,
  });
  assert.equal(backend.state.rows.size, 1);
});

// --- Fake IndexedDB for the real backend adapter ---------------------------

function createFakeIndexedDB({ failPut = null } = {}) {
  const databases = new Map();
  const state = { puts: 0, deletes: 0, clears: 0, failPut };
  function clone(value) {
    return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
  }
  function makeDb(name) {
    const data = new Map();
    const db = {
      data,
      closed: false,
      objectStoreNames: {
        contains: (storeName) => storeName === store.name && store.created,
      },
      createObjectStore(storeName, options) {
        store.created = true;
        store.keyPath = options?.keyPath;
        return store;
      },
      transaction(storeName, mode) {
        const tx = {
          error: null,
          oncomplete: null,
          onerror: null,
          onabort: null,
          _pending: 0,
          _failed: false,
          _notified: false,
          _started: false,
        };
        const finish = () => {
          if (!tx._started || tx._notified) return;
          if (tx._failed) {
            if (tx._pending === 0) {
              tx._notified = true;
              tx.onerror?.();
            }
            return;
          }
          if (tx._pending === 0) {
            tx._notified = true;
            tx.oncomplete?.();
          }
        };
        const track = (promise) => {
          tx._pending += 1;
          Promise.resolve()
            .then(() => promise)
            .then(
              () => {
                tx._pending -= 1;
                finish();
              },
              (error) => {
                tx.error = error;
                tx._failed = true;
                tx._pending -= 1;
                finish();
              },
            );
        };
        tx.objectStore = () => ({
          getAll() {
            const request = {};
            let rows;
            track(
              Promise.resolve().then(() => {
                rows = [...data.values()].map(clone);
              }).then(
                () =>
                  new Promise((resolve) => {
                    queueMicrotask(() => {
                      request.result = rows;
                      request.onsuccess?.();
                      resolve();
                    });
                  }),
              ),
            );
            return request;
          },
          put(value) {
            const request = {};
            state.puts += 1;
            track(
              Promise.resolve().then(async () => {
                if (state.failPut && state.failPut(value))
                  throw new Error('quota exceeded');
                data.set(value.id, clone(value));
              }).catch((error) => {
                request.error = error;
                throw error;
              }),
            );
            return request;
          },
          get(key) {
            const request = {};
            track(
              Promise.resolve()
                .then(() => {
                  request.result = data.has(key) ? clone(data.get(key)) : undefined;
                })
                .then(
                  () =>
                    new Promise((resolve) => {
                      queueMicrotask(() => {
                        request.onsuccess?.();
                        resolve();
                      });
                    }),
                ),
            );
            return request;
          },
          delete(key) {
            state.deletes += 1;
            track(Promise.resolve().then(() => data.delete(key)));
          },
          clear() {
            state.clears += 1;
            track(Promise.resolve().then(() => data.clear()));
          },
        });
        queueMicrotask(() => {
          tx._started = true;
          finish();
        });
        return tx;
      },
    };
    const store = { name: 'drafts', created: false, keyPath: 'id' };
    return db;
  }
  return {
    state,
    open(name) {
      const request = {};
      queueMicrotask(() => {
        let entry = databases.get(name);
        if (!entry) {
          const db = makeDb(name);
          entry = { db, version: 1 };
          databases.set(name, entry);
          request.result = db;
          request.transaction = { objectStore: () => db.transaction('drafts', 'versionchange') };
          request.onupgradeneeded?.();
          request.onsuccess?.();
        } else {
          request.result = entry.db;
          request.onsuccess?.();
        }
      });
      return request;
    },
  };
}

test('IndexedDB backend persists, preserves newer revisions on delete and clears', async () => {
  const idb = createFakeIndexedDB();
  const backend = store.createIndexedDbBackend({ indexedDB: idb });
  assert.equal(backend.supported, true);
  const record = store.sanitizeStoredRecord(baseRecord({ revision: 2 }));
  await backend.put(record);
  const loaded = await backend.loadTarget(record.targetKey);
  assert.equal(loaded.length, 1);
  assert.equal(loaded[0].text, 'hello');
  // Older delete does not remove revision 2.
  assert.equal(await backend.deleteIfNotNewer(record.id, 1), false);
  assert.equal((await backend.loadTarget(record.targetKey)).length, 1);
  assert.equal(await backend.deleteIfNotNewer(record.id, 2), true);
  assert.equal((await backend.loadTarget(record.targetKey)).length, 0);
  await backend.put(record);
  await backend.clear();
  assert.equal((await backend.loadTarget(record.targetKey)).length, 0);

  idb.state.failPut = () => true;
  await assert.rejects(() => backend.put(record), /quota exceeded/);
  const unsupported = store.createIndexedDbBackend({ indexedDB: null });
  assert.equal(unsupported.supported, false);
  await assert.rejects(() => unsupported.loadTarget(record.targetKey), /unavailable/);
});

test('draft stylesheet and storage module expose the planned UI hooks', () => {
  const css = read('web', 'drafts.css');
  for (const marker of [
    '.draftPanel',
    '.draftStatus',
    '.draftRecovery',
    '.draftVersionPreview',
    'white-space: pre-wrap',
    '.draftDisclosure',
    '.draftNotice',
    '@media (max-width: 560px)',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
  const storageSource = read('web', 'draft-store.js');
  for (const marker of [
    'IndexedDB',
    'deleteIfNotNewer',
    'draftContentSignature',
    'draftFullSignature',
    'groupDraftVersions',
    'instance_id',
  ]) {
    assert.ok(storageSource.includes(marker), marker);
  }
});
