const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const pickerSource = read('web', 'model-picker.js');
const connectionUiSource = read('web', 'connection-ui.js');
const apiAgentSource = read('web', 'api-agent.js');
const assetsSource = read('src', 'app', 'assets.rs');
const localeSource = read('web', 'locales', 'zh-CN.json');
const zhCN = JSON.parse(localeSource);

const pickerModule = require('../web/model-picker.js');

// Minimal DOM stand-in used to exercise the picker state machine in Node.
class FakeElement {
  constructor(tag) {
    this.tagName = tag;
    this.children = [];
    this.attributes = new Map();
    this.listeners = new Map();
    this.className = '';
    this.textContent = '';
    this.hidden = false;
    this.disabled = false;
    this.value = '';
    this.parentNode = null;
    this.focused = false;
    this.classList = {
      toggle: (name, force) => {
        const set = new Set(this._classes());
        const on = force === undefined ? !set.has(name) : !!force;
        if (on) set.add(name);
        else set.delete(name);
        this.className = [...set].join(' ');
        return on;
      },
      add: (name) => this.classList.toggle(name, true),
      remove: (name) => this.classList.toggle(name, false),
      contains: (name) => this._classes().includes(name),
    };
  }
  _classes() {
    return String(this.className || '')
      .split(/\s+/)
      .filter(Boolean);
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }
  removeAttribute(name) {
    this.attributes.delete(name);
  }
  addEventListener(type, fn) {
    const list = this.listeners.get(type) || [];
    list.push(fn);
    this.listeners.set(type, list);
  }
  removeEventListener(type, fn) {
    this.listeners.set(
      type,
      (this.listeners.get(type) || []).filter((item) => item !== fn),
    );
  }
  dispatchEvent(event) {
    for (const fn of this.listeners.get(event.type) || []) fn(event);
  }
  append(...nodes) {
    for (const node of nodes) {
      node.parentNode = this;
      this.children.push(node);
    }
  }
  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }
  focus() {
    this.focused = true;
  }
  contains(node) {
    if (node === this) return true;
    return this.children.some((child) => child.contains(node));
  }
  querySelectorAll(selector) {
    const matches = [];
    const tag = selector.toUpperCase();
    const visit = (node) => {
      for (const child of node.children) {
        if (String(child.tagName).toUpperCase() === tag) matches.push(child);
        visit(child);
      }
    };
    visit(this);
    return matches;
  }
  insertBefore(child, ref) {
    if (child.parentNode) {
      child.parentNode.children = child.parentNode.children.filter((item) => item !== child);
    }
    child.parentNode = this;
    const index = this.children.indexOf(ref);
    if (index < 0) this.children.push(child);
    else this.children.splice(index, 0, child);
  }
}

function fakeNode(tag, text, cls, parent) {
  const element = new FakeElement(tag);
  element.textContent = text || '';
  element.className = cls || '';
  if (parent) parent.append(element);
  return element;
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function flush() {
  await Promise.resolve();
  await Promise.resolve();
}

function createBrowserPickerFactory() {
  const fakeModule = {};
  const factory = new Function(
    'node',
    'document',
    't',
    'api',
    'module',
    pickerSource + '\nreturn { ...module.exports, createModelPicker };',
  );
  const built = factory(fakeNode, undefined, (key) => key, undefined, fakeModule);
  return built;
}

function optionValues(root) {
  const values = [];
  function visit(node) {
    if (!node) return;
    if (node.getAttribute && node.getAttribute('role') === 'option') {
      const text = node.children
        .map((child) => child.textContent)
        .join('')
        .trim();
      values.push(text);
    }
    for (const child of node.children || []) visit(child);
  }
  visit(root);
  return values;
}

function selectedOptionValues(root) {
  const values = [];
  function visit(node) {
    if (!node) return;
    if (
      node.getAttribute &&
      node.getAttribute('role') === 'option' &&
      node.getAttribute('aria-selected') === 'true'
    ) {
      const text = node.children
        .map((child) => child.textContent)
        .join('')
        .trim();
      values.push(text);
    }
    for (const child of node.children || []) visit(child);
  }
  visit(root);
  return values;
}

test('model list helpers normalize, dedupe and filter case-insensitively', () => {
  assert.deepEqual(pickerModule.normalizeModelIds([' zeta ', 'alpha', 'zeta', '', null, 'beta']), [
    'alpha',
    'beta',
    'zeta',
  ]);
  assert.deepEqual(pickerModule.normalizeModelIds('not-an-array'), []);
  assert.deepEqual(pickerModule.filterModelIds(['GPT-4', 'claude-3', 'gpt-4o'], ' GPT '), [
    'GPT-4',
    'gpt-4o',
  ]);
  const source = ['b', 'a'];
  const copy = pickerModule.filterModelIds(source, '');
  assert.deepEqual(copy, ['b', 'a']);
  assert.notEqual(copy, source);
});

test('model list errors map statuses to useful localized messages', () => {
  const cases = [
    [400, 'Check the connection details, then try again.'],
    [401, 'Model list authentication failed. Check the API key and permissions.'],
    [403, 'Model list authentication failed. Check the API key and permissions.'],
    [404, 'The endpoint does not provide a model list. Type a model ID manually.'],
    [409, 'The connection changed elsewhere. Reload it and try again.'],
    [429, 'The provider is rate limiting requests. Try again later.'],
    [502, 'Could not load models from the provider. Type a model ID manually or try again.'],
    [504, 'The provider did not respond in time. Try again later.'],
  ];
  for (const [status, messageKey] of cases) {
    const error = Error('provider said something');
    error.status = status;
    assert.deepEqual(pickerModule.modelPickerErrorInfo(error), {
      messageKey,
      detail: 'provider said something',
    });
  }
  const unknown = pickerModule.modelPickerErrorInfo(Error('network down'));
  assert.equal(unknown.messageKey, pickerModule.MODEL_PICKER_ERROR_MESSAGES.upstream);
  assert.equal(unknown.detail, 'network down');
  assert.deepEqual(pickerModule.modelPickerErrorInfo(null), {
    messageKey: pickerModule.MODEL_PICKER_ERROR_MESSAGES.upstream,
    detail: '',
  });
});

test('saved connections auto-load with id and revision while edited drafts need flat fields', () => {
  const connections = require('../web/connections.js');
  Object.assign(globalThis, connections);
  delete require.cache[require.resolve('../web/connection-ui.js')];
  const ui = require('../web/connection-ui.js');
  const saved = {
    id: 'conn-1',
    revision: 4,
    name: 'Team gateway',
    base_url: 'https://api.example/v1',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
    enabled: true,
    stream: true,
    has_key: true,
  };
  const unchanged = {
    name: 'Team gateway',
    base_url: 'https://api.example/v1',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
    api_key: '',
    remove_key: false,
    enabled: true,
    stream: true,
  };
  assert.deepEqual(ui.connectionModelsAutoRequest(saved, unchanged), {
    key: 'saved:conn-1:4',
    body: { id: 'conn-1', revision: 4 },
  });
  assert.equal(ui.connectionModelsAutoRequest({ ...saved, enabled: false }, unchanged), null);
  assert.equal(ui.connectionModelsAutoRequest(null, unchanged), null);
  assert.equal(
    ui.connectionModelsAutoRequest(saved, {
      ...unchanged,
      base_url: 'https://other.example/v1',
    }),
    null,
  );
  assert.equal(ui.connectionModelsAutoRequest(saved, { ...unchanged, api_key: 'sk-test' }), null);
  assert.equal(ui.connectionModelsAutoRequest(saved, { ...unchanged, remove_key: true }), null);

  assert.deepEqual(ui.connectionModelsLoadRequest(unchanged, saved), {
    ok: true,
    body: { id: 'conn-1', revision: 4 },
    key: 'saved:conn-1:4',
  });

  // A new draft does not require a connection name and omits id/revision.
  const fresh = ui.connectionModelsLoadRequest(
    {
      name: '',
      base_url: 'https://api.example/v1',
      protocol: 'openai_chat',
      auth_mode: 'bearer',
      api_key: 'sk-new',
      remove_key: false,
      enabled: true,
      stream: true,
    },
    null,
  );
  assert.equal(fresh.ok, true);
  assert.equal(fresh.body.name, '');
  assert.equal(fresh.body.api_key, 'sk-new');
  assert.equal(Object.hasOwn(fresh.body, 'id'), false);
  assert.equal(Object.hasOwn(fresh.body, 'revision'), false);

  // An edited saved connection keeps id/revision and sends the typed key.
  const edited = ui.connectionModelsLoadRequest(
    {
      ...unchanged,
      base_url: 'https://new.example/v1',
      api_key: 'sk-rotated',
    },
    saved,
  );
  assert.equal(edited.ok, true);
  assert.equal(edited.body.id, 'conn-1');
  assert.equal(edited.body.revision, 4);
  assert.equal(edited.body.base_url, 'https://new.example/v1');
  assert.equal(edited.body.api_key, 'sk-rotated');

  // An unchanged saved connection with a changed address still needs a key.
  const rebind = ui.connectionModelsLoadRequest(
    { ...unchanged, base_url: 'https://new.example/v1' },
    saved,
  );
  assert.equal(rebind.ok, false);
  assert.equal(rebind.errorKey, 'Re-enter the API key because the address or protocol changed.');
  assert.equal(Object.hasOwn(rebind, 'body'), false);

  const invalid = ui.connectionModelsLoadRequest(
    {
      name: '',
      base_url: '',
      protocol: 'openai_chat',
      auth_mode: 'bearer',
      api_key: 'sk-new',
      remove_key: false,
      enabled: true,
      stream: true,
    },
    null,
  );
  assert.equal(invalid.ok, false);
  assert.equal(invalid.errorKey, 'Enter a base URL.');
});

test('picker auto-fetches saved models once, filters locally and keeps manual entry', async () => {
  const { createModelPicker } = createBrowserPickerFactory();
  const parent = new FakeElement('div');
  const calls = [];
  const pending = [];
  const changes = [];
  const picker = createModelPicker(parent, {
    value: 'manual-model',
    ariaLabel: 'Model ID',
    getAutoSource: () => ({ key: 'saved:c1:2', body: { id: 'c1', revision: 2 } }),
    getLoadSource: () => ({ ok: true, body: { base_url: 'https://api.example/v1' } }),
    getFallback: () => ['fallback-b', 'fallback-a', 'fallback-a'],
    fetchModels: (body) => {
      calls.push(body);
      const item = deferred();
      pending.push(item);
      return item.promise;
    },
    onChange: (value, source) => changes.push([value, source]),
  });
  assert.equal(picker.input.value, 'manual-model');
  picker.autoSync();
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], { id: 'c1', revision: 2 });
  assert.equal(picker.getState().state, 'loading');
  assert.equal(picker.getState().open, false);
  pending[0].resolve(['zeta', 'alpha', 'alpha']);
  await flush();
  assert.equal(picker.getState().state, 'ready');
  assert.deepEqual(picker.getState().models, ['alpha', 'zeta']);
  // Auto-fetch never overwrites the saved/manual value.
  assert.equal(picker.input.value, 'manual-model');

  // Polling with the same revision does not repeat the request.
  picker.autoSync();
  assert.equal(calls.length, 1);

  // Typing only filters locally and never sends another request.
  picker.toggle.onclick();
  assert.equal(picker.getState().open, true);
  picker.input.value = 'alp';
  picker.input.dispatchEvent({ type: 'input' });
  assert.equal(calls.length, 1);
  assert.deepEqual(optionValues(picker.menu), ['alpha']);
  const keyEvent = (key) => ({
    type: 'keydown',
    key,
    preventDefault() {},
    stopPropagation() {},
  });
  picker.input.dispatchEvent(keyEvent('ArrowDown'));
  assert.ok(picker.input.getAttribute('aria-activedescendant'));
  picker.input.dispatchEvent(keyEvent('Enter'));
  assert.equal(picker.input.value, 'alpha');
  assert.equal(picker.getState().open, false);
  assert.deepEqual(changes.at(-1), ['alpha', 'select']);
});

test('new or edited credentials wait for explicit Load models and ignore stale responses', async () => {
  const { createModelPicker } = createBrowserPickerFactory();
  const parent = new FakeElement('div');
  const calls = [];
  const pending = [];
  let auto = null;
  let load = {
    ok: true,
    body: {
      base_url: 'https://api.example/v1',
      protocol: 'openai_chat',
      auth_mode: 'bearer',
      api_key: 'sk-typed',
    },
  };
  const picker = createModelPicker(parent, {
    getAutoSource: () => auto,
    getLoadSource: () => load,
    getFallback: () => [],
    fetchModels: (body) => {
      calls.push(body);
      const item = deferred();
      pending.push(item);
      return item.promise;
    },
    onChange: () => {},
  });
  picker.sourceChanged();
  assert.equal(calls.length, 0);

  // Typing a key or model ID must not trigger an outbound request.
  picker.input.value = 'custom-model';
  picker.input.dispatchEvent({ type: 'input' });
  assert.equal(calls.length, 0);
  assert.equal(picker.getState().state, 'idle');

  // Invalid draft stays local and shows the validation message.
  load = { ok: false, errorKey: 'Enter a base URL.' };
  picker.load();
  assert.equal(calls.length, 0);
  assert.equal(picker.getState().state, 'error');
  assert.equal(picker.getState().error.messageKey, 'Enter a base URL.');

  // Explicit Load models sends the flat draft and opens the menu.
  load = { ok: true, body: { base_url: 'https://api.example/v1', api_key: 'sk-typed' } };
  picker.load();
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], load.body);
  assert.equal(picker.getState().open, true);
  assert.equal(picker.getState().state, 'loading');

  // A source change discards the old response and a new load wins.
  picker.sourceChanged();
  assert.equal(picker.getState().state, 'idle');
  load = { ok: true, body: { base_url: 'https://other.example/v1' } };
  picker.load();
  assert.equal(calls.length, 2);
  pending[0].resolve(['stale-model']);
  await flush();
  assert.equal(picker.getState().state, 'loading');
  assert.deepEqual(picker.getState().models, []);
  pending[1].resolve(['fresh-model', 'another-model']);
  await flush();
  assert.equal(picker.getState().state, 'ready');
  assert.deepEqual(picker.getState().models, ['another-model', 'fresh-model']);
  assert.equal(picker.input.value, 'custom-model');
});

test('picker shows error guidance, known-model fallback, no-match and loading messages', async () => {
  const { createModelPicker } = createBrowserPickerFactory();
  const parent = new FakeElement('div');
  const pending = [];
  let auto = { key: 'saved:c2:1', body: { id: 'c2', revision: 1 } };
  const picker = createModelPicker(parent, {
    getAutoSource: () => auto,
    getLoadSource: () => ({ ok: true, body: { id: 'c2', revision: 1 } }),
    getFallback: () => ['known-b', 'known-a', 'known-a'],
    fetchModels: () => {
      const item = deferred();
      pending.push(item);
      return item.promise;
    },
  });
  picker.autoSync();
  assert.equal(picker.getState().state, 'loading');
  picker.toggle.onclick();
  const textOf = (node) => {
    let text = node.textContent || '';
    for (const child of node.children) text += ' ' + textOf(child);
    return text;
  };
  assert.match(textOf(picker.menu), /Loading models/);

  const error = Error('upstream rejected key');
  error.status = 401;
  pending[0].reject(error);
  await flush();
  assert.equal(picker.getState().state, 'error');
  assert.equal(
    picker.getState().error.messageKey,
    'Model list authentication failed. Check the API key and permissions.',
  );
  assert.equal(picker.getState().error.detail, 'upstream rejected key');
  assert.match(textOf(picker.menu), /Model list authentication failed/);
  // Raw provider detail stays out of the rendered error message.
  assert.doesNotMatch(textOf(picker.menu), /upstream rejected key/);
  // The known models remain selectable when the endpoint list fails.
  assert.deepEqual(optionValues(picker.menu), ['known-a', 'known-b']);

  // When loaded models exist, old fallback entries are not duplicated.
  auto = { key: 'saved:c2:2', body: { id: 'c2', revision: 2 } };
  picker.autoSync();
  pending[1].resolve(['known-a', 'only-model']);
  await flush();
  assert.equal(picker.getState().state, 'ready');
  assert.deepEqual(optionValues(picker.menu), ['known-a', 'only-model']);

  // No search matches still allows manual entry.
  picker.input.value = 'missing';
  picker.input.dispatchEvent({ type: 'input' });
  assert.match(textOf(picker.menu), /No models match your search/);
  assert.equal(optionValues(picker.menu).length, 0);
});

test('reopening a populated picker shows all fetched models until the user types', async () => {
  const { createModelPicker } = createBrowserPickerFactory();
  const parent = new FakeElement('div');
  const picker = createModelPicker(parent, {
    value: 'zeta',
    getAutoSource: () => null,
    getLoadSource: () => ({ ok: true, body: { base_url: 'https://api.example/v1' } }),
    getFallback: () => [],
    fetchModels: async () => ['alpha', 'beta', 'zeta'],
  });
  picker.load();
  await flush();
  await flush();
  assert.equal(picker.getState().state, 'ready');
  assert.deepEqual(optionValues(picker.menu), ['alpha', 'beta', 'zeta']);
  assert.deepEqual(selectedOptionValues(picker.menu), ['zeta']);

  // Reopening via the chevron ignores the populated input value.
  picker.toggle.onclick();
  assert.equal(picker.getState().open, false);
  picker.toggle.onclick();
  assert.equal(picker.getState().open, true);
  assert.deepEqual(optionValues(picker.menu), ['alpha', 'beta', 'zeta']);
  assert.deepEqual(selectedOptionValues(picker.menu), ['zeta']);

  // Typing filters the list for this open session.
  picker.input.value = 'al';
  picker.input.dispatchEvent({ type: 'input' });
  assert.deepEqual(optionValues(picker.menu), ['alpha']);
  assert.deepEqual(selectedOptionValues(picker.menu), []);

  // Clicking the input while closed reopens the full list again.
  picker.closeMenu();
  picker.input.value = 'zeta';
  picker.input.dispatchEvent({ type: 'click' });
  assert.equal(picker.getState().open, true);
  assert.deepEqual(optionValues(picker.menu), ['alpha', 'beta', 'zeta']);
  assert.deepEqual(selectedOptionValues(picker.menu), ['zeta']);
});

test('switching the agent connection clears the model only on explicit change', () => {
  const fakeModule = {};
  const pickerFactory = new Function(
    'node',
    'document',
    't',
    'api',
    'module',
    pickerSource + '\nreturn { ...module.exports, createModelPicker };',
  );
  const { createModelPicker } = pickerFactory(
    fakeNode,
    undefined,
    (key) => key,
    undefined,
    fakeModule,
  );
  const connections = [
    {
      id: 'c1',
      name: 'One',
      enabled: true,
      has_key: true,
      auth_mode: 'bearer',
      protocol: 'openai_chat',
      base_url: 'https://one.example/v1',
      stream: true,
    },
    {
      id: 'c2',
      name: 'Two',
      enabled: true,
      has_key: true,
      auth_mode: 'bearer',
      protocol: 'openai_chat',
      base_url: 'https://two.example/v1',
      stream: true,
    },
  ];
  let formOptions = null;
  const buildConnectionForm = (parent, options) => {
    formOptions = options;
    const draft = {
      name: '',
      base_url: 'https://new.example/v1',
      protocol: 'openai_chat',
      auth_mode: 'bearer',
      api_key: '',
      remove_key: false,
      enabled: true,
      stream: true,
    };
    return {
      refresh() {},
      draft: () => draft,
      attachModelSlot() {},
      validate: () => ({ valid: true }),
      clearSecret() {},
      destroy() {},
      focus() {},
    };
  };
  const factory = new Function(
    'node',
    't',
    'api',
    'Option',
    'apiConnections',
    'connectionById',
    'connectionModels',
    'connectionModelsAutoRequest',
    'connectionModelsLoadRequest',
    'buildConnectionForm',
    'openConnectionDialog',
    'action',
    'apiModelValidation',
    'connectionSavePayload',
    'replaceConnection',
    'connectionProtocolLabel',
    'connectionAuthLabel',
    'createModelPicker',
    apiAgentSource + '\nreturn buildApiAgentSection;',
  );
  class Option {
    constructor(text, value) {
      this.textContent = text;
      this.value = value;
    }
  }
  const build = factory(
    fakeNode,
    (key) => key,
    async () => ({}),
    Option,
    connections,
    (id) => connections.find((item) => item.id === id) || null,
    () => [],
    () => null,
    () => ({ ok: true, body: {} }),
    buildConnectionForm,
    () => {},
    (parent, label) => fakeNode('button', label, '', parent),
    () => '',
    () => ({}),
    () => {},
    () => 'Protocol',
    () => 'Auth',
    createModelPicker,
  );
  const parent = new FakeElement('div');
  const section = build(parent, {
    existing: { connection_id: 'c1', model: 'existing-model', allow_edits: false },
  });
  assert.equal(section.modelInput.value, 'existing-model');

  // Programmatic refreshes and credential edits keep the typed model.
  section.modelInput.value = 'edited-model';
  section.refresh(true);
  assert.equal(section.modelInput.value, 'edited-model');

  section.connectionSelect.value = '__new_connection__';
  section.connectionSelect.onchange();
  assert.equal(section.modelInput.value, '');
  section.modelInput.value = 'draft-model';
  formOptions.onCredentialChange();
  assert.equal(section.modelInput.value, 'draft-model');

  // Switching to a different connection clears the previous model input.
  section.connectionSelect.value = 'c2';
  section.connectionSelect.onchange();
  assert.equal(section.modelInput.value, '');
});

test('picker destroy discards an in-flight response', async () => {
  const { createModelPicker } = createBrowserPickerFactory();
  const parent = new FakeElement('div');
  const pending = [];
  const picker = createModelPicker(parent, {
    getAutoSource: () => null,
    getLoadSource: () => ({ ok: true, body: { base_url: 'https://api.example/v1' } }),
    getFallback: () => [],
    fetchModels: () => {
      const item = deferred();
      pending.push(item);
      return item.promise;
    },
  });
  picker.load();
  picker.destroy();
  pending[0].resolve(['late-model']);
  await flush();
  assert.notEqual(picker.getState().state, 'ready');
  assert.deepEqual(picker.getState().models, []);
});

test('browser scripts parse and keep the picker wired to saved and draft sources', () => {
  for (const [name, source] of [
    ['web/model-picker.js', pickerSource],
    ['web/connection-ui.js', connectionUiSource],
    ['web/api-agent.js', apiAgentSource],
  ]) {
    assert.doesNotThrow(() => new Function(source), name);
  }
  assert.match(assetsSource, /include_str!\("\.\.\/\.\.\/web\/model-picker\.js"\)/);
  assert.ok(
    assetsSource.indexOf('web/model-picker.js') < assetsSource.indexOf('web/connection-ui.js'),
    'model-picker is bundled before connection-ui',
  );
  assert.ok(
    assetsSource.indexOf('web/model-picker.js') < assetsSource.indexOf('web/api-agent.js'),
    'model-picker is bundled before api-agent',
  );

  // The picker talks to the same-origin models endpoint and guards stale runs.
  assert.match(pickerSource, /api\('connections\/models', body\)/);
  assert.match(pickerSource, /lastAutoKey === key/);
  assert.match(pickerSource, /destroyed \|\| runId !== seq/);
  assert.doesNotMatch(pickerSource, /localStorage|sessionStorage|console\./);

  // Both forms use the picker without old datalist suggestions.
  assert.match(connectionUiSource, /createModelPicker\(modelField/);
  assert.match(connectionUiSource, /connectionModelsAutoRequest\(existing, draft\(\)\)/);
  assert.match(connectionUiSource, /connectionModelsLoadRequest\(draft\(\), existing\)/);
  assert.match(connectionUiSource, /credentialsTouched = true/);
  assert.match(connectionUiSource, /formState\?\.destroy/);
  assert.doesNotMatch(connectionUiSource, /datalist|setAttribute\('list'/);

  assert.match(apiAgentSource, /createModelPicker\(modelField/);
  assert.match(apiAgentSource, /connectionModelsAutoRequest\(connection, connection\)/);
  assert.match(
    apiAgentSource,
    /connectionModelsLoadRequest\(ensureInlineForm\(\)\.draft\(\), null\)/,
  );
  assert.match(apiAgentSource, /connectionModelsLoadRequest\(connection, connection\)/);
  assert.match(apiAgentSource, /inlineForm\.attachModelSlot\(modelField\)/);
  assert.match(apiAgentSource, /modelPicker\.autoSync\(\)/);
  assert.match(apiAgentSource, /modelPicker\.sourceChanged\(\)/);
  assert.match(apiAgentSource, /hostDialog\.addEventListener\('close', destroy\)/);
  assert.match(apiAgentSource, /connectionModels\(id, options\.profiles \|\| \[\]\)/);
  assert.match(apiAgentSource, /apiModelValidation\(modelInput\.value\)/);
  assert.doesNotMatch(apiAgentSource, /datalist|setAttribute\('list'/);
  assert.doesNotMatch(apiAgentSource, /localStorage|sessionStorage|console\./);
});

test('new model picker strings have escaped Chinese translations', () => {
  const keys = [
    'Load models',
    'Refresh models',
    'Show models',
    'Hide models',
    'Loading models…',
    'No models match your search. Type a model ID manually.',
    'No models are available. Type a model ID manually.',
    'Load models to see available IDs, or type a model ID manually.',
    'Model list authentication failed. Check the API key and permissions.',
    'The endpoint does not provide a model list. Type a model ID manually.',
    'The provider is rate limiting requests. Try again later.',
    'The provider did not respond in time. Try again later.',
    'The connection changed elsewhere. Reload it and try again.',
    'Check the connection details, then try again.',
    'Could not load models from the provider. Type a model ID manually or try again.',
  ];
  for (const key of keys) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
    // Match each key character either literally or as a JSON \uXXXX escape so
    // keys such as "Loading models…" work whether the ellipsis is raw or escaped.
    const keyPattern = [...key]
      .map((char) => {
        const escaped = char.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        if (char.charCodeAt(0) < 0x80) return escaped;
        const hex = char.charCodeAt(0).toString(16).padStart(4, '0');
        return '(?:' + escaped + '|\\\\u' + hex + ')';
      })
      .join('');
    assert.match(
      localeSource,
      new RegExp('"' + keyPattern + '": "\\\\u'),
      'escaped translation for ' + key,
    );
  }
});
