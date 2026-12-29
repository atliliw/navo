const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  policyProfileIssue,
  diagnoseProfileIssue,
  policyIssueText,
  claudeDiagnoseCandidate,
  policyModel,
  policySavePayload,
  selectLeadFromPolicy,
  repairTargetId,
  diagnoseTarget,
  policyDefaultFields,
} = require('../web/policy.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const profiles = [
  { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
  { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
  { id: 'helper', name: 'Helper', engine: 'codex', enabled: true },
  { id: 'off', name: 'Off', engine: 'claude', enabled: false },
];
const tools = { claude: true, codex: true, node: true };

test('project policy reports missing, disabled and CLI-missing roles', () => {
  assert.equal(policyProfileIssue('', profiles, tools), 'missing');
  assert.equal(policyProfileIssue('gone', profiles, tools), 'missing');
  assert.equal(policyProfileIssue('off', profiles, tools), 'disabled');
  assert.equal(policyProfileIssue('codex', profiles, { codex: false }), 'cli_missing');
  assert.equal(policyProfileIssue('claude', profiles, tools), '');
  for (const issue of ['missing', 'disabled', 'cli_missing'])
    assert.ok(policyIssueText(issue).length > 10);

  const model = policyModel(
    {
      version: 1,
      revision: 4,
      implementer_id: 'off',
      diagnostician_id: 'codex',
      repair_target: 'helper',
      suggest_on_failure: true,
    },
    profiles,
    { ...tools, codex: false },
  );
  assert.equal(model.revision, 4);
  assert.equal(model.implementer.issue, 'disabled');
  assert.equal(model.diagnostician.issue, 'cli_missing');
  assert.equal(model.repairTargetName, 'Helper');
  assert.equal(model.suggestOnFailure, true);
  assert.deepEqual(
    model.issues.map((issue) => issue.role),
    ['implementer', 'diagnostician', 'repair_target'],
  );
  assert.equal(policyModel(null, profiles, tools), null);
  const realCodex = policyModel(
    {
      version: 1,
      revision: 1,
      implementer_id: 'claude',
      diagnostician_id: 'codex',
      repair_target: 'original',
      suggest_on_failure: true,
    },
    profiles,
    tools,
  );
  assert.equal(realCodex.diagnostician.issue, 'read_only_unavailable');
  assert.deepEqual(
    realCodex.issues.map((issue) => issue.role),
    ['diagnostician'],
  );
  const mockCodex = policyModel(
    {
      version: 1,
      revision: 1,
      implementer_id: 'claude',
      diagnostician_id: 'codex',
      repair_target: 'original',
      suggest_on_failure: true,
    },
    profiles,
    tools,
    { mock: true },
  );
  assert.equal(mockCodex.diagnostician.issue, '');
  assert.equal(mockCodex.issues.length, 0);
});

test('save payload starts new policies at revision 0 and preserves explicit fields', () => {
  assert.deepEqual(
    policySavePayload(null, {
      implementer_id: 'claude',
      diagnostician_id: 'codex',
      repair_target: 'original',
      suggest_on_failure: false,
    }),
    {
      version: 1,
      revision: 0,
      implementer_id: 'claude',
      diagnostician_id: 'codex',
      repair_target: 'original',
      suggest_on_failure: false,
    },
  );
  const updated = policySavePayload(
    { revision: 7, implementer_id: 'claude' },
    { implementer_id: 'codex', diagnostician_id: 'claude' },
  );
  assert.equal(updated.revision, 7);
  assert.equal(updated.repair_target, 'original');
  assert.equal(updated.suggest_on_failure, false);
});

test('lead selection follows manual, workflow, project default, then global default', () => {
  const policy = { implementer_id: 'codex', diagnostician_id: 'claude' };
  const workflow = { lead: 'helper' };
  assert.deepEqual(
    selectLeadFromPolicy({
      manualId: 'claude',
      workflow,
      policy,
      profiles,
      tools,
      fallbackId: 'codex',
    }),
    { id: 'claude', source: 'manual' },
  );
  assert.deepEqual(
    selectLeadFromPolicy({
      manualId: 'off',
      workflow,
      policy,
      profiles,
      tools,
      fallbackId: 'codex',
    }),
    { id: 'helper', source: 'workflow' },
  );
  assert.deepEqual(
    selectLeadFromPolicy({
      manualId: '',
      workflow: { lead: 'gone' },
      policy,
      profiles,
      tools,
      fallbackId: 'claude',
    }),
    { id: 'codex', source: 'policy' },
  );
  assert.deepEqual(
    selectLeadFromPolicy({
      manualId: '',
      workflow: null,
      policy: { implementer_id: 'off' },
      profiles,
      tools,
      fallbackId: 'claude',
    }),
    { id: 'claude', source: 'global' },
  );
  assert.equal(
    selectLeadFromPolicy({
      manualId: '',
      workflow: null,
      policy: null,
      profiles,
      tools,
      fallbackId: 'claude',
    }).source,
    'global',
  );
});

test('repair target defaults to the original implementer and rejects unusable targets', () => {
  const diagnosis = { implementer_id: 'claude', candidate_id: 'cand-1' };
  assert.deepEqual(repairTargetId(diagnosis, { repair_target: 'original' }, profiles, tools), {
    id: 'claude',
    issue: '',
    source: 'original',
  });
  assert.deepEqual(repairTargetId(diagnosis, { repair_target: 'codex' }, profiles, tools), {
    id: 'codex',
    issue: '',
    source: 'policy',
  });
  assert.equal(
    repairTargetId(diagnosis, { repair_target: 'off' }, profiles, tools).issue,
    'disabled',
  );
  assert.equal(repairTargetId({}, { repair_target: 'original' }, profiles, tools).id, '');
});

test('diagnosis target comes from the policy or an enabled agent in mock and real modes', () => {
  const run = { lead_id: 'claude' };
  const fromPolicy = diagnoseTarget(
    { diagnostician_id: 'codex', suggest_on_failure: true },
    run,
    profiles,
    tools,
    { mock: true },
  );
  assert.equal(fromPolicy.id, 'codex');
  assert.equal(fromPolicy.fromPolicy, true);
  assert.equal(fromPolicy.suggest, true);
  assert.equal(fromPolicy.readOnlyUnavailable, false);
  const realPolicy = diagnoseTarget(
    { diagnostician_id: 'codex', suggest_on_failure: true },
    run,
    profiles,
    tools,
  );
  // An explicit policy is never silently switched in real mode.
  assert.equal(realPolicy.id, 'codex');
  assert.equal(realPolicy.issue, '');
  assert.equal(realPolicy.diagnoseIssue, 'read_only_unavailable');
  assert.equal(realPolicy.readOnlyUnavailable, true);
  const unavailable = diagnoseTarget(
    { diagnostician_id: 'off', suggest_on_failure: false },
    run,
    profiles,
    tools,
  );
  assert.equal(unavailable.issue, 'disabled');
  // Mock mode keeps its previous choices: another enabled agent, preferably
  // of a different engine, never a hard-coded provider name.
  assert.equal(
    diagnoseTarget(null, { lead_id: 'claude' }, profiles, tools, { mock: true }).id,
    'codex',
  );
  assert.equal(
    diagnoseTarget(null, { lead_id: 'codex' }, profiles, tools, { mock: true }).id,
    'claude',
  );
  // Real desktop diagnosis suggests Claude Code, even the same implementer.
  const sameImplementer = diagnoseTarget(null, { lead_id: 'claude' }, profiles, tools);
  assert.equal(sameImplementer.id, 'claude');
  assert.equal(sameImplementer.issue, '');
  assert.equal(diagnoseTarget(null, { lead_id: 'codex' }, profiles, tools).id, 'claude');
  assert.equal(diagnoseTarget(null, {}, [], {}), null);
  const defaults = policyDefaultFields(profiles, tools);
  assert.equal(defaults.implementer_id, 'claude');
  assert.equal(defaults.diagnostician_id, 'claude');
  assert.equal(defaults.repair_target, 'original');
  const mockDefaults = policyDefaultFields(profiles, tools, { mock: true });
  assert.equal(mockDefaults.implementer_id, 'claude');
  assert.equal(mockDefaults.diagnostician_id, 'codex');
  assert.equal(diagnoseProfileIssue('codex', profiles, tools, { mock: true }), '');
  assert.equal(diagnoseProfileIssue('codex', profiles, tools), 'read_only_unavailable');
  assert.equal(claudeDiagnoseCandidate(profiles, tools, 'claude').id, 'claude');
  assert.equal(policyIssueText('read_only_unavailable').includes('Claude Code'), true);
});

test('project policy UI, assets and locale wiring are present', () => {
  const html = read('web', 'index.html');
  for (const id of ['policyBar', 'policyDialog', 'handoffDialog', 'policyForm', 'handoffBody'])
    assert.match(html, new RegExp('id="' + id + '"'), id);
  const assets = read('src', 'app', 'assets.rs');
  for (const file of ['policy.js', 'handoff.js', 'usage.js', 'handoff.css'])
    assert.ok(assets.includes('web/' + file), file);
  assert.ok(assets.indexOf('web/delivery.js') < assets.indexOf('web/policy.js'));
  assert.ok(assets.indexOf('web/policy.js') < assets.indexOf('web/handoff.js'));
  assert.ok(assets.indexOf('web/handoff.js') < assets.indexOf('web/usage.js'));
  const locale = JSON.parse(read('web', 'locales', 'zh-CN.json'));
  for (const key of [
    'Project default team',
    'Save as project default',
    'Handoff preview',
    'Save project default',
    'Recipient',
    'Text Navo will send',
    'Optional references',
    'I reviewed this exact prompt and confirm sending to {name}.',
    'Diagnosis ready',
    'Usage by call',
    'Usage by task',
    'Example: {implementer} implements · {diagnostician} diagnoses',
    'Optional example only. Review the fields and save to use it.',
    'Read-only diagnosis unavailable',
    'Read-only diagnosis is unavailable for this agent in desktop mode. Choose a Claude Code agent.',
    'Diagnosis has no tools or file access and receives only the inline handoff text. On the desktop, only Claude Code can be enforced tool-free; choose a Claude Code diagnostician.',
    'Use {name} for diagnosis',
  ]) {
    assert.equal(typeof locale[key], 'string', key);
    assert.notEqual(locale[key], key, key);
  }
  for (const key of [
    'I reviewed this exact prompt and confirm sending to {name}.',
    'Send to {name}',
    'Preview expires in {seconds} s',
    '{name} implements',
    'failure can ask {name} to diagnose',
    'Return to {name} to repair',
    'Ask {name} to diagnose',
    'Project · {path}',
    'Prepared text: {n} bytes',
  ])
    assert.match(locale[key], /\{\w+\}/, key);
});
