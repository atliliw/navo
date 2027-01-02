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

function replayConditionFixture(extra = {}) {
  return {
    version: 1,
    condition_digest: 'c'.repeat(64),
    root_report_id: 'run-wt',
    previous_report_id: null,
    base_head: 'abcdef1234567890abcdef1234567890abcdef12',
    runner: 'node',
    runner_version: 'v20.0.0',
    case_path: 'shipping.test.cjs',
    case_name: 'free at 100',
    case_sha256: '1'.repeat(64),
    protected: [{ path: 'tests/old.test.js', sha256: '2'.repeat(64) }],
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
  vm.runInContext(readText('web', 'local-checks-repair.js'), sandbox, {
    filename: 'web/local-checks-repair.js',
  });
  const loadedRepair = sandbox.module.exports;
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
  const repairSource = readText('web', 'local-checks-repair.js');
  const modelSource = readText('web', 'local-checks-model.js');
  const cssSource = readText('web', 'local-checks.css');
  for (const [name, source] of [
    ['local-checks-scope.js', scopeSource],
    ['local-checks-repair.js', repairSource],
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
  assert.ok(assets.includes('web/local-checks-repair.js'));
  assert.ok(assets.includes('web/local-checks.js'));
  assert.ok(
    assets.indexOf('web/local-checks-model.js') < assets.indexOf('web/local-checks-scope.js'),
  );
  assert.ok(
    assets.indexOf('web/local-checks-scope.js') < assets.indexOf('web/local-checks-repair.js'),
  );
  assert.ok(assets.indexOf('web/local-checks-repair.js') < assets.indexOf('web/local-checks.js'));

  const keys = new Set();
  for (const source of [scopeSource, repairSource, uiSource]) {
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
    'localChecksReplayPanel',
    'localChecksReplayCondition',
    'localChecksReplayEvidence',
    'localChecksRepairPanel',
    'localChecksRepairText',
    'localChecksSaveReplayWrap',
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

test('comparable counterpart requires same baseline, selection and condition digest', () => {
  const condition = replayConditionFixture();
  const base = reportFixture({
    run_id: 'run-index',
    selection_digest: 'd'.repeat(64),
    replay: condition,
  });
  const worktree = reportFixture({
    run_id: 'run-worktree',
    source: 'worktree',
    verified_tree: null,
    selection_digest: 'd'.repeat(64),
    replay: replayConditionFixture({ root_report_id: 'run-worktree' }),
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
  // A matching selection_digest alone is not enough when test content differs.
  const differentContent = model.normalizeReport({
    ...worktree,
    replay: replayConditionFixture({
      root_report_id: 'run-worktree',
      condition_digest: 'f'.repeat(64),
    }),
  });
  assert.equal(model.comparableCounterpart(reports[0], [reports[0], differentContent]), null);
  const noCondition = model.normalizeReport({ ...worktree, replay: undefined });
  assert.equal(model.comparableCounterpart(reports[0], [reports[0], noCondition]), null);
});

test('completed run shows two-row version comparison only for a comparable report', async () => {
  const shared = {
    head: 'abcdef1234567890abcdef1234567890abcdef12',
    suite: 'node',
    targets: ['shipping.test.cjs'],
    selection_digest: '9'.repeat(64),
    replay: replayConditionFixture({ root_report_id: 'run-wt' }),
    replay_available: true,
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

test('replay evidence distinguishes proven, case-only, failing and mismatched conditions', () => {
  const condition = replayConditionFixture({ root_report_id: 'run-root' });
  const root = reportFixture({
    run_id: 'run-root',
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 10,
      detail: '',
    },
    replay: condition,
    replay_available: true,
  });
  const fixed = reportFixture({
    run_id: 'run-fixed',
    result: {
      outcome: 'fixed',
      before: 'assertion_failed',
      after: 'passed',
      protected_passed: true,
      tests: 3,
      elapsed_ms: 10,
      detail: '',
    },
    replay: replayConditionFixture({
      root_report_id: 'run-root',
      previous_report_id: 'run-root',
    }),
    replay_available: true,
  });
  const proven = model.replayEvidenceModel(
    model.normalizeReport(fixed),
    [root, fixed].map(model.normalizeReport),
  );
  assert.equal(proven.status, 'proven');
  assert.equal(proven.tone, 'pass');
  const noGuardsCondition = replayConditionFixture({
    root_report_id: 'run-root',
    protected: [],
  });
  const noGuardsRoot = { ...root, replay: noGuardsCondition };
  const casePassed = model.replayEvidenceModel(
    model.normalizeReport({
      ...fixed,
      replay: { ...noGuardsCondition, previous_report_id: 'run-root' },
      result: { ...fixed.result, outcome: 'sample_only', protected_passed: null },
    }),
    [noGuardsRoot, fixed].map(model.normalizeReport),
  );
  assert.equal(casePassed.status, 'case_passed');
  const stillFailing = model.replayEvidenceModel(
    model.normalizeReport({
      ...root,
      id: 'run-again',
      run_id: 'run-again',
      replay: { ...condition, previous_report_id: 'run-root' },
    }),
    [root].map(model.normalizeReport),
  );
  assert.equal(stillFailing.status, 'still_failing');
  const differentCondition = model.replayEvidenceModel(
    model.normalizeReport({
      ...fixed,
      replay: { ...fixed.replay, condition_digest: 'e'.repeat(64) },
    }),
    [root, fixed].map(model.normalizeReport),
  );
  assert.equal(differentCondition.status, 'incomplete');
  const notFailure = model.replayEvidenceModel(
    model.normalizeReport({
      ...fixed,
      replay: { ...fixed.replay, root_report_id: 'run-root' },
    }),
    [
      { ...root, result: { ...root.result, outcome: 'not_reproduced', after: 'passed' } },
      fixed,
    ].map(model.normalizeReport),
  );
  assert.equal(notFailure.status, 'not_original_failure');
  assert.ok(
    model
      .replayDifferenceText({ kind: 'case_changed', path: 'fix.test.cjs' })
      .includes('fix.test.cjs'),
  );
  assert.ok(model.replayDifferenceText({ kind: 'baseline_changed' }));
});

test('repair prompt uses only whitelisted fields and eligibility is explicit', () => {
  const repair = require('../web/local-checks-repair.js');
  const condition = replayConditionFixture({ case_path: 'fix.test.cjs' });
  const failed = reportFixture({
    run_id: 'run-fail',
    head: condition.base_head,
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 10,
      detail: 'SECRET_RAW_DETAIL /tmp/private.log token=abc',
    },
    replay: condition,
    replay_available: true,
  });
  assert.equal(repair.repairEligibility(failed).eligible, true);
  const prompt = repair.buildRepairPrompt(failed, null);
  assert.match(prompt.text, /free at 100/);
  assert.match(prompt.text, /fix\.test\.cjs/);
  assert.match(prompt.text, /tests\/old\.test\.js/);
  assert.match(prompt.text, /Do not modify/);
  assert.doesNotMatch(prompt.text, /SECRET_RAW_DETAIL|token=abc|private\.log/);
  const notReproduced = {
    ...failed,
    result: {
      ...failed.result,
      outcome: 'not_reproduced',
      before: 'passed',
      after: 'passed',
    },
  };
  assert.equal(repair.repairEligibility(notReproduced).eligible, false);
  assert.match(repair.repairAdvice(notReproduced), /passed before and after/);
  const cleanupFailed = { ...failed, cleanup_error: 'cleanup leftover' };
  assert.equal(repair.repairEligibility(cleanupFailed).eligible, false);
  assert.match(repair.repairAdvice(cleanupFailed), /cleanup failed/);
  const protectedFailed = {
    ...failed,
    result: { ...failed.result, outcome: 'protected_failed', protected_passed: false },
  };
  assert.equal(repair.repairEligibility(protectedFailed).eligible, false);
  assert.match(repair.repairAdvice(protectedFailed), /Protected tests failed/);
});

test('save replay opt-in shows disclosure and sends save_replay only when checked', async () => {
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [];
    if (apiPath === 'local-checks/preview' && verb === 'POST') return previewFixture();
    if (apiPath === 'local-checks' && verb === 'POST')
      return { run_id: 'run-save', status: 'running' };
    if (apiPath === 'local-checks/run-save' && verb === 'GET')
      return reportFixture({ run_id: 'run-save', status: 'completed', source: 'worktree' });
    if (apiPath === 'local-checks/run-save/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksPreviewAction'));
  await flush();
  const save = byClass(manager, 'localChecksSaveReplay');
  assert.ok(save);
  assert.equal(save.checked, false);
  assert.equal(byClass(manager, 'localChecksReplayDisclosure'), null);
  save.checked = true;
  save.onchange();
  const disclosure = byClass(manager, 'localChecksReplayDisclosure');
  assert.ok(disclosure);
  assert.match(disclosure.textContent, /tests\/fee\.test\.js/);
  assert.match(disclosure.textContent, /free at 100/);
  assert.match(disclosure.textContent, /SHA-256/);
  assert.equal(ui.state.saveReplay, true);
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  press(byClass(manager, 'localChecksStart'));
  await flush();
  const submit = requests.find((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.equal(submit.body.save_replay, true);
  assert.equal(submit.body.replay_from, undefined);
});

test('history replay preview is locked, sent with replay_from and shows evidence', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-wt',
    base_head: 'abcdef1234567890abcdef1234567890abcdef12',
    case_path: 'fix.test.cjs',
    case_name: 'free at 100',
  });
  const summary = reportFixture({
    run_id: 'run-wt',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    selection_digest: 'd'.repeat(64),
    replay_available: true,
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 10,
      detail: 'raw detail stays hidden',
    },
  });
  const detail = { ...summary, replay: condition };
  const replaySelection = {
    suite: 'node',
    targets: ['tests/old.test.js'],
    regression: { path: 'fix.test.cjs', name: 'free at 100' },
    sample: null,
  };
  let replayPreviewRequest = null;
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-wt?')) return detail;
    if (apiPath === 'local-checks/run-wt/freshness') return { fresh: true };
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      replayPreviewRequest = plain(body);
      return previewFixture({
        preview_id: 'preview-replay',
        source: 'worktree',
        replay: {
          available: true,
          condition,
          condition_digest: condition.condition_digest,
          source: 'worktree',
          selection: replaySelection,
          differences: [],
          reason: null,
        },
      });
    }
    if (apiPath === 'local-checks' && verb === 'POST')
      return { run_id: 'run-replayed', status: 'running' };
    if (apiPath === 'local-checks/run-replayed' && verb === 'GET')
      return reportFixture({
        run_id: 'run-replayed',
        source: 'worktree',
        verified_tree: null,
        status: 'completed',
        suite: 'node',
        targets: ['tests/old.test.js'],
        selection_digest: 'd'.repeat(64),
        replay: {
          ...condition,
          root_report_id: 'run-wt',
          previous_report_id: 'run-wt',
        },
        replay_available: true,
        result: {
          outcome: 'fixed',
          before: 'assertion_failed',
          after: 'passed',
          protected_passed: true,
          tests: 3,
          elapsed_ms: 10,
          detail: '',
        },
      });
    if (apiPath === 'local-checks/run-replayed/freshness') return { fresh: true };
    if (apiPath.startsWith('local-checks/run-replayed?'))
      return {
        ...reportFixture({
          run_id: 'run-replayed',
          source: 'worktree',
          verified_tree: null,
          suite: 'node',
          targets: ['tests/old.test.js'],
          selection_digest: 'd'.repeat(64),
          replay: {
            ...condition,
            root_report_id: 'run-wt',
            previous_report_id: 'run-wt',
          },
          replay_available: true,
          result: {
            outcome: 'fixed',
            before: 'assertion_failed',
            after: 'passed',
            protected_passed: true,
            tests: 3,
            elapsed_ms: 10,
            detail: '',
          },
        }),
      };
    return {};
  });
  const { ui, manager, requests } = harness;
  ui.mount(manager);
  await flush();
  press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  await flush();
  const replayButton = byClass(manager, 'localChecksReplay');
  assert.ok(replayButton);
  press(replayButton);
  await flush();
  assert.deepEqual(replayPreviewRequest, {
    project: 'C:/project',
    replay_from: 'run-wt',
    source: 'worktree',
  });
  const replayPanel = byClass(manager, 'localChecksReplayPanel');
  assert.ok(replayPanel);
  assert.equal(replayPanel.dataset.available, 'true');
  const conditionPanel = byClass(manager, 'localChecksReplayCondition');
  assert.match(textOf(conditionPanel), /fix\.test\.cjs/);
  assert.match(textOf(conditionPanel), /free at 100/);
  assert.equal(byClass(manager, 'localChecksSuite').disabled, true);
  assert.equal(byClass(manager, 'localChecksCasePath').disabled, true);
  assert.equal(byClass(manager, 'localChecksCaseName').disabled, true);
  const start = byClass(manager, 'localChecksStart');
  assert.match(start.textContent, /Start replay verification/);
  const confirm = byClass(manager, 'localChecksConfirm');
  confirm.checked = true;
  confirm.onchange();
  assert.equal(start.disabled, false);
  press(start);
  await flush();
  const submit = requests.find((item) => item.path === 'local-checks' && item.method === 'POST');
  assert.deepEqual(submit.body.selection, replaySelection);
  assert.equal(submit.body.replay_from, 'run-wt');
  assert.equal(submit.body.save_replay, undefined);
  const evidence = byClass(manager, 'localChecksReplayEvidence');
  assert.ok(evidence, 'expected replay evidence');
  assert.equal(evidence.dataset.status, 'proven');
  assert.match(textOf(evidence), /Fix verified with the original conditions/);
  assert.equal(byClass(manager, 'localChecksResult').dataset.outcome, 'fixed');
  assert.ok(ui.state.history.length >= 1);
});

test('mismatched replay preview lists concrete differences and offers a normal preview', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-wt',
    base_head: 'abcdef1234567890abcdef1234567890abcdef12',
    case_path: 'fix.test.cjs',
  });
  const summary = reportFixture({
    run_id: 'run-wt',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    replay_available: true,
  });
  const detail = { ...summary, replay: condition };
  const previews = [];
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-wt?')) return detail;
    if (apiPath === 'local-checks/run-wt/freshness') return { fresh: true };
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      previews.push(plain(body));
      if (body.replay_from)
        return previewFixture({
          source: 'worktree',
          replay: {
            available: false,
            condition,
            condition_digest: condition.condition_digest,
            source: 'worktree',
            selection: null,
            differences: [{ kind: 'case_changed', path: 'fix.test.cjs', detail: null }],
            reason: 'conditions_changed',
          },
        });
      return previewFixture({ preview_id: 'preview-normal' });
    }
    return {};
  });
  const { ui, manager } = harness;
  ui.mount(manager);
  await flush();
  press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  await flush();
  press(byClass(manager, 'localChecksReplay'));
  await flush();
  const panel = byClass(manager, 'localChecksReplayPanel');
  assert.equal(panel.dataset.available, 'false');
  const difference = byClass(manager, 'localChecksReplayDifference');
  assert.equal(difference.dataset.kind, 'case_changed');
  assert.match(textOf(difference), /fix\.test\.cjs/);
  assert.equal(byClass(manager, 'localChecksStart'), null);
  assert.equal(byClass(manager, 'localChecksForm'), null);
  press(byClass(manager, 'localChecksNormalPreview'));
  await flush();
  assert.equal(previews.length, 2);
  assert.equal(previews[1].replay_from, undefined);
  assert.ok(byClass(manager, 'localChecksForm'));
});

test('repair handoff keeps existing draft, copies edited text and never sends', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-fail',
    case_path: 'fix.test.cjs',
    case_name: 'free at 100',
  });
  const detail = reportFixture({
    run_id: 'run-fail',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    selection_digest: 'd'.repeat(64),
    replay: condition,
    replay_available: true,
    head: condition.base_head,
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 10,
      detail: 'SECRET_RAW_DETAIL',
    },
  });
  const summary = { ...detail };
  delete summary.replay;
  const harness = createHarness(async (apiPath) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-fail?')) return detail;
    if (apiPath === 'local-checks/run-fail/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager, requests, sandbox } = harness;
  let copied = '';
  sandbox.navigator.clipboard.writeText = async (text) => {
    copied = text;
  };
  let drafted = null;
  let filled = null;
  sandbox.NavoLocalRepairBridge = {
    fillDraft: async (project, text) => {
      drafted = [project, text];
      return { ok: false, reason: 'draft_exists' };
    },
  };
  ui.mount(manager);
  await flush();
  press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  await flush();
  const prepare = byClass(manager, 'localChecksRepairButton');
  assert.ok(prepare);
  assert.match(prepare.textContent, /Prepare repair/);
  press(prepare);
  await flush();
  const panel = byClass(manager, 'localChecksRepairPanel');
  assert.ok(panel);
  const area = byClass(manager, 'localChecksRepairText');
  assert.match(area.value, /free at 100/);
  assert.match(area.value, /fix\.test\.cjs/);
  assert.match(area.value, /tests\/old\.test\.js/);
  assert.doesNotMatch(area.value, /SECRET_RAW_DETAIL/);
  area.value += '\nExtra instruction';
  area.oninput();
  press(byClass(manager, 'localChecksRepairCopy'));
  await flush();
  assert.match(copied, /Extra instruction/);
  assert.equal(byClass(manager, 'localChecksRepairCopy').textContent, 'Copied');
  press(byClass(manager, 'localChecksRepairDraft'));
  await flush();
  assert.deepEqual(drafted, ['C:/project', area.value]);
  assert.match(textOf(byClass(manager, 'localChecksRepairNotice')), /existing draft was kept/);
  assert.equal(
    requests.some((item) => item.path === 'local-checks' && item.method === 'POST'),
    false,
    'repair handoff never starts a task',
  );
  // After opening the handoff, the replay action is prioritized.
  const actions = byClass(manager, 'localChecksResultActions');
  assert.ok(
    allByClass(actions, 'localChecksReplay').some((item) =>
      item.classList.contains('localChecksPrimary'),
    ),
  );
});

test('switching source during replay keeps the replay condition and clears only the old preview', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-wt',
    base_head: 'abcdef1234567890abcdef1234567890abcdef12',
    case_path: 'fix.test.cjs',
    case_name: 'free at 100',
  });
  const summary = reportFixture({
    run_id: 'run-wt',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    replay_available: true,
  });
  const detail = { ...summary, replay: condition };
  const replaySelection = {
    suite: 'node',
    targets: ['tests/old.test.js'],
    regression: { path: 'fix.test.cjs', name: 'free at 100' },
    sample: null,
  };
  const previews = [];
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-wt?')) return detail;
    if (apiPath === 'local-checks/run-wt/freshness') return { fresh: true };
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      previews.push(plain(body));
      const source = body.source === 'index' ? 'index' : 'worktree';
      return previewFixture({
        preview_id: 'preview-replay-' + source,
        source,
        staged: source === 'index' ? ['fix.test.cjs'] : [],
        replay: {
          available: true,
          condition,
          condition_digest: condition.condition_digest,
          source,
          selection: replaySelection,
          differences: [],
          reason: null,
        },
      });
    }
    return {};
  });
  const { ui, manager } = harness;
  ui.mount(manager);
  await flush();
  press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  await flush();
  press(byClass(manager, 'localChecksReplay'));
  await flush();
  assert.equal(previews.length, 1);
  assert.equal(previews[0].replay_from, 'run-wt');
  assert.equal(previews[0].source, 'worktree');
  assert.equal(ui.state.replayFrom, 'run-wt');
  // Explicitly switch to the staged area while replaying.
  press(
    allByClass(manager, 'localChecksSourceOption').find((item) => item.dataset.source === 'index'),
  );
  await flush();
  assert.equal(previews.length, 2);
  assert.deepEqual(previews[1], {
    project: 'C:/project',
    replay_from: 'run-wt',
    source: 'index',
  });
  assert.equal(ui.state.source, 'index');
  assert.equal(ui.state.replayFrom, 'run-wt');
  const panel = byClass(manager, 'localChecksReplayPanel');
  assert.ok(panel);
  assert.equal(panel.dataset.available, 'true');
  assert.match(textOf(byClass(manager, 'localChecksReplayCondition')), /fix\.test\.cjs/);
  assert.equal(byClass(manager, 'localChecksCasePath').disabled, true);
});

test('switching projects clears replay state and request caches', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-wt',
    base_head: 'abcdef1234567890abcdef1234567890abcdef12',
    case_path: 'fix.test.cjs',
    case_name: 'free at 100',
  });
  const summary = reportFixture({
    run_id: 'run-wt',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    replay_available: true,
  });
  const previews = [];
  const harness = createHarness(async (apiPath, body, verb) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-wt?')) return { ...summary, replay: condition };
    if (apiPath === 'local-checks/run-wt/freshness') return { fresh: true };
    if (apiPath === 'local-checks/preview' && verb === 'POST') {
      previews.push({ body: plain(body), workspace: harness.sandbox.config.workspace });
      return previewFixture({
        preview_id: 'preview-replay',
        replay: {
          available: true,
          condition,
          condition_digest: condition.condition_digest,
          source: 'worktree',
          selection: {
            suite: 'node',
            targets: ['tests/old.test.js'],
            regression: { path: 'fix.test.cjs', name: 'free at 100' },
            sample: null,
          },
          differences: [],
          reason: null,
        },
      });
    }
    return {};
  });
  const { ui, manager, sandbox } = harness;
  ui.mount(manager);
  await flush();
  press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  await flush();
  press(byClass(manager, 'localChecksReplay'));
  await flush();
  assert.equal(ui.state.replayFrom, 'run-wt');
  assert.ok(Object.keys(ui.state.reportDetails).length > 0);
  // Switching to another project must reset replay state before any preview.
  sandbox.config.workspace = 'C:/other';
  const otherManager = sandbox.document.createElement('div');
  ui.mount(otherManager);
  await flush();
  assert.equal(ui.state.project, 'C:/other');
  assert.equal(ui.state.replayFrom, '');
  assert.equal(ui.state.replaySource, '');
  assert.deepEqual(Object.keys(ui.state.reportDetails), []);
  assert.deepEqual(Object.keys(ui.state.repairByRun), []);
  assert.deepEqual(Object.keys(ui.state.detailLoading), []);
  assert.deepEqual(Object.keys(ui.state.detailRequested), []);
  assert.equal(previews.length, 1, 'no preview should reuse the old project replay');
});

test('reopening a history report keeps cached detail and repair test details', async () => {
  const condition = replayConditionFixture({
    root_report_id: 'run-fail',
    case_path: 'fix.test.cjs',
    case_name: 'free at 100',
  });
  const summary = reportFixture({
    run_id: 'run-fail',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    replay_available: true,
    head: condition.base_head,
    result: {
      outcome: 'still_failing',
      before: 'assertion_failed',
      after: 'assertion_failed',
      protected_passed: true,
      tests: 2,
      elapsed_ms: 10,
      detail: '',
    },
  });
  const detail = { ...summary, replay: condition };
  let detailRequests = 0;
  const harness = createHarness(async (apiPath) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath.startsWith('local-checks/run-fail?')) {
      detailRequests += 1;
      return detail;
    }
    if (apiPath === 'local-checks/run-fail/freshness') return { fresh: true };
    return {};
  });
  const { ui, manager } = harness;
  ui.mount(manager);
  await flush();
  const open = () => press(allByClass(manager, 'localChecksHistoryOpen')[0]);
  open();
  await flush();
  assert.equal(detailRequests, 1);
  assert.ok(ui.state.run.replay);
  assert.ok(byClass(manager, 'localChecksRepairButton'));
  // Reopen the same history row: the cached detail must be merged immediately.
  open();
  await flush();
  assert.equal(detailRequests, 1);
  assert.ok(ui.state.run.replay);
  assert.match(JSON.stringify(ui.state.run.replay.case_name), /free at 100/);
  press(byClass(manager, 'localChecksRepairButton'));
  await flush();
  assert.match(byClass(manager, 'localChecksRepairText').value, /free at 100/);
  assert.match(byClass(manager, 'localChecksRepairText').value, /fix\.test\.cjs/);
});

test('failed history deletion keeps the row and reports the error', async () => {
  const summary = reportFixture({
    run_id: 'run-keep',
    source: 'worktree',
    verified_tree: null,
    status: 'completed',
    suite: 'node',
    targets: ['tests/old.test.js'],
    replay_available: true,
  });
  let deleteRequests = 0;
  const harness = createHarness(async (apiPath, body, method) => {
    if (apiPath.startsWith('local-checks?project=')) return [summary];
    if (apiPath === 'local-checks/run-keep' && method === 'DELETE') {
      deleteRequests += 1;
      throw Error('Could not delete the saved local check report. Try again.');
    }
    return {};
  });
  const { ui, manager, sandbox } = harness;
  sandbox.confirm = () => true;
  ui.mount(manager);
  await flush();
  press(byClass(manager, 'localChecksClearHistory'));
  await flush();
  assert.equal(deleteRequests, 1);
  assert.equal(ui.state.history.length, 1);
  assert.match(textOf(byClass(manager, 'localChecksError')), /Could not remove 1 report/);
});
