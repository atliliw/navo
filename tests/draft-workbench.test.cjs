// Cover P0-03 workbench integration: literal restoration, selection/scroll,
// multi-version preview, recovery reveal on reload, new-task draft retention,
// confirmation for missing settings, delayed send protection, write failures,
// local-saving toggle, clear and isolation.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const api = require('../web/api.js');
const store = require('../web/draft-store.js');
const { buildThreadIndex } = require('../web/threads.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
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

function memoryStorage() {
  const values = new Map();
  return {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
  };
}

function createBackend() {
  const state = {
    rows: new Map(),
    puts: [],
    deletes: [],
    loads: 0,
    clears: 0,
    putGate: null,
    loadGate: null,
    failPut: false,
    failDelete: false,
    failLoad: false,
  };
  return {
    state,
    supported: true,
    async loadTarget(target) {
      state.loads += 1;
      if (state.loadGate) await state.loadGate.promise;
      if (state.failLoad) throw new Error('local read failed');
      return [...state.rows.values()]
        .filter((row) => row.targetKey === target)
        .map((row) => JSON.parse(JSON.stringify(row)));
    },
    async put(record) {
      state.puts.push({ revision: record.revision, text: record.text });
      if (state.putGate) await state.putGate(record);
      if (state.failPut) throw new Error('local write failed');
      state.rows.set(record.id, JSON.parse(JSON.stringify(record)));
      return true;
    },
    async deleteIfNotNewer(id, revision) {
      state.deletes.push({ id, revision });
      if (state.failDelete) throw new Error('local delete failed');
      const current = state.rows.get(id);
      if (!current) return false;
      if (Number(current.revision) > revision) return false;
      state.rows.delete(id);
      return true;
    },
    async clear() {
      state.clears += 1;
      state.rows.clear();
      return true;
    },
    close() {},
  };
}

function defaultProfiles() {
  return [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true, model: '' },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true, model: '' },
    { id: 'helper', name: 'Helper', engine: 'claude', enabled: true, model: 'sonnet' },
  ];
}

function defaultConfig(overrides = {}) {
  return {
    tools: { claude: true, codex: true, api: true, node: true, cargo: true, python: true },
    workspace: 'C:/work',
    lead_agent: 'claude',
    peer_review: false,
    instance_id: 'inst-A',
    mock: false,
    ...overrides,
  };
}

function createHarness(options = {}) {
  const backend = options.backend || createBackend();
  const localStorage = options.localStorage || memoryStorage();
  const sessionStorage = options.sessionStorage || memoryStorage();
  const profiles = options.profiles || defaultProfiles();
  const state = {
    parallel: false,
    parallelCoding: false,
    workers: [],
    reviewPlan: false,
    reviewPlanSetCalls: [],
    noteTeamManual: 0,
    preflightCalls: 0,
    resetApiFilesCalls: 0,
    checkNoticeCalls: 0,
    confirmResult: true,
    confirmMessages: [],
    fetchHandler: null,
    projectActivations: [],
  };
  const registry = new Map();

  class FakeClassList {
    constructor(node) {
      this.node = node;
    }
    current() {
      return new Set(String(this.node.className || '').split(/\s+/).filter(Boolean));
    }
    toggle(name, force) {
      const set = this.current();
      const on = force === undefined ? !set.has(name) : !!force;
      if (on) set.add(name);
      else set.delete(name);
      this.node.className = [...set].join(' ');
      return on;
    }
    add(name) {
      this.toggle(name, true);
    }
    remove(name) {
      this.toggle(name, false);
    }
    contains(name) {
      return this.current().has(name);
    }
  }

  class FakeElement {
    constructor(tag = 'div') {
      this.tagName = String(tag).toUpperCase();
      this._id = '';
      this.className = '';
      this.classList = new FakeClassList(this);
      this.attributes = new Map();
      this.dataset = {};
      this.listeners = new Map();
      this.children = [];
      this.parentNode = null;
      this.textContent = '';
      this.innerHTML = '';
      this.value = '';
      this.checked = false;
      this.disabled = false;
      this.hidden = false;
      this.readOnly = false;
      this.type = '';
      this.title = '';
      this.scrollTop = 0;
      this.selectionStart = 0;
      this.selectionEnd = 0;
      this.selectionDirection = 'none';
      this.onclick = null;
      this.onchange = null;
      this.oninput = null;
    }
    get id() {
      return this._id;
    }
    set id(value) {
      this._id = String(value || '');
      if (this._id) registry.set(this._id, this);
    }
    get firstChild() {
      return this.children[0] || null;
    }
    setAttribute(name, value) {
      this.attributes.set(name, String(value));
    }
    getAttribute(name) {
      return this.attributes.has(name) ? this.attributes.get(name) : null;
    }
    addEventListener(type, fn) {
      const list = this.listeners.get(type) || [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    removeEventListener(type, fn) {
      const list = this.listeners.get(type) || [];
      this.listeners.set(
        type,
        list.filter((item) => item !== fn),
      );
    }
    append(...items) {
      for (const item of items) {
        if (!item) continue;
        if (item.parentNode && typeof item.parentNode.removeChild === 'function')
          item.parentNode.removeChild(item);
        this.children.push(item);
        item.parentNode = this;
      }
    }
    appendChild(item) {
      this.append(item);
      return item;
    }
    removeChild(item) {
      this.children = this.children.filter((child) => child !== item);
      if (item) item.parentNode = null;
    }
    insertBefore(item, reference) {
      if (!item) return item;
      if (item.parentNode && typeof item.parentNode.removeChild === 'function')
        item.parentNode.removeChild(item);
      const index = this.children.indexOf(reference);
      if (index < 0) this.children.push(item);
      else this.children.splice(index, 0, item);
      item.parentNode = this;
      return item;
    }
    replaceChildren(...items) {
      for (const child of this.children) child.parentNode = null;
      this.children = [];
      this.append(...items);
    }
    contains(node) {
      if (node === this) return true;
      return this.children.some((child) => (child.contains ? child.contains(node) : false));
    }
    focus() {}
    setSelectionRange(start, end, direction) {
      this.selectionStart = start;
      this.selectionEnd = end;
      if (direction) this.selectionDirection = direction;
    }
    dispatchEvent(event) {
      if (!event || !event.type) return false;
      event.target = this;
      if (event.type === 'click' && this.disabled) return false;
      const handler = this[`on${event.type}`];
      if (typeof handler === 'function') handler.call(this, event);
      for (const fn of this.listeners.get(event.type) || []) fn.call(this, event);
      return true;
    }
  }

  const getNode = (id) => {
    if (!registry.has(id)) {
      const node = new FakeElement(id === 'task' ? 'textarea' : 'div');
      node.id = id;
    }
    return registry.get(id);
  };

  // Initialize the composer controls with realistic defaults.
  getNode('lead').value = 'claude';
  getNode('reviewer').value = 'codex';
  getNode('peer').checked = false;
  getNode('flow').value = '';
  getNode('suite').value = '';
  getNode('repairs').value = '1';
  getNode('isolate').checked = true;
  getNode('baselineReset').checked = false;
  for (const id of ['limitSeconds', 'limitCalls', 'limitTokens']) getNode(id).value = '';

  class FakeEvent {
    constructor(type, options = {}) {
      this.type = type;
      this.bubbles = !!options.bubbles;
    }
  }

  const documentListeners = new Map();
  const document = {
    readyState: 'complete',
    documentElement: new FakeElement('html'),
    body: new FakeElement('body'),
    hidden: false,
    visibilityState: 'visible',
    activeElement: null,
    createElement: (tag) => new FakeElement(tag),
    querySelector: (selector) =>
      selector === 'article' ? getNode('article') : getNode(selector.replace(/^[.#]/, '')),
    querySelectorAll: () => [],
    getElementById: (id) => getNode(id),
    addEventListener(type, fn) {
      const list = documentListeners.get(type) || [];
      list.push(fn);
      documentListeners.set(type, list);
    },
    dispatchEvent(event) {
      if (!event || !event.type) return false;
      for (const fn of documentListeners.get(event.type) || []) fn.call(document, event);
      return true;
    },
  };
  const windowListeners = new Map();
  const windowObject = {
    innerWidth: 1280,
    addEventListener(type, fn) {
      const list = windowListeners.get(type) || [];
      list.push(fn);
      windowListeners.set(type, list);
    },
    dispatchEvent(event) {
      if (!event || !event.type) return false;
      for (const fn of windowListeners.get(event.type) || []) fn.call(windowObject, event);
      return true;
    },
  };

  let timerId = 1;
  const timers = new Map();
  const fakeSetTimeout = (fn, ms) => {
    const id = timerId++;
    timers.set(id, { fn, ms: Number(ms) || 0, canceled: false });
    return id;
  };
  const fakeClearTimeout = (id) => {
    const timer = timers.get(id);
    if (timer) timer.canceled = true;
  };
  const runTimers = (limit = Infinity) => {
    let ran = 0;
    const entries = [...timers.entries()].sort((a, b) => a[1].ms - b[1].ms);
    for (const [id, timer] of entries) {
      if (timer.canceled) continue;
      if (timer.ms > limit) continue;
      timers.delete(id);
      timer.fn();
      ran += 1;
    }
    return ran;
  };

  const requests = [];
  const fetch = async (url, init) => {
    const entry = { url: String(url), init: init || {} };
    requests.push(entry);
    if (typeof state.fetchHandler === 'function') return state.fetchHandler(entry, requests);
    return { status: 200, ok: true, statusText: 'OK', json: async () => ({}) };
  };

  const confirm = (message) => {
    state.confirmMessages.push(String(message || ''));
    return state.confirmResult;
  };

  let contextRef = null;
  const sandbox = {
    console,
    document,
    window: windowObject,
    innerWidth: 1280,
    navigator: { language: 'en-US' },
    localStorage,
    sessionStorage,
    queueMicrotask: (fn) => Promise.resolve().then(fn),
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    Event: FakeEvent,
    confirm,
    fetch,
    crypto: {
      getRandomValues(bytes) {
        for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
        return bytes;
      },
    },
    zhCN: {},
    catalog: { revision: 1, profiles, workflows: [] },
    apiConnections: [],
    folders: ['C:/work', 'C:/other'],
    collapsed: new Set(),
    page: 'chat',
    liveParent: null,
    allSessions: [],
    threadIndex: buildThreadIndex([]),
    references: [],
    reviewer: getNode('reviewer'),
    flow: getNode('flow'),
    profiles,
    el: (id) => getNode(id),
    node(tag, text, cls, parent) {
      const item = new FakeElement(tag);
      item.textContent = text || '';
      item.className = cls || '';
      if (parent) parent.append(item);
      return item;
    },
    profile: (id) => profiles.find((person) => person.id === id) || null,
    enabled: () => profiles.filter((person) => person.enabled),
    usable: () => true,
    isApiProfile: api.isApiProfile,
    apiProfileIssue: api.apiProfileIssue,
    apiProfileIssueMessage: api.apiProfileIssueMessage,
    profileEngineName: api.profileEngineName,
    apiDestination: api.apiDestination,
    apiEndpointHost: api.apiEndpointHost,
    connectionRevisionsFor: api.connectionRevisionsFor,
    profilesCanPair: (left, right) => !!left && !!right && left.id !== right.id,
    sameModelReview: () => false,
    shortName: (value) => value,
    activateProject: (value) => {
      state.projectActivations.push(value);
    },
    sidebar: () => {},
    render: () => {},
    showFiles: () => {},
    navigation: () => {},
    paint: () => {},
    setApiConnections: () => {},
    renderPlan: () => {},
    renderPolicyBar: () => {},
    renderApiNotice: () => {},
    updateOrdinaryWarning: () => {},
    syncTeamBuilder: () => {},
    syncParallelTeam: () => {},
    resetApiFiles: () => {
      state.resetApiFilesCalls += 1;
    },
    apiFilesPayloadCurrent: () => [],
    apiSessionExtras: () => ({}),
    sessionRequestExtras: () => ({}),
    apiConsentModel: () => ({ required: false }),
    parallelTeamConsentModel: () => ({ required: false, entries: [] }),
    parallelTeamConnectionRevisions: () => ({}),
    planIssue: () => '',
    ensurePreflight: async () => {
      state.preflightCalls += 1;
      return null;
    },
    runners: { node: 'node --test', cargo: 'cargo test', python: 'pytest' },
    checkNotice: () => {
      state.checkNoticeCalls += 1;
    },
    noteTeamManual: () => {
      state.noteTeamManual += 1;
    },
    planLimitValues: () => ({
      max_seconds: getNode('limitSeconds').value || '',
      max_agent_calls: getNode('limitCalls').value || '',
      max_reported_tokens: getNode('limitTokens').value || '',
    }),
    applyPlanLimits: (values = {}) => {
      getNode('limitSeconds').value = values.max_seconds ?? '';
      getNode('limitCalls').value = values.max_agent_calls ?? '';
      getNode('limitTokens').value = values.max_reported_tokens ?? '';
    },
    restorePlanDraft: (draft) => {
      sandbox.applyPlanLimits(draft?.limits || {});
      getNode('isolate').checked = draft?.isolate !== false;
      getNode('baselineReset').checked = draft?.baselineReset === true;
    },
    resetPlanControls: () => {
      sandbox.applyPlanLimits({});
      getNode('isolate').checked = true;
      getNode('baselineReset').checked = false;
    },
    isPlanReviewEnabled: () => state.reviewPlan,
    setPlanReviewEnabled: (value) => {
      state.reviewPlan = !!value;
      state.reviewPlanSetCalls.push(!!value);
    },
    isParallelTeamActive: () => state.parallel,
    isParallelCodingActive: () => state.parallelCoding,
    parallelTeamWorkers: () => state.workers.slice(),
    parallelTeamIssue: () => '',
    parallelTeamSummary: () => '',
    deactivateParallelTeam: () => {
      state.parallel = false;
      state.parallelCoding = false;
    },
    resetParallelTeam: () => {
      state.parallel = false;
      state.parallelCoding = false;
      state.workers = [];
    },
    restoreParallelTeamDraft: (draft) => {
      state.parallel = draft?.parallel === true && !getNode('flow').value;
      state.parallelCoding = state.parallel && draft?.parallelCoding === true;
      state.workers = Array.isArray(draft?.parallelWorkers)
        ? draft.parallelWorkers.slice()
        : [];
      if (state.parallel) getNode('peer').checked = false;
      return state.parallel;
    },
    selectors: (id, review, workflow) => {
      const chosen = (sandbox.catalog.workflows || []).find((flow) => flow.id === workflow);
      getNode('flow').value = chosen ? chosen.id : '';
      const available = profiles.filter((person) => person.enabled);
      const leadId = chosen?.lead || id;
      getNode('lead').value = available.some((person) => person.id === leadId)
        ? leadId
        : available[0]?.id || '';
      const leadProfile = profiles.find((person) => person.id === getNode('lead').value);
      const reviewerOptions = available.filter((person) => person.id !== leadProfile?.id);
      const reviewerId = chosen?.reviewer || review;
      getNode('reviewer').value = reviewerOptions.some((person) => person.id === reviewerId)
        ? reviewerId
        : reviewerOptions[0]?.id || '';
      if (chosen) getNode('peer').checked = !!chosen.reviewer;
      else if (!getNode('reviewer').value) getNode('peer').checked = false;
    },
    renderReferences: () => {
      const refs = contextRef
        ? vm.runInContext('references', contextRef)
        : sandbox.references || [];
      const tray = getNode('references');
      tray.hidden = !refs.length;
      tray.replaceChildren();
      for (const ref of refs) {
        const chip = new FakeElement('div');
        chip.className = 'sourceChip';
        chip.textContent = ref.title || '';
        chip.dataset.id = ref.id || '';
        tray.append(chip);
      }
    },
    indexSessions: (rows) => {
      sandbox.threadIndex = buildThreadIndex(rows);
      sandbox.allSessions = rows;
    },
    conversation: (id) => {
      const index = sandbox.threadIndex || buildThreadIndex([]);
      return index.byTurn.get(id) || [];
    },
    module: undefined,
  };
  // Replace the backend factory with the in-memory test backend.
  sandbox.__draftBackend = backend;

  const context = vm.createContext(sandbox);
  contextRef = context;
  vm.runInContext(read('web', 'draft-store.js'), context, { filename: 'web/draft-store.js' });
  sandbox.NavoDrafts.createIndexedDbBackend = () => backend;
  vm.runInContext(read('web', 'draft-ui.js'), context, { filename: 'web/draft-ui.js' });
  vm.runInContext(read('web', 'app.js'), context, { filename: 'web/app.js' });
  vm.runInContext(
    `globalThis.draftKey = function () {
       const root = conversation(selected)[0]?.id;
       return root || selected || 'draft:' + (config?.workspace || '');
     };
     globalThis.__wb = {
       setState(next) {
         if (Object.hasOwn(next, 'config')) config = next.config;
         if (Object.hasOwn(next, 'selected')) selected = next.selected;
         if (Object.hasOwn(next, 'current')) current = next.current;
         if (Object.hasOwn(next, 'busy')) busy = next.busy;
         if (Object.hasOwn(next, 'page')) page = next.page;
         if (Object.hasOwn(next, 'threadIndex')) threadIndex = next.threadIndex;
         if (Object.hasOwn(next, 'allSessions')) allSessions = next.allSessions;
       },
       getState: () => ({ config, selected, current, busy, page }),
       getReferences: () => references,
       setReferences: (value) => { references = value; },
       restoreDraft, saveDraft, applyPersistedDraft, chooseDraftVersion,
       loadLocalDraftsForTarget, commitEditorDraft, captureDraftSnapshot,
       draftStorageMeta, preferences, submitRun, steerRun, clearLocalDrafts,
       beginDraftSend, finishDraftSend, draftMatchesSendSnapshot,
       boot: () => initializeWorkbench(epoch), openSession,
       getController: () => draftController,
       getStatusMap: () => draftStatusByTarget,
       getRecoveryMap: () => draftRecoveryByTarget,
       getNoticeMap: () => draftNoticesByTarget,
       getConfirmSet: () => draftNeedsConfirm,
       getRevisions: () => draftTargetRevisions,
       getDrafts: () => drafts,
       flush: () => (draftController ? draftController.flush() : Promise.resolve()),
     };`,
    context,
  );

  const wb = sandbox.__wb;

  return {
    sandbox,
    context,
    wb,
    backend,
    state,
    localStorage,
    sessionStorage,
    requests,
    getNode,
    click(node) {
      if (!node) throw new Error('missing node to click');
      node.dispatchEvent(new FakeEvent('click'));
    },
    input(value, options = {}) {
      const task = getNode('task');
      if (value !== undefined) task.value = value;
      if (options.selectionStart !== undefined) task.selectionStart = options.selectionStart;
      if (options.selectionEnd !== undefined) task.selectionEnd = options.selectionEnd;
      if (options.selectionDirection !== undefined)
        task.selectionDirection = options.selectionDirection;
      if (options.scrollTop !== undefined) task.scrollTop = options.scrollTop;
      task.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    },
    runTimers,
    async settle() {
      for (let i = 0; i < 8; i++) await Promise.resolve();
      await new Promise((resolve) => setImmediate(resolve));
      for (let i = 0; i < 8; i++) await Promise.resolve();
    },
    findAll(root, predicate) {
      const out = [];
      const walk = (node) => {
        if (!node) return;
        if (predicate(node)) out.push(node);
        for (const child of node.children || []) walk(child);
      };
      walk(root);
      return out;
    },
    buttonsByText(root, text) {
      return this.findAll(
        root,
        (node) => node.tagName === 'BUTTON' && (node.textContent || '').includes(text),
      );
    },
    setConfig(next) {
      wb.setState({ config: defaultConfig(next) });
    },
    setNewTask({ project = 'C:/work' } = {}) {
      wb.setState({
        config: defaultConfig({ workspace: project }),
        selected: '',
        current: null,
        page: 'chat',
        threadIndex: buildThreadIndex([]),
        allSessions: [],
      });
    },
    setConversation({ project = 'C:/work', root = 'root-1', status = 'completed' } = {}) {
      const record = {
        id: root,
        parent_id: null,
        workspace: project,
        task: 'Conversation task',
        status,
        events: [],
        assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
      };
      const rows = [record];
      wb.setState({
        config: defaultConfig({ workspace: project }),
        selected: root,
        current: record,
        page: 'chat',
        threadIndex: buildThreadIndex(rows),
        allSessions: rows,
      });
      return record;
    },
    async restore(next = null) {
      wb.restoreDraft(next);
      await this.settle();
      await this.settle();
    },
  };
}

function recordFor(harness, targetKey, overrides = {}) {
  return {
    schemaVersion: store.SCHEMA_VERSION,
    instanceId: 'inst-A',
    project: 'C:/work',
    scope: 'new',
    writerId: 'other-window',
    text: 'saved text',
    selectionStart: 0,
    selectionEnd: 0,
    selectionDirection: 'none',
    scrollTop: 0,
    mode: 'single',
    lead: 'claude',
    review: false,
    reviewer: '',
    workflow: '',
    suite: '',
    repairs: '1',
    isolate: true,
    baselineReset: false,
    limits: null,
    parallel: false,
    parallelCoding: false,
    parallelWorkers: [],
    references: [],
    revision: 1,
    updatedAt: 1000,
    targetKey,
    ...overrides,
  };
}

function seed(backend, record) {
  const clean = store.sanitizeStoredRecord(record);
  assert.ok(clean, 'seed record is valid');
  backend.state.rows.set(clean.id, plain(clean));
  return clean;
}

function jsonReply(body) {
  return { status: 200, ok: true, statusText: 'OK', json: async () => body };
}

// Prepare the initial overview shell used by a page reload with no resumed
// session. The boot request returns the minimal workbench snapshot.
function prepareBoot(harness, { sessions = [] } = {}) {
  harness.wb.setState({
    config: undefined,
    selected: '',
    current: null,
    busy: false,
    page: 'overview',
    threadIndex: buildThreadIndex(sessions),
    allSessions: sessions,
  });
  harness.sessionStorage.removeItem('navo.thread');
  harness.state.fetchHandler = async (entry) => {
    const url = String(entry.url);
    if (url.endsWith('/api/config')) return jsonReply(defaultConfig());
    if (url.endsWith('/api/registry'))
      return jsonReply({ revision: 1, profiles: defaultProfiles(), workflows: [] });
    if (url.endsWith('/api/projects')) return jsonReply(['C:/work']);
    if (url.endsWith('/api/sessions')) return jsonReply(sessions);
    if (url.endsWith('/api/connections')) return jsonReply([]);
    return jsonReply({});
  };
}

test('single saved draft restores exact text, selection, scroll and settings without sending', async () => {
  const backend = createBackend();
  const localStorage = memoryStorage();
  const sessionStorage = memoryStorage();
  const first = createHarness({ backend, localStorage, sessionStorage });
  first.setNewTask();
  await first.restore(null);
  const task = first.getNode('task');
  // First-time disclosure is visible before any save happens.
  assert.equal(first.getNode('draftDisclosure').hidden, false);
  first.click(first.getNode('draftDisclosureOk'));
  assert.equal(first.getNode('draftDisclosure').hidden, true);
  assert.equal(localStorage.getItem(store.DISCLOSURE_KEY), 'true');

  const text = '\u7B2C\u4E00\u884C \uD83D\uDE00\n\n  \u5C3E\u968F\u7A7A\u683C   \n\u6700\u540E\u4E00\u884C  ';
  first.getNode('peer').checked = true;
  first.getNode('reviewer').value = 'codex';
  first.getNode('suite').value = 'node';
  first.getNode('repairs').value = '2';
  first.getNode('isolate').checked = false;
  first.getNode('baselineReset').checked = true;
  first.getNode('limitSeconds').value = '90';
  first.getNode('limitCalls').value = '6';
  first.getNode('limitTokens').value = '12000';
  first.state.reviewPlan = true;
  first.wb.setReferences([
    { id: 'm1', part: 1, title: 'Memory A', engine: 'claude', text: 'not persisted' },
  ]);
  first.sandbox.renderReferences();
  first.input(text, {
    selectionStart: 4,
    selectionEnd: 9,
    selectionDirection: 'backward',
    scrollTop: 61,
  });
  first.runTimers(400);
  await first.settle();
  assert.equal(backend.state.rows.size, 1);
  const stored = [...backend.state.rows.values()][0];
  assert.equal(stored.text, text);
  assert.equal(stored.revision > 0, true);
  assert.equal(stored.reviewPlan, true);
  assert.deepEqual(plain(stored.references), [], 'references are not persisted');
  assert.equal(stored.hadReferences, true, 'only a missing-reference hint is persisted');
  assert.equal(JSON.stringify(stored).includes('Memory A'), false);
  assert.equal(JSON.stringify(stored).includes('not persisted'), false);
  assert.equal(Object.hasOwn(stored, 'baselineReset'), false, 'no authority is persisted');
  assert.equal(Object.hasOwn(stored, 'apiFiles'), false);
  assert.equal(Object.hasOwn(stored, 'handoff'), false);
  assert.equal(first.getNode('draftStatus').textContent, 'Saved on this device');

  // Simulate refresh: same browser profile + same tab writer, fresh page.
  const second = createHarness({ backend, localStorage, sessionStorage });
  second.setNewTask();
  await second.restore(null);
  assert.equal(second.requests.length, 0, 'restore does not send');
  assert.equal(second.state.preflightCalls, 0, 'restore does not inspect project files');
  assert.equal(second.state.confirmMessages.length, 0, 'restore does not ask to send');
  const restoredTask = second.getNode('task');
  assert.equal(restoredTask.value, text, 'text is restored literally');
  assert.equal(restoredTask.selectionStart, 4);
  assert.equal(restoredTask.selectionEnd, 9);
  assert.equal(restoredTask.selectionDirection, 'backward');
  assert.equal(restoredTask.scrollTop, 61);
  assert.equal(second.getNode('lead').value, 'claude');
  assert.equal(second.getNode('peer').checked, true);
  assert.equal(second.getNode('reviewer').value, 'codex');
  assert.equal(second.getNode('suite').value, 'node');
  assert.equal(second.getNode('repairs').value, '2');
  assert.equal(second.getNode('isolate').checked, false);
  assert.equal(
    second.getNode('baselineReset').checked,
    false,
    'execution-authority verification reset is not restored',
  );
  assert.equal(second.getNode('limitSeconds').value, '90');
  assert.equal(second.getNode('limitCalls').value, '6');
  assert.equal(second.getNode('limitTokens').value, '12000');
  assert.equal(second.state.reviewPlan, true, 'review plan option is preserved when available');
  assert.deepEqual(plain(second.wb.getReferences()), [], 'references require reselection');
  assert.equal(second.getNode('draftNotice').hidden, false);
  assert.match(
    second.getNode('draftNoticeText').textContent,
    /Some saved references are unavailable\. Check them before sending\./,
  );
  assert.equal(second.getNode('send').disabled, true);
  second.click(second.getNode('draftConfirm'));
  await second.settle();
  assert.equal(second.wb.getConfirmSet().size, 0);
  assert.equal(second.getNode('draftStatus').textContent, 'Saved on this device');
  assert.equal(second.getNode('draftDisclosure').hidden, true, 'disclosure acknowledged');
  assert.equal(second.state.resetApiFilesCalls > 0, true, 'approved files are reset, not restored');
  assert.equal(second.state.preflightCalls, 0);
});

test('multiple saved versions show local preview and require an explicit choice', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(backend, recordFor(null, target, { writerId: 'w-1', text: 'Alpha version\n  ', lead: 'claude' }));
  seed(
    backend,
    recordFor(null, target, {
      writerId: 'w-2',
      text: 'Beta version 😀',
      lead: 'codex',
      suite: 'node',
      updatedAt: 2000,
    }),
  );
  const harness = createHarness({ backend });
  harness.setNewTask();
  await harness.restore(null);
  const recovery = harness.getNode('draftRecovery');
  assert.equal(recovery.hidden, false);
  assert.equal(harness.getNode('task').value, '', 'no last-writer-wins auto restore');
  const previews = harness.findAll(recovery, (node) => node.className === 'draftVersionPreview');
  assert.deepEqual(
    previews.map((node) => node.textContent).sort(),
    ['Alpha version\n  ', 'Beta version 😀'].sort(),
  );
  const restoreButtons = harness.findAll(
    recovery,
    (node) => node.className === 'draftPrimary',
  );
  assert.equal(restoreButtons.length, 2);
  // Backend still holds both versions; loading did not overwrite either.
  assert.equal(backend.state.rows.size, 2);
  // Pick the Beta version (first because newest).
  const betaIndex = previews.findIndex((node) => node.textContent === 'Beta version 😀');
  harness.click(restoreButtons[betaIndex]);
  await harness.settle();
  assert.equal(harness.getNode('task').value, 'Beta version 😀');
  assert.equal(harness.getNode('lead').value, 'codex');
  assert.equal(harness.getNode('suite').value, 'node');
  assert.equal(recovery.hidden, true);
  assert.equal(backend.state.rows.size, 2, 'choosing does not delete the other window');

  // Existing editor text is not replaced without an explicit confirmation.
  const typed = createHarness({ backend });
  typed.setNewTask();
  await typed.restore(null);
  // Multiple versions are shown first; dismiss then type.
  typed.click(typed.buttonsByText(typed.getNode('draftRecovery'), 'Dismiss')[0]);
  typed.input('my own text');
  typed.runTimers(400);
  await typed.settle();
  typed.state.confirmResult = false;
  const buttons = typed.findAll(
    typed.getNode('draftRecovery'),
    (node) => node.className === 'draftPrimary',
  );
  // Reopen the preview list from the Saved drafts button if hidden.
  if (!buttons.length) typed.click(typed.getNode('draftShowVersions'));
  const reopened = typed.findAll(
    typed.getNode('draftRecovery'),
    (node) => node.className === 'draftPrimary',
  );
  typed.click(reopened[0]);
  assert.equal(typed.getNode('task').value, 'my own text');
  assert.match(typed.state.confirmMessages.at(-1), /Replace the current draft/);
  typed.state.confirmResult = true;
  typed.click(reopened[0]);
  assert.notEqual(typed.getNode('task').value, 'my own text');
});

test('async load after input changed shows a recovery prompt instead of overwriting', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(backend, recordFor(null, target, { writerId: 'w-old', text: 'from previous session' }));
  const gate = deferred();
  backend.state.loadGate = gate;
  const harness = createHarness({ backend });
  harness.setNewTask();
  harness.wb.restoreDraft(null);
  harness.input('typed while loading');
  gate.resolve();
  await harness.settle();
  await harness.settle();
  assert.equal(harness.getNode('task').value, 'typed while loading');
  assert.equal(harness.getNode('draftRecovery').hidden, false);
  const previews = harness.findAll(
    harness.getNode('draftRecovery'),
    (node) => node.className === 'draftVersionPreview',
  );
  assert.equal(previews[0].textContent, 'from previous session');
  assert.equal(harness.wb.getConfirmSet().size, 0);

  // Stale load from another project is ignored after switching projects.
  const backend2 = createBackend();
  const targetA = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(backend2, recordFor(null, targetA, { writerId: 'w-old', text: 'project A draft' }));
  const gate2 = deferred();
  backend2.state.loadGate = gate2;
  const switchHarness = createHarness({ backend: backend2 });
  switchHarness.setNewTask({ project: 'C:/work' });
  switchHarness.wb.restoreDraft(null);
  backend2.state.loadGate = null;
  switchHarness.setNewTask({ project: 'C:/other' });
  switchHarness.wb.restoreDraft(null);
  await switchHarness.settle();
  gate2.resolve();
  await switchHarness.settle();
  await switchHarness.settle();
  assert.equal(switchHarness.getNode('task').value, '');
  assert.equal(switchHarness.getNode('draftRecovery').hidden, true);
});

test('projects, sessions and windows keep separate drafts without cross restore', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setNewTask({ project: 'C:/work' });
  await harness.restore(null);
  harness.input('work new task');
  harness.runTimers(400);
  await harness.settle();

  harness.wb.saveDraft();
  harness.setNewTask({ project: 'C:/other' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, '');
  harness.input('other new task');
  harness.runTimers(400);
  await harness.settle();

  // Sessions in the same project stay separate.
  harness.wb.saveDraft();
  harness.setConversation({ project: 'C:/work', root: 'chat-one' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, '');
  harness.input('session one draft');
  harness.runTimers(400);
  await harness.settle();
  harness.wb.saveDraft();
  harness.setConversation({ project: 'C:/work', root: 'chat-two' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, '');
  harness.input('session two draft');
  harness.runTimers(400);
  await harness.settle();
  harness.wb.saveDraft();

  harness.setConversation({ project: 'C:/work', root: 'chat-one' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, 'session one draft');
  harness.setConversation({ project: 'C:/work', root: 'chat-two' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, 'session two draft');

  // A second window with its own writer id keeps a separate version.
  const windowTwoStorage = memoryStorage();
  const windowOneStorage = memoryStorage();
  const twoBackend = createBackend();
  const one = createHarness({
    backend: twoBackend,
    sessionStorage: windowOneStorage,
  });
  one.setNewTask();
  await one.restore(null);
  one.input('window one text');
  one.runTimers(400);
  await one.settle();

  const two = createHarness({
    backend: twoBackend,
    sessionStorage: windowTwoStorage,
  });
  two.setNewTask();
  await two.restore(null);
  // A fresh window restores the single saved copy, then edits its own writer
  // copy without overwriting the first window's stored version.
  assert.equal(two.getNode('task').value, 'window one text');
  two.input('window two text');
  two.runTimers(400);
  await two.settle();
  const rows = [...twoBackend.state.rows.values()];
  assert.equal(rows.length, 2);
  assert.deepEqual(rows.map((row) => row.text).sort(), ['window one text', 'window two text']);
  assert.equal(new Set(rows.map((row) => row.writerId)).size, 2);
  // A third window sees two distinct versions and must choose one.
  const three = createHarness({ backend: twoBackend });
  three.setNewTask();
  await three.restore(null);
  assert.equal(three.getNode('draftRecovery').hidden, false);
  assert.equal(three.getNode('task').value, '');
  const previews = three.findAll(
    three.getNode('draftRecovery'),
    (node) => node.className === 'draftVersionPreview',
  );
  assert.deepEqual(
    previews.map((node) => node.textContent).sort(),
    ['window one text', 'window two text'],
  );
});

test('missing members and references require confirmation before sending', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(
    backend,
    recordFor(null, target, {
      writerId: 'w-old',
      text: 'restore with missing team',
      lead: 'claude',
      review: true,
      reviewer: 'ghost-reviewer',
      parallel: true,
      parallelWorkers: ['codex', 'ghost-worker'],
      suite: 'node',
      references: [
        { id: 'ref-1', part: 0, title: 'Memory A', engine: 'claude', text: 'private body' },
      ],
    }),
  );
  const harness = createHarness({ backend });
  harness.setNewTask();
  harness.getNode('peer').checked = true;
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, 'restore with missing team');
  assert.equal(harness.getNode('reviewer').value === 'ghost-reviewer', false);
  assert.equal(harness.getNode('peer').checked, false, 'missing reviewer is not kept enabled');
  assert.deepEqual(plain(harness.state.workers), ['codex']);
  assert.equal(harness.wb.getReferences().length, 0, 'saved references are never restored');
  const stored = [...backend.state.rows.values()][0];
  assert.deepEqual(plain(stored.references), [], 'reference ids and bodies are not persisted');
  assert.equal(stored.hadReferences, true, 'only the missing-reference hint is persisted');
  const notice = harness.getNode('draftNotice');
  assert.equal(notice.hidden, false);
  const text = harness.getNode('draftNoticeText').textContent;
  assert.match(text, /saved reviewer is unavailable/);
  assert.match(text, /saved team members are unavailable/);
  assert.match(text, /Some saved references are unavailable\. Check them before sending\./);
  assert.equal(harness.getNode('draftConfirm').hidden, false);
  assert.equal(harness.getNode('send').disabled, true, 'send requires confirmation');
  harness.click(harness.getNode('draftConfirm'));
  assert.equal(harness.getNode('draftNotice').hidden, true);
  assert.equal(harness.wb.getConfirmSet().size, 0);

  // Unavailable test runner and lead are also left for explicit confirmation.
  const backend2 = createBackend();
  seed(
    backend2,
    recordFor(null, target, {
      writerId: 'w-old',
      text: 'missing lead',
      lead: 'ghost-lead',
      suite: 'node',
      limits: { max_seconds: '45', max_agent_calls: '', max_reported_tokens: '' },
      isolate: false,
    }),
  );
  const harness2 = createHarness({
    backend: backend2,
    profiles: defaultProfiles(),
  });
  harness2.setNewTask();
  harness2.sandbox.catalog.profiles = harness2.sandbox.profiles;
  harness2.wb.setState({
    config: defaultConfig({ tools: { claude: true, codex: true, node: false } }),
  });
  await harness2.restore(null);
  assert.equal(harness2.getNode('task').value, 'missing lead');
  assert.equal(harness2.getNode('lead').value, 'claude', 'default team is shown, not silent send');
  assert.equal(harness2.getNode('suite').value, '', 'unavailable runner is cleared');
  assert.equal(harness2.getNode('limitSeconds').value, '45', 'safe limits still restore');
  assert.equal(harness2.getNode('draftNotice').hidden, false);
  assert.match(harness2.getNode('draftNoticeText').textContent, /saved lead agent is unavailable/);
  assert.match(harness2.getNode('draftNoticeText').textContent, /test runner is unavailable/);
  assert.equal(harness2.getNode('send').disabled, true);
  assert.equal(harness2.requests.length, 0);
});

test('send captures a revision, keeps new typing and deletes only the submitted version', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setConversation({ project: 'C:/work', root: 'root-1', status: 'completed' });
  await harness.restore(null);
  const task = harness.getNode('task');
  harness.input('follow up');
  harness.runTimers(400);
  await harness.settle();
  assert.equal(backend.state.rows.size, 1);

  const response = deferred();
  harness.state.fetchHandler = async (entry) => {
    if (entry.url.endsWith('/api/sessions')) return response.promise;
    return { status: 200, ok: true, statusText: 'OK', json: async () => ({}) };
  };
  const sending = harness.wb.submitRun();
  await harness.settle();
  assert.equal(harness.requests.length, 1);
  assert.equal(JSON.parse(harness.requests[0].init.body).task, 'follow up');
  assert.equal(task.readOnly, false, 'composer stays editable while waiting');

  harness.input('typed while waiting', {
    selectionStart: 5,
    selectionEnd: 5,
    scrollTop: 12,
  });
  harness.runTimers(400);
  await harness.settle();
  const record = {
    id: 'turn-2',
    parent_id: 'root-1',
    workspace: 'C:/work',
    task: 'follow up',
    status: 'queued',
    peer_review: false,
    events: [],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  };
  response.resolve({ status: 200, ok: true, statusText: 'OK', json: async () => record });
  await sending;
  await harness.settle();
  await harness.settle();
  assert.equal(harness.requests.length, 1, 'no automatic resend');
  assert.equal(task.value, 'typed while waiting', 'new content survives the confirmed send');
  const rows = [...backend.state.rows.values()];
  assert.equal(rows.length, 1);
  assert.equal(rows[0].text, 'typed while waiting');
  assert.equal(rows[0].revision, 2);
  assert.ok(backend.state.deletes.some((entry) => entry.revision === 1));
  assert.equal(harness.wb.getRevisions().get(rows[0].targetKey) >= 2, true);

  // A clean send clears the editor and removes the submitted stored version.
  harness.setConversation({ project: 'C:/work', root: 'root-2', status: 'completed' });
  await harness.restore(null);
  harness.input('send this cleanly');
  harness.runTimers(400);
  await harness.settle();
  assert.equal(backend.state.rows.size, 2);
  const cleanResponse = deferred();
  harness.state.fetchHandler = async (entry) => {
    if (entry.url.endsWith('/api/sessions')) return cleanResponse.promise;
    return { status: 200, ok: true, statusText: 'OK', json: async () => ({}) };
  };
  const cleanSending = harness.wb.submitRun();
  await harness.settle();
  cleanResponse.resolve({
    status: 200,
    ok: true,
    statusText: 'OK',
    json: async () => ({
      id: 'turn-3',
      parent_id: 'root-2',
      workspace: 'C:/work',
      task: 'send this cleanly',
      status: 'queued',
      events: [],
      assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
    }),
  });
  await cleanSending;
  await harness.settle();
  await harness.settle();
  const remaining = [...backend.state.rows.values()];
  assert.equal(
    remaining.some((row) => row.text === 'send this cleanly'),
    false,
    'submitted version is removed',
  );
});

test('failed or unconfirmed sends retain the draft and never resend automatically', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setConversation({ project: 'C:/work', root: 'root-1', status: 'completed' });
  await harness.restore(null);
  harness.input('do not lose me');
  harness.runTimers(400);
  await harness.settle();
  harness.state.fetchHandler = async () => {
    throw new Error('network down');
  };
  await harness.wb.submitRun();
  await harness.settle();
  assert.equal(harness.getNode('task').value, 'do not lose me');
  assert.equal(harness.requests.length, 1);
  assert.equal(harness.getNode('draftNotice').hidden, false);
  assert.match(
    harness.getNode('draftNoticeText').textContent,
    /Send was not confirmed\. Check the conversation before sending again\./,
  );
  assert.equal([...backend.state.rows.values()][0].text, 'do not lose me');
  await harness.settle();
  assert.equal(harness.requests.length, 1, 'failure does not trigger an automatic resend');

  // Steer: unknown delivery keeps the draft; confirmed delivery clears it.
  const steerHarness = createHarness({ backend: createBackend() });
  const running = steerHarness.setConversation({
    project: 'C:/work',
    root: 'run-a',
    status: 'running',
  });
  running.steerable = true;
  steerHarness.wb.setState({ selected: 'run-a', current: running });
  await steerHarness.restore(running);
  steerHarness.input('steer instruction');
  steerHarness.runTimers(400);
  await steerHarness.settle();
  const firstSteer = deferred();
  steerHarness.state.fetchHandler = async (entry) => {
    if (String(entry.url).endsWith('/steer')) return firstSteer.promise;
    return { status: 200, ok: true, statusText: 'OK', json: async () => ({}) };
  };
  const unknownRun = steerHarness.wb.steerRun(running, 'steer instruction');
  firstSteer.resolve({
    status: 200,
    ok: true,
    statusText: 'OK',
    json: async () => ({ status: 'unknown' }),
  });
  await unknownRun;
  await steerHarness.settle();
  assert.equal(steerHarness.getNode('task').value, 'steer instruction');
  assert.equal(steerHarness.requests.length, 1);
  assert.equal(steerHarness.wb.getConfirmSet().size, 0);

  const secondSteer = deferred();
  steerHarness.state.fetchHandler = async (entry) => {
    if (String(entry.url).endsWith('/steer')) return secondSteer.promise;
    return { status: 200, ok: true, statusText: 'OK', json: async () => ({}) };
  };
  const deliveredRun = steerHarness.wb.steerRun(running, 'steer instruction');
  secondSteer.resolve({
    status: 200,
    ok: true,
    statusText: 'OK',
    json: async () => ({ status: 'delivered' }),
  });
  await deliveredRun;
  await steerHarness.settle();
  assert.equal(steerHarness.getNode('task').value, '');
  assert.equal(steerHarness.wb.getDrafts().size, 0);
});

test('write failures, local-saving toggle and clear entry behave durably', async () => {
  const backend = createBackend();
  const localStorage = memoryStorage();
  const harness = createHarness({ backend, localStorage });
  harness.setNewTask();
  await harness.restore(null);
  harness.click(harness.getNode('draftDisclosureOk'));

  backend.state.failPut = true;
  harness.input('unsaved text');
  harness.runTimers(400);
  await harness.settle();
  assert.equal(harness.getNode('task').value, 'unsaved text', 'memory cache keeps the text');
  assert.equal(harness.getNode('draftStatus').textContent, 'Draft not saved on this device');
  assert.equal(harness.getNode('draftRetry').hidden, false);
  assert.equal(backend.state.rows.size, 0);
  backend.state.failPut = false;
  harness.click(harness.getNode('draftRetry'));
  await harness.settle();
  assert.equal(harness.getNode('draftStatus').textContent, 'Saved on this device');
  assert.equal(backend.state.rows.size, 1);

  // Turning local saving off keeps drafts in memory only.
  const toggle = harness.getNode('draftSaveToggle');
  toggle.checked = false;
  toggle.dispatchEvent({ type: 'change' });
  assert.equal(localStorage.getItem(store.LOCAL_SAVE_KEY), 'false');
  assert.equal(harness.getNode('draftStatus').textContent, 'Local saving is off — drafts are kept in memory only');
  const putsBefore = backend.state.puts.length;
  harness.input('memory only text');
  harness.runTimers(400);
  await harness.settle();
  assert.equal(backend.state.puts.length, putsBefore);
  assert.equal([...backend.state.rows.values()][0].text, 'unsaved text');
  // Navigating away and back keeps the memory draft while local saving is off.
  harness.wb.saveDraft();
  harness.setNewTask({ project: 'C:/other' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, '');
  harness.wb.saveDraft();
  harness.setNewTask({ project: 'C:/work' });
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, 'memory only text');
  // Re-enabling saves the current memory draft again.
  toggle.checked = true;
  toggle.dispatchEvent({ type: 'change' });
  await harness.settle();
  assert.equal(localStorage.getItem(store.LOCAL_SAVE_KEY), 'true');
  assert.equal(
    [...backend.state.rows.values()].some((row) => row.text === 'memory only text'),
    true,
  );

  // Clear removes stored drafts after confirmation.
  harness.state.confirmResult = false;
  harness.click(harness.getNode('draftClear'));
  await harness.settle();
  assert.equal(backend.state.rows.size >= 1, true);
  harness.state.confirmResult = true;
  harness.click(harness.getNode('draftClear'));
  await harness.settle();
  assert.equal(backend.state.rows.size, 0);
  assert.equal(backend.state.clears, 1);
  assert.equal(harness.getNode('draftStatus').textContent, 'Local drafts cleared');
  assert.equal(harness.getNode('task').value, 'memory only text', 'clear does not delete editor text');
});

test('saved draft rows never carry execution authorization', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  // Even a legacy row with extra authority fields is sanitized on load/save.
  backend.state.rows.set('legacy', {
    ...recordFor(null, target, { writerId: 'w-old', text: 'legacy draft' }),
    handoff: { parentId: 'p', task: 'approved' },
    apiFiles: { paths: ['.env'], previews: [{ path: '.env', content: 'secret' }] },
    approved_paths: ['.env'],
    authorization: { apply: true },
  });
  const harness = createHarness({ backend });
  harness.setNewTask();
  await harness.restore(null);
  assert.equal(harness.getNode('task').value, 'legacy draft');
  assert.equal(harness.state.resetApiFilesCalls > 0, true);
  assert.equal(typeof harness.sandbox.pendingHandoff, 'undefined');
  harness.input('edited draft');
  harness.runTimers(400);
  await harness.settle();
  const saved = [...backend.state.rows.values()].find((row) => row.text === 'edited draft');
  assert.ok(saved);
  assert.equal(Object.hasOwn(saved, 'handoff'), false);
  assert.equal(Object.hasOwn(saved, 'apiFiles'), false);
  assert.equal(Object.hasOwn(saved, 'approved_paths'), false);
  assert.equal(Object.hasOwn(saved, 'authorization'), false);
  assert.equal(JSON.stringify(saved).includes('secret'), false);
});

test('page hide flushes the pending debounced draft synchronously', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setNewTask();
  await harness.restore(null);
  harness.input('flush before unload');
  assert.equal(backend.state.puts.length, 0, 'debounce has not fired yet');
  harness.sandbox.window.dispatchEvent({ type: 'pagehide' });
  await harness.settle();
  assert.equal(
    [...backend.state.rows.values()].some((row) => row.text === 'flush before unload'),
    true,
  );
});

test('reload on initial overview reveals chat with a restored new-task draft', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(
    backend,
    recordFor(null, target, {
      writerId: 'w-old',
      text: 'reloaded draft 😺  ',
      selectionStart: 3,
      selectionEnd: 6,
      selectionDirection: 'backward',
      scrollTop: 24,
      hadReferences: true,
    }),
  );
  const harness = createHarness({ backend });
  prepareBoot(harness);
  await harness.wb.boot();
  await harness.settle();
  await harness.settle();
  assert.equal(harness.wb.getState().page, 'chat', 'overview reveals the new-task chat');
  assert.equal(harness.wb.getState().selected, '');
  assert.equal(harness.getNode('task').value, 'reloaded draft 😺  ', 'text is not cleared');
  assert.equal(harness.getNode('task').selectionStart, 3);
  assert.equal(harness.getNode('task').selectionEnd, 6);
  assert.equal(harness.getNode('task').selectionDirection, 'backward');
  assert.equal(harness.getNode('task').scrollTop, 24);
  assert.equal(harness.getNode('draftNotice').hidden, false);
  assert.equal(harness.getNode('draftConfirm').hidden, false);
  assert.equal(harness.getNode('send').disabled, true, 'confirmation guard stays armed');
  assert.equal(harness.requests.length, 5, 'boot only reads the initial snapshot');
  assert.equal(harness.requests.some((entry) => entry.init.method === 'POST'), false);
});

test('reload on initial overview reveals chat with saved draft chooser', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(backend, recordFor(null, target, { writerId: 'w-1', text: 'Alpha chooser' }));
  seed(
    backend,
    recordFor(null, target, { writerId: 'w-2', text: 'Beta chooser', updatedAt: 2000 }),
  );
  const harness = createHarness({ backend });
  prepareBoot(harness);
  await harness.wb.boot();
  await harness.settle();
  await harness.settle();
  assert.equal(harness.wb.getState().page, 'chat');
  assert.equal(harness.getNode('task').value, '');
  assert.equal(harness.getNode('draftRecovery').hidden, false);
  const previews = harness.findAll(
    harness.getNode('draftRecovery'),
    (node) => node.className === 'draftVersionPreview',
  );
  assert.deepEqual(
    previews.map((node) => node.textContent).sort(),
    ['Alpha chooser', 'Beta chooser'],
  );
});

test('reload overview does not select drafts from other scopes', async () => {
  const backend = createBackend();
  const otherTarget = store.targetKey({
    instanceId: 'inst-A',
    project: 'C:/work',
    scope: 'root-1',
  });
  seed(backend, recordFor(null, otherTarget, { writerId: 'w-old', text: 'conversation draft', scope: 'root-1' }));
  const harness = createHarness({ backend });
  prepareBoot(harness);
  await harness.wb.boot();
  await harness.settle();
  await harness.settle();
  assert.equal(harness.wb.getState().page, 'overview', 'no draft in the new-task scope');
  assert.equal(harness.wb.getState().selected, '');
  assert.equal(harness.getNode('task').value, '');
  assert.equal(harness.getNode('draftRecovery').hidden, true);
});

test('initial overview reveal does not override navigation during async load', async () => {
  const backend = createBackend();
  const target = store.targetKey({ instanceId: 'inst-A', project: 'C:/work', scope: 'new' });
  seed(backend, recordFor(null, target, { writerId: 'w-old', text: 'late draft' }));
  const gate = deferred();
  backend.state.loadGate = gate;
  const harness = createHarness({ backend });
  prepareBoot(harness);
  await harness.wb.boot();
  harness.wb.setState({ page: 'board' });
  gate.resolve();
  await harness.settle();
  await harness.settle();
  assert.equal(harness.wb.getState().page, 'board', 'user navigation is preserved');
  assert.equal(harness.wb.getState().selected, '');
});

test('clicking New Task keeps an existing unsent new-task draft', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setNewTask();
  await harness.restore(null);
  harness.input('unsent new task draft');
  harness.runTimers(400);
  await harness.settle();
  assert.equal(backend.state.rows.size, 1);
  harness.click(harness.getNode('new'));
  await harness.settle();
  assert.equal(harness.wb.getState().page, 'chat');
  assert.equal(harness.getNode('task').value, 'unsent new task draft');
  assert.equal(backend.state.rows.size, 1);
  assert.equal([...backend.state.rows.values()][0].text, 'unsent new task draft');
  assert.equal(backend.state.deletes.length, 0, 'the draft version is not deleted');
});

test('late send response does not navigate away from a fresh new-task draft', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setNewTask();
  await harness.restore(null);
  harness.input('first new task');
  harness.runTimers(400);
  await harness.settle();
  const response = deferred();
  harness.state.fetchHandler = async (entry) => {
    if (entry.url.endsWith('/api/sessions')) return response.promise;
    return jsonReply({});
  };
  const sending = harness.wb.submitRun();
  await harness.settle();
  harness.input('fresh new-task draft');
  harness.runTimers(400);
  await harness.settle();
  const record = {
    id: 'new-root',
    parent_id: null,
    workspace: 'C:/work',
    task: 'first new task',
    status: 'queued',
    peer_review: false,
    events: [],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  };
  response.resolve(jsonReply(record));
  await sending;
  await harness.settle();
  await harness.settle();
  const state = harness.wb.getState();
  assert.equal(state.selected, '', 'stays on the new task instead of opening the response');
  assert.equal(state.page, 'chat');
  assert.equal(harness.getNode('task').value, 'fresh new-task draft');
  const rows = [...backend.state.rows.values()];
  assert.equal(rows.length, 1);
  assert.equal(rows[0].text, 'fresh new-task draft');
});

test('late send response with a differing snapshot keeps the fresh draft and selection', async () => {
  const backend = createBackend();
  const harness = createHarness({ backend });
  harness.setConversation({ project: 'C:/work', root: 'root-1', status: 'completed' });
  await harness.restore(null);
  harness.input('first message');
  harness.runTimers(400);
  await harness.settle();
  const response = deferred();
  harness.state.fetchHandler = async (entry) => {
    if (entry.url.endsWith('/api/sessions')) return response.promise;
    return jsonReply({});
  };
  const sending = harness.wb.submitRun();
  await harness.settle();
  harness.input('fresh draft typed while waiting');
  harness.runTimers(400);
  await harness.settle();
  const record = {
    id: 'turn-2',
    parent_id: 'root-1',
    workspace: 'C:/work',
    task: 'first message',
    status: 'queued',
    peer_review: false,
    events: [],
    assignment: { lead: { id: 'claude' }, reviewer: null, workflow: null },
  };
  response.resolve(jsonReply(record));
  await sending;
  await harness.settle();
  await harness.settle();
  const state = harness.wb.getState();
  assert.equal(state.selected, 'root-1', 'selection is preserved');
  assert.equal(state.current?.id, 'root-1');
  assert.equal(harness.getNode('task').value, 'fresh draft typed while waiting');
  const rows = [...backend.state.rows.values()];
  assert.equal(rows.length, 1);
  assert.equal(rows[0].text, 'fresh draft typed while waiting');
});

test('draft UI CSS exposes the recovery and status controls', () => {
  const css = read('web', 'drafts.css');
  for (const marker of ['.draftPanel', '.draftRecovery', '.draftNotice', '.draftToggle']) {
    assert.ok(css.includes(marker), marker);
  }
});
