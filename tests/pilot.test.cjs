const test = require('node:test');
const assert = require('node:assert/strict');
const { trialSummary } = require('../web/pilot.js');
const { summarize } = require('../scripts/pilot-report.cjs');
const session = {
  id: '12345678-0000-4000-8080-123456789012',
  at: 100000,
  outcome: 'independent',
  issue: 'none',
};
const day = 86400000;
const local = {
  task: 'secret',
  workspace: 'private',
  delivery: { check_only: true, suite: 'node' },
  status: 'failed',
  created_at_ms: session.at + 1000,
  updated_at_ms: session.at + 1200,
  last_check: { tests: 0, diagnostic: { case: 'private test', failed: 1 } },
};
test('trial only counts a local assertion result after opt-in', () => {
  const noise = [
    { ...local, created_at_ms: session.at - 1 },
    { ...local, delivery: { check_only: false } },
    { ...local, phase: 'blocked' },
    { ...local, last_check: { tests: 0 } },
    { ...local, last_check: null },
    { ...local, status: 'queued' },
  ];
  assert.equal(trialSummary(session, noise, session.at + 3000).first_seconds, null);
  const report = trialSummary(session, [local, ...noise], session.at + 3000);
  assert.deepEqual(report, {
    participant: session.id,
    first_seconds: 2,
    return_check: 'pending',
    format: 'navo-pilot-1',
    issue: 'none',
    outcome: 'independent',
  });
  assert.doesNotMatch(JSON.stringify(report), /secret|private/);
});
test('repeat checks require a new run 24 to 168 hours after the first result', () => {
  const runAt = (delta) => ({
    ...local,
    created_at_ms: local.updated_at_ms + delta,
    updated_at_ms: local.updated_at_ms + delta,
  });
  for (const [delta, expected] of [
    [day - 1, 'not_returned'],
    [day, 'returned'],
    [7 * day, 'returned'],
    [7 * day + 1, 'not_returned'],
  ]) {
    assert.equal(
      trialSummary(session, [runAt(delta), local], local.updated_at_ms + 8 * day).return_check,
      expected,
    );
  }
});
test('the follow-up cannot count as another participant or erase a blocked first attempt', () => {
  const stuck = trialSummary({ ...session, outcome: 'blocked', issue: 'setup' }, [], session.at);
  const retry = { ...trialSummary(session, [local], session.at + 3000), return_check: 'returned' };
  for (const reports of [
    [stuck, retry],
    [retry, stuck],
  ]) {
    const stats = summarize([...reports, null, { ...retry, first_seconds: -1 }]);
    assert.equal(stats.participants, 1);
    assert.equal(stats.returned, 1);
    assert.equal(stats.independent, 0);
    assert.equal(stats.blocked, 1);
    assert.equal(stats.issues.setup, 1);
    assert.equal(stats.invalid, 2);
  }
});
