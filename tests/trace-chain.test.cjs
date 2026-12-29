const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { traceChainRows, buildTraceChain } = require('../web/trace-chain.js');
const zhCN = require('../web/locales/zh-CN.json');

const WORKSPACE = 'C:/repo';
const CANDIDATE = 'cand-1';
const STEP_KEYS = [
  'detail',
  'durationMs',
  'failed',
  'kind',
  'lane',
  'live',
  'sessionId',
  'sessionIndex',
  'sessionLabel',
  'target',
  'title',
  'turn',
].sort();
const KINDS = new Set(['start', 'turn', 'message', 'check', 'end', 'error', 'queue']);

function row(id, overrides = {}) {
  return {
    id,
    workspace: WORKSPACE,
    candidate_id: CANDIDATE,
    parent_id: null,
    purpose: null,
    status: 'completed',
    task: 'Task ' + id,
    lead_id: 'claude',
    lead_engine: 'claude',
    lead_name: 'Claude Code',
    output: null,
    error: null,
    created_at_ms: 1,
    updated_at_ms: 0,
    ...overrides,
  };
}

function record(id, overrides = {}) {
  return {
    id,
    workspace: WORKSPACE,
    candidate_id: CANDIDATE,
    status: 'completed',
    task: 'Task ' + id,
    lead_agent: 'claude',
    output: 'done ' + id,
    error: null,
    events: [
      { type: 'run_started', run_dir: 'run-' + id, transcript_path: 'transcript-' + id },
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'FINAL: ' + id,
        final_text: id,
        wait: false,
        duration_ms: 10,
      },
      { type: 'finished', output: 'done ' + id },
    ],
    ...overrides,
  };
}

function assignment(id, name, engine) {
  return {
    lead: { id, name, engine, model: 'model-a' },
    reviewer: null,
    workflow: null,
  };
}

function assertChainShape(trace) {
  assert.ok(Array.isArray(trace.lanes));
  assert.ok(Array.isArray(trace.steps));
  assert.equal(typeof trace.status, 'string');
  for (const lane of trace.lanes) {
    assert.deepEqual(Object.keys(lane).sort(), ['id', 'name']);
    assert.equal(typeof lane.id, 'string');
    assert.equal(typeof lane.name, 'string');
    assert.ok(lane.id && lane.name);
  }
  const laneIds = new Set(trace.lanes.map((lane) => lane.id));
  assert.ok(laneIds.has('navo'));
  for (const step of trace.steps) {
    assert.deepEqual(Object.keys(step).sort(), STEP_KEYS);
    assert.ok(laneIds.has(step.lane), 'lane exists: ' + step.lane);
    assert.ok(KINDS.has(step.kind), 'kind: ' + step.kind);
    assert.equal(typeof step.title, 'string');
    assert.equal(typeof step.detail, 'string');
    assert.equal(typeof step.live, 'boolean');
    assert.equal(typeof step.failed, 'boolean');
    assert.ok(step.durationMs === null || typeof step.durationMs === 'number');
    assert.ok(step.turn === null || typeof step.turn === 'number');
    assert.ok(step.target === null || laneIds.has(step.target));
    assert.equal(typeof step.sessionId, 'string');
    assert.ok(Number.isInteger(step.sessionIndex) && step.sessionIndex >= 1);
    assert.equal(typeof step.sessionLabel, 'string');
    assert.ok(step.sessionLabel);
  }
}

test('traceChainRows follows newest child branches and pins the selected path', () => {
  const rows = [
    row('r-new', { parent_id: 'd-new', purpose: 'repair', created_at_ms: 350 }),
    row('root', { status: 'failed', created_at_ms: 100 }),
    row('r-old', { parent_id: 'd-old', purpose: 'repair', created_at_ms: 250 }),
    row('cross-candidate', {
      parent_id: 'root',
      purpose: 'diagnose',
      candidate_id: 'cand-2',
      created_at_ms: 950,
    }),
    row('d-old', { parent_id: 'root', purpose: 'diagnose', created_at_ms: 200 }),
    row('cross-project', {
      parent_id: 'root',
      purpose: 'diagnose',
      workspace: 'C:/other',
      created_at_ms: 900,
    }),
    row('d-new', { parent_id: 'root', purpose: 'diagnose', created_at_ms: 300 }),
    row('chat', { parent_id: 'root', candidate_id: '', created_at_ms: 990 }),
  ];

  assert.deepEqual(
    traceChainRows(rows, 'root').map((item) => item.id),
    ['root', 'd-new', 'r-new'],
  );
  // A selected branch stays pinned even when a newer sibling branch exists.
  assert.deepEqual(
    traceChainRows(rows, 'd-old').map((item) => item.id),
    ['root', 'd-old', 'r-old'],
  );
  assert.deepEqual(
    traceChainRows(rows, 'r-new').map((item) => item.id),
    ['root', 'd-new', 'r-new'],
  );
  assert.deepEqual(
    traceChainRows(rows, 'cross-project').map((item) => item.id),
    ['cross-project'],
  );
  assert.deepEqual(
    traceChainRows(rows, 'cross-candidate').map((item) => item.id),
    ['cross-candidate'],
  );
  // Ordinary chat without a candidate never joins a candidate chain.
  assert.deepEqual(
    traceChainRows(rows, 'chat').map((item) => item.id),
    ['chat'],
  );
  assert.deepEqual(traceChainRows(rows, 'missing'), []);
  assert.deepEqual(traceChainRows(rows, ''), []);
});

test('traceChainRows stays cycle safe', () => {
  const rows = [
    row('a', { parent_id: 'b', purpose: 'diagnose', created_at_ms: 100 }),
    row('b', { parent_id: 'c', purpose: 'repair', created_at_ms: 200 }),
    row('c', { parent_id: 'a', purpose: 'repair', created_at_ms: 300 }),
  ];
  const chain = traceChainRows(rows, 'a');
  assert.ok(chain.length <= 3);
  assert.equal(new Set(chain.map((item) => item.id)).size, chain.length);
  assert.ok(chain.some((item) => item.id === 'a'));
  assert.doesNotThrow(() => traceChainRows(rows, 'b'));
});

test('buildTraceChain keeps chronological order, real steps and chain metadata', () => {
  const diagnosisText = 'Root cause: boundary compares > instead of >=.';
  const repairText = 'Fixed boundary and original tests pass.';
  const rows = [
    row('root', {
      status: 'failed',
      task: 'Ship free shipping',
      lead_id: 'implementer',
      lead_engine: 'claude',
      lead_name: 'Implementer',
      created_at_ms: 100,
    }),
    row('diag', {
      parent_id: 'root',
      purpose: 'diagnose',
      task: 'Diagnose failure',
      lead_id: 'diagnoser',
      lead_engine: 'claude',
      lead_name: 'Diagnoser',
      output: diagnosisText,
      created_at_ms: 200,
    }),
    row('repair', {
      parent_id: 'diag',
      purpose: 'repair',
      task: 'Repair failure',
      lead_id: 'fixer',
      lead_engine: 'codex',
      lead_name: 'Fixer',
      output: repairText,
      created_at_ms: 300,
    }),
  ];
  const records = [
    record('root', {
      status: 'failed',
      output: 'Implemented candidate',
      assignment: assignment('implementer', 'Implementer', 'claude'),
      events: [
        { type: 'run_started', run_dir: 'run-root', transcript_path: 'transcript-root' },
        { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
        {
          type: 'turn_finished',
          turn: 1,
          agent: 'claude',
          raw_output: 'FINAL: implemented',
          final_text: 'implemented',
          wait: false,
          duration_ms: 20,
        },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'replayed',
          report: {
            command: 'node --test',
            exit_code: 1,
            duration_ms: 5,
            passed: false,
            tests: 2,
            problem: 'AssertionError: expected 100 to ship free',
            original: { files: 2, changed: 0, removed: 0, replay: true },
          },
        },
      ],
    }),
    record('diag', {
      output: diagnosisText,
      assignment: assignment('diagnoser', 'Diagnoser', 'claude'),
      events: [
        { type: 'run_started', run_dir: 'run-diag', transcript_path: 'transcript-diag' },
        { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
        {
          type: 'turn_finished',
          turn: 1,
          agent: 'claude',
          raw_output: diagnosisText,
          final_text: diagnosisText,
          wait: false,
          duration_ms: 30,
        },
        { type: 'finished', output: diagnosisText },
      ],
    }),
    record('repair', {
      output: repairText,
      assignment: assignment('fixer', 'Fixer', 'codex'),
      events: [
        { type: 'run_started', run_dir: 'run-repair', transcript_path: 'transcript-repair' },
        { type: 'turn_started', turn: 1, agent: 'codex', peer: '', inbox: [] },
        {
          type: 'turn_finished',
          turn: 1,
          agent: 'codex',
          raw_output: repairText,
          final_text: repairText,
          wait: false,
          duration_ms: 40,
        },
        { type: 'finished', output: repairText },
      ],
    }),
  ];

  const chainRows = traceChainRows(rows, 'root');
  assert.deepEqual(
    chainRows.map((item) => item.id),
    ['root', 'diag', 'repair'],
  );
  const trace = buildTraceChain(records, chainRows);
  assertChainShape(trace);
  assert.equal(trace.status, 'completed');
  assert.deepEqual(
    trace.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['implementer', 'Implementer'],
      ['diagnoser', 'Diagnoser'],
      ['fixer', 'Fixer'],
    ],
  );

  const handoffs = trace.steps.filter((step) => step.kind === 'message');
  assert.equal(handoffs.length, 2);
  assert.equal(handoffs[0].title, 'Diagnosis handoff');
  assert.equal(handoffs[0].lane, 'implementer');
  assert.equal(handoffs[0].target, 'diagnoser');
  assert.match(handoffs[0].detail, /^Implementer → Diagnoser\n/);
  assert.match(handoffs[0].detail, /AssertionError: expected 100 to ship free/);
  assert.equal(handoffs[0].sessionId, 'diag');
  assert.equal(handoffs[0].sessionIndex, 2);
  assert.equal(handoffs[0].sessionLabel, 'Diagnosis');

  assert.equal(handoffs[1].title, 'Repair handoff');
  assert.equal(handoffs[1].lane, 'diagnoser');
  assert.equal(handoffs[1].target, 'fixer');
  assert.match(handoffs[1].detail, /^Diagnoser → Fixer\n/);
  assert.match(handoffs[1].detail, /Root cause: boundary compares > instead of >=\./);
  assert.equal(handoffs[1].sessionId, 'repair');
  assert.equal(handoffs[1].sessionIndex, 3);
  assert.equal(handoffs[1].sessionLabel, 'Repair');

  const positions = {};
  trace.steps.forEach((step, index) => {
    if (step.kind === 'message') positions[step.sessionId] = index;
  });
  const rootIndexes = trace.steps
    .map((step, index) => (step.sessionId === 'root' ? index : -1))
    .filter((index) => index >= 0);
  const diagIndexes = trace.steps
    .map((step, index) => (step.sessionId === 'diag' && step.kind !== 'message' ? index : -1))
    .filter((index) => index >= 0);
  const repairIndexes = trace.steps
    .map((step, index) => (step.sessionId === 'repair' && step.kind !== 'message' ? index : -1))
    .filter((index) => index >= 0);
  assert.ok(positions.diag > rootIndexes.at(-1));
  assert.ok(positions.diag < diagIndexes[0]);
  assert.ok(positions.repair > diagIndexes.at(-1));
  assert.ok(positions.repair < repairIndexes[0]);

  const turns = trace.steps.filter((step) => step.kind === 'turn');
  assert.deepEqual(
    turns.map((step) => [
      step.lane,
      step.detail,
      step.durationMs,
      step.sessionIndex,
      step.sessionLabel,
    ]),
    [
      ['implementer', 'FINAL: implemented', 20, 1, 'Original task'],
      ['diagnoser', diagnosisText, 30, 2, 'Diagnosis'],
      ['fixer', repairText, 40, 3, 'Repair'],
    ],
  );
  assert.ok(
    trace.steps
      .filter((step) => step.sessionId === 'root')
      .every((step) => step.sessionIndex === 1 && step.sessionLabel === 'Original task'),
  );
  assert.ok(
    trace.steps
      .filter((step) => step.sessionId === 'diag' && step.kind !== 'message')
      .every((step) => step.sessionIndex === 2 && step.sessionLabel === 'Diagnosis'),
  );
  assert.ok(
    trace.steps
      .filter((step) => step.sessionId === 'repair' && step.kind !== 'message')
      .every((step) => step.sessionIndex === 3 && step.sessionLabel === 'Repair'),
  );
});

test('buildTraceChain uses summary fallbacks for null records and queued sessions', () => {
  const diagnosisText = 'Diagnosis from summary output.';
  const rows = [
    row('root', { status: 'failed', error: 'Root failed from summary', created_at_ms: 100 }),
    row('diag', {
      parent_id: 'root',
      purpose: 'diagnose',
      task: 'Diagnose from summary',
      lead_id: 'diagnoser',
      lead_engine: 'claude',
      lead_name: 'Diagnoser',
      output: diagnosisText,
      created_at_ms: 200,
    }),
    row('repair', {
      parent_id: 'diag',
      purpose: 'repair',
      task: 'Repair from summary',
      lead_id: 'fixer',
      lead_engine: 'codex',
      lead_name: 'Fixer',
      created_at_ms: 300,
    }),
  ];
  const records = [
    record('root'),
    null,
    record('repair', { assignment: assignment('fixer', 'Fixer', 'codex') }),
  ];
  const trace = buildTraceChain(records, rows);
  assertChainShape(trace);
  assert.ok(trace.lanes.some((lane) => lane.id === 'diagnoser' && lane.name === 'Diagnoser'));
  assert.ok(trace.lanes.some((lane) => lane.id === 'fixer' && lane.name === 'Fixer'));
  const diagSteps = trace.steps.filter(
    (step) => step.sessionId === 'diag' && step.kind !== 'message',
  );
  assert.ok(diagSteps.length >= 2);
  assert.ok(
    diagSteps.every((step) => step.sessionIndex === 2 && step.sessionLabel === 'Diagnosis'),
  );
  const repairHandoff = trace.steps.find((step) => step.title === 'Repair handoff');
  assert.ok(repairHandoff);
  assert.match(repairHandoff.detail, /^Diagnoser → Fixer\n/);
  assert.match(repairHandoff.detail, /Diagnosis from summary output\./);
  const diagnosisHandoff = trace.steps.find((step) => step.title === 'Diagnosis handoff');
  assert.match(diagnosisHandoff.detail, /Root failed from summary/);

  const queuedRows = [
    row('q-root', { created_at_ms: 100 }),
    row('q-diag', {
      parent_id: 'q-root',
      purpose: 'diagnose',
      status: 'queued',
      lead_id: 'queued-doc',
      lead_engine: 'claude',
      lead_name: 'Queue Doc',
      created_at_ms: 200,
    }),
  ];
  const queuedRecords = [
    record('q-root'),
    {
      status: 'queued',
      assignment: assignment('queued-doc', 'Queue Doc', 'claude'),
      events: [],
    },
  ];
  const queued = buildTraceChain(queuedRecords, queuedRows);
  assertChainShape(queued);
  assert.equal(queued.status, 'queued');
  const queuedChild = queued.steps.filter(
    (step) => step.sessionId === 'q-diag' && step.kind !== 'message',
  );
  assert.deepEqual(
    queuedChild.map((step) => [step.lane, step.kind, step.title]),
    [
      ['navo', 'queue', 'Queued'],
      ['queued-doc', 'queue', 'Waiting'],
    ],
  );
  assert.ok(
    queuedChild.every((step) => step.sessionIndex === 2 && step.sessionLabel === 'Diagnosis'),
  );
  const queuedHandoff = queued.steps.find((step) => step.title === 'Diagnosis handoff');
  assert.ok(queuedHandoff);
  assert.equal(queuedHandoff.target, 'queued-doc');
});

test('missing parents show localized detail without fake handoff edges', () => {
  const rows = [
    row('lost', {
      parent_id: 'ghost-parent',
      purpose: 'diagnose',
      lead_id: 'claude-b',
      lead_engine: 'claude',
      lead_name: 'Checker',
    }),
  ];
  const records = [record('lost', { assignment: assignment('claude-b', 'Checker', 'claude') })];
  assert.deepEqual(
    traceChainRows(rows, 'lost').map((item) => item.id),
    ['lost'],
  );
  const trace = buildTraceChain(records, rows);
  assertChainShape(trace);
  assert.equal(trace.steps.filter((step) => step.kind === 'message').length, 0);
  assert.ok(!trace.steps.some((step) => /handoff/.test(step.title)));
  const missing = trace.steps.find((step) => step.title === 'Missing parent session');
  assert.ok(missing);
  assert.equal(missing.kind, 'check');
  assert.equal(missing.lane, 'navo');
  assert.equal(missing.sessionId, 'lost');
  assert.equal(missing.sessionIndex, 1);
  assert.equal(missing.sessionLabel, 'Diagnosis');
  assert.match(missing.detail, /ghost-parent/);
  assert.equal(
    trace.lanes.some((lane) => lane.id === 'ghost-parent'),
    false,
  );
});

test('lanes reuse profiles by identity and keep same-CLI profiles separate', () => {
  const rows = [
    row('root', {
      lead_id: 'claude-a',
      lead_engine: 'claude',
      lead_name: 'Writer',
      created_at_ms: 100,
    }),
    row('diag', {
      parent_id: 'root',
      purpose: 'diagnose',
      lead_id: 'claude-b',
      lead_engine: 'claude',
      lead_name: 'Checker',
      created_at_ms: 200,
    }),
  ];
  const records = [
    record('root', {
      error: 'root failed',
      assignment: assignment('claude-a', 'Writer', 'claude'),
    }),
    record('diag', { assignment: assignment('claude-b', 'Checker', 'claude') }),
  ];
  const trace = buildTraceChain(records, rows);
  assertChainShape(trace);
  assert.deepEqual(
    trace.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['claude-a', 'Writer'],
      ['claude-b', 'Checker'],
    ],
  );
  assert.deepEqual(
    trace.steps.filter((step) => step.kind === 'turn').map((step) => step.lane),
    ['claude-a', 'claude-b'],
  );
  const handoff = trace.steps.find((step) => step.kind === 'message');
  assert.equal(handoff.lane, 'claude-a');
  assert.equal(handoff.target, 'claude-b');
  assert.match(handoff.detail, /^Writer → Checker\n/);
  assert.match(handoff.detail, /root failed/);

  const sharedRows = [
    row('s-root', {
      lead_id: 'claude-a',
      lead_engine: 'claude',
      lead_name: 'Writer',
      created_at_ms: 100,
    }),
    row('s-diag', {
      parent_id: 's-root',
      purpose: 'diagnose',
      lead_id: 'claude-a',
      lead_engine: 'claude',
      lead_name: 'Writer',
      created_at_ms: 200,
    }),
  ];
  const shared = buildTraceChain(
    [
      record('s-root', { assignment: assignment('claude-a', 'Writer', 'claude') }),
      record('s-diag', { assignment: assignment('claude-a', 'Writer', 'claude') }),
    ],
    sharedRows,
  );
  assertChainShape(shared);
  assert.deepEqual(
    shared.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['claude-a', 'Writer'],
    ],
  );
  const sharedHandoff = shared.steps.find((step) => step.kind === 'message');
  assert.equal(sharedHandoff.lane, 'claude-a');
  assert.equal(sharedHandoff.target, 'claude-a');
  assert.match(sharedHandoff.detail, /^Writer → Writer/);
});

test('chain labels, titles and missing parent detail follow the translator', () => {
  const previous = globalThis.t;
  const labels = {
    'Original task': '\u539f\u59cb\u4efb\u52a1',
    Diagnosis: '\u8bca\u65ad',
    Repair: '\u4fee\u590d',
    'Diagnosis handoff': '\u8bca\u65ad\u4ea4\u63a5',
    'Repair handoff': '\u4fee\u590d\u4ea4\u63a5',
    'Missing parent session': '\u7f3a\u5c11\u7236\u4f1a\u8bdd',
    'Parent session {id} is unavailable; no handoff edge is shown.':
      '\u7236\u4f1a\u8bdd {id} \u4e0d\u53ef\u7528\uff0c\u672a\u663e\u793a\u4ea4\u63a5\u8fde\u7ebf\u3002',
    'Parent session is unavailable; no handoff edge is shown.':
      '\u7236\u4f1a\u8bdd\u4e0d\u53ef\u7528\uff0c\u672a\u663e\u793a\u4ea4\u63a5\u8fde\u7ebf\u3002',
    '{source} → {target}': '{source} → {target}',
  };
  globalThis.t = (key) => (Object.hasOwn(labels, key) ? labels[key] : key);
  try {
    const rows = [
      row('t-root', {
        status: 'failed',
        lead_id: 'writer',
        lead_engine: 'claude',
        lead_name: 'Writer',
        created_at_ms: 100,
      }),
      row('t-diag', {
        parent_id: 't-root',
        purpose: 'diagnose',
        lead_id: 'checker',
        lead_engine: 'claude',
        lead_name: 'Checker',
        created_at_ms: 200,
      }),
    ];
    const records = [
      record('t-root', {
        status: 'failed',
        error: 'root error',
        assignment: assignment('writer', 'Writer', 'claude'),
      }),
      record('t-diag', { assignment: assignment('checker', 'Checker', 'claude') }),
    ];
    const trace = buildTraceChain(records, rows);
    assertChainShape(trace);
    const handoff = trace.steps.find((step) => step.kind === 'message');
    assert.equal(handoff.title, '\u8bca\u65ad\u4ea4\u63a5');
    assert.match(handoff.detail, /^Writer → Checker\n/);
    assert.equal(handoff.sessionLabel, '\u8bca\u65ad');
    assert.ok(trace.steps.some((step) => step.sessionLabel === '\u539f\u59cb\u4efb\u52a1'));
    assert.ok(
      trace.steps
        .filter((step) => step.sessionId === 't-diag' && step.kind !== 'message')
        .every((step) => step.sessionLabel === '\u8bca\u65ad'),
    );

    const missing = buildTraceChain(
      [null],
      [row('t-lost', { parent_id: 'ghost', purpose: 'repair', created_at_ms: 300 })],
    );
    assertChainShape(missing);
    const note = missing.steps.find((step) => step.title === '\u7f3a\u5c11\u7236\u4f1a\u8bdd');
    assert.ok(note);
    assert.equal(
      note.detail,
      '\u7236\u4f1a\u8bdd ghost \u4e0d\u53ef\u7528\uff0c\u672a\u663e\u793a\u4ea4\u63a5\u8fde\u7ebf\u3002',
    );
    assert.equal(note.sessionLabel, '\u4fee\u590d');

    const noParentId = buildTraceChain(
      [null],
      [row('t-lost-2', { purpose: 'diagnose', created_at_ms: 400 })],
    );
    const noteWithoutId = noParentId.steps.find(
      (step) => step.title === '\u7f3a\u5c11\u7236\u4f1a\u8bdd',
    );
    assert.ok(noteWithoutId);
    assert.equal(
      noteWithoutId.detail,
      '\u7236\u4f1a\u8bdd\u4e0d\u53ef\u7528\uff0c\u672a\u663e\u793a\u4ea4\u63a5\u8fde\u7ebf\u3002',
    );
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
});

test('locale entries and browser globals support the handoff chain view', () => {
  for (const key of [
    'Original task',
    'Diagnosis',
    'Repair',
    'Diagnosis handoff',
    'Repair handoff',
    'Handoff chain',
    'Session {n} of {total}',
    '{source} → {target}',
    'Missing parent session',
    'Parent session {id} is unavailable; no handoff edge is shown.',
    'Parent session is unavailable; no handoff edge is shown.',
  ]) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.ok(zhCN[key], key);
    assert.notEqual(zhCN[key], key, key);
  }
  assert.equal(typeof globalThis.traceChainRows, 'function');
  assert.equal(typeof globalThis.buildTraceChain, 'function');

  const empty = buildTraceChain();
  assertChainShape(empty);
  assert.deepEqual(empty.lanes, [{ id: 'navo', name: 'Navo' }]);
  assert.deepEqual(empty.steps, []);
  assert.equal(empty.status, '');
  assert.deepEqual(traceChainRows(), []);

  const cycleRows = [
    row('ca', { parent_id: 'cb', purpose: 'diagnose', created_at_ms: 100 }),
    row('cb', { parent_id: 'cc', purpose: 'repair', created_at_ms: 200 }),
    row('cc', { parent_id: 'ca', purpose: 'repair', created_at_ms: 300 }),
  ];
  const cycleChain = traceChainRows(cycleRows, 'ca');
  const cycleTrace = buildTraceChain(
    cycleChain.map((item) => record(item.id)),
    cycleChain,
  );
  assertChainShape(cycleTrace);

  const source = fs.readFileSync(path.join(__dirname, '..', 'web', 'trace-chain.js'), 'utf8');
  assert.doesNotMatch(source, /[\u4e00-\u9fff]/);
});
