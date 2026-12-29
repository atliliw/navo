const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { apiConsentModel, apiEndpointHost } = require('../web/api.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const zhCN = JSON.parse(read('web', 'locales', 'zh-CN.json'));

const connections = [
  {
    id: 'conn-lead',
    name: 'Lead Gateway',
    endpoint: 'https://api.example.com:8443/v1/chat',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
    has_key: true,
  },
  {
    id: 'conn-review',
    name: 'Review Gateway',
    endpoint: 'https://review.example.net/v1/messages',
    protocol: 'anthropic_messages',
    auth_mode: 'api_key',
    has_key: true,
  },
];
const leadApi = {
  id: 'api-lead',
  name: 'API Lead',
  engine: 'api',
  connection_id: 'conn-lead',
  model: 'gpt-4o',
  enabled: true,
};
const reviewerApi = {
  id: 'api-review',
  name: 'API Reviewer',
  engine: 'api',
  connection_id: 'conn-review',
  model: 'claude-sonnet-4',
  enabled: true,
};
const claude = { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true };
const codex = { id: 'codex', name: 'Codex', engine: 'codex', enabled: true };

function formatted(entry) {
  return entry.key.replace(/\{(\w+)\}/g, (_, name) => entry.values[name] ?? '');
}

test('plain API chat without shared context skips the privacy confirmation', () => {
  const plain = apiConsentModel({
    request: { profile_id: 'api-lead', peer_review: false, parent_id: null },
    leadProfile: leadApi,
    reviewerProfile: null,
    connections,
  });
  assert.equal(plain.required, false);
  assert.deepEqual(plain.entries, []);
  assert.deepEqual(plain.reasons, { parentHistory: false, peer: false, handoff: false });

  const blankParent = apiConsentModel({
    request: { profile_id: 'api-lead', peer_review: false, parent_id: '   ' },
    leadProfile: leadApi,
    connections,
  });
  assert.equal(blankParent.required, false);

  const cliOnly = apiConsentModel({
    request: { profile_id: 'claude', peer_review: true, parent_id: 'sess-1' },
    leadProfile: claude,
    reviewerProfile: codex,
    connections,
  });
  assert.equal(cliOnly.required, false);
  assert.deepEqual(cliOnly.participants, []);
});

test('parent history confirmation shows the API host, model and context notice', () => {
  const model = apiConsentModel({
    request: { profile_id: 'api-lead', peer_review: false, parent_id: 'sess-1' },
    leadProfile: leadApi,
    reviewerProfile: null,
    connections,
  });
  assert.equal(model.required, true);
  assert.equal(model.reasons.parentHistory, true);
  assert.equal(model.participants.length, 1);
  assert.deepEqual(
    {
      role: model.participants[0].role,
      host: model.participants[0].host,
      model: model.participants[0].model,
    },
    { role: 'lead', host: 'api.example.com:8443', model: 'gpt-4o' },
  );

  const text = model.entries.map(formatted).join('\n');
  assert.match(text, /Conversation context and previous responses may be sent/);
  assert.match(text, /API Lead/);
  assert.match(text, /api\.example\.com:8443/);
  assert.match(text, /gpt-4o/);
  assert.match(text, /Send this request with that context\?/);
  for (const entry of model.entries) {
    assert.equal(typeof zhCN[entry.key], 'string', entry.key);
    assert.notEqual(zhCN[entry.key], entry.key, entry.key);
  }
});

test('peer review lists every API participant with its own host and model', () => {
  const model = apiConsentModel({
    request: { profile_id: 'api-lead', reviewer_id: 'api-review', peer_review: true },
    leadProfile: leadApi,
    reviewerProfile: reviewerApi,
    connections,
  });
  assert.equal(model.required, true);
  assert.equal(model.reasons.peer, true);
  assert.deepEqual(
    model.participants.map((p) => [p.role, p.name, p.host, p.model]),
    [
      ['lead', 'API Lead', 'api.example.com:8443', 'gpt-4o'],
      ['reviewer', 'API Reviewer', 'review.example.net', 'claude-sonnet-4'],
    ],
  );
  const text = model.entries.map(formatted).join('\n');
  assert.match(text, /Lead API destination: API Lead · api\.example\.com:8443 · gpt-4o/);
  assert.match(
    text,
    /Reviewer API destination: API Reviewer · review\.example\.net · claude-sonnet-4/,
  );
  for (const entry of model.entries) {
    assert.equal(typeof zhCN[entry.key], 'string', entry.key);
    assert.notEqual(zhCN[entry.key], entry.key, entry.key);
  }
});

test('an API reviewer confirms peer review even when the lead is a local CLI', () => {
  const model = apiConsentModel({
    request: { profile_id: 'claude', reviewer_id: 'api-review', peer_review: true },
    leadProfile: claude,
    reviewerProfile: reviewerApi,
    connections,
  });
  assert.equal(model.required, true);
  assert.deepEqual(
    model.participants.map((p) => p.role),
    ['reviewer'],
  );
  const text = model.entries.map(formatted).join('\n');
  assert.match(text, /review\.example\.net/);
  assert.match(text, /claude-sonnet-4/);
  // Without peer review the API reviewer is not part of the request.
  const noPeer = apiConsentModel({
    request: { profile_id: 'claude', reviewer_id: 'api-review', peer_review: false },
    leadProfile: claude,
    reviewerProfile: reviewerApi,
    connections,
  });
  assert.equal(noPeer.required, false);
  assert.deepEqual(noPeer.participants, []);
});

test('a repair handoff request requires the same privacy confirmation', () => {
  const model = apiConsentModel({
    request: {
      profile_id: 'api-lead',
      peer_review: false,
      parent_id: 'sess-1',
      resume_candidate: true,
    },
    leadProfile: leadApi,
    reviewerProfile: null,
    connections,
    handoff: { parentId: 'sess-1', targetId: 'api-lead' },
  });
  assert.equal(model.required, true);
  assert.equal(model.reasons.handoff, true);
  assert.equal(model.reasons.parentHistory, true);
  const handoffOnly = apiConsentModel({
    request: { profile_id: 'api-lead', resume_candidate: true },
    leadProfile: leadApi,
    connections,
  });
  assert.equal(handoffOnly.required, true);
  assert.equal(handoffOnly.reasons.handoff, true);
});

test('host parsing handles valid, missing and malformed endpoints', () => {
  assert.equal(apiEndpointHost('https://api.example.com/v1/chat'), 'api.example.com');
  assert.equal(apiEndpointHost('http://127.0.0.1:11434/v1'), '127.0.0.1:11434');
  assert.equal(apiEndpointHost(''), '');
  assert.equal(apiEndpointHost(null), '');
  assert.equal(apiEndpointHost('not a url'), '');
  // A missing connection still lets the dialog name the API participant.
  const missing = apiConsentModel({
    request: { profile_id: 'api-lead', parent_id: 'sess-1' },
    leadProfile: leadApi,
    connections: [],
  });
  assert.equal(missing.required, true);
  assert.equal(missing.participants[0].host, '');
  assert.equal(missing.participants[0].model, 'gpt-4o');
});

test('workbench merges privacy, handoff and file approval into one confirmation', () => {
  const app = read('web', 'app.js');
  assert.match(app, /apiConsentModel\(\{/);
  assert.match(app, /if \(consent\.required\)/);
  assert.match(app, /parts\.push\(handoffConfirmation\)/);
  assert.match(app, /parts\.push\(filesConfirmation\)/);
  assert.match(app, /if \(!confirm\(parts\.join\('\\n\\n'\)\)\) return;/);
  // Non-context submissions keep the existing separate safeguards.
  assert.match(app, /if \(handoffConfirmation && !confirm\(handoffConfirmation\)\) return;/);
  assert.match(app, /if \(filesConfirmation && !confirm\(filesConfirmation\)\) return;/);
  const api = read('web', 'api.js');
  assert.match(api, /function apiConsentModel\(/);
});
