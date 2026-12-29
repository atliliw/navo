const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  CONNECTION_PROTOCOLS,
  CONNECTION_AUTH_MODES,
  CONNECTION_TEST_GUIDANCE,
  isLoopbackHostname,
  parseConnectionUrl,
  connectionEndpoint,
  connectionRebindRequired,
  connectionDraftValidation,
  connectionSavePayload,
  connectionTestPayload,
  connectionModelValidation,
  connectionTestCategory,
  connectionTestModel,
  connectionAffected,
  connectionModels,
} = require('../web/connections.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}
const zhCN = JSON.parse(read('web', 'locales', 'zh-CN.json'));

const baseDraft = {
  name: 'Team gateway',
  base_url: 'https://gateway.example/team/v1',
  protocol: 'openai_chat',
  auth_mode: 'bearer',
  api_key: 'sk-secret-1',
  enabled: true,
  stream: true,
};
const existing = {
  id: 'conn-1',
  name: 'Team gateway',
  base_url: 'https://gateway.example/team/v1',
  endpoint: 'https://gateway.example/team/v1/chat/completions',
  protocol: 'openai_chat',
  auth_mode: 'bearer',
  enabled: true,
  stream: true,
  has_key: true,
  revision: 4,
};

test('final request URLs cover protocols, prefixes and full endpoints', () => {
  assert.equal(
    connectionEndpoint('https://api.example', 'openai_chat').endpoint,
    'https://api.example/v1/chat/completions',
  );
  assert.equal(
    connectionEndpoint('https://api.example/', 'openai_responses').endpoint,
    'https://api.example/v1/responses',
  );
  assert.equal(
    connectionEndpoint('http://127.0.0.1:11434', 'anthropic_messages').endpoint,
    'http://127.0.0.1:11434/v1/messages',
  );
  assert.equal(
    connectionEndpoint('https://gateway.example/team/v1', 'openai_chat').endpoint,
    'https://gateway.example/team/v1/chat/completions',
  );
  assert.equal(
    connectionEndpoint('https://gateway.example/team', 'openai_responses').endpoint,
    'https://gateway.example/team/v1/responses',
  );
  assert.equal(
    connectionEndpoint('https://gateway.example/team/v1/messages', 'anthropic_messages').endpoint,
    'https://gateway.example/team/v1/messages',
  );
  const conflict = connectionEndpoint(
    'https://gateway.example/v1/chat/completions',
    'openai_responses',
  );
  assert.equal(conflict.endpoint, '');
  assert.equal(conflict.conflict, 'openai_chat');
  assert.ok(conflict.errorKey.length > 0);
  assert.equal(
    connectionEndpoint('https://gateway.example/v1/messages', 'openai_chat').conflict,
    'anthropic_messages',
  );
});

test('URL validation rejects unsafe addresses', () => {
  assert.equal(
    parseConnectionUrl('https://user:pass@example.com/v1').errorKey,
    'Remove the username or password from the URL.',
  );
  assert.equal(
    parseConnectionUrl('https://example.com/v1?key=1').errorKey,
    'Remove the query string from the URL.',
  );
  assert.equal(
    parseConnectionUrl('https://example.com/v1#x').errorKey,
    'Remove the fragment from the URL.',
  );
  assert.equal(
    parseConnectionUrl('ftp://example.com/v1').errorKey,
    'Only HTTP and HTTPS addresses are supported.',
  );
  assert.equal(
    parseConnectionUrl('http://example.com/v1').errorKey,
    'Use HTTPS, or HTTP only for a loopback address.',
  );
  assert.equal(parseConnectionUrl('').errorKey, 'Enter a base URL.');
  assert.equal(isLoopbackHostname('localhost'), true);
  assert.equal(isLoopbackHostname('127.0.0.1'), true);
  assert.equal(isLoopbackHostname('127.8.9.10'), true);
  assert.equal(isLoopbackHostname('[::1]'), true);
  assert.equal(isLoopbackHostname('example.com'), false);
  assert.equal(connectionEndpoint('http://localhost:8080', 'openai_chat').errorKey, '');
  assert.equal(
    connectionEndpoint('https://api.example', 'unknown').errorKey,
    'Choose a connection protocol.',
  );
  for (const [id, protocol] of Object.entries(CONNECTION_PROTOCOLS)) {
    assert.equal(typeof zhCN[protocol.label], 'string', id);
    assert.notEqual(zhCN[protocol.label], protocol.label, id);
  }
  for (const [id, auth] of Object.entries(CONNECTION_AUTH_MODES)) {
    assert.equal(typeof zhCN[auth.label], 'string', id);
    assert.notEqual(zhCN[auth.label], auth.label, id);
  }
});

test('connection validation enforces keys, loopback no-auth and re-binding', () => {
  const fresh = connectionDraftValidation(baseDraft, null);
  assert.equal(fresh.valid, true);
  assert.equal(fresh.endpoint, 'https://gateway.example/team/v1/chat/completions');
  assert.equal(
    connectionDraftValidation({ ...baseDraft, name: '' }, null).errors.name,
    'Enter a connection name.',
  );
  assert.equal(
    connectionDraftValidation({ ...baseDraft, api_key: '' }, null).errors.api_key,
    'Enter an API key.',
  );
  assert.equal(
    connectionDraftValidation({ ...baseDraft, auth_mode: 'none', api_key: '' }, null).errors
      .auth_mode,
    'No authentication is only allowed for a loopback address.',
  );
  assert.equal(
    connectionDraftValidation(
      { ...baseDraft, base_url: 'http://127.0.0.1:8080', auth_mode: 'none', api_key: '' },
      null,
    ).valid,
    true,
  );
  const unchanged = connectionDraftValidation({ ...baseDraft, api_key: '' }, existing);
  assert.equal(unchanged.valid, true);
  assert.equal(unchanged.rebind, false);
  const changedUrl = connectionDraftValidation(
    { ...baseDraft, base_url: 'https://other.example/v1', api_key: '' },
    existing,
  );
  assert.equal(changedUrl.rebind, true);
  assert.equal(
    changedUrl.errors.api_key,
    'Re-enter the API key because the address or protocol changed.',
  );
  assert.equal(
    connectionDraftValidation(
      { ...baseDraft, base_url: 'https://other.example/v1', api_key: 'sk-new' },
      existing,
    ).valid,
    true,
  );
  const changedProtocol = connectionDraftValidation(
    { ...baseDraft, protocol: 'anthropic_messages', api_key: '' },
    existing,
  );
  assert.equal(changedProtocol.rebind, true);
  assert.equal(
    connectionDraftValidation({ ...baseDraft, remove_key: true, api_key: 'sk-x' }, existing).errors
      .api_key,
    'Enter a new key or remove the stored key, not both.',
  );
  assert.equal(connectionRebindRequired(existing, { ...baseDraft, api_key: '' }), false);
});

test('save payload distinguishes unchanged, replaced and removed keys', () => {
  const keep = connectionSavePayload({ ...baseDraft, api_key: '' }, existing);
  assert.equal(keep.id, existing.id);
  assert.equal(keep.revision, 4);
  assert.equal(Object.hasOwn(keep, 'api_key'), false);
  const replace = connectionSavePayload({ ...baseDraft, api_key: 'sk-new' }, existing);
  assert.equal(replace.api_key, 'sk-new');
  const remove = connectionSavePayload({ ...baseDraft, api_key: '', remove_key: true }, existing);
  assert.equal(remove.api_key, '');
  const none = connectionSavePayload({ ...baseDraft, auth_mode: 'none', api_key: '' }, existing);
  assert.equal(none.api_key, '');
  const created = connectionSavePayload(baseDraft, null);
  assert.equal(Object.hasOwn(created, 'id'), false);
  assert.equal(Object.hasOwn(created, 'revision'), false);
  const tested = connectionTestPayload(baseDraft, null, '  gpt-4.1  ');
  assert.equal(tested.model, 'gpt-4.1');
  assert.equal(tested.api_key, 'sk-secret-1');
  assert.equal(connectionModelValidation(''), 'Enter a model ID to test this connection.');
  assert.equal(connectionModelValidation('a\u0001b'), 'Model ID contains control characters.');
  assert.equal(connectionModelValidation('valid-model'), '');
});

test('connection test results separate network, auth, model and features', () => {
  const success = connectionTestModel(
    {
      ok: true,
      endpoint: 'https://gateway.example/v1/chat/completions',
      elapsed_ms: 120,
      stream: true,
      usage: { input_tokens: 3, output_tokens: 1 },
    },
    null,
    { stream: true },
  );
  assert.equal(success.ok, true);
  assert.equal(success.elapsed_ms, 120);
  assert.deepEqual(success.stages, {
    network: 'ok',
    auth: 'ok',
    model: 'ok',
    capabilities: 'ok',
  });
  for (const key of ['Text chat', 'Streaming', 'Reported usage']) {
    assert.ok(success.features.includes(key), key);
    assert.equal(typeof zhCN[key], 'string', key);
  }

  const auth = connectionTestModel(null, { status: 401, message: 'Unauthorized API key' });
  assert.equal(auth.category, 'auth');
  assert.equal(auth.stages.network, 'ok');
  assert.equal(auth.stages.auth, 'fail');
  assert.equal(auth.stages.model, 'unknown');
  const model = connectionTestModel(null, { status: 404, message: 'model not found' });
  assert.equal(model.category, 'model');
  assert.equal(model.stages.auth, 'ok');
  assert.equal(model.stages.model, 'fail');
  const rate = connectionTestModel(null, { status: 429, message: 'rate limit' });
  assert.equal(rate.category, 'rate_limit');
  const timeout = connectionTestModel(null, { status: 504, message: 'timed out' });
  assert.equal(timeout.category, 'timeout');
  const protocol = connectionTestModel(null, { message: 'invalid JSON response' });
  assert.equal(protocol.category, 'protocol');
  const network = connectionTestModel(null, { message: 'connect ECONNREFUSED' });
  assert.equal(network.category, 'network');
  assert.equal(network.stages.network, 'fail');
  for (const category of Object.keys(CONNECTION_TEST_GUIDANCE)) {
    assert.equal(typeof zhCN[CONNECTION_TEST_GUIDANCE[category]], 'string', category);
    assert.notEqual(zhCN[CONNECTION_TEST_GUIDANCE[category]], CONNECTION_TEST_GUIDANCE[category]);
  }
  assert.equal(connectionTestCategory('', 403), 'auth');
  assert.equal(connectionTestCategory('unknown failure', 0), 'unknown');
});

test('affected agents and project defaults are listed before deleting a connection', () => {
  const profiles = [
    { id: 'writer', name: 'Writer', engine: 'api', connection_id: 'conn-1', model: 'm1' },
    { id: 'reviewer', name: 'Reviewer', engine: 'api', connection_id: 'conn-1', model: 'm2' },
    { id: 'other', name: 'Other', engine: 'api', connection_id: 'conn-2', model: 'm1' },
    { id: 'cli', name: 'Claude Code', engine: 'claude', connection_id: '' },
  ];
  const policies = [
    {
      project: 'C:/shop',
      policy: {
        implementer_id: 'writer',
        diagnostician_id: 'reviewer',
        repair_target: 'original',
      },
    },
    {
      project: 'C:/docs',
      policy: {
        implementer_id: 'other',
        diagnostician_id: 'writer',
        repair_target: 'original',
      },
    },
    {
      project: 'C:/unused',
      policy: { implementer_id: 'cli', diagnostician_id: 'other', repair_target: 'original' },
    },
  ];
  const affected = connectionAffected({ id: 'conn-1' }, profiles, policies);
  assert.deepEqual(
    affected.agents.map((profile) => profile.id),
    ['writer', 'reviewer'],
  );
  assert.deepEqual(affected.projects, ['C:/shop', 'C:/docs']);
  assert.deepEqual(connectionModels('conn-1', profiles), ['m1', 'm2']);
  assert.equal(connectionModels('conn-2', profiles).length, 1);
});

test('connection UI markup, assets and locale entries are wired', () => {
  const html = read('web', 'index.html');
  for (const id of [
    'connectionDialog',
    'connectionBody',
    'connectionTitle',
    'apiFiles',
    'apiNotice',
  ])
    assert.match(html, new RegExp('id="' + id + '"'), id);
  const assets = read('src', 'app', 'assets.rs');
  for (const file of [
    'web/connections.js',
    'web/api.js',
    'web/connection-ui.js',
    'web/api-files.js',
    'web/api-agent.js',
    'web/connections.css',
  ])
    assert.ok(assets.includes(file), file);
  assert.ok(assets.indexOf('web/connections.js') < assets.indexOf('web/api.js'));
  assert.ok(assets.indexOf('web/api.js') < assets.indexOf('web/connection-ui.js'));
  assert.ok(assets.indexOf('web/connection-ui.js') < assets.indexOf('web/api-agent.js'));
  assert.ok(assets.indexOf('web/api-agent.js') < assets.indexOf('web/manager.js'));
  assert.ok(assets.indexOf('web/handoff.css') < assets.indexOf('web/connections.css'));
  const source = read('web', 'connection-ui.js');
  assert.match(source, /type = 'password'/);
  assert.match(source, /autocomplete = 'off'/);
  assert.match(source, /clearSecret/);
  assert.match(source, /connectionDraftValidation/);
  for (const key of [
    'Test connection',
    'Delete connection "{name}"?',
    'Send a fixed test message to {endpoint} using {model}? It does not read project files. Your provider may charge for this request.',
    'Connection test passed',
    'Connection test failed',
    'Model API connections',
    'Affected agents',
    'Key stored',
    'No key stored',
  ]) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});
