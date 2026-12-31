const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const {
  buildChatTrace,
  chatTraceFormatDuration,
  chatTraceSelectRows,
} = require('../web/chat-trace.js');

const WORKSPACE = 'C:/repo';
const CANDIDATE = 'cand-1';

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
    created_at_ms: 100,
    updated_at_ms: 500,
    ...overrides,
  };
}

function assignment(lead, reviewer = null) {
  return {
    lead: { id: lead.id, name: lead.name, engine: lead.engine, model: 'm' },
    reviewer: reviewer
      ? { id: reviewer.id, name: reviewer.name, engine: reviewer.engine, model: 'm' }
      : null,
    workflow: null,
  };
}

function eventsOf(...events) {
  return [{ type: 'run_started', run_dir: 'run', transcript_path: 'transcript.md' }, ...events];
}

function doneTurn(turn, agent, output, extra = {}) {
  return {
    type: 'turn_finished',
    turn,
    agent,
    raw_output: 'FINAL: ' + output,
    final_text: output,
    wait: false,
    duration_ms: 100,
    ...extra,
  };
}

test('single running session shows active agent, live preview and real elapsed time', () => {
  const record = row('single', {
    status: 'running',
    lead_id: 'claude',
    lead_engine: 'claude',
    lead_name: 'Claude Code',
    created_at_ms: 1000,
    updated_at_ms: 1000,
    events: eventsOf({ type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] }),
    live: 'Reading the test file\nUpdating the boundary check',
  });
  const trace = buildChatTrace({ record, rows: [record], now: 6400 });
  assert.equal(trace.status, 'running');
  assert.equal(trace.active, true);
  assert.equal(trace.ticking, true);
  assert.equal(trace.elapsedMs, 5400);
  assert.equal(trace.elapsed, '5.4 s');
  assert.equal(trace.agents.length, 1);
  const agent = trace.agents[0];
  assert.equal(agent.name, 'Claude Code');
  assert.equal(agent.role, 'lead');
  assert.equal(agent.state, 'active');
  assert.equal(agent.doing, 'Updating the boundary check');
  assert.equal(trace.edges.length, 0);
  assert.equal(trace.errors.length, 0);
  const liveSteps = trace.steps.filter((step) => step.live);
  assert.equal(liveSteps.length, 1);
  assert.equal(liveSteps[0].kind, 'turn');
  assert.equal(liveSteps[0].preview, 'Updating the boundary check');
});

test('completed single session reports completed state and static wall elapsed', () => {
  const record = row('done', {
    status: 'completed',
    created_at_ms: 2000,
    updated_at_ms: 6500,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      doneTurn(1, 'claude', 'All set', { duration_ms: 4200 }),
      { type: 'finished', output: 'All set' },
    ),
  });
  const trace = buildChatTrace({ record, rows: [record], now: 99999 });
  assert.equal(trace.status, 'completed');
  assert.equal(trace.active, false);
  assert.equal(trace.ticking, false);
  assert.equal(trace.elapsedMs, 4500);
  assert.equal(trace.elapsed, '4.5 s');
  assert.equal(trace.agents.length, 1);
  assert.equal(trace.agents[0].state, 'completed');
  assert.equal(trace.agents[0].doing, 'FINAL: All set');
  assert.equal(trace.agents[0].turns, 1);
  assert.equal(trace.agents[0].durationMs, 4200);
  assert.equal(
    trace.steps.some((step) => step.live),
    false,
  );
  const turnStep = trace.steps.find((step) => step.kind === 'turn');
  assert.equal(turnStep.brief, 'All set');
  assert.equal(turnStep.preview, 'FINAL: All set');
  assert.equal(trace.steps.at(-1).title, 'Completed');
});

test('peer review shows directional review links and waiting versus active agents', () => {
  const record = row('review', {
    status: 'running',
    assignment: assignment(
      { id: 'writer', name: 'Writer', engine: 'api' },
      { id: 'critic', name: 'Critic', engine: 'api' },
    ),
    lead_id: 'writer',
    lead_engine: 'api',
    lead_name: 'Writer',
    created_at_ms: 1000,
    updated_at_ms: 1800,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'writer', peer: 'critic', inbox: [] },
      doneTurn(1, 'writer', 'draft'),
      {
        type: 'message',
        auto: true,
        message: { id: 'm1', from: 'writer', to: 'critic', text: 'Lead candidate for review' },
      },
      { type: 'turn_started', turn: 2, agent: 'critic', peer: 'writer', inbox: [] },
    ),
    live: 'Checking the edge case',
  });
  const trace = buildChatTrace({ record, rows: [record], now: 2800 });
  const writer = trace.agents.find((agent) => agent.name === 'Writer');
  const critic = trace.agents.find((agent) => agent.name === 'Critic');
  assert.equal(writer.role, 'lead');
  assert.equal(writer.state, 'waiting');
  assert.equal(critic.role, 'reviewer');
  assert.equal(critic.state, 'active');
  assert.equal(critic.doing, 'Checking the edge case');
  assert.equal(trace.edges.length, 1);
  const edge = trace.edges[0];
  assert.equal(edge.kind, 'review');
  assert.equal(edge.fromName, 'Writer');
  assert.equal(edge.toName, 'Critic');
  assert.equal(edge.label, 'Review');
  assert.equal(edge.detail, 'Lead candidate for review');
  assert.equal(edge.active, true);
  assert.equal(edge.count, 1);
});

test('review feedback flows back to the lead and repeated relays collapse with a count', () => {
  const record = row('reviewed', {
    status: 'running',
    assignment: assignment(
      { id: 'writer', name: 'Writer', engine: 'api' },
      { id: 'critic', name: 'Critic', engine: 'api' },
    ),
    lead_id: 'writer',
    lead_engine: 'api',
    lead_name: 'Writer',
    created_at_ms: 1000,
    updated_at_ms: 2100,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'writer', peer: 'critic', inbox: [] },
      doneTurn(1, 'writer', 'draft'),
      {
        type: 'message',
        auto: true,
        message: { id: 'm1', from: 'writer', to: 'critic', text: 'First request' },
      },
      {
        type: 'message',
        auto: true,
        message: { id: 'm2', from: 'writer', to: 'critic', text: 'Updated request' },
      },
      { type: 'turn_started', turn: 2, agent: 'critic', peer: 'writer', inbox: [] },
      doneTurn(2, 'critic', 'Needs a fix'),
      {
        type: 'message',
        auto: false,
        message: { id: 'm3', from: 'critic', to: 'writer', text: 'Please cover the zero case' },
      },
      { type: 'turn_started', turn: 3, agent: 'writer', peer: 'critic', inbox: [] },
    ),
    live: 'Adding the zero case test',
  });
  const trace = buildChatTrace({ record, rows: [record], now: 2600 });
  assert.equal(trace.edges.length, 2);
  const forward = trace.edges.find((edge) => edge.fromName === 'Writer');
  const reverse = trace.edges.find((edge) => edge.fromName === 'Critic');
  assert.equal(forward.kind, 'review');
  assert.equal(forward.count, 2);
  assert.equal(forward.detail, 'Updated request');
  assert.equal(reverse.kind, 'review');
  assert.equal(reverse.toName, 'Writer');
  assert.equal(reverse.detail, 'Please cover the zero case');
  assert.equal(reverse.active, true);
  assert.equal(trace.agents.find((agent) => agent.name === 'Critic').state, 'waiting');
  assert.equal(trace.agents.find((agent) => agent.name === 'Writer').state, 'active');
});

test('wait: true leaves the agent waiting until the peer becomes active', () => {
  const record = row('waiting', {
    status: 'running',
    assignment: assignment(
      { id: 'writer', name: 'Writer', engine: 'api' },
      { id: 'critic', name: 'Critic', engine: 'api' },
    ),
    lead_id: 'writer',
    lead_engine: 'api',
    lead_name: 'Writer',
    created_at_ms: 1000,
    updated_at_ms: 1500,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'writer', peer: 'critic', inbox: [] },
      doneTurn(1, 'writer', 'WAIT: need critic input', { wait: true }),
    ),
  });
  const trace = buildChatTrace({ record, rows: [record], now: 2000 });
  assert.equal(trace.agents.find((agent) => agent.name === 'Writer').state, 'waiting');
  assert.equal(trace.agents.find((agent) => agent.name === 'Critic').state, 'waiting');
  assert.equal(
    trace.agents.some((agent) => agent.state === 'active'),
    false,
  );
});

test('delivery review creates a directional review edge from real reviewer events', () => {
  const record = row('delivery', {
    status: 'completed',
    assignment: assignment(
      { id: 'lead1', name: 'Lead', engine: 'api' },
      { id: 'rev1', name: 'Rev', engine: 'api' },
    ),
    lead_id: 'lead1',
    lead_engine: 'api',
    lead_name: 'Lead',
    created_at_ms: 100,
    updated_at_ms: 400,
    events: eventsOf(
      { type: 'delivery', attempt: 1, phase: 'implement', report: null },
      { type: 'turn_started', turn: 1, agent: 'lead1', peer: 'rev1', inbox: [] },
      doneTurn(1, 'lead1', 'done', { duration_ms: 40 }),
      { type: 'delivery', attempt: 1, phase: 'review', report: null },
      { type: 'turn_started', turn: 2, agent: 'rev1', peer: 'lead1', inbox: [] },
      doneTurn(2, 'rev1', 'APPROVE\nLooks good', { duration_ms: 25 }),
      { type: 'finished', output: 'done' },
    ),
  });
  const trace = buildChatTrace({ record, rows: [record], now: 500 });
  assert.equal(trace.edges.length, 1);
  const edge = trace.edges[0];
  assert.equal(edge.kind, 'review');
  assert.equal(edge.fromName, 'Lead');
  assert.equal(edge.toName, 'Rev');
  assert.equal(edge.label, 'Review');
  assert.match(edge.detail, /^APPROVE/);
  assert.equal(edge.from === edge.to, false);
  assert.ok(trace.agents.some((agent) => agent.name === 'Navo' && agent.role === 'system'));
});

test('delivery revision creates the reverse review edge back to the lead', () => {
  const record = row('revision', {
    status: 'running',
    assignment: assignment(
      { id: 'lead1', name: 'Lead', engine: 'api' },
      { id: 'rev1', name: 'Rev', engine: 'api' },
    ),
    lead_id: 'lead1',
    lead_engine: 'api',
    lead_name: 'Lead',
    created_at_ms: 100,
    updated_at_ms: 300,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'lead1', peer: 'rev1', inbox: [] },
      doneTurn(1, 'lead1', 'first try'),
      { type: 'delivery', attempt: 1, phase: 'review', report: null },
      { type: 'turn_started', turn: 2, agent: 'rev1', peer: 'lead1', inbox: [] },
      doneTurn(2, 'rev1', 'REVISE\nMissing edge case'),
      { type: 'delivery', attempt: 1, phase: 'revision', report: null },
      { type: 'turn_started', turn: 3, agent: 'lead1', peer: 'rev1', inbox: [] },
    ),
    live: 'Fixing the missing case',
  });
  const trace = buildChatTrace({ record, rows: [record], now: 400 });
  const fromLead = trace.edges.find((edge) => edge.fromName === 'Lead');
  const fromRev = trace.edges.find((edge) => edge.fromName === 'Rev');
  assert.ok(fromLead);
  assert.ok(fromRev);
  assert.equal(fromLead.toName, 'Rev');
  assert.equal(fromRev.toName, 'Lead');
  assert.match(fromRev.detail, /^REVISE/);
  assert.equal(fromRev.active, true);
  assert.equal(trace.agents.find((agent) => agent.name === 'Lead').state, 'active');
});

test('cross-session handoffs preserve chain order and directional targets', () => {
  const rootRow = row('root', {
    status: 'failed',
    lead_id: 'writer',
    lead_engine: 'api',
    lead_name: 'Writer',
    error: 'AssertionError: expected 100 to ship free',
    created_at_ms: 100,
    updated_at_ms: 250,
  });
  const root = {
    ...rootRow,
    assignment: assignment({ id: 'writer', name: 'Writer', engine: 'api' }),
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'writer', peer: '', inbox: [] },
      doneTurn(1, 'writer', 'implemented', { duration_ms: 50 }),
      {
        type: 'delivery',
        attempt: 1,
        phase: 'tested',
        report: {
          command: 'node --test',
          exit_code: 1,
          duration_ms: 5,
          passed: false,
          tests: 2,
          problem: 'AssertionError: expected 100 to ship free',
          original: { files: 1, changed: 0, removed: 0, replay: false },
        },
      },
      { type: 'failed', error: 'AssertionError: expected 100 to ship free' },
    ),
  };
  const diagRow = row('diag', {
    parent_id: 'root',
    purpose: 'diagnose',
    status: 'completed',
    lead_id: 'checker',
    lead_engine: 'api',
    lead_name: 'Checker',
    output: 'Boundary uses > instead of >=.',
    created_at_ms: 260,
    updated_at_ms: 400,
  });
  const diag = {
    ...diagRow,
    assignment: assignment({ id: 'checker', name: 'Checker', engine: 'api' }),
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'checker', peer: '', inbox: [] },
      doneTurn(1, 'checker', 'Boundary uses > instead of >=.', { duration_ms: 30 }),
      { type: 'finished', output: 'Boundary uses > instead of >=.' },
    ),
  };
  const repairRow = row('repair', {
    parent_id: 'diag',
    purpose: 'repair',
    status: 'running',
    lead_id: 'writer',
    lead_engine: 'api',
    lead_name: 'Writer',
    created_at_ms: 500,
    updated_at_ms: 900,
    events: [],
  });
  const repair = {
    ...repairRow,
    assignment: assignment({ id: 'writer', name: 'Writer', engine: 'api' }),
    events: eventsOf({ type: 'turn_started', turn: 1, agent: 'writer', peer: '', inbox: [] }),
    live: 'Applying the boundary fix',
  };
  const rows = [rootRow, diagRow, repairRow];
  assert.deepEqual(
    chatTraceSelectRows(repair, rows).map((item) => item.id),
    ['root', 'diag', 'repair'],
  );
  const trace = buildChatTrace({ record: repair, rows, records: [root, diag, repair], now: 2000 });
  assert.equal(trace.status, 'running');
  assert.equal(trace.ticking, true);
  assert.deepEqual(
    trace.sessions.map((session) => [session.label, session.status, session.focused]),
    [
      ['Original task', 'failed', false],
      ['Diagnosis', 'completed', false],
      ['Repair', 'running', true],
    ],
  );
  const handoffs = trace.edges.filter((edge) => edge.kind === 'handoff');
  assert.equal(handoffs.length, 2);
  assert.deepEqual(
    handoffs.map((edge) => [edge.fromName, edge.toName, edge.label]),
    [
      ['Writer', 'Checker', 'Diagnosis handoff'],
      ['Checker', 'Writer', 'Repair handoff'],
    ],
  );
  assert.match(handoffs[0].detail, /AssertionError/);
  assert.match(handoffs[1].detail, /Boundary uses >/);
  assert.equal(handoffs[1].active, true);
  assert.equal(trace.agents.find((agent) => agent.name === 'Writer').state, 'active');
  assert.equal(trace.agents.find((agent) => agent.name === 'Checker').state, 'completed');
  assert.equal(trace.errors.length >= 1, true);
  assert.match(trace.errors[0].text, /AssertionError/);
  assert.equal(
    trace.steps.some((step) => step.sessionLabel === 'Diagnosis'),
    true,
  );
  assert.equal(
    trace.steps.find((step) => step.title === 'Diagnosis handoff').sessionLabel,
    'Diagnosis',
  );
});

test('failed agent turns and queued sessions surface errors without fake active work', () => {
  const failed = row('failed', {
    status: 'failed',
    lead_id: 'claude',
    lead_engine: 'claude',
    lead_name: 'Claude Code',
    error: 'CLI crashed',
    created_at_ms: 100,
    updated_at_ms: 400,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      { type: 'failed', error: 'CLI crashed' },
    ),
  });
  const trace = buildChatTrace({ record: failed, rows: [failed], now: 500 });
  assert.equal(trace.status, 'failed');
  assert.equal(trace.active, false);
  const agent = trace.agents.find((item) => item.name === 'Claude Code');
  assert.equal(agent.state, 'failed');
  assert.match(agent.doing, /CLI crashed/);
  assert.equal(
    trace.errors.some((error) => /CLI crashed/.test(error.text)),
    true,
  );
  assert.equal(
    trace.steps.some((step) => step.failed),
    true,
  );

  const queued = row('queued', {
    status: 'queued',
    lead_id: 'lead1',
    lead_engine: 'api',
    lead_name: 'Lead',
    created_at_ms: 1000,
    updated_at_ms: 1000,
    events: [],
    assignment: assignment(
      { id: 'lead1', name: 'Lead', engine: 'api' },
      { id: 'rev1', name: 'Rev', engine: 'api' },
    ),
  });
  const waiting = buildChatTrace({ record: queued, rows: [queued], now: 3500 });
  assert.equal(waiting.status, 'queued');
  assert.equal(waiting.active, true);
  assert.equal(waiting.ticking, true);
  assert.equal(
    waiting.agents.every((item) => item.state === 'waiting'),
    true,
  );
  assert.equal(
    waiting.agents.some((item) => item.state === 'active'),
    false,
  );
  assert.equal(waiting.edges.length, 0);
  assert.equal(
    waiting.steps.some((step) => step.title === 'Queued' || step.title === 'Waiting'),
    true,
  );
});

test('completed repaired sessions do not surface resolved earlier failures', () => {
  const record = row('resolved', {
    status: 'completed',
    lead_id: 'claude',
    lead_engine: 'claude',
    lead_name: 'Claude Code',
    created_at_ms: 100,
    updated_at_ms: 900,
    events: eventsOf(
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      doneTurn(1, 'claude', 'attempt one'),
      {
        type: 'delivery',
        attempt: 1,
        phase: 'tested',
        report: {
          command: 'node --test',
          exit_code: 1,
          duration_ms: 4,
          passed: false,
          tests: 1,
          problem: 'Old failure',
          original: { files: 1, changed: 0, removed: 0, replay: false },
        },
      },
      { type: 'turn_started', turn: 2, agent: 'claude', peer: '', inbox: [] },
      doneTurn(2, 'claude', 'attempt two'),
      {
        type: 'delivery',
        attempt: 1,
        phase: 'tested',
        report: {
          command: 'node --test',
          exit_code: 0,
          duration_ms: 4,
          passed: true,
          tests: 1,
          original: { files: 1, changed: 0, removed: 0, replay: false },
        },
      },
      { type: 'finished', output: 'attempt two' },
    ),
  });
  const trace = buildChatTrace({ record, rows: [record], now: 2000 });
  assert.equal(trace.status, 'completed');
  assert.equal(trace.errors.length, 0);
  assert.equal(trace.agents.find((agent) => agent.name === 'Claude Code').state, 'completed');
});

test('duration formatting, translator hooks and English-only source', () => {
  assert.equal(chatTraceFormatDuration(0), '0 ms');
  assert.equal(chatTraceFormatDuration(950), '950 ms');
  assert.equal(chatTraceFormatDuration(5400), '5.4 s');
  assert.equal(chatTraceFormatDuration(42000), '42 s');
  assert.equal(chatTraceFormatDuration(125000), '2m 5s');
  assert.equal(chatTraceFormatDuration(null), '');

  const previous = globalThis.t;
  globalThis.t = (key) =>
    ({
      Execution: 'localized Execution',
      Running: 'localized Running',
      Completed: 'localized Completed',
      Waiting: 'localized Waiting',
      Review: 'localized Review',
      'Lead agent': 'localized Lead agent',
      Reviewer: 'localized Reviewer',
      'Diagnosis handoff': 'localized Diagnosis handoff',
      'Show {n} earlier steps': 'localized Show {n} earlier steps',
    })[key] || key;
  try {
    const record = row('localized', {
      status: 'completed',
      lead_id: 'claude',
      lead_engine: 'claude',
      lead_name: 'Claude Code',
      created_at_ms: 100,
      updated_at_ms: 300,
      events: eventsOf(
        { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
        doneTurn(1, 'claude', 'done'),
        { type: 'finished', output: 'done' },
      ),
    });
    const trace = buildChatTrace({ record, rows: [record], now: 500 });
    assert.equal(trace.statusLabel, 'localized Completed');
    assert.equal(trace.agents[0].stateLabel, 'localized Completed');
    assert.equal(trace.agents[0].roleLabel, 'localized Lead agent');
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }

  const source = fs.readFileSync(path.join(__dirname, '..', 'web', 'chat-trace.js'), 'utf8');
  assert.doesNotMatch(source, /[\u4e00-\u9fff]/);
  const css = fs.readFileSync(path.join(__dirname, '..', 'web', 'chat-trace.css'), 'utf8');
  assert.match(css, /@media\s*\(max-width:\s*600px\)/);
  assert.match(css, /\.chatTraceEdges/);
});

test('chat view mounts the trace in the right-hand rail and syncs during polling', () => {
  const chat = fs.readFileSync(path.join(__dirname, '..', 'web', 'chat.js'), 'utf8');
  const css = fs.readFileSync(path.join(__dirname, '..', 'web', 'chat-trace.css'), 'utf8');
  assert.match(chat, /rail\.id = 'executionRail'/);
  assert.match(chat, /chatTraceMount\(r,\s*body/);
  assert.match(chat, /mountParallel\(r,\s*body/);
  assert.match(chat, /chatTraceSync\(r\)/);
  assert.match(chat, /syncExecutionRail\(r\)/);
  assert.doesNotMatch(chat, /chatTraceMount\(r,\s*article/);
  assert.doesNotMatch(chat, /mountParallel\(r,\s*article/);
  assert.match(chat, /openRunTrace\(r\.id\)/, 'existing full trace drilldown is preserved');
  assert.match(css, /\.executionRail/);
  assert.match(css, /data-execution-rail-layout='wide'/);
});
