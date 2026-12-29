const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  isApiProfile,
  profileEngineName,
  apiProfileIssue,
  apiModelValidation,
  apiDestination,
  profileProviderKey,
  profilesCanPair,
  sameModelReview,
  connectionRevisionsFor,
  apiFilesPayload,
  apiFilesKey,
  apiFilesIssue,
  apiSessionExtras,
  handoffPreviewBody,
  handoffPreviewApiPaths,
  apiProtocolLabel,
} = require('../web/api.js');
const { previewModel, handoffCanDiagnose, handoffClaudeCandidate } = require('../web/handoff.js');
const policy = require('../web/policy.js');
const review = require('../web/review.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}
const zhCN = JSON.parse(read('web', 'locales', 'zh-CN.json'));

const connections = [
  {
    id: 'company',
    name: 'Company gateway',
    base_url: 'https://gateway.example/team/v1',
    endpoint: 'https://gateway.example/team/v1/chat/completions',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
    enabled: true,
    stream: true,
    has_key: true,
    revision: 7,
  },
  {
    id: 'local',
    name: 'Local model',
    base_url: 'http://127.0.0.1:11434',
    endpoint: 'http://127.0.0.1:11434/v1/messages',
    protocol: 'anthropic_messages',
    auth_mode: 'none',
    enabled: true,
    stream: false,
    has_key: false,
    revision: 2,
  },
  {
    id: 'disabled',
    name: 'Off gateway',
    base_url: 'https://off.example/v1',
    endpoint: 'https://off.example/v1/responses',
    protocol: 'openai_responses',
    auth_mode: 'bearer',
    enabled: false,
    stream: true,
    has_key: true,
    revision: 1,
  },
  {
    id: 'nokey',
    name: 'Missing key',
    base_url: 'https://nokey.example/v1',
    endpoint: 'https://nokey.example/v1/responses',
    protocol: 'openai_responses',
    auth_mode: 'bearer',
    enabled: true,
    stream: true,
    has_key: false,
    revision: 1,
  },
];
const writer = {
  id: 'writer',
  name: 'Writer',
  engine: 'api',
  model: 'gpt-test',
  instructions: 'Fix the code.',
  enabled: true,
  connection_id: 'company',
  allow_edits: true,
};
const reviewer = {
  id: 'reviewer',
  name: 'Reviewer',
  engine: 'api',
  model: 'gpt-test',
  instructions: 'Review the patch.',
  enabled: true,
  connection_id: 'company',
  allow_edits: false,
};
const claude = { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true };
const codex = { id: 'codex', name: 'Codex', engine: 'codex', enabled: true };

test('engine names never fall back to another provider', () => {
  assert.equal(profileEngineName('claude'), 'Claude Code');
  assert.equal(profileEngineName('codex'), 'Codex');
  assert.equal(profileEngineName('api'), 'Custom API');
  assert.equal(profileEngineName('custom-runtime'), 'custom-runtime');
  assert.equal(profileEngineName(''), '');
  assert.equal(isApiProfile(writer), true);
  assert.equal(isApiProfile(claude), false);
  assert.equal(isApiProfile(null), false);
  assert.equal(apiModelValidation(''), 'Enter a model ID.');
  assert.equal(apiModelValidation('gpt-test'), '');
});

test('API profiles validate model, connection, key and endpoint', () => {
  assert.equal(apiProfileIssue(writer, connections), '');
  assert.equal(apiProfileIssue({ ...writer, enabled: false }, connections), 'disabled');
  assert.equal(apiProfileIssue({ ...writer, model: ' ' }, connections), 'model_missing');
  assert.equal(
    apiProfileIssue({ ...writer, connection_id: '' }, connections),
    'connection_missing',
  );
  assert.equal(
    apiProfileIssue({ ...writer, connection_id: 'gone' }, connections),
    'connection_missing',
  );
  assert.equal(
    apiProfileIssue({ ...writer, connection_id: 'disabled' }, connections),
    'connection_disabled',
  );
  assert.equal(
    apiProfileIssue({ ...writer, connection_id: 'nokey' }, connections),
    'connection_no_key',
  );
  assert.equal(
    apiProfileIssue({ ...writer, connection_id: 'local', allow_edits: false }, connections),
    '',
  );
  const dest = apiDestination(writer, connections);
  assert.equal(dest.connection.name, 'Company gateway');
  assert.equal(dest.endpoint, 'https://gateway.example/team/v1/chat/completions');
  assert.equal(dest.model, 'gpt-test');
  assert.equal(dest.protocol, 'openai_chat');
  assert.equal(dest.revision, 7);
  assert.equal(dest.allowEdits, true);
  assert.equal(apiProtocolLabel('anthropic_messages'), 'Anthropic Messages');
  for (const code of [
    'disabled',
    'model_missing',
    'connection_missing',
    'connection_invalid',
    'connection_disabled',
    'connection_no_key',
  ]) {
    const key = require('../web/api.js').apiProfileIssueMessage(code);
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});

test('roles may reuse a connection but never review the same profile', () => {
  assert.equal(profilesCanPair(writer, reviewer), true);
  assert.equal(profilesCanPair(writer, { ...writer }), false);
  assert.equal(profilesCanPair(writer, claude), true);
  assert.equal(profilesCanPair(claude, codex), true);
  assert.equal(profilesCanPair(claude, { ...claude, id: 'claude-2' }), false);
  assert.equal(profileProviderKey(writer), 'api:company');
  assert.equal(profileProviderKey(claude), 'claude');
  assert.equal(sameModelReview(writer, reviewer, connections), true);
  assert.equal(sameModelReview(writer, { ...reviewer, model: 'other' }, connections), false);
  assert.equal(
    sameModelReview(writer, { ...reviewer, connection_id: 'local' }, connections),
    false,
  );
  assert.equal(sameModelReview(claude, codex, connections), false);
});

test('session requests pin connection revisions and approved files', () => {
  const revisions = connectionRevisionsFor([writer, reviewer, claude], connections);
  assert.deepEqual(revisions, { company: 7 });
  assert.deepEqual(
    apiSessionExtras({
      leadProfile: claude,
      reviewerProfile: codex,
      connections,
    }),
    {},
  );
  const chat = apiSessionExtras({
    leadProfile: writer,
    connections,
    suite: '',
    apiFiles: [{ path: 'src/a.js', sha256: 'a'.repeat(64), content: 'x' }],
  });
  assert.deepEqual(chat, { connection_revisions: { company: 7 } });
  assert.equal(Object.hasOwn(chat, 'api_files'), false);
  const verified = apiSessionExtras({
    leadProfile: writer,
    reviewerProfile: reviewer,
    connections,
    suite: 'node',
    apiFiles: [{ path: 'src/a.js', sha256: 'a'.repeat(64), content: 'x' }],
  });
  assert.deepEqual(verified, {
    connection_revisions: { company: 7 },
    api_files: [{ path: 'src/a.js', sha256: 'a'.repeat(64) }],
  });
  const readOnly = apiSessionExtras({
    leadProfile: reviewer,
    connections,
    suite: 'node',
    apiFiles: [{ path: 'src/a.js', sha256: 'a'.repeat(64) }],
  });
  assert.deepEqual(readOnly, { connection_revisions: { company: 7 } });
  const reviewerOnly = apiSessionExtras({
    leadProfile: claude,
    reviewerProfile: reviewer,
    connections,
    suite: 'node',
  });
  assert.deepEqual(reviewerOnly, { connection_revisions: { company: 7 } });
});

test('approved API files must match the previewed selection', () => {
  const key = apiFilesKey('C:/shop', ['src/b.js', 'src/a.js', 'src/a.js']);
  assert.equal(key, apiFilesKey('C:/shop', ['src/a.js', 'src/b.js']));
  const state = {
    workspace: 'C:/shop',
    paths: ['src/a.js', 'src/b.js'],
    previews: [{ path: 'src/a.js', sha256: 'a'.repeat(64), content: 'export {};' }],
    previewKey: key,
  };
  assert.equal(apiFilesIssue(writer, state), '');
  assert.equal(apiFilesIssue(writer, { ...state, paths: ['src/a.js'] }), 'api_files_preview');
  assert.equal(apiFilesIssue(writer, { ...state, paths: [] }), 'api_files_none');
  assert.equal(apiFilesIssue(writer, { ...state, previews: [] }), 'api_files_preview');
  assert.equal(apiFilesIssue(reviewer, state), 'api_read_only_verified');
  assert.deepEqual(
    apiFilesPayload([{ path: 'src/a.js', sha256: 'x', content: 'secret' }, { path: '' }]),
    [{ path: 'src/a.js', sha256: 'x' }],
  );
  for (const code of ['api_read_only_verified', 'api_files_none', 'api_files_preview']) {
    const keyName = require('../web/api.js').apiFilesIssueMessage(code);
    assert.equal(typeof zhCN[keyName], 'string', keyName);
    assert.notEqual(zhCN[keyName], keyName, keyName);
  }
});

test('handoff previews send api_paths only for approved API repairs', () => {
  const body = handoffPreviewBody({
    runId: 'run-1',
    purpose: 'repair',
    profileId: 'writer',
    references: [{ id: 'ref-1', part: 2 }],
    apiPaths: ['src/a.js', 'src/b.js', 'src/a.js'],
  });
  assert.deepEqual(body, {
    purpose: 'repair',
    references: [{ id: 'ref-1', part: 2 }],
    profile_id: 'writer',
    api_paths: ['src/a.js', 'src/b.js'],
  });
  assert.equal(
    Object.hasOwn(
      handoffPreviewBody({ purpose: 'diagnose', profileId: 'reviewer', apiPaths: ['src/a.js'] }),
      'api_paths',
    ),
    false,
  );
  assert.equal(Object.hasOwn(handoffPreviewBody({ purpose: 'diagnose' }), 'profile_id'), false);
  assert.deepEqual(handoffPreviewApiPaths(writer, 'repair', ['src/a.js', 'src/a.js']), [
    'src/a.js',
  ]);
  assert.deepEqual(handoffPreviewApiPaths(reviewer, 'repair', ['src/a.js']), []);
  assert.deepEqual(handoffPreviewApiPaths(writer, 'diagnose', ['src/a.js']), []);
  const preview = previewModel(
    {
      preview_id: 'p1',
      expires_at_ms: 5000,
      profile_id: 'writer',
      purpose: 'repair',
      prompt: 'Exact prompt',
      endpoint: 'https://gateway.example/team/v1/chat/completions',
      model: 'gpt-test',
      protocol: 'openai_chat',
      connection_revision: 7,
    },
    1000,
  );
  assert.equal(preview.endpoint, 'https://gateway.example/team/v1/chat/completions');
  assert.equal(preview.model, 'gpt-test');
  assert.equal(preview.protocol, 'openai_chat');
  assert.equal(preview.connection_revision, 7);
  assert.equal(preview.canConfirm, true);
});

test('custom API profiles are supported for read-only diagnosis and review', () => {
  assert.equal(handoffCanDiagnose(writer, {}, {}), true);
  assert.equal(handoffCanDiagnose(claude, {}, {}), true);
  assert.equal(handoffCanDiagnose(codex, {}, {}), false);
  assert.equal(handoffCanDiagnose(codex, {}, { mock: true }), true);
  const candidate = handoffClaudeCandidate([claude, codex, writer], {}, { lead_id: 'claude' });
  assert.equal(candidate.id, 'writer');
  const apiPolicy = {
    version: 1,
    revision: 1,
    implementer_id: 'writer',
    diagnostician_id: 'reviewer',
    repair_target: 'original',
    suggest_on_failure: true,
  };
  const tools = { claude: true, codex: true, node: true };
  const model = policy.policyModel(apiPolicy, [writer, reviewer, claude], tools, { connections });
  assert.equal(model.implementer.issue, '');
  assert.equal(model.diagnostician.issue, '');
  assert.equal(
    policy.diagnoseProfileIssue('reviewer', [writer, reviewer], tools, { connections }),
    '',
  );
  assert.equal(
    policy.diagnoseTarget(apiPolicy, { lead_id: 'writer' }, [writer, reviewer], tools, {
      connections,
    }).id,
    'reviewer',
  );
  const defaults = policy.policyDefaultFields([writer, reviewer, claude], tools, { connections });
  assert.equal(defaults.implementer_id, 'writer');
  assert.equal(defaults.diagnostician_id, 'reviewer');
  assert.ok(policy.policyIssueText('model_missing').length > 10);
  assert.ok(policy.policyIssueText('connection_disabled').includes('Connections'));
  const outcome = review.deliveryOutcome({
    status: 'failed',
    lead_engine: 'api',
    delivery: { suite: 'node', repairs: 0, check_only: false },
    events: [],
  });
  assert.equal(outcome.title, 'Agent request failed');
  const usage = review.usageModel({
    calls: [
      {
        call_id: 'c1',
        phase: 'implement',
        model: 'gpt-test',
        endpoint: 'https://gateway.example/team/v1/chat/completions',
        input_tokens: 5,
        output_tokens: 3,
        missing_usage: false,
      },
    ],
  });
  assert.equal(usage.calls[0].model, 'gpt-test');
  assert.equal(usage.calls[0].endpoint, 'https://gateway.example/team/v1/chat/completions');
});

test('ordinary chat outcome depends on the lead engine, not an API reviewer', () => {
  const failedApi = review.deliveryOutcome({
    status: 'failed',
    lead_engine: 'api',
    events: [],
  });
  assert.equal(failedApi.kind, 'cli_failed');
  assert.equal(failedApi.title, 'Agent request failed');
  const cliWithApiReviewer = review.deliveryOutcome({
    status: 'completed',
    lead_engine: 'claude',
    reviewer_engine: 'api',
    events: [],
  });
  assert.equal(cliWithApiReviewer.kind, 'ordinary');
  assert.equal(
    cliWithApiReviewer.detail,
    'Ordinary chat works directly in the project folder and can change files.',
  );
  const assignmentForm = review.deliveryOutcome({
    status: 'completed',
    assignment: { lead: { engine: 'claude' }, reviewer: { engine: 'api' } },
    events: [],
  });
  assert.equal(assignmentForm.kind, 'ordinary');
  assert.equal(
    assignmentForm.detail,
    'Ordinary chat works directly in the project folder and can change files.',
  );
});

test('API UI, assets and localizations cover the new workflow', () => {
  const html = read('web', 'index.html');
  for (const id of ['connectionDialog', 'apiFiles', 'apiNotice']) {
    assert.match(html, new RegExp('id="' + id + '"'), id);
  }
  const assets = read('src', 'app', 'assets.rs');
  for (const file of [
    'web/connections.js',
    'web/api.js',
    'web/api-files.js',
    'web/api-agent.js',
    'web/connection-ui.js',
    'web/connections.css',
  ]) {
    assert.ok(assets.includes(file), file);
  }
  const app = read('web', 'app.js');
  assert.ok(app.includes('apiSessionExtras'));
  assert.ok(app.includes('apiFilesSendConfirmation'));
  assert.ok(app.includes('apiConsentModel'));
  assert.ok(!app.includes("(a === 'claude' ? 'Claude Code' : 'Codex')"));
  const editor = read('web', 'editor.js');
  assert.ok(editor.includes('buildApiAgentSection'));
  assert.ok(editor.includes("t('Custom API')"));
  assert.ok(editor.includes('profilesCanPair'));
  const preflight = read('web', 'preflight.js');
  assert.ok(preflight.includes('apiFilesIssueText'));
  assert.ok(preflight.includes('renderApiFilesPanel'));
  assert.ok(preflight.includes('apiDestination'));
  const delivery = read('web', 'delivery.js');
  assert.ok(delivery.includes('deliveryProfileUnavailable'));
  assert.ok(delivery.includes('isApiProfile'));
  const handoff = read('web', 'handoff.js');
  assert.ok(handoff.includes('handoffPreviewBody'));
  assert.ok(handoff.includes('loadHandoffCandidateFiles'));
  assert.ok(handoff.includes('renderHandoffDestination'));
  const manager = read('web', 'manager.js');
  assert.ok(manager.includes('connections: ['));
  assert.ok(manager.includes('apiProfileRoute'));
  const apiFiles = read('web', 'api-files.js');
  assert.ok(apiFiles.includes("api('api-files'"));
  assert.ok(apiFiles.includes('sessionStorage') === false);
  assert.ok(apiFiles.includes('localStorage') === false);
  const connectionsSource = read('web', 'connection-ui.js');
  assert.ok(!connectionsSource.includes('localStorage'));
  for (const key of [
    'Same connection and model: not an independent model check.',
    'A workflow cannot use the same agent twice.',
    'Approved candidate files only',
    'Connection revision',
    'Custom API request',
    'Read-only API agent',
    'Preview payload',
    'Agent type',
    'Generate candidate edits',
    'Custom API agents work with a company gateway, your own model service or a local model without Claude Code or Codex installed.',
  ]) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});
