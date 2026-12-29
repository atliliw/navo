const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const metrics = require('../web/agent-metrics.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function session(id, created, values = {}) {
  return {
    id,
    task: 'Task ' + id,
    status: values.status || 'completed',
    created_at_ms: created,
    updated_at_ms: created + 1,
    turns: values.turns || 0,
    unfinished_turns: values.unfinished_turns || 0,
    avg_turn_ms: values.avg_turn_ms == null ? null : values.avg_turn_ms,
    calls: values.calls || 0,
    avg_call_ms: values.avg_call_ms == null ? null : values.avg_call_ms,
    input_tokens: values.input_tokens || 0,
    output_tokens: values.output_tokens || 0,
    missing_calls: values.missing_calls || 0,
    legacy: values.legacy === true,
  };
}

function agent(id, sessions, values = {}) {
  const input = sessions.reduce((sum, row) => sum + row.input_tokens, 0);
  const output = sessions.reduce((sum, row) => sum + row.output_tokens, 0);
  const calls = sessions.reduce((sum, row) => sum + row.calls, 0);
  const turns = sessions.reduce((sum, row) => sum + row.turns, 0);
  const completed = sessions.filter((row) => row.status === 'completed').length;
  const failed = sessions.filter((row) => row.status === 'failed').length;
  const cancelled = sessions.filter((row) => row.status === 'cancelled').length;
  const finished = completed + failed + cancelled;
  return {
    id,
    name: values.name || id,
    engine: values.engine || 'claude',
    sessions: sessions.length,
    turns,
    unfinished_turns: sessions.reduce((sum, row) => sum + row.unfinished_turns, 0),
    turn_ms: turns * 100,
    avg_turn_ms: turns ? 100 : null,
    calls,
    call_ms: calls * 10,
    avg_call_ms: calls ? 10 : null,
    input_tokens: input,
    output_tokens: output,
    missing_calls: sessions.reduce((sum, row) => sum + row.missing_calls, 0),
    completed_tasks: completed,
    failed_tasks: failed,
    cancelled_tasks: cancelled,
    finished_tasks: finished,
    task_success_rate: finished ? completed / finished : null,
    legacy_sessions: 0,
    session_metrics: sessions,
  };
}

function payload(agents, tasks = {}, coverage = {}) {
  return {
    since_ms: 0,
    generated_at_ms: 1,
    agents,
    tasks: {
      total: agents.length,
      completed: 0,
      failed: 0,
      cancelled: 0,
      running: 0,
      queued: 0,
      finished: 0,
      ...tasks,
    },
    coverage: {
      sessions_total: 0,
      sessions_included: 0,
      legacy_sessions: 0,
      calls: 0,
      missing_calls: 0,
      ...coverage,
    },
  };
}

test('request URL uses the local start of the selected range', () => {
  const now = new Date(2026, 11, 29, 15, 30, 20);
  const since = metrics.agentMetricsSinceMs(7, now);
  assert.equal(since, new Date(2026, 11, 23, 0, 0, 0, 0).getTime());
  assert.equal(
    metrics.agentMetricsRequestUrl(7, now),
    'agent-metrics?since_ms=' + encodeURIComponent(String(since)),
  );
  const days = metrics.agentMetricsDaySeries(14, now);
  assert.equal(days.length, 14);
  assert.equal(days[0].short, '12/16');
  assert.equal(days[13].short, '12/29');
  assert.equal(new Set(days.map((day) => day.key)).size, 14);
  assert.equal(days[13].key, metrics.agentMetricsDayKey(now.getTime()));
});

test('normalize deduplicates agents and sessions and keeps task denominators explicit', () => {
  const raw = payload(
    [
      agent('claude', [
        session('shared', 100, { input_tokens: 10, output_tokens: 5, calls: 1, turns: 1 }),
        session('shared', 100, { input_tokens: 10, output_tokens: 5, calls: 1, turns: 1 }),
      ]),
      { ...agent('codex', [session('other', 200)]), name: 'Codex' },
      agent('claude', [session('ignored', 300)]),
    ],
    { total: 5, completed: 2, failed: 1, cancelled: 1, running: 2 },
    { missing_calls: 3, legacy_sessions: 1, sessions_total: 9, sessions_included: 8 },
  );
  const normalized = metrics.agentMetricsNormalize(raw);
  assert.deepEqual(
    normalized.agents.map((item) => item.id),
    ['claude', 'codex'],
  );
  assert.equal(normalized.agents[0].session_metrics.length, 1);
  assert.equal(normalized.agents[0].session_metrics[0].id, 'shared');
  assert.equal(normalized.tasks.finished, 4);
  assert.equal(normalized.tasks.task_success_rate, 0.5);
  assert.equal(normalized.coverage.missing_calls, 3);
  assert.equal(normalized.coverage.legacy_sessions, 1);
  assert.equal(normalized.coverage.sessions_included, 8);
});

test('trend model aggregates real local days and ignores duplicate session rows', () => {
  const now = new Date(2026, 11, 29, 12, 0, 0);
  const day28 = new Date(2026, 11, 28, 9, 0, 0).getTime();
  const day29 = new Date(2026, 11, 29, 10, 0, 0).getTime();
  const old = new Date(2026, 11, 20, 10, 0, 0).getTime();
  const raw = payload([
    agent('claude', [
      session('a', day28, { input_tokens: 10, output_tokens: 5, calls: 1, turns: 1 }),
      session('a', day28, { input_tokens: 10, output_tokens: 5, calls: 1, turns: 1 }),
      session('b', day29, { input_tokens: 2, output_tokens: 3, calls: 2, turns: 1 }),
      session('old', old, { input_tokens: 100, output_tokens: 100, calls: 9, turns: 9 }),
    ]),
    agent('codex', [
      session('c', day29, { input_tokens: 4, output_tokens: 1, calls: 1, turns: 1 }),
    ]),
  ]);
  const tokens = metrics.agentMetricsTrendModel(raw, 7, 'tokens', now);
  assert.equal(tokens.days.length, 7);
  const today = tokens.days.find((day) => day.key === metrics.agentMetricsDayKey(day29));
  const yesterday = tokens.days.find((day) => day.key === metrics.agentMetricsDayKey(day28));
  assert.equal(yesterday.total, 15);
  assert.equal(yesterday.values.claude, 15);
  assert.equal(today.total, 10);
  assert.equal(today.values.claude, 5);
  assert.equal(today.values.codex, 5);
  assert.equal(tokens.max, 15);
  assert.deepEqual(
    tokens.series.map((series) => series.name),
    ['claude', 'codex'],
  );
  assert.equal(tokens.series[0].color, metrics.AGENT_METRICS_COLORS[0]);
  assert.equal(tokens.series[1].color, metrics.AGENT_METRICS_COLORS[1]);

  const calls = metrics.agentMetricsTrendModel(raw, 7, 'calls', now);
  const callToday = calls.days.find((day) => day.key === metrics.agentMetricsDayKey(day29));
  assert.equal(callToday.values.claude, 2);
  assert.equal(callToday.values.codex, 1);
  assert.equal(callToday.total, 3);

  const turns = metrics.agentMetricsTrendModel(raw, 7, 'turns', now);
  const turnToday = turns.days.find((day) => day.key === metrics.agentMetricsDayKey(day29));
  assert.equal(turnToday.values.claude, 1);
  assert.equal(turnToday.values.codex, 1);
  assert.equal(turnToday.total, 2);
});

test('agent colors stay fixed by id and extra agents fold into Other', () => {
  const now = new Date(2026, 11, 29, 12, 0, 0);
  const day = new Date(2026, 11, 29, 10, 0, 0).getTime();
  const ids = ['zeta', 'alpha', 'bravo', 'charlie', 'delta', 'echo', 'foxtrot', 'golf'];
  const raw = payload(
    ids.map((id, index) =>
      agent(id, [session(id + '-s', day, { input_tokens: index + 1, output_tokens: 0 })]),
    ),
  );
  const normalized = metrics.agentMetricsNormalize(raw);
  const colors = metrics.agentMetricsColorMap(normalized.agents);
  assert.equal(colors.get('alpha'), metrics.AGENT_METRICS_COLORS[0]);
  assert.equal(colors.get('bravo'), metrics.AGENT_METRICS_COLORS[1]);
  assert.equal(colors.get('golf'), metrics.AGENT_METRICS_OTHER_COLOR);
  const model = metrics.agentMetricsTrendModel(normalized, 7, 'tokens', now);
  assert.equal(model.series.length, 7);
  assert.equal(model.series.filter((series) => series.folded).length, 1);
  const other = model.series.find((series) => series.folded);
  assert.equal(other.name, 'Other');
  assert.equal(other.total, 8 + 1);
});

test('task completion is task-level and returns no rate without finished tasks', () => {
  assert.equal(metrics.agentMetricsTaskRate(0, 0), null);
  assert.equal(metrics.agentMetricsPercent(0, 0), null);
  assert.equal(metrics.agentMetricsPercent(2, 4), '50%');
  assert.equal(metrics.agentMetricsPercent(1, 3), '33%');
  const empty = metrics.agentMetricsTrendModel(payload([]), 14, 'tokens', new Date(2026, 0, 2));
  assert.equal(empty.hasActivity, false);
  assert.equal(empty.max, 0);
  assert.deepEqual(empty.series, []);
  const comparison = metrics.agentMetricsComparisonModel(payload([]));
  assert.equal(comparison.hasActivity, false);
  assert.deepEqual(comparison.rows, []);
});

test('totals average turns from finished turns and comparison sorts by reported tokens', () => {
  const day = new Date(2026, 11, 29, 10, 0, 0).getTime();
  const raw = payload([
    {
      ...agent('claude', [
        session('c1', day, { input_tokens: 2, output_tokens: 1, calls: 1, turns: 2 }),
      ]),
      turn_ms: 300,
      turns: 2,
    },
    {
      ...agent('codex', [
        session('c2', day, { input_tokens: 10, output_tokens: 5, calls: 2, turns: 0 }),
      ]),
      turn_ms: 0,
      turns: 0,
    },
  ]);
  const normalized = metrics.agentMetricsNormalize(raw);
  const totals = metrics.agentMetricsTotals(normalized.agents);
  assert.equal(totals.turns, 2);
  assert.equal(totals.turnMs, 300);
  assert.equal(totals.avgTurnMs, 150);
  assert.equal(totals.calls, 3);
  assert.equal(totals.inputTokens, 12);
  assert.equal(totals.outputTokens, 6);
  const comparison = metrics.agentMetricsComparisonModel(normalized);
  assert.equal(comparison.hasActivity, true);
  assert.equal(comparison.rows[0].id, 'codex');
  assert.equal(comparison.rows[0].total, 15);
  assert.equal(comparison.rows[1].id, 'claude');
  assert.equal(comparison.rows[1].total, 3);
  assert.equal(comparison.max, 15);
});

test('format helpers keep chart axes and durations compact', () => {
  assert.equal(metrics.agentMetricsNiceMax(0), 1);
  assert.equal(metrics.agentMetricsNiceMax(3), 5);
  assert.equal(metrics.agentMetricsNiceMax(12), 20);
  assert.equal(metrics.agentMetricsCompact(999), '999');
  assert.equal(metrics.agentMetricsCompact(1500), '1.5k');
  assert.equal(metrics.agentMetricsCompact(2500000), '2.5M');
  assert.equal(metrics.agentMetricsFormatDuration(null), '—');
  assert.equal(metrics.agentMetricsFormatDuration(250), '250 ms');
  assert.equal(metrics.agentMetricsFormatDuration(1500), '1.5 s');
  assert.equal(metrics.agentMetricsFormatDuration(65000), '1m 5s');
});

test('Activity monitor mounts the metrics dashboard above the run trace with one request', () => {
  const manager = read('web', 'manager.js');
  const traceCall = manager.indexOf('renderRunTrace(manager)');
  const metricsCall = manager.indexOf('renderAgentMetrics(manager)');
  assert.ok(traceCall > 0, 'run trace is rendered');
  assert.ok(metricsCall > traceCall, 'metrics are inserted after the trace anchor');
  assert.ok(manager.includes('syncAgentMetrics()'), 'polling syncs the dashboard');
  const source = read('web', 'agent-metrics.js');
  assert.equal((source.match(/\bapi\(/g) || []).length, 1, 'only one aggregate request');
  assert.ok(!source.includes('sessions/'), 'no per-session fetches');
  assert.ok(!source.includes('/usage'), 'no per-run usage fetches');
  assert.ok(source.includes('api(agentMetricsRequestUrl(agentMetricsState.range))'));
  assert.ok(source.includes("t('Agent usage')"));
  assert.ok(source.includes("t('Task completion')"));
  assert.ok(source.includes('It reflects task outcomes, not individual agent success.'));
});

test('dashboard styles are compact, themed and responsive', () => {
  const css = read('web', 'agent-metrics.css');
  for (const selector of [
    '.agentMetrics',
    '.amKpis',
    '.amTrendChart',
    '.amCompareRow',
    '.amTooltip',
    '.amAgentHead',
    '.amLegend',
    '.amEmptySmall',
  ]) {
    assert.ok(css.includes(selector), selector);
  }
  assert.match(css, /@media \(max-width: 1150px\)/);
  assert.match(css, /@media \(max-width: 900px\)/);
  assert.match(css, /@media \(max-width: 620px\)/);
});
