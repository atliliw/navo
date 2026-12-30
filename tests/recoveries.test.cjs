// Focused coverage for manual recoveries shown in active project-coding chats:
// original retry, approved team member selection, stale views and duplicate clicks.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const chat = require('../web/chat.js');
const team = require('../web/parallel-team.js');

function fakeNode(tag, text, cls, parent) {
  const item = {
    tagName: tag.toUpperCase(),
    textContent: text || '',
    className: cls || '',
    dataset: {},
    children: [],
    disabled: false,
    value: '',
    title: '',
    type: '',
    attributes: new Map(),
    setAttribute(name, value) {
      this.attributes.set(name, String(value));
    },
    append(child) {
      if (child) this.children.push(child);
      return child;
    },
  };
  if (parent) parent.append(item);
  return item;
}

function flatten(node) {
  return [node, ...node.children.flatMap(flatten)];
}

function chatSandbox(options = {}) {
  const state = {
    api: options.api || (async () => ({})),
    current: options.current || null,
    epoch: options.epoch ?? 0,
    warnings: [],
  };
  const sandbox = {
    api: (url, body) => state.api(url, body),
    current: state.current,
    epoch: state.epoch,
    warn: (value) => state.warnings.push(value && value.message ? value.message : value),
    render: () => {},
    openSession: options.openSession,
    t: (key) => key,
    format: (key, values = {}) =>
      key.replace(/\{(\w+)\}/g, (_, name) => (values[name] === undefined ? '' : values[name])),
    node: fakeNode,
    module: { exports: {} },
  };
  const context = vm.createContext(sandbox);
  vm.runInContext(read('web', 'chat.js'), context, { filename: 'web/chat.js' });
  // Evaluating chat.js replaces the stub render with the full browser renderer,
  // which expects workspace globals like conversation; restore the no-op stub.
  sandbox.render = () => {};
  vm.runInContext(
    `globalThis.__recover = {
       pendingRecoveries,
       recoveryOptions,
       recoveryOriginalId,
       recoveryProfileName,
       recoveryStatus,
       recoverSession,
       renderRecoveries,
     };`,
    context,
  );
  return { sandbox, state, helpers: sandbox.__recover };
}

test('pending recoveries keep only valid ids, options and the original agent', () => {
  const record = {
    id: 'run-a',
    pending_recoveries: [
      {
        id: 'r1',
        agent_id: 'claude',
        options: [
          { id: 'claude', name: 'Claude Code' },
          { id: 'codex', name: 'Codex' },
          { id: '', name: 'Ignored' },
        ],
      },
      null,
      { id: '', agent_id: 'x', options: [] },
    ],
  };
  const rows = chat.pendingRecoveries(record);
  assert.equal(rows.length, 1);
  assert.equal(chat.recoveryOriginalId(rows[0]), 'claude');
  assert.deepEqual(JSON.parse(JSON.stringify(chat.recoveryOptions(rows[0]))), [
    { id: 'claude', name: 'Claude Code' },
    { id: 'codex', name: 'Codex' },
  ]);
  assert.equal(chat.recoveryProfileName('codex', rows[0], record), 'Codex');
  assert.equal(chat.recoveryProfileName('claude', rows[0], record), 'Claude Code');
});

test('recovery render offers the original retry and approved team member picker', async () => {
  const calls = [];
  const record = {
    id: 'run-a',
    pending_recoveries: [
      {
        id: 'r1',
        agent_id: 'claude',
        options: [
          { id: 'claude', name: 'Claude Code' },
          { id: 'helper', name: 'Helper' },
        ],
      },
    ],
  };
  const harness = chatSandbox({
    current: record,
    api: async (url, body) => {
      calls.push({ url, body });
      return {};
    },
  });
  harness.sandbox.current = record;
  harness.state.current = record;
  const parent = fakeNode('article');
  const box = harness.helpers.renderRecoveries(record, parent);
  assert.ok(box);
  const nodes = flatten(parent);
  const retry = nodes.find((item) => item.className === 'recoveryRetry');
  const select = nodes.find((item) => item.className === 'recoveryProfile');
  const submit = nodes.find((item) => item.className === 'recoverySubmit');
  assert.ok(retry && select && submit);
  assert.match(retry.textContent, /original agent/i);
  assert.deepEqual(select.children.map((item) => item.value), ['claude', 'helper']);

  retry.onclick();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls.length, 1);
  assert.match(calls[0].url, /sessions\/run-a\/recover$/);
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0].body)), {
    recovery_id: 'r1',
    profile_id: 'claude',
  });

  // A second recovery click on the same card is ignored after success.
  retry.onclick();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls.length, 1);
});

test('team member picker posts the selected approved profile id', async () => {
  const calls = [];
  const record = {
    id: 'run-b',
    pending_recoveries: [
      {
        id: 'r2',
        agent_id: 'claude',
        options: [
          { id: 'codex', name: 'Codex' },
          { id: 'helper', name: 'Helper' },
        ],
      },
    ],
  };
  const harness = chatSandbox({
    current: record,
    api: async (url, body) => {
      calls.push({ url, body });
      return {};
    },
  });
  harness.sandbox.current = record;
  const parent = fakeNode('article');
  harness.helpers.renderRecoveries(record, parent);
  const nodes = flatten(parent);
  const select = nodes.find((item) => item.className === 'recoveryProfile');
  const submit = nodes.find((item) => item.className === 'recoverySubmit');
  select.value = 'helper';
  submit.onclick();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0].body)), {
    recovery_id: 'r2',
    profile_id: 'helper',
  });
});

test('duplicate clicks while pending post once and stale views ignore late results', async () => {
  const calls = [];
  let resolveFirst;
  const first = new Promise((resolve) => {
    resolveFirst = resolve;
  });
  const record = {
    id: 'run-c',
    pending_recoveries: [{ id: 'r3', agent_id: 'claude', options: [] }],
  };
  const harness = chatSandbox({
    current: record,
    api: (url, body) => {
      calls.push({ url, body });
      return first;
    },
  });
  harness.sandbox.current = record;
  const original = record.pending_recoveries[0];
  const control = { disabled: false };
  const one = harness.helpers.recoverSession(record, original, 'claude', [control]);
  const two = harness.helpers.recoverSession(record, original, 'claude', [control]);
  assert.equal(control.disabled, true);
  assert.equal(await two, false, 'second click is blocked while pending');
  assert.equal(calls.length, 1);

  // Navigating away before the response arrives must not touch the new view.
  harness.sandbox.current = { id: 'run-new', pending_recoveries: [] };
  resolveFirst({});
  assert.equal(await one, true);
  assert.equal(harness.state.warnings.length, 0);
  assert.equal(harness.helpers.recoveryStatus('run-c', 'r3'), 'done');
});

test('failed recovery releases the guard so the user can try again', async () => {
  let rejectFirst;
  let attempts = 0;
  const record = {
    id: 'run-d',
    pending_recoveries: [{ id: 'r4', agent_id: 'claude', options: [] }],
  };
  const harness = chatSandbox({
    current: record,
    api: () => {
      attempts += 1;
      if (attempts === 1)
        return new Promise((_, reject) => {
          rejectFirst = reject;
        });
      return Promise.resolve({});
    },
  });
  harness.sandbox.current = record;
  const original = record.pending_recoveries[0];
  const control = { disabled: false };
  const pending = harness.helpers.recoverSession(record, original, 'claude', [control]);
  assert.equal(control.disabled, true);
  rejectFirst(new Error('recovery unavailable'));
  assert.equal(await pending, false);
  assert.equal(control.disabled, false);
  assert.equal(await harness.helpers.recoverSession(record, original, 'claude', [control]), true);
  assert.equal(attempts, 2);
});

test('restart-recoverable failed history shows clear recovery controls', () => {
  const record = {
    id: 'run-restart',
    status: 'failed',
    restart_recoverable: true,
    pending_recoveries: [
      {
        id: 'r-restart',
        agent_id: 'claude',
        options: [
          { id: 'claude', name: 'Claude Code' },
          { id: 'helper', name: 'Helper' },
        ],
      },
    ],
  };
  const harness = chatSandbox({ current: record });
  harness.sandbox.current = record;
  const parent = fakeNode('article');
  const box = harness.helpers.renderRecoveries(record, parent);
  assert.ok(box);
  const nodes = flatten(parent);
  const text = nodes.map((item) => item.textContent || '').join(' ');
  assert.match(text, /Navo restarted while Claude Code was running/);
  assert.match(text, /resume in a new task/i);
  assert.match(text, /approved team member/i);
  assert.doesNotMatch(text, /retried twice/);
  const retry = nodes.find((item) => item.className === 'recoveryRetry');
  const submit = nodes.find((item) => item.className === 'recoverySubmit');
  assert.ok(retry && submit);
  assert.equal(nodes.find((item) => item.className === 'recovery').dataset.restart, 'true');
});

test('resumed child response navigates once and stale or in-place responses stay safe', async () => {
  const calls = [];
  const opened = [];
  let resolveFirst;
  const record = {
    id: 'run-e',
    pending_recoveries: [{ id: 'r-child', agent_id: 'claude', options: [] }],
  };
  const harness = chatSandbox({
    current: record,
    api: (url, body) => {
      calls.push({ url, body });
      return new Promise((resolve) => {
        resolveFirst = resolve;
      });
    },
    openSession: async (id) => {
      opened.push(id);
    },
  });
  harness.sandbox.current = record;
  const original = record.pending_recoveries[0];
  const control = { disabled: false };
  const pending = harness.helpers.recoverSession(record, original, 'claude', [control]);
  const duplicate = harness.helpers.recoverSession(record, original, 'claude', [control]);
  assert.equal(await duplicate, false, 'duplicate click is blocked while pending');
  assert.equal(calls.length, 1);
  resolveFirst({ session_id: 'child-e' });
  assert.equal(await pending, true);
  assert.deepEqual(JSON.parse(JSON.stringify(opened)), ['child-e']);
  assert.equal(harness.helpers.recoveryStatus('run-e', 'r-child'), 'done');

  // A late child response after navigation away must not steal the new view.
  const staleOpened = [];
  let resolveStale;
  const staleRecord = {
    id: 'run-stale',
    pending_recoveries: [{ id: 'r-stale', agent_id: 'claude', options: [] }],
  };
  const staleHarness = chatSandbox({
    current: staleRecord,
    api: () =>
      new Promise((resolve) => {
        resolveStale = resolve;
      }),
    openSession: async (id) => {
      staleOpened.push(id);
    },
  });
  staleHarness.sandbox.current = staleRecord;
  const stalePending = staleHarness.helpers.recoverSession(
    staleRecord,
    staleRecord.pending_recoveries[0],
    'claude',
    [{ disabled: false }],
  );
  staleHarness.sandbox.current = { id: 'run-other', pending_recoveries: [] };
  resolveStale({ session_id: 'child-stale' });
  assert.equal(await stalePending, true);
  assert.equal(staleOpened.length, 0);
  assert.equal(staleHarness.helpers.recoveryStatus('run-stale', 'r-stale'), 'done');

  // Existing active-run recovery without a child id keeps the in-place flow.
  const inPlaceOpened = [];
  const inPlaceRecord = {
    id: 'run-in-place',
    pending_recoveries: [{ id: 'r-place', agent_id: 'claude', options: [] }],
  };
  const inPlaceHarness = chatSandbox({
    current: inPlaceRecord,
    api: async () => ({ ok: true, recovery_id: 'r-place', profile_id: 'claude' }),
    openSession: async (id) => {
      inPlaceOpened.push(id);
    },
  });
  inPlaceHarness.sandbox.current = inPlaceRecord;
  const kept = await inPlaceHarness.helpers.recoverSession(
    inPlaceRecord,
    inPlaceRecord.pending_recoveries[0],
    'claude',
    [{ disabled: false }],
  );
  assert.equal(kept, true);
  assert.equal(inPlaceOpened.length, 0);
  assert.match(inPlaceHarness.state.warnings.join(' '), /Recovery started\./);
});

test('parallel coding consent explains token-budget transient errors and enforces the limit', () => {
  const source = read('web', 'parallel-team.js');
  const html = read('web', 'index.html');
  const key =
    'Under a reported token budget, transient errors still count as agent calls and leave usage unknown. The max reported tokens limit is still enforced.';
  assert.ok(source.includes(key));
  assert.ok(html.includes('data-t="' + key + '"'));
  const localeSource = read('web', 'locales', 'zh-CN.json');
  const locale = JSON.parse(localeSource);
  assert.equal(typeof locale[key], 'string', key);
  assert.notEqual(locale[key], key, key);
  const line = localeSource.split('\n').find((entry) => entry.trimStart().startsWith(JSON.stringify(key) + ':'));
  assert.ok(line, 'token budget transient note needs a locale entry');
  assert.ok(!/[^\x00-\x7f]/.test(line), 'Chinese locale values must use ASCII unicode escapes');
  const consent = team.parallelTeamConsentModel({
    leadProfile: { id: 'claude', name: 'Claude Code', engine: 'claude' },
    workerProfiles: [{ id: 'codex', name: 'Codex', engine: 'codex' }],
    coding: true,
    repairs: 0,
  });
  const text = consent.entries.map((entry) => entry.key).join('\n');
  assert.match(text, /count as agent calls/i);
  assert.match(text, /usage unknown/i);
  assert.match(text, /max reported tokens/i);
  const restartKey =
    'Navo restarted while {name} was running. The paused request can resume in a new task: retry the original agent or choose an approved team member.';
  assert.equal(typeof locale[restartKey], 'string', restartKey);
  assert.notEqual(locale[restartKey], restartKey, restartKey);
});

test('parallel coding consent explains possible paid retries and the shared budget', () => {
  const source = read('web', 'parallel-team.js');
  assert.match(source, /paid model calls/i);
  assert.match(source, /transient-error retries/i);
  assert.match(source, /same shared budget/i);
  const consent = team.parallelTeamConsentModel({
    leadProfile: { id: 'claude', name: 'Claude Code', engine: 'claude' },
    workerProfiles: [{ id: 'codex', name: 'Codex', engine: 'codex' }],
    coding: true,
    repairs: 0,
  });
  const text = consent.entries.map((entry) => entry.key).join('\n');
  assert.match(text, /paid model calls/i);
  assert.match(text, /transient-error retries/i);
  assert.match(text, /same shared budget/i);
  const locale = JSON.parse(read('web', 'locales', 'zh-CN.json'));
  const key =
    'Automatic transient-error retries in project coding are attempted up to twice and may make paid model calls. Automatic repairs and manual recoveries may also make paid model calls. All of these calls draw on the same shared budget, and a call already in progress can exceed the remaining allowance.';
  assert.equal(typeof locale[key], 'string');
  assert.notEqual(locale[key], key);
});
