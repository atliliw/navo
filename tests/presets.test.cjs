const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  CONNECTION_PRESETS,
  CONNECTION_PROVIDER_PLACEHOLDER,
  connectionEndpoint,
  connectionPresetDraft,
  connectionPresetOptions,
} = require('../web/connections.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

test('provider dropdown starts with a placeholder and lists the exact presets', () => {
  const options = connectionPresetOptions();
  assert.deepEqual(options[0], {
    id: '',
    name: CONNECTION_PROVIDER_PLACEHOLDER,
    disabled: true,
  });
  assert.equal(CONNECTION_PROVIDER_PLACEHOLDER, 'Choose a provider…');
  assert.deepEqual(
    options.slice(1).map((row) => row.id),
    ['openai', 'anthropic', 'deepseek', 'ollama_cloud', 'ollama_local', 'custom'],
  );

  const expected = {
    openai: ['OpenAI', 'OpenAI', 'https://api.openai.com/v1', 'openai_chat', 'bearer'],
    anthropic: [
      'Anthropic',
      'Anthropic',
      'https://api.anthropic.com/v1',
      'anthropic_messages',
      'api_key',
    ],
    deepseek: ['DeepSeek', 'DeepSeek', 'https://api.deepseek.com/v1', 'openai_chat', 'bearer'],
    ollama_cloud: [
      'Ollama Cloud',
      'Ollama Cloud',
      'https://ollama.com/v1',
      'anthropic_messages',
      'bearer',
    ],
    ollama_local: [
      'Ollama local',
      'Ollama local',
      'http://127.0.0.1:11434/v1',
      'openai_chat',
      'none',
    ],
    custom: ['Custom endpoint', '', '', '', ''],
  };
  for (const [id, [label, name, baseUrl, protocol, authMode]] of Object.entries(expected)) {
    const preset = CONNECTION_PRESETS[id];
    assert.ok(preset, id);
    assert.equal(preset.label, label, id);
    assert.equal(preset.name, name, id);
    assert.equal(preset.base_url, baseUrl, id);
    assert.equal(preset.protocol, protocol, id);
    assert.equal(preset.auth_mode, authMode, id);
    assert.equal(Object.hasOwn(preset, 'model'), false, id);
  }
});

test('preset base URLs resolve to the expected provider endpoints', () => {
  assert.equal(
    connectionEndpoint(CONNECTION_PRESETS.openai.base_url, CONNECTION_PRESETS.openai.protocol)
      .endpoint,
    'https://api.openai.com/v1/chat/completions',
  );
  assert.equal(
    connectionEndpoint(CONNECTION_PRESETS.anthropic.base_url, CONNECTION_PRESETS.anthropic.protocol)
      .endpoint,
    'https://api.anthropic.com/v1/messages',
  );
  assert.equal(
    connectionEndpoint(CONNECTION_PRESETS.deepseek.base_url, CONNECTION_PRESETS.deepseek.protocol)
      .endpoint,
    'https://api.deepseek.com/v1/chat/completions',
  );
  assert.equal(
    connectionEndpoint(
      CONNECTION_PRESETS.ollama_cloud.base_url,
      CONNECTION_PRESETS.ollama_cloud.protocol,
    ).endpoint,
    'https://ollama.com/v1/messages',
  );
  assert.equal(
    connectionEndpoint(
      CONNECTION_PRESETS.ollama_local.base_url,
      CONNECTION_PRESETS.ollama_local.protocol,
    ).endpoint,
    'http://127.0.0.1:11434/v1/chat/completions',
  );
});

test('presets fill name, URL, protocol and authentication while preserving a typed name', () => {
  const blank = { name: '', base_url: '', protocol: '', auth_mode: '', api_key: '' };
  const openai = connectionPresetDraft(blank, 'openai', { nameAuto: true });
  assert.equal(openai.name, 'OpenAI');
  assert.equal(openai.base_url, 'https://api.openai.com/v1');
  assert.equal(openai.protocol, 'openai_chat');
  assert.equal(openai.auth_mode, 'bearer');
  assert.equal(openai.api_key, '');
  assert.equal(openai.remove_key, false);

  const autoSwitched = connectionPresetDraft(openai, 'anthropic', { nameAuto: true });
  assert.equal(autoSwitched.name, 'Anthropic');
  assert.equal(autoSwitched.base_url, 'https://api.anthropic.com/v1');
  assert.equal(autoSwitched.protocol, 'anthropic_messages');
  assert.equal(autoSwitched.auth_mode, 'api_key');

  const named = connectionPresetDraft({ ...openai, name: 'My team gateway' }, 'ollama_local', {
    nameAuto: false,
  });
  assert.equal(named.name, 'My team gateway');
  assert.equal(named.base_url, 'http://127.0.0.1:11434/v1');
  assert.equal(named.protocol, 'openai_chat');
  assert.equal(named.auth_mode, 'none');

  const custom = connectionPresetDraft({ ...openai, name: 'My team gateway' }, 'custom', {
    nameAuto: false,
  });
  assert.equal(custom.name, 'My team gateway');
  assert.equal(custom.base_url, '');
  assert.equal(custom.protocol, '');
  assert.equal(custom.auth_mode, '');

  const customAuto = connectionPresetDraft(openai, 'custom', { nameAuto: true });
  assert.equal(customAuto.name, '');
});

test('switching presets clears typed secrets and keeps unrelated draft settings immutable', () => {
  const dirty = {
    name: 'Team gateway',
    base_url: 'https://api.openai.com/v1',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
    api_key: 'sk-secret-1',
    remove_key: true,
    enabled: false,
    stream: false,
  };
  const switched = connectionPresetDraft(dirty, 'deepseek', { nameAuto: false });
  assert.equal(switched.api_key, '');
  assert.equal(switched.remove_key, false);
  assert.equal(switched.name, 'Team gateway');
  assert.equal(switched.base_url, 'https://api.deepseek.com/v1');
  assert.equal(switched.protocol, 'openai_chat');
  assert.equal(switched.auth_mode, 'bearer');
  assert.equal(switched.enabled, false);
  assert.equal(switched.stream, false);

  // The original draft must stay untouched.
  assert.equal(dirty.api_key, 'sk-secret-1');
  assert.equal(dirty.remove_key, true);
  assert.equal(dirty.base_url, 'https://api.openai.com/v1');

  // Even an empty or unknown provider never carries a typed secret forward.
  const cleared = connectionPresetDraft(dirty, '', { nameAuto: false });
  assert.equal(cleared.api_key, '');
  assert.equal(cleared.remove_key, false);
  assert.equal(cleared.base_url, 'https://api.openai.com/v1');
  assert.equal(cleared.name, 'Team gateway');
});

test('connection UI leads with Provider and resets tests without sending automatically', () => {
  const source = read('web', 'connection-ui.js');
  const providerAt = source.indexOf("field('Provider'");
  const nameAt = source.indexOf("field('Connection name')");
  assert.ok(providerAt >= 0, 'Provider field exists');
  assert.ok(providerAt < nameAt, 'Provider is the first field');
  assert.match(source, /connectionPresetDraft\(draft\(\), provider\.value, \{ nameAuto \}\)/);
  assert.match(source, /invalidateTest/);
  assert.match(source, /key\.value = ''/);
  assert.match(source, /provider\.value = ''/);
  assert.match(source, /if \(!existing\)/);

  const handlerStart = source.indexOf('provider.onchange');
  const handlerEnd = source.indexOf('protocol.onchange', handlerStart);
  assert.ok(handlerStart >= 0 && handlerEnd > handlerStart);
  const providerHandler = source.slice(handlerStart, handlerEnd);
  assert.match(providerHandler, /key\.value = ''/);
  assert.match(providerHandler, /invalidateTest\(\)/);
  assert.doesNotMatch(providerHandler, /\brunTest\s*\(/);
  assert.doesNotMatch(providerHandler, /\bapi\s*\(/);

  const zhCN = JSON.parse(read('web', 'locales', 'zh-CN.json'));
  for (const key of ['Provider', 'Choose a provider…', 'Custom endpoint']) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});
