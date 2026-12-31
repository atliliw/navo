// Exercise the composer team builder against a small DOM stand-in. The
// manager handlers are mirrored here so explicit sync calls flow the same way
// they do in the bundled browser script.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const teamSource = fs.readFileSync(path.join(__dirname, '..', 'web', 'team.js'), 'utf8');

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

  contains(name) {
    return this.current().has(name);
  }
}

class FakeElement {
  constructor(id) {
    this.id = id;
    this.className = '';
    this.classList = new FakeClassList(this);
    this.attributes = new Map();
    this.dataset = {};
    this.listeners = new Map();
    this.textContent = '';
    this.innerHTML = '';
    this.title = '';
    this.value = '';
    this.checked = false;
    this.disabled = false;
    this.hidden = false;
    this.options = [];
    this.selectedOptions = [];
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

  dispatchEvent(event) {
    const handler = this[`on${event.type}`];
    if (typeof handler === 'function') handler.call(this, event);
    for (const fn of this.listeners.get(event.type) || []) fn.call(this, event);
  }
}

class FakeEvent {
  constructor(type) {
    this.type = type;
  }
}

function option(value, label) {
  return { value, textContent: label };
}

function createHarness() {
  const ids = [
    'teamBuilder',
    'lead',
    'reviewer',
    'peer',
    'flow',
    'teamModeSingle',
    'teamModeTeam',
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
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, new FakeElement(id)]));

  nodes.lead.options = [option('claude', 'Claude Code'), option('codex', 'Codex')];
  nodes.lead.value = 'claude';
  nodes.reviewer.options = [option('codex', 'Codex'), option('helper', 'Helper')];
  nodes.reviewer.value = 'codex';
  nodes.flow.options = [
    option('', 'Custom team'),
    option('review-flow', 'Review flow'),
    option('solo-flow', 'Solo flow'),
  ];
  nodes.flow.value = '';
  nodes.flow.selectedOptions = [nodes.flow.options[0]];

  const profiles = {
    claude: { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true, model: '' },
    codex: { id: 'codex', name: 'Codex', engine: 'codex', enabled: true, model: '' },
    helper: { id: 'helper', name: 'Helper', engine: 'codex', enabled: true, model: 'gpt-5' },
  };
  const catalog = {
    workflows: [
      { id: 'review-flow', name: 'Review flow', lead: 'claude', reviewer: 'codex' },
      { id: 'solo-flow', name: 'Solo flow', lead: 'claude', reviewer: null },
    ],
  };

  const documentListeners = new Map();
  const document = {
    readyState: 'loading',
    addEventListener(type, fn) {
      documentListeners.set(type, fn);
    },
  };
  const sandbox = {
    document,
    Event: FakeEvent,
    queueMicrotask,
    el: (id) => nodes[id] || null,
    profile: (id) => profiles[id] || null,
    agent: (engine) =>
      ({ claude: 'Claude Code', codex: 'Codex', api: 'Custom API' })[engine] || engine,
    t: (key) => key,
    format: (key, values) => key.replace(/\{(\w+)\}/g, (_, name) => values[name]),
    config: { tools: { claude: true, codex: true } },
    catalog,
    icons: { claude: true, codex: true, api: true },
    icon: (engine) => `<svg data-engine="${engine}"></svg>`,
    teamIssue: () => '',
    sameModelReview: () => false,
    apiConnections: [],
    isApiProfile: () => false,
    apiProfileIssue: () => '',
    apiProfileIssueMessage: (code) => code,
    module: { exports: {} },
  };

  vm.runInNewContext(teamSource, sandbox, { filename: 'web/team.js' });
  const ready = documentListeners.get('DOMContentLoaded');
  assert.equal(typeof ready, 'function', 'team builder waits for DOM ready');
  ready();
  return { nodes, sandbox };
}

// Mirror the manager's selector locking and event handlers from manager.js.
function installManager({ nodes, sandbox }) {
  let busy = false;
  const lockSelectors = () => {
    const locked = busy;
    nodes.flow.disabled = locked;
    nodes.lead.disabled = locked || !!nodes.flow.value;
    nodes.peer.disabled = locked || !!nodes.flow.value || !nodes.reviewer.value;
    nodes.reviewer.hidden = !nodes.peer.checked;
    nodes.reviewer.disabled = locked || !!nodes.flow.value;
    if (typeof sandbox.syncTeamBuilder === 'function') sandbox.syncTeamBuilder();
  };
  const preferences = () => {
    if (typeof sandbox.syncTeamBuilder === 'function') sandbox.syncTeamBuilder();
  };
  const selectors = (id, review, workflow) => {
    const entry = sandbox.catalog.workflows.find((item) => item.id === workflow) || null;
    nodes.flow.value = entry?.id || '';
    nodes.flow.selectedOptions = nodes.flow.options.filter(
      (item) => item.value === nodes.flow.value,
    );
    nodes.lead.value = entry?.lead || id;
    if (entry?.reviewer) nodes.reviewer.value = entry.reviewer;
    else if (review) nodes.reviewer.value = review;
    if (entry) nodes.peer.checked = !!entry.reviewer;
    else if (!nodes.reviewer.value) nodes.peer.checked = false;
    lockSelectors();
    preferences();
  };
  const onTeamChange = () => selectors(nodes.lead.value, nodes.reviewer.value, '');
  nodes.lead.onchange = nodes.peer.onchange = nodes.reviewer.onchange = onTeamChange;
  nodes.flow.onchange = () => selectors(nodes.lead.value, nodes.reviewer.value, nodes.flow.value);
  return {
    selectors,
    lockSelectors,
    setBusy(value) {
      busy = value;
    },
  };
}

test('single and team mode changes update reviewer state and selected names', () => {
  const harness = createHarness();
  const { nodes, sandbox } = harness;
  const manager = installManager(harness);
  manager.selectors('claude', 'codex', '');

  assert.equal(typeof sandbox.syncTeamBuilder, 'function');
  assert.equal(sandbox.module.exports.syncTeamBuilder, sandbox.syncTeamBuilder);

  const single = nodes.teamModeSingle;
  const team = nodes.teamModeTeam;
  const reviewer = nodes.reviewer;
  const summary = nodes.teamSummary;

  assert.equal(nodes.peer.checked, false);
  assert.equal(reviewer.hidden, true);
  assert.equal(nodes.reviewerRole.hidden, true);
  assert.equal(nodes.teamRelation.hidden, true);
  assert.ok(nodes.teamBuilder.classList.contains('is-single'));
  assert.equal(single.disabled, false);
  assert.equal(team.disabled, false);
  assert.equal(single.getAttribute('aria-pressed'), 'true');
  assert.equal(team.getAttribute('aria-pressed'), 'false');
  assert.equal(nodes.lead.options[0].textContent, 'Claude Code');
  assert.equal(reviewer.options[0].textContent, 'Codex');
  assert.equal(nodes.leadMeta.textContent, 'Claude Code · Default model');
  assert.equal(nodes.leadMeta.hidden, true);
  assert.equal(summary.textContent, 'Single agent: Claude Code works alone.');

  team.dispatchEvent({ type: 'click' });

  assert.equal(nodes.peer.checked, true);
  assert.equal(reviewer.hidden, false);
  assert.equal(nodes.reviewerRole.hidden, false);
  assert.equal(nodes.teamRelation.hidden, false);
  assert.ok(nodes.teamBuilder.classList.contains('is-team'));
  assert.equal(single.getAttribute('aria-pressed'), 'false');
  assert.equal(team.getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.reviewerMeta.textContent, 'Codex · Default model');
  assert.equal(nodes.reviewerMeta.hidden, true);
  assert.equal(
    summary.textContent,
    'Sequential review: Claude Code runs first, then Codex reviews the result.',
  );

  reviewer.value = 'helper';
  reviewer.dispatchEvent({ type: 'change' });

  assert.equal(reviewer.options[1].textContent, 'Helper · Codex · gpt-5');
  assert.equal(nodes.reviewerMeta.textContent, 'Codex · gpt-5');
  assert.equal(
    summary.textContent,
    'Sequential review: Claude Code runs first, then Helper reviews the result.',
  );

  single.dispatchEvent({ type: 'click' });

  assert.equal(nodes.peer.checked, false);
  assert.equal(reviewer.hidden, true);
  assert.equal(nodes.reviewerRole.hidden, true);
  assert.equal(nodes.teamRelation.hidden, true);
  assert.ok(nodes.teamBuilder.classList.contains('is-single'));
  assert.equal(single.getAttribute('aria-pressed'), 'true');
  assert.equal(team.getAttribute('aria-pressed'), 'false');
  assert.equal(summary.textContent, 'Single agent: Claude Code works alone.');
});

test('workflow selection locks team modes and reviewer controls', () => {
  const harness = createHarness();
  const { nodes } = harness;
  const manager = installManager(harness);
  manager.selectors('claude', 'codex', '');

  const single = nodes.teamModeSingle;
  const team = nodes.teamModeTeam;
  const summary = nodes.teamSummary;

  manager.selectors('claude', 'codex', 'review-flow');

  assert.equal(nodes.flow.value, 'review-flow');
  assert.equal(nodes.flow.disabled, false);
  assert.equal(nodes.peer.checked, true);
  assert.equal(nodes.reviewer.hidden, false);
  assert.equal(nodes.lead.disabled, true);
  assert.equal(nodes.peer.disabled, true);
  assert.equal(nodes.reviewer.disabled, true);
  assert.equal(single.disabled, true);
  assert.equal(team.disabled, true);
  assert.equal(single.getAttribute('aria-pressed'), 'false');
  assert.equal(team.getAttribute('aria-pressed'), 'true');
  assert.equal(nodes.reviewerRole.hidden, false);
  assert.equal(nodes.teamWorkflowNote.hidden, false);
  assert.equal(nodes.teamWorkflowNote.textContent, 'Workflow: Review flow');
  assert.equal(
    summary.textContent,
    'Workflow Review flow: Claude Code runs first, then Codex reviews in sequence.',
  );

  single.dispatchEvent({ type: 'click' });
  assert.equal(nodes.peer.checked, true, 'workflow keeps the selected team mode');

  manager.setBusy(true);
  manager.lockSelectors();
  assert.equal(nodes.flow.disabled, true);
  assert.equal(nodes.lead.disabled, true);
  assert.equal(nodes.peer.disabled, true);
  assert.equal(nodes.reviewer.disabled, true);
  assert.ok(nodes.teamBuilder.classList.contains('is-locked'));
  assert.equal(single.disabled, true);
  assert.equal(team.disabled, true);

  manager.setBusy(false);
  manager.selectors('claude', 'codex', 'solo-flow');

  assert.equal(nodes.peer.checked, false);
  assert.equal(nodes.reviewer.hidden, true);
  assert.equal(nodes.reviewerRole.hidden, true);
  assert.equal(nodes.teamRelation.hidden, true);
  assert.equal(single.disabled, true);
  assert.equal(team.disabled, true);
  assert.equal(single.getAttribute('aria-pressed'), 'true');
  assert.equal(team.getAttribute('aria-pressed'), 'false');
  assert.equal(nodes.teamWorkflowNote.textContent, 'Workflow: Solo flow');
  assert.equal(summary.textContent, 'Workflow Solo flow runs Claude Code as a single agent.');
});
