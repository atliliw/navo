const assert = require('node:assert/strict');
const test = require('node:test');
const { buildThreadIndex, sidebarGroups } = require('../web/threads.js');

function turn(id, parent_id = null, workspace = 'project', status = 'completed') {
  return { id, parent_id, workspace, task: id, status };
}

test('every turn resolves to the same conversation in send order', () => {
  // The last updated run need not be the last submitted message.
  const rows = [turn('middle', 'root'), turn('tail', 'middle'), turn('root')];
  const { threads, byTurn } = buildThreadIndex(rows);
  assert.equal(threads.length, 1);
  assert.deepEqual(
    threads[0].map((row) => row.id),
    ['root', 'middle', 'tail'],
  );
  for (const row of rows) assert.equal(byTurn.get(row.id), threads[0]);
});

test('missing and cross-project parents cannot merge unrelated conversations', () => {
  const { threads, byTurn } = buildThreadIndex([
    turn('other', 'root', 'second'),
    turn('orphan', 'missing'),
    turn('root'),
  ]);
  assert.equal(threads.length, 3);
  assert.equal(byTurn.get('missing'), undefined);
  assert.notEqual(byTurn.get('root'), byTurn.get('other'));
});

test('searching a follow-up opens the latest reply under the original title', () => {
  const { threads } = buildThreadIndex([
    turn('queued', 'Check tests', 'project', 'queued'),
    turn('Check tests', 'Read files', 'project', 'running'),
    turn('Read files'),
    turn('Separate chat'),
  ]);
  const { projects, recent } = sidebarGroups(threads, ['project'], 'check', new Set(), new Set());
  const matches = projects.get('project');
  assert.equal(matches.length, 1);
  assert.equal(matches[0].id, 'queued');
  assert.equal(matches[0].task, 'Read files');
  assert.equal(matches[0].status, 'running');
  assert.equal(recent.length, 0);
});

test('pinned, archived and removed-project conversations appear exactly once', () => {
  const { threads } = buildThreadIndex([
    turn('new'),
    turn('pinned response', 'pinned'),
    turn('archived response', 'archived'),
    turn('removed', null, 'previous'),
    turn('pinned'),
    turn('archived'),
    turn('old'),
  ]);
  const { projects, recent, hidden } = sidebarGroups(
    threads,
    ['project'],
    '',
    new Set(['pinned']),
    new Set(['archived']),
  );
  assert.deepEqual(
    projects.get('project').map((entry) => entry.root),
    ['pinned', 'new', 'old'],
  );
  assert.deepEqual(
    recent.map((entry) => entry.id),
    ['removed'],
  );
  assert.deepEqual(
    hidden.map((entry) => entry.id),
    ['archived response'],
  );
});

test('a repaired local test remains searchable by case, file and original command', () => {
  const root = {
    ...turn('check'),
    created_at_ms: 123456789,
    delivery: { check_only: true, suite: 'python' },
    task: 'python -m unittest discover -v',
    last_check: { diagnostic: { case: 'test_fee (Shipping.test_fee)', location: 'fees.py:8' } },
  };
  const { threads } = buildThreadIndex([turn('repair', root.id), root]);
  for (const query of ['shipping', 'fees.py', 'unittest']) {
    const { projects } = sidebarGroups(threads, ['project'], query, new Set(), new Set());
    const [entry] = projects.get('project');
    assert.equal(entry.id, 'repair');
    assert.match(entry.task, /^\d\d:\d\d:\d\d · test_fee$/);
    assert.equal(entry.originalTask, root.task);
  }
});

test('a long conversation is indexed iteratively without duplicating turns', () => {
  const count = 20_000;
  const rows = Array.from({ length: count }, (_, i) =>
    turn(String(i), i === 0 ? null : String(i - 1)),
  );
  const { threads, byTurn } = buildThreadIndex(rows.reverse());
  assert.equal(threads.length, 1);
  assert.equal(threads[0].length, count);
  assert.equal(byTurn.size, count);
  assert.equal(byTurn.get('0'), byTurn.get(String(count - 1)));
  const { projects } = sidebarGroups(threads, ['project'], '10001', new Set(), new Set());
  assert.deepEqual(
    projects.get('project').map((item) => item.id),
    [String(count - 1)],
  );
});
