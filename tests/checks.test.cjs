const assert = require('node:assert/strict');
const test = require('node:test');
const { verificationSummary, recentBaseline, deliveryStats } = require('../web/checks.js');

test('verification totals include local failures and never count queued checks as passes', () => {
  const delivery = { check_only: true };
  const rows = [
    { delivery, status: 'failed' },
    { delivery, status: 'failed' },
    { delivery, status: 'completed' },
    { delivery: { check_only: false }, status: 'queued' },
  ];
  assert.deepEqual(Object.fromEntries(deliveryStats(rows)), {
    'Local checks': 3,
    'Agent checks': 1,
    Passed: 1,
    'Not verified': 2,
  });
});

test('retest keeps the newest protected check in this project and runner', () => {
  const first = {
    id: 'first',
    workspace: 'shop',
    status: 'failed',
    delivery: { suite: 'node' },
    last_check: { original: { files: 1 } },
  };
  const verified = { ...first, id: 'fixed', status: 'completed' };
  const rows = [
    { ...first, workspace: 'other' },
    { ...first, delivery: { suite: 'cargo' } },
    { ...first, status: 'running' },
    { ...first, last_check: null },
    { ...first, last_check: { original: { files: 0 } } },
    verified,
    first,
  ];
  assert.equal(recentBaseline(rows, 'shop', 'node'), verified);
  assert.equal(recentBaseline([first], 'shop', 'node'), first);
  assert.equal(recentBaseline(rows, 'shop', 'python'), undefined);
});

test('summary preserves both outcomes without exposing free text', () => {
  const run = {
    task: 'private task',
    workspace: 'private path',
    output: 'private agent response',
    delivery: { suite: 'node' },
    status: 'failed',
    events: [
      { type: 'test_baseline', files: 1, digest: 'a'.repeat(64) },
      {
        type: 'delivery',
        phase: 'tested',
        attempt: 1,
        report: { passed: true, tests: 3, log: 'private log' },
      },
      {
        type: 'delivery',
        phase: 'replayed',
        attempt: 1,
        report: {
          passed: false,
          tests: 2,
          original: { replay: true, paths: ['private test'] },
          diagnostic: { case: 'private case', failed: 1, actual: 'private data' },
        },
      },
    ],
  };
  const text = verificationSummary(run, (s) => s);
  assert.match(text, /Not verified/);
  assert.match(text, /Current tests · 3 passed/);
  assert.match(text, /Original tests · 2 passed · 1 failed/);
  assert.match(text, /SHA-256 a{64}/);
  assert.doesNotMatch(text, /private/);
});

test('legacy results and local checks never certify an agent delivery', () => {
  const run = { delivery: { suite: 'node' }, status: 'completed', events: [] };
  assert.match(
    verificationSummary(run, (s) => s),
    /No original test fingerprint/,
  );
  run.delivery.check_only = true;
  run.events.push({ type: 'test_baseline', files: 1, digest: 'a'.repeat(64) });
  assert.doesNotMatch(
    verificationSummary(run, (s) => s),
    /Verified/,
  );
});
