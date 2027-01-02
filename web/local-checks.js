// Local change checks UI (Navo 0.7.0).
//
// Integrated into the delivery page. It previews the read-only worktree
// snapshot, lets the user confirm an exact scoped run (existing test case,
// input/output sample or Cargo package:test), polls the run, and renders a
// minimal result with freshness checks before the Markdown summary can be
// copied. The panel never starts a full test suite and never writes project
// files, commits or browser storage.
(function (root) {
  'use strict';

  const model =
    root.LocalChecksModel ||
    (typeof require === 'function' ? require('./local-checks-model.js') : null);
  const scope =
    root.LocalChecksScope ||
    (typeof require === 'function' ? require('./local-checks-scope.js') : null);
  const repair =
    root.LocalChecksRepair ||
    (typeof require === 'function' ? require('./local-checks-repair.js') : null);
  if (!model || !scope) return;

  const t = (key) => model.translate(key);
  const format = (key, values = {}) => model.formatKey(key, values);
  const POLL_MS = 800;

  function nowMs() {
    return Date.now();
  }

  function make(tag, cls, value, parent, doc) {
    const item = doc.createElement(tag);
    if (cls) item.className = cls;
    if (value !== undefined && value !== null && value !== '') item.textContent = String(value);
    if (parent) parent.append(item);
    return item;
  }

  function button(parent, label, cls, onClick, doc) {
    const btn = make('button', cls, label, parent, doc);
    btn.type = 'button';
    btn.onclick = onClick;
    return btn;
  }

  function field(doc, parent, labelText, control, cls = '') {
    const wrap = make('label', 'localChecksField' + (cls ? ' ' + cls : ''), '', parent, doc);
    make('span', 'localChecksFieldLabel', t(labelText), wrap, doc);
    wrap.append(control);
    return wrap;
  }

  function emptyForm() {
    return {
      suite: 'node',
      mode: 'regression',
      casePath: '',
      caseName: '',
      guards: [],
      module: '',
      exportName: '',
      argsText: '',
      expectedText: '',
      cargoTarget: '',
    };
  }

  function readSaveReplayPreference() {
    try {
      return root.localStorage?.getItem('navo.localChecks.saveReplay') === 'true';
    } catch {
      return false;
    }
  }

  function writeSaveReplayPreference(enabled) {
    try {
      root.localStorage?.setItem('navo.localChecks.saveReplay', enabled ? 'true' : 'false');
    } catch {
      // Storage may be unavailable in tests or private contexts.
    }
  }

  function repairStartKey(project, runId) {
    return String(project || '') + '\n' + String(runId || '');
  }

  function readRepairStarted() {
    try {
      const raw = root.localStorage?.getItem('navo.localChecks.repairStarted');
      if (!raw) return {};
      const list = JSON.parse(raw);
      const out = {};
      if (Array.isArray(list))
        for (const item of list) if (typeof item === 'string') out[item] = true;
      return out;
    } catch {
      return {};
    }
  }

  function markRepairStarted(project, runId) {
    const key = repairStartKey(project, runId);
    if (!key || state.repairStarted[key]) return;
    state.repairStarted = { ...state.repairStarted, [key]: true };
    try {
      const keys = Object.keys(state.repairStarted).slice(-200);
      root.localStorage?.setItem('navo.localChecks.repairStarted', JSON.stringify(keys));
    } catch {
      // Storage may be unavailable; the in-memory marker still applies.
    }
  }

  function isRepairStarted(project, runId) {
    return !!state.repairStarted[repairStartKey(project, runId)];
  }

  const state = {
    project: '',
    host: null,
    ticket: 0,
    source: 'worktree',
    previewsBySource: {},
    carriedCase: null,
    legacyServer: false,
    previewSeq: 0,
    previewRequestSource: '',
    previewRequestReplay: '',
    previewDiffs: {},
    compareOpen: false,
    previewConsumed: false,
    replayFrom: '',
    replaySource: '',
    saveReplay: readSaveReplayPreference(),
    repairByRun: {},
    repairStarted: readRepairStarted(),
    reportDetails: {},
    detailRequested: {},
    detailLoading: {},
    matchByRun: {},
    preview: null,
    previewLoading: false,
    previewError: '',
    form: emptyForm(),
    confirm: false,
    submitting: false,
    submitError: '',
    idempotency: { signature: '', key: '' },
    run: null,
    runMeta: {},
    pollTimer: null,
    pollToken: 0,
    pollRunId: '',
    canceling: false,
    cancelError: '',
    freshness: {},
    copyState: { id: '', loading: false, error: '', copied: false },
    history: [],
    historyLoaded: false,
    historyLoading: false,
    historyError: '',
    clearing: false,
    pendingPreview: false,
    lastByProject: {},
    pathsOpen: false,
    markdownOpen: false,
    detailOpen: false,
    refs: null,
    idempotencyCounter: 0,
  };

  function currentProject() {
    const cfg = typeof config !== 'undefined' ? config : root.config;
    return cfg && typeof cfg.workspace === 'string' ? cfg.workspace.trim() : '';
  }

  function apiCall(path, body, method) {
    const fn = typeof api === 'function' ? api : root.api;
    if (typeof fn !== 'function') return Promise.reject(Error('Local API is unavailable.'));
    return fn(path, body, method);
  }

  function notify(message) {
    if (typeof warn === 'function') warn(message);
    else if (typeof root.warn === 'function') root.warn(message);
  }

  function selectedSource() {
    return model.normalizeSource(state.source);
  }

  function sourceLabel(source) {
    return t(model.normalizeSource(source) === 'index' ? 'Staged area (index)' : 'Worktree');
  }

  function sourceSnapshotTitle(source) {
    return model.normalizeSource(source) === 'index'
      ? t('Staged area snapshot')
      : t('Worktree snapshot');
  }

  // Switching the verified version clears authorization and any in-flight
  // preview or confirmation for the previous source, then reads the new one.
  function setSource(next) {
    const value = model.normalizeSource(next);
    if (value === selectedSource()) return;
    const previous = state.preview;
    state.carriedCase =
      !state.replayFrom &&
      value === 'index' &&
      previous &&
      previous.source === 'worktree' &&
      state.form.mode === 'regression' &&
      model.safeRelativePath(state.form.casePath)
        ? { path: model.safeRelativePath(state.form.casePath) }
        : null;
    state.source = value;
    state.confirm = false;
    state.submitError = '';
    state.previewError = '';
    state.preview = null;
    state.previewDiffs = {};
    state.compareOpen = false;
    state.previewConsumed = false;
    state.previewLoading = false;
    state.previewRequestSource = '';
    state.previewRequestReplay = '';
    state.idempotency = { signature: '', key: '' };
    state.previewSeq += 1;
    if (state.refs?.confirmEl) state.refs.confirmEl.checked = false;
    render();
    if (!state.project) return;
    previewLocalChecks({ source: value, clearRun: true });
  }

  function newIdempotencyKey() {
    const cryptoApi = root.crypto;
    if (cryptoApi && typeof cryptoApi.randomUUID === 'function') {
      try {
        const value = cryptoApi.randomUUID();
        if (typeof value === 'string' && value) return value;
      } catch {
        // Fall back to a local random key when crypto is unavailable.
      }
    }
    state.idempotencyCounter += 1;
    return (
      'local-check-' +
      nowMs().toString(36) +
      '-' +
      state.idempotencyCounter.toString(36) +
      '-' +
      Math.random().toString(36).slice(2, 10)
    );
  }

  function clearPoll() {
    if (state.pollTimer !== null) {
      const clear = typeof clearTimeout === 'function' ? clearTimeout : root.clearTimeout;
      if (typeof clear === 'function') clear(state.pollTimer);
    }
    state.pollTimer = null;
    state.pollRunId = '';
    state.pollToken += 1;
  }

  function resetProject(project) {
    clearPoll();
    state.ticket += 1;
    state.previewSeq += 1;
    state.project = project;
    state.host = null;
    state.source = 'worktree';
    state.previewsBySource = {};
    state.carriedCase = null;
    state.legacyServer = false;
    state.previewRequestSource = '';
    state.previewRequestReplay = '';
    state.replayFrom = '';
    state.replaySource = '';
    state.repairByRun = {};
    state.repairStarted = readRepairStarted();
    state.reportDetails = {};
    state.detailRequested = {};
    state.detailLoading = {};
    state.matchByRun = {};
    state.previewDiffs = {};
    state.compareOpen = false;
    state.previewConsumed = false;
    state.preview = null;
    state.previewLoading = false;
    state.previewError = '';
    state.form = emptyForm();
    state.confirm = false;
    state.submitting = false;
    state.submitError = '';
    state.idempotency = { signature: '', key: '' };
    state.run = null;
    state.runMeta = {};
    state.canceling = false;
    state.cancelError = '';
    state.freshness = {};
    state.copyState = { id: '', loading: false, error: '', copied: false };
    state.history = [];
    state.historyLoaded = false;
    state.historyLoading = false;
    state.historyError = '';
    state.clearing = false;
    state.pathsOpen = false;
    state.markdownOpen = false;
    state.detailOpen = false;
    state.refs = null;
  }

  function mergeRun(previous, report) {
    const prev = previous || {};
    const active = model.isActiveStatus(report.status);
    return {
      ...report,
      id: report.id || prev.id || '',
      head: report.head || prev.head || '',
      fingerprint: report.fingerprint || prev.fingerprint || '',
      source: report.source_recorded ? report.source : prev.source || report.source || 'worktree',
      source_recorded: report.source_recorded || prev.source_recorded || false,
      verified_tree: report.verified_tree || prev.verified_tree || '',
      last_commit_match: report.last_commit_match || prev.last_commit_match || null,
      selection_digest: report.selection_digest || prev.selection_digest || '',
      replay: report.replay || prev.replay || null,
      replay_available: report.replay_available || prev.replay_available || false,
      replay_condition_digest: report.replay_condition_digest || prev.replay_condition_digest || '',
      replay_error: report.replay_error || prev.replay_error || '',
      suite: report.suite || prev.suite || '',
      targets: report.targets.length ? report.targets : prev.targets || [],
      result:
        report.result !== null
          ? report.result
          : active || report.status === 'cancelled' || report.status === 'interrupted'
            ? prev.result || null
            : null,
      error: report.error || (report.status === prev.status ? prev.error || '' : ''),
      cleanup_error: report.cleanup_error || prev.cleanup_error || '',
      peak_bytes: report.peak_bytes !== null ? report.peak_bytes : (prev.peak_bytes ?? null),
    };
  }

  // --- History -------------------------------------------------------------

  async function loadHistory(silent = false) {
    const project = state.project;
    if (!project) return;
    if (state.historyLoading && !silent) return;
    const ticket = state.ticket;
    state.historyLoading = true;
    if (!silent) {
      state.historyError = '';
      render();
    }
    try {
      const rows = await apiCall('local-checks?project=' + encodeURIComponent(project));
      if (ticket !== state.ticket) return;
      state.history = Array.isArray(rows)
        ? rows.map((row) => model.normalizeReport(row)).filter((row) => row.id)
        : [];
      state.historyLoaded = true;
      state.historyLoading = false;
      // A silent refresh after a failed clear preserves that visible error.
      if (!silent) state.historyError = '';
      render();
    } catch (error) {
      if (ticket !== state.ticket) return;
      state.historyLoading = false;
      state.historyLoaded = true;
      state.historyError = error.message || String(error);
      render();
    }
  }

  function openHistoryReport(raw) {
    const summary = model.normalizeReport(raw);
    if (!summary.id) return;
    const cached = state.reportDetails[summary.id];
    const report = cached?.replay ? mergeRun(summary, cached) : summary;
    clearPoll();
    state.run = report;
    state.canceling = false;
    state.cancelError = '';
    delete state.matchByRun[report.id];
    delete state.freshness[report.id];
    state.copyState = { id: '', loading: false, error: '', copied: false };
    state.confirm = false;
    state.submitError = '';
    state.detailOpen = false;
    state.markdownOpen = false;
    state.repairByRun = {};
    render();
    if (model.isActiveStatus(report.status)) startPoll(report.id);
    else fetchReportDetail(report.id);
  }

  async function fetchReportDetail(id) {
    if (!id) return;
    const cached = state.reportDetails[id];
    if (cached?.replay) {
      // Reopening a report keeps its cached detail, including replay evidence.
      if (state.run && state.run.id === id && !state.run.replay) {
        state.run = mergeRun(state.run, cached);
        render();
      }
      return;
    }
    if (state.detailLoading[id]) return;
    const ticket = state.ticket;
    const project = state.project;
    if (!project) return;
    state.detailRequested = { ...state.detailRequested, [id]: true };
    state.detailLoading = { ...state.detailLoading, [id]: true };
    try {
      const raw = await apiCall(
        'local-checks/' + encodeURIComponent(id) + '?project=' + encodeURIComponent(project),
      );
      if (ticket !== state.ticket) return;
      const detail = model.normalizeReport(raw);
      if (detail.id !== id) return;
      state.reportDetails = { ...state.reportDetails, [id]: detail };
      if (state.run && state.run.id === id) {
        state.run = mergeRun(state.run, detail);
        delete state.freshness[id];
      }
      const rootId = detail.replay?.root_report_id;
      if (rootId && rootId !== id && !state.reportDetails[rootId]) fetchReportDetail(rootId);
      render();
    } catch {
      // The summary remains usable even when detail loading fails; allow retry.
      const nextRequested = { ...state.detailRequested };
      delete nextRequested[id];
      state.detailRequested = nextRequested;
    } finally {
      if (ticket === state.ticket) {
        const next = { ...state.detailLoading };
        delete next[id];
        state.detailLoading = next;
      }
    }
  }

  async function clearHistory() {
    if (state.clearing || !state.history.length) return;
    const confirmFn = typeof confirm === 'function' ? confirm : root.confirm;
    if (typeof confirmFn === 'function') {
      const ok = confirmFn(
        t(
          'Clear local check history for this project? Saved reports are removed; your project files are untouched.',
        ),
      );
      if (!ok) return;
    }
    const ticket = state.ticket;
    const ids = state.history.map((row) => row.id).filter(Boolean);
    state.clearing = true;
    state.historyError = '';
    render();
    const errors = [];
    const deleted = new Set();
    for (const id of ids) {
      try {
        await apiCall('local-checks/' + encodeURIComponent(id), undefined, 'DELETE');
        deleted.add(id);
      } catch (error) {
        // A 204 No Content reply makes the shared JSON api helper throw while
        // parsing the empty body; treat that as a completed delete.
        if (/unexpected end|json/i.test(String(error && error.message ? error.message : error)))
          deleted.add(id);
        else errors.push(error.message || String(error));
      }
      if (ticket !== state.ticket) return;
    }
    state.history = state.history.filter((row) => !deleted.has(row.id));
    if (state.run && deleted.has(state.run.id)) {
      clearPoll();
      state.run = null;
      state.copyState = { id: '', loading: false, error: '', copied: false };
      state.cancelError = '';
    }
    if (deleted.size) {
      if (deleted.has(state.replayFrom)) {
        state.replayFrom = '';
        state.replaySource = '';
      }
      for (const id of deleted) {
        delete state.runMeta[id];
        delete state.reportDetails[id];
        delete state.detailRequested[id];
        delete state.detailLoading[id];
        delete state.repairByRun[id];
      }
      const prefix = String(state.project || '') + '\n';
      const remaining = {};
      for (const [key, value] of Object.entries(state.repairStarted || {})) {
        const keyId = key.startsWith(prefix) ? key.slice(prefix.length) : '';
        if (!keyId || !deleted.has(keyId)) remaining[key] = value;
      }
      state.repairStarted = remaining;
    }
    state.clearing = false;
    if (errors.length)
      state.historyError = format('Could not remove {n} report(s): {error}', {
        n: errors.length,
        error: errors[0],
      });
    render();
    loadHistory(true);
  }

  // --- Preview and form ----------------------------------------------------

  function lastSelectionFromForm() {
    return {
      suite: state.form.suite,
      mode: state.form.mode,
      targets: state.form.guards.slice(),
      regression:
        state.form.mode === 'regression'
          ? { path: state.form.casePath, name: state.form.caseName }
          : null,
      module: state.form.module,
      exportName: state.form.exportName,
      cargoTarget: state.form.cargoTarget,
    };
  }

  async function previewLocalChecks(options = {}) {
    const project = state.project;
    if (!project) return;
    if (options.clearReplay) {
      state.replayFrom = '';
      state.replaySource = '';
    } else if (options.replayFrom) {
      state.replayFrom = String(options.replayFrom);
    }
    const source = model.normalizeSource(options.source || state.source);
    if (
      state.previewLoading &&
      state.previewRequestSource === source &&
      state.previewRequestReplay === state.replayFrom
    )
      return;
    if (source !== selectedSource()) state.source = source;
    if (state.replayFrom) state.replaySource = source;
    const ticket = state.ticket;
    const seq = ++state.previewSeq;
    state.previewLoading = true;
    state.previewRequestSource = source;
    state.previewRequestReplay = state.replayFrom;
    state.previewDiffs = {};
    state.compareOpen = false;
    state.previewConsumed = false;
    state.previewError = '';
    state.submitError = '';
    state.confirm = false;
    render();
    try {
      const body = { project };
      if (state.replayFrom) {
        body.replay_from = state.replayFrom;
        body.source = source;
      } else if (source === 'index') {
        body.source = 'index';
      }
      const raw = await apiCall('local-checks/preview', body);
      if (ticket !== state.ticket || seq !== state.previewSeq) return;
      const capability = scope.previewCapability(raw, source);
      if (!capability.supported) {
        // Fail safe: never accept a worktree snapshot as staged-area proof.
        state.preview = null;
        state.previewLoading = false;
        state.previewRequestSource = '';
        state.previewRequestReplay = '';
        state.previewError = t(
          capability.reasonKey ||
            'The running Navo service does not support staged-area verification. No check was started.',
        );
        state.confirm = false;
        render();
        return;
      }
      if (state.replayFrom && !model.isObject(raw?.replay)) {
        state.preview = null;
        state.previewLoading = false;
        state.previewRequestSource = '';
        state.previewRequestReplay = '';
        state.previewError = t(
          'The running Navo service does not support replay conditions. No check was started.',
        );
        state.confirm = false;
        render();
        return;
      }
      const preview = model.normalizePreview(raw);
      if (!preview.preview_id) throw Error(t('The preview did not return a preview id.'));
      const last =
        options.keepForm && state.preview && state.preview.source === source
          ? lastSelectionFromForm()
          : state.lastByProject[project] || null;
      preview.source = source;
      state.legacyServer = capability.legacy;
      state.preview = preview;
      state.previewsBySource = { ...state.previewsBySource, [source]: preview };
      if (state.replayFrom && preview.replay?.available && preview.replay.condition) {
        const condition = preview.replay.condition;
        state.form = {
          suite: 'node',
          mode: 'regression',
          casePath: condition.case_path,
          caseName: condition.case_name,
          guards: condition.protected.map((file) => file.path),
          module: '',
          exportName: '',
          argsText: '',
          expectedText: '',
          cargoTarget: '',
        };
      } else {
        state.form = model.defaultForm(preview, last);
      }
      state.previewLoading = false;
      state.previewRequestSource = '';
      state.previewRequestReplay = '';
      state.previewError = '';
      state.idempotency = { signature: '', key: '' };
      state.submitting = false;
      state.confirm = false;
      if (options.clearRun) {
        clearPoll();
        state.run = null;
        state.canceling = false;
        state.cancelError = '';
        state.copyState = { id: '', loading: false, error: '', copied: false };
      }
      render();
      if (options.clearRun) loadHistory(true);
    } catch (error) {
      if (ticket !== state.ticket || seq !== state.previewSeq) return;
      state.previewLoading = false;
      state.previewRequestSource = '';
      state.previewRequestReplay = '';
      state.previewError = error.message || String(error);
      render();
    }
  }

  function requestPreview() {
    const project = currentProject();
    if (!project) return;
    if (state.project !== project || !state.host) {
      state.pendingPreview = true;
      return;
    }
    state.pendingPreview = false;
    previewLocalChecks({ clearRun: true });
  }

  function resetAuthorization() {
    state.confirm = false;
    state.submitError = '';
    if (state.refs?.confirmEl) state.refs.confirmEl.checked = false;
  }

  function applyGuardFilter() {
    const refs = state.refs;
    if (!refs?.filterEl || !refs.guardItems) return;
    const query = refs.filterEl.value.trim().toLowerCase();
    for (const item of refs.guardItems) {
      item.hidden =
        !!query &&
        !String(item.dataset.path || '')
          .toLowerCase()
          .includes(query);
    }
  }

  function scopeLines(form, built) {
    const lines = [];
    if (form.suite === 'cargo') {
      const target = model.safeCargoTarget(form.cargoTarget);
      if (target) {
        lines.push(
          format(
            'Run Cargo target {target} on the current snapshot (targeted result only, no before/after comparison).',
            { target },
          ),
        );
        lines.push(
          t(
            'Estimated runs: 1. Cargo may compile dependencies in a temporary copy. The full workspace suite will not run.',
          ),
        );
      } else {
        lines.push(t('Enter one package:test integration target.'));
      }
    } else if (form.mode === 'regression') {
      const path = model.safeRelativePath(form.casePath);
      const name = model.clean(form.caseName);
      if (path && name) {
        lines.push(
          format(
            'Run “{name}” in {path} on HEAD and the current snapshot using the same test content.',
            { name, path },
          ),
        );
      } else {
        lines.push(t('Choose a test file and enter its exact test name.'));
      }
      const guards = built.selection?.targets || [];
      if (guards.length) {
        lines.push(
          format('Also run {n} protected test file(s) on the current snapshot: {paths}', {
            n: guards.length,
            paths: guards.join(', '),
          }),
        );
      } else {
        lines.push(t('No protected tests selected. Only this case will be checked.'));
      }
      if (path && name) {
        lines.push(
          format('Estimated runs: {n}. The full test suite will not run.', {
            n: model.selectionRunCount(built.selection),
          }),
        );
      }
    } else {
      const modulePath = model.safeModulePath(form.module);
      const exportName = model.clean(form.exportName);
      const args = model.parseJsonInput(form.argsText, { mustArray: true });
      const expected = model.parseJsonInput(form.expectedText, { mustArray: false });
      if (modulePath && model.validExportName(exportName) && args.ok && expected.ok) {
        const shortArgs =
          args.serialized.length > 160 ? args.serialized.slice(0, 157) + '…' : args.serialized;
        const shortExpected =
          expected.serialized.length > 160
            ? expected.serialized.slice(0, 157) + '…'
            : expected.serialized;
        lines.push(
          format(
            'Run temporary sample {module} · {export} with arguments {args} and expected value {expected} on HEAD and the current snapshot.',
            { module: modulePath, export: exportName, args: shortArgs, expected: shortExpected },
          ),
        );
      } else {
        lines.push(
          t('Enter a module, one named export, JSON arguments and an expected JSON value.'),
        );
      }
      const guards = built.selection?.targets || [];
      if (guards.length) {
        lines.push(
          format('Also run {n} protected test file(s) on the current snapshot: {paths}', {
            n: guards.length,
            paths: guards.join(', '),
          }),
        );
      } else {
        lines.push(t('No protected tests selected. Only this sample will be checked.'));
      }
      if (modulePath && model.validExportName(exportName) && args.ok && expected.ok) {
        lines.push(
          format(
            'Estimated runs: {n}. The temporary test file is created only in temporary copies. The full test suite will not run.',
            { n: model.selectionRunCount(built.selection) },
          ),
        );
      }
    }
    if (Object.keys(built.errors).length)
      lines.push(t('Fix the highlighted fields before starting.'));
    return lines;
  }

  function currentBuilt() {
    if (!state.preview) return { valid: false, errors: {}, selection: null, meta: null };
    return model.buildSelection(state.form, state.preview);
  }

  function activeRun() {
    return !!state.run && model.isActiveStatus(state.run.status);
  }

  function updateDerived() {
    const refs = state.refs;
    if (!refs || !state.preview) return;
    const built = currentBuilt();
    const errors = built.errors || {};
    for (const [name, el] of refs.errorEls || []) {
      const key = errors[name] || '';
      el.textContent = key ? t(key) : '';
    }
    for (const [name, el] of refs.inputs || []) {
      if (!el) continue;
      el.setAttribute('aria-invalid', errors[name] ? 'true' : 'false');
    }
    if (refs.assertionEl) {
      const text = model.sampleAssertionText(state.form);
      refs.assertionEl.textContent =
        text || t('Enter valid JSON arguments and expected value to preview the assertion.');
    }
    if (refs.scopeEl) {
      refs.scopeEl.replaceChildren();
      for (const line of scopeLines(state.form, built)) {
        const item = refs.scopeEl.ownerDocument.createElement('div');
        item.className = 'localChecksScopeLine';
        item.textContent = line;
        refs.scopeEl.append(item);
      }
    }
    if (refs.guardCountEl) {
      const total = state.preview.tests.filter((path) => path !== state.form.casePath).length;
      refs.guardCountEl.textContent = format('{selected} of {total} selected', {
        selected: (built.selection?.targets || []).length,
        total,
      });
    }
    if (refs.replayDisclosureEl) refs.replayDisclosureEl.textContent = replayDisclosureText();
    updateStartButton(built);
  }

  function updateStartButton(built = currentBuilt()) {
    const refs = state.refs;
    if (!refs?.startBtn) return;
    const previewSource = state.preview
      ? model.normalizeSource(state.preview.source)
      : selectedSource();
    const block = state.preview ? model.startBlockReason(state.preview, previewSource) : '';
    const replayMode =
      !!state.replayFrom &&
      state.preview?.replay?.available === true &&
      !!state.preview?.replay?.selection;
    const builtValid = replayMode ? true : built.valid;
    const disabled = !!(block || !builtValid || !state.confirm || state.submitting);
    refs.startBtn.disabled = disabled;
    let startKey =
      previewSource === 'index' ? 'Start staged-area verification' : 'Start worktree verification';
    if (replayMode)
      startKey = format('Start replay verification ({source})', {
        source: sourceLabel(previewSource),
      });
    refs.startBtn.textContent = state.submitting
      ? t('Starting…')
      : replayMode
        ? startKey
        : t(startKey);
    refs.startBtn.title = !builtValid
      ? t('Fix the highlighted fields to continue.')
      : !state.confirm
        ? t('Confirm the test scope before starting.')
        : block
          ? t(block)
          : t('Runs only the selected targets in temporary copies. No full test suite.');
  }

  // --- Start, poll, cancel -------------------------------------------------

  async function startRun() {
    if (state.submitting || !state.preview || !state.confirm || activeRun()) return;
    const preview = state.preview;
    const replayMode =
      !!state.replayFrom && preview.replay?.available === true && !!preview.replay.selection;
    const built = replayMode ? { valid: true } : currentBuilt();
    if (!built.valid) {
      updateDerived();
      return;
    }
    const selection = replayMode ? preview.replay.selection : built.selection;
    const ticket = state.ticket;
    const project = state.project;
    const previewSource = model.normalizeSource(preview.source);
    if (previewSource !== selectedSource()) {
      updateDerived();
      return;
    }
    const previewId = preview.preview_id;
    const signature =
      project +
      '|' +
      previewSource +
      '|' +
      (state.replayFrom || '') +
      '|' +
      previewId +
      '|' +
      model.selectionSignature(selection);
    if (state.idempotency.signature !== signature)
      state.idempotency = { signature, key: newIdempotencyKey() };
    const key = state.idempotency.key;
    state.submitting = true;
    state.submitError = '';
    updateStartButton(built);
    try {
      const body = {
        project,
        preview_id: previewId,
        idempotency_key: key,
        selection,
      };
      if (previewSource === 'index') body.source = 'index';
      if (replayMode) body.replay_from = state.replayFrom;
      if (
        !replayMode &&
        state.saveReplay &&
        selection.suite === 'node' &&
        selection.regression &&
        !selection.sample
      )
        body.save_replay = true;
      const response = await apiCall('local-checks', body);
      if (ticket !== state.ticket) return;
      if (!response || typeof response.run_id !== 'string' || !response.run_id)
        throw Error(t('The local check did not return a run id.'));
      state.submitting = false;
      state.confirm = false;
      state.previewConsumed = true;
      state.previewDiffs = {};
      const meta = model.metaForSelection(selection, preview);
      if (replayMode && preview.replay.condition) {
        meta.mode = 'regression';
        meta.regression = {
          path: preview.replay.condition.case_path,
          name: preview.replay.condition.case_name,
        };
        meta.targets = preview.replay.condition.protected.map((file) => file.path);
      }
      state.runMeta[response.run_id] = meta;
      state.run = {
        id: response.run_id,
        status: typeof response.status === 'string' ? response.status : 'queued',
        head: preview.head,
        fingerprint: preview.fingerprint,
        source: previewSource,
        source_recorded: true,
        verified_tree: '',
        last_commit_match: null,
        selection_digest: '',
        replay: null,
        replay_available: false,
        replay_condition_digest: '',
        replay_error: '',
        suite: selection.suite,
        targets: Array.isArray(selection.targets) ? selection.targets.slice() : [],
        result: null,
        error: '',
        cleanup_error: '',
        peak_bytes: null,
        created_at_ms: nowMs(),
        updated_at_ms: nowMs(),
      };
      state.canceling = false;
      state.cancelError = '';
      state.copyState = { id: '', loading: false, error: '', copied: false };
      delete state.freshness[response.run_id];
      render();
      // Always read the run once: a terminal response may not include the
      // structured result, and active runs need progress updates.
      startPoll(response.run_id);
    } catch (error) {
      if (ticket !== state.ticket) return;
      state.submitting = false;
      state.submitError = error.message || String(error);
      render();
    }
  }

  function startPoll(runId) {
    if (!runId) return;
    if (state.pollTimer !== null) {
      const clear = typeof clearTimeout === 'function' ? clearTimeout : root.clearTimeout;
      if (typeof clear === 'function') clear(state.pollTimer);
    }
    const token = ++state.pollToken;
    const ticket = state.ticket;
    state.pollRunId = runId;
    state.pollTimer = null;
    const tick = async () => {
      if (token !== state.pollToken || ticket !== state.ticket || state.pollRunId !== runId) return;
      state.pollTimer = null;
      try {
        const raw = await apiCall('local-checks/' + encodeURIComponent(runId));
        if (token !== state.pollToken || ticket !== state.ticket || state.pollRunId !== runId)
          return;
        if (raw && typeof raw === 'object') {
          const report = model.normalizeReport(raw);
          if (!report.id) report.id = runId;
          if (!state.run || state.run.id !== runId) return;
          state.run = mergeRun(state.run, report);
          if (!model.isActiveStatus(state.run.status)) {
            state.pollRunId = '';
            finishRun(runId);
            return;
          }
          render();
        }
      } catch (error) {
        if (token !== state.pollToken || ticket !== state.ticket) return;
        state.pollRunId = '';
        if (state.run && state.run.id === runId) {
          state.run = { ...state.run, error: error.message || String(error) };
          render();
        }
        return;
      }
      if (token === state.pollToken && ticket === state.ticket && state.pollRunId === runId) {
        const setTimer = typeof setTimeout === 'function' ? setTimeout : root.setTimeout;
        state.pollTimer = setTimer(tick, POLL_MS);
      }
    };
    Promise.resolve()
      .then(tick)
      .catch(() => {});
  }

  function finishRun(runId) {
    clearPoll();
    state.canceling = false;
    if (state.run && state.run.id === runId) {
      const meta = state.runMeta[runId];
      if (state.run.status === 'completed' && state.run.result && meta) {
        state.lastByProject[state.project] = {
          suite: meta.suite,
          mode: meta.mode,
          targets: (meta.targets || []).slice(),
          regression: meta.regression ? { ...meta.regression } : null,
          module: meta.sample?.module || '',
          exportName: meta.sample?.export || '',
          cargoTarget: meta.cargoTarget || '',
        };
      }
    }
    render();
    loadHistory(true);
  }

  async function cancelRun() {
    if (!state.run || state.canceling || !model.isActiveStatus(state.run.status)) return;
    const runId = state.run.id;
    const ticket = state.ticket;
    state.canceling = true;
    state.cancelError = '';
    render();
    try {
      const raw = await apiCall('local-checks/' + encodeURIComponent(runId) + '/cancel', {});
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      state.canceling = false;
      if (raw && typeof raw === 'object' && (raw.run_id || raw.status)) {
        const report = model.normalizeReport(raw);
        if (!report.id) report.id = runId;
        state.run = mergeRun(state.run, report);
        if (!model.isActiveStatus(state.run.status)) {
          finishRun(runId);
          return;
        }
      }
      render();
      startPoll(runId);
    } catch (error) {
      if (ticket !== state.ticket) return;
      state.canceling = false;
      state.cancelError = error.message || String(error);
      render();
    }
  }

  // --- Freshness, copy, re-verify -----------------------------------------

  async function refreshFreshness(runId) {
    const ticket = state.ticket;
    const project = state.project;
    state.freshness[runId] = {
      ...(state.freshness[runId] || {}),
      loading: true,
      error: '',
    };
    render();
    try {
      const result = await apiCall('local-checks/' + encodeURIComponent(runId) + '/freshness', {
        project,
      });
      if (ticket !== state.ticket) return null;
      const fresh = !!(result && result.fresh === true);
      state.freshness[runId] = { fresh, loading: false, checked: true, error: '' };
      render();
      return fresh;
    } catch (error) {
      if (ticket !== state.ticket) return null;
      state.freshness[runId] = {
        fresh: null,
        loading: false,
        checked: true,
        error: error.message || String(error),
      };
      render();
      return null;
    }
  }

  function maybeCheckFreshness(run) {
    if (!run || !run.id || run.status !== 'completed' || !run.result) return;
    if (state.freshness[run.id]) return;
    state.freshness[run.id] = { fresh: null, loading: true, checked: false, error: '' };
    const ticket = state.ticket;
    const runId = run.id;
    const project = state.project;
    Promise.resolve()
      .then(() => apiCall('local-checks/' + encodeURIComponent(runId) + '/freshness', { project }))
      .then((result) => {
        if (ticket !== state.ticket) return;
        state.freshness[runId] = {
          fresh: !!(result && result.fresh === true),
          loading: false,
          checked: true,
          error: '',
        };
        if (state.run && state.run.id === runId) render();
      })
      .catch((error) => {
        if (ticket !== state.ticket) return;
        state.freshness[runId] = {
          fresh: null,
          loading: false,
          checked: true,
          error: error.message || String(error),
        };
        if (state.run && state.run.id === runId) render();
      });
  }

  async function copySummary(runId) {
    if (
      !state.run ||
      state.run.id !== runId ||
      state.run.status !== 'completed' ||
      !state.run.result
    )
      return;
    if (state.copyState.loading) return;
    const ticket = state.ticket;
    const project = state.project;
    state.copyState = { id: runId, loading: true, error: '', copied: false };
    render();
    try {
      const freshness = await apiCall('local-checks/' + encodeURIComponent(runId) + '/freshness', {
        project,
      });
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      const fresh = !!(freshness && freshness.fresh === true);
      state.freshness[runId] = { fresh, loading: false, checked: true, error: '' };
      if (!fresh) {
        state.copyState = {
          id: runId,
          loading: false,
          error: t('Your snapshot changed. Verify again before copying this as a current result.'),
          copied: false,
        };
        render();
        return;
      }
      const markdown = model.markdownSummary(state.run, state.runMeta[runId] || null);
      let copied = false;
      try {
        const clipboard = root.navigator?.clipboard;
        if (clipboard && typeof clipboard.writeText === 'function') {
          await clipboard.writeText(markdown);
          copied = true;
        }
      } catch {
        copied = false;
      }
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      if (!copied) {
        state.copyState = {
          id: runId,
          loading: false,
          error: t('Could not copy the summary. Select and copy the preview manually.'),
          copied: false,
        };
        render();
        return;
      }
      state.copyState = { id: runId, loading: false, error: '', copied: true };
      notify(t('Copied'));
      render();
    } catch (error) {
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      state.freshness[runId] = {
        fresh: null,
        loading: false,
        checked: true,
        error: error.message || String(error),
      };
      state.copyState = {
        id: runId,
        loading: false,
        error: t('Could not verify the current snapshot. Nothing was copied.'),
        copied: false,
      };
      render();
    }
  }

  async function startReplayFrom(run, sourceOverride) {
    if (!run || !run.id) return;
    const source = model.normalizeSource(sourceOverride || run.source);
    state.replayFrom = run.id;
    state.replaySource = source;
    if (run.replay) state.reportDetails = { ...state.reportDetails, [run.id]: run };
    state.source = source;
    state.preview = null;
    state.previewError = '';
    state.submitError = '';
    state.confirm = false;
    state.repairByRun = {};
    render();
    if (!run.replay) fetchReportDetail(run.id);
    await previewLocalChecks({ source, clearRun: true });
  }

  function verifyStagedFrom(run) {
    if (
      repair &&
      run &&
      run.id &&
      (run.replay || run.replay_available || run.replay_condition_digest)
    ) {
      startReplayFrom(run, 'index');
      return;
    }
    state.replayFrom = '';
    state.replaySource = '';
    state.source = 'index';
    state.preview = null;
    state.previewError = '';
    state.confirm = false;
    previewLocalChecks({ source: 'index', clearRun: true });
  }

  function ensureRepairEntry(run) {
    if (!run || !run.id) return null;
    const existing = state.repairByRun[run.id];
    if (existing) return existing;
    const prompt = repair ? repair.buildRepairPrompt(run, state.runMeta[run.id] || null) : null;
    const entry = {
      open: false,
      text: prompt ? prompt.text : '',
      copied: false,
      copyError: '',
      draftNotice: '',
      draftTone: 'info',
    };
    return entry;
  }

  function openRepair(run) {
    if (!repair || !run || !run.id) return;
    if (!repair.repairEligibility(run).eligible) return;
    const existing = ensureRepairEntry(run) || {};
    markRepairStarted(state.project, run.id);
    state.repairByRun = {
      ...state.repairByRun,
      [run.id]: {
        ...existing,
        open: true,
        copied: false,
        copyError: '',
        draftNotice: '',
        draftTone: 'info',
      },
    };
    render();
  }

  async function copyRepair(run) {
    if (!repair || !run || !run.id) return;
    const entry = ensureRepairEntry(run);
    if (!entry) return;
    markRepairStarted(state.project, run.id);
    const copied = await repair.copyRepairText(entry.text);
    state.repairByRun = {
      ...state.repairByRun,
      [run.id]: {
        ...entry,
        open: true,
        copied,
        copyError: copied
          ? ''
          : t('Could not copy the repair instructions. Select the text and copy it manually.'),
      },
    };
    render();
  }

  async function createRepairDraft(run) {
    if (!repair || !run || !run.id) return;
    const entry = ensureRepairEntry(run);
    if (!entry) return;
    markRepairStarted(state.project, run.id);
    const result = await repair.createNavoDraft(state.project, entry.text);
    state.repairByRun = {
      ...state.repairByRun,
      [run.id]: {
        ...entry,
        open: true,
        copied: false,
        copyError: '',
        draftNotice: repair.draftNoticeFor(result.reason),
        draftTone: result.ok ? 'pass' : 'warn',
      },
    };
    render();
  }

  function evidenceReports(run) {
    const map = new Map();
    const rows = [
      ...(Array.isArray(state.history) ? state.history : []),
      ...Object.values(state.reportDetails || {}),
      run,
    ];
    for (const raw of rows) {
      if (!raw || !raw.id) continue;
      const existing = map.get(raw.id);
      if (!existing || (!existing.replay && raw.replay)) map.set(raw.id, raw);
    }
    return [...map.values()];
  }

  function renderReplayEvidence(doc, card, run) {
    const evidence = model.replayEvidenceModel(run, evidenceReports(run));
    if (!evidence) return null;
    const box = make('div', 'localChecksReplayEvidence tone-' + evidence.tone, '', card, doc);
    box.dataset.status = evidence.status;
    make('strong', 'localChecksReplayEvidenceTitle', t(evidence.titleKey), box, doc);
    make('div', 'localChecksReplayEvidenceDetail', t(evidence.detailKey), box, doc);
    if (evidence.rootId)
      make(
        'div',
        'localChecksReplayEvidenceMeta',
        format('Original report {id}', { id: String(evidence.rootId).slice(0, 8) }),
        box,
        doc,
      );
    make(
      'div',
      'localChecksReplayEvidenceNote',
      t('Earlier attempts are preserved. This compares verified results only.'),
      box,
      doc,
    );
    return box;
  }

  function renderReplayStatus(doc, card, preview, previewSource) {
    const replay = preview.replay;
    if (!replay || !state.replayFrom) return;
    const box = make(
      'div',
      'localChecksReplayPanel ' + (replay.available ? 'ready' : 'unavailable'),
      '',
      card,
      doc,
    );
    box.dataset.available = replay.available ? 'true' : 'false';
    box.dataset.replayFrom = state.replayFrom;
    make(
      'strong',
      'localChecksReplayTitle',
      t(
        replay.available
          ? 'Original replay conditions match this version'
          : 'Replay is not available for this version',
      ),
      box,
      doc,
    );
    make(
      'div',
      'localChecksReplaySource',
      format('Replaying report {id} on {source}', {
        id: state.replayFrom.slice(0, 8),
        source: sourceLabel(previewSource),
      }),
      box,
      doc,
    );
    if (!replay.available) {
      if (replay.differences.length) {
        const list = make('div', 'localChecksReplayDifferences', '', box, doc);
        for (const diff of replay.differences) {
          const row = make(
            'div',
            'localChecksReplayDifference',
            model.replayDifferenceText(diff),
            list,
            doc,
          );
          row.dataset.kind = diff.kind;
          if (diff.path) row.dataset.path = diff.path;
        }
      } else {
        make(
          'div',
          'localChecksReplayDifference',
          t('Replay conditions no longer match this version.'),
          box,
          doc,
        );
      }
      const actions = make('div', 'localChecksReplayActions', '', box, doc);
      const refresh = button(
        actions,
        t('Refresh preview'),
        'subtle localChecksRefresh',
        () => previewLocalChecks({ source: previewSource }),
        doc,
      );
      refresh.type = 'button';
      const normal = button(
        actions,
        t('Start a normal check'),
        'subtle localChecksNormalPreview',
        () => previewLocalChecks({ source: previewSource, clearReplay: true, clearRun: true }),
        doc,
      );
      normal.type = 'button';
    }
  }

  function reverify() {
    previewLocalChecks({ keepForm: true, clearRun: true });
  }

  // --- Rendering -----------------------------------------------------------

  function freshnessInfo(runId, source) {
    const index = model.normalizeSource(source) === 'index';
    const entry = state.freshness[runId];
    if (!entry)
      return {
        key: index ? 'Staged area not checked yet' : 'Snapshot not checked yet',
        cls: '',
        loading: false,
        fresh: null,
      };
    if (entry.loading)
      return {
        key: index ? 'Checking staged area…' : 'Checking current snapshot…',
        cls: 'checking',
        loading: true,
        fresh: null,
      };
    if (entry.error)
      return {
        key: 'Freshness could not be checked',
        cls: 'warn',
        loading: false,
        fresh: null,
      };
    if (entry.fresh === true)
      return {
        key: index ? 'Staged area matches verified version' : 'Snapshot matches current files',
        cls: 'fresh',
        loading: false,
        fresh: true,
      };
    return {
      key: index
        ? 'Staged area changed · historical result'
        : 'Snapshot changed · historical result',
      cls: 'stale',
      loading: false,
      fresh: false,
    };
  }

  // Explicitly checks the latest local HEAD against the saved verified tree for
  // an eligible staged-area report. Never run automatically and never changes
  // the original verification outcome.
  async function checkMatch(runId) {
    if (!state.run || state.run.id !== runId) return;
    if (!model.commitMatchEligible(state.run)) return;
    if (state.matchByRun[runId]?.loading) return;
    const ticket = state.ticket;
    const project = state.project;
    const previous = state.matchByRun[runId]?.result || state.run.last_commit_match || null;
    state.matchByRun[runId] = { loading: true, error: '', result: previous };
    render();
    try {
      const raw = await apiCall('local-checks/' + encodeURIComponent(runId) + '/match-commit', {
        project,
      });
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      const result = model.normalizeCommitMatch(raw);
      if (!result) throw Error(t('Could not check the latest commit.'));
      state.matchByRun[runId] = { loading: false, error: '', result };
      state.run = { ...state.run, last_commit_match: result };
      state.history = state.history.map((row) =>
        row.id === runId ? { ...row, last_commit_match: result } : row,
      );
      render();
    } catch (error) {
      if (ticket !== state.ticket || state.run?.id !== runId) return;
      state.matchByRun[runId] = {
        loading: false,
        error: error.message || String(error),
        result: previous,
      };
      render();
    }
  }

  // On-demand bounded line diff for one path in the comparison list. Never
  // runs checks or models; a late response for an old preview is ignored.
  async function loadPreviewDiff(category, path) {
    const key = category + ':' + path;
    const existing = state.previewDiffs[key];
    if (existing?.loading) return;
    if (existing && (existing.result || existing.error)) {
      const next = { ...state.previewDiffs };
      delete next[key];
      state.previewDiffs = next;
      render();
      return;
    }
    const previewId = state.preview?.preview_id || '';
    if (!previewId) return;
    const ticket = state.ticket;
    const seq = state.previewSeq;
    const project = state.project;
    state.compareOpen = true;
    state.previewDiffs = {
      ...state.previewDiffs,
      [key]: { loading: true, error: '', result: null },
    };
    render();
    try {
      const raw = await apiCall('local-checks/preview-diff', {
        project,
        preview_id: previewId,
        path,
        category,
      });
      if (ticket !== state.ticket || seq !== state.previewSeq) return;
      const result = model.normalizePreviewDiff(raw);
      if (!result) throw Error(t('Diff unavailable'));
      state.previewDiffs = {
        ...state.previewDiffs,
        [key]: { loading: false, error: '', result },
      };
      render();
    } catch (error) {
      if (ticket !== state.ticket || seq !== state.previewSeq) return;
      state.previewDiffs = {
        ...state.previewDiffs,
        [key]: { loading: false, error: error.message || String(error), result: null },
      };
      render();
    }
  }

  function renderHeader(doc, box) {
    const head = make('div', 'localChecksHead', '', box, doc);
    const titleWrap = make('div', 'localChecksTitleWrap', '', head, doc);
    make('h3', 'localChecksTitle', t('Verify local changes'), titleWrap, doc);
    const badges = make('div', 'localChecksBadges', '', titleWrap, doc);
    make('span', 'localChecksBadge', t('No model calls'), badges, doc);
    make('span', 'localChecksBadge localChecksBadgeMuted', t('Temporary copies'), badges, doc);
    scope.renderSourceSwitch(doc, titleWrap, {
      source: state.source,
      previews: state.previewsBySource,
      comparison: state.preview?.comparison,
      onChange: setSource,
    });
    make(
      'p',
      'localChecksSub',
      t(
        'Compare your uncommitted changes against HEAD in temporary copies. No sign-in, no commits and no edits to your project.',
      ),
      head,
      doc,
    );
    if (!state.preview && !state.previewLoading && !state.run && !state.previewError) {
      const actions = make('div', 'localChecksHeadActions', '', head, doc);
      const btn = button(
        actions,
        t('Preview local changes'),
        'localChecksPrimary localChecksPreviewAction',
        () => previewLocalChecks(),
        doc,
      );
      btn.disabled = !state.project;
    }
  }

  function renderPreview(doc, box) {
    if (state.previewLoading) {
      const loading = make('div', 'localChecksLoading', '', box, doc);
      loading.setAttribute('role', 'status');
      loading.textContent = t(
        state.previewRequestSource === 'index'
          ? 'Reading the staged area snapshot…'
          : 'Reading the worktree snapshot…',
      );
      return;
    }
    if (state.previewError) {
      const errorBox = make('div', 'localChecksError', '', box, doc);
      errorBox.setAttribute('role', 'alert');
      errorBox.textContent = state.previewError;
      if (state.run) {
        const retry = button(
          errorBox,
          t('Try preview again'),
          'subtle localChecksRetryPreview',
          () => previewLocalChecks({ keepForm: true, clearRun: true }),
          doc,
        );
        retry.type = 'button';
      } else {
        button(
          box,
          t('Preview local changes'),
          'localChecksPrimary localChecksPreviewAction',
          () => previewLocalChecks(),
          doc,
        );
      }
      return;
    }
    if (!state.preview) return;
    const preview = state.preview;
    const previewSource = model.normalizeSource(preview.source);
    const block = model.startBlockReason(preview, previewSource);
    const card = make('div', 'localChecksPreview', '', box, doc);
    card.dataset.source = previewSource;

    const cardHead = make('div', 'localChecksPreviewHead', '', card, doc);
    make('strong', '', sourceSnapshotTitle(previewSource), cardHead, doc);
    const refresh = button(
      cardHead,
      state.previewLoading ? t('Refreshing…') : t('Refresh preview'),
      'subtle localChecksRefresh',
      () => previewLocalChecks({ keepForm: true }),
      doc,
    );
    refresh.disabled = state.previewLoading;
    refresh.title = t('Re-read HEAD, the staged area and final disk contents.');

    const snapshot = make('div', 'localChecksSnapshot', '', card, doc);
    const cell = (label, value, cls = '') => {
      const item = make('div', 'localChecksCell' + (cls ? ' ' + cls : ''), '', snapshot, doc);
      make('span', 'localChecksCellLabel', t(label), item, doc);
      return item;
    };
    const headCell = cell('Baseline', '');
    make('code', 'localChecksHeadHash', model.shortHash(preview.head, 7) || '—', headCell, doc);
    const fpCell = cell('Snapshot', '');
    make(
      'code',
      'localChecksFingerprint',
      model.shortHash(preview.fingerprint, 12) || '—',
      fpCell,
      doc,
    );
    cell('Changed files', String(preview.changed.length)).append(
      make('strong', 'localChecksCount', String(preview.changed.length), null, doc),
    );
    cell('New files', String(preview.untracked.length)).append(
      make('strong', 'localChecksCount', String(preview.untracked.length), null, doc),
    );
    const testsCell = cell('Available Node tests', String(preview.tests.length));
    make(
      'strong',
      'localChecksCount localChecksTestCount',
      String(preview.tests.length),
      testsCell,
      doc,
    );
    const bytesCell = cell('Estimated temporary space');
    make(
      'strong',
      'localChecksEstimatedBytes',
      model.formatBytes(preview.estimated_bytes) || '0 B',
      bytesCell,
      doc,
    );
    const freeCell = cell('Free disk space');
    const freeText =
      preview.free_bytes === null ? t('Unknown') : model.formatBytes(preview.free_bytes);
    make(
      'strong',
      'localChecksFreeBytes' + (preview.free_bytes === null ? ' unknown' : ''),
      freeText,
      freeCell,
      doc,
    );

    if (previewSource === 'index') {
      make(
        'p',
        'localChecksStagingNote',
        t(
          'Compares the staged area (index) with HEAD. This is the exact file tree an ordinary git commit will contain.',
        ),
        card,
        doc,
      );
      make(
        'p',
        'localChecksSaveNote',
        t("Files are read from Git's staging area, not the disk. Unstaged edits are not included."),
        card,
        doc,
      );
    } else {
      make(
        'p',
        'localChecksStagingNote',
        t(
          'Compares the final contents on disk with HEAD, including staged and unstaged changes. This is not the same as committing only the staged area.',
        ),
        card,
        doc,
      );
      make(
        'p',
        'localChecksSaveNote',
        t('Only files already saved to disk are checked. Unsaved editor buffers are not included.'),
        card,
        doc,
      );
    }
    if (state.legacyServer && previewSource === 'worktree') {
      make(
        'p',
        'localChecksLegacyNote',
        t('Comparison is not available in this running Navo version.'),
        card,
        doc,
      );
    }
    scope.renderComparison(doc, card, preview, {
      open: state.compareOpen === true,
      onToggle: (open) => {
        state.compareOpen = open;
      },
      diffs: state.previewDiffs,
      onDiff: state.previewConsumed ? null : loadPreviewDiff,
    });
    scope.renderGaps(
      doc,
      card,
      scope.gapItems(preview, { source: previewSource, carriedCase: state.carriedCase }),
    );
    renderReplayStatus(doc, card, preview, previewSource);

    if (preview.partial.length) {
      const partial = make('div', 'localChecksPartial', '', card, doc);
      partial.setAttribute('role', 'status');
      make('strong', '', t('Staged and then edited again'), partial, doc);
      make(
        'div',
        '',
        format(
          'Only the final disk contents are verified. These files differ from the staged area: {paths}',
          { paths: preview.partial.join(', ') },
        ),
        partial,
        doc,
      );
    }

    const statusRow = make('div', 'localChecksStaging', '', card, doc);
    const chip = (label, count, cls = '') => {
      const item = make(
        'span',
        'localChecksStageChip' + (cls ? ' ' + cls : '') + (count ? '' : ' empty'),
        '',
        statusRow,
        doc,
      );
      item.textContent = format('{label}: {n}', { label: t(label), n: count });
    };
    chip('Staged', preview.staged.length);
    chip('Unstaged', preview.unstaged.length);
    chip('Untracked', preview.untracked.length);
    chip('Partial', preview.partial.length, preview.partial.length ? 'warn' : '');
    if (
      preview.changed.length ||
      preview.staged.length ||
      preview.unstaged.length ||
      preview.untracked.length
    ) {
      const details = make('details', 'localChecksPaths', '', card, doc);
      details.open = state.pathsOpen;
      details.ontoggle = () => {
        state.pathsOpen = !!details.open;
      };
      make('summary', '', t('Show changed paths'), details, doc);
      const groups = [
        ['Staged', preview.staged],
        ['Unstaged', preview.unstaged],
        ['Untracked', preview.untracked],
        ['Staged and edited again', preview.partial],
        ['Changed (final disk)', preview.changed],
      ];
      for (const [label, paths] of groups) {
        if (!paths.length) continue;
        const group = make('div', 'localChecksPathGroup', '', details, doc);
        make('strong', '', t(label), group, doc);
        for (const path of paths) make('code', 'localChecksPath', path, group, doc);
      }
    }

    if (preview.blocked.length) {
      const blocked = make('div', 'localChecksBlocked', '', card, doc);
      blocked.setAttribute('role', 'alert');
      make('strong', '', t('Blocked changes'), blocked, doc);
      make(
        'div',
        '',
        t(
          'Resolve these items first. Excluded or unsafe paths are listed here and never silently skipped.',
        ),
        blocked,
        doc,
      );
      for (const item of preview.blocked)
        make('code', 'localChecksBlockedItem', item, blocked, doc);
    }
    if (
      preview.free_bytes !== null &&
      preview.estimated_bytes > 0 &&
      preview.free_bytes < preview.estimated_bytes * 2
    ) {
      make(
        'div',
        'localChecksSpaceWarning',
        t(
          'Free space may be too small for two temporary copies or build output. The run may stop before tests start.',
        ),
        card,
        doc,
      );
    }
    if (block) {
      const note = make('div', 'localChecksBlockNote', '', card, doc);
      note.setAttribute('role', 'status');
      note.textContent = t(block);
    }
    if (!block) renderForm(doc, card);
  }

  function inputErrorSpan(doc, parent, fieldName, refs) {
    const error = make('small', 'localChecksFieldError', '', parent, doc);
    error.dataset.errorFor = fieldName;
    error.setAttribute('role', 'alert');
    refs.errorEls.push([fieldName, error]);
    return error;
  }

  function registerInput(refs, fieldName, el) {
    refs.inputs.push([fieldName, el]);
    return el;
  }

  function replayDisclosureText() {
    return format(
      'Saved locally: test path {path}, exact test name "{name}", {count} protected test file(s) and SHA-256 content digests. The test name may contain business information. Clearing history removes saved conditions.',
      {
        path: state.form.casePath || '—',
        name: state.form.caseName || '—',
        count: Array.isArray(state.form.guards) ? state.form.guards.length : 0,
      },
    );
  }

  function renderReplayConditionPanel(doc, parent, preview) {
    const condition = preview.replay?.condition;
    if (!condition) return null;
    const box = make('div', 'localChecksReplayCondition', '', parent, doc);
    box.dataset.replayFrom = state.replayFrom;
    make('strong', 'localChecksReplayConditionTitle', t('Original replay conditions'), box, doc);
    const rows = [
      format('Baseline {hash}', {
        hash: model.shortHash(condition.base_head, 7) || '—',
      }),
      format('Runner: {runner} {version}', {
        runner: condition.runner,
        version: condition.runner_version,
      }),
      format('Named test: "{name}" in {path}', {
        name: model.safeInline(condition.case_name, 200),
        path: condition.case_path,
      }),
      condition.protected.length
        ? format('Protected tests: {paths}', {
            paths: condition.protected.map((file) => file.path).join(', '),
          })
        : t('No protected tests were selected.'),
    ];
    for (const line of rows) make('div', 'localChecksReplayConditionLine', line, box, doc);
    make(
      'div',
      'localChecksReplayConditionNote',
      t('These saved conditions are fixed for this replay.'),
      box,
      doc,
    );
    return box;
  }

  function renderForm(doc, card) {
    const preview = state.preview;
    const form = state.form;
    const replayLocked = !!(preview.replay && preview.replay.available && state.replayFrom);
    const refs = {
      errorEls: [],
      inputs: [],
      guardItems: [],
      assertionEl: null,
      scopeEl: null,
      startBtn: null,
      confirmEl: null,
      guardCountEl: null,
      filterEl: null,
      replayDisclosureEl: null,
    };
    state.refs = refs;
    const formBox = make('div', 'localChecksForm', '', card, doc);
    if (replayLocked) renderReplayConditionPanel(doc, formBox, preview);
    make('div', 'localChecksSuggestion', '', formBox, doc).textContent = replayLocked
      ? t('Original replay conditions are locked for this replay.')
      : t(model.suggestionNote(preview));

    const controls = make('div', 'localChecksControls', '', formBox, doc);
    const suiteSelect = make('select', 'localChecksSuite', '', null, doc);
    suiteSelect.setAttribute('aria-label', t('Runner'));
    for (const [value, label] of [
      ['node', 'Node.js'],
      ['cargo', 'Cargo'],
    ]) {
      const option = doc.createElement('option');
      option.value = value;
      option.textContent = value === 'cargo' ? 'Cargo' : 'Node.js';
      option.selected = form.suite === value;
      suiteSelect.append(option);
    }
    suiteSelect.value = form.suite;
    suiteSelect.disabled = replayLocked;
    suiteSelect.onchange = () => {
      state.form.suite = suiteSelect.value === 'cargo' ? 'cargo' : 'node';
      state.form.mode = model.normalizeMode(state.form.suite, state.form.mode);
      if (state.form.suite === 'node' && state.form.mode === 'targeted')
        state.form.mode = 'regression';
      resetAuthorization();
      state.idempotency = { signature: '', key: '' };
      render();
    };
    field(doc, controls, 'Runner', suiteSelect);

    if (form.suite === 'node') {
      const modeSelect = make('select', 'localChecksMode', '', null, doc);
      modeSelect.setAttribute('aria-label', t('Check type'));
      for (const [value, labelKey] of [
        ['regression', 'Existing test · compare before/after'],
        ['sample', 'Input/output sample · compare before/after'],
      ]) {
        const option = doc.createElement('option');
        option.value = value;
        option.textContent = t(labelKey);
        option.selected = form.mode === value;
        modeSelect.append(option);
      }
      modeSelect.value = form.mode;
      modeSelect.disabled = replayLocked;
      modeSelect.onchange = () => {
        state.form.mode = model.normalizeMode('node', modeSelect.value);
        resetAuthorization();
        state.idempotency = { signature: '', key: '' };
        render();
      };
      field(doc, controls, 'Check type', modeSelect);
    }

    if (form.suite === 'node' && form.mode === 'regression') {
      const section = make('div', 'localChecksRegression', '', formBox, doc);
      if (
        preview.suggested_case &&
        preview.suggested_case.path === form.casePath &&
        preview.suggested_case.name
      ) {
        make(
          'div',
          'localChecksHint localChecksSuggestedCase',
          format('Suggested case: {name} in {path}', {
            name: preview.suggested_case.name,
            path: preview.suggested_case.path,
          }),
          section,
          doc,
        );
      }
      const testListId = 'localChecksTestPaths';
      const pathWrap = make('div', 'localChecksField', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Test file'), pathWrap, doc);
      const pathInput = make('input', 'localChecksCasePath', '', pathWrap, doc);
      pathInput.type = 'text';
      pathInput.value = form.casePath;
      pathInput.disabled = replayLocked;
      pathInput.placeholder = t('Search or enter a test file');
      pathInput.setAttribute('list', testListId);
      pathInput.setAttribute('autocomplete', 'off');
      pathInput.setAttribute('spellcheck', 'false');
      pathInput.setAttribute('aria-label', t('Test file'));
      const datalist = make('datalist', '', '', pathWrap, doc);
      datalist.id = testListId;
      for (const path of preview.tests) {
        const option = doc.createElement('option');
        option.value = path;
        datalist.append(option);
      }
      pathInput.oninput = () => {
        state.form.casePath = pathInput.value.trim();
        const nextPath = model.safeRelativePath(state.form.casePath);
        if (
          preview.suggested_case &&
          preview.suggested_case.path === nextPath &&
          preview.suggested_case.name &&
          !state.form.caseName
        ) {
          state.form.caseName = preview.suggested_case.name;
          if (refs.caseNameInput) refs.caseNameInput.value = state.form.caseName;
        }
        if (nextPath && state.form.guards.includes(nextPath)) {
          state.form.guards = state.form.guards.filter((item) => item !== nextPath);
          if (refs.guardItems) {
            for (const item of refs.guardItems) {
              if (item.dataset.path === nextPath) {
                const checkbox = item.querySelector?.('.localChecksGuard');
                if (checkbox) checkbox.checked = false;
              }
            }
          }
        }
        resetAuthorization();
        updateDerived();
      };
      registerInput(refs, 'casePath', pathInput);
      inputErrorSpan(doc, pathWrap, 'casePath', refs);

      const nameWrap = make('div', 'localChecksField', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Exact test name'), nameWrap, doc);
      const nameInput = make('input', 'localChecksCaseName', '', nameWrap, doc);
      nameInput.type = 'text';
      nameInput.value = form.caseName;
      nameInput.disabled = replayLocked;
      nameInput.placeholder = t('Exact top-level test name');
      nameInput.setAttribute('autocomplete', 'off');
      nameInput.setAttribute('spellcheck', 'false');
      nameInput.setAttribute('aria-label', t('Exact test name'));
      nameInput.oninput = () => {
        state.form.caseName = nameInput.value;
        resetAuthorization();
        updateDerived();
      };
      refs.caseNameInput = nameInput;
      registerInput(refs, 'caseName', nameInput);
      inputErrorSpan(doc, nameWrap, 'caseName', refs);
    }

    if (form.suite === 'node' && form.mode === 'sample') {
      const section = make('div', 'localChecksSample', '', formBox, doc);
      const moduleWrap = make('div', 'localChecksField', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Module (.cjs)'), moduleWrap, doc);
      const moduleSelect = make('select', 'localChecksModule', '', null, doc);
      moduleSelect.setAttribute('aria-label', t('Module (.cjs)'));
      if (!preview.modules.length) {
        const option = doc.createElement('option');
        option.value = '';
        option.textContent = t('No .cjs modules found');
        option.selected = true;
        moduleSelect.append(option);
        moduleSelect.disabled = true;
      } else {
        for (const path of preview.modules) {
          const option = doc.createElement('option');
          option.value = path;
          option.textContent = path;
          option.selected = form.module === path;
          moduleSelect.append(option);
        }
      }
      moduleSelect.value = form.module || preview.modules[0] || '';
      moduleSelect.onchange = () => {
        state.form.module = moduleSelect.value;
        resetAuthorization();
        state.idempotency = { signature: '', key: '' };
        render();
      };
      moduleWrap.append(moduleSelect);
      registerInput(refs, 'module', moduleSelect);
      inputErrorSpan(doc, moduleWrap, 'module', refs);

      const exportWrap = make('div', 'localChecksField', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Named export'), exportWrap, doc);
      const exportInput = make('input', 'localChecksExport', '', exportWrap, doc);
      exportInput.type = 'text';
      exportInput.value = form.exportName;
      exportInput.placeholder = 'fee';
      exportInput.setAttribute('autocomplete', 'off');
      exportInput.setAttribute('spellcheck', 'false');
      exportInput.setAttribute('aria-label', t('Named export'));
      exportInput.oninput = () => {
        state.form.exportName = exportInput.value.trim();
        resetAuthorization();
        updateDerived();
      };
      registerInput(refs, 'exportName', exportInput);
      inputErrorSpan(doc, exportWrap, 'exportName', refs);

      const argsWrap = make('div', 'localChecksField localChecksWide', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Arguments (JSON array)'), argsWrap, doc);
      const argsInput = make('textarea', 'localChecksArgs', '', argsWrap, doc);
      argsInput.rows = 2;
      argsInput.value = form.argsText;
      argsInput.placeholder = '[100]';
      argsInput.maxLength = model.MAX_JSON_CHARS;
      argsInput.setAttribute('autocomplete', 'off');
      argsInput.setAttribute('autocapitalize', 'off');
      argsInput.setAttribute('spellcheck', 'false');
      argsInput.setAttribute('aria-label', t('Arguments (JSON array)'));
      argsInput.oninput = () => {
        state.form.argsText = argsInput.value;
        resetAuthorization();
        updateDerived();
      };
      registerInput(refs, 'args', argsInput);
      inputErrorSpan(doc, argsWrap, 'args', refs);

      const expectedWrap = make('div', 'localChecksField localChecksWide', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Expected value (JSON)'), expectedWrap, doc);
      const expectedInput = make('textarea', 'localChecksExpected', '', expectedWrap, doc);
      expectedInput.rows = 2;
      expectedInput.value = form.expectedText;
      expectedInput.placeholder = '0';
      expectedInput.maxLength = model.MAX_JSON_CHARS;
      expectedInput.setAttribute('autocomplete', 'off');
      expectedInput.setAttribute('autocapitalize', 'off');
      expectedInput.setAttribute('spellcheck', 'false');
      expectedInput.setAttribute('aria-label', t('Expected value (JSON)'));
      expectedInput.oninput = () => {
        state.form.expectedText = expectedInput.value;
        resetAuthorization();
        updateDerived();
      };
      registerInput(refs, 'expected', expectedInput);
      inputErrorSpan(doc, expectedWrap, 'expected', refs);

      const assertionBox = make('div', 'localChecksAssertionBox', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Assertion preview'), assertionBox, doc);
      const assertion = make('code', 'localChecksAssertion', '', assertionBox, doc);
      refs.assertionEl = assertion;
      make(
        'p',
        'localChecksSampleNote',
        t(
          'Arguments and the expected value are passed as JSON data, never as executable code. The temporary test file exists only in temporary copies and is deleted after the run.',
        ),
        assertionBox,
        doc,
      );
    }

    if (form.suite === 'cargo') {
      const section = make('div', 'localChecksCargo', '', formBox, doc);
      const targetWrap = make('div', 'localChecksField', '', section, doc);
      make('span', 'localChecksFieldLabel', t('Cargo target'), targetWrap, doc);
      const targetInput = make('input', 'localChecksCargoTarget', '', targetWrap, doc);
      targetInput.type = 'text';
      targetInput.value = form.cargoTarget;
      targetInput.placeholder = 'package:test';
      targetInput.setAttribute('autocomplete', 'off');
      targetInput.setAttribute('spellcheck', 'false');
      targetInput.setAttribute('aria-label', t('Cargo target'));
      targetInput.oninput = () => {
        state.form.cargoTarget = targetInput.value.trim();
        resetAuthorization();
        updateDerived();
      };
      registerInput(refs, 'cargoTarget', targetInput);
      inputErrorSpan(doc, targetWrap, 'cargoTarget', refs);
      make(
        'p',
        'localChecksCargoNote',
        t(
          'Cargo runs only the selected target and reports pass or fail. It does not produce a before/after fix comparison. Cargo may compile dependencies in a temporary copy.',
        ),
        section,
        doc,
      );
    }

    if (form.suite === 'node') {
      const guardsBox = make('div', 'localChecksGuardsSection', '', formBox, doc);
      const guardsHead = make('div', 'localChecksGuardsHead', '', guardsBox, doc);
      make('strong', '', t('Protected tests (optional)'), guardsHead, doc);
      const guardCount = make('span', 'localChecksGuardCount', '', guardsHead, doc);
      refs.guardCountEl = guardCount;
      make(
        'p',
        'localChecksGuardsNote',
        t(
          'Run these unchanged test files on your local changes to check existing behavior. Select only tests you trust.',
        ),
        guardsBox,
        doc,
      );
      if (!preview.tests.length) {
        make(
          'div',
          'localChecksNoTests',
          t(
            'No Node test files are available in the preview. Use an input/output sample or Cargo.',
          ),
          guardsBox,
          doc,
        );
      } else {
        if (preview.tests.length > 2) {
          const filter = make('input', 'localChecksGuardFilter', '', guardsBox, doc);
          filter.type = 'search';
          filter.placeholder = t('Filter test files');
          filter.setAttribute('aria-label', t('Filter test files'));
          filter.setAttribute('autocomplete', 'off');
          filter.oninput = applyGuardFilter;
          refs.filterEl = filter;
        }
        const list = make('div', 'localChecksGuards', '', guardsBox, doc);
        list.setAttribute('role', 'group');
        list.setAttribute('aria-label', t('Protected tests (optional)'));
        const available = preview.tests.filter(
          (path) => !(form.mode === 'regression' && path === model.safeRelativePath(form.casePath)),
        );
        for (const path of available) {
          const label = make('label', 'localChecksGuardItem', '', list, doc);
          label.dataset.path = path;
          const checkbox = make('input', 'localChecksGuard', '', label, doc);
          checkbox.type = 'checkbox';
          checkbox.value = path;
          checkbox.checked = form.guards.includes(path);
          checkbox.disabled = replayLocked;
          checkbox.onchange = () => {
            if (checkbox.checked) {
              if (!state.form.guards.includes(path)) state.form.guards.push(path);
            } else {
              state.form.guards = state.form.guards.filter((item) => item !== path);
            }
            resetAuthorization();
            updateDerived();
          };
          make('span', 'localChecksGuardPath', path, label, doc);
          refs.guardItems.push(label);
        }
        inputErrorSpan(doc, guardsBox, 'guards', refs);
      }
    }

    if (!replayLocked && form.suite === 'node' && form.mode === 'regression') {
      const saveBox = make('div', 'localChecksSaveReplayBox', '', formBox, doc);
      const saveLabel = make('label', 'localChecksSaveReplayWrap', '', saveBox, doc);
      const saveCheck = make('input', 'localChecksSaveReplay', '', saveLabel, doc);
      saveCheck.type = 'checkbox';
      saveCheck.checked = !!state.saveReplay;
      saveCheck.onchange = () => {
        state.saveReplay = !!saveCheck.checked;
        writeSaveReplayPreference(state.saveReplay);
        render();
      };
      make('span', '', t('Save replay conditions on this machine'), saveLabel, doc);
      if (state.saveReplay) {
        const disclosure = make('div', 'localChecksReplayDisclosure', '', saveBox, doc);
        disclosure.textContent = replayDisclosureText();
        refs.replayDisclosureEl = disclosure;
      }
    }

    const scopeBox = make('div', 'localChecksScopeBox', '', formBox, doc);
    make('strong', '', t('Before you run'), scopeBox, doc);
    const previewSource = model.normalizeSource(preview.source);
    make(
      'div',
      'localChecksVerifyTarget',
      format('Selected version: {source}', { source: sourceLabel(previewSource) }),
      scopeBox,
      doc,
    );
    make(
      'div',
      'localChecksVerifyTargetNote',
      t(
        previewSource === 'index'
          ? 'Verifies the staged area contents.'
          : 'Verifies the worktree contents.',
      ),
      scopeBox,
      doc,
    );
    const scope = make('div', 'localChecksScope', '', scopeBox, doc);
    refs.scopeEl = scope;
    make(
      'div',
      'localChecksTrustNote',
      t(
        'Temporary copies are not a security sandbox. Test code runs with your local account permissions, so only run trusted projects.',
      ),
      scopeBox,
      doc,
    );
    const confirmWrap = make('label', 'localChecksConfirmWrap', '', scopeBox, doc);
    const confirmInput = make('input', 'localChecksConfirm', '', confirmWrap, doc);
    confirmInput.type = 'checkbox';
    confirmInput.checked = state.confirm;
    confirmInput.onchange = () => {
      state.confirm = !!confirmInput.checked;
      updateStartButton();
    };
    refs.confirmEl = confirmInput;
    make(
      'span',
      '',
      t(
        'I understand these tests run project code in temporary copies with my account permissions.',
      ),
      confirmWrap,
      doc,
    );

    const actions = make('div', 'localChecksActions', '', formBox, doc);
    refs.startBtn = button(
      actions,
      t('Start verification'),
      'localChecksPrimary localChecksStart',
      () => startRun(),
      doc,
    );
    if (state.submitError) {
      const errorBox = make('div', 'localChecksError', '', formBox, doc);
      errorBox.setAttribute('role', 'alert');
      errorBox.textContent = state.submitError;
    }
    updateDerived();
  }

  // Show the worktree and staged-area conclusions side by side only when
  // both reports verified the same baseline and exact selection. The rows only
  // present recorded outcomes and never infer a code-level cause.
  function renderPairComparison(doc, card, run) {
    const history = Array.isArray(state.history) ? state.history : [];
    const details = Object.values(state.reportDetails || {});
    const counterpart = model.comparableCounterpart(run, [...history, ...details, run]);
    if (!counterpart) return;
    const box = make('div', 'localChecksPair', '', card, doc);
    make('strong', 'localChecksPairTitle', t('Version comparison'), box, doc);
    for (const report of [run, counterpart]) {
      const source = model.normalizeSource(report.source);
      const result = model.outcomeModel(report.result);
      const row = make('div', 'localChecksPairRow tone-' + result.tone, '', box, doc);
      row.dataset.source = source;
      row.dataset.outcome = result.outcome;
      make('span', 'localChecksPairSource', sourceLabel(source), row, doc);
      make('strong', 'localChecksPairOutcome', t(result.titleKey), row, doc);
      make(
        'span',
        'localChecksPairMeta',
        model.statusText(report.result.before) + ' → ' + model.statusText(report.result.after),
        row,
        doc,
      );
    }
    make(
      'div',
      'localChecksPairNote',
      t(
        'These rows show the recorded results for each verified version; they do not infer a code-level cause.',
      ),
      box,
      doc,
    );
  }

  function renderRun(doc, box) {
    const run = state.run;
    if (!run) return;
    const active = model.isActiveStatus(run.status);
    const runSource = model.normalizeSource(run.source);
    const card = make('div', 'localChecksResult', '', box, doc);
    card.dataset.runId = run.id;
    card.dataset.status = run.status;
    card.dataset.source = runSource;
    if (active) {
      card.className = 'localChecksResult localChecksRun';
      const head = make('div', 'localChecksResultHead', '', card, doc);
      make('strong', 'localChecksRunStatus', t(model.statusKey(run.status)), head, doc);
      const cancelBtn = button(
        head,
        state.canceling ? t('Cancelling…') : t('Cancel run'),
        'subtle localChecksCancel',
        () => cancelRun(),
        doc,
      );
      cancelBtn.disabled = state.canceling;
      cancelBtn.title = t(
        'Stop this run and clean up temporary copies. Cancelled runs never pass.',
      );
      make(
        'p',
        'localChecksRunNote',
        t(
          'Tests run only in temporary copies. Your project files and staged area stay unchanged. Cancelled runs never count as passed.',
        ),
        card,
        doc,
      );
      renderRunMeta(doc, card, run);
      if (state.cancelError) {
        const errorBox = make('div', 'localChecksError', '', card, doc);
        errorBox.setAttribute('role', 'alert');
        errorBox.textContent = state.cancelError;
      }
      if (run.error) {
        const errorBox = make('div', 'localChecksError', '', card, doc);
        errorBox.setAttribute('role', 'alert');
        errorBox.textContent = run.error;
      }
      return;
    }

    if (run.status !== 'completed' || !run.result) {
      card.dataset.tone = 'fail';
      const head = make('div', 'localChecksResultHead', '', card, doc);
      make('strong', 'localChecksRunStatus', t(model.statusKey(run.status)), head, doc);
      const note = make('p', 'localChecksOutcomeDetail', '', card, doc);
      note.textContent =
        run.status === 'cancelled'
          ? t('This run was cancelled. A cancelled run is never shown as passed.')
          : run.status === 'interrupted'
            ? t(
                'Navo stopped before this check finished. Saved reports are not rerun automatically.',
              )
            : t('The check did not complete. Review the error and verify again.');
      if (run.error) {
        const errorBox = make('div', 'localChecksError', '', card, doc);
        errorBox.setAttribute('role', 'alert');
        errorBox.textContent = run.error;
      }
      renderRunMeta(doc, card, run);
      if (run.cleanup_error) renderCleanupWarning(doc, card, run);
      renderMatchBlock(doc, card, run);
      renderResultActions(doc, card, run, null);
      return;
    }

    maybeCheckFreshness(run);
    const modelResult = model.outcomeModel(run.result);
    card.dataset.outcome = modelResult.outcome;
    card.dataset.tone = modelResult.tone;
    card.className = 'localChecksResult localChecksOutcome outcome-' + modelResult.tone;
    const head = make('div', 'localChecksResultHead', '', card, doc);
    make('strong', 'localChecksOutcomeTitle', t(modelResult.titleKey), head, doc);
    const freshness = freshnessInfo(run.id, runSource);
    const freshBadge = make(
      'span',
      'localChecksFreshness ' + freshness.cls,
      t(freshness.key),
      head,
      doc,
    );
    freshBadge.dataset.fresh = freshness.fresh === null ? '' : String(freshness.fresh);

    if (freshness.fresh === false) {
      const stale = make(
        'div',
        'localChecksStale',
        t(
          runSource === 'index'
            ? 'The staged area changed after this run. This is a historical result and cannot be copied as a current result.'
            : 'Your files changed after this run. This is a historical result and cannot be copied as a current result.',
        ),
        card,
        doc,
      );
      stale.setAttribute('role', 'alert');
    }
    if (freshness.cls === 'warn' && state.freshness[run.id]?.error) {
      make(
        'div',
        'localChecksFreshnessError',
        format('Freshness check failed: {error}', { error: state.freshness[run.id].error }),
        card,
        doc,
      );
    }

    make('p', 'localChecksOutcomeDetail', t(modelResult.detailKey), card, doc);
    if (run.replay?.root_report_id && run.replay.root_report_id !== run.id)
      fetchReportDetail(run.replay.root_report_id);
    renderReplayEvidence(doc, card, run);
    renderPairComparison(doc, card, run);
    // Only technical failure notes are shown, collapsed under a localized
    // label. Successful and duplicate outcome text is omitted so the card does
    // not display the same conclusion twice or raw English prose.
    const technicalDetail = model.technicalResultDetail(run.result);
    if (technicalDetail) {
      const detailBox = make('details', 'localChecksDetail', '', card, doc);
      detailBox.open = state.detailOpen;
      detailBox.ontoggle = () => {
        state.detailOpen = !!detailBox.open;
      };
      make('summary', '', t('Technical details'), detailBox, doc);
      make('pre', 'localChecksResultDetail', technicalDetail, detailBox, doc);
    }

    const grid = make('div', 'localChecksComparison', '', card, doc);
    const compCell = (label, value, status, cls) => {
      const cell = make('div', 'localChecksCompCell', '', grid, doc);
      make('span', 'localChecksCompLabel', t(label), cell, doc);
      const strong = make(
        'strong',
        'localChecksCompValue' + (cls ? ' ' + cls : ''),
        value,
        cell,
        doc,
      );
      strong.dataset.status = status || '';
      return cell;
    };
    compCell(
      'Original (HEAD)',
      model.statusText(run.result.before),
      run.result.before,
      'localChecksBeforeStatus',
    );
    compCell(
      'Current snapshot',
      model.statusText(run.result.after),
      run.result.after,
      'localChecksAfterStatus',
    );
    const protectedLabel =
      run.result.protected_passed === null
        ? t('Not run')
        : model.protectedText(run.result.protected_passed);
    compCell(
      'Protected tests',
      protectedLabel,
      run.result.protected_passed === null ? 'not_run' : String(run.result.protected_passed),
      'localChecksProtected',
    );
    compCell('Tests observed', String(run.result.tests), '', 'localChecksTestTotal');

    if (modelResult.outcome === 'protected_failed') {
      const warn = make(
        'div',
        'localChecksProtectedWarning',
        t('The case passed, but protected tests failed. This is not a fix.'),
        card,
        doc,
      );
      warn.setAttribute('role', 'alert');
    }
    const uncovered = make(
      'div',
      'localChecksUncovered',
      t(
        runSource === 'index'
          ? 'Uncovered: the full test suite was not run, unselected tests were not checked and unstaged worktree changes were not verified.'
          : 'Uncovered: the full test suite was not run, unselected tests were not checked and staged-only changes are not verified separately.',
      ),
      card,
      doc,
    );
    uncovered.setAttribute('data-uncovered', '');
    make('div', 'localChecksNext', t(modelResult.nextKey), card, doc);
    renderRunMeta(doc, card, run);
    if (run.cleanup_error) renderCleanupWarning(doc, card, run);
    renderMatchBlock(doc, card, run);
    renderResultActions(doc, card, run, modelResult);
  }

  function renderMatchBlock(doc, parent, run) {
    const entry = state.matchByRun[run.id] || {
      loading: false,
      error: '',
      result: run.last_commit_match || null,
    };
    return scope.renderMatch(doc, parent, {
      report: run,
      entry,
      onCheck: (id) => checkMatch(id),
    });
  }

  function renderRunMeta(doc, parent, run) {
    const meta = make('div', 'localChecksRunMeta', '', parent, doc);
    const parts = [];
    if (run.source) parts.push(t('Source') + ': ' + sourceLabel(run.source));
    if (run.head)
      parts.push(format('Baseline {hash}', { hash: model.shortHash(run.head, 7) || '—' }));
    if (run.fingerprint)
      parts.push(format('Snapshot {hash}', { hash: model.shortHash(run.fingerprint, 12) || '—' }));
    if (run.suite) parts.push(run.suite === 'cargo' ? 'Cargo' : 'Node.js');
    if (run.targets?.length) parts.push(format('{n} target(s)', { n: run.targets.length }));
    if (run.peak_bytes !== null && run.peak_bytes !== undefined)
      parts.push(
        format('Peak temporary space: {size}', { size: model.formatBytes(run.peak_bytes) }),
      );
    if (parts.length) meta.textContent = parts.join(' · ');
  }

  function renderCleanupWarning(doc, parent, run) {
    const box = make(
      'div',
      'localChecksCleanupError',
      format('Temporary copy cleanup failed: {error}', { error: run.cleanup_error }),
      parent,
      doc,
    );
    box.setAttribute('role', 'alert');
    make(
      'div',
      'localChecksCleanupNote',
      t('Cleanup is shown separately from the check result.'),
      box,
      doc,
    );
  }

  function renderResultActions(doc, parent, run, resultModel) {
    const actions = make('div', 'localChecksResultActions', '', parent, doc);
    const completed = run.status === 'completed' && !!run.result && !!resultModel;
    const canReplay =
      completed && !!(run.replay || run.replay_available || run.replay_condition_digest);
    const addReplay = (primary) => {
      const btn = button(
        actions,
        t('Replay with original conditions'),
        'localChecksReplay' + (primary ? ' localChecksPrimary' : ''),
        () => {
          if (canReplay) startReplayFrom(run);
        },
        doc,
      );
      if (!canReplay) {
        btn.disabled = true;
        btn.title = t('Replay conditions were not saved for this run.');
      }
      return btn;
    };
    const eligibility = repair ? repair.repairEligibility(run) : { eligible: false };
    const outcome = completed ? model.effectiveOutcome(run.result) : '';
    const success = completed && (outcome === 'fixed' || outcome === 'sample_only');
    const worktreeSuccess = success && model.normalizeSource(run.source) === 'worktree';
    let primaryTaken = false;
    if (completed && eligibility.eligible && repair) {
      const started = isRepairStarted(state.project, run.id);
      if (started && canReplay) {
        addReplay(true);
        primaryTaken = true;
        button(
          actions,
          t('Show repair instructions'),
          'subtle localChecksRepairButton',
          () => openRepair(run),
          doc,
        );
      } else {
        button(
          actions,
          t('Prepare repair'),
          'localChecksPrimary localChecksRepairButton',
          () => openRepair(run),
          doc,
        );
        primaryTaken = true;
        addReplay(false);
      }
    } else if (worktreeSuccess) {
      button(
        actions,
        t(canReplay ? 'Verify staged area with original conditions' : 'Verify staged area'),
        'localChecksPrimary localChecksVerifyStaged',
        () => verifyStagedFrom(run),
        doc,
      );
      primaryTaken = true;
      if (canReplay) addReplay(false);
    } else if (completed && canReplay) {
      addReplay(true);
      primaryTaken = true;
    }
    const reverifyBtn = button(
      actions,
      t('Verify again'),
      'localChecksRecheck ' + (!primaryTaken && resultModel ? 'localChecksPrimary' : 'subtle'),
      () => reverify(),
      doc,
    );
    reverifyBtn.disabled = state.previewLoading;
    reverifyBtn.title = t(
      'Re-read the selected version and keep only non-sensitive target selections.',
    );
    if (!completed) {
      if (repair) make('div', 'localChecksRepairAdvice', repair.repairAdvice(run), parent, doc);
      return;
    }
    if (repair && !eligibility.eligible) {
      make('div', 'localChecksRepairAdvice', repair.repairAdvice(run), parent, doc);
    }
    if (run.replay_error && !canReplay) {
      const error = make('div', 'localChecksReplayError', run.replay_error, parent, doc);
      error.setAttribute('role', 'status');
    }
    const repairEntry = state.repairByRun[run.id];
    if (repair && repairEntry?.open) {
      const entry = { ...(ensureRepairEntry(run) || {}), ...repairEntry };
      repair.renderRepairPanel(doc, parent, {
        runId: run.id,
        text: entry.text,
        copied: entry.copied,
        copyError: entry.copyError,
        draftNotice: entry.draftNotice,
        draftTone: entry.draftTone,
        onChange: (text) => {
          const current = {
            ...(ensureRepairEntry(run) || {}),
            ...(state.repairByRun[run.id] || {}),
            open: true,
            text,
          };
          state.repairByRun = { ...state.repairByRun, [run.id]: current };
        },
        onCopy: () => copyRepair(run),
        onDraft: () => createRepairDraft(run),
        onClose: () => {
          const current = {
            ...(ensureRepairEntry(run) || {}),
            ...(state.repairByRun[run.id] || {}),
            open: false,
          };
          state.repairByRun = { ...state.repairByRun, [run.id]: current };
          render();
        },
      });
    }
    const entry = state.freshness[run.id];
    const loading = !!state.copyState.loading || !!entry?.loading;
    const stale = entry && entry.fresh === false;
    const copyBtn = button(
      actions,
      state.copyState.copied && state.copyState.id === run.id
        ? t('Copied')
        : t('Copy Markdown summary'),
      'localChecksCopy',
      () => copySummary(run.id),
      doc,
    );
    copyBtn.disabled = loading || stale;
    copyBtn.title = stale
      ? t('Snapshot changed. Verify again before copying.')
      : t(
          'Checks that the snapshot still matches, then copies the minimal summary without paths, logs, inputs or credentials.',
        );
    if (state.copyState.id === run.id && state.copyState.error) {
      const errorBox = make('div', 'localChecksError', '', parent, doc);
      errorBox.setAttribute('role', 'alert');
      errorBox.textContent = state.copyState.error;
    }
    const meta = state.runMeta[run.id] || null;
    const preview = make('details', 'localChecksMarkdownPreview', '', parent, doc);
    preview.open = state.markdownOpen;
    preview.ontoggle = () => {
      state.markdownOpen = !!preview.open;
    };
    make('summary', '', t('Preview Markdown summary'), preview, doc);
    make('pre', 'localChecksMarkdown', model.markdownSummary(run, meta), preview, doc);
    make(
      'div',
      'localChecksMarkdownNote',
      t(
        'The summary contains only the baseline short hash, snapshot short hash, scope, result, timing and unchecked items.',
      ),
      preview,
      doc,
    );
  }

  function renderHistory(doc, box) {
    const wrap = make('div', 'localChecksHistory', '', box, doc);
    const head = make('div', 'localChecksHistoryHead', '', wrap, doc);
    make('strong', '', t('Local check history'), head, doc);
    if (state.history.length) {
      const clear = button(
        head,
        state.clearing ? t('Clearing…') : t('Clear history'),
        'subtle localChecksClearHistory',
        () => clearHistory(),
        doc,
      );
      clear.disabled = state.clearing;
      clear.title = t('Remove saved local check reports for this project.');
    }
    if (state.historyLoading && !state.history.length) {
      make('div', 'localChecksHistoryEmpty', t('Loading history…'), wrap, doc);
      return;
    }
    if (state.historyError) {
      const errorBox = make('div', 'localChecksError', '', wrap, doc);
      errorBox.setAttribute('role', 'alert');
      errorBox.textContent = state.historyError;
      button(errorBox, t('Retry'), 'subtle localChecksHistoryRetry', () => loadHistory(), doc);
    }
    if (!state.history.length) {
      if (state.historyLoaded)
        make(
          'div',
          'localChecksHistoryEmpty',
          t('No saved local checks for this project.'),
          wrap,
          doc,
        );
      return;
    }
    for (const report of state.history) {
      const selected = state.run && state.run.id === report.id;
      const row = make(
        'div',
        'localChecksHistoryItem' + (selected ? ' selected' : ''),
        '',
        wrap,
        doc,
      );
      row.dataset.runId = report.id;
      const open = button(row, '', 'localChecksHistoryOpen', () => openHistoryReport(report), doc);
      const result = report.result;
      const completed = report.status === 'completed' && result;
      const outcome = completed ? model.effectiveOutcome(result) : '';
      const outcomeText = completed
        ? t(model.outcomeModel(result).titleKey)
        : t(model.statusKey(report.status));
      const title = make('span', 'localChecksHistoryTitle', '', open, doc);
      title.textContent = outcomeText;
      const meta = make('span', 'localChecksHistoryMeta', '', open, doc);
      const bits = [];
      if (report.head) bits.push(model.shortHash(report.head, 7) || report.head.slice(0, 7));
      if (report.fingerprint) bits.push(model.shortHash(report.fingerprint, 12));
      if (report.suite) bits.push(report.suite === 'cargo' ? 'Cargo' : 'Node.js');
      if (report.targets.length) bits.push(format('{n} target(s)', { n: report.targets.length }));
      meta.textContent = bits.join(' · ');
      const sourceBadge = make(
        'span',
        'localChecksHistorySource',
        sourceLabel(report.source),
        open,
        doc,
      );
      sourceBadge.dataset.source = model.normalizeSource(report.source);
      if (report.replay_available) {
        const replayBadge = make(
          'span',
          'localChecksHistoryReplay',
          t('Replay available'),
          open,
          doc,
        );
        replayBadge.dataset.replay = 'available';
      }
      if (report.last_commit_match) {
        const matchMeta = model.matchStatusModel(report.last_commit_match.status);
        const matchBadge = make(
          'span',
          'localChecksHistoryMatch tone-' + matchMeta.tone,
          t(matchMeta.titleKey),
          open,
          doc,
        );
        matchBadge.dataset.status = matchMeta.status;
      }
      if (completed) {
        const badge = make(
          'span',
          'localChecksHistoryOutcome outcome-' + model.outcomeModel(result).tone,
          '',
          open,
          doc,
        );
        badge.dataset.outcome = outcome;
        badge.textContent = t(model.outcomeModel(result).titleKey);
      }
    }
  }

  function render() {
    const host = state.host;
    if (!host) return;
    const doc = host.ownerDocument || root.document;
    host.replaceChildren();
    host.className = 'localChecks box';
    host.setAttribute('data-local-checks', '');
    host.dataset.state = state.run
      ? state.run.status
      : state.previewLoading
        ? 'loading'
        : state.preview
          ? 'ready'
          : 'idle';
    host.dataset.project = state.project;
    host.dataset.source = selectedSource();
    renderHeader(doc, host);
    if (state.run) {
      renderRun(doc, host);
      if (state.previewLoading || state.previewError) renderPreview(doc, host);
      else if (!state.preview && !state.previewLoading) {
        const actions = make('div', 'localChecksHeadActions', '', host, doc);
        const again = button(
          actions,
          t('Preview local changes'),
          'localChecksPrimary localChecksPreviewAction',
          () => previewLocalChecks({ keepForm: true, clearRun: true }),
          doc,
        );
        again.disabled = state.previewLoading;
      }
    } else {
      renderPreview(doc, host);
    }
    renderHistory(doc, host);
  }

  function mount(parent) {
    const project = currentProject();
    if (state.project !== project) resetProject(project);
    const doc = parent.ownerDocument || root.document;
    const host = make('section', 'localChecks box', '', parent, doc);
    host.setAttribute('data-local-checks', '');
    state.host = host;
    // Re-check freshness when the user returns to the page so edits made in
    // another tool mark an old card as historical instead of current.
    if (state.run && state.run.status === 'completed' && state.run.result) {
      const entry = state.freshness[state.run.id];
      if (entry && !entry.loading) delete state.freshness[state.run.id];
    }
    render();
    if (project && !state.historyLoaded && !state.historyLoading) loadHistory();
    if (state.run && model.isActiveStatus(state.run.status) && state.pollRunId !== state.run.id)
      startPoll(state.run.id);
    if (state.pendingPreview) {
      state.pendingPreview = false;
      previewLocalChecks({ clearRun: true });
    }
    return host;
  }

  const exported = {
    mount,
    requestPreview,
    previewLocalChecks,
    startRun,
    cancelRun,
    copySummary,
    clearHistory,
    loadHistory,
    openHistoryReport,
    checkMatch,
    setSource,
    reverify,
    state,
    _internals: {
      render,
      resetProject,
      mergeRun,
      freshnessInfo,
      lastSelectionFromForm,
    },
  };

  root.LocalChecks = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})(typeof globalThis !== 'undefined' ? globalThis : this);
