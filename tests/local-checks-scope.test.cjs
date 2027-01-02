// Focused coverage for Navo 0.8.0 local check scopes: source capability
// checks (including fail-safe legacy servers), worktree/staged-area diff
// hints, source switching previews, staged-area runs and explicit commit
// matching.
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
    this.open = false;
    this.listeners = new Map();
    this.onclick = null;
    this.oninput = null;
    this.onchange = null;
    this.ontoggle = null;
  }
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

function press(node) {
  assert.ok(node, 'expected a clickable node');
  return node.onclick ? node.onclick() : undefined;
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
    source: 'worktree',
    staged: [],
    unstaged: ['src/a.js'],
    untracked: [],
    partial: [],
    changed: ['src/a.js'],
    tests: ['tests/fee.test.js', 'tests/old.test.js'],
    modules: ['shipping.cjs'],
    blocked: [],
    estimated_bytes: 4096,
    preview_id: 'preview-1',
    free_bytes: 5 * 1024 * 1024,
    suggested_targets: ['tests/fee.test.js'],
    suggested_case: { path: 'tests/fee.test.js', name: 'free at 100' },
    comparison: {
      worktree_only: ['src/a.js'],
      index_only: [],
      different: [],
      identical: false,
      unavailable: null,
    },
    ...extra,
  };
}

function reportFixture(extra = {}) {
  return {
    run_id: 'run-1',
    status: 'completed',
    head: 'abcdef1234567890abcdef1234567890abcdef12',
    fingerprint: 'f'.repeat(64),
    source: 'index',
    verified_tree: '1'.repeat(40),
    last_commit_match: null,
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

function createHarness(handler) {
  const doc = makeDocument();
  const manager = doc.document.createElement('div');
  const requests = [];
  const sandbox = {
    document: doc.document,
    config: { workspace: 'C:/project', tools: { node: true, cargo: true } },
    console,
    setTimeout: () => 1,
    clearTimeout: () => {},
    navigator: { clipboard: { writeText: async () => {} } },
    crypto: { randomUUID: () => 'key-' + requests.length },
    warn: () => {},
    confirm: () => true,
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
  sandbox.module = { exports: {} };
  vm.runInContext(readText('web', 'local-checks-scope.js'), sandbox, {
    filename: 'web/local-checks-scope.js',
  });
  sandbox.module = { exports: {} };
  vm.runInContext(readText('web', 'local-checks.js'), sandbox, {
    filename: 'web/local-checks.js',
  });
  return { sandbox, doc, manager, ui: sandbox.module.exports, requests };
}

// --- Pure models -----------------------------------------------------------

test('source, comparison, report scope and commit match normalize safely', () => {
  assert.equal(model.normalizeSource('index'), 'index');
  assert.equal(model.normalizeSource('other'), 'worktree');
  const preview = model.normalizePreview(previewFixture());
  assert.equal(preview.source, 'worktree');
  assert.equal(preview.comparison.available, true);
  assert.equal(preview.comparison.identical, false);
  assert.deepEqual(preview.comparison.worktree_only, ['src/a.js']);
  const legacy = model.normalizePreview(
    previewFixture({ source: undefined, comparison: undefined }),
  );
  assert.equal(legacy.source, 'worktree');
  assert.equal(legacy.source_recorded, false);
  assert.equal(legacy.comparison.available, false);

  const index = model.normalizePreview(
    previewFixture({
      source: 'index',
      changed: ['tests/fee.test.js'],
      staged: ['tests/fee.test.js'],
      unstaged: [],
      comparison: { worktree_only: ['src/a.js'], index_only: [], different: [], identical: false },
    }),
  );
  assert.equal(index.source, 'index');
  assert.equal(model.startBlockReason(index, 'index'), '');
  assert.match(
    model.startBlockReason(
      model.normalizePreview(previewFixture({ source: 'index', changed: [] })),
      'index',
    ),
    /No staged changes/,
  );

  const legacyReport = model.normalizeReport(
    reportFixture({ source: undefined, verified_tree: undefined }),
  );
  assert.equal(legacyReport.source, 'worktree');
  assert.equal(legacyReport.source_recorded, false);
  assert.equal(model.commitMatchEligible(legacyReport), false);
  const indexReport = model.normalizeReport(reportFixture());
  assert.equal(indexReport.source, 'index');
  assert.equal(model.commitMatchEligible(indexReport), true);
  assert.equal(
    model.commitMatchEligible(model.normalizeReport(reportFixture({ verified_tree: 'nope' }))),
    false,
  );
  const match = model.normalizeCommitMatch({
    status: 'matched',
    commit: 'a'.repeat(40),
    base: 'b'.repeat(40),
    tree_matches: true,
    parent_matches: true,
    changed_paths: ['../escape', 'src/b.js'],
  });
  assert.equal(match.status, 'matched');
  assert.deepEqual(match.changed_paths, ['src/b.js']);
  assert.equal(model.normalizeCommitMatch({ status: 'weird' }).status, 'unsupported');
});

test('Markdown adds source and match lines without upgrading the original result', () => {
  const sampleOnly = model.markdownSummary(
    reportFixture({
      result: {
        outcome: 'sample_only',
        before: 'assertion_failed',
        after: 'passed',
        protected_passed: null,
        tests: 1,
        elapsed_ms: 10,
        detail: '',
      },
      last_commit_match: {
        status: 'matched',
        commit: 'c'.repeat(40),
        base: 'd'.repeat(40),
        tree_matches: true,
        parent_matches: true,
        changed_paths: [],
      },
    }),
    null,
  );
  assert.match(sampleOnly, /Source: Staged area \(index\)/);
  assert.match(sampleOnly, /Result: Sample changed from failing to passing/);
  assert.match(
    sampleOnly,
    /Commit check: Commit ccccccc matches the verified staged version at check time\./,
  );
  assert.match(sampleOnly, /The original verification result is unchanged\./);
  assert.doesNotMatch(sampleOnly, /CI passed|all requirements/);
});

// --- Scope helpers ---------------------------------------------------------

test('preview capability fails safe for legacy servers and source mismatches', () => {
  const scope = require('../web/local-checks-scope.js');
  const legacy = scope.previewCapability({ head: 'abc' }, 'worktree');
  assert.equal(legacy.supported, true);
  assert.equal(legacy.legacy, true);

  const downgraded = scope.previewCapability({ head: 'abc' }, 'index');
  assert.equal(downgraded.supported, false);
  assert.match(downgraded.reasonKey, /does not support staged-area verification/);

  const mismatched = scope.previewCapability({ source: 'worktree' }, 'index');
  assert.equal(mismatched.supported, false);

  const current = scope.previewCapability({ source: 'index' }, 'index');
  assert.equal(current.supported, true);
  assert.equal(current.legacy, false);
});

test('delivery gap hints cover staged-only tests, missing implementation and unstaged tests', () => {
  const scope = require('../web/local-checks-scope.js');
  const onlyTests = model.normalizePreview(
    previewFixture({
      source: 'index',
      changed: ['tests/fee.test.js'],
      comparison: { worktree_only: ['src/a.js'], index_only: [], different: [], identical: false },
    }),
  );
  const items = scope.gapItems(onlyTests, { source: 'index' });
  assert.ok(items.some((item) => /Only test files are staged/.test(item.key)));
  assert.ok(items.some((item) => /src\/a\.js/.test(item.values.paths)));

  const carried = scope.gapItems(onlyTests, {
    source: 'index',
    carriedCase: { path: 'tests/new.test.js' },
  });
  assert.ok(
    carried.some((item) =>
      /will not be delivered by the commit: tests\/new\.test\.js/.test(
        model.formatKey(item.key, item.values),
      ),
    ),
  );

  const worktree = model.normalizePreview(
    previewFixture({
      source: 'worktree',
      comparison: {
        worktree_only: [],
        index_only: ['tests/fee.test.js'],
        different: [],
        identical: false,
      },
    }),
  );
  const worktreeGaps = scope.gapItems(worktree, { source: 'worktree' });
  assert.ok(worktreeGaps.some((item) => /staged area differs/.test(item.key)));
});

// --- UI flow ---------------------------------------------------------------

test('source switch changes the preview and staged-area runs pass the source through', async () => {
  let matchChecks = 0;
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      if (body.source === 'index')
        return previewFixture({
          preview_id: 'preview-index',
          source: 'index',
          staged: ['tests/fee.test.js'],
          unstaged: [],
          untracked: [],
          changed: ['tests/fee.test.js'],
        });
      return previewFixture();
    }
    if (apiPath === 'local-checks' && verb === 'POST')
      return { run_id: 'run-index', status: 'running' };
    if (apiPath === 'local-checks/run-index' && verb === 'GET')
      return reportFixture({ run_id: 'run-index' });
    if (apiPath === 'local-checks/run-index/freshness') return { fresh: true };
    if (apiPath === 'local-checks/run-index/match-commit' && verb === 'POST') {
      matchChecks += 1;
      return {
        status: 'matched',
        commit: 'c'.repeat(40),
        base: 'd'.repeat(40),
        tree_matches: true,
        parent_matches: true,
        changed_paths: [],
      };
    }
    return {};
  });
  const { ui, manager, requests, sandbox } = harness;
  ui.mount(manager);
  await flush();
  assert.equal(
    requests.some((item) => item.path === 'local-checks/preview'),
    false,
  );
  assert.ok(byClass(manager, 'localChecksSource'));
  assert.equal(byClass(manager, 'localChecksSourceOption').dataset.source, 'worktree');

  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const firstPreview = requests.find((item) => item.path === 'local-checks/preview');
  assert.deepEqual(firstPreview.body, { project: 'C:/project' });
  assert.match(textOf(byClass(manager, 'localChecksPreview')), /Worktree snapshot/);
  assert.ok(byClass(manager, 'localChecksCompareGroup'));
  assert.match(textOf(manager), /Only in worktree \(not staged\)/);

  const options = allByClass(manager, 'localChecksSourceOption');
  press(options.find((item) => item.dataset.source === 'index'));
  await flush();
  const previews = requests.filter((item) => item.path === 'local-checks/preview');
  assert.equal(previews.length, 2);
  assert.deepEqual(previews[1].body, { project: 'C:/project', source: 'index' });
  const previewCard = byClass(manager, 'localChecksPreview');
  assert.equal(previewCard.dataset.source, 'index');
  assert.match(textOf(previewCard), /Staged area snapshot/);
  assert.match(textOf(previewCard), /Compares the staged area \(index\) with HEAD/);
  assert.match(textOf(byClass(manager, 'localChecksVerifyTarget')), /Staged area \(index\)/);
  const start = byClass(manager, 'localChecksStart');
  assert.match(start.textContent, /Start staged-area verification/);
  assert.equal(start.disabled, true);
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  assert.equal(start.disabled, false);
  press(start);
  await flush();
  const submit = requests.find((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.equal(submit.body.source, 'index');
  assert.equal(submit.body.preview_id, 'preview-index');

  const result = byClass(manager, 'localChecksResult');
  assert.equal(result.dataset.source, 'index');
  assert.match(textOf(byClass(result, 'localChecksRunMeta')), /Staged area \(index\)/);
  assert.ok(byClass(result, 'localChecksFreshness').classList.contains('fresh'));
  const matchButton = byClass(result, 'localChecksMatchCommit');
  assert.ok(matchButton);
  assert.equal(matchChecks, 0, 'commit match never runs automatically');
  press(matchButton);
  await flush();
  const matchRequest = requests.find((item) => item.path.endsWith('/match-commit'));
  assert.deepEqual(matchRequest.body, { project: 'C:/project' });
  const matchResult = byClass(manager, 'localChecksMatchResult');
  assert.equal(matchResult.dataset.status, 'matched');
  assert.match(
    textOf(byClass(manager, 'localChecksMatch')),
    /The original verification result is unchanged\./,
  );
  assert.equal(byClass(manager, 'localChecksResult').dataset.outcome, 'fixed');

  // Switching projects resets the source selection to the worktree default.
  sandbox.config.workspace = 'C:/other';
  const otherManager = sandbox.document.createElement('div');
  ui.mount(otherManager);
  await flush();
  assert.equal(ui.state.source, 'worktree');
});

test('legacy server rejects staged-area previews without downgrading to worktree', async () => {
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    // Old server ignores the source field and answers with no source and no
    // comparison, always shaped like a worktree snapshot.
    if (apiPath === 'local-checks/preview' && verb === 'POST')
      return previewFixture({ source: undefined, comparison: undefined });
    if (apiPath === 'local-checks' && verb === 'POST') return { run_id: 'never', status: 'queued' };
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  const options = allByClass(manager, 'localChecksSourceOption');
  press(options.find((item) => item.dataset.source === 'index'));
  await flush();
  assert.equal(ui.state.source, 'index');
  assert.equal(ui.state.preview, null);
  const error = byClass(manager, 'localChecksError');
  assert.ok(error);
  assert.match(textOf(error), /does not support staged-area verification/);
  assert.equal(byClass(manager, 'localChecksForm'), null);
  assert.equal(byClass(manager, 'localChecksStart'), null);
  assert.equal(
    requests.some((item) => item.path === 'local-checks' && item.method === 'POST'),
    false,
    'no run is started after an unsupported staged-area preview',
  );
  assert.equal(
    requests.some((item) => item.path.endsWith('/match-commit')),
    false,
  );

  // The worktree flow still works and marks the limited comparison support.
  press(
    allByClass(manager, 'localChecksSourceOption').find(
      (item) => item.dataset.source === 'worktree',
    ),
  );
  await flush();
  assert.ok(byClass(manager, 'localChecksPreview'));
  assert.ok(byClass(manager, 'localChecksLegacyNote'));
  assert.equal(ui.state.legacyServer, true);
});

test('late preview responses never overwrite the newly selected source', async () => {
  let resolveWorktree = null;
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      if (body.source === 'index')
        return previewFixture({
          preview_id: 'preview-index',
          source: 'index',
          changed: ['tests/fee.test.js'],
          staged: ['tests/fee.test.js'],
          unstaged: [],
        });
      return new Promise((resolve) => {
        resolveWorktree = () => resolve(previewFixture());
      });
    }
    return {};
  });
  const { ui, manager, sandbox } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush(0);
  // Switch sources while the worktree preview is still in flight.
  press(
    allByClass(manager, 'localChecksSourceOption').find((item) => item.dataset.source === 'index'),
  );
  await flush();
  resolveWorktree();
  await flush();
  assert.equal(ui.state.source, 'index');
  assert.equal(ui.state.preview?.source, 'index');
  assert.equal(byClass(manager, 'localChecksPreview').dataset.source, 'index');
  assert.equal(ui.state.confirm, false);
  assert.equal(sandbox.document.documentElement.lang, 'en');
});

// --- Integration and guardrails ------------------------------------------

test('scope module is bundled, English-only and fully translated', () => {
  const scopeSource = readText('web', 'local-checks-scope.js');
  const uiSource = readText('web', 'local-checks.js');
  const modelSource = readText('web', 'local-checks-model.js');
  const cssSource = readText('web', 'local-checks.css');
  for (const [name, source] of [
    ['local-checks-scope.js', scopeSource],
    ['local-checks.js', uiSource],
    ['local-checks-model.js', modelSource],
    ['local-checks.css', cssSource],
  ]) {
    assert.doesNotMatch(source, /[\u4e00-\u9fff]/, name);
    assert.doesNotMatch(source, /innerHTML|new Function|\beval\(/, name);
  }
  const assets = readText('src', 'app', 'assets.rs');
  assert.ok(assets.includes('web/local-checks-model.js'));
  assert.ok(assets.includes('web/local-checks-scope.js'));
  assert.ok(assets.includes('web/local-checks.js'));
  assert.ok(
    assets.indexOf('web/local-checks-model.js') < assets.indexOf('web/local-checks-scope.js'),
  );
  assert.ok(assets.indexOf('web/local-checks-scope.js') < assets.indexOf('web/local-checks.js'));

  const keys = new Set();
  for (const source of [scopeSource, uiSource]) {
    for (const match of source.matchAll(/\b(?:t|format)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g))
      keys.add(match[1]);
  }
  for (const match of modelSource.matchAll(
    /\b(?:translate|formatKey)\(\s*'((?:[^'\\]|\\.)*)'\s*[,)]/g,
  ))
    keys.add(match[1]);
  for (const key of keys) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
  for (const cls of [
    'localChecksSource',
    'localChecksCompare',
    'localChecksGap',
    'localChecksMatch',
    'localChecksVerifyTarget',
    'localChecksLegacyNote',
  ]) {
    assert.ok(cssSource.includes(cls), cls);
  }
});

test('unavailable comparison never renders as zero differences', () => {
  const scope = require('../web/local-checks-scope.js');
  const unavailablePreview = model.normalizePreview(
    previewFixture({
      comparison: {
        worktree_only: [],
        index_only: [],
        different: [],
        identical: false,
        unavailable: 'Git comparison failed',
      },
    }),
  );
  assert.equal(unavailablePreview.comparison.available, false);
  assert.equal(unavailablePreview.comparison.unavailable, 'Git comparison failed');
  assert.equal(unavailablePreview.comparison.identical, false);
  const doc = makeDocument().document;
  const parent = doc.createElement('div');
  scope.renderComparison(doc, parent, unavailablePreview);
  assert.match(textOf(parent), /Comparison unavailable: Git comparison failed/);
  assert.doesNotMatch(textOf(parent), /\(0\)/);
});

test('delivery gap hints do not claim missing Node tests for Rust test files', () => {
  const scope = require('../web/local-checks-scope.js');
  const cargoPreview = model.normalizePreview(
    previewFixture({
      source: 'index',
      changed: ['src/lib.rs', 'tests/fee.rs'],
      tests: [],
      comparison: { worktree_only: [], index_only: [], different: [], identical: true },
    }),
  );
  const items = scope.gapItems(cargoPreview, { source: 'index' });
  assert.equal(
    items.some((item) => /No Node test files/.test(item.key)),
    false,
  );
  assert.equal(
    items.some((item) => /Only test files are staged/.test(item.key)),
    false,
  );
  // A staged Rust test file alone still warns that no implementation fix is staged.
  const testOnly = model.normalizePreview(
    previewFixture({
      source: 'index',
      changed: ['tests/fee.rs'],
      tests: [],
      comparison: { worktree_only: [], index_only: [], different: [], identical: true },
    }),
  );
  const testItems = scope.gapItems(testOnly, { source: 'index' });
  assert.equal(
    testItems.some((item) => /No Node test files/.test(item.key)),
    false,
  );
  assert.ok(testItems.some((item) => /Only test files are staged/.test(item.key)));
});

test('preview diff normalization and rendering stay bounded and text-only', () => {
  const scope = require('../web/local-checks-scope.js');
  const normalized = model.normalizePreviewDiff({
    path: 'src/a.js',
    category: 'different',
    left: 'worktree',
    right: 'index',
    lines: [
      { kind: 'remove', old_line: 2, text: 'old line' },
      { kind: 'add', new_line: 2, text: 'new line\u0000' },
      { kind: 'weird', text: 'context line' },
    ],
    truncated: true,
    binary: false,
    unavailable: null,
  });
  assert.equal(normalized.path, 'src/a.js');
  assert.equal(normalized.lines.length, 3);
  assert.equal(normalized.lines[0].kind, 'remove');
  assert.equal(normalized.lines[1].text, 'new line');
  assert.equal(normalized.lines[2].kind, 'context');
  assert.equal(model.normalizePreviewDiff({ path: '../escape', lines: [] }), null);

  const preview = model.normalizePreview(
    previewFixture({
      comparison: {
        worktree_only: [],
        index_only: [],
        different: ['src/a.js'],
        identical: false,
      },
    }),
  );
  const doc = makeDocument().document;
  const parent = doc.createElement('div');
  let requested = null;
  scope.renderComparison(doc, parent, preview, {
    diffs: { 'different:src/a.js': { loading: false, error: '', result: normalized } },
    onDiff: (category, path) => {
      requested = [category, path];
    },
  });
  const text = textOf(parent);
  assert.match(text, /old line/);
  assert.match(text, /new line/);
  assert.match(text, /Diff shortened to the first 200 lines\./);
  const button = allByClass(parent, 'localChecksDiffButton')[0];
  press(button);
  assert.deepEqual(requested, ['different', 'src/a.js']);
});

test('comparable counterpart requires same baseline and exact selection digest', () => {
  const base = reportFixture({ run_id: 'run-index', selection_digest: 'd'.repeat(64) });
  const worktree = reportFixture({
    run_id: 'run-worktree',
    source: 'worktree',
    verified_tree: null,
    selection_digest: 'd'.repeat(64),
  });
  const reports = [model.normalizeReport(base), model.normalizeReport(worktree)];
  assert.equal(model.comparableCounterpart(reports[0], reports)?.id, 'run-worktree');
  assert.equal(model.comparableCounterpart(reports[1], reports)?.id, 'run-index');
  const differentHead = model.normalizeReport({
    ...worktree,
    head: '0'.repeat(40),
  });
  assert.equal(model.comparableCounterpart(reports[0], [reports[0], differentHead]), null);
  const differentSelection = model.normalizeReport({
    ...worktree,
    selection_digest: 'e'.repeat(64),
  });
  assert.equal(model.comparableCounterpart(reports[0], [reports[0], differentSelection]), null);
  const legacy = model.normalizeReport({ ...base, selection_digest: undefined });
  assert.equal(model.comparableCounterpart(legacy, [legacy, reports[1]]), null);
});

test('completed run shows two-row version comparison only for a comparable report', async () => {
  const shared = {
    head: 'abcdef1234567890abcdef1234567890abcdef12',
    suite: 'node',
    targets: ['shipping.test.cjs'],
    selection_digest: '9'.repeat(64),
    status: 'completed',
  };
  const worktreeReport = reportFixture({
    ...shared,
    run_id: 'run-wt',
    source: 'worktree',
    verified_tree: null,
    result: {
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
      tests: 1,
      elapsed_ms: 10,
      detail: '',
    },
  });
  const indexReport = reportFixture({
    ...shared,
    run_id: 'run-idx',
    source: 'index',
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 1,
      elapsed_ms: 10,
      detail: '',
    },
  });
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [worktreeReport, indexReport];
    if (apiPath === 'local-checks/run-wt/freshness') return { fresh: true };
    if (apiPath === 'local-checks/run-idx/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager } = harness;
  ui.mount(manager);
  await flush();
  const openers = allByClass(manager, 'localChecksHistoryOpen');
  assert.ok(openers.length >= 1);
  press(openers[0]);
  await flush();
  const pair = byClass(manager, 'localChecksPair');
  assert.ok(pair, 'expected paired comparison');
  const rows = allByClass(pair, 'localChecksPairRow');
  assert.equal(rows.length, 2);
  assert.deepEqual(
    rows.map((row) => row.dataset.source),
    ['worktree', 'index'],
  );
  const text = textOf(pair);
  assert.match(text, /Version comparison/);
  assert.match(text, /do not infer a code-level cause/);
});

test('preview diff loads on demand and collapses without refetching', async () => {
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      return previewFixture({
        comparison: {
          worktree_only: [],
          index_only: [],
          different: ['src/a.js'],
          identical: false,
          unavailable: null,
        },
      });
    }
    if (apiPath === 'local-checks/preview-diff' && verb === 'POST') {
      return {
        path: 'src/a.js',
        category: 'different',
        left: 'worktree',
        right: 'index',
        lines: [
          { kind: 'remove', old_line: 1, text: 'old line' },
          { kind: 'add', new_line: 1, text: 'new line' },
        ],
        truncated: false,
        binary: false,
        unavailable: null,
      };
    }
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const details = byClass(manager, 'localChecksCompareDetails');
  assert.ok(details);
  details.open = true;
  details.ontoggle();
  const toggle = byClass(manager, 'localChecksDiffButton');
  assert.ok(toggle);
  press(toggle);
  await flush();
  const diffRequest = requests.find((item) => item.path === 'local-checks/preview-diff');
  assert.deepEqual(diffRequest.body, {
    project: 'C:/project',
    preview_id: 'preview-1',
    path: 'src/a.js',
    category: 'different',
  });
  const rendered = byClass(manager, 'localChecksDiff');
  assert.ok(rendered);
  assert.match(textOf(rendered), /old line/);
  assert.match(textOf(rendered), /new line/);
  // Loading a diff re-renders the card but must keep the comparison expanded.
  assert.equal(byClass(manager, 'localChecksCompareDetails').open, true);
  const before = requests.filter((item) => item.path === 'local-checks/preview-diff').length;
  press(byClass(manager, 'localChecksDiffButton'));
  await flush();
  assert.equal(byClass(manager, 'localChecksDiff'), null);
  assert.equal(byClass(manager, 'localChecksCompareDetails').open, true);
  assert.equal(requests.filter((item) => item.path === 'local-checks/preview-diff').length, before);
});

test('worktree-only changes warn that a normal commit will omit them', () => {
  const scope = require('../web/local-checks-scope.js');
  const preview = model.normalizePreview(
    previewFixture({
      source: 'worktree',
      comparison: {
        worktree_only: ['src/a.js', 'tests/fee.test.js'],
        index_only: [],
        different: [],
        identical: false,
      },
    }),
  );
  const items = scope.gapItems(preview, { source: 'worktree' });
  const warning = items.find((item) => /not staged/.test(item.key));
  assert.ok(warning, JSON.stringify(items));
  assert.match(model.formatKey(warning.key, warning.values), /src\/a\.js/);
  assert.match(model.formatKey(warning.key, warning.values), /tests\/fee\.test\.js/);
  // Legacy preview without comparison data still warns from snapshot lists.
  const legacy = model.normalizePreview(
    previewFixture({
      source: 'worktree',
      comparison: undefined,
      unstaged: ['src/a.js'],
    }),
  );
  const fallback = scope.gapItems(legacy, { source: 'worktree' });
  assert.ok(fallback.some((item) => /Some worktree changes are not staged/.test(item.key)));
});

test('commit match is only eligible for completed index reports with a result', () => {
  const scope = require('../web/local-checks-scope.js');
  const completed = model.normalizeReport(reportFixture());
  assert.equal(model.commitMatchEligible(completed), true);
  for (const status of ['cancelled', 'failed', 'interrupted', 'running', 'queued']) {
    const report = model.normalizeReport(reportFixture({ status, result: null }));
    assert.equal(model.commitMatchEligible(report), false, status);
    const doc = makeDocument().document;
    const parent = doc.createElement('div');
    assert.equal(scope.renderMatch(doc, parent, { report }), null, status);
  }
  const noResult = model.normalizeReport(reportFixture({ result: null }));
  assert.equal(model.commitMatchEligible(noResult), false);
  assert.equal(
    scope.renderMatch(makeDocument().document, makeDocument().document.createElement('div'), {
      report: noResult,
    }),
    null,
  );
});
