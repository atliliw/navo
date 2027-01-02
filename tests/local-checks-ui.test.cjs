// Focused coverage for Navo 0.7.0 local change checks: pure validation and
// outcome models, preview/confirmation flow, scoped payloads, polling,
// freshness-gated Markdown copy, cancellation, history clearing and project
// isolation.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const model = require('../web/local-checks-model.js');
const zhCN = JSON.parse(readText('web', 'locales', 'zh-CN.json'));

function readText(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function flush(rounds = 8) {
  let chain = Promise.resolve();
  for (let index = 0; index < rounds; index += 1)
    chain = chain.then(() => new Promise((resolve) => setImmediate(resolve)));
  return chain;
}

class FakeClassList {
  constructor(node) {
    this.node = node;
  }
  current() {
    return new Set(
      String(this.node.className || '')
        .split(/\s+/)
        .filter(Boolean),
    );
  }
  add(name) {
    this.node.className = [...new Set([...this.current(), name])].join(' ');
  }
  remove(name) {
    const set = this.current();
    set.delete(name);
    this.node.className = [...set].join(' ');
  }
  contains(name) {
    return this.current().has(name);
  }
  toggle(name, force) {
    const on = force === undefined ? !this.contains(name) : !!force;
    if (on) this.add(name);
    else this.remove(name);
    return on;
  }
}

class FakeNode {
  constructor(tag = 'div', doc = null) {
    this.tagName = String(tag).toUpperCase();
    this.ownerDocument = doc;
    this.id = '';
    this.className = '';
    this.classList = new FakeClassList(this);
    this.dataset = {};
    this.attributes = new Map();
    this.children = [];
    this.parentNode = null;
    this._text = '';
    this.value = '';
    this.hidden = false;
    this.disabled = false;
    this.title = '';
    this.type = '';
    this.rows = 0;
    this.placeholder = '';
    this.checked = false;
    this.selected = false;
    this.open = false;
    this.maxLength = undefined;
    this.listeners = new Map();
    this.onclick = null;
    this.oninput = null;
    this.onchange = null;
    this.ontoggle = null;
    this.onfocus = null;
    this.onblur = null;
  }
  // Mirror real DOM semantics: reading textContent includes descendants and
  // assigning it replaces any existing children.
  get textContent() {
    if (!this.children.length) return this._text;
    return this._text + this.children.map((child) => child.textContent || '').join('');
  }
  set textContent(value) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this._text = value == null ? '' : String(value);
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }
  append(...items) {
    for (const item of items) {
      if (item == null) continue;
      if (typeof item === 'string') {
        this._text += item;
        continue;
      }
      if (item.parentNode) {
        const other = item.parentNode.children;
        const index = other.indexOf(item);
        if (index >= 0) other.splice(index, 1);
      }
      this.children.push(item);
      item.parentNode = this;
    }
  }
  appendChild(item) {
    this.append(item);
    return item;
  }
  replaceChildren(...items) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this._text = '';
    this.append(...items);
  }
  remove() {
    if (!this.parentNode) return;
    const list = this.parentNode.children;
    const index = list.indexOf(this);
    if (index >= 0) list.splice(index, 1);
    this.parentNode = null;
  }
  addEventListener(type, fn) {
    const list = this.listeners.get(type) || [];
    list.push(fn);
    this.listeners.set(type, list);
  }
  dispatchEvent(event) {
    if (!event || !event.type) return false;
    if (event.type === 'click' && this.disabled) return false;
    const handler = this[`on${event.type}`];
    if (typeof handler === 'function') return handler.call(this, event);
    for (const fn of this.listeners.get(event.type) || []) fn.call(this, event);
    return true;
  }
  querySelector(selector) {
    return searchNodes(this, selector)[0] || null;
  }
  querySelectorAll(selector) {
    return searchNodes(this, selector);
  }
  focus() {}
}

function matchesSelector(node, selector) {
  if (!node || !node.tagName) return false;
  if (selector.startsWith('.'))
    return String(node.className || '')
      .split(/\s+/)
      .includes(selector.slice(1));
  if (selector.startsWith('#')) return node.id === selector.slice(1);
  return node.tagName.toLowerCase() === selector.toLowerCase();
}

function walk(node, out = []) {
  for (const child of node?.children || []) {
    out.push(child);
    walk(child, out);
  }
  return out;
}

function searchNodes(root, selector) {
  return walk(root).filter((item) => matchesSelector(item, selector));
}

function textOf(node) {
  return [node?.textContent || '', ...(node?.children || []).map(textOf)].join(' ');
}

function byClass(root, cls) {
  return searchNodes(root, '.' + cls)[0] || null;
}

function allByClass(root, cls) {
  return searchNodes(root, '.' + cls);
}

function errorFor(root, field) {
  return walk(root).find((item) => item.dataset && item.dataset.errorFor === field) || null;
}

function makeDocument() {
  const ids = new Map();
  const document = {
    readyState: 'complete',
    documentElement: { lang: 'en' },
    createElement(tag) {
      return new FakeNode(tag, document);
    },
    getElementById(id) {
      return ids.get(id) || null;
    },
  };
  return { document, ids };
}

function previewFixture(extra = {}) {
  return {
    head: 'abcdef1234567890abcdef1234567890abcdef12',
    fingerprint: 'f'.repeat(64),
    staged: ['src/a.js', 'tests/fee.test.js'],
    unstaged: [],
    untracked: ['tests/fee.test.js'],
    partial: [],
    changed: ['src/a.js', 'tests/fee.test.js'],
    tests: ['tests/fee.test.js', 'tests/old.test.js'],
    modules: ['shipping.cjs'],
    blocked: [],
    estimated_bytes: 4096,
    preview_id: 'preview-1',
    free_bytes: 5 * 1024 * 1024,
    suggested_targets: ['tests/fee.test.js'],
    suggested_case: { path: 'tests/fee.test.js', name: 'free at 100' },
    ...extra,
  };
}

function completedReport(extra = {}) {
  return {
    run_id: 'run-1',
    status: 'completed',
    head: 'abcdef1234567890abcdef1234567890abcdef12',
    fingerprint: 'f'.repeat(64),
    suite: 'node',
    targets: [],
    result: {
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
      tests: 1,
      elapsed_ms: 1234,
      detail: '',
    },
    error: '',
    cleanup_error: '',
    peak_bytes: 2048,
    ...extra,
  };
}

function createHarness(handler, options = {}) {
  const doc = makeDocument();
  const manager = doc.document.createElement('div');
  const requests = [];
  const warnings = [];
  const confirms = [];
  const timers = [];
  let clipboardText = '';
  let uuid = 0;
  const sandbox = {
    document: doc.document,
    config: {
      workspace: options.project || 'C:/project',
      tools: { node: true, cargo: true },
    },
    console,
    setTimeout: (fn, ms) => {
      timers.push({ fn, ms });
      return timers.length;
    },
    clearTimeout: () => {},
    navigator: {
      clipboard: {
        writeText: async (value) => {
          clipboardText = String(value);
        },
      },
    },
    crypto: {
      randomUUID: () => 'key-' + ++uuid,
    },
    warn: (message) => warnings.push(String(message)),
    confirm: (message) => {
      confirms.push(String(message));
      return options.confirm !== false;
    },
    api: async (apiPath, body, method) => {
      const verb = method || (body !== undefined ? 'POST' : 'GET');
      requests.push({
        path: apiPath,
        body: body === undefined ? undefined : plain(body),
        method: verb,
      });
      return handler(apiPath, body, verb);
    },
    module: { exports: {} },
  };
  vm.createContext(sandbox);
  vm.runInContext(readText('web', 'local-checks-model.js'), sandbox, {
    filename: 'web/local-checks-model.js',
  });
  const loadedModel = sandbox.module.exports;
  sandbox.module = { exports: {} };
  vm.runInContext(readText('web', 'local-checks-scope.js'), sandbox, {
    filename: 'web/local-checks-scope.js',
  });
  const loadedScope = sandbox.module.exports;
  sandbox.module = { exports: {} };
  vm.runInContext(readText('web', 'local-checks-repair.js'), sandbox, {
    filename: 'web/local-checks-repair.js',
  });
  const loadedRepair = sandbox.module.exports;
  sandbox.module = { exports: {} };
  vm.runInContext(readText('web', 'local-checks.js'), sandbox, {
    filename: 'web/local-checks.js',
  });
  const ui = sandbox.module.exports;
  return {
    sandbox,
    doc,
    manager,
    model: loadedModel,
    scope: loadedScope,
    ui,
    requests,
    warnings,
    confirms,
    timers,
    getClipboard: () => clipboardText,
    setClipboard: (value) => {
      clipboardText = value;
    },
  };
}

function setValue(node, value) {
  node.value = value;
  if (typeof node.oninput === 'function') node.oninput();
  else if (typeof node.onchange === 'function') node.onchange();
}

function changeSelect(node, value) {
  node.value = value;
  if (typeof node.onchange === 'function') return node.onchange();
  return undefined;
}

function press(node) {
  assert.ok(node, 'expected a clickable node');
  return node.onclick ? node.onclick() : undefined;
}

// --- Pure model -----------------------------------------------------------

test('snapshot normalization and safe input validation reject unsafe input', () => {
  const preview = model.normalizePreview({
    head: ' abc ',
    fingerprint: 'f'.repeat(64),
    staged: [' tests/a.test.js ', 'tests/a.test.js'],
    tests: ['tests/a.test.js'],
    modules: ['shipping.cjs'],
    estimated_bytes: 2048,
    preview_id: 'p1',
    free_bytes: 1024,
    suggested_targets: ['../escape', 'tests/a.test.js'],
    suggested_case: { path: 'tests/a.test.js', name: 'free at 100' },
  });
  assert.equal(preview.head, 'abc');
  assert.deepEqual(preview.staged, ['tests/a.test.js']);
  assert.deepEqual(preview.suggested_targets, ['tests/a.test.js']);
  assert.equal(preview.suggested_case.path, 'tests/a.test.js');
  assert.equal(model.safeRelativePath('../escape'), '');
  assert.equal(model.safeRelativePath('C:/secret.txt'), '');
  assert.equal(model.safeRelativePath('/abs/path.js'), '');
  assert.equal(model.safeRelativePath('tests/fee.test.js'), 'tests/fee.test.js');
  assert.equal(model.safeModulePath('shipping.js'), '');
  assert.equal(model.safeModulePath('shipping.cjs'), 'shipping.cjs');
  assert.equal(model.safeCargoTarget('shipping:boundary'), 'shipping:boundary');
  assert.equal(model.safeCargoTarget('shipping'), '');
  assert.equal(model.safeCargoTarget('shipping:a:b'), '');
  assert.equal(model.safeCargoTarget('--bad:test'), '');
  assert.equal(model.validExportName('fee'), true);
  assert.equal(model.validExportName('fee;alert(1)'), false);
  assert.equal(model.validExportName('default'), true);
});

test('JSON sample parsing is data-only and bounded', () => {
  assert.equal(model.parseJsonInput('[100]', { mustArray: true }).ok, true);
  assert.deepEqual(model.parseJsonInput('[100, {"a": 1}]', { mustArray: true }).value, [
    100,
    { a: 1 },
  ]);
  assert.equal(
    model.parseJsonInput('{"a":1}', { mustArray: true }).errorKey,
    'Arguments must be a JSON array.',
  );
  assert.equal(model.parseJsonInput('fee(100)', { mustArray: true }).errorKey, 'Enter valid JSON.');
  assert.equal(
    model.parseJsonInput('', { mustArray: true }).errorKey,
    'Enter a JSON array of arguments.',
  );
  assert.equal(
    model.parseJsonInput('', { mustArray: false }).errorKey,
    'Enter an expected JSON value.',
  );
  assert.equal(model.parseJsonInput('0', { mustArray: false }).ok, true);
  assert.equal(model.parseJsonInput('null', { mustArray: false }).ok, true);
  assert.equal(model.parseJsonInput('undefined', { mustArray: false }).ok, false);
  assert.equal(
    model.parseJsonInput('['.repeat(20) + ']'.repeat(20), { mustArray: true }).ok,
    false,
  );
  assert.equal(
    model.parseJsonInput('"' + 'a'.repeat(model.MAX_JSON_CHARS + 1) + '"', { mustArray: false })
      .errorKey,
    'JSON value is too large.',
  );
});

test('selection builder enforces scoped Node/Cargo shapes and XOR sources', () => {
  const preview = previewFixture();
  const regression = model.buildSelection(
    {
      suite: 'node',
      mode: 'regression',
      casePath: 'tests/fee.test.js',
      caseName: 'free at 100',
      guards: ['tests/old.test.js'],
      module: 'shipping.cjs',
      exportName: '',
      argsText: '',
      expectedText: '',
      cargoTarget: '',
    },
    preview,
  );
  assert.equal(regression.valid, true);
  assert.deepEqual(regression.selection, {
    suite: 'node',
    targets: ['tests/old.test.js'],
    regression: { path: 'tests/fee.test.js', name: 'free at 100' },
    sample: null,
  });

  const sample = model.buildSelection(
    {
      suite: 'node',
      mode: 'sample',
      casePath: '',
      caseName: '',
      guards: ['tests/old.test.js'],
      module: 'shipping.cjs',
      exportName: 'fee',
      argsText: '[100]',
      expectedText: '0',
      cargoTarget: '',
    },
    preview,
  );
  assert.equal(sample.valid, true);
  assert.equal(sample.selection.regression, null);
  assert.deepEqual(sample.selection.sample, {
    module: 'shipping.cjs',
    export: 'fee',
    args: [100],
    expected: 0,
  });
  assert.deepEqual(sample.selection.targets, ['tests/old.test.js']);
  assert.match(
    model.sampleAssertionText({
      module: 'shipping.cjs',
      exportName: 'fee',
      argsText: '[100]',
      expectedText: '0',
    }),
    /assert\.deepStrictEqual\(require\('\.\/shipping\.cjs'\)\.fee\(\.\.\.\[100\]\), 0\)/,
  );

  const badSample = model.buildSelection(
    {
      suite: 'node',
      mode: 'sample',
      module: 'other.cjs',
      exportName: 'fee',
      argsText: '[1',
      expectedText: '',
    },
    preview,
  );
  assert.equal(badSample.valid, false);
  assert.equal(badSample.errors.module, 'Choose a .cjs module from the preview.');
  assert.equal(badSample.errors.args, 'Enter valid JSON.');
  assert.equal(badSample.errors.expected, 'Enter an expected JSON value.');

  const badRegression = model.buildSelection(
    {
      suite: 'node',
      mode: 'regression',
      casePath: 'tests/missing.test.js',
      caseName: 'x',
      guards: ['../evil'],
    },
    preview,
  );
  assert.equal(badRegression.valid, false);
  assert.equal(badRegression.errors.casePath, 'Choose a test file from the preview.');
  assert.equal(badRegression.errors.guards, 'Protected test is not in the preview list.');

  const cargo = model.buildSelection(
    { suite: 'cargo', mode: 'targeted', cargoTarget: 'shipping:boundary' },
    preview,
  );
  assert.equal(cargo.valid, true);
  assert.deepEqual(cargo.selection, {
    suite: 'cargo',
    targets: ['shipping:boundary'],
    regression: null,
    sample: null,
  });
  const badCargo = model.buildSelection(
    { suite: 'cargo', mode: 'targeted', cargoTarget: 'shipping' },
    preview,
  );
  assert.equal(badCargo.valid, false);
  assert.ok(badCargo.errors.cargoTarget);
});

test('defaults follow suggestions and never restore sample arguments', () => {
  const preview = previewFixture({
    tests: ['tests/fee.test.js', 'tests/old.test.js'],
    suggested_targets: ['tests/old.test.js'],
    suggested_case: { path: 'tests/fee.test.js', name: 'free at 100' },
  });
  const form = model.defaultForm(preview, null);
  assert.equal(form.suite, 'node');
  assert.equal(form.mode, 'regression');
  assert.equal(form.casePath, 'tests/fee.test.js');
  assert.equal(form.caseName, 'free at 100');
  assert.deepEqual(form.guards, ['tests/old.test.js']);

  const sampleDefaults = model.defaultForm(
    previewFixture({
      tests: [],
      modules: ['shipping.cjs'],
      suggested_targets: [],
      suggested_case: null,
    }),
    {
      suite: 'node',
      mode: 'sample',
      targets: [],
      module: 'shipping.cjs',
      exportName: 'fee',
      argsText: '[999]',
      expectedText: '123',
    },
  );
  assert.equal(sampleDefaults.mode, 'sample');
  assert.equal(sampleDefaults.module, 'shipping.cjs');
  assert.equal(sampleDefaults.exportName, 'fee');
  assert.equal(sampleDefaults.argsText, '');
  assert.equal(sampleDefaults.expectedText, '');
});

test('preview start blockers explain no commit, staged-only and blocked cases', () => {
  assert.match(model.startBlockReason(previewFixture({ preview_id: '' })), /Preview/);
  assert.match(model.startBlockReason(previewFixture({ head: '' })), /No commit found/);
  assert.match(
    model.startBlockReason(
      previewFixture({
        changed: [],
        staged: ['src/a.js'],
        unstaged: [],
        untracked: [],
        partial: [],
      }),
    ),
    /Only the staged area has changes/,
  );
  assert.match(
    model.startBlockReason(
      previewFixture({ changed: [], staged: [], unstaged: [], untracked: [], partial: [] }),
    ),
    /No local changes/,
  );
  assert.match(model.startBlockReason(previewFixture({ blocked: ['unsafe path'] })), /blockers/);
  assert.equal(model.startBlockReason(previewFixture()), '');
});

test('result outcomes never upgrade mismatched or protected-failed evidence', () => {
  assert.equal(
    model.effectiveOutcome({
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
    }),
    'fixed',
  );
  assert.equal(
    model.effectiveOutcome({
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: false,
    }),
    'protected_failed',
  );
  assert.equal(
    model.effectiveOutcome({
      outcome: 'fixed',
      before: 'passed',
      after: 'passed',
      protected_passed: true,
    }),
    'inconclusive',
  );
  assert.equal(
    model.effectiveOutcome({
      outcome: 'sample_only',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: null,
    }),
    'sample_only',
  );
  assert.equal(
    model.effectiveOutcome({ outcome: 'not_reproduced', before: 'passed', after: 'passed' }),
    'not_reproduced',
  );
  assert.equal(
    model.effectiveOutcome({
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
    }),
    'still_failing',
  );
  assert.equal(
    model.effectiveOutcome({ outcome: 'regressed', before: 'passed', after: 'assertion_failed' }),
    'regressed',
  );
  assert.equal(
    model.effectiveOutcome({
      outcome: 'target_passed',
      before: 'not_run',
      after: 'passed',
      protected_passed: false,
    }),
    'protected_failed',
  );
  assert.equal(
    model.outcomeModel({
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
    }).tone,
    'pass',
  );
});

test('Markdown summary stays minimal and omits sample data and absolute paths', () => {
  const report = completedReport({
    targets: ['tests/old.test.js'],
    result: {
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 1234,
      detail: 'internal detail',
    },
  });
  const meta = {
    mode: 'sample',
    suite: 'node',
    targets: ['tests/old.test.js'],
    sample: { module: 'shipping.cjs', export: 'fee' },
    regression: null,
    cargoTarget: '',
  };
  const markdown = model.markdownSummary(report, meta);
  assert.match(markdown, /Snapshot: f{12}/);
  assert.match(markdown, /Baseline: abcdef1/);
  assert.match(markdown, /Runner: Node\.js/);
  assert.match(markdown, /Scope: Input\/output sample: shipping\.cjs · fee/);
  assert.match(markdown, /Protected tests: tests\/old\.test\.js/);
  assert.match(markdown, /Result: Reproduced and fixed/);
  assert.match(markdown, /Before \(HEAD\): Assertion failed/);
  assert.match(markdown, /After \(current\): Passed/);
  assert.match(markdown, /Protected tests: Passed/);
  assert.match(markdown, /Unchecked:/);
  assert.doesNotMatch(markdown, /\[100\]/);
  assert.doesNotMatch(markdown, /C:\/|C:\\/);
  assert.doesNotMatch(markdown, /internal detail/);

  const cargoMarkdown = model.markdownSummary(
    completedReport({
      suite: 'cargo',
      targets: ['shipping:boundary'],
      result: {
        outcome: 'target_passed',
        before: 'not_run',
        after: 'passed',
        protected_passed: null,
        tests: 1,
        elapsed_ms: 10,
        detail: '',
      },
    }),
    {
      mode: 'targeted',
      suite: 'cargo',
      cargoTarget: 'shipping:boundary',
      targets: ['shipping:boundary'],
    },
  );
  assert.match(cargoMarkdown, /Runner: Cargo/);
  assert.match(cargoMarkdown, /Cargo target: shipping:boundary/);
  assert.match(cargoMarkdown, /Result: Target passed/);
});

// --- UI flow --------------------------------------------------------------

test('preview shows staging warnings and suggestions, then runs only the confirmed scope', async () => {
  let freshness = { fresh: true };
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') return previewFixture();
    if (apiPath === 'local-checks' && verb === 'POST')
      return { run_id: 'run-1', status: 'running' };
    if (apiPath === 'local-checks/run-1' && verb === 'GET') return completedReport();
    if (apiPath === 'local-checks/run-1/freshness' && verb === 'POST') return freshness;
    return {};
  });
  const { ui, manager, requests, warnings, doc } = harness;
  ui.mount(manager);
  await flush();
  assert.equal(
    requests.some((item) => item.path === 'local-checks/preview'),
    false,
    'mounting never starts a preview or test run automatically',
  );
  const previewButton = byClass(manager, 'localChecksPreviewAction');
  assert.ok(previewButton);
  press(previewButton);
  await flush();
  assert.equal(requests.filter((item) => item.path === 'local-checks/preview').length, 1);
  assert.deepEqual(requests.find((item) => item.path === 'local-checks/preview').body, {
    project: 'C:/project',
  });
  const previewText = textOf(manager);
  assert.match(previewText, /Compares the final contents on disk with HEAD/);
  assert.match(previewText, /not the same as committing only the staged area/);
  assert.match(previewText, /Suggested case: free at 100 in tests\/fee\.test\.js/);
  assert.match(previewText, /Available Node tests/);
  const casePath = byClass(manager, 'localChecksCasePath');
  const caseName = byClass(manager, 'localChecksCaseName');
  assert.equal(casePath.value, 'tests/fee.test.js');
  assert.equal(caseName.value, 'free at 100');
  const guardItems = allByClass(manager, 'localChecksGuardItem');
  assert.equal(guardItems.length, 1);
  assert.equal(guardItems[0].dataset.path, 'tests/old.test.js');
  const start = byClass(manager, 'localChecksStart');
  assert.equal(start.disabled, true, 'start requires explicit confirmation');
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  assert.equal(start.disabled, false);

  // Double click before the response resolves must start exactly one run.
  press(start);
  press(start);
  await flush();
  const starts = requests.filter((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.equal(starts.length, 1);
  assert.equal(starts[0].body.project, 'C:/project');
  assert.equal(starts[0].body.preview_id, 'preview-1');
  assert.match(starts[0].body.idempotency_key, /^key-/);
  assert.deepEqual(starts[0].body.selection, {
    suite: 'node',
    targets: [],
    regression: { path: 'tests/fee.test.js', name: 'free at 100' },
    sample: null,
  });
  assert.equal(
    starts.some((item) => /full|workspace|--test$/i.test(JSON.stringify(item.body))),
    false,
  );

  const result = byClass(manager, 'localChecksResult');
  assert.ok(result);
  assert.equal(result.dataset.outcome, 'fixed');
  assert.equal(result.dataset.status, 'completed');
  assert.match(textOf(result), /Reproduced and fixed/);
  assert.equal(byClass(result, 'localChecksBeforeStatus').textContent, 'Assertion failed');
  assert.equal(byClass(result, 'localChecksAfterStatus').textContent, 'Passed');
  assert.match(textOf(byClass(result, 'localChecksProtected')), /Passed/);
  assert.match(textOf(byClass(result, 'localChecksUncovered')), /full test suite was not run/);
  assert.ok(byClass(result, 'localChecksFreshness').classList.contains('fresh'));
  assert.equal(
    requests.filter((item) => item.path === 'local-checks/run-1/freshness').length >= 1,
    true,
  );
  const markdownPreview = byClass(result, 'localChecksMarkdown');
  assert.ok(markdownPreview);
  assert.match(markdownPreview.textContent, /Existing test: tests\/fee\.test\.js · free at 100/);
  assert.doesNotMatch(markdownPreview.textContent, /C:\/project/);

  const copy = byClass(result, 'localChecksCopy');
  assert.equal(copy.disabled, false);
  const clipboardBefore = harness.getClipboard();
  assert.equal(clipboardBefore, '');
  assert.equal(copy.disabled, false);
  press(copy);
  await flush();
  assert.match(harness.getClipboard(), /Local change verification/);
  assert.match(harness.getClipboard(), /Result: Reproduced and fixed/);
  assert.ok(warnings.includes('Copied'));
  const copiedButton = byClass(byClass(manager, 'localChecksResult'), 'localChecksCopy');
  assert.equal(copiedButton.textContent, 'Copied');
  const copiedText = harness.getClipboard();

  // A changed snapshot blocks copying as current until re-verified.
  freshness = { fresh: false };
  press(copiedButton);
  await flush();
  const staleResult = byClass(manager, 'localChecksResult');
  assert.ok(byClass(staleResult, 'localChecksStale'));
  assert.match(textOf(staleResult), /Your files changed after this run/);
  assert.equal(byClass(staleResult, 'localChecksCopy').disabled, true);
  assert.equal(harness.getClipboard(), copiedText);
  assert.ok(byClass(manager, 'localChecksRecheck'));
});

test('partial staging warning is prominent and switching projects drops authorization', async () => {
  let resolvePreview = null;
  const harness = createHarness((apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      if (harness.sandbox.config.workspace === 'C:/project') {
        return new Promise((resolve) => {
          resolvePreview = () => resolve(previewFixture({ partial: ['tests/fee.test.js'] }));
        });
      }
      return previewFixture({
        preview_id: 'preview-other',
        suggested_case: null,
        suggested_targets: [],
      });
    }
    return {};
  });
  const { ui, manager, doc, sandbox } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush(0);
  // Switch projects before the first preview resolves. The stale reply must
  // not populate the new project's panel or keep its confirmation.
  sandbox.config.workspace = 'C:/other';
  const otherManager = doc.document.createElement('div');
  ui.mount(otherManager);
  await flush();
  resolvePreview();
  await flush();
  assert.equal(ui.state.project, 'C:/other');
  assert.equal(ui.state.preview, null);
  assert.equal(ui.state.confirm, false);
  const text = textOf(otherManager);
  assert.doesNotMatch(text, /free at 100/);
  assert.match(text, /Preview local changes/);
  assert.equal(allByClass(otherManager, 'localChecksPartial').length, 0);

  // A fresh partial preview is highlighted before running.
  sandbox.config.workspace = 'C:/project';
  const resumeManager = doc.document.createElement('div');
  ui.mount(resumeManager);
  await flush();
  press(byClass(resumeManager, 'localChecksPreviewAction'));
  await flush(0);
  resolvePreview();
  await flush();
  const partial = byClass(resumeManager, 'localChecksPartial');
  assert.ok(partial);
  assert.match(textOf(partial), /Staged and then edited again/);
  assert.match(textOf(partial), /tests\/fee\.test\.js/);
  assert.match(textOf(partial), /Only the final disk contents are verified/);
});

test('staged-only, blocked and no-commit previews explain why they cannot run', async () => {
  let nextPreview = previewFixture({
    changed: [],
    staged: ['src/a.js'],
    unstaged: [],
    untracked: [],
    partial: [],
  });
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') return nextPreview;
    return {};
  });
  const { ui, manager } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  assert.match(
    textOf(byClass(manager, 'localChecksBlockNote')),
    /Only the staged area has changes/,
  );
  assert.equal(byClass(manager, 'localChecksForm'), null);
  assert.equal(byClass(manager, 'localChecksStart'), null);

  ui.state.preview = null;
  nextPreview = previewFixture({ blocked: ['unsafe symlink: link.js'] });
  ui._internals.render();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const blocked = byClass(manager, 'localChecksBlocked');
  assert.ok(blocked);
  assert.match(textOf(blocked), /unsafe symlink: link\.js/);
  assert.equal(byClass(manager, 'localChecksForm'), null);

  ui.state.preview = null;
  nextPreview = previewFixture({ head: '' });
  ui._internals.render();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  assert.match(textOf(byClass(manager, 'localChecksBlockNote')), /No commit found/);
});

test('sample mode previews the assertion, rejects expressions and sends parsed JSON', async () => {
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST')
      return previewFixture({
        tests: [],
        modules: ['shipping.cjs'],
        suggested_targets: [],
        suggested_case: null,
      });
    if (apiPath === 'local-checks' && verb === 'POST') return { run_id: 'run-s', status: 'queued' };
    if (apiPath === 'local-checks/run-s' && verb === 'GET')
      return completedReport({
        run_id: 'run-s',
        result: {
          outcome: 'sample_only',
          before: 'assertion_failed',
          after: 'passed',
          protected_passed: null,
          tests: 1,
          elapsed_ms: 90,
          detail: '',
        },
      });
    if (apiPath === 'local-checks/run-s/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  assert.equal(byClass(manager, 'localChecksMode').value, 'sample');
  assert.equal(byClass(manager, 'localChecksModule').value, 'shipping.cjs');
  assert.equal(byClass(manager, 'localChecksStart').disabled, true);
  // Re-query controls before each edit because validation may re-render the form.
  setValue(byClass(manager, 'localChecksArgs'), '{bad');
  assert.equal(textOf(errorFor(manager, 'args')), 'Enter valid JSON.');
  setValue(byClass(manager, 'localChecksExport'), 'fee;alert(1)');
  assert.match(textOf(errorFor(manager, 'exportName')), /named function export/);
  setValue(byClass(manager, 'localChecksExport'), 'fee');
  assert.equal(textOf(errorFor(manager, 'exportName')), '');
  setValue(byClass(manager, 'localChecksArgs'), '[100]');
  setValue(byClass(manager, 'localChecksExpected'), '0');
  assert.match(
    byClass(manager, 'localChecksAssertion').textContent,
    /assert\.deepStrictEqual\(require\('\.\/shipping\.cjs'\)\.fee\(\.\.\.\[100\]\), 0\)/,
  );
  assert.equal(byClass(manager, 'localChecksStart').disabled, true);
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  assert.equal(byClass(manager, 'localChecksStart').disabled, false);
  press(byClass(manager, 'localChecksStart'));
  await flush();
  const start = requests.find((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.ok(start);
  assert.deepEqual(start.body.selection, {
    suite: 'node',
    targets: [],
    regression: null,
    sample: { module: 'shipping.cjs', export: 'fee', args: [100], expected: 0 },
  });
  const result = byClass(manager, 'localChecksResult');
  assert.equal(result.dataset.outcome, 'sample_only');
  assert.match(textOf(result), /Sample changed from failing to passing/);
  assert.match(textOf(result), /Other project behavior was not checked/);
});

test('Cargo targeted mode requires package:test and never claims a fix', async () => {
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST')
      return previewFixture({
        tests: [],
        modules: [],
        suggested_targets: [],
        suggested_case: null,
      });
    if (apiPath === 'local-checks' && verb === 'POST') return { run_id: 'run-c', status: 'queued' };
    if (apiPath === 'local-checks/run-c' && verb === 'GET')
      return completedReport({
        run_id: 'run-c',
        suite: 'cargo',
        targets: ['shipping:boundary'],
        result: {
          outcome: 'target_passed',
          before: 'not_run',
          after: 'passed',
          protected_passed: null,
          tests: 1,
          elapsed_ms: 40,
          detail: '',
        },
      });
    if (apiPath === 'local-checks/run-c/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const suite = byClass(manager, 'localChecksSuite');
  changeSelect(suite, 'cargo');
  assert.ok(byClass(manager, 'localChecksCargo'));
  assert.equal(byClass(manager, 'localChecksRegression'), null);
  assert.equal(byClass(manager, 'localChecksSample'), null);
  // Re-query the input because validation may re-render the form.
  setValue(byClass(manager, 'localChecksCargoTarget'), 'shipping');
  assert.match(textOf(errorFor(manager, 'cargoTarget')), /package:test/);
  setValue(byClass(manager, 'localChecksCargoTarget'), 'shipping:boundary');
  const text = textOf(byClass(manager, 'localChecksScope'));
  assert.match(text, /no before\/after comparison/);
  assert.match(text, /full workspace suite will not run/);
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  press(byClass(manager, 'localChecksStart'));
  await flush();
  const start = requests.find((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.ok(start);
  assert.deepEqual(start.body.selection, {
    suite: 'cargo',
    targets: ['shipping:boundary'],
    regression: null,
    sample: null,
  });
  const result = byClass(manager, 'localChecksResult');
  assert.equal(result.dataset.outcome, 'target_passed');
  assert.match(textOf(result), /Target passed/);
  assert.match(textOf(result), /No before\/after comparison/);
  assert.doesNotMatch(textOf(result), /Reproduced and fixed/);
});

test('active runs poll, cancel and never turn into a green result', async () => {
  let cancelled = false;
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') return previewFixture();
    if (apiPath === 'local-checks' && verb === 'POST')
      return { run_id: 'run-live', status: 'queued' };
    if (apiPath === 'local-checks/run-live' && verb === 'GET') {
      if (cancelled)
        return completedReport({
          run_id: 'run-live',
          status: 'cancelled',
          result: null,
          error: '',
        });
      return {
        run_id: 'run-live',
        status: 'running',
        head: previewFixture().head,
        fingerprint: previewFixture().fingerprint,
        suite: 'node',
        targets: [],
        result: null,
        error: '',
        cleanup_error: '',
        peak_bytes: 1024,
      };
    }
    if (apiPath === 'local-checks/run-live/cancel' && verb === 'POST') {
      cancelled = true;
      return { run_id: 'run-live', status: 'cancelled', result: null };
    }
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  press(byClass(manager, 'localChecksStart'));
  await flush();
  const runCard = byClass(manager, 'localChecksResult');
  assert.equal(runCard.dataset.status, 'running');
  assert.match(textOf(runCard), /Running selected tests/);
  assert.match(textOf(runCard), /Cancelled runs never count as passed/);
  const cancel = byClass(manager, 'localChecksCancel');
  assert.ok(cancel);
  press(cancel);
  await flush();
  const cancelledCard = byClass(manager, 'localChecksResult');
  assert.equal(cancelledCard.dataset.status, 'cancelled');
  assert.equal(cancelledCard.dataset.outcome, undefined);
  assert.match(textOf(cancelledCard), /This run was cancelled/);
  assert.equal(byClass(cancelledCard, 'localChecksCopy'), null);
  assert.equal(
    requests.some((item) => item.path === 'local-checks/run-live/cancel'),
    true,
  );
});

test('history opens stale reports and clear history deletes each saved report', async () => {
  let rows = [
    completedReport({ run_id: 'hist-1' }),
    completedReport({ run_id: 'hist-2', status: 'failed', result: null }),
  ];
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return rows.slice();
    if (apiPath === 'local-checks/hist-1/freshness') return { fresh: false };
    if (apiPath === 'local-checks/hist-1' && verb === 'DELETE') {
      rows = rows.filter((row) => row.run_id !== 'hist-1');
      return { ok: true };
    }
    if (apiPath === 'local-checks/hist-2' && verb === 'DELETE') {
      rows = rows.filter((row) => row.run_id !== 'hist-2');
      return { ok: true };
    }
    return {};
  });
  const { ui, manager, requests, confirms } = harness;
  ui.mount(manager);
  await flush();
  assert.equal(allByClass(manager, 'localChecksHistoryItem').length, 2);
  const open = allByClass(manager, 'localChecksHistoryOpen')[0];
  press(open);
  await flush();
  const result = byClass(manager, 'localChecksResult');
  assert.ok(result);
  assert.equal(result.dataset.runId, 'hist-1');
  assert.ok(byClass(result, 'localChecksStale'));
  assert.equal(byClass(result, 'localChecksCopy').disabled, true);

  press(byClass(manager, 'localChecksClearHistory'));
  await flush();
  assert.equal(confirms.length, 1);
  const deletes = requests.filter((item) => item.method === 'DELETE');
  assert.deepEqual(deletes.map((item) => item.path).sort(), [
    'local-checks/hist-1',
    'local-checks/hist-2',
  ]);
  assert.equal(allByClass(manager, 'localChecksHistoryItem').length, 0);
  assert.match(textOf(manager), /No saved local checks for this project/);
  assert.equal(byClass(manager, 'localChecksResult'), null);
});

// --- Integration and guardrails ------------------------------------------

test('local checks are bundled, English-only, safe and translated', () => {
  const uiSource = readText('web', 'local-checks.js');
  const modelSource = readText('web', 'local-checks-model.js');
  const cssSource = readText('web', 'local-checks.css');
  for (const [name, source] of [
    ['local-checks.js', uiSource],
    ['local-checks-model.js', modelSource],
    ['local-checks.css', cssSource],
  ]) {
    assert.doesNotMatch(source, /[\u4e00-\u9fff]/, name);
    assert.doesNotMatch(source, /innerHTML|new Function|\beval\(/, name);
  }
  const assets = readText('src', 'app', 'assets.rs');
  assert.ok(assets.includes('web/local-checks-model.js'));
  assert.ok(assets.includes('web/local-checks.js'));
  assert.ok(assets.includes('web/local-checks.css'));
  assert.ok(assets.indexOf('web/delivery.js') < assets.indexOf('web/local-checks-model.js'));
  assert.ok(assets.indexOf('web/local-checks-model.js') < assets.indexOf('web/local-checks.js'));
  const delivery = readText('web', 'delivery.js');
  assert.ok(delivery.includes('LocalChecks.mount'));
  assert.ok(delivery.includes('function deliveryPage'));
  const projects = readText('web', 'projects.js');
  assert.ok(projects.includes('localChecksShortcut'));
  assert.ok(projects.includes("'Verify local changes'"));
  // Every literal key used by the new UI or model exists in zh-CN.
  const keys = new Set();
  for (const match of uiSource.matchAll(/\b(?:t|format)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g))
    keys.add(match[1]);
  for (const source of [uiSource, modelSource]) {
    for (const match of source.matchAll(
      /\b(?:translate|formatKey)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g,
    ))
      keys.add(match[1]);
  }
  for (const key of keys) assert.equal(typeof zhCN[key], 'string', key);
  assert.match(cssSource, /@media \(max-width: 650px\)/);
  assert.match(cssSource, /localChecksPartial/);
  assert.match(cssSource, /localChecksResult/);
  assert.match(cssSource, /prefers-reduced-motion/);
});
