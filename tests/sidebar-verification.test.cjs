const assert = require('node:assert/strict');
const test = require('node:test');
const { buildThreadIndex, sidebarGroups } = require('../web/threads.js');

test('sidebar keeps scoped verification', () => {
  // The latest completed turn supplies sidebar status and scoped verification metadata.
  const root = {
    id: 'root',
    parent_id: null,
    workspace: 'project',
    task: 'Run targeted checks',
    status: 'completed',
    delivery: { suite: 'node', check_only: false },
  };
  const targeted = {
    id: 'targeted',
    parent_id: 'root',
    workspace: 'project',
    task: 'Run targeted checks',
    status: 'completed',
    delivery: { suite: 'node', check_only: false },
    verification_mode: 'targeted',
    plan_status: 'approved',
    plan_revision: 3,
  };

  const { threads } = buildThreadIndex([root, targeted]);
  const { projects } = sidebarGroups(threads, ['project'], '', new Set(), new Set());
  const [entry] = projects.get('project');

  assert.equal(entry.id, 'targeted');
  assert.equal(entry.verification_mode, 'targeted');
  assert.equal(entry.plan_status, 'approved');
  assert.equal(entry.plan_revision, 3);
});
