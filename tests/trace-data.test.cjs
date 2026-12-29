const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { buildRunTrace } = require('../web/trace-data.js');

const TITLES = new Set([
  'Task started',
  'Queued',
  'Working',
  'Turn completed',
  'Message',
  'Relay',
  'Verification',
  'Test baseline',
  'Completed',
  'Failed',
  'Cancelled',
  'Waiting',
  'Stopped',
]);
const KINDS = new Set(['start', 'turn', 'message', 'check', 'end', 'error', 'queue']);

function assertTraceShape(trace) {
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
  assert.equal(trace.lanes.find((lane) => lane.id === 'navo').name, 'Navo');
  for (const step of trace.steps) {
    assert.deepEqual(Object.keys(step).sort(), [
      'detail',
      'durationMs',
      'failed',
      'kind',
      'lane',
      'live',
      'target',
      'title',
      'turn',
    ]);
    assert.ok(laneIds.has(step.lane), 'lane exists: ' + step.lane);
    assert.ok(KINDS.has(step.kind), 'kind: ' + step.kind);
    assert.ok(TITLES.has(step.title), 'title: ' + step.title);
    assert.equal(typeof step.detail, 'string');
    assert.equal(typeof step.live, 'boolean');
    assert.equal(typeof step.failed, 'boolean');
    assert.ok(step.durationMs === null || typeof step.durationMs === 'number');
    assert.ok(step.turn === null || typeof step.turn === 'number');
    assert.ok(step.target === null || laneIds.has(step.target));
  }
}

function stepsTitled(trace, title) {
  return trace.steps.filter((step) => step.title === title);
}

const assignment = {
  lead: { id: 'analyst', name: 'Analyst', engine: 'api', model: 'model-a' },
  reviewer: { id: 'critic', name: 'Critic', engine: 'api', model: 'model-b' },
  workflow: null,
};

test('real collaboration sequence keeps event order, turns and relays', () => {
  const trace = buildRunTrace({
    id: 's1',
    task: 'Review the change',
    status: 'completed',
    assignment,
    events: [
      {
        type: 'run_started',
        run_dir: 'C:/repo/.agent-hub/runs/1',
        transcript_path: 'C:/repo/.agent-hub/runs/1/transcript.md',
      },
      { type: 'turn_started', turn: 1, agent: 'analyst', peer: 'critic', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'analyst',
        raw_output: 'FINAL: draft',
        final_text: 'draft',
        wait: false,
        duration_ms: 1200,
      },
      {
        type: 'message',
        message: {
          id: 'm1',
          from: 'analyst',
          to: 'critic',
          text: 'Please review',
          created_at_ms: 900,
        },
        auto: false,
      },
      { type: 'turn_started', turn: 2, agent: 'critic', peer: 'analyst', inbox: [] },
      {
        type: 'turn_finished',
        turn: 2,
        agent: 'critic',
        raw_output: 'FINAL: looks good',
        final_text: 'looks good',
        wait: false,
        duration_ms: 800,
      },
      {
        type: 'message',
        message: {
          id: 'm2',
          from: 'critic',
          to: 'analyst',
          text: 'Candidate review',
          created_at_ms: 10,
        },
        auto: true,
      },
      { type: 'turn_started', turn: 3, agent: 'analyst', peer: 'critic', inbox: [] },
      {
        type: 'turn_finished',
        turn: 3,
        agent: 'analyst',
        raw_output: 'FINAL: done',
        final_text: 'done',
        wait: false,
        duration_ms: 500,
      },
      { type: 'finished', output: 'done' },
    ],
  });
  assertTraceShape(trace);
  assert.equal(trace.status, 'completed');
  assert.deepEqual(
    trace.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['analyst', 'Analyst'],
      ['critic', 'Critic'],
    ],
  );
  assert.deepEqual(
    trace.steps.map((step) => step.title),
    [
      'Task started',
      'Turn completed',
      'Message',
      'Turn completed',
      'Relay',
      'Turn completed',
      'Completed',
    ],
  );
  const turns = stepsTitled(trace, 'Turn completed');
  assert.deepEqual(
    turns.map((step) => [step.lane, step.turn, step.durationMs, step.detail]),
    [
      ['analyst', 1, 1200, 'FINAL: draft'],
      ['critic', 2, 800, 'FINAL: looks good'],
      ['analyst', 3, 500, 'FINAL: done'],
    ],
  );
  const messages = trace.steps.filter((step) => step.kind === 'message');
  assert.deepEqual(
    messages.map((step) => [step.title, step.lane, step.target, step.detail]),
    [
      ['Message', 'analyst', 'critic', 'Please review'],
      ['Relay', 'critic', 'analyst', 'Candidate review'],
    ],
  );
  const finalSteps = trace.steps.filter((step) => step.kind === 'end');
  assert.equal(finalSteps.length, 1);
  assert.equal(finalSteps[0].lane, 'navo');
  assert.equal(finalSteps[0].detail, 'done');
  assert.equal(finalSteps[0].failed, false);
  assert.equal(trace.steps.at(-1), finalSteps[0]);
});

test('assigned profiles keep their own names when both share an engine', () => {
  const trace = buildRunTrace({
    status: 'running',
    assignment,
    events: [
      { type: 'turn_started', turn: 1, agent: 'analyst', peer: 'critic', inbox: [] },
      { type: 'turn_started', turn: 2, agent: 'critic', peer: 'analyst', inbox: [] },
      {
        type: 'message',
        message: { from: 'critic', to: 'analyst', text: 'note' },
        auto: false,
      },
    ],
  });
  assertTraceShape(trace);
  assert.deepEqual(
    trace.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['analyst', 'Analyst'],
      ['critic', 'Critic'],
    ],
  );
  assert.equal(stepsTitled(trace, 'Working')[0].lane, 'analyst');
  assert.equal(stepsTitled(trace, 'Working')[1].lane, 'critic');

  // An ambiguous legacy engine key must not borrow the first profile's name.
  const ambiguous = buildRunTrace({
    status: 'running',
    assignment,
    events: [{ type: 'turn_started', turn: 1, agent: 'api', peer: '', inbox: [] }],
  });
  assertTraceShape(ambiguous);
  assert.deepEqual(ambiguous.lanes.at(-1), { id: 'api', name: 'Custom API' });
  assert.equal(ambiguous.lanes.find((lane) => lane.id === 'analyst').name, 'Analyst');
  assert.equal(ambiguous.lanes.find((lane) => lane.id === 'critic').name, 'Critic');
});

test('live stream and tool lines stay only on the active unfinished turn', () => {
  const trace = buildRunTrace({
    status: 'running',
    task: 'Fix the bug',
    live: 'Inspecting files\n\n› Bash  ·  npm test\nstill running',
    events: [
      {
        type: 'run_started',
        run_dir: 'C:/repo/.agent-hub/runs/1',
        transcript_path: 'C:/repo/.agent-hub/runs/1/transcript.md',
      },
      { type: 'turn_started', turn: 1, agent: 'claude', peer: 'codex', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'first pass',
        final_text: 'first pass',
        wait: false,
        duration_ms: 100,
      },
      { type: 'turn_started', turn: 2, agent: 'claude', peer: 'codex', inbox: [] },
    ],
  });
  assertTraceShape(trace);
  assert.equal(trace.steps[1].title, 'Turn completed');
  assert.equal(trace.steps[1].detail, 'first pass');
  assert.equal(trace.steps[1].live, false);
  const active = trace.steps.at(-1);
  assert.equal(active.title, 'Working');
  assert.equal(active.lane, 'claude');
  assert.equal(active.turn, 2);
  assert.equal(active.durationMs, null);
  assert.equal(active.live, true);
  assert.match(active.detail, /› Bash  ·  npm test/);
  assert.equal(trace.steps.filter((step) => step.live).length, 1);

  // A finished run never borrows a stale live stream.
  const finished = buildRunTrace({
    status: 'completed',
    live: 'stale live text\n› Read  ·  old.js',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'final output',
        final_text: 'final output',
        wait: false,
        duration_ms: 50,
      },
      { type: 'finished', output: 'final output' },
    ],
  });
  assertTraceShape(finished);
  assert.equal(finished.steps.filter((step) => step.live).length, 0);
  assert.ok(!finished.steps.some((step) => step.detail.includes('stale live text')));
});

test('cancelled and failed runs stop unfinished turns without live output', () => {
  const cancelled = buildRunTrace({
    status: 'cancelled',
    live: 'partial output\n› Bash  ·  sleep 10',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'turn_started', turn: 1, agent: 'claude', peer: 'codex', inbox: [] },
    ],
  });
  assertTraceShape(cancelled);
  assert.deepEqual(
    cancelled.steps.map((step) => [step.title, step.lane, step.live, step.detail]),
    [
      ['Task started', 'navo', false, ''],
      ['Stopped', 'claude', false, ''],
      ['Cancelled', 'navo', false, ''],
    ],
  );
  assert.equal(cancelled.steps[1].failed, false);
  assert.equal(cancelled.steps[2].kind, 'end');
  assert.ok(!cancelled.steps.some((step) => step.detail.includes('partial output')));

  const failed = buildRunTrace({
    status: 'failed',
    error: 'provider error',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'turn_started', turn: 1, agent: 'codex', peer: 'claude', inbox: [] },
    ],
  });
  assertTraceShape(failed);
  assert.deepEqual(
    failed.steps.map((step) => [step.title, step.lane, step.failed]),
    [
      ['Task started', 'navo', false],
      ['Stopped', 'codex', true],
      ['Failed', 'navo', true],
    ],
  );
  assert.equal(failed.steps[1].kind, 'turn');
  assert.equal(failed.steps[2].detail, 'provider error');
  assert.equal(failed.steps.filter((step) => step.kind === 'error').length, 1);
});

test('turn binding handles wait flags, duplicate events and interleaved agents', () => {
  const waiting = buildRunTrace({
    status: 'running',
    events: [
      { type: 'turn_started', turn: 1, agent: 'claude', peer: 'codex', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'WAIT',
        final_text: null,
        wait: true,
        duration_ms: 40,
      },
      // A duplicate completion must not create a second turn step.
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'WAIT',
        final_text: null,
        wait: true,
        duration_ms: 40,
      },
    ],
  });
  assertTraceShape(waiting);
  assert.equal(waiting.steps.filter((step) => step.kind === 'turn').length, 1);
  const waitStep = waiting.steps.find((step) => step.kind === 'turn');
  assert.equal(waitStep.title, 'Waiting');
  assert.equal(waitStep.detail, 'WAIT');
  assert.equal(waitStep.durationMs, 40);
  assert.equal(waitStep.turn, 1);
  assert.equal(waitStep.live, false);

  const interleaved = buildRunTrace({
    status: 'running',
    events: [
      { type: 'turn_started', turn: 1, agent: 'claude', peer: 'codex', inbox: [] },
      { type: 'turn_started', turn: 1, agent: 'codex', peer: 'claude', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'claude done',
        final_text: 'claude done',
        wait: false,
        duration_ms: 10,
      },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'codex',
        raw_output: 'codex done',
        final_text: 'codex done',
        wait: false,
        duration_ms: 20,
      },
    ],
  });
  assertTraceShape(interleaved);
  assert.deepEqual(
    interleaved.steps
      .filter((step) => step.kind === 'turn')
      .map((step) => [step.lane, step.turn, step.title, step.detail, step.durationMs]),
    [
      ['claude', 1, 'Turn completed', 'claude done', 10],
      ['codex', 1, 'Turn completed', 'codex done', 20],
    ],
  );

  // A finish without a start still produces exactly one completed turn.
  const finishOnly = buildRunTrace({
    status: 'running',
    events: [
      {
        type: 'turn_finished',
        turn: 3,
        agent: 'claude',
        raw_output: 'only finish',
        final_text: null,
        wait: false,
        duration_ms: 5,
      },
    ],
  });
  assertTraceShape(finishOnly);
  const only = finishOnly.steps.filter((step) => step.kind === 'turn');
  assert.equal(only.length, 1);
  assert.equal(only[0].title, 'Turn completed');
  assert.equal(only[0].detail, 'only finish');
});

test('delivery attempts expose phase, real check outcomes and baseline evidence', () => {
  const trace = buildRunTrace({
    status: 'completed',
    task: 'Ship fix',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'turn_started', turn: 1, agent: 'claude', peer: '', inbox: [] },
      {
        type: 'turn_finished',
        turn: 1,
        agent: 'claude',
        raw_output: 'FINAL: implemented',
        final_text: 'implemented',
        wait: false,
        duration_ms: 70,
      },
      { type: 'test_baseline', digest: 'abc123', files: 3 },
      { type: 'delivery', attempt: 1, phase: 'snapshot', report: null },
      {
        type: 'delivery',
        attempt: 1,
        phase: 'tested',
        report: {
          command: 'node --test',
          exit_code: 0,
          duration_ms: 12,
          passed: true,
          tests: 4,
          log: 'ok',
          problem: null,
          original: { files: 3, changed: 0, removed: 0, paths: [], replay: false },
        },
      },
      { type: 'delivery', attempt: 1, phase: 'replay', report: null },
      {
        type: 'delivery',
        attempt: 1,
        phase: 'replayed',
        report: {
          command: 'node --test',
          exit_code: 1,
          duration_ms: 9,
          passed: false,
          tests: 5,
          log: 'failed log',
          problem: 'failed',
          original: {
            files: 3,
            changed: 1,
            removed: 0,
            paths: ['tests/a.test.js'],
            replay: true,
          },
        },
      },
      { type: 'delivery', attempt: 2, phase: 'repair', report: null },
      { type: 'delivery', attempt: 2, phase: 'review', report: null },
      { type: 'finished', output: 'done' },
    ],
  });
  assertTraceShape(trace);
  const baseline = stepsTitled(trace, 'Test baseline');
  assert.equal(baseline.length, 1);
  assert.equal(baseline[0].kind, 'check');
  assert.equal(baseline[0].lane, 'navo');
  assert.equal(baseline[0].detail, '3 original test files · SHA-256 abc123');

  const checks = stepsTitled(trace, 'Verification');
  assert.equal(checks.length, 6);
  assert.equal(checks[0].detail, 'Attempt 1 · snapshot');
  assert.equal(checks[0].failed, false);
  assert.equal(checks[0].durationMs, null);
  assert.match(checks[1].detail, /^Attempt 1 · tested\n/);
  assert.match(checks[1].detail, /Current tests: Passed · 4 tests · exit 0 · 12 ms/);
  assert.match(checks[1].detail, /node --test/);
  assert.equal(checks[1].failed, false);
  assert.equal(checks[1].durationMs, 12);
  assert.equal(checks[2].detail, 'Attempt 1 · replay');
  assert.match(checks[3].detail, /Original tests: Failed · 5 tests · exit 1 · 9 ms/);
  assert.match(checks[3].detail, /Original test files: 3 files · 1 changed · 0 removed · replayed/);
  assert.match(checks[3].detail, /failed log|failed$/m);
  assert.equal(checks[3].failed, true);
  assert.equal(checks[3].durationMs, 9);
  assert.equal(checks[4].detail, 'Attempt 2 · repair');
  assert.equal(checks[5].detail, 'Attempt 2 · review');
  assert.equal(trace.steps.filter((step) => step.kind === 'end').length, 1);
});

test('queued runs show assigned waiting lanes and a check-only queue stays on Navo', () => {
  const queued = buildRunTrace({
    status: 'queued',
    task: 'Wait for the lane',
    assignment: {
      lead: { id: 'claude', name: 'Writer', engine: 'claude' },
      reviewer: { id: 'codex', name: 'Checker', engine: 'codex' },
      workflow: null,
    },
    events: [],
  });
  assertTraceShape(queued);
  assert.deepEqual(
    queued.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['claude', 'Writer'],
      ['codex', 'Checker'],
    ],
  );
  assert.deepEqual(
    queued.steps.map((step) => [step.lane, step.kind, step.title, step.detail]),
    [
      ['navo', 'queue', 'Queued', ''],
      ['claude', 'queue', 'Waiting', ''],
      ['codex', 'queue', 'Waiting', ''],
    ],
  );
  assert.equal(queued.steps.filter((step) => step.title === 'Task started').length, 0);

  const fromSummary = buildRunTrace(
    {
      status: 'queued',
      task: 'Wait',
      lead_agent: 'claude',
      peer_review: true,
      events: [],
    },
    { lead_name: 'Local Claude', reviewer_id: 'codex', reviewer_name: 'Local Codex' },
  );
  assertTraceShape(fromSummary);
  assert.deepEqual(
    fromSummary.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['claude', 'Local Claude'],
      ['codex', 'Local Codex'],
    ],
  );
  assert.equal(fromSummary.steps.filter((step) => step.title === 'Waiting').length, 2);

  const localCheck = buildRunTrace({
    status: 'queued',
    lead_agent: 'navo',
    task: 'Run tests',
    events: [],
  });
  assertTraceShape(localCheck);
  assert.deepEqual(
    localCheck.lanes.map((lane) => lane.id),
    ['navo'],
  );
  assert.deepEqual(
    localCheck.steps.map((step) => step.title),
    ['Queued'],
  );
});

test('terminal summary fallback avoids duplicate final steps', () => {
  const completed = buildRunTrace(
    { status: 'completed', task: 'Summarize', events: [] },
    { output: 'summary answer' },
  );
  assertTraceShape(completed);
  assert.deepEqual(
    completed.steps.map((step) => [step.lane, step.kind, step.title, step.detail]),
    [
      ['navo', 'start', 'Task started', 'Summarize'],
      ['navo', 'end', 'Completed', 'summary answer'],
    ],
  );

  const failed = buildRunTrace(
    { status: 'failed', task: 'Summarize', events: [] },
    { error: 'summary failure' },
  );
  assertTraceShape(failed);
  assert.deepEqual(
    failed.steps.map((step) => [step.title, step.detail, step.failed]),
    [
      ['Task started', 'Summarize', false],
      ['Failed', 'summary failure', true],
    ],
  );

  const cancelled = buildRunTrace({ status: 'cancelled', task: 'Summarize', events: [] });
  assertTraceShape(cancelled);
  assert.deepEqual(
    cancelled.steps.map((step) => [step.title, step.kind]),
    [['Cancelled', 'end']],
  );

  // A real failure event and the final status must yield one Failed step.
  const failedEvent = buildRunTrace({
    status: 'failed',
    error: 'bad input',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'failed', error: 'bad input' },
    ],
  });
  assertTraceShape(failedEvent);
  assert.equal(failedEvent.steps.filter((step) => step.title === 'Failed').length, 1);
  assert.equal(failedEvent.steps.at(-1).detail, 'bad input');

  // A later failure replaces a provisional completion in the final slot.
  const both = buildRunTrace({
    status: 'failed',
    error: 'candidate save failed',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'finished', output: 'provisional answer' },
      { type: 'failed', error: 'candidate save failed' },
    ],
  });
  assertTraceShape(both);
  assert.deepEqual(
    both.steps.map((step) => step.title),
    ['Task started', 'Failed'],
  );
  assert.equal(both.steps.at(-1).detail, 'candidate save failed');

  // Final status without an event also wins over a stale finished event.
  const mismatch = buildRunTrace({
    status: 'failed',
    task: 'Save candidate',
    error: 'post-processing failed',
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
      { type: 'finished', output: 'done' },
    ],
  });
  assertTraceShape(mismatch);
  assert.deepEqual(
    mismatch.steps.map((step) => [step.title, step.detail]),
    [
      ['Task started', 'Save candidate'],
      ['Failed', 'post-processing failed'],
    ],
  );
});

test('messages create lanes, preserve text and ignore malformed entries', () => {
  const trace = buildRunTrace({
    status: 'running',
    events: [
      {
        type: 'message',
        message: { from: 'claude', to: 'codex', text: 'hello' },
        auto: false,
      },
      {
        type: 'message',
        message: { from: 'codex', to: 'claude', text: 'relayed review' },
        auto: true,
      },
      null,
      {},
      { type: 'unknown', payload: 1 },
      { type: 'message' },
      { type: 'message', message: { from: '', to: 'codex', text: 'ignored' } },
      { type: 'turn_started', agent: '' },
    ],
  });
  assertTraceShape(trace);
  assert.deepEqual(
    trace.lanes.map((lane) => [lane.id, lane.name]),
    [
      ['navo', 'Navo'],
      ['claude', 'Claude Code'],
      ['codex', 'Codex'],
    ],
  );
  const messages = trace.steps.filter((step) => step.kind === 'message');
  assert.deepEqual(
    messages.map((step) => [step.title, step.lane, step.target, step.detail]),
    [
      ['Message', 'claude', 'codex', 'hello'],
      ['Relay', 'codex', 'claude', 'relayed review'],
    ],
  );
  assert.ok(!trace.steps.some((step) => step.detail.includes('ignored')));
  assert.doesNotThrow(() => buildRunTrace());
  assert.doesNotThrow(() => buildRunTrace(null, null));
  assertTraceShape(buildRunTrace());
});

test('summary status and task fill missing record fields for a live trace', () => {
  const trace = buildRunTrace(
    {
      events: [
        { type: 'run_started', run_dir: 'run', transcript_path: 'transcript' },
        { type: 'turn_started', turn: 1, agent: 'claude', peer: 'codex', inbox: [] },
      ],
      live: 'live answer',
    },
    {
      status: 'running',
      task: 'From monitor summary',
      lead_id: 'claude',
      lead_name: 'Claude Code',
    },
  );
  assertTraceShape(trace);
  assert.equal(trace.status, 'running');
  assert.equal(trace.steps[0].title, 'Task started');
  assert.equal(trace.steps[0].detail, 'From monitor summary');
  const working = trace.steps.find((step) => step.title === 'Working');
  assert.equal(working.live, true);
  assert.equal(working.detail, 'live answer');
  assert.equal(trace.steps.filter((step) => step.kind === 'end').length, 0);
});

test('detail labels follow the optional translator and keep dynamic output', () => {
  const previous = globalThis.t;
  const labels = {
    'Attempt {n}': 'try {n}',
    'Test finished': 'checked',
    'Original tests': 'originals',
    Passed: 'ok',
    '{n} tests': '{n} cases',
    'exit {code}': 'code {code}',
    'Original test files': 'original files',
    '{n} files': '{n} total',
    '{n} changed': '{n} modified',
    '{n} removed': '{n} deleted',
    replayed: 'replayed-check',
    '{n} original test file': '{n} baseline file',
    '{n} original test files': '{n} baseline files',
  };
  globalThis.t = (key) => (Object.hasOwn(labels, key) ? labels[key] : key);
  try {
    const trace = buildRunTrace({
      status: 'completed',
      events: [
        { type: 'test_baseline', digest: 'abc123', files: 2 },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'tested',
          report: {
            command: 'node --test',
            exit_code: 0,
            duration_ms: 5,
            passed: true,
            tests: 2,
            problem: 'user text stays',
            original: { files: 2, changed: 1, removed: 0, replay: true },
          },
        },
      ],
    });
    assert.equal(
      stepsTitled(trace, 'Test baseline')[0].detail,
      '2 baseline files · SHA-256 abc123',
    );
    const detail = stepsTitled(trace, 'Verification')[0].detail;
    assert.match(detail, /^try 1 · checked\n/);
    assert.match(detail, /originals: ok · 2 cases · code 0 · 5 ms/);
    assert.match(detail, /original files: 2 total · 1 modified · 0 deleted · replayed-check/);
    assert.match(detail, /node --test/);
    assert.match(detail, /user text stays/);
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
});

test('trace source stays English', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'web', 'trace-data.js'), 'utf8');
  assert.doesNotMatch(source, /[\u4e00-\u9fff]/);
});
