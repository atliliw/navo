const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { traceChainRows } = require('../web/trace-chain.js');

const loaderSource = fs.readFileSync(path.join(__dirname, '..', 'web', 'trace-loader.js'), 'utf8');

const WORKSPACE = 'C:/repo';
const OTHER_WORKSPACE = 'C:/other';
const CANDIDATE = 'cand-1';

function row(id, overrides = {}) {
  return {
    id,
    workspace: WORKSPACE,
    candidate_id: CANDIDATE,
    parent_id: null,
    purpose: null,
    status: 'completed',
    created_at_ms: 1,
    updated_at_ms: 1,
    ...overrides,
  };
}

function record(id, workspace, overrides = {}) {
  return {
    id,
    workspace,
    status: 'completed',
    output: 'output ' + id,
    ...overrides,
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

function createLoader({ workspace = WORKSPACE, handler, traceRows = traceChainRows } = {}) {
  let activeHandler =
    handler ||
    (() => {
      throw new Error('unexpected api call');
    });
  const sandbox = {
    console,
    Promise,
    Map,
    Set,
    Array,
    Object,
    Number,
    String,
    Boolean,
    Error,
    encodeURIComponent,
    traceChainRows: traceRows,
    config: { workspace },
    api: (request) => activeHandler(request),
    t: (key) => key,
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(loaderSource, context, { filename: 'trace-loader.js' });
  const run = (expression) => vm.runInContext(expression, context);
  return {
    context,
    setHandler(next) {
      activeHandler = next;
    },
    plan(options) {
      return run('traceLoaderPlan')(options);
    },
    fetchMissing(targetWorkspace, rows) {
      return run('traceLoaderFetchMissing')(targetWorkspace, rows);
    },
    inspect(expression) {
      return run(expression);
    },
  };
}

function idsOf(items) {
  return Array.from(items, (item) => String(item && typeof item === 'object' ? item.id : item));
}

function decodeSession(request) {
  return decodeURIComponent(String(request).slice('sessions/'.length));
}

test('traceLoaderPlan uses traceChainRows for the selected branch only', () => {
  const calls = [];
  const spyTraceRows = (scoped, focusId) => {
    calls.push({ scoped: idsOf(scoped), focusId });
    // Delegate to the real traceChainRows implementation.
    return traceChainRows(scoped, focusId);
  };
  const loader = createLoader({ traceRows: spyTraceRows });
  const rows = [
    row('repair-new', {
      parent_id: 'diag-new',
      purpose: 'repair',
      status: 'running',
      created_at_ms: 350,
    }),
    row('diag-old', { parent_id: 'root', purpose: 'diagnose', created_at_ms: 200 }),
    row('ordinary', {
      parent_id: 'root',
      candidate_id: CANDIDATE,
      purpose: null,
      created_at_ms: 400,
    }),
    row('other-workspace', {
      parent_id: 'diag-new',
      purpose: 'diagnose',
      workspace: OTHER_WORKSPACE,
      created_at_ms: 900,
    }),
    row('root', { created_at_ms: 100 }),
    row('repair-old', { parent_id: 'diag-old', purpose: 'repair', created_at_ms: 250 }),
    row('diag-new', { parent_id: 'root', purpose: 'diagnose', created_at_ms: 300 }),
    row('other-candidate', {
      parent_id: 'diag-new',
      purpose: 'diagnose',
      candidate_id: 'cand-2',
      created_at_ms: 950,
    }),
  ];

  const rootPlan = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  assert.deepEqual(idsOf(rootPlan.chainRows), ['root', 'diag-new', 'repair-new']);
  assert.deepEqual(idsOf(rootPlan.chainIds), ['root', 'diag-new', 'repair-new']);
  assert.deepEqual(idsOf(rootPlan.missing), ['root', 'diag-new', 'repair-new']);
  assert.equal(rootPlan.activeLeafId, 'repair-new');
  assert.deepEqual(
    Array.from(rootPlan.chainRows, (item) => item.created_at_ms),
    [100, 300, 350],
  );
  assert.equal(idsOf(rootPlan.chainRows).includes('ordinary'), false);
  assert.equal(idsOf(rootPlan.chainRows).includes('diag-old'), false);
  assert.equal(idsOf(rootPlan.chainRows).includes('repair-old'), false);
  assert.equal(idsOf(rootPlan.chainRows).includes('other-workspace'), false);
  assert.equal(idsOf(rootPlan.chainRows).includes('other-candidate'), false);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].focusId, 'root');
  assert.equal(calls[0].scoped.includes('other-workspace'), false);

  // Selecting an older branch keeps that branch pinned instead of jumping to
  // the newer sibling branch.
  const oldPlan = loader.plan({ workspace: WORKSPACE, rows, focusId: 'diag-old' });
  assert.deepEqual(idsOf(oldPlan.chainRows), ['root', 'diag-old', 'repair-old']);
  assert.deepEqual(idsOf(oldPlan.missing), ['root', 'diag-old', 'repair-old']);
  assert.equal(oldPlan.activeLeafId, '');
  assert.equal(calls.length, 2);

  // Ordinary followups never pull in their parent or candidate siblings.
  const ordinaryPlan = loader.plan({ workspace: WORKSPACE, rows, focusId: 'ordinary' });
  assert.deepEqual(idsOf(ordinaryPlan.chainRows), ['ordinary']);
  assert.deepEqual(idsOf(ordinaryPlan.missing), ['ordinary']);

  // A row from another workspace is never selected or loaded.
  const otherPlan = loader.plan({ workspace: WORKSPACE, rows, focusId: 'other-workspace' });
  assert.deepEqual(idsOf(otherPlan.chainRows), []);
  assert.deepEqual(idsOf(otherPlan.missing), []);
  assert.equal(otherPlan.ready, false);
  assert.equal(calls.length, 4);
});

test('finished sessions stay cached and stale refresh is deduplicated while pending', async () => {
  const loader = createLoader();
  const calls = [];
  loader.setHandler(async (request) => {
    const id = decodeSession(request);
    calls.push(id);
    return record(id, WORKSPACE, { status: 'completed', output: 'old ' + id });
  });
  let rows = [row('root', { status: 'completed' })];

  const first = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  assert.deepEqual(idsOf(first.missing), ['root']);
  const firstFetch = await loader.fetchMissing(WORKSPACE, first.missing);
  assert.equal(firstFetch.failed, null);
  assert.equal(calls.length, 1);

  const cached = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  assert.equal(cached.ready, true);
  assert.deepEqual(idsOf(cached.missing), []);
  assert.equal(cached.records.size, 1);
  assert.equal(cached.records.get('root').output, 'old root');
  assert.equal(calls.length, 1);

  // A summary status change invalidates even a cached terminal record.
  rows = [row('root', { status: 'failed', updated_at_ms: 2 })];
  const refresh = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  assert.deepEqual(idsOf(refresh.missing), ['root']);
  assert.equal(refresh.records.get('root').status, 'completed');

  const pending = deferred();
  loader.setHandler((request) => {
    calls.push(decodeSession(request));
    return pending.promise;
  });
  const fetchPromise = loader.fetchMissing(WORKSPACE, refresh.missing);
  const whilePending = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  // The stale record stays visible while the refresh is still listed as needed.
  assert.deepEqual(idsOf(whilePending.missing), ['root']);
  assert.equal(whilePending.ready, true);
  assert.equal(whilePending.records.get('root').output, 'old root');
  const attachedPromise = loader.fetchMissing(WORKSPACE, whilePending.missing);
  assert.equal(calls.length, 2, 'in-flight refresh is deduplicated');

  pending.resolve(record('root', WORKSPACE, { status: 'failed', output: 'fresh root' }));
  const [refreshed, attached] = await Promise.all([fetchPromise, attachedPromise]);
  assert.equal(refreshed.failed, null);
  assert.equal(attached.failed, null);
  assert.equal(attached.records.get('root').output, 'fresh root');
  const after = loader.plan({ workspace: WORKSPACE, rows, focusId: 'root' });
  assert.equal(after.ready, true);
  assert.deepEqual(idsOf(after.missing), []);
  assert.equal(after.records.get('root').output, 'fresh root');
  assert.equal(after.records.get('root').status, 'failed');
  assert.equal(calls.length, 2);
});

test('workspace switches and late responses never leak cached records', async () => {
  const loader = createLoader();
  let mode = 'a';
  const late = deferred();
  const calls = [];
  loader.setHandler((request) => {
    const id = decodeSession(request);
    calls.push(mode + ':' + id);
    if (mode === 'a') return Promise.resolve(record(id, WORKSPACE, { output: 'a ' + id }));
    if (mode === 'wrong') {
      return Promise.resolve(record(id, WORKSPACE, { output: 'wrong workspace' }));
    }
    if (mode === 'b') {
      return Promise.resolve(record(id, OTHER_WORKSPACE, { output: 'b ' + id }));
    }
    if (mode === 'late') return late.promise;
    return Promise.resolve(record(id, OTHER_WORKSPACE));
  });
  const rowsA = [row('a1', { workspace: WORKSPACE })];
  const rowsB = [row('b1', { workspace: OTHER_WORKSPACE })];

  const planA = loader.plan({ workspace: WORKSPACE, rows: rowsA, focusId: 'a1' });
  await loader.fetchMissing(WORKSPACE, planA.missing);
  const readyA = loader.plan({ workspace: WORKSPACE, rows: rowsA, focusId: 'a1' });
  assert.equal(readyA.ready, true);
  assert.equal(Array.from(readyA.records.keys()).join(','), 'a1');
  assert.equal(readyA.records.get('a1').output, 'a a1');

  // Switching workspace clears records from the previous workspace.
  mode = 'wrong';
  const planB = loader.plan({ workspace: OTHER_WORKSPACE, rows: rowsB, focusId: 'b1' });
  assert.deepEqual(idsOf(planB.missing), ['b1']);
  assert.equal(planB.records.size, 0);
  await loader.fetchMissing(OTHER_WORKSPACE, planB.missing);
  // A record stamped for another workspace is rejected by the cache.
  const afterWrong = loader.plan({
    workspace: OTHER_WORKSPACE,
    rows: rowsB,
    focusId: 'b1',
  });
  assert.equal(afterWrong.ready, false);
  assert.deepEqual(idsOf(afterWrong.missing), ['b1']);
  assert.equal(afterWrong.records.size, 0);

  mode = 'b';
  const retryB = loader.plan({ workspace: OTHER_WORKSPACE, rows: rowsB, focusId: 'b1' });
  await loader.fetchMissing(OTHER_WORKSPACE, retryB.missing);
  const readyB = loader.plan({ workspace: OTHER_WORKSPACE, rows: rowsB, focusId: 'b1' });
  assert.equal(readyB.ready, true);
  assert.equal(Array.from(readyB.records.keys()).join(','), 'b1');
  assert.equal(readyB.records.get('b1').workspace, OTHER_WORKSPACE);

  // Leave workspace A with an in-flight request, switch away and back before
  // it resolves. The late response must still be discarded by generation.
  mode = 'late';
  const planA2 = loader.plan({ workspace: WORKSPACE, rows: rowsA, focusId: 'a1' });
  assert.deepEqual(idsOf(planA2.missing), ['a1']);
  const staleFetch = loader.fetchMissing(WORKSPACE, planA2.missing);
  loader.plan({ workspace: OTHER_WORKSPACE, rows: rowsB, focusId: 'b1' });
  loader.plan({ workspace: WORKSPACE, rows: rowsA, focusId: 'a1' });
  late.resolve(record('a1', WORKSPACE, { output: 'late a1' }));
  await staleFetch;
  const afterLate = loader.plan({ workspace: WORKSPACE, rows: rowsA, focusId: 'a1' });
  assert.equal(afterLate.records.size, 0);
  assert.deepEqual(idsOf(afterLate.missing), ['a1']);
  assert.equal(afterLate.ready, false);
});

test('long chains load completely with bounded workers and stay cached', async () => {
  const loader = createLoader();
  const count = 60;
  const rows = [];
  for (let index = 0; index < count; index += 1) {
    rows.push(
      row('s' + index, {
        parent_id: index === 0 ? null : 's' + (index - 1),
        purpose: index === 0 ? null : index % 2 === 1 ? 'diagnose' : 'repair',
        created_at_ms: 100 + index,
        updated_at_ms: 100 + index,
      }),
    );
  }
  const expected = rows.map((item) => item.id);
  let active = 0;
  let maxActive = 0;
  let calls = 0;
  loader.setHandler(async (request) => {
    const id = decodeSession(request);
    calls += 1;
    active += 1;
    maxActive = Math.max(maxActive, active);
    await new Promise((resolve) => setTimeout(resolve, 2));
    active -= 1;
    return record(id, WORKSPACE, { status: 'completed' });
  });

  const plan = loader.plan({ workspace: WORKSPACE, rows, focusId: 's0' });
  assert.deepEqual(idsOf(plan.chainRows), expected);
  assert.deepEqual(idsOf(plan.chainIds), expected);
  assert.deepEqual(idsOf(plan.missing), expected);
  assert.equal(plan.ready, false);

  const fetched = await loader.fetchMissing(WORKSPACE, plan.missing);
  assert.equal(fetched.failed, null);
  assert.equal(calls, count);
  assert.ok(maxActive <= 4, 'worker pool is bounded, saw ' + maxActive);
  assert.ok(maxActive >= 2, 'workers load in parallel, saw ' + maxActive);
  assert.equal(fetched.records.size, count);

  const ready = loader.plan({ workspace: WORKSPACE, rows, focusId: 's0' });
  assert.equal(ready.ready, true);
  assert.deepEqual(idsOf(ready.missing), []);
  assert.equal(ready.records.size, count);
  assert.equal(calls, count);
  assert.equal(loader.inspect('runTraceLoaderState.cache.size'), count);
  assert.ok(loader.inspect('runTraceLoaderState.cache.size') <= count);
});
