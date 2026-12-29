const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const {
  buildParallelTrace,
  parallelTraceIsParallel,
  parallelTraceFormatDuration,
} = require('../web/parallel-trace.js');

const ROOT = path.join(__dirname, '..');
const WORKSPACE = 'C:/repo';

function parallelEvent(phase, state, agent, name, task, atMs, turn, extra = {}) {
  return {
    type: 'parallel',
    phase,
    state,
    agent,
    name,
    task,
    at_ms: atMs,
    turn,
    ...extra,
  };
}

function turnStarted(turn, agent) {
  return { type: 'turn_started', turn, agent, peer: '', inbox: [] };
}

function turnFinished(turn, agent, output, extra = {}) {
  return {
    type: 'turn_finished',
    turn,
    agent,
    raw_output: output,
    final_text: 'other text',
    wait: false,
    duration_ms: 100,
    ...extra,
  };
}

function record(events, overrides = {}) {
  return {
    id: 'parallel-1',
    workspace: WORKSPACE,
    status: 'completed',
    task: 'Compare both modules and summarize the trade-offs.',
    lead_id: 'lead',
    lead_agent: 'lead',
    lead_name: 'Lead Profile',
    assignment: {
      lead: { id: 'lead', name: 'Lead Profile', engine: 'api' },
      reviewer: null,
      workflow: null,
      workers: [
        { id: 'w1', name: 'Worker One', engine: 'api' },
        { id: 'w2', name: 'Worker Two', engine: 'api' },
        { id: 'w3', name: 'Worker Three', engine: 'api' },
      ],
    },
    created_at_ms: 900,
    updated_at_ms: 4200,
    events: [
      { type: 'run_started', run_dir: 'run', transcript_path: 'transcript.md' },
      ...events,
      { type: 'finished', output: 'done' },
    ],
    ...overrides,
  };
}

function fullParallelEvents() {
  return [
    parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan the review', 1000, 1),
    parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan the review', 1100, 1),
    turnStarted(1, 'lead'),
    parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan the review', 1500, 1),
    turnFinished(1, 'lead', 'plan raw output'),
    parallelEvent('worker', 'queued', 'w1', 'Worker One', 'Inspect parser edge cases', 1600, 2),
    parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Inspect cache invalidation', 1600, 3),
    parallelEvent('worker', 'queued', 'w3', 'Worker Three', 'Inspect API contracts', 1600, 4),
    parallelEvent('worker', 'running', 'w1', 'Worker One', 'Inspect parser edge cases', 1700, 2),
    parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Inspect cache invalidation', 1800, 3),
    turnStarted(2, 'w1'),
    turnStarted(3, 'w2'),
    parallelEvent('worker', 'running', 'w3', 'Worker Three', 'Inspect API contracts', 2000, 4),
    turnStarted(4, 'w3'),
    parallelEvent('worker', 'completed', 'w2', 'Worker Two', 'Inspect cache invalidation', 2200, 3),
    turnFinished(3, 'w2', 'cache report'),
    parallelEvent('worker', 'completed', 'w1', 'Worker One', 'Inspect parser edge cases', 2700, 2),
    turnFinished(2, 'w1', 'parser report'),
    parallelEvent('worker', 'completed', 'w3', 'Worker Three', 'Inspect API contracts', 3200, 4),
    turnFinished(4, 'w3', 'api report'),
    parallelEvent('synthesis', 'queued', 'lead', 'Lead Profile', 'Combine findings', 3300, 5),
    parallelEvent('synthesis', 'running', 'lead', 'Lead Profile', 'Combine findings', 3400, 5),
    turnStarted(5, 'lead'),
    parallelEvent('synthesis', 'completed', 'lead', 'Lead Profile', 'Combine findings', 4100, 5),
    turnFinished(5, 'lead', 'synthesis raw output'),
  ];
}

test('derives plan, ordered worker lanes and synthesis from parallel turns', () => {
  const rec = record(fullParallelEvents());
  assert.equal(parallelTraceIsParallel(rec), true);
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.isParallel, true);
  assert.equal(model.status, 'completed');
  assert.equal(model.statusLabel, 'Completed');
  assert.equal(model.active, false);
  assert.equal(model.ticking, false);
  assert.equal(model.elapsedMs, 3100);
  assert.equal(model.elapsed, '3.1 s');

  assert.equal(model.plan.phase, 'plan');
  assert.equal(model.plan.id, 'lead');
  assert.equal(model.plan.name, 'Lead Profile');
  assert.equal(model.plan.task, 'Plan the review');
  assert.equal(model.plan.turn, 1);
  assert.equal(model.plan.state, 'completed');
  assert.equal(model.plan.elapsedMs, 400);
  assert.equal(model.plan.detail, 'plan raw output');

  assert.deepEqual(
    model.workers.map((worker) => worker.id),
    ['w1', 'w2', 'w3'],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.task),
    ['Inspect parser edge cases', 'Inspect cache invalidation', 'Inspect API contracts'],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.detail),
    ['parser report', 'cache report', 'api report'],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.turn),
    [2, 3, 4],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.elapsedMs),
    [1000, 400, 1200],
  );
  assert.equal(model.synthesis.phase, 'synthesis');
  assert.equal(model.synthesis.id, 'lead');
  assert.equal(model.synthesis.name, 'Lead Profile');
  assert.equal(model.synthesis.task, 'Combine findings');
  assert.equal(model.synthesis.turn, 5);
  assert.equal(model.synthesis.state, 'completed');
  assert.equal(model.synthesis.elapsedMs, 700);
  assert.equal(model.synthesis.detail, 'synthesis raw output');
  assert.deepEqual(
    model.entries.map((entry) => entry.phase),
    ['plan', 'worker', 'worker', 'worker', 'synthesis'],
  );
  assert.deepEqual(model.counts, {
    total: 5,
    queued: 0,
    running: 0,
    completed: 5,
    failed: 0,
    cancelled: 0,
  });
});

test('shared timeline bars use actual queued/running/end timestamps', () => {
  const model = buildParallelTrace({ record: record(fullParallelEvents()), now: 99999 });
  assert.deepEqual(model.timeline, { startMs: 1000, endMs: 4100, spanMs: 3100 });
  const byId = new Map(model.workers.map((worker) => [worker.id, worker]));
  const w1 = byId.get('w1');
  const w2 = byId.get('w2');
  const w3 = byId.get('w3');
  assert.ok(Math.abs(w1.leftPct - ((1700 - 1000) / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(w1.widthPct - (1000 / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(w2.leftPct - ((1800 - 1000) / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(w2.widthPct - (400 / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(w3.leftPct - ((2000 - 1000) / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(w3.widthPct - (1200 / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(model.plan.leftPct - (100 / 3100) * 100) < 1e-6);
  assert.ok(Math.abs(model.synthesis.leftPct - (2400 / 3100) * 100) < 1e-6);
  for (const entry of model.entries) {
    assert.ok(entry.leftPct >= 0 && entry.leftPct <= 100);
    assert.ok(entry.widthPct >= 0 && entry.leftPct + entry.widthPct <= 100.000001);
  }
});

test('reports overlapping workers and peak concurrency from real intervals', () => {
  const model = buildParallelTrace({ record: record(fullParallelEvents()), now: 99999 });
  assert.equal(model.overlap.overlappingWorkers, 3);
  assert.equal(model.overlap.maxConcurrent, 3);
  assert.equal(model.overlap.workerSpanMs, 1500);
  assert.equal(model.overlap.pairs.length, 3);
  const byId = new Map(model.workers.map((worker) => [worker.id, worker]));
  assert.equal(byId.get('w1').overlapCount, 2);
  assert.equal(byId.get('w1').overlapMs, 700);
  assert.equal(byId.get('w2').overlapCount, 2);
  assert.equal(byId.get('w2').overlapMs, 400);
  assert.equal(byId.get('w3').overlapCount, 2);
  assert.equal(byId.get('w3').overlapMs, 700);
  const pair = model.overlap.pairs.find((item) => item.a === 'w1' && item.b === 'w2');
  assert.equal(pair.startMs, 1800);
  assert.equal(pair.endMs, 2200);
  assert.equal(pair.ms, 400);
  assert.equal(model.plan.overlapCount, 0);
  assert.equal(model.synthesis.overlapCount, 0);
});

test('touching worker intervals do not count as overlapping', () => {
  const rec = record(
    [
      parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1100, 1),
      parallelEvent('worker', 'queued', 'w1', 'Worker One', 'First', 1100, 2),
      parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Second', 1100, 3),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'First', 1200, 2),
      parallelEvent('worker', 'completed', 'w1', 'Worker One', 'First', 2000, 2),
      parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Second', 2000, 3),
      parallelEvent('worker', 'completed', 'w2', 'Worker Two', 'Second', 3000, 3),
    ],
    { updated_at_ms: 3100 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.overlap.overlappingWorkers, 0);
  assert.equal(model.overlap.maxConcurrent, 1);
  assert.equal(model.overlap.pairs.length, 0);
  assert.equal(model.workers[0].overlapCount, 0);
  assert.equal(model.workers[1].overlapCount, 0);
  assert.equal(model.overlap.workerSpanMs, 1800);
});

test('active parallel run ticks elapsed time and extends running bars to now', () => {
  const rec = record(
    [
      parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1100, 1),
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1500, 1),
      parallelEvent('worker', 'queued', 'w1', 'Worker One', 'Running work', 1600, 2),
      parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Queued work', 1600, 3),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'Running work', 1700, 2),
    ],
    { status: 'running', updated_at_ms: 1700 },
  );
  const early = buildParallelTrace({ record: rec, now: 2500 });
  assert.equal(early.active, true);
  assert.equal(early.ticking, true);
  assert.equal(early.statusLabel, 'Running');
  assert.equal(early.timeline.startMs, 1000);
  assert.equal(early.timeline.endMs, 2500);
  assert.equal(early.timeline.spanMs, 1500);
  assert.equal(early.elapsedMs, 1500);
  assert.equal(early.elapsed, '1.5 s');
  const running = early.workers.find((worker) => worker.id === 'w1');
  const queued = early.workers.find((worker) => worker.id === 'w2');
  assert.equal(running.state, 'running');
  assert.equal(running.elapsedMs, 800);
  assert.ok(Math.abs(running.widthPct - (800 / 1500) * 100) < 1e-6);
  assert.equal(queued.state, 'queued');
  assert.equal(queued.elapsedMs, null);
  assert.equal(queued.elapsed, '');
  assert.ok(Math.abs(queued.leftPct - (600 / 1500) * 100) < 1e-6);
  assert.equal(queued.widthPct, 0);
  assert.equal(early.plan.elapsedMs, 400);
  assert.equal(early.overlap.maxConcurrent, 1);
  // Queued time is real elapsed run time, but queued lanes never claim duration.
  const later = buildParallelTrace({ record: rec, now: 3000 });
  assert.equal(later.elapsedMs, 2000);
  assert.equal(later.workers.find((worker) => worker.id === 'w1').elapsedMs, 1300);
  assert.ok(later.workers.find((worker) => worker.id === 'w1').widthPct > running.widthPct);
  // A running worker still open at now overlaps another open worker.
  const concurrent = buildParallelTrace({
    record: record(
      [
        ...rec.events,
        parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Queued work', 1800, 3),
      ],
      { status: 'running', updated_at_ms: 1800 },
    ),
    now: 2500,
  });
  assert.equal(concurrent.overlap.maxConcurrent, 2);
  assert.equal(concurrent.overlap.overlappingWorkers, 2);
});

test('failure marks running workers failed, waiting workers stopped and exposes errors', () => {
  const rec = record(
    [
      parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1100, 1),
      parallelEvent('worker', 'queued', 'w1', 'Worker One', 'Inspect parser', 1150, 2),
      parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Inspect cache', 1150, 3),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'Inspect parser', 1180, 2),
      parallelEvent('plan', 'failed', 'lead', 'Lead Profile', 'Plan', 1200, 1, {
        error: 'plan boom',
      }),
    ],
    { status: 'failed', error: 'run failed', updated_at_ms: 1300 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.status, 'failed');
  assert.equal(model.statusLabel, 'Failed');
  assert.equal(model.active, false);
  assert.equal(model.plan.state, 'failed');
  assert.equal(model.plan.stateLabel, 'Failed');
  assert.equal(model.plan.error, 'plan boom');
  const w1 = model.workers.find((worker) => worker.id === 'w1');
  const w2 = model.workers.find((worker) => worker.id === 'w2');
  assert.equal(w1.state, 'failed');
  assert.equal(w1.elapsedMs, 120);
  assert.equal(w2.state, 'cancelled');
  assert.equal(w2.stateLabel, 'Stopped');
  assert.equal(w2.elapsedMs, null);
  assert.equal(model.synthesis, null);
  assert.equal(
    model.errors.some((item) => item.text === 'plan boom' && item.agent === 'lead'),
    true,
  );
  assert.equal(
    model.errors.some((item) => item.text === 'run failed'),
    true,
  );
});

test('cancelled runs stop pending entries and keep completed work visible', () => {
  const rec = record(
    [
      parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1100, 1),
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1400, 1),
      parallelEvent('worker', 'queued', 'w1', 'Worker One', 'Running work', 1450, 2),
      parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Waiting work', 1450, 3),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'Running work', 1500, 2),
    ],
    { status: 'cancelled', updated_at_ms: 2000 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.status, 'cancelled');
  assert.equal(model.statusLabel, 'Stopped');
  assert.equal(model.active, false);
  assert.equal(model.ticking, false);
  assert.equal(model.plan.state, 'completed');
  assert.equal(model.plan.stateLabel, 'Completed');
  const w1 = model.workers.find((worker) => worker.id === 'w1');
  const w2 = model.workers.find((worker) => worker.id === 'w2');
  assert.equal(w1.state, 'cancelled');
  assert.equal(w1.stateLabel, 'Stopped');
  assert.equal(w1.elapsedMs, 500);
  assert.equal(w2.state, 'cancelled');
  assert.equal(w2.elapsedMs, null);
  assert.equal(model.timeline.endMs, 2000);
  assert.equal(model.synthesis, null);
});

test('only attaches turn_finished output from the matching turn and agent', () => {
  const rec = record([
    parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
    parallelEvent('worker', 'queued', 'w1', 'Worker One', 'Task A', 1100, 2),
    parallelEvent('worker', 'running', 'w1', 'Worker One', 'Task A', 1150, 2),
    parallelEvent('worker', 'completed', 'w1', 'Worker One', 'Task A', 1400, 2),
    turnFinished(2, 'someone-else', 'wrong agent output'),
    parallelEvent('worker', 'queued', 'w2', 'Worker Two', 'Task B', 1100, 3),
    parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Task B', 1150, 3),
    parallelEvent('worker', 'completed', 'w2', 'Worker Two', 'Task B', 1400, 3),
    turnFinished(3, 'w2', 'correct worker output'),
    parallelEvent('synthesis', 'queued', 'lead', 'Lead Profile', 'Synthesize', 1500, 4),
    turnFinished(4, 'lead', 'correct synthesis output'),
  ]);
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.workers.find((worker) => worker.id === 'w1').detail, '');
  assert.equal(model.workers.find((worker) => worker.id === 'w2').detail, 'correct worker output');
  assert.equal(model.synthesis.detail, 'correct synthesis output');
});

test('non-parallel records are ignored by parallel detection and derivation', () => {
  const rec = record([turnStarted(1, 'lead'), turnFinished(1, 'lead', 'plain output')]);
  assert.equal(parallelTraceIsParallel(rec), false);
  assert.equal(parallelTraceIsParallel(null), false);
  assert.equal(parallelTraceIsParallel({ events: [{ type: 'turn_started' }] }), false);
  assert.equal(buildParallelTrace({ record: rec, now: 1000 }), null);
});

test('localized status, phase and state labels follow t()', () => {
  const previous = globalThis.t;
  globalThis.t = (key) =>
    ({
      Completed: 'LOC Completed',
      Running: 'LOC Running',
      Failed: 'LOC Failed',
      Stopped: 'LOC Stopped',
      Plan: 'LOC Plan',
      Worker: 'LOC Worker',
      Synthesis: 'LOC Synthesis',
      Queued: 'LOC Queued',
    })[key] || key;
  try {
    const model = buildParallelTrace({ record: record(fullParallelEvents()), now: 99999 });
    assert.equal(model.statusLabel, 'LOC Completed');
    assert.equal(model.plan.stateLabel, 'LOC Completed');
    assert.equal(model.plan.phaseLabel, 'LOC Plan');
    assert.equal(model.workers[0].phaseLabel, 'LOC Worker');
    assert.equal(model.synthesis.phaseLabel, 'LOC Synthesis');
    const active = buildParallelTrace({
      record: record(
        [
          parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Plan', 1000, 1),
          parallelEvent('worker', 'running', 'w1', 'Worker One', 'Task', 1100, 2),
        ],
        { status: 'running', updated_at_ms: 1100 },
      ),
      now: 2000,
    });
    assert.equal(active.statusLabel, 'LOC Running');
    assert.equal(active.plan.stateLabel, 'LOC Queued');
    assert.equal(active.workers[0].stateLabel, 'LOC Running');
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
});

test('duration formatting handles millisecond and minute ranges', () => {
  assert.equal(parallelTraceFormatDuration(0), '0 ms');
  assert.equal(parallelTraceFormatDuration(999), '999 ms');
  assert.equal(parallelTraceFormatDuration(1500), '1.5 s');
  assert.equal(parallelTraceFormatDuration(61000), '1m 1s');
  assert.equal(parallelTraceFormatDuration(null), '');
});

test('parallel module stays browser-compatible and uses poll sync without requests', () => {
  const source = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.js'), 'utf8');
  assert.doesNotMatch(source, /[\u4e00-\u9fff]/);
  assert.doesNotMatch(source, /\bfetch\s*\(/);
  assert.doesNotMatch(source, /XMLHttpRequest/);
  assert.match(source, /globalThis\.parallelTraceMount = parallelTraceMount/);
  assert.match(source, /globalThis\.parallelTraceSync = parallelTraceSync/);
  assert.match(source, /globalThis\.parallelTraceRender = parallelTraceRender/);
  assert.match(source, /globalThis\.parallelTraceStripSync = parallelTraceStripSync/);
  assert.match(source, /t\('Parallel execution'\)/);
  assert.match(source, /t\('Elapsed time'\)/);
  assert.match(source, /data-parallel-trace-strip/);
  assert.match(source, /details\[data-parallel-key\]/);
  assert.match(source, /entry\.detail/);
  assert.match(source, /turn_finished/);
  assert.match(source, /raw_output/);
});

test('chat skips sequential trace and strip for parallel runs', () => {
  const chat = fs.readFileSync(path.join(ROOT, 'web', 'chat.js'), 'utf8');
  assert.match(chat, /chatParallelApi\('parallelTraceMount'\)/);
  assert.match(chat, /mountParallel\(r,\s*article/);
  assert.match(chat, /syncParallelStrip\(r\)/);
  assert.match(chat, /syncParallel\(r\)/);
  assert.match(chat, /chatTraceStripSync\(null\)/);
  assert.match(chat, /syncParallelStrip\(null\)/);
  const parallelBranch = chat.indexOf('if (chatIsParallelRecord(r))');
  const parallelMount = chat.indexOf('mountParallel(r, article', parallelBranch);
  const sequentialMount = chat.indexOf('chatTraceMount(r, article', parallelBranch);
  assert.ok(parallelBranch > 0 && parallelMount > parallelBranch);
  assert.ok(sequentialMount > parallelMount, 'sequential trace stays in the non-parallel branch');
});

test('monitor renders the parallel chart instead of the sequential view for parallel records', () => {
  const view = fs.readFileSync(path.join(ROOT, 'web', 'trace-view.js'), 'utf8');
  assert.match(view, /traceViewIsParallelRecord/);
  assert.match(view, /traceViewParallelApi\('parallelTraceRender'\)/);
  assert.match(view, /renderParallel\(dom\.canvas,\s*record/);
  assert.match(view, /mode = 'parallel'/);
  assert.match(view, /dom\.inspector\.hidden = mode !== 'chart'/);
  assert.match(view, /dom\.sessions\.hidden = true/);
  assert.doesNotMatch(view, /[\u4e00-\u9fff]/);
  const selector = view.indexOf('traceSelect');
  assert.ok(selector > 0, 'existing task selector remains in use');
  const parallelBranch = view.indexOf("if (mode === 'parallel')");
  const renderParallel = view.indexOf('renderParallel(dom.canvas, record', parallelBranch);
  assert.ok(parallelBranch > 0 && renderParallel > parallelBranch);
});

test('parallel chart styles define fork rails, states, strip and responsive layout', () => {
  const css = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.css'), 'utf8');
  assert.doesNotMatch(css, /[\u4e00-\u9fff]/);
  assert.match(css, /@media\s*\(max-width:\s*600px\)/);
  assert.match(css, /\.parallelRail::before/);
  assert.match(css, /\.parallelRail\[data-phase='plan'\]/);
  assert.match(css, /\.parallelRail\[data-phase='synthesis'\]/);
  assert.match(css, /\.parallelBar\[data-state='running'\]/);
  assert.match(css, /\.parallelBar\[data-state='failed'\]/);
  assert.match(css, /\.parallelBar\[data-state='cancelled'\]/);
  assert.match(css, /\.parallelStrip/);
  assert.match(css, /\.parallelOverlap/);
  assert.match(css, /prefers-reduced-motion/);
});
