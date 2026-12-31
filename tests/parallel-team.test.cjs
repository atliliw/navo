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
      allow_edits: true,
    },
    {
      id: 'api-two',
      name: 'API Two',
      engine: 'api',
      enabled: true,
      model: 'claude-sonnet-4',
      connection_id: 'conn-two',
      allow_edits: true,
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
    'teamModeParallelCoding',
    'lead',
    'reviewer',
    'peer',
    'flow',
    'suite',
    'repairs',
    'isolate',
    'composer',
    'parallelBuilder',
    'parallelPipeline',
    'parallelCodingPipeline',
    'parallelAnalysisNote',
    'parallelCodingNote',
    'parallelWorkers',
    'parallelCount',
    'parallelIssue',
    'parallelNotice',
    'parallelDisclosure',
    'parallelScopeNotice',
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, new FakeElement(id)]));
  nodes.lead.value = options.lead || 'claude';
  nodes.peer.checked = false;
  nodes.flow.value = '';
  nodes.suite.value = '';
  nodes.repairs.value = '1';
  nodes.isolate.checked = true;
  nodes.parallelBuilder.hidden = true;
  nodes.parallelCodingPipeline.hidden = true;
  nodes.parallelCodingNote.hidden = true;
  nodes.parallelScopeNotice.hidden = true;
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
    'teamModeParallelCoding',
    'parallelBuilder',
    'parallelPipeline',
    'parallelCodingPipeline',
    'parallelAnalysisNote',
    'parallelCodingNote',
    'parallelWorkers',
    'parallelCount',
    'parallelIssue',
    'parallelDisclosure',
    'parallelNotice',
  ]) {
    assert.match(html, new RegExp('id="' + id + '"'), id);
  }
  assert.equal((html.match(/class="teamModeOption"/g) || []).length, 4);
  for (const label of [
    'Parallel team',
    'Parallel coding',
    'Automatic split',
    'Lead plans the subtasks',
    'Automatic analysis',
    'Lead reads filtered manifest and plans',
    'Concurrent analysis',
    'Workers run in parallel',
    'Lead synthesis',
    'Lead combines the results',
    'Isolated worktrees',
    'Workers read, edit or create safe files',
    'Merge and resolve',
    'Lead merges the results',
    'Verify before apply',
    'Review, apply and undo',
    'Automatic project scope',
    'Navo uses the isolated snapshot. It shares filtered tracked relative paths, short project metadata excerpts (root manifests and README), and file snippets with the selected team, without absolute paths. Each project-scope lead and worker independently uses iterative search and read requests inside its current budget scope and can search beyond the initial manifest; search results and opened file snippets are shared with the team. No shell tools. The lead analyzes the filtered manifest and splits the task; each worker then edits or creates safe source and test files in its own worktree. The lead merges results and resolves conflicts, then verification runs before you apply. Project files stay unchanged until you apply.',
    'Workers (2–8)',
    'Context only: agents analyze the supplied task and references. No agent can read or change project files.',
    'No approved-file checkboxes: each participant independently uses iterative search and read requests on safe tracked files inside its current budget scope, beyond the initial manifest, and snippets from opened files are shared with the team. Each worker edits or creates safe source and test files in its own isolated Git worktree. The lead merges results and resolves conflicts, then verification runs before you apply. Project files stay unchanged until you apply. Repairs reuse the Repair limit from 0 to 3 (default 0). A failed verification can call the lead or the team member that changed the failing files within the shared budget.',
  ]) {
    assert.ok(html.includes('data-t="' + label + '"'), label);
  }
  assert.match(html, /data-label="Parallel workers"/);
  const css = read('web', 'parallel-team.css');
  for (const marker of [
    '.parallelPipeline',
    '.parallelChip',
    '.parallelDest',
    '.parallelScopeNotice',
    '#composer.parallel-active #apiNotice',
    '@media (max-width: 420px)',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
  // The composer redesign layer loads after the legacy composer styles.
  const assets = read('src', 'app', 'assets.rs');
  assert.ok(assets.includes('web/composer.css'), 'composer stylesheet is bundled');
  assert.ok(
    assets.indexOf('web/composer.css') > assets.indexOf('web/parallel-team.css'),
    'composer layer loads last',
  );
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
  // An unfinished worker selection is presented as a calm hint, not an error.
  assert.equal(nodes.parallelIssue.dataset.code, 'workersMin');
  assert.ok(nodes.parallelIssue.classList.contains('is-hint'));
  assert.match(lib.parallelTeamIssue(), /Select at least 2 workers/);
  assert.match(lib.parallelTeamSummary(), /Claude Code splits the task/);
  assert.equal(lib.parallelTeamSummary().includes('choose 2–8 workers'), true);
  assert.equal(lib.parallelTeamSummary().includes('0 workers'), false);

  chipFor(nodes, 'codex').dispatchEvent({ type: 'click' });
  chipFor(nodes, 'helper').dispatchEvent({ type: 'click' });
  assert.deepEqual(plain(lib.parallelTeamWorkers()), ['codex', 'helper']);
  assert.equal(nodes.parallelCount.textContent, '2 of 8 selected');
  assert.equal(nodes.parallelIssue.hidden, true);
  assert.equal(nodes.parallelIssue.classList.contains('is-hint'), false);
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
  // Blocking validation keeps the error treatment rather than the hint tone.
  assert.equal(nodes.parallelIssue.dataset.code, 'suite');
  assert.equal(nodes.parallelIssue.classList.contains('is-hint'), false);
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
    coding: false,
    workers: ['helper', 'api-one'],
    repairs: '0',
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
  assert.deepEqual(plain(lib.parallelTeamDraftState()), {
    active: false,
    coding: false,
    workers: [],
    repairs: '0',
  });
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
  const calls = { noteTeamManual: 0, confirmMessages: [] };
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
    confirm: (message) => {
      calls.confirmMessages.push(String(message || ''));
      return true;
    },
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
      if (options.preflightResponse && String(url).includes('/api/preflight'))
        return {
          status: 200,
          ok: true,
          statusText: 'OK',
          json: async () => options.preflightResponse,
        };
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
  if (options.preflight) {
    // Load the real budget/preflight modules in bundle order after app.js so
    // submit, drafts and follow-ups exercise the same limit synchronization.
    vm.runInContext(read('web', 'review.js'), context, { filename: 'web/review.js' });
    vm.runInContext(read('web', 'preflight.js'), context, { filename: 'web/preflight.js' });
  }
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
       planLimitValues: () =>
         typeof planLimitValues === 'function' ? planLimitValues() : null,
       applyPlanLimits: (values) =>
         typeof applyPlanLimits === 'function' ? applyPlanLimits(values) : null,
       validatePlanLimits: () =>
         typeof validatePlanLimits === 'function' ? validatePlanLimits() : null,
       readPlanLimits: () =>
         typeof readPlanLimits === 'function' ? readPlanLimits() : null,
       beginPlanHandoff: (handoff) =>
         typeof beginPlanHandoff === 'function' ? beginPlanHandoff(handoff) : null,
       syncParallelBudget: (options) =>
         typeof syncParallelBudget === 'function' ? syncParallelBudget(options) : null,
       planIssue: () => (typeof planIssue === 'function' ? planIssue() : ''),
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

test('parallel coding validation requires Verify and writable API participants', () => {
  const harness = createSandbox();
  const { lib, profiles, connections } = harness;
  const base = {
    leadId: 'claude',
    workerIds: ['codex', 'helper'],
    profiles,
    tools: { claude: true, codex: true, api: true },
    connections,
    coding: true,
  };
  assert.deepEqual(plain(lib.parallelTeamIssueModel({ ...base, suite: '' })), {
    code: 'codingSuite',
  });
  assert.equal(lib.parallelTeamIssueModel({ ...base, suite: 'node' }), null);
  // Ordinary parallel analysis still rejects Verify.
  assert.equal(lib.parallelTeamIssueModel({ ...base, coding: false, suite: 'node' }).code, 'suite');
  // CLI and custom API agents can be combined when the API agent allows edits.
  assert.equal(
    lib.parallelTeamIssueModel({
      ...base,
      suite: 'node',
      workerIds: ['codex', 'api-one'],
    }),
    null,
  );
  // A read-only API lead or worker blocks parallel coding.
  const leadReadOnly = profiles.map((person) =>
    person.id === 'api-one' ? { ...person, allow_edits: false } : person,
  );
  assert.equal(
    lib.parallelTeamIssueModel({
      ...base,
      leadId: 'api-one',
      workerIds: ['codex', 'helper'],
      profiles: leadReadOnly,
      suite: 'node',
    }).code,
    'apiReadOnly',
  );
  assert.equal(
    lib.parallelTeamIssueModel({
      ...base,
      workerIds: ['codex', 'api-one'],
      profiles: leadReadOnly,
      suite: 'node',
    }).code,
    'apiReadOnly',
  );
});

test('parallel coding mode is switchable, explains worktrees and keeps ordinary parallel', () => {
  const harness = createSandbox();
  const { nodes, lib, calls } = harness;
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelTeamActive(), true);
  assert.equal(lib.isParallelCodingActive(), true);
  assert.equal(nodes.teamModeParallelCoding.getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.teamModeParallel.getAttribute('aria-pressed'), 'false');
  assert.equal(nodes.parallelCodingPipeline.hidden, false);
  assert.equal(nodes.parallelPipeline.hidden, true);
  assert.equal(nodes.parallelCodingNote.hidden, false);
  assert.equal(nodes.parallelAnalysisNote.hidden, true);
  assert.equal(nodes.parallelScopeNotice.hidden, false);
  assert.equal(nodes.repairs.value, '0');
  assert.equal(nodes.isolate.checked, true);
  assert.ok(nodes.composer.classList.contains('parallel-active'));
  assert.ok(nodes.composer.classList.contains('parallel-coding-active'));
  assert.match(lib.parallelTeamSummary(), /searches and reads project files/);
  assert.match(lib.parallelTeamSummary(), /edit or create safe files/);
  assert.match(lib.parallelTeamIssue(), /Select Verify to run parallel coding/);

  // Selecting workers includes both CLI and custom API candidates.
  chipFor(nodes, 'codex').dispatchEvent({ type: 'click' });
  chipFor(nodes, 'api-one').dispatchEvent({ type: 'click' });
  assert.deepEqual(plain(lib.parallelTeamWorkers()), ['codex', 'api-one']);
  assert.match(textOf(nodes.parallelNotice), /Automatic project scope/);
  assert.match(textOf(nodes.parallelNotice), /API One/);

  // Choosing ordinary parallel returns to context-only analysis.
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelCodingActive(), false);
  assert.equal(nodes.teamModeParallel.getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.teamModeParallelCoding.getAttribute('aria-pressed'), 'false');
  assert.equal(nodes.parallelPipeline.hidden, false);
  assert.equal(nodes.parallelCodingPipeline.hidden, true);
  assert.equal(nodes.parallelCodingNote.hidden, true);
  assert.match(lib.parallelTeamSummary(), /run concurrently/);
  assert.ok(calls.noteTeamManual >= 2);
});

test('parallel coding consent mentions approved files and worktrees; read-only chips explain', () => {
  const harness = createSandbox();
  const { lib, profiles, connections, nodes } = harness;
  const byId = (id) => profiles.find((person) => person.id === id);
  const model = lib.parallelTeamConsentModel({
    leadProfile: byId('claude'),
    workerProfiles: [byId('codex'), byId('api-one')],
    connections,
    coding: true,
  });
  assert.equal(model.required, true);
  const text = model.entries
    .map((entry) =>
      entry.key.replace(/\{(\w+)\}/g, (_, name) =>
        entry.values[name] === undefined ? '' : entry.values[name],
      ),
    )
    .join('\n');
  assert.match(text, /automatic project discovery/i);
  assert.match(text, /filtered tracked relative paths/i);
  assert.match(text, /project metadata excerpts/i);
  assert.match(text, /file snippets/i);
  assert.match(text, /iterative search and read requests/i);
  assert.match(text, /current budget scope/i);
  assert.match(text, /search beyond the initial manifest/i);
  assert.match(text, /opened file snippets are shared/i);
  assert.match(text, /selected team/i);
  assert.match(text, /no absolute paths/i);
  assert.match(text, /No participant has shell tools/);
  assert.match(text, /edit or create safe source and test files/);
  assert.match(text, /isolated Git worktrees/);
  assert.match(text, /lead merges the results/);
  assert.match(text, /Send this parallel coding request/);
  assert.match(text, /Claude Code, Codex, API One/);
  assert.equal(model.reasons.coding, true);
  assert.equal(model.reasons.projectScope, true);
  // Ordinary parallel keeps its original header and CLI-only requests stay unchecked.
  const ordinary = lib.parallelTeamConsentModel({
    leadProfile: byId('api-one'),
    workerProfiles: [byId('api-two')],
    connections,
  });
  assert.match(ordinary.entries[0].key, /No agent can read or change project files/);
  assert.equal(ordinary.reasons.coding, false);
  const cliCoding = lib.parallelTeamConsentModel({
    leadProfile: byId('claude'),
    workerProfiles: [byId('codex'), byId('helper')],
    connections,
    coding: true,
  });
  assert.equal(cliCoding.required, true, 'coding confirms even with local CLI participants');
  assert.equal(cliCoding.participants.length, 0);
  assert.match(cliCoding.entries[0].key, /filtered tracked relative paths/i);
  assert.match(cliCoding.entries[0].values.names, /Claude Code, Codex, Helper/);
  assert.match(cliCoding.entries.at(-1).key, /automatic project scope/);

  // Read-only API workers are disabled with an explanation in coding mode.
  profiles.find((person) => person.id === 'api-one').allow_edits = false;
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  const chip = chipFor(nodes, 'api-one');
  assert.equal(chip.disabled, true);
  assert.ok(chip.classList.contains('has-issue'));
  assert.match(chip.title, /read-only/i);
});

test('parallel coding auto-selects an unambiguous suite and respects later user changes', () => {
  const harness = createSandbox({
    tools: { claude: true, codex: true, api: true, node: true, cargo: false, python: false },
  });
  const { sandbox, nodes, lib } = harness;
  assert.equal(
    lib.detectedSuiteFromTools({ node: true, cargo: true, python: false }),
    '',
    'multiple available runners are ambiguous',
  );
  assert.equal(lib.detectedSuiteFromTools({ node: false, cargo: true, python: false }), 'cargo');
  assert.equal(lib.parallelCodingSuiteFromPaths(['package.json', 'src/a.js'], {}), 'node');
  assert.equal(
    lib.parallelCodingSuiteFromPaths(['package.json', 'Cargo.toml'], {}),
    '',
    'conflicting project manifests are not auto-selected',
  );
  assert.equal(
    lib.parallelCodingSuiteFromPaths(['pyproject.toml'], { python: false }),
    '',
    'a missing runner is not auto-selected',
  );

  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelCodingActive(), true);
  assert.equal(nodes.suite.value, 'node', 'the only available runner is selected');
  assert.doesNotMatch(lib.parallelTeamIssue(), /Select Verify/);

  // The user remains free to change or turn off the suite.
  nodes.suite.value = '';
  lib.syncParallelTeam();
  assert.equal(nodes.suite.value, '');
  assert.match(lib.parallelTeamIssue(), /Select Verify to run parallel coding/);
  sandbox.busy = false;
});

test('parallel coding detects the suite from tracked manifests when runner tools are ambiguous', async () => {
  const harness = createSandbox({
    tools: { claude: true, codex: true, api: true, node: true, cargo: true, python: true },
  });
  const { sandbox, nodes, lib } = harness;
  sandbox.api = async (path) => {
    assert.match(path, /^sessions\/current\/files\?project=/);
    return [{ path: 'package.json' }, { path: 'src/index.js' }];
  };
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelCodingActive(), true);
  assert.equal(nodes.suite.value, '', 'ambiguous runner availability waits for project detection');
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, 'node', 'root manifest selects the project suite');
  sandbox.busy = false;
});

test('parallel coding recognizes conventional test files and ignores generated directories', () => {
  const { lib } = createSandbox();
  assert.equal(lib.parallelCodingSuiteFromPaths(['cart.js', 'cart.test.js'], {}), 'node');
  assert.equal(lib.parallelCodingSuiteFromPaths(['src/cart.test.mjs'], {}), 'node');
  assert.equal(lib.parallelCodingSuiteFromPaths(['src\\cart.test.cjs'], {}), 'node');
  assert.equal(lib.parallelCodingSuiteFromPaths(['test/helper.js'], {}), 'node');
  assert.equal(lib.parallelCodingSuiteFromPaths(['tests/helper.js'], {}), '');
  assert.equal(lib.parallelCodingSuiteFromPaths(['test_math.py'], {}), 'python');
  assert.equal(lib.parallelCodingSuiteFromPaths(['pkg/math_test.py'], {}), 'python');
  assert.equal(
    lib.parallelCodingSuiteFromPaths(
      [
        'node_modules/pkg/cart.test.js',
        'dist/cart.test.js',
        'build/test_math.py',
        'generated/math_test.py',
        '.venv/test_app.py',
        'vendor/lib/app_test.py',
      ],
      {},
    ),
    '',
    'generated and dependency directories do not count as signals',
  );
  assert.equal(
    lib.parallelCodingSuiteFromPaths(['cart.test.js', 'test_math.py'], {}),
    '',
    'conflicting test conventions are ambiguous',
  );
  assert.equal(
    lib.parallelCodingSuiteFromPaths(['package.json', 'test_math.py'], {}),
    '',
    'a manifest conflicting with test files is ambiguous',
  );
  assert.equal(lib.parallelCodingSuiteFromPaths(['test_math.py'], { python: false }), '');
});

test('parallel coding inspects paths before runner availability and ignores stale workspace lookups', async () => {
  const harness = createSandbox({
    tools: { claude: true, codex: true, api: true, node: true, cargo: false, python: true },
  });
  const { sandbox, nodes, lib } = harness;
  const requests = [];
  sandbox.api = (path) =>
    new Promise((resolve) => {
      requests.push({ path, resolve });
    });
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(nodes.suite.value, '', 'installed runners are not chosen before inspection');
  assert.equal(requests.length, 1);
  assert.equal(
    requests[0].path,
    'sessions/current/files?project=' + encodeURIComponent('C:/work'),
    'file lookup matches the api-files endpoint and selected workspace',
  );
  sandbox.config.workspace = 'C:/other project';
  lib.syncParallelTeam();
  assert.equal(requests.length, 2);
  assert.equal(
    requests[1].path,
    'sessions/current/files?project=' + encodeURIComponent('C:/other project'),
  );
  requests[0].resolve([{ path: 'package.json' }]);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, '', 'stale workspace result is ignored');
  requests[1].resolve([{ path: 'test_cart.py' }]);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, 'python', 'path signals override runner availability');
  sandbox.busy = false;
});

test('parallel coding preserves manual suite overrides across workspace changes', async () => {
  const harness = createSandbox({
    tools: { claude: true, codex: true, api: true, node: true, cargo: true, python: true },
  });
  const { sandbox, nodes, lib } = harness;
  sandbox.api = async () => [{ path: 'package.json' }, { path: 'cart.test.js' }];
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, 'node');
  nodes.suite.value = 'cargo';
  nodes.suite.dispatchEvent(new FakeEvent('change', { bubbles: true }));
  sandbox.config.workspace = 'C:/other';
  lib.syncParallelTeam();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, 'cargo', 'manual selection is preserved');
  nodes.suite.value = '';
  nodes.suite.dispatchEvent(new FakeEvent('change', { bubbles: true }));
  sandbox.config.workspace = 'C:/third';
  lib.syncParallelTeam();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(nodes.suite.value, '', 'manual opt-out is preserved');
  sandbox.busy = false;
});

test('parallel coding draft restore keeps coding mode and resets cleanly', () => {
  const harness = createSandbox();
  const { nodes, lib, sandbox } = harness;
  nodes.peer.checked = true;
  const restored = lib.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'api-one'],
  });
  assert.equal(restored, true);
  assert.equal(lib.isParallelCodingActive(), true);
  lib.syncParallelTeam();
  assert.equal(nodes.parallelScopeNotice.hidden, false);
  assert.equal(nodes.peer.checked, false);
  lib.syncParallelTeam();
  assert.equal(nodes.teamModeParallelCoding.getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.parallelCodingNote.hidden, false);
  assert.deepEqual(plain(lib.parallelTeamDraftState()), {
    active: true,
    coding: true,
    workers: ['codex', 'api-one'],
    repairs: '0',
  });
  // A saved analysis draft must not inherit coding mode.
  lib.restoreParallelTeamDraft({ parallel: true, parallelWorkers: ['codex', 'helper'] });
  assert.equal(lib.isParallelCodingActive(), false);
  lib.deactivateParallelTeam();
  assert.equal(lib.isParallelTeamActive(), false);
  assert.equal(lib.isParallelCodingActive(), false);
  sandbox.busy = false;
});

test('parallel coding reuses the 0-3 repair limit and remembers its own selection', () => {
  const harness = createSandbox();
  const { nodes, lib, profiles, connections } = harness;
  assert.equal(lib.MIN_REPAIRS, 0);
  assert.equal(lib.MAX_REPAIRS, 3);
  assert.equal(lib.normalizeParallelRepairs(undefined), '0');
  assert.equal(lib.normalizeParallelRepairs('2'), '2');
  assert.equal(lib.normalizeParallelRepairs(3), '3');
  assert.equal(lib.normalizeParallelRepairs('4'), '0');
  assert.equal(lib.normalizeParallelRepairs('bad'), '0');

  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(nodes.repairs.value, '0', 'parallel coding defaults to zero repairs');
  nodes.repairs.value = '3';
  nodes.repairs.dispatchEvent(new FakeEvent('change', { bubbles: true }));
  lib.syncParallelTeam();
  assert.equal(nodes.repairs.value, '3', 'sync keeps the selected repair limit');
  assert.equal(lib.parallelTeamDraftState().repairs, '3');

  // Switching to ordinary analysis and back keeps the parallel-specific choice.
  nodes.teamModeParallel.dispatchEvent({ type: 'click' });
  nodes.repairs.value = '1';
  lib.syncParallelTeam();
  nodes.teamModeParallelCoding.dispatchEvent({ type: 'click' });
  assert.equal(lib.isParallelCodingActive(), true);
  assert.equal(nodes.repairs.value, '3');

  const base = {
    leadId: 'claude',
    workerIds: ['codex', 'helper'],
    profiles,
    tools: { claude: true, codex: true, api: true },
    connections,
    coding: true,
    suite: 'node',
  };
  assert.equal(lib.parallelTeamIssueModel({ ...base, repairs: 0 }), null);
  assert.equal(lib.parallelTeamIssueModel({ ...base, repairs: '3' }), null);
  assert.equal(lib.parallelTeamIssueModel({ ...base, repairs: 4 }).code, 'repairsRange');
  assert.equal(lib.parallelTeamIssueModel({ ...base, repairs: 'x' }).code, 'repairsRange');

  const consent = lib.parallelTeamConsentModel({
    leadProfile: profiles.find((person) => person.id === 'claude'),
    workerProfiles: [profiles.find((person) => person.id === 'codex')],
    connections,
    coding: true,
    repairs: 2,
  });
  const text = consent.entries
    .map((entry) =>
      entry.key.replace(/\{(\w+)\}/g, (_, name) =>
        entry.values[name] === undefined ? '' : entry.values[name],
      ),
    )
    .join('\n');
  assert.match(text, /up to 2 repair round/i);
  assert.match(text, /lead or the team member that changed the failing files/i);
  assert.match(text, /Claude Code, Codex/);
  assert.equal(consent.reasons.repairs, 2);
  const off = lib.parallelTeamConsentModel({
    leadProfile: profiles.find((person) => person.id === 'claude'),
    workerProfiles: [profiles.find((person) => person.id === 'codex')],
    connections,
    coding: true,
    repairs: 0,
  });
  assert.match(
    off.entries.map((entry) => entry.key).join('\n'),
    /Automatic repairs: off/,
  );
});

test('parallel coding hides manual file selection while regular API workflows keep the gate', () => {
  const source = read('web', 'api-files.js');
  const nodes = {
    suite: new FakeElement('suite'),
    apiFiles: new FakeElement('apiFiles'),
  };
  nodes.suite.value = 'node';
  const states = {
    coding: false,
    lead: {
      id: 'api-one',
      name: 'API One',
      engine: 'api',
      enabled: true,
      model: 'gpt-4o',
      connection_id: 'conn-one',
      allow_edits: true,
    },
  };
  const sandbox = {
    config: { workspace: 'C:/work' },
    apiConnections: [],
    el: (id) => nodes[id] || null,
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (_, name) => (values[name] === undefined ? '' : values[name])),
    isApiProfile: api.isApiProfile,
    apiProfileIssue: api.apiProfileIssue,
    apiProfileIssueMessage: api.apiProfileIssueMessage,
    apiDestination: api.apiDestination,
    apiFilesKey: api.apiFilesKey,
    apiFilesPayload: api.apiFilesPayload,
    apiFilesIssue: api.apiFilesIssue,
    apiFilesIssueMessage: api.apiFilesIssueMessage,
    connectionEndpoint: () => ({ endpoint: '' }),
    isParallelCodingActive: () => states.coding,
    lead: { value: 'api-one' },
    profile: (id) => (id === states.lead.id ? states.lead : null),
    document: { documentElement: { lang: 'en' } },
    module: { exports: {} },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(source, context, { filename: 'web/api-files.js' });
  vm.runInContext(
    'globalThis.__setApiFilesState = (next) => { apiFilesState = { ...apiFilesState, ...next }; };',
    context,
  );
  // Regular verified API work still requires the previewed approval gate.
  assert.equal(sandbox.apiFilesActive(), true);
  assert.equal(sandbox.apiFilesIssueText(), api.apiFilesIssueMessage('api_files_none'));
  sandbox.__setApiFilesState({
    workspace: 'C:/work',
    paths: ['shipping.js'],
    previews: [],
    previewKey: '',
  });
  assert.equal(sandbox.apiFilesIssueText(), api.apiFilesIssueMessage('api_files_preview'));
  const sha = 'b'.repeat(64);
  const previewKey = api.apiFilesKey('C:/work', ['shipping.js']);
  sandbox.__setApiFilesState({
    paths: ['shipping.js'],
    previews: [{ path: 'shipping.js', sha256: sha, content: 'module.exports = 1;' }],
    previewKey,
  });
  assert.equal(sandbox.apiFilesIssueText(), '');
  assert.deepEqual(plain(sandbox.apiFilesPayloadCurrent()), [{ path: 'shipping.js', sha256: sha }]);
  assert.match(sandbox.apiFilesSendConfirmation(), /approved file/);

  // Parallel coding never shows checkboxes, never gates on a preview and never
  // sends a manual api_files payload.
  states.coding = true;
  assert.equal(sandbox.apiFilesActive(), false);
  assert.equal(sandbox.apiFilesIssueText(), '');
  assert.deepEqual(plain(sandbox.apiFilesPayloadCurrent()), []);
  assert.equal(sandbox.apiFilesSendConfirmation(), '');
  sandbox.renderApiFilesPanel();
  assert.equal(nodes.apiFiles.hidden, true);
  assert.equal(nodes.apiFiles.children.length, 0);

  // Returning to a regular verified API task restores the manual gate.
  states.coding = false;
  assert.equal(sandbox.apiFilesActive(), true);
  assert.equal(sandbox.apiFilesIssueText(), '');
});

test('parallel coding submit sends project_scope with verified isolated delivery for CLI and API', async () => {
  const harness = createWorkbenchSandbox();
  const { sandbox, getNode, workbench, requests, calls, setFetchRecord } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'api-one'],
  });
  // Even if a stale manual selection exists, parallel coding must not send it.
  sandbox.apiFilesPayloadCurrent = () => [{ path: 'shipping.js', sha256: 'c'.repeat(64) }];
  sandbox.apiFilesIssueCode = () => 'api_files_preview';
  sandbox.planIssue = () => '';
  sandbox.ensurePreflight = async () => null;
  getNode('suite').value = 'node';
  getNode('repairs').value = '2';
  getNode('isolate').checked = false;
  getNode('task').value = 'Fix shipping threshold in both modules.';
  const record = {
    id: 'parallel-coding-queued',
    workspace: 'C:/work',
    task: 'Fix shipping threshold in both modules.',
    status: 'queued',
    parent_id: null,
    peer_review: false,
    delivery: { suite: 'node', repairs: 0, check_only: false },
    isolate: true,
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
  const body = JSON.parse(requests[0].init.body);
  assert.deepEqual(body.parallel_ids, ['codex', 'api-one']);
  assert.deepEqual(body.delivery, { suite: 'node', repairs: 2 });
  assert.equal(body.isolate, true);
  assert.equal(body.project_scope, true);
  assert.equal(Object.hasOwn(body, 'api_files'), false);
  assert.equal(body.peer_review, false);
  assert.equal(body.reviewer_id, null);
  assert.equal(body.workflow_id, null);
  assert.equal(body.profile_id, 'claude');
  assert.deepEqual(body.connection_revisions, { 'conn-one': 3 });
  assert.equal(sandbox.isParallelCodingActive(), true);
  assert.equal(getNode('lead').value, 'claude');
  // The confirmation explains automatic project scope and names participants.
  assert.equal(calls.confirmMessages.length, 1);
  assert.match(calls.confirmMessages[0], /automatic project discovery/i);
  assert.match(calls.confirmMessages[0], /filtered tracked relative paths/i);
  assert.match(calls.confirmMessages[0], /no absolute paths/i);
  assert.match(calls.confirmMessages[0], /Claude Code, Codex, API One/);
  assert.match(calls.confirmMessages[0], /API One/);
  assert.match(calls.confirmMessages[0], /up to 2 repair round/i);
  assert.match(calls.confirmMessages[0], /lead or the team member that changed the failing files/i);

  // Missing Verify blocks submission before fetch; no approved-file gate applies.
  const blocked = createWorkbenchSandbox();
  blocked.workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  blocked.sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
  });
  blocked.sandbox.apiFilesPayloadCurrent = () => [];
  blocked.sandbox.apiFilesIssueCode = () => 'api_files_none';
  blocked.sandbox.planIssue = () => '';
  blocked.sandbox.ensurePreflight = async () => null;
  blocked.getNode('task').value = 'Edit files.';
  blocked.getNode('suite').value = '';
  await blocked.workbench.submitRun();
  assert.equal(blocked.requests.length, 0, 'coding requires Verify');
  blocked.getNode('suite').value = 'node';
  blocked.setFetchRecord(record);
  await blocked.workbench.submitRun();
  assert.equal(blocked.requests.length, 1, 'coding no longer requires manually approved files');
  const cliBody = JSON.parse(blocked.requests[0].init.body);
  assert.equal(cliBody.project_scope, true);
  assert.equal(Object.hasOwn(cliBody, 'api_files'), false);
  assert.equal(blocked.calls.confirmMessages.length, 1, 'CLI-only coding still confirms scope');
});

test('parallel coding history restores coding mode, workers and verification from events', () => {
  const harness = createWorkbenchSandbox();
  const { sandbox, getNode, workbench } = harness;
  workbench.setState({
    config: WORKBENCH_CONFIG,
    selected: 'parallel-coding-history',
    current: null,
  });
  const record = {
    id: 'parallel-coding-history',
    workspace: 'C:/work',
    status: 'completed',
    peer_review: false,
    delivery: { suite: 'node', repairs: 0, check_only: false },
    isolate: true,
    events: [
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'codex',
        name: 'Codex',
        task: 'Worker codex · worktree w1',
        at_ms: 2,
        turn: 2,
      },
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'api-one',
        name: 'API One',
        task: 'Worker api-one · worktree w2',
        at_ms: 3,
        turn: 3,
      },
      {
        type: 'parallel',
        phase: 'merge',
        state: 'completed',
        agent: 'claude',
        name: 'Claude Code',
        task: 'Merged shipping.js',
        at_ms: 4,
        turn: 4,
      },
    ],
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  };
  workbench.restoreDraft(record);
  assert.equal(sandbox.isParallelTeamActive(), true);
  assert.equal(sandbox.isParallelCodingActive(), true);
  assert.deepEqual(plain(sandbox.parallelTeamWorkers()), ['codex', 'api-one']);
  assert.equal(getNode('suite').value, 'node');
  assert.equal(getNode('repairs').value, '0');

  // Ordinary parallel history remains context-only analysis.
  const analysis = createWorkbenchSandbox();
  analysis.workbench.setState({
    config: WORKBENCH_CONFIG,
    selected: 'parallel-analysis-history',
    current: null,
  });
  analysis.workbench.restoreDraft({
    ...record,
    id: 'parallel-analysis-history',
    delivery: null,
    isolate: false,
    events: record.events.slice(0, 2),
  });
  assert.equal(analysis.sandbox.isParallelTeamActive(), true);
  assert.equal(analysis.sandbox.isParallelCodingActive(), false);
  assert.equal(analysis.getNode('suite').value, '');
});

test('parallel coding drafts and history preserve the selected repair limit', () => {
  const harness = createWorkbenchSandbox();
  const { sandbox, getNode, workbench } = harness;
  workbench.setState({
    config: WORKBENCH_CONFIG,
    selected: 'parallel-coding-repairs',
    current: null,
  });
  const base = {
    id: 'parallel-coding-repairs',
    workspace: 'C:/work',
    status: 'completed',
    peer_review: false,
    delivery: { suite: 'node', repairs: 3, check_only: false },
    isolate: true,
    events: [
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'codex',
        name: 'Codex',
        task: 'Worker codex',
        at_ms: 2,
        turn: 2,
      },
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'api-one',
        name: 'API One',
        task: 'Worker api-one',
        at_ms: 3,
        turn: 3,
      },
      {
        type: 'parallel',
        phase: 'merge',
        state: 'completed',
        agent: 'claude',
        name: 'Claude Code',
        task: 'Merged',
        at_ms: 4,
        turn: 4,
      },
    ],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  };
  workbench.restoreDraft(base);
  assert.equal(sandbox.isParallelCodingActive(), true);
  assert.equal(getNode('repairs').value, '3', 'history keeps the recorded repair limit');
  assert.equal(sandbox.parallelTeamDraftState().repairs, '3');

  // Legacy history without a repair field defaults to zero.
  workbench.drafts.clear();
  workbench.restoreDraft({
    ...base,
    id: 'parallel-coding-legacy',
    delivery: { suite: 'node', check_only: false },
  });
  assert.equal(getNode('repairs').value, '0');

  // A saved parallel coding draft keeps its own repair setting.
  workbench.setState({ selected: 'parallel-coding-draft' });
  workbench.drafts.set('parallel-coding-draft', {
    text: 'Continue parallel fix',
    references: [],
    lead: 'claude',
    review: false,
    reviewer: 'codex',
    workflow: '',
    suite: 'node',
    repairs: '2',
    isolate: true,
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'api-one'],
  });
  workbench.restoreDraft({ ...base, id: 'parallel-coding-draft' });
  assert.equal(sandbox.isParallelCodingActive(), true);
  assert.equal(getNode('repairs').value, '2');
  assert.equal(sandbox.parallelTeamDraftState().repairs, '2');
});

test('parallel coding keeps its repair select editable in preflight', () => {
  const ready = {
    available: true,
    base_commit: 'a'.repeat(40),
    dirty_paths: [],
    reason: null,
    execution: 'C:/work/.navo/worktrees/run-1',
    recommendation: null,
  };
  const harness = createWorkbenchSandbox({ preflight: true, preflightResponse: ready });
  const { sandbox, getNode, workbench } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
    repairs: '2',
  });
  getNode('suite').value = 'node';
  sandbox.preferences();
  assert.equal(getNode('repairs').value, '2');
  assert.equal(getNode('repairs').disabled, false);
  assert.equal(getNode('repairs').dataset.parallelCodingLocked, '0');
});

test('suite changes refresh parallel summary and hero without losing workers or suite', () => {
  const harness = createWorkbenchSandbox({ lead: 'api-one' });
  const { sandbox, getNode, workbench } = harness;
  for (const id of [
    'sub',
    'teamBuilder',
    'teamModeSingle',
    'teamModeTeam',
    'teamModeParallel',
    'teamModeParallelCoding',
    'leadRole',
    'reviewerRole',
    'teamRelation',
    'leadIcon',
    'reviewerIcon',
    'leadMeta',
    'reviewerMeta',
    'leadIssue',
    'reviewerIssue',
    'teamWorkflowNote',
    'teamSummary',
  ]) {
    getNode(id);
  }
  getNode('lead').options = [];
  getNode('reviewer').options = [];
  getNode('flow').options = [];
  workbench.setState({
    config: { ...WORKBENCH_CONFIG, lead_agent: 'api-one' },
    selected: '',
    current: null,
  });
  vm.runInContext(read('web', 'team.js'), sandbox, { filename: 'web/team.js' });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
  });
  sandbox.syncTeamBuilder();
  sandbox.preferences();

  const suite = getNode('suite');
  const summary = getNode('teamSummary');
  const sub = getNode('sub');
  const issue = getNode('parallelIssue');
  assert.equal(suite.value, '');
  // The hero keeps describing the selected mode; the validation text is shown
  // once in the composer issue line instead of being repeated as a subtitle.
  assert.match(sub.textContent, /Parallel coding: API One searches and reads project files/);
  assert.doesNotMatch(sub.textContent, /Select Verify/);
  assert.ok(summary.classList.contains('is-error'));
  assert.match(summary.textContent, /Select Verify to run parallel coding/);
  assert.equal(issue.hidden, false);
  assert.match(issue.textContent, /Select Verify to run parallel coding/);

  // Choosing Verify clears the error in the summary and issue.
  suite.value = 'node';
  suite.dispatchEvent(new FakeEvent('change', { bubbles: true }));
  assert.equal(suite.value, 'node');
  assert.deepEqual(plain(sandbox.parallelTeamWorkers()), ['codex', 'helper']);
  assert.doesNotMatch(sub.textContent, /Select Verify/);
  assert.match(sub.textContent, /Parallel coding/);
  assert.ok(!summary.classList.contains('is-error'));
  assert.doesNotMatch(summary.textContent, /Select Verify/);
  assert.match(summary.textContent, /searches and reads project files/);
  assert.match(summary.textContent, /edit or create safe files/);
  assert.equal(issue.hidden, true);

  // Turning Verify back off restores the error without resetting the team.
  suite.value = '';
  suite.dispatchEvent(new FakeEvent('change', { bubbles: true }));
  assert.equal(suite.value, '');
  assert.deepEqual(plain(sandbox.parallelTeamWorkers()), ['codex', 'helper']);
  assert.match(sub.textContent, /Parallel coding: API One/);
  assert.doesNotMatch(sub.textContent, /Select Verify/);
  assert.ok(summary.classList.contains('is-error'));
  assert.match(summary.textContent, /Select Verify to run parallel coding/);
  assert.equal(issue.hidden, false);
  assert.match(issue.textContent, /Select Verify to run parallel coding/);
});

test('parallel coding exposes the shared execution budget with guidance and locales', () => {
  const html = read('web', 'index.html');
  const builder = html.indexOf('id="parallelBuilder"');
  const budget = html.indexOf('id="parallelBudget"');
  assert.ok(builder > 0 && budget > builder, 'budget lives inside the parallel builder');
  for (const id of [
    'parallelBudget',
    'parallelBudgetTitle',
    'parallelBudgetSummary',
    'parallelBudgetSeconds',
    'parallelBudgetCalls',
    'parallelBudgetTokens',
    'parallelBudgetSecondsError',
    'parallelBudgetCallsError',
    'parallelBudgetTokensError',
    'parallelBudgetControlsNote',
    'parallelBudgetSafeguardNote',
  ]) {
    assert.match(html, new RegExp('id="' + id + '"'), id);
  }
  for (const label of [
    'Shared execution budget',
    'No limits set',
    'Seconds',
    'Calls',
    'Reported tokens',
    'Shared time budget in seconds',
    'Shared agent call budget',
    'Shared reported token budget',
    'Your shared budget limits the whole team across project exploration, planning, editing and integration. Leave a field empty to keep it unset; exploration has no fixed round count, file count or total working-set cap.',
    'Provider context limits, per-file checks, message limits and stalled-loop detection still apply. Reported tokens depend on provider usage reporting, and a call already in progress can exceed the remaining allowance.',
  ]) {
    assert.ok(
      html.includes('data-t="' + label + '"') || html.includes('data-label="' + label + '"'),
      label,
    );
  }
  const css = read('web', 'parallel-team.css');
  for (const marker of [
    '.parallelBudget',
    '.parallelBudgetFields',
    '.parallelBudgetSummary',
    ".parallelBudgetField input[aria-invalid='true']",
    '#teamBuilder.is-parallel.is-locked .parallelBudgetFields',
  ]) {
    assert.ok(css.includes(marker), marker);
  }
  const localeSource = read('web', 'locales', 'zh-CN.json');
  const zhCN = JSON.parse(localeSource);
  const lines = localeSource.split('\n');
  for (const key of [
    'Shared execution budget',
    'Seconds',
    'Shared time budget in seconds',
    'Shared agent call budget',
    'Shared reported token budget',
    'No limits set',
    'Unset',
    'Invalid value',
    'Seconds: {value}',
    'Calls: {value}',
    'Reported tokens: {value}',
    'Your shared budget limits the whole team across project exploration, planning, editing and integration. Leave a field empty to keep it unset; exploration has no fixed round count, file count or total working-set cap.',
    'Provider context limits, per-file checks, message limits and stalled-loop detection still apply. Reported tokens depend on provider usage reporting, and a call already in progress can exceed the remaining allowance.',
  ]) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
    const line = lines.find((entry) => entry.trimStart().startsWith(JSON.stringify(key) + ':'));
    assert.ok(line, key);
    assert.ok(!/[^\x00-\x7f]/.test(line), key + ' must use ASCII unicode escapes');
  }
});

const PREFLIGHT_OK = {
  available: true,
  base_commit: 'a'.repeat(40),
  dirty_paths: [],
  reason: null,
  execution: 'C:/work/.navo/worktrees/run-1',
  recommendation: null,
};

test('shared budget edits stay synced between parallel coding and preflight fields', () => {
  const harness = createWorkbenchSandbox({ preflight: true, preflightResponse: PREFLIGHT_OK });
  const { sandbox, getNode, workbench } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
  });
  getNode('suite').value = 'node';
  sandbox.preferences();

  // The coding composer shows its own budget and hides the plan mirror.
  assert.equal(getNode('parallelBudget').hidden, false);
  assert.equal(getNode('planLimits').hidden, true);
  assert.equal(getNode('parallelBudgetSummary').textContent, 'No limits set');
  assert.equal(workbench.readPlanLimits(), null);

  // Editing the parallel editor updates the canonical plan fields and summary.
  getNode('parallelBudgetSeconds').value = '120';
  getNode('parallelBudgetSeconds').dispatchEvent({ type: 'input' });
  getNode('parallelBudgetCalls').value = '8';
  getNode('parallelBudgetCalls').dispatchEvent({ type: 'input' });
  getNode('parallelBudgetTokens').value = '25000';
  getNode('parallelBudgetTokens').dispatchEvent({ type: 'input' });
  assert.equal(getNode('limitSeconds').value, '120');
  assert.equal(getNode('limitCalls').value, '8');
  assert.equal(getNode('limitTokens').value, '25000');
  assert.deepEqual(plain(workbench.readPlanLimits()), {
    max_seconds: 120,
    max_agent_calls: 8,
    max_reported_tokens: 25000,
  });
  assert.equal(
    getNode('parallelBudgetSummary').textContent,
    'Seconds: 120 · Calls: 8 · Reported tokens: 25000',
  );

  // Editing the preflight field updates the coding editor too.
  getNode('limitCalls').value = '9';
  getNode('limitCalls').dispatchEvent({ type: 'input' });
  assert.equal(getNode('parallelBudgetCalls').value, '9');
  assert.match(getNode('parallelBudgetSummary').textContent, /Calls: 9/);

  // Invalid input is reported on both editors and blocks submission.
  getNode('parallelBudgetTokens').value = '0';
  getNode('parallelBudgetTokens').dispatchEvent({ type: 'input' });
  assert.equal(getNode('parallelBudgetTokens').getAttribute('aria-invalid'), 'true');
  assert.equal(getNode('limitTokens').getAttribute('aria-invalid'), 'true');
  assert.match(getNode('parallelBudgetTokensError').textContent, /positive whole number/);
  assert.match(getNode('limitTokensError').textContent, /positive whole number/);
  assert.match(getNode('parallelBudgetSummary').textContent, /Invalid value/);
  assert.match(workbench.planIssue(), /positive whole number/);
  assert.equal(getNode('send').disabled, true);
  assert.throws(() => workbench.readPlanLimits(), /positive whole number/);

  // Clearing every field returns to unset with no limits object.
  for (const [id, planId] of [
    ['parallelBudgetSeconds', 'limitSeconds'],
    ['parallelBudgetCalls', 'limitCalls'],
    ['parallelBudgetTokens', 'limitTokens'],
  ]) {
    getNode(planId).value = '';
    getNode(id).value = '';
    getNode(planId).dispatchEvent({ type: 'input' });
  }
  assert.equal(getNode('parallelBudgetSecondsError').textContent, '');
  assert.equal(getNode('parallelBudgetTokens').getAttribute('aria-invalid'), 'false');
  assert.equal(getNode('parallelBudgetSummary').textContent, 'No limits set');
  assert.equal(workbench.readPlanLimits(), null);

  // Switching between coding and ordinary analysis keeps the values.
  getNode('parallelBudgetSeconds').value = '300';
  getNode('parallelBudgetSeconds').dispatchEvent({ type: 'input' });
  getNode('teamModeParallel').dispatchEvent({ type: 'click' });
  assert.equal(getNode('parallelBudget').hidden, true);
  assert.equal(getNode('parallelBudgetSeconds').value, '300');
  getNode('teamModeParallelCoding').dispatchEvent({ type: 'click' });
  assert.equal(getNode('parallelBudget').hidden, false);
  assert.equal(getNode('parallelBudgetSeconds').value, '300');
  assert.match(getNode('parallelBudgetSummary').textContent, /Seconds: 300/);

  // Locked composers cannot edit the budget.
  workbench.setState({ busy: true });
  sandbox.syncParallelTeam();
  assert.equal(getNode('parallelBudgetSeconds').disabled, true);
  workbench.setState({ busy: false });
  sandbox.syncParallelTeam();
  assert.equal(getNode('parallelBudgetSeconds').disabled, false);
});

test('shared budget syncs from handoffs, drafts and parallel coding history', () => {
  const harness = createWorkbenchSandbox({ preflight: true, preflightResponse: PREFLIGHT_OK });
  const { sandbox, getNode, workbench } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });

  // Applying limits directly (handoff and restore paths) updates both editors.
  workbench.applyPlanLimits({ max_seconds: '45', max_agent_calls: '4', max_reported_tokens: '' });
  workbench.validatePlanLimits();
  assert.equal(getNode('limitSeconds').value, '45');
  assert.equal(getNode('parallelBudgetSeconds').value, '45');
  assert.equal(getNode('parallelBudgetCalls').value, '4');
  assert.equal(getNode('parallelBudgetTokens').value, '');
  assert.equal(
    getNode('parallelBudgetSummary').textContent,
    'Seconds: 45 · Calls: 4 · Reported tokens: Unset',
  );

  workbench.beginPlanHandoff({
    parentId: 'parent',
    limits: { max_seconds: 30, max_agent_calls: 2, max_reported_tokens: 1000 },
    task: 'Fix the failed tests.',
  });
  assert.equal(getNode('parallelBudgetSeconds').value, '30');
  assert.equal(getNode('parallelBudgetCalls').value, '2');
  assert.equal(getNode('parallelBudgetTokens').value, '1000');
  assert.match(getNode('parallelBudgetSummary').textContent, /Reported tokens: 1000/);

  // A saved draft restores its budget into both editors.
  workbench.setState({ selected: 'draft-budget', current: null });
  workbench.drafts.set('draft-budget', {
    text: 'Continue the task',
    references: [],
    lead: 'claude',
    review: false,
    reviewer: 'codex',
    workflow: '',
    suite: 'node',
    repairs: '0',
    isolate: true,
    limits: { max_seconds: '90', max_agent_calls: '5', max_reported_tokens: '9000' },
    baselineReset: false,
    handoff: null,
    apiFiles: null,
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
  });
  workbench.restoreDraft({
    id: 'draft-budget',
    workspace: 'C:/work',
    status: 'completed',
    events: [],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  });
  assert.equal(getNode('parallelBudgetSeconds').value, '90');
  assert.equal(getNode('parallelBudgetCalls').value, '5');
  assert.equal(getNode('parallelBudgetTokens').value, '9000');
  assert.match(getNode('parallelBudgetSummary').textContent, /Reported tokens: 9000/);

  // Opening an earlier parallel coding run restores the budget it used.
  workbench.drafts.clear();
  workbench.setState({ selected: 'coding-history-budget', current: null });
  workbench.restoreDraft({
    id: 'coding-history-budget',
    workspace: 'C:/work',
    status: 'completed',
    peer_review: false,
    delivery: { suite: 'node', repairs: 0, check_only: false },
    isolate: true,
    budget: { limits: { max_agent_calls: 7, max_reported_tokens: 80000 } },
    events: [
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'codex',
        name: 'Codex',
        task: 'Worker codex',
        at_ms: 2,
        turn: 2,
      },
      {
        type: 'parallel',
        phase: 'worker',
        state: 'completed',
        agent: 'helper',
        name: 'Helper',
        task: 'Worker helper',
        at_ms: 3,
        turn: 3,
      },
      {
        type: 'parallel',
        phase: 'merge',
        state: 'completed',
        agent: 'claude',
        name: 'Claude Code',
        task: 'Merged',
        at_ms: 4,
        turn: 4,
      },
    ],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  });
  assert.equal(sandbox.isParallelCodingActive(), true);
  assert.equal(getNode('parallelBudgetSeconds').value, '');
  assert.equal(getNode('parallelBudgetCalls').value, '7');
  assert.equal(getNode('parallelBudgetTokens').value, '80000');
  assert.equal(
    getNode('parallelBudgetSummary').textContent,
    'Seconds: Unset · Calls: 7 · Reported tokens: 80000',
  );
});

test('parallel coding submit and follow-up send the shared budget and keep it', async () => {
  const harness = createWorkbenchSandbox({ preflight: true, preflightResponse: PREFLIGHT_OK });
  const { sandbox, getNode, workbench, requests, setFetchRecord, calls } = harness;
  workbench.setState({ config: WORKBENCH_CONFIG, selected: '', current: null });
  sandbox.restoreParallelTeamDraft({
    parallel: true,
    parallelCoding: true,
    parallelWorkers: ['codex', 'helper'],
  });
  getNode('suite').value = 'node';
  for (const [id, value] of [
    ['parallelBudgetSeconds', '180'],
    ['parallelBudgetCalls', '12'],
    ['parallelBudgetTokens', '25000'],
  ]) {
    getNode(id).value = value;
    getNode(id).dispatchEvent({ type: 'input' });
  }
  const sessionPosts = () =>
    requests.filter(
      (item) => item.url === '/api/sessions' && item.init && item.init.method === 'POST',
    );
  const record = (id) => ({
    id,
    workspace: 'C:/work',
    task: 'Fix shipping thresholds.',
    status: 'queued',
    parent_id: null,
    peer_review: false,
    delivery: { suite: 'node', repairs: 0, check_only: false },
    isolate: true,
    events: [],
    assignment: {
      lead: { id: 'claude', name: 'Claude Code', engine: 'claude' },
      reviewer: null,
      workflow: null,
    },
  });

  getNode('task').value = 'Fix shipping thresholds.';
  setFetchRecord(record('parallel-budget-1'));
  await workbench.submitRun();
  assert.equal(sessionPosts().length, 1);
  const first = JSON.parse(sessionPosts()[0].init.body);
  assert.deepEqual(first.limits, {
    max_seconds: 180,
    max_agent_calls: 12,
    max_reported_tokens: 25000,
  });
  assert.equal(first.project_scope, true);
  assert.deepEqual(first.parallel_ids, ['codex', 'helper']);
  assert.equal(calls.confirmMessages.length, 1);
  // Opening the submitted turn must not reset the visible budget or summary.
  assert.equal(getNode('parallelBudgetSeconds').value, '180');
  assert.equal(getNode('parallelBudgetCalls').value, '12');
  assert.equal(getNode('parallelBudgetTokens').value, '25000');
  assert.equal(getNode('limitCalls').value, '12');
  assert.match(getNode('parallelBudgetSummary').textContent, /Reported tokens: 25000/);
  assert.equal(sandbox.isParallelCodingActive(), true);

  // An active run that cannot be steered rejects the message without posting
  // a second session and keeps the user's draft in the composer.
  getNode('task').value = 'Now update the tests.';
  setFetchRecord(record('parallel-budget-2'));
  await workbench.submitRun();
  assert.equal(sessionPosts().length, 1);
  assert.equal(calls.confirmMessages.length, 1);
  assert.equal(getNode('task').value, 'Now update the tests.');
  assert.match(getNode('toast').textContent, /cannot accept mid-turn instructions/);

  // Once the earlier run completes, an ordinary follow-up retains and
  // resends the same budget.
  workbench.setState({ current: { ...record('parallel-budget-1'), status: 'completed' } });
  await workbench.submitRun();
  assert.equal(sessionPosts().length, 2);
  assert.deepEqual(JSON.parse(sessionPosts()[1].init.body).limits, first.limits);
  assert.equal(getNode('parallelBudgetCalls').value, '12');

  // Empty fields mean unset: no limits object is sent and the summary says so.
  workbench.setState({ current: { ...record('parallel-budget-2'), status: 'completed' } });
  for (const id of ['parallelBudgetSeconds', 'parallelBudgetCalls', 'parallelBudgetTokens']) {
    getNode(id).value = '';
    getNode(id).dispatchEvent({ type: 'input' });
  }
  assert.equal(getNode('parallelBudgetSummary').textContent, 'No limits set');
  getNode('task').value = 'Run without limits.';
  setFetchRecord(record('parallel-budget-3'));
  await workbench.submitRun();
  assert.equal(sessionPosts().length, 3);
  const third = JSON.parse(sessionPosts()[2].init.body);
  assert.equal(Object.hasOwn(third, 'limits'), false);
  assert.equal(getNode('parallelBudgetSummary').textContent, 'No limits set');

  // Invalid values block the request before anything is sent.
  workbench.setState({ current: { ...record('parallel-budget-3'), status: 'completed' } });
  getNode('parallelBudgetCalls').value = '0';
  getNode('parallelBudgetCalls').dispatchEvent({ type: 'input' });
  getNode('task').value = 'Bad budget.';
  const before = requests.length;
  await workbench.submitRun();
  assert.equal(requests.length, before);
  assert.match(getNode('parallelBudgetCallsError').textContent, /positive whole number/);
  assert.equal(getNode('send').disabled, true);
});

test('approved file list filters credential paths consistently with the backend', async () => {
  const source = read('web', 'api-files.js');
  const nodes = {
    suite: new FakeElement('suite'),
    apiFiles: new FakeElement('apiFiles'),
  };
  nodes.suite.value = 'node';
  const rows = [
    { path: 'src/shipping.js', size: 12 },
    { path: '.env', size: 9 },
    { path: 'config/.env.local', size: 9 },
    { path: '.npmrc', size: 5 },
    { path: 'credentials.json', size: 5 },
    { path: '.ssh/id_rsa', size: 5 },
    { path: 'certs/server.pem', size: 5 },
    { path: '.envrc.example', size: 5 },
    { path: 'README.md', size: 5 },
  ];
  const sandbox = {
    config: { workspace: 'C:/work' },
    apiConnections: [],
    el: (id) => nodes[id] || null,
    t: (key) => key,
    format: (key) => key,
    API_FILES_TEXTS: {},
    api: async () => rows,
    renderPlan: () => {},
    isApiProfile: api.isApiProfile,
    apiProfileIssue: api.apiProfileIssue,
    apiProfileIssueMessage: api.apiProfileIssueMessage,
    apiDestination: api.apiDestination,
    apiFilesKey: api.apiFilesKey,
    apiFilesPayload: api.apiFilesPayload,
    apiFilesIssue: api.apiFilesIssue,
    apiFilesIssueMessage: api.apiFilesIssueMessage,
    document: { documentElement: { lang: 'en' } },
    module: { exports: {} },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(source, context, { filename: 'web/api-files.js' });
  vm.runInContext('globalThis.__getApiFilesState = () => apiFilesState;', context);
  sandbox.resetApiFiles('C:/work');
  await sandbox.loadApiFilesList(true);
  assert.deepEqual(plain(sandbox.__getApiFilesState().files.map((row) => row.path)), [
    'src/shipping.js',
    '.envrc.example',
    'README.md',
  ]);
  // Restored drafts also drop stale credential selections.
  sandbox.restoreApiFiles({
    workspace: 'C:/work',
    paths: ['src/shipping.js', '.env', '.ssh/config'],
    previews: [],
    previewKey: '',
  });
  assert.deepEqual(plain(sandbox.__getApiFilesState().paths), ['src/shipping.js']);
});
