// Cover the parallel team composer mode: pure validation and consent helpers,
// DOM state transitions, draft restore and request/markup wiring.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const api = require('../web/api.js');
const { buildThreadIndex } = require('../web/threads.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

const parallelSource = read('web', 'parallel-team.js');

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

  toggle(name, force) {
    const set = this.current();
    const on = force === undefined ? !set.has(name) : !!force;
    if (on) set.add(name);
    else set.delete(name);
    this.node.className = [...set].join(' ');
    return on;
  }

  add(name) {
    this.toggle(name, true);
  }

  remove(name) {
    this.toggle(name, false);
  }

  contains(name) {
    return this.current().has(name);
  }
}

class FakeElement {
  constructor(id, tag = 'div') {
    this.id = id;
    this.tagName = tag.toUpperCase();
    this.className = '';
    this.classList = new FakeClassList(this);
    this.attributes = new Map();
    this.dataset = {};
    this.listeners = new Map();
    this.children = [];
    this.textContent = '';
    this.innerHTML = '';
    this.title = '';
    this.value = '';
    this.type = '';
    this.checked = false;
    this.disabled = false;
    this.hidden = false;
    this.onclick = null;
    this.onchange = null;
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  addEventListener(type, fn) {
    const list = this.listeners.get(type) || [];
    list.push(fn);
    this.listeners.set(type, list);
  }

  append(...items) {
    for (const item of items) {
      if (!item) continue;
      this.children.push(item);
      item.parentNode = this;
    }
  }

  appendChild(item) {
    this.append(item);
    return item;
  }

  replaceChildren(...items) {
    this.children = [];
    this.append(...items);
  }

  dispatchEvent(event) {
    if (!event || !event.type) return false;
    if (event.type === 'click' && this.disabled) return false;
    const handler = this[`on${event.type}`];
    if (typeof handler === 'function') handler.call(this, event);
    for (const fn of this.listeners.get(event.type) || []) fn.call(this, event);
    return true;
  }
}

class FakeEvent {
  constructor(type, options = {}) {
    this.type = type;
    this.bubbles = !!options.bubbles;
  }
}

function makeNode(tag, text, cls, parent) {
  const item = new FakeElement('', tag);
  item.textContent = text || '';
  item.className = cls || '';
  if (parent) parent.append(item);
  return item;
}

function textOf(node) {
  if (!node) return '';
  return [node.textContent || '', ...(node.children || []).map(textOf)].join(' ');
}

function defaultProfiles() {
  return [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true, model: '' },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true, model: '' },
    { id: 'helper', name: 'Helper', engine: 'claude', enabled: true, model: 'sonnet' },
    {
      id: 'api-one',
      name: 'API One',
      engine: 'api',
      enabled: true,
      model: 'gpt-4o',
      connection_id: 'conn-one',
    },
    {
      id: 'api-two',
      name: 'API Two',
      engine: 'api',
      enabled: true,
      model: 'claude-sonnet-4',
      connection_id: 'conn-two',
    },
  ];
}

function defaultConnections() {
  return [
    {
      id: 'conn-one',
      name: 'Gateway One',
      endpoint: 'https://api.one.example/v1/chat',
      protocol: 'openai_chat',
      auth_mode: 'bearer',
      has_key: true,
      enabled: true,
      revision: 3,
    },
    {
      id: 'conn-two',
      name: 'Gateway Two',
      endpoint: 'https://api.two.example/v1/messages',
      protocol: 'anthropic_messages',
      auth_mode: 'api_key',
      has_key: true,
      enabled: true,
      revision: 7,
    },
  ];
}

function createSandbox(options = {}) {
  const ids = [
    'teamBuilder',
    'teamModeSingle',
    'teamModeTeam',
    'teamModeParallel',
    'lead',
    'reviewer',
    'peer',
    'flow',
    'suite',
    'composer',
    'parallelBuilder',
    'parallelWorkers',
    'parallelCount',
    'parallelIssue',
    'parallelNotice',
    'parallelDisclosure',
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, new FakeElement(id)]));
  nodes.lead.value = options.lead || 'claude';
  nodes.peer.checked = false;
  nodes.flow.value = '';
  nodes.suite.value = '';
  nodes.parallelBuilder.hidden = true;
  const profiles = options.profiles || defaultProfiles();
  const connections = options.connections || defaultConnections();
  const calls = { noteTeamManual: 0, preferences: 0 };
  const documentListeners = new Map();
  const document = {
    readyState: 'loading',
    addEventListener(type, fn) {
      documentListeners.set(type, fn);
    },
    createElement(tag) {
      return new FakeElement('', tag);
    },
  };
  const sandbox = {
    document,
    Event: FakeEvent,
    queueMicrotask,
    el: (id) => nodes[id] || null,
    node: makeNode,
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (_, name) => (values[name] === undefined ? '' : values[name])),
    profileEngineName: api.profileEngineName,
    isApiProfile: api.isApiProfile,
    apiProfileIssue: api.apiProfileIssue,
    apiProfileIssueMessage: api.apiProfileIssueMessage,
    apiDestination: api.apiDestination,
    apiEndpointHost: api.apiEndpointHost,
    connectionRevisionsFor: api.connectionRevisionsFor,
    icons: { claude: true, codex: true, api: true },
    icon: (name) => `<svg data-icon="${name}"></svg>`,
    catalog: { profiles },
    config: {
      tools: options.tools || { claude: true, codex: true, api: true },
      workspace: 'C:/work',
    },
    apiConnections: connections,
    busy: false,
    current: null,
    active: () => false,
    noteTeamManual: () => {
      calls.noteTeamManual += 1;
    },
    preferences: () => {
      calls.preferences += 1;
    },
    module: { exports: {} },
  };
  vm.runInNewContext(parallelSource, sandbox, { filename: 'web/parallel-team.js' });
  const ready = documentListeners.get('DOMContentLoaded');
  assert.equal(typeof ready, 'function', 'parallel team waits for DOM ready');
  ready();
  return { sandbox, nodes, profiles, connections, calls, lib: sandbox.module.exports };
}

function chipFor(nodes, id) {
  return nodes.parallelWorkers.children.find((chip) => chip.dataset.profileId === id);
}

test('parallel validation enforces 2-8 distinct enabled workers and incompatible modes', () => {
  const harness = createSandbox();
  const { lib, profiles, connections } = harness;
  const base = {
    leadId: 'claude',
    workerIds: ['codex', 'helper'],
    profiles,
    tools: { claude: true, codex: true, api: true },
    connections,
  };
  assert.equal(lib.parallelTeamIssueModel(base), null);
  assert.equal(lib.parallelTeamIssueModel({ ...base, suite: 'node' }).code, 'suite');
  assert.equal(lib.parallelTeamIssueModel({ ...base, workflowId: 'wf' }).code, 'workflow');
  assert.equal(lib.parallelTeamIssueModel({ ...base, peerReview: true }).code, 'peer');
  assert.equal(lib.parallelTeamIssueModel({ ...base, leadId: 'missing' }).code, 'disabledLead');
  assert.deepEqual(plain(lib.parallelTeamIssueModel({ ...base, workerIds: ['codex'] })), {
    code: 'workersMin',
    values: { min: 2 },
  });
  const many = Array.from({ length: 9 }, (_, index) => ({
    id: 'w' + index,
    name: 'W' + index,
    engine: 'claude',
    enabled: true,
  }));
  const manyIssue = lib.parallelTeamIssueModel({
    ...base,
    profiles: [...profiles, ...many],
    workerIds: many.map((item) => item.id),
  });
  assert.deepEqual(plain(manyIssue), { code: 'workersMax', values: { max: 8 } });
  assert.equal(
    lib.parallelTeamIssueModel({ ...base, workerIds: ['codex', 'codex'] }).code,
    'workersDistinct',
  );
  assert.equal(
    lib.parallelTeamIssueModel({ ...base, workerIds: ['claude', 'helper'] }).code,
    'workersDistinct',
  );
  assert.equal(
    lib.parallelTeamIssueModel({ ...base, workerIds: ['codex', 'ghost'] }).code,
    'workerUnavailable',
  );
  const disabledHelper = profiles.map((person) =>
    person.id === 'helper' ? { ...person, enabled: false } : person,
  );
  assert.equal(
    lib.parallelTeamIssueModel({
      ...base,
      profiles: disabledHelper,
      workerIds: ['codex', 'helper'],
    }).code,
    'workerUnavailable',
  );
  const cliMissing = lib.parallelTeamIssueModel({
    ...base,
    tools: { claude: true, codex: false, api: true },
    workerIds: ['codex', 'helper'],
  });
  assert.deepEqual(plain(cliMissing), { code: 'cliMissing', values: { name: 'Codex' } });
  const missingModel = profiles.map((person) =>
    person.id === 'api-one' ? { ...person, model: '' } : person,
  );
  const apiIssue = lib.parallelTeamIssueModel({
    ...base,
    profiles: missingModel,
    workerIds: ['codex', 'api-one'],
  });
  assert.equal(apiIssue.code, 'apiIssue');
  assert.match(apiIssue.message, /needs a model ID/);

  assert.deepEqual(
    plain(
      lib.parallelNormalizeWorkerIds(
        ['codex', 'claude', 'codex', 'helper', 'missing', 'api-one'],
        'claude',
        profiles,
      ),
    ),
    ['codex', 'helper', 'api-one'],
  );
  assert.deepEqual(
    plain(lib.parallelWorkerCandidates(profiles, 'claude').map((person) => person.id)),
    ['codex', 'helper', 'api-one', 'api-two'],
  );
});

test('parallel consent lists every API destination even when the lead is a CLI agent', () => {
  const harness = createSandbox();
  const { lib, profiles, connections } = harness;
  const byId = (id) => profiles.find((person) => person.id === id);
  const workerModel = lib.parallelTeamConsentModel({
    leadProfile: byId('claude'),
    workerProfiles: [byId('codex'), byId('api-one'), byId('api-two')],
    connections,
  });
  assert.equal(workerModel.required, true);
  assert.deepEqual(plain(workerModel.participants.map((p) => [p.role, p.name, p.host, p.model])), [
    ['worker', 'API One', 'api.one.example', 'gpt-4o'],
    ['worker', 'API Two', 'api.two.example', 'claude-sonnet-4'],
  ]);
  const workerText = workerModel.entries
    .map((entry) =>
      entry.key.replace(/\{(\w+)\}/g, (_, name) =>
        entry.values[name] === undefined ? '' : entry.values[name],
      ),
    )
    .join('\n');
  assert.match(workerText, /No agent can read or change project files/);
  assert.match(workerText, /API One/);
  assert.match(workerText, /api\.one\.example/);
  assert.match(workerText, /gpt-4o/);
  assert.match(workerText, /API Two/);
  assert.match(workerText, /api\.two\.example/);
  assert.match(workerText, /claude-sonnet-4/);
  assert.match(workerText, /Worker API destination:/);
  assert.match(workerText, /Send this request to every API destination above\?/);

  const leadModel = lib.parallelTeamConsentModel({
    leadProfile: byId('api-one'),
    workerProfiles: [byId('api-two')],
    connections,
  });
  assert.deepEqual(plain(leadModel.participants.map((p) => p.role)), ['lead', 'worker']);
  assert.match(leadModel.entries[1].key, /Lead API destination:/);
  assert.match(leadModel.entries[2].key, /Worker API destination:/);

  const cliOnly = lib.parallelTeamConsentModel({
    leadProfile: byId('claude'),
    workerProfiles: [byId('codex'), byId('helper')],
    connections,
  });
  assert.equal(cliOnly.required, false);
  assert.deepEqual(plain(cliOnly.entries), []);
});

test('parallel connection revisions cover every API participant and skip CLI agents', () => {
  const harness = createSandbox();
  const { lib, profiles, connections } = harness;
  const involved = [
    profiles.find((person) => person.id === 'claude'),
    profiles.find((person) => person.id === 'api-one'),
    profiles.find((person) => person.id === 'api-two'),
    profiles.find((person) => person.id === 'helper'),
  ];
  assert.deepEqual(plain(lib.parallelTeamConnectionRevisions(involved, connections)), {
    'conn-one': 3,
    'conn-two': 7,
  });
  assert.deepEqual(
    plain(
      lib.parallelTeamConnectionRevisions(
        [profiles.find((person) => person.id === 'claude')],
        connections,
      ),
    ),
    {},
  );
});

test('parallel markup exposes the third mode, chips and context-only flow', () => {
  const html = read('web', 'index.html');
  for (const id of [
    'teamModeParallel',
    'parallelBuilder',
    'parallelPipeline',
    'parallelWorkers',
    'parallelCount',
    'parallelIssue',
    'parallelDisclosure',
    'parallelNotice',
  ]) {
    assert.match(html, new RegExp('id="' + id + '"'), id);
  }
  assert.equal((html.match(/class="teamModeOption"/g) || []).length, 3);
  for (const label of [
    'Parallel team',
    'Automatic split',
    'Lead plans the subtasks',
    'Concurrent analysis',
    'Workers run in parallel',
    'Lead synthesis',
    'Lead combines the results',
    'Workers (2–8)',
    'Context only: agents analyze the supplied task and references. No agent can read or change project files.',
  ]) {
    assert.ok(html.includes('data-t="' + label + '"'), label);
  }
  assert.match(html, /data-label="Parallel workers"/);
  const css = read('web', 'parallel-team.css');
  for (const marker of [
    '.parallelPipeline',
    '.parallelChip',
    '.parallelDest',
    '#composer.parallel-active #apiNotice',
    '@media (max-width: 420px)',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
});

test('workbench wiring pins all API participants and confirms parallel requests', () => {
  const app = read('web', 'app.js');
  const team = read('web', 'team.js');
  for (const marker of [
    'parallel_ids',
    'peer_review: false',
    'reviewer_id: null',
    'workflow_id: null',
    'delivery: null',
    'connection_revisions',
    'parallelTeamConnectionRevisions',
    'parallelTeamConsentModel',
    'parallel: parallelTeamMode()',
    'parallelWorkers',
    'restoreParallelTeamDraft',
    'resetParallelTeam',
    'parallelTeamIssue',
    'apiConsentModel({',
  ]) {
    assert.ok(app.includes(marker), marker);
  }
  for (const marker of [
    'teamModeParallel',
    'is-parallel',
    'syncParallelTeam',
    'isParallelTeamActive',
    'deactivateParallelTeam',
  ]) {
    assert.ok(team.includes(marker), marker);
  }
  assert.ok(team.includes('Parallel team'));
});

test('selecting workers updates count, issue, notice and manual state safely', () => {
  const harness = createSandbox();
  const { sandbox, nodes, lib, calls } = harness;
  nodes.peer.checked = true;
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });

  assert.equal(lib.isParallelTeamActive(), true);
  assert.equal(nodes.peer.checked, false, 'parallel mode turns off sequential review');
  assert.equal(nodes.parallelBuilder.hidden, false);
  assert.equal(nodes.teamModeParallel.getAttribute('aria-pressed'), 'true');
  assert.ok(nodes.composer.classList.contains('parallel-active'));
  assert.ok(calls.noteTeamManual >= 1);
  assert.equal(nodes.parallelWorkers.children.length, 4);
  const names = textOf(nodes.parallelWorkers);
  for (const name of ['Codex', 'Helper', 'API One', 'API Two']) {
    assert.ok(names.includes(name), name);
  }
  assert.equal(chipFor(nodes, 'claude'), undefined, 'lead is not offered as a worker');
  assert.equal(nodes.parallelCount.textContent, '0 of 8 selected');
  assert.equal(nodes.parallelIssue.hidden, false);
  assert.match(nodes.parallelIssue.textContent, /Select at least 2 workers/);
  assert.match(lib.parallelTeamIssue(), /Select at least 2 workers/);
  assert.match(lib.parallelTeamSummary(), /Claude Code splits the task/);
  assert.equal(lib.parallelTeamSummary().includes('0 workers'), true);

  chipFor(nodes, 'codex').dispatchEvent({ type: 'click' });
  chipFor(nodes, 'helper').dispatchEvent({ type: 'click' });
  assert.deepEqual(plain(lib.parallelTeamWorkers()), ['codex', 'helper']);
  assert.equal(nodes.parallelCount.textContent, '2 of 8 selected');
  assert.equal(nodes.parallelIssue.hidden, true);
  assert.equal(lib.parallelTeamIssue(), '');
  assert.equal(chipFor(nodes, 'codex').getAttribute('aria-pressed'), 'true');
  assert.ok(chipFor(nodes, 'codex').children.some((child) => textOf(child).includes('✓')));
  assert.match(lib.parallelTeamSummary(), /2 workers run concurrently/);
  assert.ok(calls.preferences >= 3);

  chipFor(nodes, 'api-one').dispatchEvent({ type: 'click' });
  assert.equal(nodes.parallelNotice.hidden, false);
  const notice = textOf(nodes.parallelNotice);
  assert.match(notice, /API destinations for this parallel team/);
  assert.match(notice, /Read-only analysis/);
  assert.match(notice, /API One/);
  assert.match(notice, /Gateway One/);
  assert.match(notice, /api\.one\.example/);
  assert.match(notice, /gpt-4o/);
  assert.match(notice, /Worker/);
  assert.ok(!notice.includes('Claude Code'), 'CLI lead is not an API destination');

  // Selecting the lead as a worker is impossible and the chip is not rendered.
  assert.equal(chipFor(nodes, 'claude'), undefined);

  // Suite selection blocks the mode with a visible issue instead of dispatching.
  nodes.suite.value = 'node';
  lib.syncParallelTeam();
  assert.equal(nodes.parallelIssue.hidden, false);
  assert.match(nodes.parallelIssue.textContent, /analysis-only/);
  nodes.suite.value = '';
  lib.syncParallelTeam();
  assert.equal(nodes.parallelIssue.hidden, true);

  // Turning sequential review on exits parallel mode.
  nodes.peer.checked = true;
  lib.syncParallelTeam();
  assert.equal(lib.isParallelTeamActive(), false);
  assert.equal(nodes.parallelBuilder.hidden, true);
  assert.ok(!nodes.composer.classList.contains('parallel-active'));

  // A workflow selection also exits the parallel mode.
  nodes.peer.checked = false;
  sandbox.preferences = () => {
    calls.preferences += 1;
  };
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelTeamActive(), true);
  nodes.flow.value = 'review-flow';
  lib.syncParallelTeam();
  assert.equal(lib.isParallelTeamActive(), false);
});

test('parallel workers stay within 2-8, prune edits and lock while busy', () => {
  const extra = Array.from({ length: 9 }, (_, index) => ({
    id: 'extra-' + index,
    name: 'Extra ' + index,
    engine: 'claude',
    enabled: true,
    model: '',
  }));
  const harness = createSandbox({ profiles: [...defaultProfiles(), ...extra] });
  const { sandbox, nodes, profiles, lib } = harness;
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });
  const candidates = lib.parallelWorkerCandidates(profiles, 'claude');
  assert.ok(candidates.length >= 9);
  for (const person of candidates.slice(0, 8)) {
    chipFor(nodes, person.id).dispatchEvent({ type: 'click' });
  }
  assert.equal(lib.parallelTeamWorkers().length, 8);
  assert.equal(nodes.parallelCount.textContent, '8 of 8 selected');
  const ninth = chipFor(nodes, candidates[8].id);
  assert.equal(ninth.disabled, true);
  ninth.dispatchEvent({ type: 'click' });
  assert.equal(lib.parallelTeamWorkers().length, 8);

  // Leading with a selected worker removes it from the worker list.
  nodes.lead.value = candidates[0].id;
  lib.syncParallelTeam();
  assert.equal(lib.parallelTeamWorkers().includes(candidates[0].id), false);
  assert.equal(lib.parallelTeamWorkers().length, 7);
  assert.equal(chipFor(nodes, candidates[0].id), undefined, 'lead is excluded from chips');

  // Disabling a selected worker prunes it without dispatching stale ids.
  const selected = lib.parallelTeamWorkers()[0];
  const person = profiles.find((item) => item.id === selected);
  person.enabled = false;
  lib.syncParallelTeam();
  assert.equal(lib.parallelTeamWorkers().includes(selected), false);

  // Busy/locked composer disables worker toggles.
  sandbox.busy = true;
  lib.syncParallelTeam();
  for (const chip of nodes.parallelWorkers.children) assert.equal(chip.disabled, true);
  sandbox.busy = false;
  lib.syncParallelTeam();

  // API worker with a missing key shows its issue instead of sending.
  const apiPerson = profiles.find((item) => item.id === 'api-one');
  apiPerson.connection_id = 'missing-conn';
  lib.syncParallelTeam();
  assert.match(lib.parallelTeamIssue(), /needs a connection/i);
});

test('draft restore and reset preserve parallel selection without stale modes', () => {
  const harness = createSandbox();
  const { sandbox, nodes, lib } = harness;
  nodes.peer.checked = true;
  const restored = lib.restoreParallelTeamDraft({
    parallel: true,
    parallelWorkers: ['helper', 'api-one', 'claude', 'missing', 'helper'],
  });
  assert.equal(restored, true);
  assert.equal(lib.isParallelTeamActive(), true);
  assert.equal(nodes.peer.checked, false);
  assert.deepEqual(plain(lib.parallelTeamWorkers()), ['helper', 'api-one']);
  assert.deepEqual(plain(lib.parallelTeamDraftState()), {
    active: true,
    workers: ['helper', 'api-one'],
  });
  lib.syncParallelTeam();
  assert.equal(nodes.parallelBuilder.hidden, false);
  assert.equal(nodes.parallelCount.textContent, '2 of 8 selected');
  assert.equal(chipFor(nodes, 'helper').getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.parallelIssue.hidden, true);
  assert.match(textOf(nodes.parallelNotice), /API One/);

  // A workflow on the draft prevents restoring the parallel mode.
  nodes.flow.value = 'review-flow';
  assert.equal(
    lib.restoreParallelTeamDraft({
      parallel: true,
      parallelWorkers: ['codex', 'helper'],
    }),
    false,
  );
  assert.equal(lib.isParallelTeamActive(), false);

  nodes.flow.value = '';
  lib.resetParallelTeam();
  assert.equal(lib.isParallelTeamActive(), false);
  assert.deepEqual(plain(lib.parallelTeamWorkers()), []);
  assert.deepEqual(plain(lib.parallelTeamDraftState()), { active: false, workers: [] });
  sandbox.busy = false;
});

test('API lead appears in the parallel destination notice and consent', () => {
  const harness = createSandbox({ lead: 'api-one' });
  const { nodes, lib, profiles, connections } = harness;
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });
  chipFor(nodes, 'codex').dispatchEvent({ type: 'click' });
  chipFor(nodes, 'helper').dispatchEvent({ type: 'click' });
  const notice = textOf(nodes.parallelNotice);
  assert.match(notice, /API One/);
  assert.match(notice, /Gateway One/);
  assert.match(notice, /api\.one\.example/);
  assert.match(notice, /gpt-4o/);
  assert.match(notice, /Lead/);
  const model = lib.parallelTeamConsentModel({
    leadProfile: profiles.find((person) => person.id === 'api-one'),
    workerProfiles: [profiles.find((person) => person.id === 'codex')],
    connections,
  });
  assert.equal(model.required, true);
  assert.equal(model.participants[0].role, 'lead');
});

// Load the real app.js plus parallel-team.js for the composer restore path.
// Other view modules are replaced by the smallest hooks app.js calls.
function createWorkbenchSandbox(options = {}) {
  const profiles = options.profiles || defaultProfiles();
  const connections = options.connections || defaultConnections();
  const nodes = {};
  const documentListeners = new Map();
  const storage = () => {
    const values = new Map();
    return {
      getItem: (key) => (values.has(key) ? values.get(key) : null),
      setItem: (key, value) => values.set(key, String(value)),
      removeItem: (key) => values.delete(key),
    };
  };
  const getNode = (id) => {
    if (!nodes[id]) {
      nodes[id] = new FakeElement(id);
      if (id === 'task') nodes[id].focus = () => {};
    }
    return nodes[id];
  };
  getNode('lead').value = options.lead || 'claude';
  getNode('peer').checked = false;
  getNode('flow').value = '';
  getNode('suite').value = '';
  getNode('repairs').value = '1';
  // manager.js exposes these select elements as globals used by app.js.
  const reviewerNode = getNode('reviewer');
  const flowNode = getNode('flow');
  const document = {
    readyState: 'loading',
    documentElement: new FakeElement('html'),
    body: new FakeElement('body'),
    addEventListener(type, fn) {
      const list = documentListeners.get(type) || [];
      list.push(fn);
      documentListeners.set(type, list);
    },
    createElement(tag) {
      return new FakeElement('', tag);
    },
    querySelector(selector) {
      if (selector === 'article') return getNode('article');
      return getNode(selector.replace(/^[.#]/, ''));
    },
    querySelectorAll() {
      return [];
    },
    getElementById(id) {
      return getNode(id);
    },
  };
  const requests = [];
  let responseRecord = null;
  const calls = { noteTeamManual: 0 };
  const catalog = { revision: 1, profiles, workflows: [] };
  const sandbox = {
    document,
    Event: FakeEvent,
    console,
    queueMicrotask,
    setTimeout: () => 0,
    clearTimeout: () => {},
    localStorage: storage(),
    sessionStorage: storage(),
    navigator: { language: 'en-US' },
    innerWidth: 1280,
    confirm: () => true,
    zhCN: {},
    catalog,
    reviewer: reviewerNode,
    flow: flowNode,
    apiConnections: connections,
    folders: ['C:/work'],
    collapsed: new Set(),
    page: 'chat',
    liveParent: null,
    references: [],
    threadIndex: buildThreadIndex([]),
    allSessions: [],
    profile: (id) => profiles.find((person) => person.id === id) || null,
    enabled: () => profiles.filter((person) => person.enabled),
    isApiProfile: api.isApiProfile,
    apiProfileIssue: api.apiProfileIssue,
    apiProfileIssueMessage: api.apiProfileIssueMessage,
    profileEngineName: api.profileEngineName,
    apiDestination: api.apiDestination,
    apiEndpointHost: api.apiEndpointHost,
    connectionRevisionsFor: api.connectionRevisionsFor,
    profilesCanPair: (left, right) => !!left && !!right && left.id !== right.id,
    sameModelReview: () => false,
    icons: { claude: true, codex: true, api: true },
    icon: (name) => `<svg data-icon="${name}"></svg>`,
    node: makeNode,
    sidebar: () => {},
    render: () => {},
    showFiles: () => {},
    navigation: () => {},
    paint: () => {},
    activateProject: () => {},
    renderReferences: () => {},
    checkNotice: () => {},
    noteTeamManual: () => {
      calls.noteTeamManual += 1;
    },
    fetch: async (url, init) => {
      requests.push({ url, init });
      return { status: 200, ok: true, statusText: 'OK', json: async () => responseRecord };
    },
  };
  sandbox.indexSessions = (rows) => {
    sandbox.threadIndex = buildThreadIndex(rows);
    sandbox.allSessions = rows;
  };
  sandbox.conversation = (id) => sandbox.threadIndex.byTurn.get(id) || [];
  sandbox.draftKey = () => 'draft';
  sandbox.selectors = (id, review, workflow) => {
    const chosen = (catalog.workflows || []).find((flow) => flow.id === workflow);
    getNode('flow').value = chosen ? chosen.id : '';
    const available = profiles.filter((person) => person.enabled);
    const leadId = chosen?.lead || id;
    getNode('lead').value = available.some((person) => person.id === leadId)
      ? leadId
      : available[0]?.id || '';
    const leadProfile = profiles.find((person) => person.id === getNode('lead').value);
    const reviewerOptions = available.filter(
      (person) => person.id !== leadProfile?.id && sandbox.profilesCanPair(leadProfile, person),
    );
    const reviewerId = chosen?.reviewer || review;
    getNode('reviewer').value = reviewerOptions.some((person) => person.id === reviewerId)
      ? reviewerId
      : reviewerOptions[0]?.id || '';
    if (chosen) getNode('peer').checked = !!chosen.reviewer;
    else if (!getNode('reviewer').value) getNode('peer').checked = false;
    if (typeof sandbox.preferences === 'function') sandbox.preferences();
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(parallelSource, context, { filename: 'web/parallel-team.js' });
  vm.runInContext(read('web', 'app.js'), context, { filename: 'web/app.js' });
  for (const ready of documentListeners.get('DOMContentLoaded') || []) ready();
  vm.runInContext(
    `globalThis.draftKey = () =>
       conversation(selected)[0]?.id || selected || 'draft:' + config.workspace;
     globalThis.__workbench = {
       drafts,
       parallelSubmissions,
       restoreDraft,
       configureSession,
       parallelWorkersFromEvents,
       parallelTeamForRecord,
       rememberParallelSubmission,
       submitRun,
       preferences,
       setState(next) {
         if (Object.hasOwn(next, 'config')) config = next.config;
         if (Object.hasOwn(next, 'selected')) selected = next.selected;
         if (Object.hasOwn(next, 'current')) current = next.current;
         if (Object.hasOwn(next, 'busy')) busy = next.busy;
       },
     };`,
    context,
  );
  return {
    sandbox,
    nodes,
    getNode,
    profiles,
    calls,
    requests,
    workbench: sandbox.__workbench,
    setFetchRecord: (record) => {
      responseRecord = record;
    },
  };
}

const WORKBENCH_CONFIG = {
  tools: { claude: true, codex: true, api: true },
  workspace: 'C:/work',
  lead_agent: 'claude',
  peer_review: false,
};

test('queued parallel submit keeps its team and reload derives workers from events', async () => {
  const harness = createWorkbenchSandbox();
  const { sandbox, getNode, workbench, requests, setFetchRecord } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelWorkers: ['codex', 'helper'],
  });
  getNode('task').value = 'Compare both modules.';
  const record = {
    id: 'parallel-queued',
    workspace: 'C:/work',
    task: 'Compare both modules.',
    status: 'queued',
    parent_id: null,
    peer_review: false,
    events: [],
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  };
  setFetchRecord(record);

  await workbench.submitRun();

  assert.equal(requests.length, 1);
  assert.deepEqual(JSON.parse(requests[0].init.body).parallel_ids, ['codex', 'helper']);
  assert.equal(sandbox.isParallelTeamActive(), true, 'queued response keeps parallel mode');
  assert.deepEqual(plain(sandbox.parallelTeamWorkers()), ['codex', 'helper']);
  assert.equal(getNode('lead').value, 'claude');
  assert.equal(getNode('peer').checked, false);
  assert.ok(getNode('composer').classList.contains('parallel-active'));

  // Reload history has no RAM submission and derives stable turn order.
  const reload = createWorkbenchSandbox();
  reload.workbench.setState({
    config: WORKBENCH_CONFIG,
    selected: 'parallel-running',
    current: null,
  });
  const events = [
    {
      type: 'parallel',
      phase: 'plan',
      state: 'completed',
      agent: 'claude',
      name: 'Claude Code',
      task: 'Plan the review',
      at_ms: 1,
      turn: 1,
    },
    {
      type: 'parallel',
      phase: 'worker',
      state: 'completed',
      agent: 'helper',
      name: 'Helper',
      task: 'Check helpers',
      at_ms: 5,
      turn: 3,
    },
    {
      type: 'parallel',
      phase: 'worker',
      state: 'running',
      agent: 'codex',
      name: 'Codex',
      task: 'Check codex',
      at_ms: 3,
      turn: 2,
    },
    {
      type: 'parallel',
      phase: 'worker',
      state: 'queued',
      agent: 'helper',
      name: 'Helper',
      task: 'Check helpers',
      at_ms: 2,
      turn: 3,
    },
  ];
  const running = {
    id: 'parallel-running',
    workspace: 'C:/work',
    status: 'running',
    peer_review: false,
    events,
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  };
  reload.workbench.restoreDraft(running);
  assert.equal(reload.sandbox.isParallelTeamActive(), true, 'running record shows its team');
  assert.deepEqual(plain(reload.sandbox.parallelTeamWorkers()), ['codex', 'helper']);
  assert.equal(reload.getNode('lead').value, 'claude');

  // An explicit saved draft still owns the composer mode.
  const completed = { ...running, id: 'parallel-draft', status: 'completed' };
  reload.workbench.setState({ selected: 'parallel-draft' });
  reload.workbench.drafts.set('parallel-draft', {
    text: 'Draft follow-up',
    references: [],
    lead: 'claude',
    review: false,
    reviewer: 'codex',
    workflow: '',
    suite: '',
    repairs: '1',
    parallel: false,
    parallelWorkers: [],
  });
  reload.workbench.restoreDraft(completed);
  assert.equal(reload.sandbox.isParallelTeamActive(), false);
  assert.equal(reload.getNode('task').value, 'Draft follow-up');

  // New tasks and nonparallel records must not inherit a stale parallel team.
  reload.workbench.drafts.clear();
  reload.workbench.setState({ selected: '', current: null });
  reload.sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelWorkers: ['codex', 'helper'],
  });
  reload.workbench.restoreDraft(null);
  assert.equal(reload.sandbox.isParallelTeamActive(), false);
  assert.deepEqual(plain(reload.sandbox.parallelTeamWorkers()), []);

  const single = {
    id: 'single-task',
    workspace: 'C:/work',
    status: 'completed',
    peer_review: false,
    events: [],
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  };
  reload.workbench.setState({ selected: 'single-task' });
  reload.sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelWorkers: ['codex', 'helper'],
  });
  reload.workbench.restoreDraft(single);
  assert.equal(reload.sandbox.isParallelTeamActive(), false);
});

test('parallel history never invents missing participants or auto-sends', () => {
  const harness = createWorkbenchSandbox();
  const { sandbox, profiles, getNode, workbench } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: 'parallel-history', current: null });
  const record = {
    id: 'parallel-history',
    workspace: 'C:/work',
    status: 'completed',
    peer_review: false,
    events: [
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'codex',
        name: 'Codex',
        task: 'Check codex',
        at_ms: 2,
        turn: 2,
      },
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'helper',
        name: 'Helper',
        task: 'Check helpers',
        at_ms: 3,
        turn: 3,
      },
    ],
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  };
  profiles.find((person) => person.id === 'helper').enabled = false;
  workbench.restoreDraft(record);
  assert.equal(sandbox.isParallelTeamActive(), true);
  assert.deepEqual(plain(sandbox.parallelTeamWorkers()), ['codex']);
  assert.equal(getNode('send').disabled, true, 'incomplete parallel team cannot send');

  // A disabled recorded lead is not replaced by another agent.
  const noLead = createWorkbenchSandbox();
  noLead.workbench.setState({
    config: WORKBENCH_CONFIG,
    selected: 'parallel-nolead',
    current: null,
  });
  noLead.profiles.find((person) => person.id === 'claude').enabled = false;
  noLead.workbench.restoreDraft(record);
  assert.equal(noLead.sandbox.isParallelTeamActive(), false);
  assert.deepEqual(plain(noLead.sandbox.parallelTeamWorkers()), []);
});
