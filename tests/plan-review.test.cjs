// Focused coverage for plan review (P0-01/P0-02) and plan evidence (P1-01):
// toggle/payload wiring, editable chat card actions, conflicts, timers,
// recovery, idempotent approval, trace statuses and evidence comparison.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const review = require('../web/review.js');
const chatTrace = require('../web/chat-trace.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

const planReviewSource = read('web', 'plan-review.js');
const parallelTeamSource = read('web', 'parallel-team.js');

class FakeClassList {
  constructor(node) {
    this.node = node;
  }

  current() {
    return new Set(
      String(this.node.className || '')
        .split(/\s+/)
        .filter(Boolean),
    );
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
    this.listeners = new Map();
    this.onclick = null;
    this.oninput = null;
    this.onfocus = null;
    this.onblur = null;
    this.onchange = null;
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

function flush() {
  return new Promise((resolve) => setImmediate(resolve)).then(
    () => new Promise((resolve) => setImmediate(resolve)),
  );
}

function createPlanReviewSandbox(options = {}) {
  const doc = makeDocument();
  const requests = [];
  const storage = fakeStorage();
  const apiImpl =
    options.api ||
    (async (path, body, method) => {
      if (options.plan && path.endsWith('/plan') && (method || 'GET') === 'GET')
        return options.plan;
      if (options.onApi) return options.onApi(path, body, method);
      return {};
    });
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
        { id: 'w1', name: 'Worker One', engine: 'api' },
        { id: 'w2', name: 'Worker Two', engine: 'api' },
      ],
    },
    allSessions: options.allSessions || [],
    sessionStorage: storage,
    localStorage: storage,
    active: options.active || (() => false),
    current: options.current ?? null,
    isParallelCodingActive: options.isParallelCodingActive || (() => false),
    planEvidenceModel: options.planEvidenceModel,
    api: async (path, body, method) => {
      requests.push({
        path,
        body: body === undefined ? undefined : plain(body),
        method: method || (body !== undefined ? 'POST' : 'GET'),
      });
      return apiImpl(path, body, method);
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(planReviewSource, sandbox, { filename: 'web/plan-review.js' });
  sandbox.__requests = requests;
  sandbox.__lib = sandbox.module.exports;
  return sandbox;
}

function waitingPlan(extra = {}) {
  return {
    session_id: 'plan-1',
    status: 'awaiting_review',
    revision: 1,
    assignments: [
      { agent_id: 'w1', task: 'Fix shipping fee', acceptance: 'fee(100) returns 0' },
      { agent_id: 'w2', task: 'Update cart total', acceptance: null },
    ],
    deadline_ms: Date.now() + 120000,
    budget: {
      limits: { max_seconds: 300, max_agent_calls: 8, max_reported_tokens: 10000 },
      elapsed_ms: 5000,
      calls: 2,
      reported_tokens: 1200,
      missing_usage: 0,
    },
    ...extra,
  };
}

function record(id, status = 'awaiting_review', extra = {}) {
  return {
    id,
    workspace: 'C:/work',
    task: 'Ship the fix',
    status: 'running',
    plan_status: status,
    events: [],
    assignment: { lead: { id: 'lead', name: 'Lead' }, reviewer: null, workflow: null },
    ...extra,
  };
}

function buttonByText(root, text) {
  return walk(root).find(
    (item) => item.tagName === 'BUTTON' && textOf(item).trim() === text,
  );
}

function buttonByClass(root, cls) {
  return searchNodes(root, '.' + cls)[0] || null;
}

// --- Toggle state and create payload --------------------------------------

test('plan review toggle drives review_plan only for automatic project parallel coding', () => {
  const planReview = require('../web/plan-review.js');
  planReview.setPlanReviewEnabled(false);
  const previousCoding = globalThis.isParallelCodingActive;
  const previousTeam = globalThis.isParallelTeamActive;
  try {
    globalThis.isParallelCodingActive = () => false;
    globalThis.isParallelTeamActive = () => false;
    assert.equal(planReview.isPlanReviewEnabled(), false);
    assert.equal(planReview.planReviewCreateRequested(), false);
    assert.deepEqual(review.sessionRequestExtras({ suite: 'node', checkOnly: false }), {
      isolate: true,
    });

    planReview.setPlanReviewEnabled(true);
    assert.equal(planReview.isPlanReviewEnabled(), true);
    assert.equal(planReview.planReviewCreateRequested(), false);
    assert.deepEqual(review.sessionRequestExtras({ suite: 'node', checkOnly: false }), {
      isolate: true,
    });

    globalThis.isParallelCodingActive = () => true;
    globalThis.isParallelTeamActive = () => true;
    assert.equal(planReview.planReviewCreateRequested(), true);
    assert.deepEqual(review.sessionRequestExtras({ suite: 'node', checkOnly: false }), {
      isolate: true,
      review_plan: true,
    });
    assert.deepEqual(review.sessionRequestExtras({ suite: 'node', checkOnly: true }), {});
    assert.deepEqual(
      review.sessionRequestExtras({
        suite: 'node',
        checkOnly: false,
        isolate: false,
        limits: { max_agent_calls: 4 },
      }),
      { isolate: false, limits: { max_agent_calls: 4 }, review_plan: true },
    );
    // Explicit false from a draft or caller never sends the flag.
    assert.deepEqual(
      review.sessionRequestExtras({ suite: 'node', checkOnly: false, planReview: false }),
      { isolate: true },
    );

    planReview.setPlanReviewEnabled(false);
    assert.deepEqual(review.sessionRequestExtras({ suite: 'node', checkOnly: false }), {
      isolate: true,
    });
  } finally {
    planReview.setPlanReviewEnabled(false);
    if (previousCoding === undefined) delete globalThis.isParallelCodingActive;
    else globalThis.isParallelCodingActive = previousCoding;
    if (previousTeam === undefined) delete globalThis.isParallelTeamActive;
    else globalThis.isParallelTeamActive = previousTeam;
  }
});

test('parallel coding composer inserts the review-plan toggle and relabels send', () => {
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
  getNode('suite').value = '';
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
  vm.runInContext(parallelTeamSource, context, { filename: 'web/parallel-team.js' });
  const teamLib = sandbox.module.exports;
  sandbox.module = { exports: {} };
  vm.runInContext(planReviewSource, context, { filename: 'web/plan-review.js' });
  const planLib = sandbox.module.exports;
  documentListener.get('DOMContentLoaded')();

  getNode('teamModeParallelCoding').dispatchEvent({ type: 'click' });
  assert.equal(teamLib.isParallelCodingActive(), true);
  const control = searchNodes(getNode('parallelBuilder'), '.planReviewControl')[0];
  assert.ok(control, 'review-plan control is created dynamically');
  assert.equal(control.hidden, false);
  assert.match(textOf(control), /Review plan first/);
  assert.match(textOf(control), /Off: the team starts in one step/);
  const input = walk(control).find((item) => item.id === 'planReviewEnabled');
  assert.ok(input);
  assert.equal(input.checked, false);

  input.checked = true;
  input.dispatchEvent({ type: 'change' });
  assert.equal(planLib.isPlanReviewEnabled(), true);
  assert.equal(planLib.planReviewCreateRequested(), true);
  assert.match(textOf(control), /The lead reads the project and uses budget/);
  assert.match(textOf(control), /Other members are not called until you approve/);
  const send = getNode('send');
  assert.ok(send.classList.contains('plan-review-send'));
  const label = buttonByClass(send, 'planReviewSendLabel');
  assert.ok(label);
  assert.equal(label.textContent, 'Generate plan');
  assert.equal(send.title, 'Generate plan');
  const consent = teamLib.parallelTeamConsentModel({
    leadProfile: profiles[0],
    workerProfiles: [profiles[1], profiles[2]],
    connections: [],
    coding: true,
  });
  assert.ok(
    consent.entries.some((entry) => entry.key.includes('Workers are not called until you approve')),
  );

  // The toggle is only offered for automatic project parallel coding.
  getNode('teamModeParallel').dispatchEvent({ type: 'click' });
  assert.equal(teamLib.isParallelCodingActive(), false);
  assert.equal(control.hidden, true);
  assert.equal(buttonByClass(send, 'planReviewSendLabel'), null);
  assert.equal(send.classList.contains('plan-review-send'), false);
  assert.equal(planLib.isPlanReviewEnabled(), true, 'preference survives mode switches');

  getNode('teamModeParallelCoding').dispatchEvent({ type: 'click' });
  assert.equal(control.hidden, false);
  assert.equal(input.checked, true);
  assert.equal(buttonByClass(send, 'planReviewSendLabel').textContent, 'Generate plan');
  planLib.setPlanReviewEnabled(false);
});

// --- Pure budget/countdown helpers ----------------------------------------

test('budget view shows consumed calls, reported usage, remaining limits and countdown', () => {
  const planReview = require('../web/plan-review.js');
  const now = 200000;
  const plan = waitingPlan({
    deadline_ms: now + 125000,
    budget: {
      limits: { max_seconds: 300, max_agent_calls: 8, max_reported_tokens: 10000 },
      elapsed_ms: 5000,
      calls: 3,
      reported_tokens: 2400,
      missing_usage: 1,
    },
  });
  const view = planReview.planBudgetView(plan, now);
  assert.equal(view.calls, 3);
  assert.equal(view.reportedTokens, 2400);
  assert.equal(view.callsLeft, 5);
  assert.equal(view.tokensUnknown, true);
  assert.equal(view.tokensLeft, null);
  assert.equal(view.countdown, '2:05');
  assert.equal(view.expired, false);
  assert.equal(planReview.budgetTimeText(view), 'Time left: 2:05');
  const expired = planReview.planBudgetView(plan, now + 130000);
  assert.equal(expired.expired, true);
  assert.equal(planReview.budgetTimeText(expired), 'Deadline passed');
  assert.equal(planReview.formatPlanCountdown(0), '0:00');
  assert.equal(planReview.formatPlanCountdown(3723000), '1:02:03');
});

// --- Editable chat plan card ----------------------------------------------

test('plan card edits, resets, saves and approves the saved revision', async () => {
  const plan = waitingPlan();
  let currentPlan = plan;
  const sandbox = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-1/plan' && (method || 'GET') === 'GET') return currentPlan;
      if (path === 'sessions/plan-1/plan' && method === 'PATCH') {
        currentPlan = {
          ...currentPlan,
          revision: currentPlan.revision + 1,
          assignments: body.assignments.map((item) => ({
            ...item,
            acceptance: item.acceptance.trim() ? item.acceptance : null,
          })),
        };
        return currentPlan;
      }
      if (path === 'sessions/plan-1/plan/approve') {
        return {
          ...currentPlan,
          status: 'starting',
          execution_id: 'exec-1',
        };
      }
      if (path === 'sessions/plan-1') return record('plan-1', 'starting');
      return {};
    },
  });
  const lib = sandbox.__lib;
  const parent = new FakeNode('article');
  const rec = record('plan-1');
  const section = lib.planReviewMount(rec, parent);
  assert.ok(section);
  await flush();
  assert.equal(sandbox.__requests[0].path, 'sessions/plan-1/plan');
  assert.equal(sandbox.__requests[0].method, 'GET');
  const card = buttonByClass(parent, 'planReviewCard') || parent.children[0];
  assert.match(textOf(card), /Plan awaiting review/);
  assert.match(textOf(card), /Revision 1/);
  assert.match(textOf(card), /Worker One/);
  assert.match(textOf(card), /Worker Two/);
  assert.match(textOf(card), /Acceptance missing/);
  assert.match(textOf(card), /Calls used: 2 \/ 8/);
  assert.match(textOf(card), /Reported tokens: 1200 \/ 10000/);
  assert.match(textOf(card), /Calls left: 6/);
  assert.match(textOf(card), /Time left:/);

  const tasks = searchNodes(card, '.planReviewTask');
  const acceptances = searchNodes(card, '.planReviewAcceptance');
  assert.equal(tasks.length, 2);
  assert.equal(acceptances.length, 2);
  // Editable assignments render into textarea values, not textContent.
  assert.equal(tasks[0].value, 'Fix shipping fee');
  assert.equal(acceptances[0].value, 'fee(100) returns 0');
  assert.equal(tasks[1].value, 'Update cart total');
  assert.equal(acceptances[1].value, '');
  assert.equal(acceptances[1].placeholder, 'Add acceptance criteria');
  const approveBefore = buttonByClass(card, 'planReviewApprove');
  assert.equal(approveBefore.disabled, false);
  assert.equal(buttonByClass(card, 'planReviewSave').disabled, true);

  // Editing blocks approval until the newer revision is saved.
  tasks[1].value = 'Update cart total and add compatibility test';
  tasks[1].onfocus();
  tasks[1].oninput();
  acceptances[1].value = 'Compatibility tests cover fee(100) and total(42)';
  acceptances[1].oninput();
  const state = lib.__entries.get('plan-1');
  assert.equal(state.dirty, true);
  const saveButton = buttonByClass(card, 'planReviewSave');
  assert.equal(saveButton.disabled, false);
  assert.equal(buttonByClass(card, 'planReviewApprove').disabled, true);
  assert.match(textOf(card), /Save changes before approving/);

  // Background polls must not replace the textarea while editing.
  const synced = lib.planReviewSync({
    ...rec,
    updated_at_ms: 99,
    events: [{ type: 'run_started', run_dir: 'r', transcript_path: 't' }],
  });
  assert.ok(synced);
  assert.equal(searchNodes(card, '.planReviewTask')[1], tasks[1]);
  assert.equal(tasks[1].value, 'Update cart total and add compatibility test');
  tasks[1].onblur();

  // Reset restores the saved assignments without any request.
  const beforeReset = sandbox.__requests.length;
  buttonByClass(card, 'planReviewReset').onclick();
  assert.equal(sandbox.__requests.length, beforeReset);
  assert.equal(state.dirty, false);
  assert.equal(searchNodes(card, '.planReviewTask')[1].value, 'Update cart total');
  assert.equal(searchNodes(card, '.planReviewAcceptance')[1].value, '');

  // Edit again and save a new revision.
  const editTasks = searchNodes(card, '.planReviewTask');
  const editAcceptances = searchNodes(card, '.planReviewAcceptance');
  editTasks[1].value = 'Update cart total and add compatibility test';
  editTasks[1].oninput();
  editAcceptances[1].value = 'Compatibility tests cover fee(100) and total(42)';
  editAcceptances[1].oninput();
  buttonByClass(card, 'planReviewSave').onclick();
  await flush();
  const patch = sandbox.__requests.find((item) => item.method === 'PATCH');
  assert.ok(patch);
  assert.equal(patch.path, 'sessions/plan-1/plan');
  assert.equal(patch.body.revision, 1);
  assert.ok(!Object.hasOwn(patch.body, 'review_plan'));
  assert.deepEqual(
    patch.body.assignments.map((item) => [item.agent_id, item.task, item.acceptance]),
    [
      ['w1', 'Fix shipping fee', 'fee(100) returns 0'],
      ['w2', 'Update cart total and add compatibility test', 'Compatibility tests cover fee(100) and total(42)'],
    ],
  );
  assert.match(textOf(parent), /Revision 2/);
  assert.equal(state.dirty, false);

  // Approval sends the saved revision and an idempotency key.
  const approve = buttonByClass(parent, 'planReviewApprove');
  assert.equal(approve.disabled, false);
  await approve.onclick();
  await flush();
  const approval = sandbox.__requests.find((item) => item.path === 'sessions/plan-1/plan/approve');
  assert.ok(approval);
  assert.equal(approval.method, 'POST');
  assert.equal(approval.body.revision, 2);
  assert.equal(typeof approval.body.idempotency_key, 'string');
  assert.ok(approval.body.idempotency_key.length > 6);
  assert.match(textOf(parent), /Plan approved/);
  assert.match(textOf(parent), /Starting approved plan/);
  assert.match(textOf(parent), /Execution exec-1/);
  assert.equal(buttonByClass(parent, 'planReviewApprove'), null);
});

test('stale save shows a conflict, keeps edits and reloads only on request', async () => {
  const remotePlan = waitingPlan({
    revision: 2,
    assignments: [
      { agent_id: 'w1', task: 'Remote shipping task', acceptance: 'Remote acceptance' },
      { agent_id: 'w2', task: 'Remote cart task', acceptance: null },
    ],
  });
  let getCount = 0;
  const sandbox = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-1/plan' && (method || 'GET') === 'GET') {
        getCount += 1;
        return getCount === 1 ? waitingPlan() : remotePlan;
      }
      if (path === 'sessions/plan-1/plan' && method === 'PATCH') {
        const error = Error('Plan revision is 2; reload before saving.');
        error.status = 409;
        error.data = { ...remotePlan, error: error.message };
        throw error;
      }
      return {};
    },
  });
  const lib = sandbox.__lib;
  const parent = new FakeNode('article');
  const rec = record('plan-1');
  lib.planReviewMount(rec, parent);
  await flush();
  const task = searchNodes(parent, '.planReviewTask')[0];
  task.value = 'Local edit that must survive';
  task.oninput();
  buttonByClass(parent, 'planReviewSave').onclick();
  await flush();
  const state = lib.__entries.get('plan-1');
  assert.ok(state.conflict);
  assert.equal(state.conflict.revision, 2);
  assert.match(textOf(parent), /changed or is no longer awaiting review/);
  assert.match(textOf(parent), /Current revision: 2/);
  assert.equal(searchNodes(parent, '.planReviewTask')[0].value, 'Local edit that must survive');
  assert.equal(buttonByClass(parent, 'planReviewSave').disabled, true);
  assert.equal(buttonByClass(parent, 'planReviewApprove').disabled, true);

  const reload = buttonByClass(parent, 'planReviewReload');
  assert.ok(reload);
  await reload.onclick();
  await flush();
  assert.equal(state.conflict, null);
  assert.equal(state.plan.revision, 2);
  assert.equal(searchNodes(parent, '.planReviewTask')[0].value, 'Remote shipping task');
  assert.equal(buttonByClass(parent, 'planReviewApprove').disabled, false);
});

test('approval retries reuse one idempotency key and busy conflicts stay retryable', async () => {
  let approveCalls = 0;
  const sandbox = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-1/plan' && (method || 'GET') === 'GET') return waitingPlan();
      if (path === 'sessions/plan-1/plan/approve') {
        approveCalls += 1;
        if (approveCalls === 1) {
          const error = Error('Project is busy. The plan remains awaiting review.');
          error.status = 409;
          error.data = {
            ...waitingPlan(),
            error: error.message,
          };
          throw error;
        }
        if (approveCalls === 2) throw Error('Network request failed');
        return {
          ...waitingPlan(),
          status: 'starting',
          execution_id: 'exec-9',
        };
      }
      if (path === 'sessions/plan-1') return record('plan-1', 'starting');
      return {};
    },
  });
  const lib = sandbox.__lib;
  const parent = new FakeNode('article');
  lib.planReviewMount(record('plan-1'), parent);
  await flush();
  const state = lib.__entries.get('plan-1');

  // Busy project leaves the plan awaiting review with a retryable button.
  await buttonByClass(parent, 'planReviewApprove').onclick();
  await flush();
  assert.equal(state.conflict, null);
  assert.match(textOf(parent), /Project is busy/);
  assert.equal(buttonByClass(parent, 'planReviewApprove').disabled, false);

  // Network failure keeps the same idempotency key for the retry.
  await buttonByClass(parent, 'planReviewApprove').onclick();
  await flush();
  assert.match(textOf(parent), /Network request failed/);
  const firstKey = sandbox.__requests.filter((item) => item.path === 'sessions/plan-1/plan/approve')[0]
    .body.idempotency_key;
  assert.equal(buttonByClass(parent, 'planReviewApprove').disabled, false);
  await buttonByClass(parent, 'planReviewApprove').onclick();
  await flush();
  const approvals = sandbox.__requests.filter(
    (item) => item.path === 'sessions/plan-1/plan/approve',
  );
  assert.equal(approvals.length, 3);
  assert.ok(approvals.every((item) => item.body.idempotency_key === firstKey));
  assert.match(textOf(parent), /Starting approved plan/);
  assert.match(textOf(parent), /Execution exec-9/);
});

test('card refuses approval on load errors or empty plans and cancels explicitly', async () => {
  const broken = createPlanReviewSandbox({
    onApi: async (path) => {
      if (path === 'sessions/plan-bad/plan') {
        const error = Error('Plan service unavailable');
        error.status = 500;
        throw error;
      }
      return {};
    },
  });
  const parent = new FakeNode('article');
  broken.__lib.planReviewMount(record('plan-bad', 'awaiting_review'), parent);
  await flush();
  assert.match(textOf(parent), /Plan service unavailable/);
  assert.equal(buttonByClass(parent, 'planReviewApprove'), null);
  assert.ok(buttonByClass(parent, 'planReviewRetry'));

  const empty = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-empty/plan' && (method || 'GET') === 'GET')
        return { session_id: 'plan-empty', status: 'awaiting_review', revision: 1, assignments: [] };
      return {};
    },
  });
  const emptyParent = new FakeNode('article');
  empty.__lib.planReviewMount(record('plan-empty', 'awaiting_review'), emptyParent);
  await flush();
  assert.equal(buttonByClass(emptyParent, 'planReviewApprove').disabled, true);
  await empty.__lib.__approvePlan(empty.__lib.__entries.get('plan-empty'));
  assert.equal(
    empty.__requests.some((item) => item.path.endsWith('/approve')),
    false,
    'empty plans never post approval',
  );

  const cancellable = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-cancel/plan' && (method || 'GET') === 'GET')
        return waitingPlan({ session_id: 'plan-cancel' });
      if (path === 'sessions/plan-cancel/cancel') return {};
      if (path === 'sessions/plan-cancel') return record('plan-cancel', 'cancelled');
      return {};
    },
  });
  const cancelParent = new FakeNode('article');
  cancellable.__lib.planReviewMount(record('plan-cancel', 'awaiting_review'), cancelParent);
  await flush();
  await buttonByClass(cancelParent, 'planReviewCancel').onclick();
  await flush();
  const cancelCall = cancellable.__requests.find((item) =>
    item.path.endsWith('/cancel'),
  );
  assert.ok(cancelCall);
  assert.equal(cancelCall.method, 'POST');
  assert.match(textOf(cancelParent), /Plan cancelled/);
  assert.equal(buttonByClass(cancelParent, 'planReviewCancel'), null);
  assert.equal(buttonByClass(cancelParent, 'planReviewApprove'), null);
  assert.equal(
    cancellable.__requests.some((item) => item.path.includes('/approve')),
    false,
  );
});

test('plan card recovers after refresh from the session list and expires by deadline', async () => {
  const plan = waitingPlan({
    deadline_ms: Date.now() - 1000,
  });
  const sandbox = createPlanReviewSandbox({
    allSessions: [{ id: 'plan-refresh', plan_status: 'awaiting_review' }],
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-refresh/plan' && (method || 'GET') === 'GET')
        return { ...plan, session_id: 'plan-refresh' };
      return {};
    },
  });
  const lib = sandbox.__lib;
  const parent = new FakeNode('article');
  // Session detail omitted plan_status; the list row still recovers the card.
  const rec = record('plan-refresh', 'awaiting_review');
  delete rec.plan_status;
  lib.planReviewMount(rec, parent);
  await flush();
  assert.match(textOf(parent), /Worker One/);
  assert.match(textOf(parent), /Deadline passed/);
  assert.equal(buttonByClass(parent, 'planReviewApprove').disabled, true);
  assert.equal(sandbox.__requests[0].path, 'sessions/plan-refresh/plan');
});

test('expired or invalidated plans explain the reason and show read-only evidence', async () => {
  const sandbox = createPlanReviewSandbox({
    onApi: async (path, body, method) => {
      if (path === 'sessions/plan-invalid/plan' && (method || 'GET') === 'GET')
        return waitingPlan({
          session_id: 'plan-invalid',
          status: 'invalidated',
          reason: 'Project commit changed since the plan was generated. Generate a new plan.',
        });
      if (path === 'sessions/plan-invalid/changes') return { files: [] };
      return {};
    },
    planEvidenceModel: review.planEvidenceModel,
  });
  const parent = new FakeNode('article');
  sandbox.__lib.planReviewMount(record('plan-invalid', 'awaiting_review'), parent);
  await flush();
  assert.match(textOf(parent), /Plan invalidated/);
  assert.match(textOf(parent), /Project commit changed since the plan was generated/);
  assert.equal(buttonByClass(parent, 'planReviewApprove'), null);
  assert.match(textOf(parent), /Plan evidence/);
});

// --- Trace statuses --------------------------------------------------------

test('chat trace shows awaiting, approved, cancelled and invalidated plan steps', () => {
  const base = {
    id: 'run-plan',
    workspace: 'C:/work',
    status: 'running',
    created_at_ms: 100,
    updated_at_ms: 200,
    events: [{ type: 'run_started', run_dir: 'r', transcript_path: 't' }],
  };
  const waiting = chatTrace.buildChatTrace({
    record: { ...base, plan_status: 'awaiting_review' },
    rows: [{ ...base, plan_status: 'awaiting_review' }],
    now: 300,
  });
  assert.equal(waiting.planStatus, 'awaiting_review');
  assert.equal(waiting.planStatusLabel, 'Plan awaiting review');
  const waitingStep = waiting.steps.find((step) => step.kind === 'plan');
  assert.ok(waitingStep);
  assert.equal(waitingStep.title, 'Plan awaiting review');
  assert.equal(waitingStep.brief, 'Plan awaiting review');
  assert.match(waitingStep.detail, /Workers start only after you approve/);

  const invalidated = chatTrace.buildChatTrace({
    record: {
      ...base,
      plan_status: 'invalidated',
      plan_reason: 'Project commit changed.',
    },
    rows: [],
    now: 300,
  });
  const invalidStep = invalidated.steps.find((step) => step.kind === 'plan');
  assert.equal(invalidStep.title, 'Plan invalidated');
  assert.equal(invalidStep.failed, true);
  assert.match(invalidStep.detail, /Project commit changed/);

  const history = chatTrace.buildChatTrace({
    record: {
      ...base,
      status: 'cancelled',
      plan_status: 'cancelled',
      events: [
        { type: 'run_started', run_dir: 'r', transcript_path: 't' },
        { type: 'plan_status', status: 'awaiting_review' },
        { type: 'plan_status', status: 'approved' },
        { type: 'plan_status', status: 'cancelled' },
      ],
    },
    rows: [],
    now: 300,
  });
  const titles = history.steps.filter((step) => step.kind === 'plan').map((step) => step.title);
  assert.deepEqual(plain(titles), ['Plan awaiting review', 'Plan approved', 'Plan cancelled']);
  assert.equal(history.planStatusLabel, 'Plan cancelled');
});

// --- Evidence comparison (P1-01) ------------------------------------------

test('plan evidence links contributors, shared files, dropped files and repairs without false passes', () => {
  const plan = waitingPlan({ revision: 3 });
  const recordWithEvidence = {
    id: 'plan-1',
    status: 'completed',
    plan_status: 'approved',
    assignment: { lead: { id: 'lead', name: 'Lead' }, reviewer: null, workflow: null },
    events: [
      {
        type: 'parallel',
        phase: 'repair',
        state: 'completed',
        agent: 'w2',
        task: 'repair round 1: unique patch owner w2 for cart.js; files: cart.js',
        turn: 4,
        verified: true,
      },
      {
        type: 'delivery',
        attempt: 1,
        phase: 'test',
        report: { passed: true, command: 'node --test', tests: 12 },
      },
    ],
  };
  const model = review.planEvidenceModel({
    plan,
    record: recordWithEvidence,
    changes: {
      files: [
        { path: 'shipping.js' },
        { path: 'cart.js' },
        { path: 'tests/cart.test.js' },
      ],
    },
    attribution: {
      paths: ['shipping.js', 'cart.js'],
      contributors: {
        'shipping.js': ['w1', 'lead'],
        'cart.js': ['w2'],
        'old.js': ['w1'],
      },
    },
    checks: [{ agent_ids: ['w1'], passed: true, label: 'Shipping boundary check' }],
    profiles: [
      { id: 'w1', name: 'Worker One' },
      { id: 'w2', name: 'Worker Two' },
      { id: 'lead', name: 'Lead' },
    ],
  });
  const w1 = model.assignments.find((item) => item.agent_id === 'w1');
  const w2 = model.assignments.find((item) => item.agent_id === 'w2');
  assert.equal(w1.name, 'Worker One');
  assert.equal(w1.status, 'evidenced');
  assert.equal(w1.statusKey, 'Has evidence');
  assert.deepEqual(plain(w1.files.map((file) => file.path)), ['shipping.js']);
  assert.equal(w1.files[0].shared, true);
  assert.deepEqual(plain(w1.files[0].contributors.map((person) => person.id)), ['w1', 'lead']);
  assert.deepEqual(plain(w1.droppedFiles), ['old.js']);
  assert.equal(w1.checks.length, 1);
  assert.equal(w1.repairs.length, 0);

  // The global passing suite never promotes an unlinked assignment.
  assert.equal(w2.status, 'unchecked');
  assert.equal(w2.statusKey, 'Pending check');
  assert.deepEqual(plain(w2.files.map((file) => file.path)), ['cart.js']);
  assert.equal(w2.checks.length, 0);
  assert.equal(w2.repairs.length, 1);
  assert.equal(w2.repairs[0].verified, true);
  assert.equal(w2.repairs[0].files[0], 'cart.js');
  assert.equal(model.globalChecks.length, 1);
  assert.equal(model.globalChecks[0].passed, true);
  assert.deepEqual(plain(model.unattributedFiles), ['tests/cart.test.js']);
});

test('plan evidence marks only explicit failures as failed and defaults old sessions to pending', () => {
  const model = review.planEvidenceModel({
    assignments: [
      { agent_id: 'w1', task: 'Fix fee' },
      { agent_id: 'w2', task: 'Add compat test' },
    ],
    changes: { files: [{ path: 'shipping.js' }, { path: 'cart.js' }] },
    attribution: {
      paths: ['shipping.js', 'cart.js'],
      contributors: { 'shipping.js': ['w1'], 'cart.js': ['w2'] },
    },
    checks: [
      { agent_ids: ['w2'], passed: false, label: 'Compatibility check' },
      { agent_ids: ['w1'], passed: true, label: 'Fee check' },
    ],
    repairs: [
      { agent_id: 'w1', files: ['shipping.js'], verified: false, failure: 'Recheck failed' },
    ],
  });
  const w1 = model.assignments.find((item) => item.agent_id === 'w1');
  const w2 = model.assignments.find((item) => item.agent_id === 'w2');
  assert.equal(w1.status, 'failed');
  assert.equal(w1.statusKey, 'Failed');
  assert.equal(w2.status, 'failed');

  // Missing attribution/checks never turns into a pass even if files exist.
  const missing = review.planEvidenceModel({
    assignments: [{ agent_id: 'w1', task: 'Legacy task' }],
    changes: { files: [{ path: 'shipping.js' }] },
    checks: [{ passed: true, command: 'node --test' }],
  });
  assert.equal(missing.assignments[0].status, 'unchecked');
  assert.equal(missing.assignments[0].files.length, 0);
  assert.equal(missing.globalChecks.length, 1);
  assert.equal(missing.finalFiles[0].unattributed, true);

  const legacy = review.planEvidenceModel({});
  assert.deepEqual(plain(legacy.assignments), []);
});

// --- Source and asset guardrails ------------------------------------------

test('plan review sources stay English, text-only and wire the chat hooks', () => {
  for (const file of ['plan-review.js', 'plan-review.css', 'chat-trace.js']) {
    assert.doesNotMatch(read('web', file), /[\u4e00-\u9fff]/, file);
  }
  const planSource = read('web', 'plan-review.js');
  assert.doesNotMatch(planSource, /\.innerHTML\s*=/, 'model output is rendered as text nodes');
  for (const marker of [
    'sessions/',
    "'/plan'",
    'idempotency_key',
    'Generate plan',
    'Plan awaiting review',
    'Acceptance missing',
    'Plan evidence',
    'Global checks do not prove every assignment.',
  ]) {
    assert.ok(planSource.includes(marker), marker);
  }
  assert.ok(read('web', 'review.js').includes('review_plan'));
  const chat = read('web', 'chat.js');
  for (const marker of ['planReviewMount', 'planReviewSync', 'planReviewIsEditing']) {
    assert.ok(chat.includes(marker), marker);
  }
  const preflight = read('web', 'preflight.js');
  assert.ok(preflight.includes('syncPlanReviewSendButton'));
  const team = read('web', 'parallel-team.js');
  for (const marker of [
    'planReviewControl',
    'Review plan first',
    'Other members are not called until you approve.',
  ]) {
    assert.ok(team.includes(marker), marker);
  }
  const css = read('web', 'plan-review.css');
  for (const marker of [
    '.planReviewCard',
    '.planReviewControl',
    '.planReviewActions',
    '.planEvidenceRow[data-status=\'evidenced\']',
    '.chatTracePlanStatus',
    '@media (max-width: 600px)',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
});
