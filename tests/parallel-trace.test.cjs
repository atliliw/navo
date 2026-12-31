const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const {
  buildParallelTrace,
  parallelTraceIsParallel,
  parallelTraceRepairEntries,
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

function codingEvents() {
  return [
    parallelEvent('plan', 'queued', 'lead', 'Lead Profile', 'Split the coding task', 1000, 1),
    parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Split the coding task', 1100, 1),
    turnStarted(1, 'lead'),
    parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Split the coding task', 1500, 1),
    turnFinished(1, 'lead', 'plan raw output'),
    parallelEvent(
      'worker',
      'queued',
      'w1',
      'Worker One',
      'Worktree: wt-parser · Edit parser.js',
      1600,
      2,
      { worktree: 'wt-parser' },
    ),
    parallelEvent(
      'worker',
      'queued',
      'w2',
      'Worker Two',
      'Worktree: wt-cache · Edit cache.js',
      1600,
      3,
      { worktree: 'wt-cache' },
    ),
    parallelEvent(
      'worker',
      'running',
      'w1',
      'Worker One',
      'Worktree: wt-parser · Edit parser.js',
      1700,
      2,
      { worktree: 'wt-parser' },
    ),
    parallelEvent(
      'worker',
      'running',
      'w2',
      'Worker Two',
      'Worktree: wt-cache · Edit cache.js',
      1800,
      3,
      { worktree: 'wt-cache' },
    ),
    turnStarted(2, 'w1'),
    turnStarted(3, 'w2'),
    parallelEvent(
      'worker',
      'completed',
      'w1',
      'Worker One',
      'Worktree: wt-parser · Edit parser.js',
      2500,
      2,
      { worktree: 'wt-parser' },
    ),
    turnFinished(2, 'w1', 'parser patch summary'),
    parallelEvent(
      'worker',
      'completed',
      'w2',
      'Worker Two',
      'Worktree: wt-cache · Edit cache.js',
      2700,
      3,
      { worktree: 'wt-cache' },
    ),
    turnFinished(3, 'w2', 'cache patch summary'),
    // Emit merge step 5 before step 4 to prove ordering follows the phase turn.
    parallelEvent(
      'merge',
      'queued',
      'lead',
      'Lead Profile',
      'Merge w2 into main (cache.js)',
      3300,
      5,
      {
        file: 'cache.js',
      },
    ),
    parallelEvent(
      'merge',
      'running',
      'lead',
      'Lead Profile',
      'Merge w2 into main (cache.js)',
      3350,
      5,
      {
        file: 'cache.js',
      },
    ),
    parallelEvent(
      'merge',
      'completed',
      'lead',
      'Lead Profile',
      'Merge w2 into main (cache.js)',
      3500,
      5,
      {
        file: 'cache.js',
      },
    ),
    parallelEvent(
      'merge',
      'queued',
      'lead',
      'Lead Profile',
      'Merge w1 into main (parser.js)',
      2800,
      4,
      {
        file: 'parser.js',
      },
    ),
    parallelEvent(
      'merge',
      'running',
      'lead',
      'Lead Profile',
      'Merge w1 into main (parser.js)',
      2900,
      4,
      {
        file: 'parser.js',
      },
    ),
    parallelEvent(
      'merge',
      'completed',
      'lead',
      'Lead Profile',
      'Merge w1 into main (parser.js)',
      3200,
      4,
      {
        file: 'parser.js',
      },
    ),
    parallelEvent(
      'conflict',
      'queued',
      'lead',
      'Lead Profile',
      'Resolve cache.js conflict from w2',
      3550,
      6,
      {
        file: 'cache.js',
      },
    ),
    parallelEvent(
      'conflict',
      'running',
      'lead',
      'Lead Profile',
      'Resolve cache.js conflict from w2',
      3600,
      6,
      {
        file: 'cache.js',
      },
    ),
    turnStarted(6, 'lead'),
    parallelEvent(
      'conflict',
      'completed',
      'lead',
      'Lead Profile',
      'Resolve cache.js conflict from w2',
      3900,
      6,
      {
        file: 'cache.js',
      },
    ),
    turnFinished(6, 'lead', 'resolved cache conflict'),
    parallelEvent('synthesis', 'queued', 'lead', 'Lead Profile', 'Summarize the changes', 4000, 7),
    parallelEvent('synthesis', 'running', 'lead', 'Lead Profile', 'Summarize the changes', 4050, 7),
    turnStarted(7, 'lead'),
    parallelEvent(
      'synthesis',
      'completed',
      'lead',
      'Lead Profile',
      'Summarize the changes',
      4300,
      7,
    ),
    turnFinished(7, 'lead', 'coding synthesis output'),
  ];
}

test('derives independent worktree workers, ordered merges, conflicts and synthesis', () => {
  const rec = record(codingEvents(), { updated_at_ms: 4400 });
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.status, 'completed');
  assert.equal(model.active, false);
  assert.equal(model.elapsedMs, 3300);
  assert.equal(model.elapsed, '3.3 s');
  assert.deepEqual(
    model.entries.map((entry) => entry.phase),
    ['plan', 'worker', 'worker', 'merge', 'merge', 'conflict', 'synthesis'],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.worktree),
    ['wt-parser', 'wt-cache'],
  );
  assert.match(model.workers[0].task, /wt-parser/);
  assert.match(model.workers[1].task, /wt-cache/);
  // Merge entries repeat the lead agent and stay distinct by phase-step turn.
  assert.deepEqual(
    model.merges.map((merge) => merge.turn),
    [4, 5],
  );
  assert.deepEqual(
    model.merges.map((merge) => merge.task),
    ['Merge w1 into main (parser.js)', 'Merge w2 into main (cache.js)'],
  );
  assert.deepEqual(
    model.merges.map((merge) => merge.file),
    ['parser.js', 'cache.js'],
  );
  assert.equal(model.merges[0].id, 'lead');
  assert.equal(model.merges[0].state, 'completed');
  assert.equal(model.merges[0].elapsedMs, 300);
  assert.equal(model.merges[1].elapsedMs, 150);
  assert.equal(model.merges[0].phaseLabel, 'Merge');
  assert.equal(model.merges[0].detail, '');
  assert.equal(model.conflicts.length, 1);
  assert.equal(model.conflicts[0].id, 'lead');
  assert.equal(model.conflicts[0].turn, 6);
  assert.equal(model.conflicts[0].state, 'completed');
  assert.equal(model.conflicts[0].elapsedMs, 300);
  assert.equal(model.conflicts[0].task, 'Resolve cache.js conflict from w2');
  assert.equal(model.conflicts[0].file, 'cache.js');
  assert.equal(model.conflicts[0].phaseLabel, 'Conflict');
  assert.equal(model.conflicts[0].detail, 'resolved cache conflict');
  assert.equal(model.synthesis.turn, 7);
  assert.equal(model.synthesis.detail, 'coding synthesis output');
  assert.deepEqual(model.counts, {
    total: 7,
    queued: 0,
    running: 0,
    completed: 7,
    failed: 0,
    cancelled: 0,
  });
  assert.equal(model.errors.length, 0);
});

test('merge timeline bars follow real merge timestamps and ticking', () => {
  const rec = record(
    [
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1200, 1),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'Worktree: wt-a', 1300, 2),
      parallelEvent('worker', 'completed', 'w1', 'Worker One', 'Worktree: wt-a', 2000, 2),
      parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Worktree: wt-b', 1300, 3),
      parallelEvent('worker', 'completed', 'w2', 'Worker Two', 'Worktree: wt-b', 2200, 3),
      parallelEvent('merge', 'running', 'lead', 'Lead Profile', 'Merge w1 (a.js)', 2300, 4),
      parallelEvent('merge', 'completed', 'lead', 'Lead Profile', 'Merge w1 (a.js)', 2800, 4),
      parallelEvent('merge', 'queued', 'lead', 'Lead Profile', 'Merge w2 (b.js)', 2300, 5),
      parallelEvent('merge', 'running', 'lead', 'Lead Profile', 'Merge w2 (b.js)', 2850, 5),
    ],
    { status: 'running', updated_at_ms: 2850 },
  );
  const model = buildParallelTrace({ record: rec, now: 4300 });
  assert.equal(model.active, true);
  assert.equal(model.ticking, true);
  assert.equal(model.timeline.endMs, 4300);
  assert.equal(model.timeline.spanMs, 3300);
  assert.equal(model.elapsedMs, 3300);
  const first = model.merges.find((merge) => merge.turn === 4);
  const second = model.merges.find((merge) => merge.turn === 5);
  assert.equal(first.state, 'completed');
  assert.equal(first.elapsedMs, 500);
  assert.equal(second.state, 'running');
  assert.equal(second.elapsedMs, 1450);
  assert.ok(second.leftPct > first.leftPct);
  assert.ok(second.widthPct > 0);
  assert.equal(model.overlap.maxConcurrent, 2);
  assert.equal(
    model.workers.every((worker) => worker.overlapCount === 1),
    true,
  );
  assert.equal(
    model.merges.every((merge) => merge.overlapCount === 0),
    true,
  );
});

test('merge failure blocks remaining merges, conflicts and synthesis and exposes errors', () => {
  const rec = record(
    [
      parallelEvent('plan', 'running', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1200, 1),
      parallelEvent('worker', 'running', 'w1', 'Worker One', 'Worktree: wt-a', 1300, 2),
      parallelEvent('worker', 'completed', 'w1', 'Worker One', 'Worktree: wt-a', 2000, 2),
      parallelEvent('worker', 'running', 'w2', 'Worker Two', 'Worktree: wt-b', 1300, 3),
      parallelEvent('worker', 'completed', 'w2', 'Worker Two', 'Worktree: wt-b', 2100, 3),
      parallelEvent('merge', 'running', 'lead', 'Lead Profile', 'Merge w1 (a.js)', 2200, 4),
      parallelEvent('merge', 'completed', 'lead', 'Lead Profile', 'Merge w1 (a.js)', 2500, 4),
      parallelEvent('merge', 'running', 'lead', 'Lead Profile', 'Merge w2 (b.js)', 2600, 5),
      parallelEvent('merge', 'failed', 'lead', 'Lead Profile', 'Merge w2 (b.js)', 2700, 5, {
        error: 'merge conflict in b.js',
      }),
      parallelEvent('conflict', 'queued', 'lead', 'Lead Profile', 'Resolve b.js conflict', 2550, 6),
      parallelEvent('synthesis', 'queued', 'lead', 'Lead Profile', 'Synthesize', 2560, 7),
    ],
    { status: 'failed', error: 'parallel delivery failed', updated_at_ms: 2800 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.status, 'failed');
  assert.equal(model.statusLabel, 'Failed');
  assert.equal(model.active, false);
  assert.equal(model.ticking, false);
  assert.equal(model.merges.length, 2);
  assert.equal(model.merges[0].state, 'completed');
  assert.equal(model.merges[1].state, 'failed');
  assert.equal(model.merges[1].stateLabel, 'Failed');
  assert.equal(model.merges[1].error, 'merge conflict in b.js');
  assert.equal(model.merges[1].elapsedMs, 100);
  assert.equal(model.conflicts.length, 1);
  assert.equal(model.conflicts[0].state, 'cancelled');
  assert.equal(model.conflicts[0].stateLabel, 'Stopped');
  assert.equal(model.synthesis.state, 'cancelled');
  assert.equal(model.synthesis.elapsedMs, null);
  assert.equal(model.timeline.endMs, 2700);
  assert.equal(
    model.errors.some((item) => item.text === 'merge conflict in b.js' && item.agent === 'lead'),
    true,
  );
  assert.equal(
    model.errors.some((item) => item.text === 'parallel delivery failed'),
    true,
  );
  assert.deepEqual(model.counts, {
    total: 7,
    queued: 0,
    running: 0,
    completed: 4,
    failed: 1,
    cancelled: 2,
  });
});

test('known programmatic merge and conflict tasks show concise summaries and keep raw tasks', () => {
  const rec = record(
    [
      parallelEvent(
        'merge',
        'completed',
        'lead',
        'Lead Profile',
        'merge math.js from worker live_code_kimi (worktree-1-live_code_kimi)',
        1000,
        2,
      ),
      parallelEvent(
        'conflict',
        'completed',
        'lead',
        'Lead Profile',
        'resolve conflict in math.js from worker live_code_worker2 (worktree-2-live_code_worker2)',
        1100,
        3,
      ),
      parallelEvent(
        'merge',
        'completed',
        'lead',
        'Lead Profile',
        'Merge custom task text from user',
        1200,
        4,
      ),
    ],
    {
      updated_at_ms: 1300,
      assignment: {
        lead: { id: 'lead', name: 'Lead Profile', engine: 'api' },
        workers: [
          { id: 'live_code_kimi', name: 'Kimi Coder', engine: 'api' },
          { id: 'live_code_worker2', name: 'Worker Two', engine: 'api' },
        ],
      },
    },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.merges.length, 2);
  assert.equal(model.conflicts.length, 1);
  const mergeKimi = model.merges.find((entry) => entry.turn === 2);
  assert.equal(
    mergeKimi.task,
    'merge math.js from worker live_code_kimi (worktree-1-live_code_kimi)',
  );
  assert.equal(mergeKimi.taskSummary, 'math.js · Kimi Coder · worktree-1-live_code_kimi');
  const conflict = model.conflicts[0];
  assert.equal(
    conflict.task,
    'resolve conflict in math.js from worker live_code_worker2 (worktree-2-live_code_worker2)',
  );
  assert.equal(conflict.taskSummary, 'math.js · Worker Two · worktree-2-live_code_worker2');
  const unknown = model.merges.find((entry) => entry.turn === 4);
  assert.equal(unknown.task, 'Merge custom task text from user');
  assert.equal(unknown.taskSummary, '');
  const source = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.js'), 'utf8');
  assert.match(source, /entry\.taskSummary \|\| entry\.task/);
  assert.match(source, /if \(entry\.taskSummary\) return entry\.taskSummary/);
});

test('known merge/conflict summary falls back to worker id when no display name exists', () => {
  const rec = record(
    [
      parallelEvent(
        'merge',
        'completed',
        'lead',
        'Lead Profile',
        'merge math.js from worker unknown_worker (worktree-1-unknown_worker)',
        1000,
        2,
      ),
    ],
    { updated_at_ms: 1100, assignment: null },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.merges[0].taskSummary, 'math.js · unknown_worker · worktree-1-unknown_worker');
  assert.equal(
    model.merges[0].task,
    'merge math.js from worker unknown_worker (worktree-1-unknown_worker)',
  );
});

test('read-only parallel records keep merge and conflict lists empty', () => {
  const model = buildParallelTrace({ record: record(fullParallelEvents()), now: 99999 });
  assert.deepEqual(model.merges, []);
  assert.deepEqual(model.conflicts, []);
  assert.deepEqual(
    model.entries.map((entry) => entry.phase),
    ['plan', 'worker', 'worker', 'worker', 'synthesis'],
  );
});

test('merge and conflict phase labels follow t()', () => {
  const previous = globalThis.t;
  globalThis.t = (key) =>
    ({
      Merge: 'LOC Merge',
      Conflict: 'LOC Conflict',
      Plan: 'LOC Plan',
      Worker: 'LOC Worker',
      Synthesis: 'LOC Synthesis',
      Completed: 'LOC Completed',
    })[key] || key;
  try {
    const model = buildParallelTrace({ record: record(codingEvents()), now: 99999 });
    assert.equal(model.merges[0].phaseLabel, 'LOC Merge');
    assert.equal(model.conflicts[0].phaseLabel, 'LOC Conflict');
    assert.equal(model.plan.phaseLabel, 'LOC Plan');
    assert.equal(model.workers[0].phaseLabel, 'LOC Worker');
    assert.equal(model.synthesis.phaseLabel, 'LOC Synthesis');
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
});

test('repair phase derives repairer, reason, round, failure and recheck', () => {
  const rec = record(
    [
      ...codingEvents(),
      parallelEvent('repair', 'queued', 'w1', 'Worker One', 'Repair parser.js round 1', 4400, 8, {
        round: 1,
        reason: 'unique_owner',
        failure: 'parser.test.js expected 2 but got 1',
        files: ['parser.js'],
      }),
      parallelEvent('repair', 'running', 'w1', 'Worker One', 'Repair parser.js round 1', 4500, 8, {
        round: 1,
        reason: 'unique_owner',
      }),
      parallelEvent('repair', 'completed', 'w1', 'Worker One', 'Repair parser.js round 1', 4700, 8, {
        round: 1,
        reason: 'unique_owner',
        verified: true,
      }),
    ],
    { updated_at_ms: 4800 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.status, 'completed');
  assert.equal(model.repairs.length, 1);
  const repair = model.repairs[0];
  assert.equal(repair.phase, 'repair');
  assert.equal(repair.phaseLabel, 'Repair');
  assert.equal(repair.id, 'w1');
  assert.equal(repair.name, 'Worker One');
  assert.equal(repair.state, 'completed');
  assert.equal(repair.round, 1);
  assert.equal(repair.reason, 'unique_owner');
  assert.equal(repair.reasonLabel, 'Unique file owner');
  assert.equal(repair.failure, 'parser.test.js expected 2 but got 1');
  assert.equal(repair.verified, true);
  assert.equal(repair.file, 'parser.js');
  assert.deepEqual(repair.files, ['parser.js']);
  assert.equal(repair.elapsedMs, 200);
  assert.equal(repair.startedAtMs, 4500);
  assert.equal(repair.endedAtMs, 4700);
  assert.equal(model.entries.at(-1).phase, 'repair');
  assert.equal(model.entries.at(-1).key, repair.key);
  assert.equal(model.counts.total, 8);
  assert.equal(model.counts.completed, 8);
  const direct = parallelTraceRepairEntries(rec);
  assert.equal(direct.length, 1);
  assert.equal(direct[0].name, 'Worker One');
  assert.equal(direct[0].verified, true);
});

test('repair rounds sort by round, fall back to the lead and expose stop reasons', () => {
  const rec = record(
    [
      parallelEvent('plan', 'completed', 'lead', 'Lead Profile', 'Plan', 1000, 1),
      parallelEvent('repair', 'failed', 'lead', 'Lead Profile', 'Repair round 2', 3200, 7, {
        round: 2,
        reason: 'cross_module',
        failure: 'tests failed',
        verified: false,
        error: 'patch rejected',
        stop_reason: 'no_progress',
      }),
      parallelEvent('repair', 'completed', 'w1', 'Worker One', 'Repair round 1', 2200, 6, {
        round: 1,
        reason: 'ownership_unknown',
        verified: true,
      }),
    ],
    { status: 'failed', budget: { stop_reason: 'cancelled' }, updated_at_ms: 3300 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.repairs.length, 2);
  assert.deepEqual(
    model.repairs.map((entry) => entry.round),
    [1, 2],
  );
  assert.equal(model.repairs[0].reasonLabel, 'Ownership unclear');
  assert.equal(model.repairs[1].reasonLabel, 'Cross-module change');
  assert.equal(model.repairs[1].state, 'failed');
  assert.equal(model.repairs[1].error, 'patch rejected');
  assert.equal(model.repairs[1].verified, false);
  assert.equal(model.repairs[1].stopReason, 'no_progress');
  assert.equal(model.stopReason, 'cancelled');
  assert.equal(model.stopReasonLabel, 'cancelled');
  assert.equal(model.errors.some((item) => item.text === 'patch rejected'), true);
  assert.equal(model.entries.at(-1).phase, 'repair');
});

test('repair labels follow t() and trace markup/styles expose repair lanes', () => {
  const previous = globalThis.t;
  globalThis.t = (key) =>
    ({
      Repair: 'LOC Repair',
      Repairs: 'LOC Repairs',
      'Unique file owner': 'LOC Owner',
      'Round {n}': 'LOC Round {n}',
      'Recheck passed': 'LOC Recheck',
    })[key] || key;
  try {
    const rec = record(
      [
        parallelEvent('repair', 'completed', 'w1', 'Worker One', 'Repair parser.js', 2000, 5, {
          round: 1,
          reason: 'unique_owner',
          verified: true,
        }),
      ],
      { updated_at_ms: 2100 },
    );
    rec.status = 'completed';
    const model = buildParallelTrace({ record: rec, now: 9999 });
    assert.equal(model.repairs[0].phaseLabel, 'LOC Repair');
    assert.equal(model.repairs[0].reasonLabel, 'LOC Owner');
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
  const source = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.js'), 'utf8');
  assert.match(source, /'repair'/);
  assert.match(source, /parallelRepairGroup/);
  assert.match(source, /parallelStripRepairs/);
  assert.match(source, /parallelRound/);
  assert.match(source, /parallelReason/);
  assert.match(source, /parallelRecheck/);
  assert.match(source, /entry\.stopReason/);
  assert.doesNotMatch(source, /[\u4e00-\u9fff]/);
  const css = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.css'), 'utf8');
  assert.match(css, /\.parallelRepairGroup/);
  assert.match(css, /\.parallelPhaseChip\[data-phase='repair'\]/);
  assert.match(css, /\.parallelRound/);
  assert.match(css, /\.parallelStripRepairs/);
  assert.match(css, /\.parallelRecheck\[data-verified='true'\]/);
});

test('duration formatting handles millisecond and minute ranges', () => {
  assert.equal(parallelTraceFormatDuration(0), '0 ms');
  assert.equal(parallelTraceFormatDuration(999), '999 ms');
  assert.equal(parallelTraceFormatDuration(1500), '1.5 s');
  assert.equal(parallelTraceFormatDuration(61000), '1m 1s');
  assert.equal(parallelTraceFormatDuration(null), '');
});

function exploreEvent(agent, name, task, atMs, turn, extra = {}) {
  return parallelEvent('explore', 'completed', agent, name, task, atMs, turn, extra);
}

test('exploration progress is grouped per agent before a plan exists', () => {
  const rec = record(
    [
      exploreEvent('lead', 'Lead Profile', 'search 4', 1000, 1),
      exploreEvent('lead', 'Lead Profile', 'open src/router.js:1-40', 1100, 1),
      exploreEvent('lead', 'Lead Profile', 'open src/router.js:40-80', 1200, 1),
      exploreEvent('lead', 'Lead Profile', 'search 2', 1300, 1),
      exploreEvent('w1', 'Worker One', 'search 5', 1150, 2),
      exploreEvent('w1', 'Worker One', 'open src/cache.js:10-30', 1250, 2),
      exploreEvent('w1', 'Worker One', 'finish 6', 1350, 2),
    ],
    { status: 'running', updated_at_ms: 1350 },
  );
  const model = buildParallelTrace({ record: rec, now: 2000 });
  assert.equal(model.isParallel, true);
  assert.equal(model.status, 'running');
  assert.equal(model.active, true);
  assert.equal(model.ticking, true);
  assert.equal(model.plan, null);
  assert.deepEqual(model.entries, []);
  assert.deepEqual(model.workers, []);
  assert.deepEqual(model.merges, []);
  assert.deepEqual(model.conflicts, []);
  assert.equal(model.synthesis, null);
  assert.equal(model.explorations.length, 2);
  const lead = model.explorations.find((group) => group.id === 'lead');
  assert.equal(lead.name, 'Lead Profile');
  assert.equal(lead.state, 'running');
  assert.equal(lead.latestTask, 'search 2');
  assert.equal(lead.turn, 1);
  assert.equal(lead.actions.length, 4);
  assert.deepEqual(lead.counts, {
    actions: 4,
    searches: 2,
    hits: 6,
    opens: 2,
    files: 1,
    finish: null,
  });
  assert.equal(lead.actions[1].kind, 'open');
  assert.equal(lead.actions[1].path, 'src/router.js');
  assert.equal(lead.actions[1].startLine, 1);
  assert.equal(lead.actions[1].endLine, 40);
  assert.equal(lead.actions[0].kind, 'search');
  assert.equal(lead.actions[0].count, 4);
  const worker = model.explorations.find((group) => group.id === 'w1');
  assert.equal(worker.name, 'Worker One');
  assert.equal(worker.state, 'completed');
  assert.equal(worker.latestTask, 'finish 6');
  assert.equal(worker.counts.finish, 6);
  assert.equal(worker.counts.searches, 1);
  assert.equal(worker.counts.hits, 5);
  assert.equal(worker.counts.files, 1);
  assert.equal(worker.actions.length, 3);
  assert.equal(model.timeline.startMs, 1000);
  assert.equal(model.timeline.endMs, 2000);
  assert.equal(model.counts.total, 0);
});

test('finished exploration becomes historical and terminal failures close open groups', () => {
  const completed = record(
    [
      exploreEvent('lead', 'Lead Profile', 'search 3', 1000, 1),
      exploreEvent('lead', 'Lead Profile', 'open src/app.js:5-15', 1100, 1),
      exploreEvent('lead', 'Lead Profile', 'finish 2', 1500, 1),
    ],
    { status: 'completed', updated_at_ms: 1500 },
  );
  const model = buildParallelTrace({ record: completed, now: 99999 });
  assert.equal(model.active, false);
  assert.equal(model.status, 'completed');
  assert.equal(model.explorations.length, 1);
  assert.equal(model.explorations[0].state, 'completed');
  assert.equal(model.explorations[0].stateLabel, 'Completed');
  assert.equal(model.explorations[0].phaseLabel, 'Explore');
  assert.equal(model.explorations[0].counts.finish, 2);
  assert.equal(model.explorations[0].elapsedMs, 500);
  assert.equal(model.timeline.endMs, 1500);

  const failed = record([exploreEvent('lead', 'Lead Profile', 'search 3', 1000, 1)], {
    status: 'failed',
    error: 'search failed',
    updated_at_ms: 1200,
  });
  const failedModel = buildParallelTrace({ record: failed, now: 99999 });
  assert.equal(failedModel.status, 'failed');
  assert.equal(failedModel.explorations[0].state, 'failed');
  assert.equal(failedModel.explorations[0].stateLabel, 'Failed');

  const stopped = record([exploreEvent('w1', 'Worker One', 'search 1', 1000, 2)], {
    status: 'cancelled',
    updated_at_ms: 1400,
  });
  const stoppedModel = buildParallelTrace({ record: stopped, now: 99999 });
  assert.equal(stoppedModel.status, 'cancelled');
  assert.equal(stoppedModel.explorations[0].state, 'cancelled');
  assert.equal(stoppedModel.explorations[0].stateLabel, 'Stopped');
});

test('exploration stays separate from worker lanes and merge nodes in full runs', () => {
  const rec = record(
    [
      exploreEvent('lead', 'Lead Profile', 'search 2', 900, 1),
      exploreEvent('lead', 'Lead Profile', 'finish 2', 950, 1),
      ...codingEvents().filter(
        (event) =>
          !(event.type === 'parallel' && event.phase === 'plan' && event.state === 'queued'),
      ),
    ],
    { updated_at_ms: 4400 },
  );
  const model = buildParallelTrace({ record: rec, now: 99999 });
  assert.equal(model.explorations.length, 1);
  assert.equal(model.plan.id, 'lead');
  assert.deepEqual(
    model.entries.map((entry) => entry.phase),
    ['plan', 'worker', 'worker', 'merge', 'merge', 'conflict', 'synthesis'],
  );
  assert.deepEqual(
    model.workers.map((worker) => worker.id),
    ['w1', 'w2'],
  );
  assert.equal(model.explorations[0].state, 'completed');
  assert.ok(model.plan);
  const planSource = fs.readFileSync(path.join(ROOT, 'web', 'parallel-trace.js'), 'utf8');
  assert.match(planSource, /parallelExplore/);
  assert.match(planSource, /parallelExploreHistory/);
  assert.match(planSource, /data-parallel-key/);
  assert.match(planSource, /parseExploreTask/);
});

test('exploration labels and counts follow t()', () => {
  const previous = globalThis.t;
  globalThis.t = (key) =>
    ({
      Explore: 'LOC Explore',
      Exploration: 'LOC Exploration',
      Completed: 'LOC Completed',
      Running: 'LOC Running',
      '{n} search': '{n} LOC search',
      '{n} file': '{n} LOC file',
      '{n} hit': '{n} LOC hit',
    })[key] || key;
  try {
    const model = buildParallelTrace({
      record: record(
        [
          exploreEvent('lead', 'Lead Profile', 'search 1', 1000, 1),
          exploreEvent('lead', 'Lead Profile', 'open a.js:1-2', 1100, 1),
        ],
        { status: 'running', updated_at_ms: 1100 },
      ),
      now: 1500,
    });
    assert.equal(model.explorations[0].phaseLabel, 'LOC Explore');
    assert.equal(model.explorations[0].stateLabel, 'LOC Running');
  } finally {
    if (previous === undefined) delete globalThis.t;
    else globalThis.t = previous;
  }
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
  // Fork/join coding phases and isolated worktree labels stay event-driven.
  assert.match(source, /'conflict'/);
  assert.match(source, /t\('Merge'\)/);
  assert.match(source, /t\('Conflict'\)/);
  assert.match(source, /parallelMergeGroup/);
  assert.match(source, /parallelConflictGroup/);
  assert.match(source, /parallelWorktree/);
  assert.match(source, /parallelStripMerges/);
  assert.match(source, /parallelStripConflicts/);
  assert.match(source, /entry\.worktree/);
  // Exploration progress stays compact, code-free and readable before plans.
  assert.match(source, /phase === 'explore'/);
  assert.match(source, /buildExploreSection/);
  assert.match(source, /parallelExploreLatest/);
  assert.match(source, /parallelExploreCounts/);
  assert.match(source, /parallelExploreHistory/);
  assert.match(source, /parallelStripExplore/);
  assert.doesNotMatch(source, /explore[^\n]*raw_output/);
});

test('chat skips sequential trace and strip for parallel runs', () => {
  const chat = fs.readFileSync(path.join(ROOT, 'web', 'chat.js'), 'utf8');
  assert.match(chat, /chatParallelApi\('parallelTraceMount'\)/);
  assert.match(chat, /chatParallelApi\('parallelTraceSync'\)/);
  assert.match(chat, /mountParallel\(r,\s*body,\s*\{\s*variant:\s*'chat'\s*\}\)/);
  assert.match(chat, /syncParallelStrip\(r\)/);
  assert.match(chat, /syncParallel\(r,\s*\{\s*adjustScroll:\s*false\s*\}\)/);
  assert.match(chat, /chatTraceStripSync\(null\)/);
  assert.match(chat, /syncParallelStrip\(null\)/);
  // The right-hand execution rail owns both trace kinds and syncs on every poll.
  const railStart = chat.indexOf('function syncExecutionRail(r)');
  const railKind = chat.indexOf("const kind = parallel ? 'parallel' : 'sequential'", railStart);
  const parallelMount = chat.indexOf('mountParallel(r, body', railStart);
  const sequentialMount = chat.indexOf('chatTraceMount(r, body', railStart);
  assert.ok(railStart > 0 && railKind > railStart && parallelMount > railKind);
  assert.ok(sequentialMount > parallelMount, 'sequential trace stays in the non-parallel branch');
  const parallelSync = chat.indexOf('syncParallel(r, { adjustScroll: false })', parallelMount);
  const sequentialSync = chat.indexOf('chatTraceSync(r)', parallelSync);
  assert.ok(parallelSync > parallelMount && sequentialSync > parallelSync);
  const renderStart = chat.indexOf('function render()');
  const railSync = chat.indexOf('syncExecutionRail(r)', renderStart);
  const renderKey = chat.indexOf('if (lastRender === key)', renderStart);
  assert.ok(railSync > renderStart && renderKey > railSync);
  // Chat only links to the rail and never mounts a duplicate trace in article.
  assert.match(chat, /if \(!chatIsParallelRecord\(r\)\) \{\s*runningAgent = renderRunDetails\(r, assigned\);/);
  assert.doesNotMatch(chat, /mountParallel\(r,\s*article/);
  assert.doesNotMatch(chat, /chatTraceMount\(r,\s*article/);
  assert.match(chat, /appendChatTraceLink\(r,\s*article\)/);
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
  // Merge/conflict stages, worktree badges and strip groups have styles.
  assert.match(css, /\.parallelPhaseChip\[data-phase='merge'\]/);
  assert.match(css, /\.parallelPhaseChip\[data-phase='conflict'\]/);
  assert.match(css, /\.parallelMergeGroup/);
  assert.match(css, /\.parallelConflictGroup/);
  assert.match(css, /\.parallelWorktree/);
  assert.match(css, /\.parallelFile/);
  assert.match(css, /\.parallelStripMerges/);
  assert.match(css, /\.parallelStripConflicts/);
  assert.match(css, /\.parallelExplore\b/);
  assert.match(css, /\.parallelExploreRow/);
  assert.match(css, /\.parallelExploreHistory/);
  assert.match(css, /\.parallelStripExplore/);
  assert.match(css, /\.parallelStripAction/);
});
