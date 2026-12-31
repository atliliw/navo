// Focused coverage for Navo 0.6.0 verification UI (P0-01/P0-02/P0-03):
// composer scope modes, full-suite confirmation, plan card spec editing,
// scoped evidence, recheck idempotency and follow-up drafts.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const review = require('../web/review.js');
const verification = require('../web/verification.js');
const planReview = require('../web/plan-review.js');
const changes = require('../web/changes.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function flush() {
  return new Promise((resolve) => setImmediate(resolve)).then(
    () => new Promise((resolve) => setImmediate(resolve)),
  );
}

class FakeClassList {
  constructor(node) {
    this.node = node;
  }
  current() {
    return new Set(String(this.node.className || '').split(/\s+/).filter(Boolean));
  }
  add(name) {
    this.node.className = [...new Set([...this.current(), name])].join(' ');
  }
  remove(name) {
    const set = this.current();
    set.delete(name);
    this.node.className = [...set].join(' ');
  }
  contains(name) {
    return this.current().has(name);
  }
  toggle(name, force) {
    const on = force === undefined ? !this.contains(name) : !!force;
    if (on) this.add(name);
    else this.remove(name);
    return on;
  }
}

class FakeNode {
  constructor(tag = 'div', id = '') {
    this.tagName = String(tag).toUpperCase();
    this.id = id;
    this.className = '';
    this.classList = new FakeClassList(this);
    this.dataset = {};
    this.attributes = new Map();
    this.children = [];
    this.parentNode = null;
    this.textContent = '';
    this.value = '';
    this.hidden = false;
    this.disabled = false;
    this.title = '';
    this.type = '';
    this.rows = 0;
    this.placeholder = '';
    this.checked = false;
    this.open = false;
    this.listeners = new Map();
    this.onclick = null;
    this.oninput = null;
    this.onchange = null;
    this.onfocus = null;
    this.onblur = null;
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }
  append(...items) {
    for (const item of items) {
      if (item == null) continue;
      if (item.parentNode) {
        const other = item.parentNode.children;
        const index = other.indexOf(item);
        if (index >= 0) other.splice(index, 1);
      }
      this.children.push(item);
      item.parentNode = this;
    }
  }
  appendChild(item) {
    this.append(item);
    return item;
  }
  replaceChildren(...items) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this.append(...items);
  }
  remove() {
    if (!this.parentNode) return;
    const list = this.parentNode.children;
    const index = list.indexOf(this);
    if (index >= 0) list.splice(index, 1);
    this.parentNode = null;
  }
  addEventListener(type, fn) {
    const list = this.listeners.get(type) || [];
    list.push(fn);
    this.listeners.set(type, list);
  }
  dispatchEvent(event) {
    if (!event || !event.type) return false;
    if (event.type === 'click' && this.disabled) return false;
    const handler = this[`on${event.type}`];
    if (typeof handler === 'function') handler.call(this, event);
    for (const fn of this.listeners.get(event.type) || []) fn.call(this, event);
    return true;
  }
  querySelector(selector) {
    return searchNodes(this, selector)[0] || null;
  }
  querySelectorAll(selector) {
    return searchNodes(this, selector);
  }
  showModal() {
    this.open = true;
  }
  close() {
    this.open = false;
    if (typeof this.onclose === 'function') this.onclose();
  }
  focus() {}
}

function matchesSelector(node, selector) {
  if (!node || !node.tagName) return false;
  if (selector.startsWith('.')) return node.classList && node.classList.contains(selector.slice(1));
  if (selector.startsWith('#')) return node.id === selector.slice(1);
  return node.tagName.toLowerCase() === selector.toLowerCase();
}

function walk(node, out = []) {
  for (const child of node?.children || []) {
    out.push(child);
    walk(child, out);
  }
  return out;
}

function searchNodes(root, selector) {
  return walk(root).filter((item) => matchesSelector(item, selector));
}

function textOf(node) {
  return [node?.textContent || '', ...(node?.children || []).map(textOf)].join(' ');
}

function byClass(root, cls) {
  return searchNodes(root, '.' + cls)[0] || null;
}

function byText(root, text) {
  return walk(root).find(
    (item) => item.tagName === 'BUTTON' && textOf(item).trim() === text,
  );
}

function makeDocument() {
  const ids = new Map();
  const document = {
    readyState: 'complete',
    documentElement: { lang: 'en' },
    createElement(tag) {
      return new FakeNode(tag);
    },
    getElementById(id) {
      return ids.get(id) || null;
    },
  };
  return { document, ids };
}

function fakeStorage() {
  const values = new Map();
  return {
    getItem(key) {
      return values.has(key) ? values.get(key) : null;
    },
    setItem(key, value) {
      values.set(key, String(value));
    },
    removeItem(key) {
      values.delete(key);
    },
  };
}

// --- Verification models --------------------------------------------------

test('composer modes only offer supported scoped verification choices', () => {
  verification.setVerificationMode('legacy', '');
  assert.deepEqual(
    verification.verificationModeOptions('node').map((item) => item.value),
    ['legacy', 'targeted', 'regression'],
  );
  assert.deepEqual(
    verification.verificationModeOptions('cargo').map((item) => item.value),
    ['legacy', 'targeted'],
  );
  assert.deepEqual(
    verification.verificationModeOptions('python').map((item) => item.value),
    ['legacy'],
  );
  assert.equal(verification.normalizeVerificationMode('regression', 'cargo'), 'targeted');
  assert.equal(verification.normalizeVerificationMode('targeted', 'python'), 'legacy');
  assert.equal(verification.setVerificationMode('regression', 'node'), 'regression');
  assert.equal(verification.verificationModeForRequest('node'), 'regression');
  assert.equal(verification.verificationModeForRequest('python'), '');
  assert.equal(verification.setVerificationMode('targeted', 'cargo'), 'targeted');
  assert.equal(verification.verificationModeForRequest('cargo'), 'targeted');
  verification.setVerificationMode('legacy', '');
  assert.equal(verification.verificationModeForRequest('node'), '');
});

test('verification specs render exact commands, estimates and scoped notes', () => {
  const nodeSpec = verification.normalizeSpec({
    scope: 'targeted',
    targets: ['tests/fee.test.js'],
    regression: {
      case_id: 'fee-100',
      worker_id: 'w2',
      expected: 'fee(100) is 0',
      path: 'tests/fee.test.js',
      name: 'free shipping at 100',
      new_file: true,
    },
    reason: 'Boundary missing',
  });
  assert.equal(nodeSpec.scope, 'targeted');
  assert.deepEqual(nodeSpec.targets, ['tests/fee.test.js']);
  const commands = verification.verificationCommands(nodeSpec, 'node');
  assert.equal(commands.length, 1);
  assert.match(commands[0], /node --test --test-reporter=tap tests\/fee\.test\.js/);
  const estimate = verification.verificationRunEstimate(nodeSpec, 'node', 1);
  assert.equal(estimate.targetCommands, 1);
  assert.equal(estimate.regressionRuns, 2);
  assert.equal(estimate.baseRuns, 3);
  assert.equal(estimate.optionalReplay, 1);
  assert.equal(estimate.maxRuns, 8);
  assert.equal(estimate.mayCompileDependencies, false);
  assert.match(verification.verificationScopeNote(nodeSpec), /same regression test/i);

  // Multiple Node files still run in one bundled argv, not one process each.
  const bundled = verification.verificationCommands(
    verification.normalizeSpec({
      scope: 'targeted',
      targets: ['tests/fee.test.js', 'tests/checkout.test.js'],
      regression: {
        case_id: 'fee-100',
        worker_id: 'w2',
        expected: 'fee(100) is 0',
        path: 'tests/fee.regression.test.js',
        name: 'free shipping at 100',
        new_file: true,
      },
    }),
    'node',
  );
  assert.deepEqual(bundled, [
    'node --test --test-reporter=tap tests/fee.test.js tests/checkout.test.js tests/fee.regression.test.js',
  ]);
  // Empty or invalid targeted specs never fall back to a full-suite preview.
  assert.deepEqual(
    verification.verificationCommands(
      verification.normalizeSpec({ scope: 'targeted', targets: [] }),
      'node',
    ),
    [],
  );
  assert.deepEqual(
    verification.verificationCommands(
      verification.normalizeSpec({ scope: 'targeted', targets: [] }),
      'cargo',
    ),
    [],
  );
  assert.equal(
    verification.verificationRunEstimate({ scope: 'targeted', targets: [] }, 'node', 0).baseRuns,
    0,
  );

  const cargoSpec = verification.normalizeSpec({
    scope: 'targeted',
    targets: ['shipping:boundary'],
    reason: 'Integration test target',
  });
  assert.deepEqual(verification.verificationCommands(cargoSpec, 'cargo'), [
    'cargo test --locked -p shipping --test boundary --color never',
  ]);
  assert.equal(verification.verificationRunEstimate(cargoSpec, 'cargo', 0).mayCompileDependencies, true);
  assert.deepEqual(
    verification.verificationCommands(verification.normalizeSpec({ scope: 'suite' }), 'cargo'),
    ['cargo test --workspace --color never'],
  );
  assert.deepEqual(
    verification.verificationCommands(verification.normalizeSpec({ scope: 'suite' }), 'node'),
    ['node --test --test-reporter=tap'],
  );
  // The canonical API spec keeps the regression file in Node targets only.
  const merged = verification.canonicalSpec({
    scope: 'targeted',
    targets: ['tests/other.test.js'],
    regression: {
      case_id: 'c1',
      worker_id: 'w1',
      expected: 'x',
      path: 'tests/fee.test.js',
      name: 'fee',
      new_file: true,
    },
    reason: 'r',
  });
  assert.deepEqual(merged.targets, ['tests/other.test.js', 'tests/fee.test.js']);
  assert.equal(Object.hasOwn(merged, 'suite'), false);
});

test('report outcomes reject mismatched proof and never unlock bad results', () => {
  const fixed = verification.normalizeReport({
    spec: { scope: 'targeted', targets: ['tests/fee.test.js'] },
    outcome: 'fixed',
    before: 'assertion_failed',
    after: 'passed',
    detail: '',
    elapsed_ms: 120,
    test_digest: 'abcdef1234567890',
    protected_passed: true,
  });
  assert.equal(verification.effectiveOutcome(fixed), 'fixed');
  assert.equal(verification.verificationApplyBlocked(fixed, true), false);

  const protectedFailed = verification.normalizeReport({
    ...fixed,
    protected_passed: false,
  });
  assert.equal(verification.effectiveOutcome(protectedFailed), 'protected_failed');
  assert.equal(verification.verificationApplyBlocked(protectedFailed, true), true);

  const mismatched = verification.normalizeReport({
    ...fixed,
    before: 'passed',
  });
  assert.equal(verification.effectiveOutcome(mismatched), 'inconclusive');
  assert.equal(verification.verificationApplyBlocked(mismatched, true), true);

  const notReproduced = verification.normalizeReport({
    spec: { scope: 'targeted', targets: ['tests/fee.test.js'] },
    outcome: 'not_reproduced',
    before: 'passed',
    after: 'passed',
    detail: '',
    elapsed_ms: 80,
    test_digest: '',
    protected_passed: true,
  });
  assert.equal(verification.effectiveOutcome(notReproduced), 'not_reproduced');
  const model = verification.verificationModel({ verification: notReproduced }, null);
  assert.equal(model.canDraftFollowup, true);
  assert.equal(model.blockApply, true);
  const draft = verification.verificationFollowupDraft(model, {
    assignment: { lead: { id: 'w2', name: 'Worker Two' } },
  });
  assert.match(draft, /tests\/fee\.test\.js/);
  assert.match(draft, /Worker Two|w2/);
  assert.match(draft, /free shipping|Gap:/);

  const targetPassed = verification.normalizeReport({
    spec: { scope: 'targeted', targets: ['tests/fee.test.js'] },
    outcome: 'target_passed',
    before: 'not_run',
    after: 'passed',
    detail: '',
    elapsed_ms: 10,
    test_digest: '',
    protected_passed: true,
  });
  const targetModel = verification.verificationModel({ verification: targetPassed }, null);
  assert.equal(targetModel.outcome, 'target_passed');
  assert.equal(targetModel.scoped, true);
  assert.equal(targetModel.blockApply, false);
  assert.notEqual(targetModel.titleKey, 'Verified');
  assert.match(targetModel.detail, /Only the selected tests ran/);

  const missing = verification.verificationModel({}, { delivery: { verification_mode: 'regression' } });
  assert.equal(missing.required, true);
  assert.equal(missing.outcome, 'missing');
  assert.equal(missing.blockApply, true);
});

// --- Request extras, preflight and delivery outcomes ----------------------

test('request extras send scoped modes and explicit full-suite confirmation safely', () => {
  planReview.setPlanReviewEnabled(true);
  globalThis.isParallelCodingActive = () => true;
  globalThis.isParallelTeamActive = () => true;
  try {
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'node', verificationMode: 'regression' }),
      { isolate: true, review_plan: true, verification_mode: 'regression' },
    );
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'cargo', verificationMode: 'targeted' }),
      { isolate: true, review_plan: true, verification_mode: 'targeted' },
    );
    // Unsupported mode/suite pairs stay legacy rather than widening silently.
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'cargo', verificationMode: 'regression' }),
      { isolate: true, review_plan: true },
    );
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'python', verificationMode: 'targeted' }),
      { isolate: true, review_plan: true },
    );
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'node', fullSuiteConfirmed: true }),
      { isolate: true, review_plan: true, full_suite_confirmed: true },
    );
    // A targeted request never carries a widening confirmation flag.
    assert.deepEqual(
      review.sessionRequestExtras({
        suite: 'node',
        verificationMode: 'targeted',
        fullSuiteConfirmed: true,
      }),
      { isolate: true, review_plan: true, verification_mode: 'targeted' },
    );
  } finally {
    planReview.setPlanReviewEnabled(false);
    delete globalThis.isParallelCodingActive;
    delete globalThis.isParallelTeamActive;
  }
  assert.equal(review.needsFullSuiteConfirmation({ delivery: { suite: 'node' } }), true);
  assert.equal(
    review.needsFullSuiteConfirmation({
      delivery: { suite: 'node' },
      verification_mode: 'targeted',
    }),
    false,
  );
  assert.equal(
    review.needsFullSuiteConfirmation({
      delivery: { suite: 'node' },
      verification_mode: 'regression',
    }),
    false,
  );
  const confirmText = review.fullSuiteConfirmationModel('node');
  assert.match(confirmText.key, /full-suite/i);
  assert.equal(confirmText.values.command, 'node --test --test-reporter=tap');
});

test('preflight exposes disk space and flags low or unknown disk', () => {
  const low = review.preflightPlan({
    preflight: { available: true, free_bytes: 1024 * 1024 },
    suite: 'node',
    workspace: 'C:/work',
    verificationMode: 'regression',
  });
  assert.equal(low.free_bytes, 1024 * 1024);
  assert.equal(low.low_disk, true);
  assert.equal(low.verificationMode, 'regression');
  assert.equal(low.fullSuite, false);
  assert.match(low.free_bytes_text, /MB/);

  const plenty = review.preflightPlan({
    preflight: { available: true, free_bytes: 500 * 1024 * 1024 },
    suite: 'node',
    workspace: 'C:/work',
  });
  assert.equal(plenty.low_disk, false);
  assert.equal(plenty.verificationMode, 'legacy');
  assert.equal(plenty.fullSuite, true);

  const unknown = review.preflightPlan({
    preflight: { available: true },
    suite: 'cargo',
    workspace: 'C:/work',
    verificationMode: 'targeted',
  });
  assert.equal(unknown.free_bytes, null);
  assert.equal(unknown.free_bytes_text, '');
  assert.equal(unknown.low_disk, false);
  assert.equal(unknown.verificationMode, 'targeted');
});

test('delivery outcomes use scoped verdicts instead of misleading Verified', () => {
  const run = {
    status: 'completed',
    delivery: { suite: 'node', repairs: 0, check_only: false, verification_mode: 'regression' },
    events: [{ type: 'delivery', report: { passed: true, tests: 1 } }],
    assignment: { lead: { id: 'lead', name: 'Lead' } },
  };
  const pending = review.deliveryOutcome(run, null, {});
  assert.notEqual(pending.title, 'Verified');
  assert.equal(pending.kind, 'verification_pending');

  const baseChanges = {
    status: 'review_ready',
    fingerprint: 'f'.repeat(64),
    files: [{ path: 'shipping.js' }],
    diff: 'diff',
  };
  const fixedChanges = {
    ...baseChanges,
    verification: {
      spec: { scope: 'targeted', targets: ['tests/fee.test.js'], reason: '' },
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      detail: '',
      elapsed_ms: 20,
      test_digest: 'abc',
      protected_passed: true,
    },
  };
  const fixedModel = review.changesModel(fixedChanges);
  assert.equal(fixedModel.canApply, true);
  assert.equal(fixedModel.verificationBlocked, false);
  const fixedOutcome = review.deliveryOutcome(run, fixedModel, {});
  assert.equal(fixedOutcome.title, 'Reproduced and fixed');
  assert.equal(fixedOutcome.tone, 'pass');
  assert.notEqual(fixedOutcome.title, 'Verified');

  const scoped = review.changesModel({
    ...baseChanges,
    verification: {
      spec: { scope: 'targeted', targets: ['tests/fee.test.js'], reason: '' },
      outcome: 'target_passed',
      before: 'not_run',
      after: 'passed',
      detail: '',
      elapsed_ms: 20,
      test_digest: '',
      protected_passed: true,
    },
  });
  const scopedOutcome = review.deliveryOutcome(run, scoped, {});
  assert.equal(scopedOutcome.title, 'Target passed');
  assert.match(scopedOutcome.detail, /not full-suite or regression proof/i);

  const notReproduced = review.changesModel({
    ...baseChanges,
    verification: {
      spec: { scope: 'targeted', targets: ['tests/fee.test.js'], reason: '' },
      outcome: 'not_reproduced',
      before: 'passed',
      after: 'passed',
      detail: '',
      elapsed_ms: 20,
      test_digest: '',
      protected_passed: true,
    },
  });
  assert.equal(notReproduced.canApply, false);
  assert.equal(notReproduced.verificationBlocked, true);
  const notReproducedOutcome = review.deliveryOutcome(run, notReproduced, {});
  assert.equal(notReproducedOutcome.title, 'Not reproduced');

  const missingProof = review.changesModel({
    ...baseChanges,
    verification: null,
    verification_required: true,
  });
  assert.equal(missingProof.canApply, false);
  assert.equal(review.deliveryOutcome(run, missingProof, {}).title, 'Verification evidence missing');
});

// --- Plan card editing ----------------------------------------------------

function waitingPlan(extra = {}) {
  return {
    session_id: 'plan-v1',
    status: 'awaiting_review',
    revision: 3,
    assignments: [
      { agent_id: 'w1', task: 'Fix shipping fee', acceptance: 'fee(100) is 0' },
      { agent_id: 'w2', task: 'Add regression test', acceptance: 'test fails before fix' },
    ],
    verification: {
      scope: 'targeted',
      targets: ['tests/fee.test.js'],
      regression: {
        case_id: 'fee-100',
        worker_id: 'w2',
        expected: 'fee(100) returns 0',
        path: 'tests/fee.test.js',
        name: 'free shipping at 100',
        new_file: true,
      },
      reason: 'Boundary 100 is missing from existing tests',
    },
    deadline_ms: Date.now() + 120000,
    budget: {
      limits: { max_seconds: 300, max_agent_calls: 8, max_reported_tokens: 10000 },
      elapsed_ms: 3000,
      calls: 1,
      reported_tokens: 500,
      missing_usage: 0,
    },
    ...extra,
  };
}

function createPlanSandbox(options = {}) {
  const doc = makeDocument();
  const requests = [];
  const storage = fakeStorage();
  const sandbox = {
    document: doc.document,
    console,
    module: { exports: {} },
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (match, name) =>
        Object.hasOwn(values, name) ? String(values[name]) : match,
      ),
    el: (id) => doc.document.getElementById(id),
    catalog: options.catalog || {
      profiles: [
        { id: 'w1', name: 'Worker One', engine: 'claude' },
        { id: 'w2', name: 'Worker Two', engine: 'claude' },
      ],
    },
    allSessions: [],
    sessionStorage: storage,
    localStorage: storage,
    active: () => false,
    current: null,
    isParallelCodingActive: () => false,
    api: async (apiPath, body, method) => {
      requests.push({
        path: apiPath,
        body: body === undefined ? undefined : plain(body),
        method: method || (body !== undefined ? 'POST' : 'GET'),
      });
      return options.onApi(apiPath, body, method);
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(read('web', 'verification.js'), sandbox, { filename: 'web/verification.js' });
  sandbox.module = { exports: {} };
  vm.runInContext(read('web', 'plan-review.js'), sandbox, { filename: 'web/plan-review.js' });
  return { sandbox, lib: sandbox.module.exports, requests, doc };
}

test('plan card keeps targeted scope, hides case ID, edits targets and expected then saves', async () => {
  let currentPlan = waitingPlan();
  const { sandbox, lib, requests } = createPlanSandbox({
    onApi: async (apiPath, body, method) => {
      if (apiPath === 'sessions/plan-v1/plan' && (method || 'GET') === 'GET') return currentPlan;
      if (apiPath === 'sessions/plan-v1/plan' && method === 'PATCH') {
        currentPlan = {
          ...currentPlan,
          revision: currentPlan.revision + 1,
          assignments: body.assignments,
          verification: body.verification || currentPlan.verification,
        };
        return currentPlan;
      }
      return {};
    },
  });
  const parent = new FakeNode('article');
  const record = {
    id: 'plan-v1',
    workspace: 'C:/work',
    status: 'running',
    plan_status: 'awaiting_review',
    delivery: { suite: 'node', repairs: 1 },
    events: [],
    assignment: { lead: { id: 'lead', name: 'Lead' }, reviewer: null, workflow: null },
  };
  lib.planReviewMount(record, parent);
  await flush();
  const card = parent.children[0];
  assert.match(textOf(card), /Verification plan/);
  assert.match(textOf(card), /Selected tests only/);
  assert.match(textOf(card), /node --test --test-reporter=tap tests\/fee\.test\.js/);
  assert.match(
    textOf(card),
    /3 run\(s\) planned\. Up to 8 with 1 repair round\(s\)\./,
  );
  assert.match(textOf(card), /Optional replay: 1 run only if protected original tests were modified\./);
  assert.doesNotMatch(textOf(card), /Scope:/);

  // Scope stays targeted: the editor offers no full-suite switch or select.
  assert.equal(byClass(card, 'planVerificationScope'), null);
  assert.equal(
    walk(card).some((node) => node.tagName === 'OPTION' && node.value === 'suite'),
    false,
  );
  // Case ID is hidden from the editor but preserved in the saved spec.
  assert.equal(byClass(card, 'planVerificationCaseId'), null);
  // Reason is shown as a plain note rather than an editable textarea.
  assert.equal(byClass(card, 'planVerificationReason'), null);
  const reasonNote = byClass(card, 'planVerificationReasonNote');
  assert.ok(reasonNote);
  assert.equal(reasonNote.textContent, 'Boundary 100 is missing from existing tests');

  const worker = byClass(card, 'planVerificationWorker');
  const caseName = byClass(card, 'planVerificationCaseName');
  const pathInput = byClass(card, 'planVerificationPath');
  const newFileInput = byClass(card, 'planVerificationNewFileInput');
  const expected = byClass(card, 'planVerificationExpected');
  const targets = byClass(card, 'planVerificationTargets');
  assert.ok(worker && caseName && pathInput && newFileInput && expected && targets);
  assert.equal(worker.value, 'w2');
  assert.equal(caseName.value, 'free shipping at 100');
  assert.equal(pathInput.value, 'tests/fee.test.js');
  assert.equal(newFileInput.checked, true);
  assert.equal(expected.value, 'fee(100) returns 0');
  assert.equal(targets.value, 'tests/fee.test.js');
  // Compact grid groups member + test name and path + new file.
  const grid = byClass(card, 'planVerificationGrid');
  assert.ok(grid);
  assert.ok(grid.children.includes(worker.parentNode));
  assert.ok(grid.children.includes(caseName.parentNode));
  assert.ok(grid.children.includes(pathInput.parentNode));
  assert.ok(grid.children.includes(newFileInput.parentNode));

  const state = lib.__entries.get('plan-v1');
  assert.equal(byClass(card, 'planReviewSave').disabled, true);
  worker.value = 'w1';
  worker.onchange();
  caseName.value = 'fee at 100 is free';
  caseName.oninput();
  expected.value = 'fee(100) returns 0 and fee(99) returns 5';
  expected.oninput();
  targets.value = 'tests/fee.test.js\ntests/fee-protection.test.js';
  targets.oninput();
  assert.equal(state.dirty, true);
  assert.equal(byClass(card, 'planReviewApprove').disabled, true);
  assert.equal(byClass(card, 'planReviewSave').disabled, false);
  assert.match(textOf(card), /2 target\(s\)/);
  assert.match(
    textOf(card),
    /node --test --test-reporter=tap tests\/fee\.test\.js tests\/fee-protection\.test\.js/,
  );
  assert.match(
    textOf(card),
    /3 run\(s\) planned\. Up to 8 with 1 repair round\(s\)\./,
  );

  await byClass(card, 'planReviewSave').onclick();
  await flush();
  const patch = requests.find((item) => item.method === 'PATCH');
  assert.ok(patch);
  assert.equal(patch.body.revision, 3);
  assert.deepEqual(patch.body.verification, {
    scope: 'targeted',
    targets: ['tests/fee.test.js', 'tests/fee-protection.test.js'],
    regression: {
      case_id: 'fee-100',
      worker_id: 'w1',
      expected: 'fee(100) returns 0 and fee(99) returns 5',
      path: 'tests/fee.test.js',
      name: 'fee at 100 is free',
      new_file: true,
    },
    reason: 'Boundary 100 is missing from existing tests',
  });
  assert.equal(state.plan.revision, 4);
  assert.equal(state.dirty, false);
  assert.equal(byClass(card, 'planReviewApprove').disabled, false);
});

test('legacy plans omit verification from PATCH and read-only plans show commands', async () => {
  const legacy = {
    session_id: 'plan-legacy',
    status: 'awaiting_review',
    revision: 1,
    assignments: [{ agent_id: 'w1', task: 'Fix fee', acceptance: 'fee is 0' }],
  };
  const { lib, requests } = createPlanSandbox({
    onApi: async (apiPath, body, method) => {
      if (apiPath === 'sessions/plan-legacy/plan' && (method || 'GET') === 'GET') return legacy;
      if (apiPath === 'sessions/plan-legacy/plan' && method === 'PATCH')
        return { ...legacy, revision: 2, assignments: body.assignments };
      return {};
    },
  });
  const parent = new FakeNode('article');
  lib.planReviewMount(
    {
      id: 'plan-legacy',
      workspace: 'C:/work',
      status: 'running',
      plan_status: 'awaiting_review',
      events: [],
      assignment: { lead: { id: 'lead', name: 'Lead' }, reviewer: null, workflow: null },
    },
    parent,
  );
  await flush();
  const card = parent.children[0];
  assert.equal(byClass(card, 'planVerification'), null);
  const task = byClass(card, 'planReviewTask');
  task.value = 'Fix fee and keep tests';
  task.oninput();
  await byClass(card, 'planReviewSave').onclick();
  await flush();
  const patch = requests.find((item) => item.method === 'PATCH');
  assert.equal(Object.hasOwn(patch.body, 'verification'), false);

  const readonly = createPlanSandbox({
    onApi: async (apiPath) => {
      if (apiPath === 'sessions/plan-read/plan') return waitingPlan({ session_id: 'plan-read', status: 'running' });
      if (apiPath.endsWith('/changes')) return { files: [] };
      return {};
    },
  });
  const roParent = new FakeNode('article');
  readonly.lib.planReviewMount(
    {
      id: 'plan-read',
      workspace: 'C:/work',
      status: 'running',
      plan_status: 'running',
      delivery: { suite: 'node', repairs: 0 },
      events: [],
      assignment: { lead: { id: 'lead', name: 'Lead' }, reviewer: null, workflow: null },
    },
    roParent,
  );
  await flush();
  const text = textOf(roParent);
  assert.match(text, /Verification plan/);
  assert.match(text, /Regression case/);
  assert.match(text, /node --test --test-reporter=tap tests\/fee\.test\.js/);
  assert.equal(byClass(roParent, 'planVerificationScope'), null);
});

// --- Composer toggle extension --------------------------------------------

test('review toggle exposes verification mode choices without target selection', () => {
  const doc = makeDocument();
  const nodes = new Map();
  const getNode = (id) => {
    if (!nodes.has(id)) {
      const item = new FakeNode('div', id);
      nodes.set(id, item);
      doc.ids.set(id, item);
    }
    return nodes.get(id);
  };
  getNode('lead').value = 'claude';
  getNode('peer').checked = false;
  getNode('flow').value = '';
  getNode('suite').value = 'node';
  getNode('repairs').value = '0';
  getNode('isolate').checked = true;
  getNode('parallelBuilder').hidden = true;
  const profiles = [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
    { id: 'helper', name: 'Helper', engine: 'claude', enabled: true },
  ];
  const documentListener = new Map();
  const sandbox = {
    document: {
      readyState: 'loading',
      documentElement: { lang: 'en' },
      createElement: (tag) => new FakeNode(tag),
      getElementById: getNode,
      addEventListener(type, fn) {
        documentListener.set(type, fn);
      },
    },
    queueMicrotask,
    console,
    el: getNode,
    node: (tag, text, cls, parent) => {
      const item = new FakeNode(tag);
      item.textContent = text || '';
      item.className = cls || '';
      if (parent) parent.append(item);
      return item;
    },
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (match, name) =>
        Object.hasOwn(values, name) ? String(values[name]) : match,
      ),
    profileEngineName: (engine) =>
      ({ claude: 'Claude Code', codex: 'Codex', api: 'Custom API' })[engine] || engine,
    isApiProfile: () => false,
    catalog: { profiles },
    config: { tools: { claude: true, codex: true, api: true }, workspace: 'C:/work' },
    apiConnections: [],
    busy: false,
    current: null,
    active: () => false,
    preferences: () => {},
    noteTeamManual: () => {},
    module: { exports: {} },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(read('web', 'parallel-team.js'), context, { filename: 'web/parallel-team.js' });
  const teamLib = sandbox.module.exports;
  vm.runInContext(read('web', 'verification.js'), context, { filename: 'web/verification.js' });
  sandbox.module = { exports: {} };
  vm.runInContext(read('web', 'plan-review.js'), context, { filename: 'web/plan-review.js' });
  const planLib = sandbox.module.exports;
  documentListener.get('DOMContentLoaded')();

  getNode('teamModeParallelCoding').dispatchEvent({ type: 'click' });
  const control = byClass(getNode('parallelBuilder'), 'planReviewControl');
  const toggle = walk(control).find((item) => item.id === 'planReviewEnabled');
  const select = walk(control).find((item) => item.id === 'planVerificationMode');
  assert.ok(toggle && select);
  assert.equal(select.parentNode.hidden, true);
  toggle.checked = true;
  toggle.dispatchEvent({ type: 'change' });
  assert.equal(select.parentNode.hidden, false);
  assert.deepEqual(
    select.children.map((item) => item.value),
    ['legacy', 'targeted', 'regression'],
  );
  select.value = 'regression';
  select.dispatchEvent({ type: 'change' });
  assert.equal(teamLib.verificationModeFor('node'), 'regression');
  assert.match(textOf(control), /same test runs on the original commit and the candidate/);

  // Cargo drops regression but keeps targeted; Python stays legacy only.
  getNode('suite').value = 'cargo';
  teamLib.syncParallelTeam();
  assert.equal(teamLib.verificationModeFor('cargo'), 'targeted');
  getNode('suite').value = 'python';
  teamLib.syncParallelTeam();
  assert.equal(select.parentNode.hidden, false);
  assert.equal(select.disabled, true);
  assert.match(textOf(control), /Targeted and regression modes are available for Node\.js and Cargo/);
  planLib.setPlanReviewEnabled(false);
  getNode('teamModeParallelCoding').dispatchEvent({ type: 'click' });
});

// --- Changes dialog recheck and follow-up draft ---------------------------

function createChangesSandbox(initialData, updatedData) {
  const doc = makeDocument();
  const ids = new Map();
  const getNode = (id) => {
    if (!ids.has(id)) {
      const node = new FakeNode(id === 'changesDialog' ? 'dialog' : 'div', id);
      ids.set(id, node);
      doc.ids.set(id, node);
    }
    return ids.get(id);
  };
  const requests = [];
  let recheckAttempt = 0;
  const sandbox = {
    document: doc.document,
    console,
    module: { exports: {} },
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (match, name) =>
        Object.hasOwn(values, name) ? String(values[name]) : match,
      ),
    el: getNode,
    node: (tag, text, cls, parent) => {
      const item = new FakeNode(tag);
      item.textContent = text || '';
      item.className = cls || '';
      if (parent) parent.append(item);
      return item;
    },
    action: (parent, title, fn, cls = '') => {
      const button = new FakeNode('button');
      button.textContent = title;
      button.className = cls;
      button.type = 'button';
      button.onclick = fn;
      if (parent) parent.append(button);
      return button;
    },
    config: { tools: { node: true }, workspace: 'C:/work' },
    selected: 'run-v1',
    current: null,
    busy: false,
    profile: (id) => ({ w2: { id: 'w2', name: 'Worker Two' } })[id] || null,
    profileName: (id) => (id === 'w2' ? 'Worker Two' : id),
    changesModel: review.changesModel,
    deliveryOutcome: review.deliveryOutcome,
    // Helpers and state normally provided by the concatenated browser bundle.
    // `lastRender` is the cached render key that `refreshRunAfterChange` resets.
    lastRender: '',
    fileStatusKey: review.fileStatusKey,
    blockedReasonText: review.blockedReasonText,
    diffModel: review.diffModel,
    changeNextStepKey: review.changeNextStepKey,
    changeConfirm: review.changeConfirm,
    confirm: () => true,
    reviewLastChanges: (id) =>
      id === 'run-v1' && recheckAttempt > 0 ? review.changesModel(updatedData) : null,
    render: () => {},
    task: {
      value: '',
      focus() {},
    },
    references: [],
    busy: false,
    saveDraft: () => {},
    warn: () => {},
    api: async (apiPath, body, method) => {
      requests.push({
        path: apiPath,
        body: body === undefined ? undefined : plain(body),
        method: method || (body !== undefined ? 'POST' : 'GET'),
      });
      if (apiPath === 'sessions/run-v1/changes') return initialData;
      if (apiPath === 'sessions/run-v1/recheck') {
        recheckAttempt += 1;
        if (recheckAttempt === 1) throw Error('Network request failed');
        return updatedData;
      }
      if (apiPath === 'sessions/run-v1') return { id: 'run-v1', events: [] };
      return {};
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(read('web', 'verification.js'), sandbox, { filename: 'web/verification.js' });
  sandbox.Verification = sandbox.module.exports;
  sandbox.module = { exports: {} };
  vm.runInContext(read('web', 'changes.js'), sandbox, { filename: 'web/changes.js' });
  return {
    sandbox,
    requests,
    getNode,
    lib: sandbox.module.exports,
    getRecheckAttempt: () => recheckAttempt,
  };
}

test('changes dialog renders scoped evidence, rechecks once per key and drafts follow-up', async () => {
  const before = {
    status: 'review_ready',
    fingerprint: 'a'.repeat(64),
    revision: 4,
    base_commit: 'b'.repeat(40),
    files: [{ path: 'shipping.js' }, { path: 'tests/fee.test.js', test: true }],
    diff: 'diff --git a/shipping.js b/shipping.js',
    verification: {
      spec: {
        scope: 'targeted',
        targets: ['tests/fee.test.js'],
        regression: {
          case_id: 'fee-100',
          worker_id: 'w2',
          expected: 'fee(100) returns 0',
          path: 'tests/fee.test.js',
          name: 'free shipping at 100',
          new_file: true,
        },
        reason: 'Boundary missing',
      },
      outcome: 'not_reproduced',
      before: 'passed',
      after: 'passed',
      detail: 'The test also passes on the original code.',
      elapsed_ms: 150,
      test_digest: 'abcdef0123456789',
      protected_passed: true,
    },
  };
  const after = {
    ...before,
    verification: {
      ...before.verification,
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      detail: '',
      elapsed_ms: 130,
      test_digest: 'abcdef0123456789',
    },
  };
  const { sandbox, requests, lib, getNode, getRecheckAttempt } = createChangesSandbox(before, after);
  const changesDialog = getNode('changesDialog');
  const run = {
    id: 'run-v1',
    workspace: 'C:/work',
    task: 'Fix fee boundary',
    delivery: {
      suite: 'node',
      repairs: 0,
      check_only: false,
      verification_mode: 'regression',
    },
    status: 'completed',
    events: [{ type: 'delivery', report: { passed: true, tests: 1, command: 'node --test' } }],
    assignment: { lead: { id: 'lead', name: 'Lead' } },
  };
  const openChanges = vm.runInContext('openChanges', sandbox);
  await openChanges(run);
  await flush();
  const body = getNode('changesBody');
  assert.match(textOf(body), /Not reproduced/);
  assert.match(
    textOf(body),
    /Only selected test files run\. The same regression test runs on the original commit and the candidate\./,
  );
  assert.match(textOf(body), /Expected: fee\(100\) returns 0/);
  assert.match(textOf(body), /Member: Worker Two/);
  assert.match(textOf(body), /Assertion failed|Passed/);
  assert.equal(getRecheckAttempt(), 0, 'opening the dialog never starts a recheck');
  const apply = byText(body, 'Apply patch');
  assert.ok(apply);
  assert.equal(apply.disabled, true, 'not_reproduced blocks apply');

  const draftButton = byClass(body, 'verificationDraftFollowup');
  assert.ok(draftButton);
  draftButton.onclick();
  assert.match(sandbox.task.value, /fee\(100\) returns 0/);
  assert.match(sandbox.task.value, /Worker Two/);
  assert.equal(
    requests.some((item) => item.path === 'sessions' && item.method === 'POST'),
    false,
    'follow-up drafting never posts a session',
  );
  assert.equal(changesDialog.open, false);

  // Reopen and test recheck failure/retry with one idempotency key.
  await openChanges(run);
  await flush();
  const recheck = byClass(getNode('changesBody'), 'changesRecheck');
  assert.ok(recheck);
  assert.equal(recheck.disabled, false);
  await recheck.onclick();
  await flush();
  const rechecks = requests.filter((item) => item.path === 'sessions/run-v1/recheck');
  assert.equal(rechecks.length, 1);
  assert.equal(rechecks[0].method, 'POST');
  assert.equal(rechecks[0].body.revision, 4);
  assert.equal(rechecks[0].body.fingerprint, 'a'.repeat(64));
  assert.equal(typeof rechecks[0].body.idempotency_key, 'string');
  assert.match(textOf(getNode('changesBody')), /Network request failed/);

  const retry = byText(getNode('changesBody'), 'Retry');
  assert.ok(retry);
  await retry.onclick();
  await flush();
  const retried = requests.filter((item) => item.path === 'sessions/run-v1/recheck');
  assert.equal(retried.length, 2);
  assert.equal(retried[1].body.idempotency_key, retried[0].body.idempotency_key);
  assert.match(textOf(getNode('changesBody')), /Reproduced and fixed/);
  assert.equal(byText(getNode('changesBody'), 'Apply patch').disabled, false);
});

test('recheck keys are stable per revision and fingerprint', () => {
  const store = fakeStorage();
  const first = changes.recheckIdempotencyKey('run-1', 2, 'abc', store);
  const second = changes.recheckIdempotencyKey('run-1', 2, 'abc', store);
  assert.equal(first, second);
  const nextFingerprint = changes.recheckIdempotencyKey('run-1', 2, 'def', store);
  assert.notEqual(first, nextFingerprint);
  assert.equal(changes.recheckRevision({ revision: 5 }, {}), 5);
  assert.equal(changes.recheckRevision({}, { plan_revision: 7 }), 7);
  assert.equal(
    changes.recheckAvailable(
      { fingerprint: 'abc', status: 'review_ready', verificationRequired: true },
      {},
    ),
    true,
  );
  assert.equal(
    changes.recheckAvailable({ fingerprint: 'abc', status: 'applied', verificationRequired: true }, {}),
    false,
  );
});

// --- Composer integration with the real app and verification global -------

// Load verification.js, review.js and delivery.js in one browser-like context
// and evaluate only the real app.js sessionRequest/submitRun functions. Running
// the full app boot requires dozens of unrelated DOM nodes and side effects.
function createComposerVerificationSandbox() {
  const doc = makeDocument();
  const nodes = new Map();
  const getNode = (id) => {
    if (!nodes.has(id)) {
      const tag = id === 'task' ? 'textarea' : id === 'suite' ? 'select' : 'div';
      const node = new FakeNode(tag, id);
      node.focus = () => {};
      nodes.set(id, node);
      doc.ids.set(id, node);
    }
    return nodes.get(id);
  };
  getNode('lead').value = 'claude';
  getNode('reviewer').value = '';
  getNode('peer').checked = false;
  getNode('flow').value = '';
  getNode('suite').value = 'node';
  getNode('repairs').value = '0';
  getNode('isolate').checked = true;
  doc.document.body = getNode('body');
  doc.document.querySelector = (selector) =>
    getNode(String(selector).replace(/^[.#]/, ''));
  doc.document.querySelectorAll = () => [];
  const runtime = { parallelTeam: true, parallelCoding: true, reviewPlan: true };
  const profiles = [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
    { id: 'helper', name: 'Helper', engine: 'claude', enabled: true },
  ];
  const requests = [];
  const confirms = [];
  let draftKeyCalls = 0;
  const sandbox = {
    document: doc.document,
    console,
    queueMicrotask,
    navigator: { language: 'en-US' },
    innerWidth: 1280,
    setTimeout: () => 0,
    clearTimeout: () => {},
    zhCN: {},
    localStorage: fakeStorage(),
    sessionStorage: fakeStorage(),
    el: getNode,
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (match, name) =>
        Object.hasOwn(values, name) ? String(values[name]) : match,
      ),
    config: {
      workspace: 'C:/work',
      tools: { claude: true, codex: true, api: true },
      lead_agent: 'claude',
      peer_review: false,
    },
    catalog: { revision: 1, profiles, workflows: [] },
    apiConnections: [],
    folders: ['C:/work'],
    references: [],
    allSessions: [],
    threadIndex: { byTurn: new Map() },
    indexSessions: () => {},
    current: null,
    selected: '',
    busy: false,
    epoch: 0,
    pendingHandoff: null,
    task: getNode('task'),
    lead: getNode('lead'),
    reviewer: getNode('reviewer'),
    peer: getNode('peer'),
    flow: getNode('flow'),
    runners: review.verificationCommands,
    active: () => false,
    profile: (id) => profiles.find((person) => person.id === id) || null,
    isApiProfile: () => false,
    profileEngineName: (engine) =>
      ({ claude: 'Claude Code', codex: 'Codex', api: 'Custom API' })[engine] || engine,
    parallelTeamMode: () => runtime.parallelTeam,
    teamIssue: () => '',
    planIssue: () => '',
    readPlanLimits: () => null,
    normalizeParallelRepairs: (value) => {
      const number = Number(value);
      return Number.isFinite(number) ? Math.max(0, Math.min(3, Math.trunc(number))) : 0;
    },
    parallelTeamWorkers: () => ['helper'],
    parallelTeamIssue: () => '',
    parallelTeamSummary: () => '',
    isParallelTeamActive: () => runtime.parallelTeam,
    isParallelCodingActive: () => runtime.parallelCoding,
    isPlanReviewEnabled: () => runtime.reviewPlan,
    planReviewCreateRequested: () =>
      runtime.reviewPlan && runtime.parallelCoding && runtime.parallelTeam,
    shortName: (value) => value,
    sidebar: () => {},
    render: () => {},
    warn: () => {},
    showFiles: () => {},
    navigation: () => {},
    paint: () => {},
    activateProject: () => {},
    renderReferences: () => {},
    updateOrdinaryWarning: () => {},
    ensurePreflight: async () => null,
    openSession: async () => {},
    apiSessionExtras: () => ({}),
    apiFilesPayloadCurrent: () => [],
    apiConsentModel: () => ({ required: false, entries: [] }),
    parallelTeamConsentModel: () => ({ required: false, entries: [] }),
    parallelTeamConnectionRevisions: () => ({}),
    connectionRevisionsFor: () => ({}),
    profileProviderKey: (person) => person?.engine || '',
    agent: (value) => value || '',
    handoffConfirmKey: () => '',
    apiFilesSendConfirmation: () => '',
    // Draft send mocks keep the composer path deterministic and local.
    draftConfirmationPending: () => false,
    allowDraftEditingWhileSending: () => {},
    draftKey: () => 'draft-key-' + ++draftKeyCalls,
    beginDraftSend: () => ({ key: 'draft-key', text: getNode('task').value }),
    draftMatchesSendSnapshot: () => true,
    clearComposerAfterSubmit: () => {},
    finishDraftSend: () => {},
    commitEditorDraft: () => {},
    noteDraftSendUnconfirmed: () => {},
    rememberParallelSubmission: () => {},
    planLimitValues: () => null,
    budgetHasValues: () => false,
    invalidateApiPreview: () => {},
    fetchConnections: async () => {},
    refreshConnectionViews: () => {},
    api: async (apiPath, body, method) => {
      const verb = method || (body !== undefined ? 'POST' : 'GET');
      requests.push({
        url: '/api/' + apiPath,
        init:
          verb === 'GET'
            ? { cache: 'no-store' }
            : {
                method: verb,
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(body ?? {}),
              },
      });
      return { id: 'run-v1', workspace: 'C:/work', status: 'queued', events: [] };
    },
    confirm: (message) => {
      confirms.push(String(message || ''));
      return true;
    },
    module: { exports: {} },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(read('web', 'verification.js'), context, { filename: 'web/verification.js' });
  const verificationLib = sandbox.module.exports;
  sandbox.Verification = verificationLib;
  vm.runInContext(read('web', 'review.js'), context, { filename: 'web/review.js' });
  vm.runInContext(read('web', 'delivery.js'), context, { filename: 'web/delivery.js' });
  // Extract only the composer request/submit functions from the real source so
  // the test exercises the actual production code without app boot side effects.
  const appSource = read('web', 'app.js');
  const sessionStart = appSource.indexOf('function sessionRequest(');
  const sessionEnd = appSource.indexOf('\nfunction submit() {', sessionStart);
  const submitStart = appSource.indexOf('async function submitRun(');
  const submitEnd = appSource.indexOf("\nel('query').oninput", submitStart);
  assert.ok(
    sessionStart >= 0 && sessionEnd > sessionStart && submitStart >= 0 && submitEnd > submitStart,
    'app.js composer function markers moved',
  );
  vm.runInContext(
    appSource.slice(sessionStart, sessionEnd) +
      '\n' +
      appSource.slice(submitStart, submitEnd),
    context,
    { filename: 'web/app.js#composer' },
  );
  return {
    sandbox,
    getNode,
    runtime,
    requests,
    confirms,
    verificationLib,
    submitRun: vm.runInContext('submitRun', context),
    sessionRequest: vm.runInContext('sessionRequest', context),
    checkNotice: vm.runInContext('checkNotice', context),
  };
}

test('composer POST keeps regression and targeted modes scoped and confirms ordinary runs', async () => {
  const harness = createComposerVerificationSandbox();
  const {
    getNode,
    runtime,
    requests,
    confirms,
    verificationLib,
    submitRun,
    sessionRequest,
    checkNotice,
  } = harness;
  const posts = () =>
    requests.filter((item) => item.url === '/api/sessions' && item.init?.method === 'POST');

  // Regression mode on Node: the POST carries the scoped mode and never widens.
  runtime.reviewPlan = true;
  verificationLib.setVerificationMode('regression', 'node');
  getNode('suite').value = 'node';
  getNode('task').value = 'Fix shipping fee boundary';
  const regressionRequest = sessionRequest('Fix shipping fee boundary');
  assert.equal(regressionRequest.verification_mode, 'regression');
  assert.equal(review.needsFullSuiteConfirmation(regressionRequest), false);
  assert.equal(confirms.length, 0);
  await submitRun();
  assert.equal(posts().length, 1);
  let body = JSON.parse(posts()[0].init.body);
  assert.equal(body.verification_mode, 'regression');
  assert.equal(body.review_plan, true);
  assert.deepEqual(body.delivery, { suite: 'node', repairs: 0 });
  assert.equal(Object.hasOwn(body, 'full_suite_confirmed'), false);
  assert.equal(confirms.length, 0, 'regression mode never asks for full-suite confirmation');
  checkNotice();
  assert.match(getNode('checkNotice').textContent, /Targets are chosen in the plan/);
  assert.match(
    getNode('checkNotice').textContent,
    /same regression test runs on the original commit and the candidate/,
  );

  // Targeted mode on Cargo: still scoped, never widened.
  runtime.reviewPlan = true;
  verificationLib.setVerificationMode('targeted', 'cargo');
  getNode('suite').value = 'cargo';
  getNode('task').value = 'Fix shipping integration target';
  const targetedRequest = sessionRequest('Fix shipping integration target');
  assert.equal(targetedRequest.verification_mode, 'targeted');
  assert.equal(review.needsFullSuiteConfirmation(targetedRequest), false);
  await submitRun();
  assert.equal(posts().length, 2);
  body = JSON.parse(posts()[1].init.body);
  assert.equal(body.verification_mode, 'targeted');
  assert.equal(body.delivery.suite, 'cargo');
  assert.equal(Object.hasOwn(body, 'full_suite_confirmed'), false);
  assert.equal(confirms.length, 0, 'targeted mode never asks for full-suite confirmation');

  // Ordinary legacy run: explicit full-suite confirmation still applies.
  runtime.reviewPlan = false;
  verificationLib.setVerificationMode('legacy', 'node');
  getNode('suite').value = 'node';
  getNode('task').value = 'Run the full project suite';
  const ordinaryRequest = sessionRequest('Run the full project suite');
  assert.equal(Object.hasOwn(ordinaryRequest, 'verification_mode'), false);
  assert.equal(review.needsFullSuiteConfirmation(ordinaryRequest), true);
  await submitRun();
  assert.equal(posts().length, 3);
  body = JSON.parse(posts()[2].init.body);
  assert.equal(Object.hasOwn(body, 'verification_mode'), false);
  assert.equal(Object.hasOwn(body, 'review_plan'), false);
  assert.equal(body.full_suite_confirmed, true);
  assert.equal(confirms.length, 1);
  assert.match(confirms[0], /full-suite/);
});

// --- Source guardrails ----------------------------------------------------

test('verification sources stay English, modular and bundled', () => {
  for (const file of [
    'verification.js',
    'verification.css',
    'plan-review.js',
    'parallel-team.js',
    'preflight.js',
    'changes.js',
    'delivery.js',
    'review.js',
  ]) {
    assert.doesNotMatch(read('web', file), /[\u4e00-\u9fff]/, file);
  }
  const assets = read('src', 'app', 'assets.rs');
  assert.ok(assets.includes('web/verification.js'));
  assert.ok(assets.includes('web/verification.css'));
  assert.ok(assets.indexOf('web/verification.js') < assets.indexOf('web/plan-review.js'));
  const verificationSource = read('web', 'verification.js');
  for (const marker of [
    'VerificationSpec',
    'not_reproduced',
    'protected_passed',
    'full-suite',
    'Draft follow-up test',
    'Nothing is sent automatically',
  ]) {
    assert.ok(verificationSource.includes(marker), marker);
  }
  assert.ok(read('web', 'changes.js').includes('/recheck'));
  assert.ok(read('web', 'changes.js').includes('idempotency_key'));
  assert.ok(read('web', 'plan-review.js').includes("'verification'"));
  assert.ok(read('web', 'preflight.js').includes('free_bytes'));
  assert.ok(read('web', 'app.js').includes('full_suite_confirmed'));
  // The browser bundle exposes verification helpers only on the shared global.
  for (const file of ['app.js', 'delivery.js', 'preflight.js']) {
    const source = read('web', file);
    assert.doesNotMatch(source, /typeof verificationModeForRequest/, file);
    assert.ok(source.includes('.verificationModeForRequest'), file);
  }
  // delivery.js reads the mode through globalThis.Verification, either via a
  // local verificationLib alias or directly on the shared global.
  const deliverySource = read('web', 'delivery.js');
  assert.match(
    deliverySource,
    /(?:(?:const|let|var)\s+verificationLib\s*=\s*[^;]*globalThis\.Verification|globalThis\.Verification\.verificationModeForRequest)/,
    'delivery.js',
  );
  assert.ok(deliverySource.includes('.verificationModeForRequest'), 'delivery.js');
  for (const marker of [
    '.planVerification',
    '.planVerificationModeWrap',
    '.verificationEvidence',
    '.verificationGrid',
    '@media (max-width: 650px)',
  ]) {
    assert.ok(read('web', 'verification.css').includes(marker), marker);
  }
});
