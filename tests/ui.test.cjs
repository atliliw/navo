const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const localeSource = read('web', 'locales', 'zh-CN.json');
const zhCN = JSON.parse(localeSource);
const webScripts = fs
  .readdirSync(path.join(__dirname, '..', 'web'))
  .filter((name) => name.endsWith('.js'))
  .sort();

function unescapeKey(text) {
  return text.replace(/\\'/g, "'").replace(/\\\\/g, '\\');
}

// Collect literal UI keys that reach t(): markup attributes, t()/format()
// arguments, and helper titles translated by action/head/field.
function directUiKeys() {
  const keys = new Set();
  const add = (value) => {
    // Keep leading and trailing spaces: several locale keys include them
    // (for example " tokens" and "Exit code ").
    const key = unescapeKey(value);
    // Standalone symbols such as the close glyph are not translated.
    if (!key || !/[A-Za-z]/.test(key)) return;
    keys.add(key);
  };
  for (const match of read('web', 'index.html').matchAll(/data-(?:t|label)="([^"]+)"/g))
    add(match[1]);
  for (const file of webScripts) {
    const source = read('web', file);
    for (const match of source.matchAll(/\b(?:t|format)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g))
      add(match[1]);
    for (const match of source.matchAll(/\baction\([^,]+,\s*'((?:[^'\\]|\\.)*)'\s*,/g))
      add(match[1]);
    for (const match of source.matchAll(/\bhead\([^,]+,\s*'((?:[^'\\]|\\.)*)'/g)) add(match[1]);
    for (const match of source.matchAll(/\bfield\(\s*'((?:[^'\\]|\\.)*)'\s*,/g)) add(match[1]);
  }
  return keys;
}

function assertLocalized(label, keys) {
  const missing = keys.filter((key) => typeof zhCN[key] !== 'string');
  assert.deepEqual(missing, [], label + ': missing translations');
  const untranslated = keys.filter((key) => zhCN[key] === key);
  assert.deepEqual(untranslated, [], label + ': untranslated labels');
}

test('workbench markup wires the plan, limits and patch review controls', () => {
  const html = read('web', 'index.html');
  for (const id of [
    'ordinaryWarning',
    'plan',
    'planFacts',
    'planControls',
    'planLimits',
    'limitSeconds',
    'limitCalls',
    'limitTokens',
    'isolate',
    'baselineReset',
    'planRecommendation',
    'planHandoff',
    'changesDialog',
    'changesBody',
    'changesClose',
  ])
    assert.match(html, new RegExp('id="' + id + '"'), id);
});

test('compiled assets include the review logic, preflight UI and patch dialog', () => {
  const assets = read('src', 'app', 'assets.rs');
  for (const file of [
    'review.js',
    'preflight.js',
    'changes.js',
    'changes.css',
    'delivery.js',
    'checks.js',
  ])
    assert.ok(assets.includes('web/' + file), file);
  const app = assets.indexOf('web/review.js');
  const delivery = assets.indexOf('web/delivery.js');
  const preflight = assets.indexOf('web/preflight.js');
  const changes = assets.indexOf('web/changes.js');
  assert.ok(app < delivery && delivery < preflight && preflight < changes);
});

test('Chinese locale stays valid JSON and covers key new controls', () => {
  const locale = JSON.parse(read('web', 'locales', 'zh-CN.json'));
  for (const key of [
    'Review changes',
    'Apply patch',
    'Undo patch',
    'Discard candidate',
    'Execution limits',
    'Isolated worktree',
    'Run local check',
    'Repair handoff from the previous run',
  ])
    assert.equal(typeof locale[key], 'string', key);
  assert.match(read('web', 'index.html'), /aria-label="Time limit in seconds"/);
});

test('Chinese locale covers every direct UI key in web scripts and markup', () => {
  const keys = directUiKeys();
  assert.ok(keys.size > 200, 'expected a broad key set, got ' + keys.size);
  assertLocalized('direct UI keys', [...keys]);
});

test('dynamic review, budget, handoff and phase labels are localized', () => {
  const review = require('../web/review.js');
  const keys = new Set([
    ...Object.values(review.changeStatusLabels),
    ...Object.values(review.blockedReasonKeys),
    ...Object.values(review.stopReasonKeys),
    ...Object.values(review.phaseKeys),
    ...Object.keys(review.phaseKeys).map((phase) => review.deliveryPhaseKey(phase)),
    ...['node', 'python', 'cargo'].map((suite) => review.runnerScopeKey(suite)),
    ...Object.keys(review.stopReasonKeys).map((reason) => review.budgetStopNextKey(reason)),
    ...[
      'preparing',
      'running',
      'review_ready',
      'needs_repair',
      'blocked',
      'applied',
      'reverted',
      'discarded',
      'unknown',
    ].map((status) => review.changeNextStepKey(status)),
    ...['apply', 'undo', 'discard'].map(
      (kind) => review.changeConfirm(kind, { files: [] }, 'C:/work/shop').key,
    ),
    review.handoffConfirmKey({ switchesProvider: true }),
    review.handoffConfirmKey({ switchesProvider: false }),
    ...['A', 'M', 'D', 'R100', 'C', 'T'].map((status) => review.fileStatusKey(status)),
  ]);
  for (const reason of [
    'No enabled agent CLI is available.',
    '4/5 accepted runs; median 100 ms across 5 comparable samples.',
    'Default agent is unavailable; selected codex with 2 comparable sample(s), fewer than 5 needed to rank.',
    'Default agent selected: 0 comparable sample(s), fewer than 5 needed to rank.',
  ]) {
    const model = review.recommendationReasonModel(reason);
    assert.ok(model, reason);
    keys.add(model.key);
  }
  assert.equal(review.deliveryPhaseKey('handoff'), 'Preparing handoff');
  assert.equal(review.deliveryPhaseKey('budget'), 'Checking limits');
  assert.equal(
    review.stopReasonKey('missing_usage'),
    'Usage missing; further agent calls were blocked',
  );
  assertLocalized('dynamic labels', [...keys]);
});

test('back-end recommendation reasons map to localized templates with values', () => {
  const { recommendationReasonModel, recommendationModel } = require('../web/review.js');
  const profiles = [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
  ];
  const ranked = recommendationReasonModel(
    '4/5 accepted runs; median 100 ms across 5 comparable samples.',
  );
  assert.equal(
    ranked.key,
    '{accepted}/{total} accepted runs; median {ms} ms across {samples} comparable samples.',
  );
  assert.deepEqual(ranked.values, { accepted: '4', total: '5', ms: '100', samples: '5' });
  for (const name of ['accepted', 'total', 'ms', 'samples'])
    assert.ok(zhCN[ranked.key].includes('{' + name + '}'), name);
  const fallback = recommendationReasonModel(
    'Default agent is unavailable; selected codex with 2 comparable sample(s), fewer than 5 needed to rank.',
  );
  assert.equal(fallback.values.agent, 'codex');
  assert.equal(fallback.values.samples, '2');
  assert.equal(fallback.values.min, '5');
  const model = recommendationModel(
    {
      agent: 'codex',
      reason: '3/5 accepted runs; median 90 ms across 5 comparable samples.',
      samples: 5,
    },
    profiles,
    'claude',
    { codex: true },
  );
  assert.equal(model.reasonKey, ranked.key);
  assert.equal(model.reasonValues.ms, '90');
  const unknown = recommendationReasonModel('A custom back-end reason');
  assert.equal(unknown, null);
  const custom = recommendationModel(
    { agent: 'claude', reason: 'A custom back-end reason', samples: 0 },
    profiles,
  );
  assert.equal(custom.reasonKey, '');
  assert.equal(custom.reason, 'A custom back-end reason');
});

test('delivery outcomes expose localized titles, details and next steps', () => {
  const { deliveryOutcome } = require('../web/review.js');
  const check = (overrides = {}) => ({
    passed: true,
    tests: 4,
    exit_code: 0,
    duration_ms: 1000,
    problem: null,
    diagnostic: { failed: 0, skipped: 0 },
    original: { files: 1, changed: 0, replay: false },
    ...overrides,
  });
  const delivery = { suite: 'node', repairs: 1, check_only: false };
  const baseline = { type: 'test_baseline', files: 1, digest: 'a'.repeat(64) };
  const reports = (report, phase = 'tested') => [
    baseline,
    { type: 'delivery', attempt: 1, phase, report },
  ];
  const outcomes = [
    deliveryOutcome({ task: 'chat', status: 'completed', events: [] }),
    deliveryOutcome({ delivery, status: 'completed', events: reports(check()) }, null, {
      tools: { node: false },
    }),
    deliveryOutcome({ delivery, status: 'queued', events: [] }),
    deliveryOutcome({ delivery, status: 'running', phase: 'implement', events: [] }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: [{ type: 'delivery', attempt: 1, phase: 'blocked', report: null }],
    }),
    deliveryOutcome({ delivery, status: 'failed', events: [baseline] }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: [baseline],
      budget: { stop_reason: 'max_agent_calls', calls: 1, limits: { max_agent_calls: 1 } },
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports(
        check({
          passed: false,
          tests: 2,
          exit_code: 1,
          original: { files: 1, changed: 1, replay: true },
        }),
        'replayed',
      ),
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports({
        ...check({ passed: false, tests: 0, exit_code: 0 }),
        problem: 'No successful tests detected',
        original: { files: 1, changed: 0, replay: false },
      }),
    }),
    deliveryOutcome({
      delivery,
      status: 'failed',
      events: reports(check({ passed: false, tests: 3, exit_code: 1 })),
    }),
    deliveryOutcome({ delivery, status: 'cancelled', events: [baseline] }),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'applied' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'reverted' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'discarded' },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: reports(check()) },
      { status: 'review_ready', blocked: true },
    ),
    deliveryOutcome(
      { delivery, status: 'completed', events: [baseline] },
      { status: 'review_ready' },
    ),
    deliveryOutcome({
      delivery,
      status: 'completed',
      events: [
        { type: 'test_baseline', files: 0, digest: 'b'.repeat(64) },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'tested',
          report: check({ original: { files: 0, changed: 0, replay: false } }),
        },
      ],
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: reports(check({ original: { files: 1, changed: 1, replay: true } })),
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: reports(check()),
    }),
    deliveryOutcome({
      delivery: { suite: 'node', repairs: 0, check_only: true },
      status: 'completed',
      events: [
        { type: 'test_baseline', files: 0, digest: 'c'.repeat(64) },
        {
          type: 'delivery',
          attempt: 1,
          phase: 'tested',
          report: check({ original: { files: 0, changed: 0, replay: false } }),
        },
      ],
    }),
    deliveryOutcome({ delivery, status: 'completed', events: [baseline] }),
  ];
  const keys = new Set();
  for (const outcome of outcomes) {
    assert.ok(outcome, 'outcome');
    if (outcome.kind !== 'running') keys.add(outcome.title);
    if (outcome.next) keys.add(outcome.next);
    if (outcome.detail && outcome.kind !== 'running') keys.add(outcome.detail);
  }
  const running = outcomes.find((outcome) => outcome.kind === 'running');
  assert.match(running.detail, /^Current phase: Implement$/);
  keys.add('Current phase: {phase}');
  keys.add('Preparing the run.');
  assertLocalized('delivery outcomes', [...keys]);

  const replayed = deliveryOutcome(
    {
      delivery,
      status: 'completed',
      events: reports(check({ original: { files: 1, changed: 1, replay: true } })),
    },
    null,
    { tools: { node: true } },
  );
  assert.equal(replayed.detail, 'Current tests and replayed original tests passed.');
  const unchanged = deliveryOutcome(
    { delivery, status: 'completed', events: reports(check()) },
    null,
    { tools: { node: true } },
  );
  assert.equal(
    unchanged.detail,
    'Current tests passed; protected original test files were unchanged.',
  );
  assert.doesNotMatch(unchanged.detail, /protected original tests passed/);
});

test('verified delivery summary labels parallel coding runs', () => {
  const source = read('web', 'delivery.js');
  // Parallel coding runs must not fall through to the Solo label.
  assert.match(source, /e\.type === 'parallel'\)\s*\?\s*t\('Parallel coding'\)/);
  assert.match(source, /r\.peer_review\s*\?\s*t\('Peer review'\)\s*:\s*t\('Solo'\)/);
});

test('locale additions keep values ASCII-escaped and keys unique', () => {
  const marker = '"Enter a positive whole number or leave this field empty."';
  const start = localeSource.indexOf(marker);
  assert.ok(start > 0, 'expected escaped locale section');
  const lines = localeSource.slice(start).split('\n');
  let checked = 0;
  for (const rawLine of lines) {
    const line = rawLine.replace(/\r$/, '');
    const match = line.match(/^\s*"(?:[^"\\]|\\.)*": "(.*?)",?$/);
    if (!match) continue;
    checked += 1;
    assert.match(match[1], /^[\x00-\x7F]*$/, line);
  }
  assert.ok(checked > 100, 'expected escaped entries, got ' + checked);
  const keys = [...localeSource.matchAll(/^\s*"((?:[^"\\]|\\.)*)"\s*:/gm)].map((match) =>
    JSON.parse('"' + match[1] + '"'),
  );
  const seen = new Set();
  const duplicates = keys.filter((key) => {
    if (seen.has(key)) return true;
    seen.add(key);
    return false;
  });
  assert.deepEqual(duplicates, []);
});

test('large diffs render complete plain text and unverified previews block apply', () => {
  const source = read('web', 'changes.js');
  assert.match(source, /pre\.textContent = diffView\.text/);
  global.diffModel = require('../web/review.js').diffModel;
  const { diffPreviewIncomplete, diffViewState } = require('../web/changes.js');
  const lines = Array.from({ length: 3001 }, (_, index) => `+line ${index}`).join('\n');
  const complete = diffViewState({ diff_truncated: false }, { diff: lines });
  assert.equal(complete.plainText, true);
  assert.equal(complete.incomplete, false);
  assert.equal(complete.diff.truncated, true);
  assert.equal(complete.diff.rows.length, 3000);
  assert.equal(complete.text, lines);
  const blocked = diffViewState({ diff_truncated: true }, { diff: '+preview' });
  assert.equal(blocked.incomplete, true);
  assert.equal(blocked.plainText, false);
  assert.equal(diffPreviewIncomplete({ files: [{ diff_truncated: true }] }), true);
  assert.equal(diffPreviewIncomplete({ diff_truncated: false, files: [] }), false);
});
