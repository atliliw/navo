const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

const localeSource = read('web', 'locales', 'zh-CN.json');
const zhCN = JSON.parse(localeSource);
const manager = read('web', 'manager.js');
const editor = read('web', 'editor.js');
const apiAgent = read('web', 'api-agent.js');

test('updated browser scripts parse as valid JavaScript', () => {
  for (const [name, source] of [
    ['web/manager.js', manager],
    ['web/editor.js', editor],
    ['web/api-agent.js', apiAgent],
  ]) {
    assert.doesNotThrow(() => new Function(source), name);
  }
});

test('agent chooser translations are present and escaped at the start of the locale', () => {
  const expected = {
    'Use agent': '\u4f7f\u7528\u6b64\u667a\u80fd\u4f53',
    'Save and use': '\u4fdd\u5b58\u5e76\u4f7f\u7528',
    'Model ID supported by this endpoint': '\u6b64\u7aef\u70b9\u652f\u6301\u7684\u6a21\u578b ID',
    'Known models on this connection': '\u6b64\u8fde\u63a5\u4e2d\u5df2\u77e5\u7684\u6a21\u578b',
    'Choose a saved connection or create a new one.':
      '\u9009\u62e9\u5df2\u4fdd\u5b58\u7684\u8fde\u63a5\uff0c\u6216\u65b0\u5efa\u4e00\u4e2a\u8fde\u63a5\u3002',
  };
  for (const [key, value] of Object.entries(expected)) {
    assert.equal(zhCN[key], value, key);
  }
  const head = localeSource.slice(0, localeSource.indexOf('"Trial feedback"'));
  assert.match(head, /"Use agent": "\\u/);
  assert.match(head, /"Save and use": "\\u/);
});

test('profile cards use an explicit single-agent action', () => {
  assert.doesNotMatch(manager, /'Assign ↗'/);
  assert.match(manager, /profiles \? 'Use agent' : 'Use workflow ↗'/);
  assert.match(manager, /profiles \? compose\(p\.id\) : compose\(p\.lead, p\.id\)/);
});

test('use agent opens a new task with workflow and peer review cleared', async () => {
  const source = manager.match(/async function compose\(id, workflow\) \{[\s\S]*?\n\}/)[0];
  const make = (state) =>
    new Function(
      'config',
      'busy',
      'openSession',
      'noteTeamManual',
      'selectors',
      'peer',
      'lead',
      'reviewer',
      'flow',
      'task',
      source + '\nreturn compose;',
    )(
      state.config,
      state.busy,
      state.openSession,
      state.noteTeamManual,
      state.selectors,
      state.peer,
      state.lead,
      state.reviewer,
      state.flow,
      state.task,
    );
  const state = () => {
    const s = {
      config: {},
      busy: false,
      open: [],
      selectCalls: [],
      manual: 0,
      focused: 0,
      peer: { checked: true },
      lead: { value: 'old-lead' },
      reviewer: { value: 'old-reviewer' },
      flow: { value: 'old-workflow' },
    };
    s.openSession = async (value) => s.open.push(value);
    s.noteTeamManual = () => (s.manual += 1);
    s.selectors = (...args) => s.selectCalls.push(args);
    s.task = { focus: () => (s.focused += 1) };
    return s;
  };

  const single = state();
  await make(single)('saved-role');
  assert.deepEqual(single.open, ['']);
  assert.equal(single.manual, 1);
  assert.equal(single.peer.checked, false);
  assert.deepEqual(single.selectCalls, [['saved-role', '', '']]);
  assert.equal(single.focused, 1);

  const workflow = state();
  await make(workflow)('workflow-lead', 'workflow-1');
  assert.equal(workflow.peer.checked, true);
  assert.deepEqual(workflow.selectCalls, [['workflow-lead', 'old-reviewer', 'workflow-1']]);

  const fresh = state();
  await make(fresh)();
  assert.equal(fresh.manual, 0);
  assert.deepEqual(fresh.selectCalls, [['old-lead', 'old-reviewer', 'old-workflow']]);
});

test('registration offers Save and use only for a new enabled agent', () => {
  assert.match(editor, /saveAndUse = node\('button', t\('Save and use'\), '', actions\)/);
  assert.match(editor, /if \(isAgent && !existing\) \{/);
  assert.match(editor, /const available = on\.checked && !existing;/);
  assert.match(editor, /saveAndUse\.hidden = !available;/);
  assert.match(
    editor,
    /if \(useAfterSave && \(!isAgent \|\| existing \|\| !on\.checked\)\) return;/,
  );
  assert.match(
    editor,
    /const useSavedRole =\s*useAfterSave && isAgent && !existing && !!value && value\.enabled === true;/,
  );
  const save = editor.match(
    /async function save\(value, prepare, useAfterSave = false\) \{[\s\S]*?\n  \}/,
  )[0];
  const registry = save.indexOf("await api('registry', next)");
  const compose = save.indexOf('compose(id)');
  assert.ok(registry > 0 && compose > registry, 'compose runs only after a saved registry');
  const failure = save.slice(save.indexOf('} catch'));
  assert.doesNotMatch(failure, /compose\(/);
  assert.match(failure, /setSaving\(false\)/);
});

test('api agent hides redundant connection picker and exposes known models plus custom input', () => {
  assert.match(
    apiAgent,
    /connectionField\.hidden\s*=\s*rows\.length === 1 && rows\[0\]\.id === API_AGENT_NEW_CONNECTION;/,
  );
  assert.match(apiAgent, /modelInput\.placeholder = t\('Model ID supported by this endpoint'\);/);
  assert.match(apiAgent, /connectionModels\(id, options\.profiles \|\| \[\]\)/);
  assert.match(
    apiAgent,
    /node\('small', t\('Known models on this connection'\), 'fieldHint', knownModels\)/,
  );
  assert.match(
    apiAgent,
    /const choice = node\('button', value, 'subtle apiModelChoice', knownModelList\);/,
  );
  assert.match(apiAgent, /choice\.onclick = \(\) => \{\s*modelInput\.value = value;/);
  assert.match(apiAgent, /knownModels\.hidden = rows\.length === 0;/);
  assert.match(apiAgent, /modelInput\.type = 'text';/);
  assert.match(apiAgent, /clearSecret\(\)/);
  assert.match(apiAgent, /apiModelValidation\(modelInput\.value\)/);
});
