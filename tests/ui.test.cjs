const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const localeSource = read('web', 'locales', 'zh-CN.json');
const zhCN = JSON.parse(localeSource);
const webScripts = fs
  .readdirSync(path.join(__dirname, '..', 'web'))
  .filter((name) => name.endsWith('.js'))
  .sort();

function unescapeKey(text) {
  return text.replace(/\\'/g, "'").replace(/\\\\/g, '\\');
}

// Collect literal UI keys that reach t(): markup attributes, t()/format()
// arguments, and helper titles translated by action/head/field.
function directUiKeys() {
  const keys = new Set();
  const add = (value) => {
    // Keep leading and trailing spaces: several locale keys include them
    // (for example " tokens" and "Exit code ").
    const key = unescapeKey(value);
    // Standalone symbols such as the close glyph are not translated.
    if (!key || !/[A-Za-z]/.test(key)) return;
    keys.add(key);
  };
  for (const match of read('web', 'index.html').matchAll(/data-(?:t|label)="([^"]+)"/g))
    add(match[1]);
  for (const file of webScripts) {
    const source = read('web', file);
    for (const match of source.matchAll(/\b(?:t|format)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g))
      add(match[1]);
    for (const match of source.matchAll(/\baction\([^,]+,\s*'((?:[^'\\]|\\.)*)'\s*,/g))
      add(match[1]);
    for (const match of source.matchAll(/\bhead\([^,]+,\s*'((?:[^'\\]|\\.)*)'/g)) add(match[1]);
    for (const match of source.matchAll(/\bfield\(\s*'((?:[^'\\]|\\.)*)'\s*,/g)) add(match[1]);
  }
  return keys;
}

function assertLocalized(label, keys) {
  const missing = keys.filter((key) => typeof zhCN[key] !== 'string');
  assert.deepEqual(missing, [], label + ': missing translations');
  const untranslated = keys.filter((key) => zhCN[key] === key);
  assert.deepEqual(untranslated, [], label + ': untranslated labels');
}

test('workbench markup wires the plan, limits and patch review controls', () => {
  const html = read('web', 'index.html');
  for (const id of [
    'ordinaryWarning',
    'plan',
    'planFacts',
    'planControls',
    'planLimits',
    'limitSeconds',
    'limitCalls',
    'limitTokens',
    'isolate',
    'baselineReset',
    'planRecommendation',
    'planHandoff',
    'changesDialog',
    'changesBody',
    'changesClose',
  ])
    assert.match(html, new RegExp('id="' + id + '"'), id);
});

test('compiled assets include the review logic, preflight UI and patch dialog', () => {
  const assets = read('src', 'app', 'assets.rs');
  for (const file of [
    'review.js',
    'preflight.js',
    'changes.js',
    'changes.css',
    'delivery.js',
    'checks.js',
  ])
    assert.ok(assets.includes('web/' + file), file);
  const app = assets.indexOf('web/review.js');
  const delivery = assets.indexOf('web/delivery.js');
  const preflight = assets.indexOf('web/preflight.js');
  const changes = assets.indexOf('web/changes.js');
  assert.ok(app < delivery && delivery < preflight && preflight < changes);
});

test('Chinese locale stays valid JSON and covers key new controls', () => {
  const locale = JSON.parse(read('web', 'locales', 'zh-CN.json'));
  for (const key of [
    'Review changes',
    'Apply patch',
    'Undo patch',
    'Discard candidate',
    'Execution limits',
    'Isolated worktree',
    'Run local check',
    'Repair handoff from the previous run',
  ])
    assert.equal(typeof locale[key], 'string', key);
  assert.match(read('web', 'index.html'), /aria-label="Time limit in seconds"/);
});

test('Chinese locale covers every direct UI key in web scripts and markup', () => {
  const keys = directUiKeys();
  assert.ok(keys.size > 200, 'expected a broad key set, got ' + keys.size);
  assertLocalized('direct UI keys', [...keys]);
});

test('dynamic review, budget, handoff and phase labels are localized', () => {
  const review = require('../web/review.js');
  const keys = new Set([
    ...Object.values(review.changeStatusLabels),
    ...Object.values(review.blockedReasonKeys),
    ...Object.values(review.stopReasonKeys),
    ...Object.values(review.phaseKeys),
    ...Object.keys(review.phaseKeys).map((phase) => review.deliveryPhaseKey(phase)),
    ...['node', 'python', 'cargo'].map((suite) => review.runnerScopeKey(suite)),
    ...Object.keys(review.stopReasonKeys).map((reason) => review.budgetStopNextKey(reason)),
    ...[
      'preparing',
      'running',
      'review_ready',
      'needs_repair',
      'blocked',
      'applied',
      'reverted',
      'discarded',
      'unknown',
    ].map((status) => review.changeNextStepKey(status)),
    ...['apply', 'undo', 'discard'].map(
      (kind) => review.changeConfirm(kind, { files: [] }, 'C:/work/shop').key,
    ),
    review.handoffConfirmKey({ switchesProvider: true }),
    review.handoffConfirmKey({ switchesProvider: false }),
    ...['A', 'M', 'D', 'R100', 'C', 'T'].map((status) => review.fileStatusKey(status)),
  ]);
  for (const reason of [
    'No enabled agent CLI is available.',
    '4/5 accepted runs; median 100 ms across 5 comparable samples.',
    'Default agent is unavailable; selected codex with 2 comparable sample(s), fewer than 5 needed to rank.',
    'Default agent selected: 0 comparable sample(s), fewer than 5 needed to rank.',
  ]) {
    const model = review.recommendationReasonModel(reason);
    assert.ok(model, reason);
    keys.add(model.key);
  }
  assert.equal(review.deliveryPhaseKey('handoff'), 'Preparing handoff');
  assert.equal(review.deliveryPhaseKey('budget'), 'Checking limits');
  assert.equal(
    review.stopReasonKey('missing_usage'),
    'Usage missing; further agent calls were blocked',
  );
  assertLocalized('dynamic labels', [...keys]);
});

test('back-end recommendation reasons map to localized templates with values', () => {
  const { recommendationReasonModel, recommendationModel } = require('../web/review.js');
  const profiles = [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
  ];
  const ranked = recommendationReasonModel(
    '4/5 accepted runs; median 100 ms across 5 comparable samples.',
  );
  assert.equal(
    ranked.key,
    '{accepted}/{total} accepted runs; median {ms} ms across {samples} comparable samples.',
  );
  assert.deepEqual(ranked.values, { accepted: '4', total: '5', ms: '100', samples: '5' });
  for (const name of ['accepted', 'total', 'ms', 'samples'])
    assert.ok(zhCN[ranked.key].includes('{' + name + '}'), name);
  const fallback = recommendationReasonModel(
    'Default agent is unavailable; selected codex with 2 comparable sample(s), fewer than 5 needed to rank.',
  );
  assert.equal(fallback.values.agent, 'codex');
  assert.equal(fallback.values.samples, '2');
  assert.equal(fallback.values.min, '5');
  const model = recommendationModel(
    {
      agent: 'codex',
      reason: '3/5 accepted runs; median 90 ms across 5 comparable samples.',
      samples: 5,
    },
    profiles,
    'claude',
    { codex: true },
  );
  assert.equal(model.reasonKey, ranked.key);
  assert.equal(model.reasonValues.ms, '90');
  const unknown = recommendationReasonModel('A custom back-end reason');
  assert.equal(unknown, null);
  const custom = recommendationModel(
    { agent: 'claude', reason: 'A custom back-end reason', samples: 0 },
    profiles,
  );
  assert.equal(custom.reasonKey, '');
  assert.equal(custom.reason, 'A custom back-end reason');
});

test('delivery outcomes expose localized titles, details and next steps', () => {
  const { deliveryOutcome } = require('../web/review.js');
  const check = (overrides = {}) => ({
    passed: true,
    tests: 4,
    exit_code: 0,
    duration_ms: 1000,
    problem: null,
    diagnostic: { failed: 0, skipped: 0 },
    original: { files: 1, changed: 0, replay: false },
    ...overrides,
  });
  const delivery = { suite: 'node', repairs: 1, check_only: false };
  const baseline = { type: 'test_baseline', files: 1, digest: 'a'.repeat(64) };
  const reports = (report, phase = 'tested') => [
    baseline,
    { type: 'delivery', attempt: 1, phase, report },
  ];
  const outcomes = [
    deliveryOutcome({ task: 'chat', status: 'completed', events: [] }),
    deliveryOutcome({ delivery, status: 'completed', events: reports(check()) }, null, {
      tools: { node: false },
    }),
    deliveryOutcome({ delivery, status: 'queued', events: [] }),
    deliveryOutcome({ delivery, status: 'running', phase: 'implement', events: [] }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: [{ type: 'delivery', attempt: 1, phase: 'blocked', report: null }],
    }),
    deliveryOutcome({ delivery, status: 'failed', events: [baseline] }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: [baseline],
      budget: { stop_reason: 'max_agent_calls', calls: 1, limits: { max_agent_calls: 1 } },
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports(
        check({
          passed: false,
          tests: 2,
          exit_code: 1,
          original: { files: 1, changed: 1, replay: true },
        }),
        'replayed',
      ),
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports({
        ...check({ passed: false, tests: 0, exit_code: 0 }),
        problem: 'No successful tests detected',
        original: { files: 1, changed: 0, replay: false },
      }),
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports(check({ passed: false, tests: 3, exit_code: 1 })),
    }),
    deliveryOutcome({ delivery, status: 'cancelled', events: [baseline] }),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'applied' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'reverted' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'discarded' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'review_ready', blocked: true },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: [baseline] },
      { status: 'review_ready' },
    ),
    deliveryOutcome({
      delivery,
      status: 'completed',
      events: [
        { type: 'test_baseline', files: 0, digest: 'b'.repeat(64) },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'tested',
          report: check({ original: { files: 0, changed: 0, replay: false } }),
        },
      ],
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: reports(check({ original: { files: 1, changed: 1, replay: true } })),
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: reports(check()),
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: [
        { type: 'test_baseline', files: 0, digest: 'c'.repeat(64) },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'tested',
          report: check({ original: { files: 0, changed: 0, replay: false } }),
        },
      ],
    }),
    deliveryOutcome({ delivery, status: 'completed', events: [baseline] }),
  ];
  const keys = new Set();
  for (const outcome of outcomes) {
    assert.ok(outcome, 'outcome');
    if (outcome.kind !== 'running') keys.add(outcome.title);
    if (outcome.next) keys.add(outcome.next);
    if (outcome.detail && outcome.kind !== 'running') keys.add(outcome.detail);
  }
  const running = outcomes.find((outcome) => outcome.kind === 'running');
  assert.match(running.detail, /^Current phase: Implement$/);
  keys.add('Current phase: {phase}');
  keys.add('Preparing the run.');
  assertLocalized('delivery outcomes', [...keys]);

  const replayed = deliveryOutcome(
    {
      delivery,
      status: 'completed',
      events: reports(check({ original: { files: 1, changed: 1, replay: true } })),
    },
    null,
    { tools: { node: true } },
  );
  assert.equal(replayed.detail, 'Current tests and replayed original tests passed.');
  const unchanged = deliveryOutcome(
    { delivery, status: 'completed', events: reports(check()) },
    null,
    { tools: { node: true } },
  );
  assert.equal(
    unchanged.detail,
    'Current tests passed; protected original test files were unchanged.',
  );
  assert.doesNotMatch(unchanged.detail, /protected original tests passed/);
});

test('verified delivery summary labels parallel coding runs', () => {
  const source = read('web', 'delivery.js');
  // Parallel coding runs must not fall through to the Solo label.
  assert.match(source, /e\.type === 'parallel'\)\s*\?\s*t\('Parallel coding'\)/);
  assert.match(source, /r\.peer_review\s*\?\s*t\('Peer review'\)\s*:\s*t\('Solo'\)/);
});

test('verified delivery report renders actual repair rounds and stop reasons', () => {
  const source = read('web', 'delivery.js');
  for (const marker of [
    'renderRepairEvidence',
    'parallelTraceRepairEntries',
    'Selection reason',
    'Recheck passed',
    'Recheck failed',
    'Stop reason: {reason}',
    'No repair calls were needed.',
  ]) {
    assert.ok(source.includes(marker), marker);
  }
  const reportCall = source.indexOf('renderRepairEvidence(r, box)');
  assert.ok(reportCall > 0, 'evidence() calls the repair renderer');
  for (const key of [
    'Repairer',
    'Selection reason',
    'Failure',
    'Recheck passed',
    'Recheck failed',
    'Stop reason: {reason}',
    'Automatic repairs',
    'No repair calls were needed.',
    'Round {n}',
  ]) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});

test('locale additions keep values ASCII-escaped and keys unique', () => {
  const marker = '"Enter a positive whole number or leave this field empty."';
  const start = localeSource.indexOf(marker);
  assert.ok(start > 0, 'expected escaped locale section');
  const lines = localeSource.slice(start).split('\n');
  let checked = 0;
  for (const rawLine of lines) {
    const line = rawLine.replace(/\r$/, '');
    const match = line.match(/^\s*"(?:[^"\\]|\\.)*": "(.*?)",?$/);
    if (!match) continue;
    checked += 1;
    assert.match(match[1], /^[\x00-\x7F]*$/, line);
  }
  assert.ok(checked > 100, 'expected escaped entries, got ' + checked);
  const keys = [...localeSource.matchAll(/^\s*"((?:[^"\\]|\\.)*)"\s*:/gm)].map((match) =>
    JSON.parse('"' + match[1] + '"'),
  );
  const seen = new Set();
  const duplicates = keys.filter((key) => {
    if (seen.has(key)) return true;
    seen.add(key);
    return false;
  });
  assert.deepEqual(duplicates, []);
});

test('composer wires same-turn Codex steering and shows runner confirmation states', () => {
  const html = read('web', 'index.html');
  assert.match(html, /id="steerNotice"/);
  const app = read('web', 'app.js');
  const chat = read('web', 'chat.js');
  assert.match(app, /'\/steer'/);
  assert.match(app, /active\(current\)/);
  assert.match(app, /current\.steerable === true/);
  assert.match(chat, /r\?\.steerable === true/);
  assert.match(chat, /event\.type !== 'steer'/);
  for (const key of [
    'Steer this run',
    'This run cannot accept mid-turn instructions',
    'Sending to Navo…',
    'Accepted by Navo · waiting for runner confirmation',
    'Delivered to the running turn',
    'Rejected by the Codex runner',
    'Delivery unknown · the runner did not confirm',
    'Sending',
    'Accepted',
    'Delivered',
    'Rejected',
    'Unknown',
  ])
    assert.equal(typeof zhCN[key], 'string', key);
});

class SteerFakeElement {
  constructor(id, tag = 'div') {
    this.id = id;
    this.tagName = tag.toUpperCase();
    this.className = '';
    this.attributes = new Map();
    this.children = [];
    this.textContent = '';
    this.innerHTML = '';
    this.title = '';
    this.value = '';
    this.type = '';
    this.checked = false;
    this.disabled = false;
    this.hidden = false;
    this.readOnly = false;
    this.onclick = null;
    this.onchange = null;
    this.oninput = null;
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  addEventListener() {}

  append() {}

  appendChild() {}

  replaceChildren() {}
}

// Load the real app.js and chat.js with a minimal DOM so steering state
// transitions and stale-response guards exercise production code.
function createSteerHarness() {
  const nodes = new Map();
  const getNode = (id) => {
    if (!nodes.has(id)) nodes.set(id, new SteerFakeElement(id));
    return nodes.get(id);
  };
  const storage = () => {
    const values = new Map();
    return {
      getItem: (key) => (values.has(key) ? values.get(key) : null),
      setItem: (key, value) => values.set(key, String(value)),
      removeItem: (key) => values.delete(key),
    };
  };
  const document = {
    readyState: 'complete',
    documentElement: new SteerFakeElement('html', 'html'),
    body: new SteerFakeElement('body', 'body'),
    addEventListener() {},
    createElement: (tag) => new SteerFakeElement('', tag),
    querySelector: (selector) =>
      selector === 'article' ? getNode('article') : getNode(selector.replace(/^[.#]/, '')),
    querySelectorAll: () => [],
    getElementById: getNode,
  };
  const requests = [];
  const pending = [];
  const sandbox = {
    document,
    console,
    localStorage: storage(),
    sessionStorage: storage(),
    navigator: { language: 'en-US' },
    innerWidth: 1280,
    setTimeout: () => 0,
    clearTimeout: () => {},
    zhCN: {},
    references: [],
    renderReferences: () => {},
    checkNotice: () => {},
    sidebar: () => {},
    __draftKey: '',
    draftKey: () => sandbox.__draftKey,
    fetch: (url, init) => {
      requests.push({ url, init });
      let resolve;
      let reject;
      const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
      });
      pending.push({ promise, resolve, reject });
      return promise;
    },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(read('web', 'app.js'), context, { filename: 'web/app.js' });
  vm.runInContext(read('web', 'chat.js'), context, { filename: 'web/chat.js' });
  vm.runInContext(
    `globalThis.render = () => {};
     globalThis.__steer = {
       run: (record, text) => steerRun(record, text),
       syncNotice: (record, running) => syncSteerNotice(record, running),
       snapshot: () => ({
         epoch,
         busy,
         selected,
         currentId: current?.id || '',
         notice: steerNoticeState,
         task: task.value,
         references: references.map((ref) => ({ ...ref })),
       }),
       reset: (next) => {
         current = next.current;
         selected = next.selected;
         task.value = next.task;
         references = next.references;
         steerNoticeState = null;
       },
       setTask: (value) => {
         task.value = value;
       },
       setReferences: (value) => {
         references = value;
       },
       navigate: (next) => {
         ++epoch;
         selected = next.id;
         current = { id: next.id, status: 'running', steerable: true, events: [] };
         globalThis.__draftKey = next.id;
         task.value = next.draft;
         references = next.references;
         steerNoticeState = null;
         const box = el('steerNotice');
         box.hidden = true;
         box.textContent = '';
         box.className = 'steerNotice';
       },
     };`,
    context,
  );
  const callSteer = (record, text) => sandbox.__steer.run(record, text);
  return {
    sandbox,
    requests,
    pending,
    getNode,
    state: () => sandbox.__steer.snapshot(),
    setup({ record, task = '', references = [] }) {
      sandbox.__draftKey = record.id;
      sandbox.__steer.reset({ current: record, selected: record.id, task, references });
      const box = getNode('steerNotice');
      box.hidden = true;
      box.textContent = '';
      box.className = 'steerNotice';
      const toast = getNode('toast');
      toast.hidden = true;
      toast.textContent = '';
    },
    steer: callSteer,
    syncNotice: (record, running) => sandbox.__steer.syncNotice(record, running),
    navigate(next) {
      sandbox.__draftKey = next.id;
      sandbox.__steer.navigate(next);
    },
    setTask: (value) => sandbox.__steer.setTask(value),
    setReferences: (value) => sandbox.__steer.setReferences(value),
  };
}

function fakeResponse(status, body) {
  return {
    status,
    ok: status >= 200 && status < 300,
    statusText: status === 200 ? 'OK' : 'Conflict',
    json: async () => body,
  };
}

test('steer stays in sending state until host acknowledgment and clears its draft', async () => {
  const harness = createSteerHarness();
  const { getNode, state, steer, pending, requests } = harness;
  const record = { id: 'run-a', status: 'running', steerable: true, events: [] };
  harness.setup({ record, task: 'Focus on tests', references: [{ id: 'm1', part: 0 }] });
  let settled = false;
  const request = steer(record, 'Focus on tests').then(() => {
    settled = true;
  });
  assert.equal(requests.length, 1);
  assert.match(requests[0].url, /\/sessions\/run-a\/steer$/);
  assert.equal(settled, false);
  const during = state();
  assert.equal(during.busy, true);
  assert.equal(during.notice.status, 'sending');
  assert.equal(during.notice.id, 'run-a');
  const box = getNode('steerNotice');
  assert.equal(box.hidden, false);
  assert.equal(box.className, 'steerNotice sending');
  assert.equal(box.textContent, 'Sending to Navo…');

  pending[0].resolve(fakeResponse(200, { status: 'delivered' }));
  await request;
  const done = state();
  assert.equal(done.busy, false);
  assert.equal(done.notice.status, 'delivered');
  assert.equal(done.task, '');
  assert.equal(done.references.length, 0);
  assert.equal(box.className, 'steerNotice delivered');
  assert.equal(box.textContent, 'Delivered to the running turn');
  assert.equal(getNode('toast').hidden, false);
  assert.equal(getNode('toast').textContent, 'Codex confirmed delivery to the running turn.');
});

test('steer response after navigation leaves the new session and notice untouched', async () => {
  const harness = createSteerHarness();
  const { getNode, state, steer, pending, navigate } = harness;
  const record = { id: 'run-a', status: 'running', steerable: true, events: [] };
  harness.setup({ record, task: 'Old draft', references: [{ id: 'r1', part: 0 }] });
  const first = steer(record, 'Old draft');
  assert.equal(state().notice.status, 'sending');
  navigate({ id: 'run-b', draft: 'Fresh session draft', references: [{ id: 'keep', part: 0 }] });
  const box = getNode('steerNotice');
  const toast = getNode('toast');
  toast.hidden = true;
  toast.textContent = '';
  pending[0].resolve(fakeResponse(200, { status: 'delivered' }));
  await first;
  const after = state();
  assert.equal(after.busy, false);
  assert.equal(after.selected, 'run-b');
  assert.equal(after.currentId, 'run-b');
  assert.equal(after.notice, null);
  assert.equal(after.task, 'Fresh session draft');
  assert.deepEqual(JSON.parse(JSON.stringify(after.references)), [{ id: 'keep', part: 0 }]);
  assert.equal(box.hidden, true);
  assert.equal(box.textContent, '');
  assert.equal(toast.hidden, true);
  assert.equal(toast.textContent, '');

  const second = steer(
    { id: 'run-b', status: 'running', steerable: true, events: [] },
    'Another steer',
  );
  assert.equal(state().notice.status, 'sending');
  navigate({ id: 'run-c', draft: 'Third draft', references: [] });
  toast.hidden = true;
  toast.textContent = '';
  pending[1].resolve(fakeResponse(409, { error: 'stale steer', status: 'rejected' }));
  await second;
  const rejected = state();
  assert.equal(rejected.busy, false);
  assert.equal(rejected.currentId, 'run-c');
  assert.equal(rejected.task, 'Third draft');
  assert.equal(rejected.notice, null);
  assert.equal(box.hidden, true);
  assert.equal(toast.hidden, true);
});

test('steer completion preserves newer drafts and references in the same session', async () => {
  const harness = createSteerHarness();
  const { state, steer, pending, setTask, setReferences } = harness;
  const record = { id: 'run-a', status: 'running', steerable: true, events: [] };
  harness.setup({ record, task: 'Follow up', references: [{ id: 'a', part: 0 }] });
  const first = steer(record, 'Follow up');
  setTask('Follow up edited');
  pending[0].resolve(fakeResponse(200, { status: 'delivered' }));
  await first;
  const after = state();
  assert.equal(after.notice.status, 'delivered');
  assert.equal(after.task, 'Follow up edited');
  assert.deepEqual(JSON.parse(JSON.stringify(after.references)), [{ id: 'a', part: 0 }]);
  assert.equal(after.busy, false);

  harness.setup({ record, task: 'Same text', references: [] });
  const second = steer(record, 'Same text');
  setReferences([{ id: 'new', part: 1 }]);
  pending[1].resolve(fakeResponse(200, { status: 'unknown' }));
  await second;
  const unknown = state();
  assert.equal(unknown.notice.status, 'unknown');
  assert.equal(unknown.task, 'Same text');
  assert.deepEqual(JSON.parse(JSON.stringify(unknown.references)), [{ id: 'new', part: 1 }]);
  assert.equal(unknown.busy, false);
});

test('steer notice ignores older steer events while a new request is sending', async () => {
  const harness = createSteerHarness();
  const { getNode, state, steer, pending, syncNotice } = harness;
  const record = {
    id: 'run-a',
    status: 'running',
    steerable: true,
    events: [{ type: 'steer', text: 'Earlier', status: 'delivered' }],
  };
  harness.setup({ record, task: 'New instruction', references: [] });
  const request = steer(record, 'New instruction');
  syncNotice({ ...record, events: record.events.slice() }, true);
  const box = getNode('steerNotice');
  assert.equal(box.className, 'steerNotice sending');
  assert.equal(box.textContent, 'Sending to Navo…');

  const accepted = {
    ...record,
    events: [...record.events, { type: 'steer', text: 'New instruction', status: 'accepted' }],
  };
  syncNotice(accepted, true);
  assert.equal(box.className, 'steerNotice accepted');
  assert.equal(box.textContent, 'Accepted by Navo · waiting for runner confirmation');

  pending[0].resolve(fakeResponse(200, { status: 'delivered' }));
  await request;
  assert.equal(state().notice.status, 'delivered');
  assert.equal(state().task, '');
});

test('large diffs render complete plain text and unverified previews block apply', () => {
  const source = read('web', 'changes.js');
  assert.match(source, /pre\.textContent = diffView\.text/);
  global.diffModel = require('../web/review.js').diffModel;
  const { diffPreviewIncomplete, diffViewState } = require('../web/changes.js');
  const lines = Array.from({ length: 3001 }, (_, index) => `+line ${index}`).join('\n');
  const complete = diffViewState({ diff_truncated: false }, { diff: lines });
  assert.equal(complete.plainText, true);
  assert.equal(complete.incomplete, false);
  assert.equal(complete.diff.truncated, true);
  assert.equal(complete.diff.rows.length, 3000);
  assert.equal(complete.text, lines);
  const blocked = diffViewState({ diff_truncated: true }, { diff: '+preview' });
  assert.equal(blocked.incomplete, true);
  assert.equal(blocked.plainText, false);
  assert.equal(diffPreviewIncomplete({ files: [{ diff_truncated: true }] }), true);
  assert.equal(diffPreviewIncomplete({ diff_truncated: false, files: [] }), false);
});

test('new-task mascot embeds the photo-driven portrait pipeline in order', () => {
  const html = read('web', 'index.html');
  assert.match(html, /<button[^>]*id="heroMascot"[^>]*data-label="Pet the cat"/);
  const assets = read('src', 'app', 'assets.rs');
  assert.ok(assets.includes('web/kitten.png'), 'mascot photo is embedded');
  assert.ok(assets.includes('/assets/kitten.png'), 'mascot photo is served');
  assert.ok(!assets.includes('kitten-model.js'), 'procedural model script is removed');
  assert.ok(!assets.includes('kitten-renderer.js'), 'procedural renderer script is removed');
  const eyesIndex = assets.indexOf('web/kitten-eyes.js');
  const portraitIndex = assets.indexOf('web/kitten-portrait.js');
  const mascotIndex = assets.indexOf('web/mascot.js');
  assert.ok(eyesIndex >= 0, 'eye helper script is embedded');
  assert.ok(portraitIndex > eyesIndex, 'portrait renderer loads after eye helpers');
  assert.ok(mascotIndex > portraitIndex, 'mascot controller loads after portrait renderer');

  const mascot = read('web', 'mascot.js');
  for (const marker of [
    '/assets/kitten.png',
    'draggable="false"',
    'NavoPortrait',
    'renderPortrait',
    'NavoKittenEyes',
    'drawEyes',
    'willReadFrequently',
    'getImageData',
    'is-fallback',
    'has-3d',
    'pointerdown',
    'pointermove',
    'pointercancel',
    'keydown',
    'IntersectionObserver',
    'visibilitychange',
    'document.hidden',
    'getClientRects',
    'prefers-reduced-motion',
    'resetFollow',
    'sampleExpression',
    'slowBlink',
  ]) {
    assert.ok(mascot.includes(marker), marker);
  }
  for (const obsolete of [
    'kitten-model',
    'kitten-renderer',
    'NavoKittenModel',
    'NavoKittenRenderer',
    '<svg',
    'setInterval',
  ]) {
    assert.ok(!mascot.includes(obsolete), obsolete);
  }

  const eyes = read('web', 'kitten-eyes.js');
  for (const marker of [
    'drawEyes',
    'drawOpenEye',
    'drawLids',
    'makeFurPatch',
    'blinkAmount',
    'IMAGE_SIZE',
  ]) {
    assert.ok(eyes.includes(marker), marker);
  }
  for (const obsolete of [
    'createEyeOverlay',
    'normalizeGaze',
    'requestAnimationFrame',
    'setTimeout',
    'setInterval',
    'BLINK_MIN_MS',
  ]) {
    assert.ok(!eyes.includes(obsolete), 'redundant eye controller removed: ' + obsolete);
  }

  const css = read('web', 'composer.css');
  for (const marker of [
    '.mascotFigure',
    '.mascotCanvas',
    '.mascotFallback',
    '.has-3d',
    '.is-fallback',
    'background: transparent',
    'prefers-reduced-motion',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
});

test('mascot pointer gaze reaches both sides near the right edge and uses portrait pose limits', () => {
  const {
    POSE_LIMITS,
    POSE_MAX_ROLL,
    clampPose,
    dragToLook,
    normalizePointer,
    poseForLook,
  } = require('../web/mascot.js');
  const portrait = require('../web/kitten-portrait.js');

  assert.deepEqual({ ...POSE_LIMITS }, { yaw: 25, pitch: 14, roll: 4 });
  assert.equal(POSE_MAX_ROLL, 7);
  assert.deepEqual({ ...portrait.POSE_LIMITS }, { ...POSE_LIMITS });
  assert.equal(portrait.POSE_MAX_ROLL, POSE_MAX_ROLL);
  assert.deepEqual(portrait.normalizePose({ yaw: 99, pitch: -99, roll: 99 }), {
    yaw: 25,
    pitch: -14,
    roll: 7,
  });
  assert.deepEqual(portrait.normalizePose({ roll: 7 }), { yaw: 0, pitch: 0, roll: 7 });

  // Arrangement: a 90px mascot near the right edge of a 430px viewport.
  const rect = { left: 300, top: 200, width: 90, height: 90 };
  const center = normalizePointer(345, 245, rect, 430, 800);
  assert.ok(Math.abs(center.x) < 1e-9 && Math.abs(center.y) < 1e-9);

  // Both horizontal extremes are reachable even with the kitten at the right edge.
  assert.equal(normalizePointer(429, 245, rect, 430, 800).x, 1);
  assert.equal(normalizePointer(0, 245, rect, 430, 800).x, -1);
  assert.ok(normalizePointer(420, 245, rect, 430, 800).x > 0.85);
  assert.ok(normalizePointer(250, 245, rect, 430, 800).x < -0.25);
  // Pointer response is amplified toward the edges compared with a linear map.
  assert.ok(
    normalizePointer(400, 245, rect, 430, 800).x > 55 / 84,
    'mid-right pointer is amplified beyond linear',
  );
  assert.ok(
    normalizePointer(250, 245, rect, 430, 800).x < -95 / 345,
    'mid-left pointer is amplified beyond linear',
  );
  assert.ok(
    poseForLook(normalizePointer(420, 0, rect, 430, 800)).yaw > POSE_LIMITS.yaw * 0.85,
    'near-right pointer reaches nearly full yaw instead of stalling',
  );

  // Positive y points up toward the pointer and reaches both vertical extents.
  assert.equal(normalizePointer(345, 0, rect, 430, 800).y, 1);
  assert.equal(normalizePointer(345, 799, rect, 430, 800).y, -1);
  assert.deepEqual(
    JSON.parse(JSON.stringify(normalizePointer(99999, -99999, rect, 430, 800))),
    { x: 1, y: 1 },
  );
  assert.deepEqual(
    JSON.parse(JSON.stringify(normalizePointer(Number.NaN, undefined, rect, 430, 800))),
    { x: 0, y: 0 },
  );

  assert.deepEqual(poseForLook({ x: 1, y: 1 }), { yaw: 25, pitch: 14, roll: 4 });
  assert.deepEqual(poseForLook({ x: -1, y: -1 }), { yaw: -25, pitch: -14, roll: -4 });
  assert.deepEqual(poseForLook({ x: 5, y: -9 }), { yaw: 25, pitch: -14, roll: 4 });
  assert.deepEqual(poseForLook(null), { yaw: 0, pitch: 0, roll: 0 });
  assert.deepEqual(clampPose({ yaw: 99, pitch: -99, roll: 99 }), {
    yaw: 25,
    pitch: -14,
    roll: 7,
  });
  assert.deepEqual(dragToLook(32, -24), { x: 0.5, y: 0.5 });
  assert.deepEqual(dragToLook(-400, 400), { x: -1, y: -1 });
});

test('mascot expressions are pure, bounded, alternating and settle to neutral', () => {
  const {
    EXPRESSION_CYCLE,
    EXPRESSION_DURATIONS,
    POSE_MAX_ROLL,
    sampleExpression,
  } = require('../web/mascot.js');

  assert.deepEqual([...EXPRESSION_CYCLE], ['squint', 'curious', 'wink']);
  for (const kind of Object.keys(EXPRESSION_DURATIONS)) {
    assert.ok(
      EXPRESSION_DURATIONS[kind] >= 900 && EXPRESSION_DURATIONS[kind] <= 1400,
      `${kind} duration stays brief`,
    );
  }
  const neutralPose = { yaw: 0, pitch: 0, roll: 0 };
  const neutralEye = { blink: 0, squint: 0, winkLeft: 0, winkRight: 0, dilation: 0 };
  for (const kind of [...EXPRESSION_CYCLE, 'slowBlink', 'unknown']) {
    for (const progress of [0, 1, 1.5, -0.2, Number.NaN]) {
      const sample = sampleExpression(kind, progress);
      assert.deepEqual(sample.pose, neutralPose, `${kind} pose settles at ${progress}`);
      assert.deepEqual(sample.eye, neutralEye, `${kind} eyes settle at ${progress}`);
    }
  }

  const squint = sampleExpression('squint', 0.35);
  assert.ok(squint.eye.squint > 0.9, 'both eyes visibly squint');
  assert.equal(squint.eye.winkLeft, 0);
  assert.equal(squint.eye.winkRight, 0);
  assert.equal(squint.eye.dilation, 0);
  assert.ok(squint.pose.pitch < -2 && squint.pose.pitch >= -4, 'small downward nod');

  const curiousRight = sampleExpression('curious', 0.35, { side: 1 });
  const curiousLeft = sampleExpression('curious', 0.35, { side: -1 });
  assert.ok(Math.abs(curiousRight.pose.roll) <= POSE_MAX_ROLL);
  assert.ok(Math.abs(curiousRight.pose.roll) > POSE_MAX_ROLL * 0.95);
  assert.ok(curiousLeft.pose.roll < -POSE_MAX_ROLL * 0.95);
  assert.ok(curiousRight.pose.roll > 0);
  assert.ok(curiousRight.eye.dilation > 0.5 && curiousRight.eye.dilation <= 0.75);
  assert.equal(curiousRight.eye.winkLeft, 0);
  assert.equal(curiousRight.eye.winkRight, 0);

  const winkRight = sampleExpression('wink', 0.35, { eyeSide: 'right' });
  const winkLeft = sampleExpression('wink', 0.35, { eyeSide: 'left' });
  assert.ok(winkRight.eye.winkRight > 0.9 && winkRight.eye.winkLeft === 0);
  assert.ok(winkLeft.eye.winkLeft > 0.9 && winkLeft.eye.winkRight === 0);
  assert.ok(winkRight.pose.roll > 0 && winkLeft.pose.roll < 0, 'wink tilts toward each eye');

  const slowBlink = sampleExpression('slowBlink', 0.5);
  assert.ok(slowBlink.eye.blink > 0.99);
  const earlySlow = sampleExpression('slowBlink', 0.25).eye.blink;
  assert.ok(earlySlow > 0 && earlySlow < 0.99, 'slow blink eases shut instead of snapping');
  assert.ok(
    sampleExpression('curious', 0.05).eye.dilation < curiousRight.eye.dilation,
    'expression eases in smoothly',
  );
});

test('kitten eye helpers synchronously bake the photo and dynamic lids into the texture', () => {
  const eyes = require('../web/kitten-eyes.js');
  assert.equal(eyes.IMAGE_SIZE, 1254);
  assert.deepEqual(JSON.parse(JSON.stringify(eyes.EYES)), [
    { id: 'left', cx: 517, cy: 627, rx: 84, ry: 59, rotation: -18 },
    { id: 'right', cx: 858, cy: 512, rx: 72, ry: 59, rotation: -18 },
  ]);
  assert.ok(eyes.GAZE_RANGE.x > 0 && eyes.GAZE_RANGE.y > 0);
  assert.equal(eyes.blinkAmount(0), 0);
  assert.equal(eyes.blinkAmount(0.38), 1);
  assert.equal(eyes.blinkAmount(1), 0);
  assert.ok(eyes.blinkAmount(0.15) > 0 && eyes.blinkAmount(0.15) < 1);
  assert.deepEqual(eyes.gazeOffset({ x: 1, y: -1 }), {
    x: eyes.GAZE_RANGE.x,
    y: -eyes.GAZE_RANGE.y,
  });

  function makeContext(width, height) {
    const calls = [];
    const record = (name) => (...args) => calls.push([name, ...args]);
    const context = {
      canvas: { width, height },
      save: record('save'),
      restore: record('restore'),
      setTransform: record('setTransform'),
      clearRect: record('clearRect'),
      drawImage: record('drawImage'),
      translate: record('translate'),
      rotate: record('rotate'),
      beginPath: record('beginPath'),
      ellipse: record('ellipse'),
      clip: record('clip'),
      fillRect: record('fillRect'),
      arc: record('arc'),
      fill: record('fill'),
      stroke: record('stroke'),
      moveTo: record('moveTo'),
      lineTo: record('lineTo'),
      quadraticCurveTo: record('quadraticCurveTo'),
      closePath: record('closePath'),
      createRadialGradient: () => ({ addColorStop() {} }),
      createLinearGradient: () => ({ addColorStop() {} }),
    };
    return { context, calls };
  }

  const image = { width: 1254, height: 1254 };
  const furPatches = [
    { canvas: { id: 'fur-left' }, width: 228, height: 178 },
    { canvas: { id: 'fur-right' }, width: 204, height: 178 },
  ];
  const open = makeContext(384, 384);
  assert.equal(
    eyes.drawEyes(open.context, image, { gaze: { x: 0, y: 0 }, blink: 0, furPatches }),
    true,
  );
  assert.deepEqual(open.calls[0], ['save']);
  assert.deepEqual(open.calls[1], ['setTransform', 1, 0, 0, 1, 0, 0]);
  assert.deepEqual(open.calls[2], ['clearRect', 0, 0, 384, 384]);
  assert.deepEqual(open.calls[3], ['drawImage', image, 0, 0, 384, 384]);
  const scale = 384 / 1254;
  assert.ok(
    open.calls.some(
      (call) =>
        call[0] === 'setTransform' &&
        Math.abs(call[1] - scale) < 1e-12 &&
        call[2] === 0 &&
        call[3] === 0 &&
        Math.abs(call[4] - scale) < 1e-12,
    ),
    'eye geometry is scaled from the 1254 coordinate space',
  );
  assert.ok(open.calls.filter((call) => call[0] === 'clip').length >= 2);
  assert.equal(open.calls.some((call) => call[0] === 'quadraticCurveTo'), false);
  assert.equal(open.calls.filter((call) => call[0] === 'drawImage').length, 1);

  const closed = makeContext(384, 384);
  assert.equal(
    eyes.drawEyes(closed.context, image, { gaze: { x: 1, y: 0 }, blink: 1, furPatches }),
    true,
  );
  assert.ok(closed.calls.some((call) => call[0] === 'quadraticCurveTo'), 'lids close over eyes');
  const closedDraws = closed.calls.filter((call) => call[0] === 'drawImage');
  assert.ok(closedDraws.length >= 5, 'photo plus fur-textured lids are drawn');
  assert.ok(closedDraws.some((call) => call[1] === furPatches[0].canvas));
  assert.equal(eyes.drawEyes(open.context, null, {}), false);

  // Expressions reuse the fur-textured lids: squint lowers both eyes, a wink
  // closes only one eye, and curious dilation enlarges the pupil.
  const translateCount = (recording, x, y) =>
    recording.calls.filter((call) => call[0] === 'translate' && call[1] === x && call[2] === y)
      .length;
  const squint = makeContext(384, 384);
  assert.equal(
    eyes.drawEyes(squint.context, image, { gaze: { x: 0, y: 0 }, blink: 0, squint: 1, furPatches }),
    true,
  );
  assert.equal(translateCount(squint, 517, 627), 2, 'left eye draws open + squint lids');
  assert.equal(translateCount(squint, 858, 512), 2, 'right eye draws open + squint lids');
  assert.ok(squint.calls.filter((call) => call[0] === 'quadraticCurveTo').length >= 4);

  const wink = makeContext(384, 384);
  assert.equal(
    eyes.drawEyes(wink.context, image, {
      gaze: { x: 0, y: 0 },
      blink: 0,
      winkRight: 1,
      furPatches,
    }),
    true,
  );
  assert.equal(translateCount(wink, 517, 627), 1, 'left eye stays open during a right wink');
  assert.equal(translateCount(wink, 858, 512), 2, 'right eye gets closing lids');
  assert.ok(
    wink.calls.filter((call) => call[0] === 'quadraticCurveTo').length <
      squint.calls.filter((call) => call[0] === 'quadraticCurveTo').length,
    'a wink closes less than a both-eyes squint',
  );

  function pupilArea(dilation) {
    const recording = makeContext(384, 384);
    eyes.drawOpenEye(recording.context, eyes.EYES[0], { x: 0, y: 0 }, furPatches[0], 0, dilation);
    const ellipses = recording.calls.filter((call) => call[0] === 'ellipse');
    // First ellipse clips the eye opening; second is the pupil.
    return ellipses[1][3] * ellipses[1][4];
  }
  assert.ok(pupilArea(1) > pupilArea(0) * 1.25, 'dilated pupils are visibly larger');

  const hadDocument = Object.prototype.hasOwnProperty.call(global, 'document');
  const previousDocument = global.document;
  let sampled = null;
  global.document = {
    createElement(tag) {
      assert.equal(tag, 'canvas');
      return {
        width: 0,
        height: 0,
        getContext(type) {
          assert.equal(type, '2d');
          return {
            drawImage(...args) {
              sampled = args;
            },
          };
        },
      };
    },
  };
  try {
    const patch = eyes.makeFurPatch(image, eyes.EYES[0]);
    assert.ok(patch);
    assert.equal(patch.width, 228);
    assert.equal(patch.height, 178);
    assert.deepEqual(sampled, [image, 403, 382, 228, 178, 0, 0, 228, 178]);
  } finally {
    if (hadDocument) global.document = previousDocument;
    else delete global.document;
  }
});

test('mascot controller keeps the photo until first render and pauses while hidden', () => {
  const source = read('web', 'mascot.js');
  const calls = { contextOptions: [], puts: [], textures: [], renders: [] };
  const drawEyesCalls = [];
  const microtasks = [];
  const frames = [];
  const timeouts = [];
  const images = [];

  function addListener(target, type, handler) {
    (target._listeners[type] = target._listeners[type] || []).push(handler);
  }
  function emit(target, type, event) {
    for (const handler of target._listeners[type] || []) handler(event || {});
  }
  function makeCanvas(kind) {
    const canvas = { kind, width: 0, height: 0 };
    const context = {
      canvas,
      save() {},
      restore() {},
      clearRect() {},
      createImageData(width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
      putImageData(image, x, y) {
        calls.puts.push({ kind, image, x, y });
      },
      drawImage(...args) {
        calls.drawings = (calls.drawings || []).concat([[kind, ...args]]);
      },
      getImageData(x, y, width, height) {
        calls.textures.push({ kind, x, y, width, height });
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
    };
    canvas.getContext = (type, options) => {
      calls.contextOptions.push({ kind, type, options });
      return context;
    };
    return canvas;
  }

  let visibleCanvas = null;
  const host = {
    dataset: {},
    _listeners: {},
    isConnected: true,
    offsetWidth: 100,
    classList: (() => {
      const names = new Set();
      return {
        add(...values) {
          values.forEach((value) => names.add(value));
        },
        remove(...values) {
          values.forEach((value) => names.delete(value));
        },
        contains(value) {
          return names.has(value);
        },
      };
    })(),
    addEventListener(type, handler) {
      addListener(host, type, handler);
    },
    querySelector(selector) {
      return selector === '.mascotCanvas' ? visibleCanvas : null;
    },
    querySelectorAll() {
      return [];
    },
    append() {},
    getClientRects() {
      return [{}];
    },
    getBoundingClientRect() {
      return { left: 300, top: 200, width: 90, height: 90 };
    },
  };
  Object.defineProperty(host, 'innerHTML', {
    set(value) {
      host.markup = value;
      if (value.includes('mascotCanvas')) visibleCanvas = makeCanvas('visible');
    },
  });

  const root = {
    _listeners: {},
    addEventListener(type, handler) {
      addListener(root, type, handler);
    },
  };
  const document = {
    readyState: 'complete',
    hidden: false,
    _listeners: {},
    documentElement: root,
    addEventListener(type, handler) {
      addListener(document, type, handler);
    },
    createElement(tag) {
      if (tag === 'canvas') return makeCanvas('bake');
      return {
        style: { setProperty() {} },
        setAttribute() {},
        remove() {},
        textContent: '',
        className: '',
      };
    },
    getElementById(id) {
      return id === 'heroMascot' ? host : null;
    },
  };
  const window = {
    innerWidth: 430,
    innerHeight: 800,
    _listeners: {},
    addEventListener(type, handler) {
      addListener(window, type, handler);
    },
    matchMedia() {
      return { matches: false, addEventListener() {} };
    },
  };
  class FakeImage {
    constructor() {
      this.naturalWidth = 1254;
      this.width = 1254;
      images.push(this);
    }
    set src(value) {
      this._src = value;
    }
    get src() {
      return this._src;
    }
  }
  const fakeEyes = {
    EYES: [{ id: 'left' }, { id: 'right' }],
    makeFurPatch() {
      return null;
    },
    blinkAmount(t) {
      return t > 0 && t < 1 ? 1 : 0;
    },
    drawEyes(context, image, options) {
      drawEyesCalls.push({
        width: context.canvas.width,
        height: context.canvas.height,
        image,
        gaze: { x: options.gaze.x, y: options.gaze.y },
        blink: options.blink,
        squint: options.squint || 0,
        winkLeft: options.winkLeft || 0,
        winkRight: options.winkRight || 0,
        dilation: options.dilation || 0,
      });
      context.drawImage(image, 0, 0, context.canvas.width, context.canvas.height);
      return true;
    },
  };
  const fakePortrait = {
    renderPortrait(input) {
      calls.renders.push({
        textureWidth: input.texture.width,
        textureHeight: input.texture.height,
        dataLength: input.texture.data.length,
        size: input.size,
        pose: { yaw: input.pose.yaw, pitch: input.pose.pitch, roll: input.pose.roll },
      });
      return { width: 240, height: 240, data: new Uint8ClampedArray(240 * 240 * 4) };
    },
  };
  let nextFrameId = 1;
  let nextTimerId = 1;
  let clock = 0;
  const fakeMath = Object.create(Math);
  fakeMath.random = () => 0;
  const sandbox = {
    document,
    window,
    Image: FakeImage,
    NavoKittenEyes: fakeEyes,
    NavoPortrait: fakePortrait,
    Math: fakeMath,
    performance: { now: () => clock },
    requestAnimationFrame(callback) {
      frames.push(callback);
      return nextFrameId++;
    },
    cancelAnimationFrame() {},
    setTimeout(callback, delay) {
      timeouts.push({ callback, delay });
      return nextTimerId++;
    },
    clearTimeout() {},
    queueMicrotask(callback) {
      microtasks.push(callback);
    },
    console,
  };
  vm.runInNewContext(source, sandbox, { filename: 'mascot.js' });
  assert.equal(microtasks.length, 1);
  microtasks.shift()();

  // The original photo is shown until the image loads and the first render succeeds.
  assert.equal(images.length, 1);
  assert.equal(images[0].src, '/assets/kitten.png');
  assert.equal(host.classList.contains('is-fallback'), true);
  assert.equal(host.classList.contains('has-3d'), false);
  assert.equal(drawEyesCalls.length, 0);
  assert.equal(calls.renders.length, 0);
  const bakeOptions = calls.contextOptions.find((entry) => entry.kind === 'bake').options;
  assert.equal(bakeOptions.willReadFrequently, true);

  images[0].onload();
  assert.equal(drawEyesCalls.length, 1);
  assert.equal(drawEyesCalls[0].width, 384);
  assert.equal(drawEyesCalls[0].height, 384);
  assert.equal(drawEyesCalls[0].image, images[0]);
  assert.deepEqual(drawEyesCalls[0].gaze, { x: 0, y: 0 });
  assert.equal(drawEyesCalls[0].blink, 0);
  assert.equal(calls.textures.length, 1);
  assert.equal(calls.textures[0].width, 384);
  assert.equal(calls.textures[0].height, 384);
  assert.equal(calls.renders.length, 1);
  assert.equal(calls.renders[0].textureWidth, 384);
  assert.equal(calls.renders[0].textureHeight, 384);
  assert.equal(calls.renders[0].dataLength, 384 * 384 * 4);
  assert.equal(calls.renders[0].size, 240);
  assert.deepEqual(calls.renders[0].pose, { yaw: 0, pitch: 0, roll: 0 });
  assert.equal(calls.puts.length, 1);
  assert.equal(calls.puts[0].kind, 'visible');
  assert.equal(calls.puts[0].image.width, 240);
  assert.equal(host.classList.contains('is-fallback'), false);
  assert.equal(host.classList.contains('has-3d'), true);
  assert.ok(timeouts.length >= 1, 'blink timer starts after the first render');

  // With the deterministic random source the idle blink picks the gentle slow curve.
  const idleBlink = timeouts[timeouts.length - 1];
  idleBlink.callback();
  assert.ok(frames.length > 0, 'slow idle blink requests animation frames');
  for (let step = 0; step < 20; step += 1) {
    clock += 16;
    const batch = frames.splice(0);
    for (const callback of batch) callback(clock);
  }
  const slowBlinkDraw = drawEyesCalls[drawEyesCalls.length - 1];
  assert.ok(
    slowBlinkDraw.blink > 0.05 && slowBlinkDraw.blink < 0.999,
    'slow idle blink eases partway closed instead of snapping',
  );
  assert.ok(frames.length > 0, 'slow idle blink is still in progress');
  for (let step = 0; step < 200 && frames.length > 0; step += 1) {
    clock += 16;
    const batch = frames.splice(0);
    for (const callback of batch) callback(clock);
  }
  assert.equal(frames.length, 0, 'slow idle blink settles and stops requesting frames');
  assert.equal(drawEyesCalls[drawEyesCalls.length - 1].blink, 0);
  assert.ok(timeouts.length >= 1, 'idle blink scheduling resumes after settling');

  // Hidden documents pause blink scheduling and ignore pointer frames.
  document.hidden = true;
  emit(document, 'visibilitychange');
  const rendersBeforeMove = calls.renders.length;
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  assert.equal(frames.length, 0, 'hidden mascot schedules no animation frames');
  assert.equal(calls.renders.length, rendersBeforeMove);

  document.hidden = false;
  emit(document, 'visibilitychange');
  assert.equal(calls.renders.length, rendersBeforeMove + 1, 'visible host redraws on resume');

  // A pointer at the right/top viewport corner reaches the full portrait pose.
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  assert.ok(frames.length > 0);
  for (let step = 0; step < 400 && frames.length > 0; step += 1) {
    clock += 16;
    const batch = frames.splice(0);
    for (const callback of batch) callback(clock);
  }
  assert.equal(frames.length, 0, 'easing settles and stops requesting frames');
  assert.deepEqual(calls.renders[calls.renders.length - 1].pose, {
    yaw: 25,
    pitch: 14,
    roll: 4,
  });
  assert.deepEqual(drawEyesCalls[drawEyesCalls.length - 1].gaze, { x: 1, y: 1 });

  // Return the gaze to center, then press Enter/Space repeatedly to exercise the
  // expression cycle: squint + nod, curious tilt + dilation, alternating winks.
  emit(window, 'pointermove', { clientX: 345, clientY: 245, pointerType: 'mouse' });
  for (let step = 0; step < 400 && frames.length > 0; step += 1) {
    clock += 16;
    const batch = frames.splice(0);
    for (const callback of batch) callback(clock);
  }
  assert.equal(frames.length, 0, 'centered gaze settles before expressions');

  function advance(ms) {
    const steps = Math.ceil(ms / 16);
    for (let i = 0; i < steps; i += 1) {
      clock += 16;
      const batch = frames.splice(0);
      for (const callback of batch) callback(clock);
    }
  }
  function settleExpression() {
    for (let step = 0; step < 600 && frames.length > 0; step += 1) {
      clock += 16;
      const batch = frames.splice(0);
      for (const callback of batch) callback(clock);
    }
    assert.equal(frames.length, 0, 'expression settles without a permanent RAF loop');
  }
  const samples = [];
  for (let i = 0; i < 6; i += 1) {
    emit(host, 'keydown', { key: i % 2 === 0 ? 'Enter' : ' ', preventDefault() {} });
    assert.ok(frames.length > 0, 'a click reaction starts its own frame requests');
    advance(320);
    const eye = drawEyesCalls[drawEyesCalls.length - 1];
    const pose = calls.renders[calls.renders.length - 1].pose;
    samples.push({
      squint: eye.squint,
      winkLeft: eye.winkLeft,
      winkRight: eye.winkRight,
      dilation: eye.dilation,
      pose: { ...pose },
    });
    settleExpression();
    const finalEye = drawEyesCalls[drawEyesCalls.length - 1];
    assert.equal(finalEye.squint, 0, 'squint settles back to neutral');
    assert.equal(finalEye.winkLeft, 0, 'left wink settles back to neutral');
    assert.equal(finalEye.winkRight, 0, 'right wink settles back to neutral');
    assert.equal(finalEye.dilation, 0, 'dilation settles back to neutral');
    assert.ok(Math.abs(calls.renders[calls.renders.length - 1].pose.pitch) < 0.05);
    assert.ok(Math.abs(calls.renders[calls.renders.length - 1].pose.roll) < 0.05);
  }

  // 1) Relaxed both-eyes squint with a small downward nod.
  assert.ok(samples[0].squint > 0.9);
  assert.equal(samples[0].winkLeft, 0);
  assert.equal(samples[0].dilation, 0);
  assert.ok(samples[0].pose.pitch < -2 && samples[0].pose.pitch >= -4);
  // 2) Curious tilt toward the maximum expressive roll with dilated pupils.
  assert.ok(samples[1].dilation > 0.5 && samples[1].dilation <= 0.75);
  assert.ok(Math.abs(samples[1].pose.roll) > 4 && Math.abs(samples[1].pose.roll) <= 7);
  assert.equal(samples[1].squint, 0);
  // 3) Playful right-eye wink, with the other eye open.
  assert.ok(samples[2].winkRight > 0.9 && samples[2].winkLeft === 0);
  // 4-6) The cycle repeats and winks alternate eyes and tilt direction.
  assert.ok(samples[3].squint > 0.9);
  assert.ok(samples[4].dilation > 0.5);
  assert.ok(samples[4].pose.roll < -4, 'second curious tilt mirrors the first');
  assert.ok(samples[5].winkLeft > 0.9 && samples[5].winkRight === 0);
  assert.ok(samples[5].pose.roll < 0, 'left wink tilts the opposite way');

  // A new press while a reaction is active must not stack or restart it.
  emit(host, 'keydown', { key: 'Enter', preventDefault() {} });
  advance(320);
  const activeSquint = drawEyesCalls[drawEyesCalls.length - 1];
  assert.ok(activeSquint.squint > 0.9);
  const framesBeforeStackPress = frames.length;
  const rendersBeforeStackPress = calls.renders.length;
  emit(host, 'keydown', { key: 'Enter', preventDefault() {} });
  assert.equal(frames.length, framesBeforeStackPress, 'stacked press schedules no new frame');
  assert.equal(calls.renders.length, rendersBeforeStackPress);
  advance(160);
  const stackedDraw = drawEyesCalls[drawEyesCalls.length - 1];
  assert.ok(stackedDraw.squint > 0.9, 'active squint continues uninterrupted');
  assert.equal(stackedDraw.dilation, 0, 'stacked press does not replace the reaction');
  settleExpression();
});

test('task gaze helper is embedded in order and keeps measurement local', () => {
  const assets = read('src', 'app', 'assets.rs');
  const portraitIndex = assets.indexOf('web/kitten-portrait.js');
  const gazeIndex = assets.indexOf('web/task-gaze.js');
  const mascotIndex = assets.indexOf('web/mascot.js');
  assert.ok(portraitIndex >= 0, 'portrait renderer is embedded');
  assert.ok(gazeIndex > portraitIndex, 'task gaze helper loads after the portrait renderer');
  assert.ok(mascotIndex > gazeIndex, 'mascot controller loads after the task gaze helper');

  const mascot = read('web', 'mascot.js');
  for (const marker of [
    'NavoTaskGaze',
    'measureTaskLook',
    'TYPING_IDLE_MS',
    'POINTER_MOVE_THRESHOLD',
    'syncTaskTarget',
    'selectionchange',
    'compositionstart',
    'compositionend',
    'scroll',
    'resize',
    'ResizeObserver',
  ]) {
    assert.ok(mascot.includes(marker), marker);
  }
  for (const forbidden of ['localStorage', 'sessionStorage', 'fetch(', 'XMLHttpRequest', 'setInterval']) {
    assert.ok(!mascot.includes(forbidden), 'task gaze must stay local and event-driven: ' + forbidden);
  }

  const gaze = read('web', 'task-gaze.js');
  for (const marker of [
    'measureTaskLook',
    'taskLookFromCaret',
    'EYE_CENTER_UV',
    'eyeAnchor',
    'aria-hidden',
    'whiteSpace',
    'overflowWrap',
    'wordBreak',
    "mirror.textContent = ''",
    'scrollTop',
    'scrollLeft',
    'remove()',
  ]) {
    assert.ok(gaze.includes(marker), marker);
  }
  for (const forbidden of [
    'localStorage',
    'sessionStorage',
    'fetch(',
    'XMLHttpRequest',
    'innerHTML',
    'setInterval',
  ]) {
    assert.ok(!gaze.includes(forbidden), 'task gaze stays temporary: ' + forbidden);
  }
});

test('task gaze maps signed viewport vectors into the left down look', () => {
  const gaze = require('../web/task-gaze.js');
  assert.deepEqual({ ...gaze.DEFAULT_TASK_LOOK }, { x: -1, y: -0.95 });
  assert.ok(Math.abs(gaze.EYE_CENTER_UV.x - 687.5 / 1254) < 1e-12);
  assert.ok(Math.abs(gaze.EYE_CENTER_UV.y - 569.5 / 1254) < 1e-12);
  assert.equal('taskLookForFraction' in gaze, false, 'obsolete fraction mapping is removed');
  assert.equal('TASK_LOOK_RANGE' in gaze, false, 'obsolete normalized range is removed');

  // Screenshot arrangement: eyes at (884, 230), caret at (617, 356), 267px
  // left. Without an explicit span it uses the 735px screenshot fallback,
  // where the blended mapping yields about -0.68.
  const eye = { x: 884, y: 230 };
  assert.equal(gaze.LOOK_SPANS.horizontal, 735, 'horizontal fallback is the real span');
  const screenshot = gaze.taskLookFromCaret({ x: 617, y: 356 }, eye);
  assert.ok(screenshot.x <= -0.65, `screenshot x looks left: ${screenshot.x}`);
  assert.ok(screenshot.x >= -0.75, `screenshot x stays near -0.68: ${screenshot.x}`);
  assert.ok(Math.abs(screenshot.x + 0.68) < 0.015, `screenshot x matches 735 span: ${screenshot.x}`);
  assert.ok(screenshot.y <= -0.65, `screenshot y looks down: ${screenshot.y}`);

  // Horizontal offset blends a fixed tanh term with a linear ramp to the
  // visible span: an explicit 735 span matches the fallback, and a narrower 600
  // span yields a stronger look for the same viewport distance.
  const explicitSpan = gaze.taskLookFromCaret({ x: 617, y: 356 }, eye, 735);
  assert.ok(Math.abs(explicitSpan.x - screenshot.x) < 1e-12);
  const narrowSpan = gaze.taskLookFromCaret({ x: 617, y: 356 }, eye, 600);
  assert.ok(narrowSpan.x < 0 && Math.abs(narrowSpan.x) > Math.abs(screenshot.x));

  // Long-text horizontal travel at the 735px span stays monotonic and visible:
  // carets 440px and 600px left of the eyes map to about -0.83 and -0.92, and
  // a caret left of the eyes never aims right.
  const midLeft = gaze.taskLookFromCaret({ x: 444, y: 356 }, eye);
  const farLeft = gaze.taskLookFromCaret({ x: 284, y: 356 }, eye);
  assert.ok(Math.abs(midLeft.x + 0.83) < 0.015, `440px left stays near -0.83: ${midLeft.x}`);
  assert.ok(Math.abs(farLeft.x + 0.92) < 0.015, `600px left stays near -0.92: ${farLeft.x}`);
  assert.ok(farLeft.x < midLeft.x && midLeft.x < screenshot.x && screenshot.x < 0);
  assert.ok(screenshot.x - midLeft.x > 0.1, `long-text travel is visible: ${midLeft.x}`);
  assert.ok(midLeft.x - farLeft.x > 0.03, `far-left travel stays distinguishable: ${farLeft.x}`);
  assert.ok(farLeft.x >= -1 && farLeft.x <= 0);

  // A caret directly below the eyes looks straight down.
  const below = gaze.taskLookFromCaret({ x: 884, y: 400 }, eye);
  assert.equal(below.x, 0);
  assert.ok(below.y < -0.5, `below y looks down: ${below.y}`);

  // Right only when the caret is actually right of the eyes.
  const right = gaze.taskLookFromCaret({ x: 984, y: 230 }, eye);
  assert.ok(right.x > 0);
  assert.equal(right.y, 0);
  const left = gaze.taskLookFromCaret({ x: 784, y: 230 }, eye);
  assert.ok(left.x < 0);
  assert.ok(Math.abs(left.x + right.x) < 1e-12, 'horizontal mapping is odd-symmetric');

  // Safe limits clamp extreme offsets and stay finite.
  const far = gaze.taskLookFromCaret({ x: 1e9, y: -1e9 }, { x: 0, y: 0 });
  assert.ok(far.x > 0.99 && far.x <= 1);
  assert.ok(far.y > 0.99 && far.y <= 1);
  const farBelow = gaze.taskLookFromCaret({ x: 1e9, y: 1e9 }, { x: 0, y: 0 });
  assert.ok(farBelow.y < -0.99 && farBelow.y >= -1);
  assert.deepEqual(gaze.taskLookFromCaret({}, {}), { x: 0, y: 0 });

  // Eye anchor calibrates the rendered canvas rect and falls back to host.
  const canvasRect = { left: 20, top: 30, width: 200, height: 200 };
  const host = {
    querySelector: (selector) =>
      selector === '.mascotCanvas' ? { getBoundingClientRect: () => canvasRect } : null,
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 50, height: 50 }),
  };
  const anchored = gaze.eyeAnchor(host);
  assert.ok(Math.abs(anchored.x - (20 + 200 * (687.5 / 1254))) < 1e-9);
  assert.ok(Math.abs(anchored.y - (30 + 200 * (569.5 / 1254))) < 1e-9);
  const fallback = gaze.eyeAnchor({
    querySelector: () => null,
    getBoundingClientRect: () => ({ left: 100, top: 80, width: 120, height: 120 }),
  });
  assert.ok(Math.abs(fallback.x - (100 + 120 * (687.5 / 1254))) < 1e-9);
  assert.ok(Math.abs(fallback.y - (80 + 120 * (569.5 / 1254))) < 1e-9);
});

test('task gaze mirror wraps, scrolls and clamps carets in CSS pixels', () => {
  const gaze = require('../web/task-gaze.js');
  const CHAR_W = 8;
  const styles = {
    display: 'block',
    visibility: 'visible',
    fontFamily: 'Inter, sans-serif',
    fontSize: '15px',
    lineHeight: '20px',
    whiteSpace: 'pre-wrap',
    overflowWrap: 'normal',
    wordBreak: 'normal',
    paddingTop: '4px',
    paddingRight: '4px',
    paddingBottom: '4px',
    paddingLeft: '4px',
    borderLeftWidth: '1px',
    borderTopWidth: '1px',
    borderRightWidth: '1px',
    borderBottomWidth: '1px',
  };
  let createdMirror = null;
  let mirrorCreates = 0;
  const body = {
    children: [],
    appendChild(node) {
      node.parentNode = body;
      body.children.push(node);
      return node;
    },
    removeChild(node) {
      const index = body.children.indexOf(node);
      if (index >= 0) body.children.splice(index, 1);
      node.parentNode = null;
      return node;
    },
  };
  function makeTextNode(text) {
    return { nodeType: 3, textContent: text, parentNode: null };
  }
  function makeMirror() {
    mirrorCreates += 1;
    const mirror = {
      nodeType: 1,
      childNodes: [],
      style: {},
      attributes: {},
      removed: false,
      setAttribute(name, value) {
        mirror.attributes[name] = value;
      },
      appendChild(child) {
        child.parentNode = mirror;
        mirror.childNodes.push(child);
        return child;
      },
      removeChild(child) {
        const index = mirror.childNodes.indexOf(child);
        if (index >= 0) mirror.childNodes.splice(index, 1);
        child.parentNode = null;
        return child;
      },
      get firstChild() {
        return mirror.childNodes[0] || null;
      },
      get textContent() {
        return mirror.childNodes.map((child) => child.textContent).join('');
      },
      set textContent(value) {
        mirror.childNodes = [];
        if (value) mirror.appendChild(makeTextNode(value));
      },
      getBoundingClientRect() {
        return { left: 0, top: 0, width: parseFloat(mirror.style.width) || 0, height: 100 };
      },
      remove() {
        if (mirror.parentNode && typeof mirror.parentNode.removeChild === 'function') {
          mirror.parentNode.removeChild(mirror);
        }
        mirror.removed = true;
      },
    };
    createdMirror = mirror;
    return mirror;
  }
  // Emulates pre-wrap line breaking: soft wraps at spaces and per-character
  // break-word wrapping for long unbroken runs.
  function layoutBefore(text, contentWidth) {
    const paragraphs = text.split('\n');
    let line = 0;
    let x = 0;
    for (let p = 0; p < paragraphs.length; p += 1) {
      if (p > 0) {
        line += 1;
        x = 0;
      }
      let remaining = paragraphs[p];
      while (remaining.length > 0) {
        const fit = Math.floor((contentWidth - x) / CHAR_W);
        if (fit <= 0) {
          line += 1;
          x = 0;
          continue;
        }
        if (remaining.length <= fit) {
          x += remaining.length * CHAR_W;
          break;
        }
        let breakAt = -1;
        for (let i = Math.min(fit, remaining.length - 1); i >= 0; i -= 1) {
          if (remaining[i] === ' ') {
            breakAt = i + 1;
            break;
          }
        }
        if (breakAt <= 0) breakAt = fit;
        line += 1;
        x = 0;
        remaining = remaining.slice(breakAt);
      }
    }
    return { line, x };
  }
  function makeMarker() {
    return {
      nodeType: 1,
      textContent: '\u200b',
      style: {},
      parentNode: null,
      getBoundingClientRect() {
        const mirror = this.parentNode;
        const width = parseFloat(mirror.style.width) || 0;
        const padLeft = parseFloat(mirror.style.paddingLeft) || 0;
        const padRight = parseFloat(mirror.style.paddingRight) || 0;
        const padTop = parseFloat(mirror.style.paddingTop) || 0;
        const lineHeight = parseFloat(mirror.style.lineHeight) || 20;
        const contentWidth = Math.max(CHAR_W, width - padLeft - padRight);
        let before = '';
        for (const child of mirror.childNodes) {
          if (child === this) break;
          before += child.textContent || '';
        }
        const layout = layoutBefore(before, contentWidth);
        const markerHeight = 16;
        return {
          left: padLeft + layout.x,
          top: padTop + layout.line * lineHeight + (lineHeight - markerHeight) / 2,
          width: 0,
          height: markerHeight,
        };
      },
    };
  }
  const doc = {
    defaultView: { getComputedStyle: () => styles },
    body,
    createElement(tag) {
      return tag === 'span' ? makeMarker() : makeMirror();
    },
    createTextNode: makeTextNode,
  };
  const canvasRect = { left: 300, top: 100, width: 200, height: 200 };
  const host = {
    querySelector: (selector) =>
      selector === '.mascotCanvas' ? { getBoundingClientRect: () => canvasRect } : null,
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 10, height: 10 }),
  };
  const eye = gaze.eyeAnchor(host);
  // Task rect includes 1px borders around a 204x84 client box.
  const originX = 100 + 1;
  const originY = 200 + 1;
  function makeTask(overrides) {
    return {
      isConnected: true,
      hidden: false,
      style: {},
      value: '',
      selectionStart: 0,
      selectionEnd: 0,
      selectionDirection: 'forward',
      clientWidth: 204,
      clientHeight: 84,
      clientLeft: 1,
      clientTop: 1,
      scrollLeft: 0,
      scrollTop: 0,
      getClientRects: () => [{}],
      getBoundingClientRect: () => ({ left: 100, top: 200, width: 206, height: 86 }),
      ...overrides,
    };
  }
  function assertCaretLook(task, point, label) {
    const measured = gaze.measureTaskLook(task, doc, host);
    const expected = gaze.taskLookFromCaret(point, eye, task.clientWidth);
    assert.ok(measured, `${label}: measurable`);
    assert.ok(Math.abs(measured.x - expected.x) < 1e-9, `${label}: x`);
    assert.ok(Math.abs(measured.y - expected.y) < 1e-9, `${label}: y`);
    return measured;
  }

  // Soft wrap at a space: 24 glyphs fit per line, so "six" starts line two at
  // x=24 local rather than splitting at an arbitrary character.
  const softTask = makeTask({ value: 'one two three four five six', selectionStart: 27, selectionEnd: 27 });
  assertCaretLook(softTask, { x: originX + 4 + 24, y: originY + 4 + 20 + 10 }, 'soft wrap');

  // Long unbroken text breaks per character, and scroll offsets plus borders
  // are applied exactly once.
  const wrappedValue = 'a'.repeat(50) + '\ntail';
  const wrappedTask = makeTask({
    value: wrappedValue,
    selectionStart: wrappedValue.length,
    selectionEnd: wrappedValue.length,
    scrollLeft: 12,
    scrollTop: 40,
  });
  // Lines: 24 chars, 24 chars, 2 chars, then "tail" on line four (index 3).
  assertCaretLook(wrappedTask, { x: originX + 4 + 32 - 12, y: originY + 4 + 3 * 20 + 10 - 40 }, 'wrapped scrolled');
  assert.equal(createdMirror.style.width, '204px', 'mirror width equals clientWidth with padding');
  assert.equal(createdMirror.style.boxSizing, 'border-box');
  assert.equal(createdMirror.style.position, 'fixed');
  assert.equal(createdMirror.style.whiteSpace, 'pre-wrap');
  assert.equal(createdMirror.style.overflowWrap, 'break-word', 'long unbroken strings break');
  assert.equal(createdMirror.style.wordBreak, 'normal');
  assert.equal(createdMirror.style.fontFamily, 'Inter, sans-serif');
  assert.equal(createdMirror.style.lineHeight, '20px');
  assert.equal(createdMirror.style.paddingLeft, '4px');
  assert.equal(createdMirror.attributes['aria-hidden'], 'true');
  assert.equal(createdMirror.removed, true, 'mirror is detached after measuring');
  assert.equal(createdMirror.textContent, '', 'mirror does not retain task text');
  assert.equal(body.children.length, 0);

  // A trailing newline moves the caret to the start of the next line.
  assertCaretLook(
    makeTask({ value: 'abc\n', selectionStart: 4, selectionEnd: 4 }),
    { x: originX + 4, y: originY + 4 + 20 + 10 },
    'trailing newline',
  );

  // A backward selection uses the active range start; forward uses the end.
  const selection = 'ab\ncd';
  assertCaretLook(
    makeTask({
      value: selection,
      selectionStart: 2,
      selectionEnd: 5,
      selectionDirection: 'backward',
    }),
    { x: originX + 4 + 16, y: originY + 4 + 10 },
    'backward selection',
  );
  assertCaretLook(
    makeTask({
      value: selection,
      selectionStart: 2,
      selectionEnd: 5,
      selectionDirection: 'forward',
    }),
    { x: originX + 4 + 16, y: originY + 4 + 20 + 10 },
    'forward selection',
  );

  // Offscreen carets clamp to the nearest visible content edge.
  assertCaretLook(
    makeTask({
      value: wrappedValue,
      selectionStart: wrappedValue.length,
      selectionEnd: wrappedValue.length,
      scrollTop: 5000,
    }),
    { x: originX + 36, y: originY },
    'clamped above',
  );
  const manyLines = 'x\n'.repeat(10);
  assertCaretLook(
    makeTask({ value: manyLines, selectionStart: manyLines.length, selectionEnd: manyLines.length }),
    { x: originX + 4, y: originY + 84 },
    'clamped below',
  );

  // Empty input targets the placeholder without creating a mirror.
  const beforeEmpty = mirrorCreates;
  assert.deepEqual(
    gaze.measureTaskLook(makeTask({ value: '' }), doc, host),
    { x: -1, y: -0.95 },
  );
  assert.equal(mirrorCreates, beforeEmpty, 'empty placeholder skips the mirror');
  assert.equal(body.children.length, 0);

  // A hidden textarea has no visible caret target.
  const hidden = makeTask({
    value: 'abc',
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 0, height: 0 }),
  });
  assert.equal(gaze.measureTaskLook(hidden, doc, host), null);
});

test('task gaze measures a soft-wrap boundary from the unbroken Range text', () => {
  const gaze = require('../web/task-gaze.js');
  const value = 'navomascot'.repeat(47);
  const CHAR_W = 6.58;
  const LINE_HEIGHT = 24;
  const PAD = 4;
  // Fake proportional layout: index 437 starts the fifth visual line, while
  // the previous line's caret sits near its right edge.
  const LINE_STARTS = [0, 110, 219, 328, 437];
  function layoutAt(index) {
    let line = 0;
    while (line + 1 < LINE_STARTS.length && index >= LINE_STARTS[line + 1]) line += 1;
    return { line, x: (index - LINE_STARTS[line]) * CHAR_W };
  }
  const styles = {
    display: 'block',
    visibility: 'visible',
    direction: 'ltr',
    fontFamily: 'Inter, sans-serif',
    fontSize: '15px',
    lineHeight: '24px',
    whiteSpace: 'pre-wrap',
    overflowWrap: 'break-word',
    wordBreak: 'normal',
    paddingTop: '4px',
    paddingRight: '4px',
    paddingBottom: '4px',
    paddingLeft: '4px',
    borderLeftWidth: '1px',
    borderTopWidth: '1px',
    borderRightWidth: '1px',
    borderBottomWidth: '1px',
  };
  let createdMirror = null;
  let spanCreations = 0;
  let observedText = null;
  const body = {
    children: [],
    appendChild(node) {
      node.parentNode = body;
      body.children.push(node);
      return node;
    },
    removeChild(node) {
      const index = body.children.indexOf(node);
      if (index >= 0) body.children.splice(index, 1);
      node.parentNode = null;
      return node;
    },
  };
  function makeTextNode(text) {
    return {
      nodeType: 3,
      textContent: text,
      data: text,
      length: text.length,
      parentNode: null,
    };
  }
  function makeMirror() {
    const mirror = {
      nodeType: 1,
      childNodes: [],
      style: {},
      attributes: {},
      removed: false,
      setAttribute(name, attributeValue) {
        mirror.attributes[name] = attributeValue;
      },
      appendChild(child) {
        child.parentNode = mirror;
        mirror.childNodes.push(child);
        return child;
      },
      removeChild(child) {
        const index = mirror.childNodes.indexOf(child);
        if (index >= 0) mirror.childNodes.splice(index, 1);
        child.parentNode = null;
        return child;
      },
      get firstChild() {
        return mirror.childNodes[0] || null;
      },
      get textContent() {
        return mirror.childNodes.map((child) => child.textContent || '').join('');
      },
      set textContent(next) {
        mirror.childNodes = [];
        if (next) mirror.appendChild(makeTextNode(next));
      },
      getBoundingClientRect() {
        return {
          left: 0,
          top: 0,
          width: parseFloat(mirror.style.width) || 0,
          height: 300,
        };
      },
      remove() {
        if (mirror.parentNode && typeof mirror.parentNode.removeChild === 'function') {
          mirror.parentNode.removeChild(mirror);
        }
        mirror.removed = true;
      },
    };
    createdMirror = mirror;
    return mirror;
  }
  function makeRange() {
    let node = null;
    let start = 0;
    let end = 0;
    return {
      setStart(target, offset) {
        node = target;
        start = offset;
      },
      setEnd(target, offset) {
        if (target !== node) throw new Error('range must stay in one mirror text node');
        end = offset;
      },
      getClientRects() {
        if (!node || end <= start) return [];
        observedText = node.parentNode ? node.parentNode.textContent : node.textContent;
        const position = layoutAt(start);
        return [
          {
            left: PAD + position.x,
            top: PAD + position.line * LINE_HEIGHT,
            width: (end - start) * CHAR_W,
            height: LINE_HEIGHT,
          },
        ];
      },
    };
  }
  const doc = {
    defaultView: { getComputedStyle: () => styles },
    body,
    createElement(tag) {
      if (tag === 'span') {
        spanCreations += 1;
        return { nodeType: 1, style: {}, textContent: '', parentNode: null };
      }
      return makeMirror();
    },
    createTextNode: makeTextNode,
    createRange: makeRange,
  };
  const canvasRect = { left: 300, top: 100, width: 200, height: 200 };
  const host = {
    querySelector: (selector) =>
      selector === '.mascotCanvas' ? { getBoundingClientRect: () => canvasRect } : null,
    getBoundingClientRect: () => ({ left: 0, top: 10, width: 10, height: 10 }),
  };
  const eye = gaze.eyeAnchor(host);
  const originX = 100 + 1;
  const originY = 200 + 1;
  const scrollTop = 72;
  function makeTask(overrides) {
    return {
      isConnected: true,
      hidden: false,
      style: {},
      value,
      selectionStart: 0,
      selectionEnd: 0,
      selectionDirection: 'forward',
      clientWidth: 735,
      clientHeight: 300,
      clientLeft: 1,
      clientTop: 1,
      scrollLeft: 0,
      scrollTop,
      getClientRects: () => [{}],
      getBoundingClientRect: () => ({ left: 100, top: 200, width: 737, height: 302 }),
      ...overrides,
    };
  }
  function expectedPoint(index) {
    const position = layoutAt(index);
    return {
      x: originX + PAD + position.x,
      y:
        originY +
        PAD +
        position.line * LINE_HEIGHT +
        LINE_HEIGHT / 2 -
        scrollTop,
    };
  }
  function assertCaret(index, label) {
    observedText = null;
    const measured = gaze.measureTaskLook(
      makeTask({ selectionStart: index, selectionEnd: index }),
      doc,
      host,
    );
    assert.ok(measured, `${label}: measurable`);
    const expected = gaze.taskLookFromCaret(expectedPoint(index), eye, 735);
    assert.ok(Math.abs(measured.x - expected.x) < 1e-9, `${label}: x`);
    assert.ok(Math.abs(measured.y - expected.y) < 1e-9, `${label}: y`);
    assert.equal(observedText, value, `${label}: mirror keeps the unbroken text`);
    assert.equal(createdMirror.style.width, '735px', `${label}: mirror width matches clientWidth`);
    assert.equal(createdMirror.textContent, '', `${label}: mirror does not retain task text`);
    assert.equal(createdMirror.removed, true, `${label}: mirror detached`);
    assert.equal(body.children.length, 0, `${label}: body clean`);
  }

  assertCaret(437, 'next visual line start');
  assertCaret(436, 'previous line right');
  assert.ok(expectedPoint(436).x > expectedPoint(437).x, '436 is right of 437');
  assert.equal(spanCreations, 0, 'Range measurement does not insert a zero-width marker');
});

test('mascot directs its first visible frame at the task and temporarily tracks the pointer', () => {
  const source = read('web', 'mascot.js');
  const calls = { renders: [], eyes: [] };
  const microtasks = [];
  const images = [];
  const timeouts = [];
  const frames = new Map();
  const reduceHandlers = [];
  let nextFrameId = 1;
  let nextTimerId = 1;
  let clock = 0;

  function addListener(target, type, handler) {
    (target._listeners[type] = target._listeners[type] || []).push(handler);
  }
  function emit(target, type, event) {
    for (const handler of target._listeners[type] || []) handler(event || {});
  }
  function makeCanvas(kind) {
    const canvas = { kind, width: 0, height: 0 };
    const context = {
      canvas,
      save() {},
      restore() {},
      clearRect() {},
      createImageData(width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
      putImageData() {},
      drawImage() {},
      getImageData(x, y, width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
    };
    canvas.getContext = () => context;
    return canvas;
  }

  let visibleCanvas = null;
  const host = {
    dataset: {},
    _listeners: {},
    isConnected: true,
    offsetWidth: 100,
    markup: '',
    classList: (() => {
      const names = new Set();
      return {
        add(...values) {
          values.forEach((value) => names.add(value));
        },
        remove(...values) {
          values.forEach((value) => names.delete(value));
        },
        contains(value) {
          return names.has(value);
        },
      };
    })(),
    addEventListener(type, handler) {
      addListener(host, type, handler);
    },
    querySelector(selector) {
      return selector === '.mascotCanvas' ? visibleCanvas : null;
    },
    querySelectorAll() {
      return [];
    },
    append() {},
    getClientRects: () => [{}],
    getBoundingClientRect: () => ({ left: 300, top: 200, width: 90, height: 90 }),
  };
  Object.defineProperty(host, 'innerHTML', {
    set(value) {
      host.markup = value;
      if (value.includes('mascotCanvas')) visibleCanvas = makeCanvas('visible');
    },
  });

  const task = {
    _listeners: {},
    isConnected: true,
    value: '',
    selectionStart: 0,
    selectionEnd: 0,
    selectionDirection: 'forward',
    addEventListener(type, handler) {
      addListener(task, type, handler);
    },
  };
  const taskGaze = {
    calls: 0,
    visible: true,
    look: { x: -1, y: -0.95 },
    measureTaskLook(node) {
      taskGaze.calls += 1;
      if (!taskGaze.visible || node !== task) return null;
      return { x: taskGaze.look.x, y: taskGaze.look.y };
    },
  };

  const root = {
    _listeners: {},
    addEventListener(type, handler) {
      addListener(root, type, handler);
    },
  };
  const document = {
    readyState: 'complete',
    hidden: false,
    activeElement: null,
    _listeners: {},
    documentElement: root,
    addEventListener(type, handler) {
      addListener(document, type, handler);
    },
    createElement(tag) {
      if (tag === 'canvas') return makeCanvas('bake');
      return {
        style: { setProperty() {} },
        setAttribute() {},
        remove() {},
        textContent: '',
        className: '',
      };
    },
    getElementById(id) {
      if (id === 'heroMascot') return host;
      if (id === 'task') return task;
      return null;
    },
  };
  const reduceQuery = {
    matches: false,
    addEventListener(type, handler) {
      reduceHandlers.push(handler);
    },
  };
  const window = {
    innerWidth: 430,
    innerHeight: 800,
    _listeners: {},
    addEventListener(type, handler) {
      addListener(window, type, handler);
    },
    matchMedia() {
      return reduceQuery;
    },
  };
  class FakeImage {
    constructor() {
      this.naturalWidth = 1254;
      this.width = 1254;
      images.push(this);
    }
    set src(value) {
      this._src = value;
    }
    get src() {
      return this._src;
    }
  }
  const fakeEyes = {
    EYES: [{ id: 'left' }, { id: 'right' }],
    makeFurPatch() {
      return null;
    },
    blinkAmount(t) {
      return t > 0 && t < 1 ? 1 : 0;
    },
    drawEyes(context, image, options) {
      calls.eyes.push({
        gaze: { x: options.gaze.x, y: options.gaze.y },
        blink: options.blink,
      });
      return true;
    },
  };
  const fakePortrait = {
    renderPortrait(input) {
      calls.renders.push({
        pose: { yaw: input.pose.yaw, pitch: input.pose.pitch, roll: input.pose.roll },
      });
      return { width: 240, height: 240, data: new Uint8ClampedArray(240 * 240 * 4) };
    },
  };
  const fakeMath = Object.create(Math);
  fakeMath.random = () => 0;
  const sandbox = {
    document,
    window,
    Image: FakeImage,
    NavoKittenEyes: fakeEyes,
    NavoPortrait: fakePortrait,
    NavoTaskGaze: taskGaze,
    Math: fakeMath,
    performance: { now: () => clock },
    requestAnimationFrame(callback) {
      const id = nextFrameId++;
      frames.set(id, callback);
      return id;
    },
    cancelAnimationFrame(id) {
      frames.delete(id);
    },
    setTimeout(callback, delay) {
      const entry = { id: nextTimerId++, callback, delay, cleared: false, ran: false };
      timeouts.push(entry);
      return entry.id;
    },
    clearTimeout(id) {
      const entry = timeouts.find((item) => item.id === id);
      if (entry) entry.cleared = true;
    },
    queueMicrotask(callback) {
      microtasks.push(callback);
    },
    console,
  };
  vm.runInNewContext(source, sandbox, { filename: 'mascot.js' });
  microtasks.shift()();
  images[0].onload();

  function activeTimers(delay) {
    return timeouts.filter((item) => item.delay === delay && !item.cleared && !item.ran);
  }
  function runDelay(delay) {
    const due = activeTimers(delay);
    for (const entry of due) {
      entry.ran = true;
      entry.callback();
    }
    return due.length;
  }
  function flushFrames(maxRounds = 600) {
    let rounds = 0;
    while (frames.size > 0 && rounds < maxRounds) {
      const batch = Array.from(frames.entries());
      frames.clear();
      for (const [, callback] of batch) {
        clock += 16;
        callback(clock);
      }
      rounds += 1;
    }
    assert.equal(frames.size, 0, 'animation frames settle without a permanent loop');
  }
  function lastPose() {
    return calls.renders[calls.renders.length - 1].pose;
  }
  function lastGaze() {
    return calls.eyes[calls.eyes.length - 1].gaze;
  }
  function assertPose(look, label) {
    const pose = lastPose();
    const near = (actual, expected) => Math.abs(actual - expected) < 1e-6;
    assert.ok(near(pose.yaw, look.x * 25), `${label}: yaw ${pose.yaw}`);
    assert.ok(near(pose.pitch, look.y * 14), `${label}: pitch ${pose.pitch}`);
    assert.ok(near(pose.roll, look.x * 4), `${label}: roll ${pose.roll}`);
    assert.ok(near(lastGaze().x, look.x) && near(lastGaze().y, look.y), `${label}: gaze`);
  }

  // First visible render targets the empty task's placeholder start.
  assert.equal(calls.renders.length, 1);
  assertPose({ x: -1, y: -0.95 }, 'first visible frame');
  flushFrames();

  // Typing and caret events take priority and start one 1200ms idle timer.
  taskGaze.look = { x: -0.65, y: -0.65 };
  emit(task, 'input', {});
  assert.equal(activeTimers(1200).length, 1, 'input starts one typing idle timer');
  const firstTypingTimer = activeTimers(1200)[0];
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'input priority pose');

  // Pointer moves during typing only update the movement baseline without
  // stealing the caret. Stationary jitter is ignored entirely.
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  assert.equal(activeTimers(1200)[0], firstTypingTimer, 'pointer moves keep the typing timer');
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'pointer move during typing keeps caret');
  emit(window, 'pointermove', { clientX: 429.5, clientY: 0.2, pointerType: 'mouse' });
  assert.equal(activeTimers(1200)[0], firstTypingTimer, 'jitter keeps the typing timer');
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'sub-threshold jitter during typing keeps caret');

  // Regression: after the typing idle delay, a stale stationary right-side
  // pointer recorded during typing must not take over; the caret stays.
  assert.equal(runDelay(1200), 1, 'typing idle timer expires');
  assert.equal(activeTimers(1200).length, 0, 'idle leave no pending timer');
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'idle ignores stale stationary pointer');

  // Regression: small stationary jitter around the resting mouse cannot steal
  // the caret either, in any direction.
  emit(window, 'pointermove', { clientX: 430.2, clientY: -0.3, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'small jitter after idle keeps caret');
  emit(window, 'pointermove', { clientX: 428.5, clientY: 0.4, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -0.65, y: -0.65 }, 'repeated jitter after idle keeps caret');

  // Only a new deliberate pointer movement after idle resumes pointer tracking,
  // then sub-threshold jitter keeps the pointer target stable.
  emit(window, 'pointermove', { clientX: 0, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -1, y: 1 }, 'new deliberate move after idle resumes pointer');
  emit(window, 'pointermove', { clientX: 429, clientY: 800, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: -1 }, 'pointer continues tracking');
  assert.equal(activeTimers(1200).length, 0, 'pointer tracking stays timer-free');
  emit(window, 'pointermove', { clientX: 429.5, clientY: 800.5, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: -1 }, 'sub-threshold jitter keeps the pointer target');

  // A new input overrides pointer mode immediately and restarts the timer.
  taskGaze.look = { x: -0.45, y: -0.5 };
  emit(task, 'input', {});
  assert.equal(activeTimers(1200).length, 1);
  flushFrames();
  assertPose({ x: -0.45, y: -0.5 }, 'new input overrides pointer');
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -0.45, y: -0.5 }, 'pointer move during fresh typing keeps caret');

  // Caret movement through selectionchange restarts the idle timer and keeps
  // the caret target even after the timer expires.
  document.activeElement = task;
  const beforeSelectionTimer = activeTimers(1200)[0];
  taskGaze.look = { x: -0.5, y: -0.55 };
  emit(document, 'selectionchange', {});
  const afterSelectionTimer = activeTimers(1200);
  assert.equal(afterSelectionTimer.length, 1);
  assert.notEqual(afterSelectionTimer[0], beforeSelectionTimer, 'selection restarts idle timer');
  assert.equal(beforeSelectionTimer.cleared, true, 'previous typing timer is cleared');
  flushFrames();
  assertPose({ x: -0.5, y: -0.55 }, 'selectionchange keeps caret');
  runDelay(1200);
  flushFrames();
  assertPose({ x: -0.5, y: -0.55 }, 'idle after selection stays on caret');
  emit(window, 'pointermove', { clientX: 0, clientY: 800, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -1, y: -1 }, 'new move after selection idle resumes pointer');

  // The entire IME composition stays on the caret: no idle timer runs, pointer
  // moves only update the baseline, and input events do not arm a fallback.
  taskGaze.look = { x: -0.6, y: -0.65 };
  emit(task, 'compositionstart', {});
  assert.equal(activeTimers(1200).length, 0, 'compositionstart clears typing idle timer');
  flushFrames();
  assertPose({ x: -0.6, y: -0.65 }, 'compositionstart caret');
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  assert.equal(activeTimers(1200).length, 0, 'composition keeps no idle timer');
  flushFrames();
  assertPose({ x: -0.6, y: -0.65 }, 'pointer move during composition keeps caret');
  taskGaze.look = { x: -0.7, y: -0.75 };
  emit(task, 'input', {});
  assert.equal(activeTimers(1200).length, 0, 'input during composition arms no timer');
  emit(task, 'compositionupdate', {});
  assert.equal(runDelay(1200), 0, 'long composition never falls back to pointer');
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'composition keeps caret across updates');
  emit(task, 'compositionend', {});
  assert.equal(activeTimers(1200).length, 1, 'compositionend starts typing idle timer');
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'compositionend keeps caret');
  runDelay(1200);
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'compositionend idle ignores stale pointer');

  // Selection, composition end and focus events each take over from persistent
  // pointer tracking and re-arm the typing idle timer; only a fresh deliberate
  // pointer move resumes pointer tracking afterwards.
  const followUps = [
    ['selectionchange', document, { x: -0.5, y: -0.55 }, { clientX: 0, clientY: 0 }, { x: -1, y: 1 }],
    ['compositionend', task, { x: -0.6, y: -0.65 }, { clientX: 429, clientY: 0 }, { x: 1, y: 1 }],
    ['focus', task, { x: -0.8, y: -0.85 }, { clientX: 0, clientY: 800 }, { x: -1, y: -1 }],
  ];
  for (const [type, target, look, pointer, pointerLook] of followUps) {
    emit(window, 'pointermove', { ...pointer, pointerType: 'mouse' });
    flushFrames();
    assertPose(pointerLook, `${type} starts from pointer tracking`);
    if (type === 'selectionchange') document.activeElement = task;
    taskGaze.look = look;
    emit(target, type, {});
    assert.equal(activeTimers(1200).length, 1, `${type} starts typing idle timer`);
    flushFrames();
    assertPose(look, type);
    runDelay(1200);
    flushFrames();
    assertPose(look, `${type} idle stays on caret`);
  }

  // Scrolling switches to the caret and stops pointer tracking; stationary
  // jitter around the old pointer baseline cannot steal it back after idle.
  taskGaze.look = { x: -0.7, y: -0.75 };
  emit(task, 'scroll', {});
  assert.equal(activeTimers(1200).length, 1, 'scroll starts typing idle timer');
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'scroll caret');
  assert.equal(runDelay(1200), 1);
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'scroll leaves no stale pointer');
  emit(window, 'pointermove', { clientX: 0.5, clientY: 800.5, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'scroll jitter does not steal gaze');

  // Pointer leave clears the remembered pointer and returns to the caret; a
  // later idle period never resurrects the stale pointer.
  emit(document, 'pointerout', { relatedTarget: null });
  flushFrames();
  assertPose({ x: -0.7, y: -0.75 }, 'pointer leave returns to caret');
  assert.equal(activeTimers(1200).length, 0, 'pointer leave clears typing timer');
  taskGaze.look = { x: -0.4, y: -0.45 };
  emit(task, 'input', {});
  flushFrames();
  assertPose({ x: -0.4, y: -0.45 }, 'input after pointer leave');
  runDelay(1200);
  flushFrames();
  assertPose({ x: -0.4, y: -0.45 }, 'idle without pointer stays on caret');

  // Window blur also drops the pointer so it cannot resume after blur.
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: 1 }, 'pointer before blur');
  emit(window, 'blur', {});
  flushFrames();
  assertPose({ x: -0.4, y: -0.45 }, 'blur returns to caret');
  taskGaze.look = { x: -0.45, y: -0.5 };
  emit(task, 'input', {});
  flushFrames();
  runDelay(1200);
  flushFrames();
  assertPose({ x: -0.45, y: -0.5 }, 'blur leaves no stale pointer');

  // Hidden suspension drops the pointer and typing timers; resume snaps back
  // to the latest caret direction.
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: 1 }, 'pointer before hidden');
  document.hidden = true;
  emit(document, 'visibilitychange', {});
  const rendersHidden = calls.renders.length;
  taskGaze.look = { x: -0.75, y: -0.8 };
  emit(task, 'input', {});
  assert.equal(activeTimers(1200).length, 0, 'hidden input arms no typing timer');
  flushFrames();
  assert.equal(calls.renders.length, rendersHidden, 'hidden task input draws nothing');
  taskGaze.look = { x: -0.9, y: -0.92 };
  document.hidden = false;
  emit(document, 'visibilitychange', {});
  assert.ok(calls.renders.length > rendersHidden);
  assertPose({ x: -0.9, y: -0.92 }, 'resume');
  flushFrames();
  assert.equal(activeTimers(1200).length, 0, 'resume leaves no stale pointer timer');

  // Touch end clears pointer tracking and returns to the caret.
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: 1 }, 'pointer before touch end');
  emit(window, 'pointerup', { pointerType: 'touch' });
  flushFrames();
  assertPose({ x: -0.9, y: -0.92 }, 'touch end returns to caret');

  // Window resize re-measures the task without needing pointer input.
  taskGaze.look = { x: -0.35, y: -0.4 };
  emit(window, 'resize', {});
  flushFrames();
  assertPose({ x: -0.35, y: -0.4 }, 'resize');

  // Reduced motion keeps a static input-directed pose, ignores pointer input
  // and never arms the pointer resume timer.
  taskGaze.look = { x: -0.9, y: -0.92 };
  reduceQuery.matches = true;
  for (const handler of reduceHandlers) handler({ matches: true });
  assertPose({ x: -0.9, y: -0.92 }, 'reduced motion static pose');
  assert.equal(activeTimers(3200).length, 0, 'reduced motion stops blinking');
  assert.equal(activeTimers(1200).length, 0, 'reduced motion clears typing idle timer');
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  assert.equal(activeTimers(1200).length, 0, 'reduced motion ignores pointer tracking');
  assert.equal(frames.size, 0, 'reduced motion pointer move requests no frames');
  taskGaze.look = { x: -0.4, y: -0.45 };
  emit(task, 'input', {});
  flushFrames();
  assertPose({ x: -0.4, y: -0.45 }, 'reduced motion input pose');
  assert.equal(activeTimers(1200).length, 0, 'reduced motion input arms no pointer resume');
  reduceQuery.matches = false;
  for (const handler of reduceHandlers) handler({ matches: false });
  assert.equal(activeTimers(3200).length, 1, 'leaving reduced motion resumes blinking');

  // Without a visible task the existing neutral pose replaces the caret, and a
  // pointer still follows until leave clears it.
  taskGaze.visible = false;
  emit(window, 'resize', {});
  flushFrames();
  assertPose({ x: 0, y: 0 }, 'hidden task resize fallback');
  emit(window, 'pointermove', { clientX: 429, clientY: 0, pointerType: 'mouse' });
  flushFrames();
  assertPose({ x: 1, y: 1 }, 'no-task pointer fallback');
  assert.equal(activeTimers(1200).length, 0, 'no-task pointer has no return timer');
  emit(document, 'pointerout', { relatedTarget: null });
  flushFrames();
  assertPose({ x: 0, y: 0 }, 'pointer leave returns to neutral without task');
});

test('mascot controller measures the real caret against the rendered eye anchor', () => {
  const source = read('web', 'mascot.js');
  const realGaze = require('../web/task-gaze.js');
  const CHAR_W = 9;
  const eyesCalls = [];
  const microtasks = [];
  const images = [];
  const timeouts = [];
  const frames = new Map();
  const resizeObservers = [];
  let nextFrameId = 1;
  let nextTimerId = 1;
  let clock = 0;

  const styles = {
    display: 'block',
    visibility: 'visible',
    fontFamily: 'Inter, sans-serif',
    fontSize: '14px',
    lineHeight: '20px',
    whiteSpace: 'pre-wrap',
    overflowWrap: 'break-word',
    wordBreak: 'normal',
    paddingTop: '0px',
    paddingRight: '0px',
    paddingBottom: '0px',
    paddingLeft: '0px',
    borderLeftWidth: '0px',
    borderTopWidth: '0px',
    borderRightWidth: '0px',
    borderBottomWidth: '0px',
  };

  // Hidden mirror DOM consumed by the real task-gaze helper.
  const body = {
    children: [],
    appendChild(node) {
      node.parentNode = body;
      body.children.push(node);
      return node;
    },
    removeChild(node) {
      const index = body.children.indexOf(node);
      if (index >= 0) body.children.splice(index, 1);
      node.parentNode = null;
      return node;
    },
  };
  function makeTextNode(text) {
    return { nodeType: 3, textContent: text, parentNode: null };
  }
  function makeMirror() {
    const mirror = {
      nodeType: 1,
      childNodes: [],
      style: {},
      attributes: {},
      setAttribute(name, value) {
        mirror.attributes[name] = value;
      },
      appendChild(child) {
        child.parentNode = mirror;
        mirror.childNodes.push(child);
        return child;
      },
      removeChild(child) {
        const index = mirror.childNodes.indexOf(child);
        if (index >= 0) mirror.childNodes.splice(index, 1);
        child.parentNode = null;
        return child;
      },
      get firstChild() {
        return mirror.childNodes[0] || null;
      },
      get textContent() {
        return mirror.childNodes.map((child) => child.textContent).join('');
      },
      set textContent(value) {
        mirror.childNodes = [];
        if (value) mirror.appendChild(makeTextNode(value));
      },
      getBoundingClientRect() {
        return { left: 0, top: 0, width: parseFloat(mirror.style.width) || 0, height: 100 };
      },
      remove() {
        if (mirror.parentNode && typeof mirror.parentNode.removeChild === 'function') {
          mirror.parentNode.removeChild(mirror);
        }
        mirror.bodyRemoved = true;
      },
    };
    return mirror;
  }
  function makeMarker() {
    return {
      nodeType: 1,
      textContent: '\u200b',
      style: {},
      parentNode: null,
      getBoundingClientRect() {
        const mirror = this.parentNode;
        const width = parseFloat(mirror.style.width) || 0;
        const lineHeight = parseFloat(mirror.style.lineHeight) || 20;
        const padLeft = parseFloat(mirror.style.paddingLeft) || 0;
        const padRight = parseFloat(mirror.style.paddingRight) || 0;
        let before = '';
        for (const child of mirror.childNodes) {
          if (child === this) break;
          before += child.textContent || '';
        }
        const lines = before.split('\n');
        const line = lines[lines.length - 1];
        const maxChars = Math.max(1, Math.floor((width - padLeft - padRight) / CHAR_W));
        const lastLine = line.length % maxChars;
        const wrapped = Math.floor(line.length / maxChars);
        const row = lines.length - 1 + wrapped;
        const markerHeight = 16;
        return {
          left: padLeft + lastLine * CHAR_W,
          top: padTop(mirror) + row * lineHeight + (lineHeight - markerHeight) / 2,
          width: 0,
          height: markerHeight,
        };
      },
    };
  }
  function padTop(mirror) {
    return parseFloat(mirror.style.paddingTop) || 0;
  }

  function makeCanvas(kind) {
    const canvas = { kind, width: 0, height: 0 };
    const context = {
      canvas,
      save() {},
      restore() {},
      clearRect() {},
      createImageData(width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
      putImageData() {},
      drawImage() {},
      getImageData(x, y, width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
    };
    canvas.getContext = () => context;
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 0, height: 0 });
    return canvas;
  }

  // Canvas eye midpoint resolves to the screenshot eyes at (884, 230).
  const canvasRect = {
    left: 884 - 120 * (687.5 / 1254),
    top: 230 - 120 * (569.5 / 1254),
    width: 120,
    height: 120,
  };
  let visibleCanvas = null;
  const host = {
    dataset: {},
    _listeners: {},
    isConnected: true,
    offsetWidth: 100,
    markup: '',
    classList: (() => {
      const names = new Set();
      return {
        add(...values) {
          values.forEach((value) => names.add(value));
        },
        remove(...values) {
          values.forEach((value) => names.delete(value));
        },
        contains(value) {
          return names.has(value);
        },
      };
    })(),
    addEventListener(type, handler) {
      addListener(host, type, handler);
    },
    querySelector(selector) {
      return selector === '.mascotCanvas' ? visibleCanvas : null;
    },
    querySelectorAll() {
      return [];
    },
    append() {},
    getClientRects: () => [{}],
    getBoundingClientRect: () => ({ left: 770, top: 110, width: 100, height: 100 }),
  };
  Object.defineProperty(host, 'innerHTML', {
    set(value) {
      host.markup = value;
      if (value.includes('mascotCanvas')) {
        visibleCanvas = makeCanvas('visible');
        visibleCanvas.getBoundingClientRect = () => canvasRect;
      }
    },
  });

  // Task rect places the end of "abc" at (617, 356) in viewport pixels.
  let taskRect = { left: 590, top: 346, width: 300, height: 80 };
  let taskValue = 'abc';
  let selectionStart = 3;
  let selectionEnd = 3;
  const task = {
    _listeners: {},
    isConnected: true,
    hidden: false,
    style: {},
    clientWidth: 300,
    clientHeight: 80,
    clientLeft: 0,
    clientTop: 0,
    scrollLeft: 0,
    scrollTop: 0,
    selectionDirection: 'forward',
    get value() {
      return taskValue;
    },
    set value(value) {
      taskValue = value;
    },
    get selectionStart() {
      return selectionStart;
    },
    set selectionStart(value) {
      selectionStart = value;
    },
    get selectionEnd() {
      return selectionEnd;
    },
    set selectionEnd(value) {
      selectionEnd = value;
    },
    getClientRects: () => [{}],
    getBoundingClientRect: () => taskRect,
    addEventListener(type, handler) {
      addListener(task, type, handler);
    },
  };

  const reduceQuery = {
    matches: false,
    addEventListener() {},
  };
  const root = {
    _listeners: {},
    addEventListener(type, handler) {
      addListener(root, type, handler);
    },
  };
  const document = {
    readyState: 'complete',
    hidden: false,
    activeElement: null,
    _listeners: {},
    documentElement: root,
    body,
    addEventListener(type, handler) {
      addListener(document, type, handler);
    },
    createElement(tag) {
      if (tag === 'canvas') return makeCanvas('bake');
      if (tag === 'span') return makeMarker();
      if (tag === 'div') return makeMirror();
      return { style: { setProperty() {} }, setAttribute() {}, remove() {}, textContent: '' };
    },
    createTextNode: makeTextNode,
    getElementById(id) {
      if (id === 'heroMascot') return host;
      if (id === 'task') return task;
      return null;
    },
  };
  const window = {
    innerWidth: 1280,
    innerHeight: 800,
    _listeners: {},
    addEventListener(type, handler) {
      addListener(window, type, handler);
    },
    matchMedia() {
      return reduceQuery;
    },
    getComputedStyle(node) {
      return node === task ? styles : {};
    },
  };
  document.defaultView = window;

  class FakeResizeObserver {
    constructor(callback) {
      this.callback = callback;
      this.targets = [];
      resizeObservers.push(this);
    }
    observe(target) {
      this.targets.push(target);
    }
    disconnect() {}
  }

  function addListener(target, type, handler) {
    (target._listeners[type] = target._listeners[type] || []).push(handler);
  }
  function emit(target, type, event) {
    for (const handler of target._listeners[type] || []) handler(event || {});
  }
  class FakeImage {
    constructor() {
      this.naturalWidth = 1254;
      this.width = 1254;
      images.push(this);
    }
    set src(value) {
      this._src = value;
    }
    get src() {
      return this._src;
    }
  }
  const fakeEyes = {
    EYES: [{ id: 'left' }, { id: 'right' }],
    makeFurPatch() {
      return null;
    },
    blinkAmount() {
      return 0;
    },
    drawEyes(context, image, options) {
      eyesCalls.push({ gaze: { x: options.gaze.x, y: options.gaze.y } });
      return true;
    },
  };
  const fakePortrait = {
    renderPortrait() {
      return { width: 240, height: 240, data: new Uint8ClampedArray(240 * 240 * 4) };
    },
  };
  const fakeMath = Object.create(Math);
  fakeMath.random = () => 0;
  const sandbox = {
    document,
    window,
    Image: FakeImage,
    NavoKittenEyes: fakeEyes,
    NavoPortrait: fakePortrait,
    NavoTaskGaze: realGaze,
    ResizeObserver: FakeResizeObserver,
    Math: fakeMath,
    performance: { now: () => clock },
    requestAnimationFrame(callback) {
      const id = nextFrameId++;
      frames.set(id, callback);
      return id;
    },
    cancelAnimationFrame(id) {
      frames.delete(id);
    },
    setTimeout(callback, delay) {
      const entry = { id: nextTimerId++, callback, delay, cleared: false, ran: false };
      timeouts.push(entry);
      return entry.id;
    },
    clearTimeout(id) {
      const entry = timeouts.find((item) => item.id === id);
      if (entry) entry.cleared = true;
    },
    queueMicrotask(callback) {
      microtasks.push(callback);
    },
    console,
  };
  vm.runInNewContext(source, sandbox, { filename: 'mascot.js' });
  microtasks.shift()();
  images[0].onload();

  function runDelay(delay) {
    const due = timeouts.filter(
      (item) => item.delay === delay && !item.cleared && !item.ran,
    );
    for (const entry of due) {
      entry.ran = true;
      entry.callback();
    }
    return due.length;
  }
  function flushFrames(maxRounds = 600) {
    let rounds = 0;
    while (frames.size > 0 && rounds < maxRounds) {
      const batch = Array.from(frames.entries());
      frames.clear();
      for (const [, callback] of batch) {
        clock += 16;
        callback(clock);
      }
      rounds += 1;
    }
    assert.equal(frames.size, 0, 'animation frames settle without a permanent loop');
  }
  function lastGaze() {
    return eyesCalls[eyesCalls.length - 1].gaze;
  }
  function near(actual, expected) {
    return Math.abs(actual - expected) < 1e-6;
  }

  // First visible frame uses the real screenshot vector with the task's
  // measured 300px visible span: left and down.
  const eye = realGaze.eyeAnchor(host);
  const screenshotLook = realGaze.taskLookFromCaret({ x: 617, y: 356 }, eye, task.clientWidth);
  const firstGaze = lastGaze();
  assert.ok(near(firstGaze.x, screenshotLook.x), `first gaze x ${firstGaze.x}`);
  assert.ok(near(firstGaze.y, screenshotLook.y), `first gaze y ${firstGaze.y}`);
  assert.ok(firstGaze.x <= -0.85 && firstGaze.x >= -0.95, 'screenshot gaze looks left near -0.9');
  assert.ok(firstGaze.y <= -0.65, 'screenshot gaze looks down');
  flushFrames();

  assert.equal(resizeObservers.length, 1, 'resize observer is installed');
  assert.deepEqual(resizeObservers[0].targets, [task, host], 'task and host are observed');

  // Caret directly under the eyes looks straight down.
  taskRect = { left: 857, top: 346, width: 300, height: 80 };
  emit(task, 'input', {});
  flushFrames();
  assert.ok(Math.abs(lastGaze().x) < 1e-6, 'directly under gaze has zero x');
  assert.ok(lastGaze().y <= -0.65, 'directly under gaze looks down');

  // A caret to the right of the eyes looks right.
  taskRect = { left: 900, top: 346, width: 300, height: 80 };
  emit(task, 'input', {});
  flushFrames();
  assert.ok(lastGaze().x > 0, 'right caret looks right');

  // Scrolling returns to the measured caret and clears the remembered pointer.
  runDelay(1200);
  flushFrames();
  emit(window, 'pointermove', { clientX: 1200, clientY: 100, pointerType: 'mouse' });
  flushFrames();
  assert.ok(lastGaze().x > 0.5, 'pointer tracking looks right');
  taskRect = { left: 857, top: 346, width: 300, height: 80 };
  emit(task, 'scroll', {});
  flushFrames();
  assert.ok(Math.abs(lastGaze().x) < 1e-6, 'scroll caret is directly under');
  assert.ok(lastGaze().y <= -0.65, 'scroll caret looks down');
  assert.equal(runDelay(1200), 1, 'scroll arms the typing idle timer');
  flushFrames();
  assert.ok(Math.abs(lastGaze().x) < 1e-6, 'scroll leaves no stale pointer');

  // Host/task reflow re-measures through the ResizeObserver.
  taskRect = { left: 900, top: 346, width: 300, height: 80 };
  resizeObservers[0].callback([]);
  flushFrames();
  const reflowLook = realGaze.taskLookFromCaret({ x: 927, y: 356 }, eye, 300);
  assert.ok(near(lastGaze().x, reflowLook.x), 'reflow gaze x');
  assert.ok(near(lastGaze().y, reflowLook.y), 'reflow gaze y');
  assert.ok(lastGaze().x > 0, 'reflow caret to the right looks right');
  assert.equal(body.children.length, 0, 'mirror is cleaned up after measuring');
});

test('real kitten portrait mesh projects the nose both yaw ways while paws stay fixed', () => {
  const portrait = require('../web/kitten-portrait.js');
  const mesh = portrait.buildHeadMesh();

  // Every original mesh vertex and attribute must be finite.
  assert.ok(mesh.vertexCount > 0);
  for (const values of [mesh.base, mesh.uvs, mesh.weights]) {
    for (let i = 0; i < values.length; i += 1) {
      assert.ok(Number.isFinite(values[i]), `mesh value ${i} must be finite`);
    }
  }

  function nearestVertex(point) {
    let best = 0;
    let bestDistance = Infinity;
    for (let i = 0; i < mesh.vertexCount; i += 1) {
      const dx = mesh.uvs[i * 2] - point.x;
      const dy = mesh.uvs[i * 2 + 1] - point.y;
      const distance = dx * dx + dy * dy;
      if (distance < bestDistance) {
        bestDistance = distance;
        best = i;
      }
    }
    return best;
  }

  // Project a mesh vertex through the real skinning and camera helpers.
  function project(vertex, pose) {
    const matrix = portrait.poseMatrix(pose);
    const base = [
      mesh.base[vertex * 3],
      mesh.base[vertex * 3 + 1],
      mesh.base[vertex * 3 + 2],
    ];
    const transformed = portrait.transformVertex(base, mesh.weights[vertex], matrix);
    const projected = portrait.projectModelPoint(transformed.x, transformed.y, transformed.z);
    for (const value of [transformed.x, transformed.y, transformed.z]) {
      assert.ok(Number.isFinite(value), 'transformed vertex must be finite');
    }
    for (const value of [projected.x, projected.y, projected.depth]) {
      assert.ok(Number.isFinite(value), 'projected vertex must be finite');
    }
    return { transformed, projected };
  }

  const nose = nearestVertex(portrait.LANDMARKS.nose);
  assert.ok(mesh.weights[nose] > 0, 'nose is bound to the rotating head');
  const neutral = project(nose, { yaw: 0, pitch: 0, roll: 0 });
  const lookRight = project(nose, { yaw: portrait.POSE_LIMITS.yaw, pitch: 0, roll: 0 });
  const lookLeft = project(nose, { yaw: -portrait.POSE_LIMITS.yaw, pitch: 0, roll: 0 });
  assert.ok(
    lookRight.projected.x > neutral.projected.x + 20,
    'positive yaw projects the nose toward the viewer right',
  );
  assert.ok(
    lookLeft.projected.x < neutral.projected.x - 20,
    'negative yaw projects the nose toward the viewer left',
  );

  // Both paw lobes sit below SKIN_END_Y and must not move for any pose.
  const pawCenters = [
    { x: 380, y: 1085 },
    { x: 820, y: 1085 },
  ];
  for (const center of pawCenters) {
    const paw = nearestVertex(center);
    const textureY = mesh.uvs[paw * 2 + 1];
    assert.ok(textureY >= portrait.SKIN_END_Y, 'paw vertex lies below the skinning blend');
    assert.equal(portrait.skinWeight(textureY), 0);
    assert.equal(mesh.weights[paw], 0);
    const rest = project(paw, { yaw: 0, pitch: 0, roll: 0 });
    for (const pose of [
      { yaw: portrait.POSE_LIMITS.yaw, pitch: 0, roll: 0 },
      { yaw: -portrait.POSE_LIMITS.yaw, pitch: 0, roll: 0 },
      { yaw: portrait.POSE_LIMITS.yaw, pitch: portrait.POSE_LIMITS.pitch, roll: portrait.POSE_LIMITS.roll },
      { yaw: 0, pitch: 0, roll: portrait.POSE_MAX_ROLL },
    ]) {
      const posed = project(paw, pose);
      assert.deepEqual(posed.transformed, rest.transformed);
      assert.deepEqual(posed.projected, rest.projected);
    }
  }
});
