// Parallel team composer modes: ordinary parallel analysis is context-only,
// while parallel coding lets 2-8 workers edit approved files in isolated
// worktrees and lets the lead merge and resolve conflicts for verification.
// Pure helpers are exported for Node tests; DOM wiring runs after the bundle
// has defined the shared workbench helpers.
(function () {
  'use strict';

  const MIN_WORKERS = 2;
  const MAX_WORKERS = 8;
  // Parallel coding shares the existing delivery repair setting (0-3) and
  // defaults to zero so older workflows stay unchanged until opted in.
  const MIN_REPAIRS = 0;
  const MAX_REPAIRS = 3;
  const DEFAULT_PARALLEL_REPAIRS = '0';
  const API_ISSUE_FALLBACK = {
    disabled: 'This API agent is disabled.',
    model_missing: 'This API agent needs a model ID. Edit the agent and enter one.',
    connection_missing:
      'This API agent needs a connection. Edit the agent or create a connection first.',
    connection_invalid:
      'The connection for this API agent has an invalid address. Edit the connection in Connections.',
    connection_disabled:
      'The connection for this API agent is disabled. Enable it in Connections or choose another agent.',
    connection_no_key:
      'The connection for this API agent has no stored API key. Add a key in Connections.',
  };
  const CONSENT_FALLBACK = {
    header:
      'Parallel team sends your task, references and selected context to the API destinations below. No agent can read or change project files.',
    codingHeader:
      'Parallel coding uses automatic project discovery. It shares filtered tracked relative paths, short project metadata excerpts (root manifests and README), and file snippets with the selected team: {names}. Each project-scope lead and worker independently uses iterative search and read requests inside its current budget scope and can search beyond the initial manifest; search results and opened file snippets are shared with the team. No participant has shell tools and no absolute paths are shared. Workers edit or create safe source and test files in separate isolated Git worktrees; the lead merges the results, and project files stay unchanged until you apply the verified patch.',
    lead: 'Lead API destination: {name} · {host} · {model}',
    worker: 'Worker API destination: {name} · {host} · {model}',
    footer: 'Send this request to every API destination above?',
    codingFooter:
      'Send this parallel coding request with automatic project scope to every selected participant?',
    retryBudget:
      'Automatic transient-error retries in project coding are attempted up to twice and may make paid model calls. Automatic repairs and manual recoveries may also make paid model calls. All of these calls draw on the same shared budget, and a call already in progress can exceed the remaining allowance.',
    tokenBudgetRetry:
      'Under a reported token budget, transient errors still count as agent calls and leave usage unknown. The max reported tokens limit is still enforced.',
  };
  const SUITE_KEYS = ['node', 'cargo', 'python'];
  // Top-level manifests are reliable signals for the default test runner.
  const SUITE_MARKERS = {
    node: new Set(['package.json']),
    cargo: new Set(['cargo.toml']),
    python: new Set(['pyproject.toml', 'setup.py', 'setup.cfg', 'requirements.txt']),
  };
  // Dependency, build and generated directories are not project test signals.
  const SUITE_IGNORED_DIRS = new Set([
    'node_modules',
    'bower_components',
    'vendor',
    'dist',
    'build',
    'out',
    'target',
    'generated',
    'gen',
    'coverage',
    '.git',
    '.next',
    '.nuxt',
    '.cache',
    '.pytest_cache',
    '.tox',
    '.mypy_cache',
    '__pycache__',
    '.venv',
    'venv',
    'env',
    'site-packages',
  ]);
  let suiteLookup = { workspace: '', status: 'idle', paths: [], ticket: 0 };
  let suiteLookupTicket = 0;
  // Track whether the current suite came from auto-selection or the user so
  // workspace changes only refresh automatic choices.
  let autoSuite = null;
  let manualSuite = false;
  let parallelActive = false;
  let parallelCoding = false;
  // Parallel coding keeps its own repair selection so ordinary verified
  // tasks and mode switches do not overwrite it.
  let parallelRepairs = DEFAULT_PARALLEL_REPAIRS;
  let selectedWorkers = [];
  let uiSyncing = false;
  // Plan review state is shared with plan-review.js through a single object
  // so either module can be loaded first in tests or the bundled workbench.
  let planReviewControl = null;
  let verificationModeControl = null;

  function planReviewState() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (!root) return { enabled: false };
    if (!root.__navoPlanReviewState || typeof root.__navoPlanReviewState !== 'object') {
      root.__navoPlanReviewState = { enabled: false };
    }
    return root.__navoPlanReviewState;
  }

  function planReviewEnabled() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && typeof root.isPlanReviewEnabled === 'function') {
      try {
        return root.isPlanReviewEnabled() === true;
      } catch {
        // Fall back to the shared state below.
      }
    }
    return planReviewState().enabled === true;
  }

  function verificationState() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (!root) return { mode: 'legacy' };
    if (!root.__navoVerificationState || typeof root.__navoVerificationState !== 'object')
      root.__navoVerificationState = { mode: 'legacy' };
    return root.__navoVerificationState;
  }

  function verificationOptionsFor(suite) {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && root.Verification && typeof root.Verification.verificationModeOptions === 'function') {
      try {
        return root.Verification.verificationModeOptions(suite);
      } catch {
        // Fall through to the local option list.
      }
    }
    const options = [{ value: 'legacy', labelKey: 'Standard check (full suite)' }];
    if (suite === 'node' || suite === 'cargo')
      options.push({ value: 'targeted', labelKey: 'Targeted tests' });
    if (suite === 'node')
      options.push({ value: 'regression', labelKey: 'Bug-fix regression proof' });
    return options;
  }

  function verificationModeFor(suite) {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && root.Verification && typeof root.Verification.getVerificationMode === 'function') {
      try {
        return root.Verification.getVerificationMode(suite);
      } catch {
        // Fall through to the local state.
      }
    }
    const raw = verificationState().mode;
    if (raw === 'targeted' && (suite === 'node' || suite === 'cargo')) return 'targeted';
    if (raw === 'regression' && suite === 'node') return 'regression';
    if (raw === 'regression' && suite === 'cargo') return 'targeted';
    return 'legacy';
  }

  function writeVerificationMode(mode, suite) {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && root.Verification && typeof root.Verification.setVerificationMode === 'function') {
      try {
        return root.Verification.setVerificationMode(mode, suite);
      } catch {
        // Fall through to the local state.
      }
    }
    let normalized = mode === 'targeted' || mode === 'regression' ? mode : 'legacy';
    if (normalized === 'targeted' && !(suite === 'node' || suite === 'cargo')) normalized = 'legacy';
    if (normalized === 'regression' && suite === 'cargo') normalized = 'targeted';
    if (normalized === 'regression' && suite !== 'node') normalized = 'legacy';
    verificationState().mode = normalized;
    return normalized;
  }

  function writePlanReviewEnabled(value) {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && typeof root.setPlanReviewEnabled === 'function') {
      try {
        root.setPlanReviewEnabled(value === true);
        return;
      } catch {
        // Fall back to the shared state below.
      }
    }
    planReviewState().enabled = value === true;
  }

  // --- Pure helpers -------------------------------------------------------

  function engineLabel(engine) {
    if (typeof profileEngineName === 'function') return profileEngineName(engine);
    return { claude: 'Claude Code', codex: 'Codex', api: 'Custom API' }[engine] || engine || '';
  }

  // Chip metadata is user-facing, so localize the custom API engine label.
  function localizedEngineLabel(engine) {
    if (engine === 'api') return typeof t === 'function' ? t('Custom API') : 'Custom API';
    return engineLabel(engine);
  }

  function isEnabledProfile(person) {
    return !!person && typeof person.id === 'string' && !!person.id && person.enabled !== false;
  }

  function parallelWorkerCandidates(profiles, leadId) {
    return (Array.isArray(profiles) ? profiles : []).filter(
      (person) => isEnabledProfile(person) && person.id !== leadId,
    );
  }

  // Keep the worker list unique, distinct from the lead, enabled and in range.
  function parallelNormalizeWorkerIds(ids, leadId, profiles) {
    const list = Array.isArray(profiles) ? profiles : [];
    const byId = new Map(list.filter((person) => person && person.id).map((p) => [p.id, p]));
    const seen = new Set();
    const clean = [];
    for (const raw of Array.isArray(ids) ? ids : []) {
      const id = typeof raw === 'string' ? raw : '';
      if (!id || id === leadId || seen.has(id)) continue;
      if (!isEnabledProfile(byId.get(id))) continue;
      seen.add(id);
      clean.push(id);
      if (clean.length >= MAX_WORKERS) break;
    }
    return clean;
  }

  function fallbackApiProfileIssue(person, connections) {
    if (!person) return 'missing';
    if (person.enabled === false) return 'disabled';
    if (person.engine !== 'api') return '';
    if (typeof person.model !== 'string' || !person.model.trim()) return 'model_missing';
    if (typeof person.connection_id !== 'string' || !person.connection_id)
      return 'connection_missing';
    const list = Array.isArray(connections) ? connections : [];
    const connection = list.find((item) => item && item.id === person.connection_id);
    if (!connection) return 'connection_missing';
    if (connection.enabled === false) return 'connection_disabled';
    let endpoint = typeof connection.endpoint === 'string' ? connection.endpoint : '';
    if (!endpoint && typeof connectionEndpoint === 'function') {
      const resolved = connectionEndpoint(connection.base_url, connection.protocol);
      if (resolved.errorKey) return 'connection_invalid';
      endpoint = resolved.endpoint;
    }
    if (!endpoint && typeof connection.base_url === 'string') endpoint = connection.base_url;
    if (!endpoint) return 'connection_invalid';
    if (connection.auth_mode !== 'none' && !connection.has_key) return 'connection_no_key';
    return '';
  }

  function apiIssueMessage(code) {
    if (typeof apiProfileIssueMessage === 'function') {
      const message = apiProfileIssueMessage(code);
      if (message) return message;
    }
    return API_ISSUE_FALLBACK[code] || '';
  }

  function profileIssueCode(person, tools, connections, profileIssue) {
    if (!person || person.enabled === false) return 'disabled';
    if (person.engine === 'api') {
      const code =
        typeof profileIssue === 'function'
          ? profileIssue(person, connections)
          : typeof apiProfileIssue === 'function'
            ? apiProfileIssue(person, connections)
            : fallbackApiProfileIssue(person, connections);
      return code || '';
    }
    if (tools && tools[person.engine] === false) return 'cli_missing';
    return '';
  }

  function issueFromProfile(code, person, worker) {
    if (code === 'disabled' || code === 'missing')
      return { code: worker ? 'workerUnavailable' : 'disabledLead' };
    if (code === 'cli_missing')
      return { code: 'cliMissing', values: { name: engineLabel(person.engine) } };
    const message = apiIssueMessage(code);
    if (message) return { code: 'apiIssue', message };
    return { code: worker ? 'workerUnavailable' : 'disabledLead' };
  }

  // Parallel coding requires every API participant to allow candidate edits;
  // local CLI profiles do not carry an allow_edits permission flag.
  function codingReadOnly(person) {
    return !!person && person.engine === 'api' && person.allow_edits !== true;
  }

  // Parse the shared repair limit. Missing or legacy values default to zero;
  // out-of-range or malformed explicit values are rejected.
  function parallelRepairLimitValue(value, { allowDefault = true } = {}) {
    if (value === undefined || value === null || value === '') {
      return allowDefault ? MIN_REPAIRS : null;
    }
    if (typeof value === 'number') {
      return Number.isInteger(value) && value >= MIN_REPAIRS && value <= MAX_REPAIRS
        ? value
        : null;
    }
    const text = String(value).trim();
    if (!/^\d+$/.test(text)) return null;
    const number = Number(text);
    return number >= MIN_REPAIRS && number <= MAX_REPAIRS ? number : null;
  }

  function normalizeParallelRepairs(value) {
    const parsed = parallelRepairLimitValue(value);
    return String(parsed === null ? MIN_REPAIRS : parsed);
  }

  // Remember the visible repair select while parallel coding owns the
  // composer so later mode switches restore the same parallel choice.
  function rememberParallelRepairs(value) {
    parallelRepairs = normalizeParallelRepairs(value);
    const input = typeof el === 'function' ? el('repairs') : null;
    if (parallelActive && parallelCoding && input && input.value !== parallelRepairs) {
      input.value = parallelRepairs;
    }
    return parallelRepairs;
  }

  function captureParallelRepairs() {
    if (!parallelActive || !parallelCoding) return parallelRepairs;
    const input = typeof el === 'function' ? el('repairs') : null;
    if (input) {
      const parsed = parallelRepairLimitValue(input.value);
      if (parsed !== null) parallelRepairs = String(parsed);
    }
    return parallelRepairs;
  }

  function parallelTeamIssueModel({
    leadId = '',
    workerIds = [],
    profiles = [],
    tools = {},
    connections = [],
    suite = '',
    workflowId = '',
    peerReview = false,
    coding = false,
    repairs = MIN_REPAIRS,
    profileIssue,
  } = {}) {
    if (!coding && suite) return { code: 'suite' };
    if (workflowId) return { code: 'workflow' };
    if (peerReview) return { code: 'peer' };
    const list = Array.isArray(profiles) ? profiles : [];
    const lead = list.find((person) => person && person.id === leadId) || null;
    if (!lead || lead.enabled === false) return { code: 'disabledLead' };
    const leadIssue = profileIssueCode(lead, tools, connections, profileIssue);
    if (leadIssue) return issueFromProfile(leadIssue, lead, false);
    if (coding) {
      if (!suite) return { code: 'codingSuite' };
      if (parallelRepairLimitValue(repairs) === null) {
        return { code: 'repairsRange', values: { min: MIN_REPAIRS, max: MAX_REPAIRS } };
      }
      if (codingReadOnly(lead)) {
        return {
          code: 'apiReadOnly',
          values: { name: lead.name || lead.id || '' },
        };
      }
    }
    const ids = Array.isArray(workerIds) ? workerIds : [];
    if (ids.length < MIN_WORKERS) return { code: 'workersMin', values: { min: MIN_WORKERS } };
    if (ids.length > MAX_WORKERS) return { code: 'workersMax', values: { max: MAX_WORKERS } };
    const seen = new Set();
    for (const id of ids) {
      if (typeof id !== 'string' || !id || id === leadId || seen.has(id))
        return { code: 'workersDistinct' };
      seen.add(id);
      const person = list.find((item) => item && item.id === id) || null;
      if (!isEnabledProfile(person)) return { code: 'workerUnavailable' };
      const issue = profileIssueCode(person, tools, connections, profileIssue);
      if (issue) return issueFromProfile(issue, person, true);
      if (coding && codingReadOnly(person)) {
        return {
          code: 'apiReadOnly',
          values: { name: person.name || person.id || '' },
        };
      }
    }
    return null;
  }

  function consentTemplate(which, coding = false) {
    const key =
      which === 'header' && coding
        ? 'codingHeader'
        : which === 'footer' && coding
          ? 'codingFooter'
          : which;
    if (typeof t !== 'function') return CONSENT_FALLBACK[key] || '';
    if (key === 'header')
      return t(
        'Parallel team sends your task, references and selected context to the API destinations below. No agent can read or change project files.',
      );
    if (key === 'codingHeader')
      return t(
        'Parallel coding uses automatic project discovery. It shares filtered tracked relative paths, short project metadata excerpts (root manifests and README), and file snippets with the selected team: {names}. Each project-scope lead and worker independently uses iterative search and read requests inside its current budget scope and can search beyond the initial manifest; search results and opened file snippets are shared with the team. No participant has shell tools and no absolute paths are shared. Workers edit or create safe source and test files in separate isolated Git worktrees; the lead merges the results, and project files stay unchanged until you apply the verified patch.',
      );
    if (key === 'lead') return t('Lead API destination: {name} · {host} · {model}');
    if (key === 'worker') return t('Worker API destination: {name} · {host} · {model}');
    if (key === 'footer') return t('Send this request to every API destination above?');
    if (key === 'codingFooter')
      return t(
        'Send this parallel coding request with automatic project scope to every selected participant?',
      );
    if (key === 'retryBudget')
      return t(
        'Automatic transient-error retries in project coding are attempted up to twice and may make paid model calls. Automatic repairs and manual recoveries may also make paid model calls. All of these calls draw on the same shared budget, and a call already in progress can exceed the remaining allowance.',
      );
    if (key === 'tokenBudgetRetry')
      return t(
        'Under a reported token budget, transient errors still count as agent calls and leave usage unknown. The max reported tokens limit is still enforced.',
      );
    return CONSENT_FALLBACK[key] || '';
  }

  // Unambiguous runner availability is only a fallback after project paths
  // have been inspected and contain no suite signals.
  function detectedSuiteFromTools(tools) {
    const map = tools && typeof tools === 'object' ? tools : {};
    const available = SUITE_KEYS.filter((suite) => map[suite] === true);
    return available.length === 1 ? available[0] : '';
  }

  // Normalize repository-relative paths from the file listing endpoint.
  function normalizeSuitePath(path) {
    if (typeof path !== 'string') return '';
    return path
      .replace(/\\/g, '/')
      .replace(/^(?:\.\/)+/, '')
      .replace(/^\/+/, '');
  }

  // Collect suite signals from manifests and conventional test file names,
  // skipping dependency, build and generated directories.
  function suiteSignalsFromPaths(paths) {
    const found = new Set();
    const list = Array.isArray(paths) ? paths : [];
    for (const raw of list) {
      const normalized = normalizeSuitePath(raw);
      if (!normalized || normalized.endsWith('/')) continue;
      const segments = normalized.split('/').filter(Boolean);
      if (!segments.length) continue;
      const dirs = segments.slice(0, -1).map((part) => part.toLowerCase());
      if (dirs.some((part) => SUITE_IGNORED_DIRS.has(part))) continue;
      const name = segments[segments.length - 1].toLowerCase();
      if (!dirs.length) {
        for (const suite of SUITE_KEYS) {
          if (SUITE_MARKERS[suite].has(name)) found.add(suite);
        }
      }
      if (/\.test\.(?:js|mjs|cjs)$/.test(name)) found.add('node');
      if (dirs.length === 1 && dirs[0] === 'test' && name.endsWith('.js')) found.add('node');
      if (/^(?:test_.+|.+_test)\.py$/.test(name)) found.add('python');
    }
    return found;
  }

  // Decide a suite from paths, distinguishing ambiguous/missing-runner signals
  // from paths that carry no suite information at all.
  function suiteDecisionFromPaths(paths, tools = {}) {
    const found = suiteSignalsFromPaths(paths);
    if (!found.size) return { suite: '', hasSignal: false };
    if (found.size !== 1) return { suite: '', hasSignal: true };
    const suite = [...found][0];
    if (tools && tools[suite] === false) return { suite: '', hasSignal: true };
    return { suite, hasSignal: true };
  }

  // Inspect project manifests and conventional test files, and choose a suite
  // only when exactly one project type is present and its runner is available.
  function parallelCodingSuiteFromPaths(paths, tools = {}) {
    return suiteDecisionFromPaths(paths, tools).suite;
  }

  function fallbackDestination(person, connections) {
    const list = Array.isArray(connections) ? connections : [];
    const connection = list.find((item) => item && item.id === person.connection_id) || null;
    let endpoint = connection?.endpoint || '';
    if (!endpoint && connection && typeof connectionEndpoint === 'function') {
      endpoint = connectionEndpoint(connection.base_url, connection.protocol).endpoint || '';
    }
    if (!endpoint && connection && typeof connection.base_url === 'string')
      endpoint = connection.base_url;
    const revision = Number(connection?.revision);
    return {
      connection,
      connectionId: person.connection_id || '',
      name: connection?.name || '',
      endpoint,
      model: typeof person.model === 'string' ? person.model : '',
      protocol: connection?.protocol || '',
      authMode: connection?.auth_mode || '',
      revision: Number.isFinite(revision) ? revision : null,
      allowEdits: person.allow_edits === true,
    };
  }

  function destinationFor(person, connections) {
    const fallback = fallbackDestination(person, connections);
    const dest =
      typeof apiDestination === 'function' ? apiDestination(person, connections) : fallback;
    return {
      connection: dest?.connection || fallback.connection,
      connectionId: dest?.connectionId || fallback.connectionId,
      name: dest?.name || fallback.name,
      endpoint: dest?.endpoint || fallback.endpoint,
      model: typeof dest?.model === 'string' ? dest.model : fallback.model,
    };
  }

  function endpointHost(endpoint) {
    if (typeof apiEndpointHost === 'function') return apiEndpointHost(endpoint);
    const text = typeof endpoint === 'string' ? endpoint.trim() : '';
    if (!text) return '';
    try {
      return new URL(text).host;
    } catch {
      return '';
    }
  }

  function consentParticipant(role, person, connections) {
    const dest = destinationFor(person, connections);
    const host = endpointHost(dest.endpoint) || endpointHost(dest.connection?.base_url) || '';
    return {
      role,
      profileId: person.id || '',
      name: person.name || person.id || 'Custom API',
      connectionId: dest.connectionId || '',
      connectionName: dest.name || '',
      endpoint: dest.endpoint || '',
      host,
      model: typeof dest.model === 'string' ? dest.model.trim() : '',
    };
  }

  // Every API participant receives the task and selected context, so the
  // confirmation lists all of them even when the lead is a local CLI agent.
  function parallelRepairConsentEntry(repairs, names) {
    const count = parallelRepairLimitValue(repairs) ?? MIN_REPAIRS;
    if (count === 0) {
      const key =
        'Automatic repairs: off (0 rounds). A failed verification stops without additional model calls or changes.';
      return {
        key: typeof t === 'function' ? t(key) : key,
        values: {},
      };
    }
    const key =
      'Automatic repairs: up to {repairs} repair round(s). A failed verification may add model calls to the lead or the team member that changed the failing files ({names}), within the shared budget and original tests.';
    return {
      key: typeof t === 'function' ? t(key) : key,
      values: { repairs: count, names },
    };
  }

  function parallelTeamConsentModel({
    leadProfile = null,
    workerProfiles = [],
    connections = [],
    coding = false,
    repairs = MIN_REPAIRS,
  } = {}) {
    const participants = [];
    if (leadProfile && leadProfile.engine === 'api')
      participants.push(consentParticipant('lead', leadProfile, connections));
    for (const person of Array.isArray(workerProfiles) ? workerProfiles : []) {
      if (person && person.engine === 'api')
        participants.push(consentParticipant('worker', person, connections));
    }
    const workers = Array.isArray(workerProfiles) ? workerProfiles : [];
    const selected = [leadProfile, ...workers].filter(Boolean);
    const repairCount = parallelRepairLimitValue(repairs) ?? MIN_REPAIRS;
    const reasons = {
      contextOnly: !coding,
      coding: !!coding,
      projectScope: !!coding,
      repairs: coding ? repairCount : 0,
    };
    // Ordinary parallel analysis only contacts API participants. Parallel
    // coding always confirms because project relative paths, metadata excerpts
    // and model-selected file contents reach every selected team member,
    // including local CLI agents.
    if (!participants.length && !(coding && selected.length)) {
      return {
        required: false,
        participants: [],
        entries: [],
        reasons,
      };
    }
    const names = selected.map((person) => person.name || person.id || '').filter(Boolean);
    const headerValues = coding ? { names: names.join(', ') || '—' } : {};
    const repairEntry = coding
      ? parallelRepairConsentEntry(repairCount, names.join(', ') || '—')
      : null;
    // Transient-error retries and manual recoveries are separate from the
    // delivery repair budget, but they still spend the same shared allowance.
    const retryEntry = coding ? { key: consentTemplate('retryBudget', true), values: {} } : null;
    const tokenRetryEntry = coding
      ? { key: consentTemplate('tokenBudgetRetry', true), values: {} }
      : null;
    const planReviewEntry =
      coding && planReviewEnabled()
        ? {
            key:
              typeof t === 'function'
                ? t(
                    'Review plan first: the lead reads the project and uses budget to draft assignments. Workers are not called until you approve.',
                  )
                : 'Review plan first: the lead reads the project and uses budget to draft assignments. Workers are not called until you approve.',
            values: {},
          }
        : null;
    const entries = [
      { key: consentTemplate('header', coding), values: headerValues },
      ...participants.map((participant) => ({
        key: consentTemplate(participant.role === 'lead' ? 'lead' : 'worker'),
        values: {
          name: participant.name,
          host: participant.host || '—',
          model: participant.model || '—',
        },
      })),
      ...(repairEntry ? [repairEntry] : []),
      ...(retryEntry ? [retryEntry] : []),
      ...(tokenRetryEntry ? [tokenRetryEntry] : []),
      ...(planReviewEntry ? [planReviewEntry] : []),
      { key: consentTemplate('footer', coding), values: {} },
    ];
    return { required: true, participants, entries, reasons };
  }

  // Pin the connection revision of every API profile involved in the request.
  function parallelTeamConnectionRevisions(profiles, connections) {
    const involved = (Array.isArray(profiles) ? profiles : []).filter(
      (person) => person && person.engine === 'api',
    );
    if (!involved.length) return {};
    if (typeof connectionRevisionsFor === 'function')
      return connectionRevisionsFor(involved, connections);
    const list = Array.isArray(connections) ? connections : [];
    const map = {};
    for (const person of involved) {
      if (!person.connection_id) continue;
      const connection = list.find((item) => item && item.id === person.connection_id);
      const revision = Number(connection?.revision);
      if (connection && Number.isFinite(revision) && revision >= 0)
        map[person.connection_id] = revision;
    }
    return map;
  }

  // --- DOM helpers and state ---------------------------------------------

  function currentProfiles() {
    return typeof catalog !== 'undefined' && catalog && Array.isArray(catalog.profiles)
      ? catalog.profiles
      : [];
  }

  function currentConnections() {
    return typeof apiConnections !== 'undefined' && Array.isArray(apiConnections)
      ? apiConnections
      : [];
  }

  function currentTools() {
    return typeof config !== 'undefined' && config && config.tools ? config.tools : {};
  }

  function findProfile(id) {
    return currentProfiles().find((person) => person && person.id === id) || null;
  }

  function leadPerson() {
    const input = el('lead');
    return findProfile(input?.value || '');
  }

  function composerLocked() {
    const flowInput = el('flow');
    if (flowInput && flowInput.disabled) return true;
    if (typeof busy !== 'undefined' && busy) return true;
    return typeof current !== 'undefined' && typeof active === 'function' && !!active(current);
  }

  function issueText(model) {
    if (!model) return '';
    switch (model.code) {
      case 'suite':
        return t('Parallel team is analysis-only. Turn off Verify to use it.');
      case 'codingSuite':
        return t('Select Verify to run parallel coding.');
      case 'repairsRange':
        return t('Repair limit must be a whole number from 0 to 3.');
      case 'apiReadOnly':
        return t(
          'This API agent is read-only. Enable candidate edits in Agents to use it for verified tasks.',
        );
      case 'workflow':
        return t('Parallel team cannot run with a workflow. Choose Custom team or another mode.');
      case 'peer':
        return t(
          'Parallel team runs workers concurrently without a reviewer. Turn off Agent team.',
        );
      case 'disabledLead':
        return t('Enable matching agents first');
      case 'workerUnavailable':
        return t(
          'Some selected workers are unavailable. Choose 2–8 enabled workers different from the lead.',
        );
      case 'workersDistinct':
        return t('Choose 2–8 distinct workers different from the lead.');
      case 'workersMin':
        return format('Select at least {min} workers for a parallel team.', model.values);
      case 'workersMax':
        return format('Select at most {max} workers for a parallel team.', model.values);
      case 'apiIssue':
        return t(model.message);
      case 'cliMissing':
        return format(
          '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
          model.values,
        );
      default:
        return '';
    }
  }

  function currentIssueModel() {
    return parallelTeamIssueModel({
      leadId: el('lead')?.value || '',
      workerIds: selectedWorkers,
      profiles: currentProfiles(),
      tools: currentTools(),
      connections: currentConnections(),
      suite: el('suite')?.value || '',
      workflowId: el('flow')?.value || '',
      peerReview: !!el('peer')?.checked,
      coding: parallelCoding,
      repairs: el('repairs')?.value ?? DEFAULT_PARALLEL_REPAIRS,
    });
  }

  function profileState(person) {
    let issue = profileIssueCode(person, currentTools(), currentConnections());
    if (!issue && parallelCoding && codingReadOnly(person)) issue = 'api_read_only_verified';
    if (issue === 'api_read_only_verified')
      return {
        ok: false,
        reason: t(
          'This API agent is read-only. Enable candidate edits in Agents to use it for verified tasks.',
        ),
      };
    if (!issue) return { ok: true, reason: '' };
    if (issue === 'cli_missing') {
      return {
        ok: false,
        reason: format(
          '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
          { name: engineLabel(person.engine) },
        ),
      };
    }
    if (issue === 'disabled' || issue === 'missing') return { ok: false, reason: t('Disabled') };
    return { ok: false, reason: t(apiIssueMessage(issue)) };
  }

  function pruneWorkers() {
    const leadId = el('lead')?.value || '';
    const next = parallelNormalizeWorkerIds(selectedWorkers, leadId, currentProfiles());
    const changed =
      next.length !== selectedWorkers.length ||
      next.some((id, index) => id !== selectedWorkers[index]);
    if (changed) selectedWorkers = next;
    return changed;
  }

  function chipMeta(person) {
    const name = String(person.name || person.id || '').toLowerCase();
    const engine = localizedEngineLabel(person.engine);
    const model =
      String(person.model || '').trim() ||
      t(person.engine === 'api' ? 'Model missing' : 'Default model');
    return engine && name !== engine.toLowerCase() ? engine + ' · ' + model : model;
  }

  function renderParallelWorkers() {
    const box = el('parallelWorkers');
    if (!box) return;
    box.replaceChildren();
    const leadId = el('lead')?.value || '';
    const candidates = parallelWorkerCandidates(currentProfiles(), leadId);
    const locked = composerLocked();
    if (!candidates.length) {
      node('div', t('No other enabled agents are available.'), 'parallelEmpty', box);
      return;
    }
    for (const person of candidates) {
      const chosen = selectedWorkers.includes(person.id);
      const state = profileState(person);
      const chip = node('button', '', 'parallelChip', box);
      chip.type = 'button';
      chip.dataset.profileId = person.id;
      chip.setAttribute('aria-pressed', String(chosen));
      chip.disabled = locked || (!chosen && (!state.ok || selectedWorkers.length >= MAX_WORKERS));
      if (!state.ok) chip.classList.add('has-issue');
      chip.title = state.ok ? '' : state.reason;
      const iconBox = node('span', '', 'parallelChipIcon', chip);
      if (
        typeof icon === 'function' &&
        typeof icons !== 'undefined' &&
        icons &&
        icons[person.engine]
      ) {
        iconBox.innerHTML = icon(person.engine, 14);
        iconBox.classList.add(person.engine);
      }
      const text = node('span', '', 'parallelChipText', chip);
      node('strong', person.name || person.id, 'parallelChipName', text);
      node('small', chipMeta(person), 'parallelChipMeta', text);
      const mark = node('span', '', 'parallelChipCheck', chip);
      mark.setAttribute('aria-hidden', 'true');
      mark.textContent = chosen ? '✓' : '';
      chip.addEventListener('click', () => toggleParallelWorker(person.id));
    }
  }

  function renderParallelCount() {
    const count = el('parallelCount');
    if (!count) return;
    count.textContent = format('{count} of {max} selected', {
      count: selectedWorkers.length,
      max: MAX_WORKERS,
    });
    count.classList.toggle(
      'is-ready',
      selectedWorkers.length >= MIN_WORKERS && selectedWorkers.length <= MAX_WORKERS,
    );
  }

  function renderParallelIssue() {
    const box = el('parallelIssue');
    if (!box) return;
    const model = currentIssueModel();
    const text = issueText(model);
    box.hidden = !text;
    box.textContent = text;
    // Choosing fewer than the minimum number of workers is an unfinished
    // selection rather than a failure. Expose the code so the composer can
    // show it as a calm hint instead of a red error.
    box.dataset.code = model?.code || '';
    if (box.classList) box.classList.toggle('is-hint', model?.code === 'workersMin');
  }

  function renderParallelNotice() {
    const box = el('parallelNotice');
    if (!box) return;
    box.replaceChildren();
    const workers = selectedWorkers.map(findProfile).filter(Boolean);
    const model = parallelTeamConsentModel({
      leadProfile: leadPerson(),
      workerProfiles: workers,
      connections: currentConnections(),
      coding: parallelCoding,
    });
    box.hidden = !model.participants.length;
    if (!model.participants.length) return;
    const head = node('div', '', 'parallelNoticeHead', box);
    node('strong', t('API destinations for this parallel team'), '', head);
    const accessLabel = parallelCoding ? t('Automatic project scope') : t('Read-only analysis');
    node('span', accessLabel, 'badge apiAccess ' + (parallelCoding ? 'edit' : 'read'), head);
    for (const participant of model.participants) {
      const row = node('div', '', 'parallelDest ' + participant.role, box);
      row.title = participant.endpoint || '';
      node('span', participant.role === 'lead' ? t('Lead') : t('Worker'), 'parallelDestRole', row);
      const body = node('span', '', 'parallelDestText', row);
      node('strong', participant.name, '', body);
      node(
        'span',
        [participant.connectionName, participant.host || '—', participant.model || '—']
          .filter(Boolean)
          .join(' · '),
        'parallelDestMeta',
        body,
      );
    }
  }

  function ensurePlanReviewControl() {
    if (planReviewControl) return planReviewControl;
    if (typeof document === 'undefined' || typeof document.createElement !== 'function') return null;
    const wrap = document.createElement('div');
    wrap.id = 'planReviewControl';
    wrap.className = 'planReviewControl';
    wrap.hidden = true;
    const label = document.createElement('label');
    label.className = 'planReviewToggle';
    wrap.append(label);
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.id = 'planReviewEnabled';
    label.append(input);
    const track = document.createElement('span');
    track.className = 'planReviewSwitch';
    track.setAttribute('aria-hidden', 'true');
    label.append(track);
    const copy = document.createElement('span');
    copy.className = 'planReviewCopy';
    label.append(copy);
    const title = document.createElement('strong');
    title.className = 'planReviewTitle';
    copy.append(title);
    const desc = document.createElement('small');
    desc.className = 'planReviewDesc';
    copy.append(desc);

    // Extend the review toggle with a compact verification mode selector.
    // Targets and the regression case are proposed by the lead in the plan
    // card, so no manual target selection is required here.
    const modeWrap = document.createElement('div');
    modeWrap.className = 'planVerificationModeWrap';
    modeWrap.hidden = true;
    const modeLabel = document.createElement('label');
    modeLabel.className = 'planVerificationModeLabel';
    modeLabel.setAttribute('for', 'planVerificationMode');
    modeLabel.textContent = typeof t === 'function' ? t('Verification mode') : 'Verification mode';
    modeWrap.append(modeLabel);
    const modeSelect = document.createElement('select');
    modeSelect.id = 'planVerificationMode';
    modeSelect.className = 'planVerificationMode';
    modeWrap.append(modeSelect);
    wrap.append(modeWrap);
    const modeHint = document.createElement('small');
    modeHint.className = 'planVerificationModeHint';
    modeHint.hidden = true;
    modeWrap.append(modeHint);

    input.addEventListener('change', () => {
      if (input.disabled || composerLocked()) {
        input.checked = planReviewEnabled();
        return;
      }
      writePlanReviewEnabled(!!input.checked);
      refreshParallelComposer();
      if (typeof refreshSendButton === 'function') refreshSendButton();
      if (typeof checkNotice === 'function') checkNotice();
      else if (typeof renderPlan === 'function') renderPlan();
    });
    modeSelect.addEventListener('change', () => {
      if (modeSelect.disabled || composerLocked()) {
        syncPlanReviewControl();
        return;
      }
      writeVerificationMode(modeSelect.value, el('suite')?.value || '');
      refreshParallelComposer();
      if (typeof refreshSendButton === 'function') refreshSendButton();
      if (typeof checkNotice === 'function') checkNotice();
      else if (typeof renderPlan === 'function') renderPlan();
    });
    planReviewControl = { wrap, input, title, desc };
    verificationModeControl = { wrap: modeWrap, select: modeSelect, hint: modeHint };
    return planReviewControl;
  }

  function placePlanReviewControl(control) {
    if (!control || !control.wrap) return;
    const wrap = control.wrap;
    if (wrap.parentNode) return;
    const builder = el('parallelBuilder');
    if (!builder) return;
    const workersHead =
      typeof builder.querySelector === 'function' ? builder.querySelector('.parallelWorkersHead') : null;
    if (workersHead && typeof builder.insertBefore === 'function')
      builder.insertBefore(wrap, workersHead);
    else builder.append(wrap);
  }

  function syncPlanReviewControl() {
    const control = ensurePlanReviewControl();
    if (!control) return;
    const coding = parallelActive && parallelCoding;
    if (!coding) {
      control.wrap.hidden = true;
      if (verificationModeControl) verificationModeControl.wrap.hidden = true;
      return;
    }
    placePlanReviewControl(control);
    const enabled = planReviewEnabled();
    const locked = composerLocked();
    const suite = el('suite')?.value || '';
    control.wrap.hidden = false;
    control.wrap.dataset.enabled = enabled ? 'true' : 'false';
    control.input.checked = enabled;
    control.input.disabled = locked;
    control.title.textContent = t('Review plan first');
    const mode = verificationModeFor(suite);
    const modeOptions = verificationOptionsFor(suite);
    const showMode = enabled && modeOptions.length > 1 && !locked;
    const modeBlock =
      verificationModeControl ||
      (typeof document !== 'undefined' && typeof document.createElement === 'function'
        ? (() => {
            const wrap = document.createElement('div');
            wrap.className = 'planVerificationModeWrap';
            const label = document.createElement('label');
            label.className = 'planVerificationModeLabel';
            label.textContent = t('Verification mode');
            const select = document.createElement('select');
            select.id = 'planVerificationMode';
            select.className = 'planVerificationMode';
            const hint = document.createElement('small');
            hint.className = 'planVerificationModeHint';
            wrap.append(label, select, hint);
            verificationModeControl = { wrap, select, hint };
            return verificationModeControl;
          })()
        : null);
    if (modeBlock) {
      const { wrap, select, hint } = modeBlock;
      if (wrap.parentNode !== control.wrap) control.wrap.append(wrap);
      wrap.hidden = !showMode && !(enabled && suite === 'python');
      if (suite === 'python' && enabled) {
        select.replaceChildren();
        select.disabled = true;
        hint.hidden = false;
        hint.textContent = t('Targeted and regression modes are available for Node.js and Cargo.');
      } else if (showMode) {
        const optionNodes = modeOptions.map((item) => {
          const optionNode = document.createElement('option');
          optionNode.value = item.value;
          const label = t(item.labelKey);
          optionNode.textContent = label;
          return optionNode;
        });
        select.replaceChildren(...optionNodes);
        select.value = mode;
        select.disabled = locked;
        hint.hidden = true;
        hint.textContent = '';
      }
    }
    let description = enabled
      ? t(
          'The lead reads the project and uses budget to draft assignments. Other members are not called until you approve.',
        )
      : t(
          'Off: the team starts in one step. Turn on to review the split before workers are called.',
        );
    if (enabled && mode === 'targeted')
      description +=
        ' ' +
        t(
          'The lead proposes exact test targets. Only selected tests and protected originals run after approval.',
        );
    else if (enabled && mode === 'regression')
      description +=
        ' ' +
        t(
          'The lead proposes one regression case. The same test runs on the original commit and the candidate.',
        );
    control.desc.textContent = description;
  }

  function syncParallelTeam() {
    if (uiSyncing) return;
    uiSyncing = true;
    try {
      const modeButton = el('teamModeParallel');
      const codingButton = el('teamModeParallelCoding');
      const panel = el('parallelBuilder');
      const peerInput = el('peer');
      const flowInput = el('flow');
      if (!modeButton && !codingButton && !panel) return;
      if (parallelActive) {
        // Workflow and sequential peer review supersede both parallel modes.
        if ((flowInput && flowInput.value) || (peerInput && peerInput.checked)) {
          parallelActive = false;
          parallelCoding = false;
        }
      }
      if (modeButton)
        modeButton.setAttribute('aria-pressed', String(parallelActive && !parallelCoding));
      if (codingButton)
        codingButton.setAttribute('aria-pressed', String(parallelActive && parallelCoding));
      pruneWorkers();
      const composer = el('composer');
      if (composer) {
        composer.classList.toggle('parallel-active', parallelActive);
        composer.classList.toggle('parallel-coding-active', parallelActive && parallelCoding);
      }
      if (panel) panel.hidden = !parallelActive;
      const analysisPipeline = el('parallelPipeline');
      if (analysisPipeline) analysisPipeline.hidden = parallelCoding;
      const codingPipeline = el('parallelCodingPipeline');
      if (codingPipeline) codingPipeline.hidden = !parallelCoding;
      const analysisNote = el('parallelAnalysisNote');
      if (analysisNote) analysisNote.hidden = parallelCoding;
      const codingNote = el('parallelCodingNote');
      if (codingNote) codingNote.hidden = !parallelCoding;
      const disclosureLabel = el('parallelDisclosureLabel');
      if (disclosureLabel) {
        // Reuse existing translated labels for the native details summary.
        const key = parallelCoding ? 'Parallel coding' : 'Read-only analysis';
        disclosureLabel.dataset.t = key;
        disclosureLabel.textContent = t(key);
      }
      const scopeNotice = el('parallelScopeNotice');
      if (scopeNotice) scopeNotice.hidden = !parallelCoding;
      const budgetBox = el('parallelBudget');
      if (budgetBox) budgetBox.hidden = !(parallelActive && parallelCoding);
      syncPlanReviewControl();
      if (!parallelActive) {
        const issueBox = el('parallelIssue');
        if (issueBox) {
          issueBox.hidden = true;
          issueBox.textContent = '';
          issueBox.dataset.code = '';
          if (issueBox.classList) issueBox.classList.remove('is-hint');
        }
        const noticeBox = el('parallelNotice');
        if (noticeBox) noticeBox.replaceChildren();
        if (typeof syncPlanReviewSendButton === 'function') syncPlanReviewSendButton();
        return;
      }
      if (parallelActive && parallelCoding) captureParallelRepairs();
      if (parallelCoding) {
        // Parallel coding always uses an isolated worktree. Its repair limit
        // stays user-selectable within the shared 0-3 range.
        const isolate = el('isolate');
        if (isolate) isolate.checked = true;
      }
      renderParallelWorkers();
      renderParallelCount();
      renderParallelIssue();
      renderParallelNotice();
      if (parallelCoding) {
        // Keep the shared budget editor aligned with the canonical preflight
        // fields and locked only while the composer cannot be edited.
        if (typeof syncParallelBudget === 'function')
          syncParallelBudget({ locked: composerLocked() });
        autoSelectParallelSuite();
      }
      if (typeof syncPlanReviewSendButton === 'function') syncPlanReviewSendButton();
    } finally {
      uiSyncing = false;
    }
  }

  function refreshParallelComposer() {
    if (typeof preferences === 'function') preferences();
    syncParallelTeam();
  }

  function toggleParallelWorker(id) {
    if (!parallelActive || composerLocked()) return;
    const person = findProfile(id);
    const leadId = el('lead')?.value || '';
    if (!person || person.enabled === false || person.id === leadId) return;
    if (selectedWorkers.includes(id)) {
      selectedWorkers = selectedWorkers.filter((workerId) => workerId !== id);
    } else {
      if (selectedWorkers.length >= MAX_WORKERS) return;
      selectedWorkers = [...selectedWorkers, id];
    }
    if (typeof noteTeamManual === 'function') noteTeamManual();
    refreshParallelComposer();
  }

  function enterParallelTeam(coding = false) {
    const flowInput = el('flow');
    const peerInput = el('peer');
    const leadInput = el('lead');
    if (!leadInput || !leadInput.value) return false;
    if (flowInput && (flowInput.disabled || flowInput.value)) return false;
    if (peerInput && peerInput.checked) {
      peerInput.checked = false;
      if (typeof Event === 'function')
        peerInput.dispatchEvent(new Event('change', { bubbles: true }));
      else peerInput.dispatchEvent({ type: 'change', bubbles: true });
    }
    const wasCoding = parallelActive && parallelCoding;
    if (wasCoding) captureParallelRepairs();
    parallelActive = true;
    parallelCoding = coding === true;
    if (parallelCoding && !wasCoding) {
      // Entering parallel coding starts from its own remembered repair limit,
      // which defaults to zero for the legacy workflow.
      const repairs = el('repairs');
      if (repairs) repairs.value = parallelRepairs;
    }
    if (typeof noteTeamManual === 'function') noteTeamManual();
    return true;
  }

  function chooseParallelTeamMode() {
    const button = el('teamModeParallel');
    if (button && button.disabled) return;
    if (composerLocked()) return;
    if (parallelActive && !parallelCoding) return;
    if (!enterParallelTeam(false)) return;
    refreshParallelComposer();
  }

  function currentWorkspace() {
    return typeof config !== 'undefined' && config ? config.workspace || '' : '';
  }

  function applyAutoSuite(suite, workspace = currentWorkspace()) {
    const input = el('suite');
    if (!input || input.value || !suite) return false;
    input.value = suite;
    autoSuite = { workspace, suite };
    if (typeof checkNotice === 'function') checkNotice();
    refreshParallelComposer();
    if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
    return true;
  }

  // Use path signals first; only fall back to unambiguous runner availability
  // when the project contains no suite signals at all.
  function applySuiteFromPaths(paths, tools, workspace) {
    const decision = suiteDecisionFromPaths(paths, tools);
    if (decision.hasSignal)
      return decision.suite ? applyAutoSuite(decision.suite, workspace) : false;
    const fallback = detectedSuiteFromTools(tools);
    return fallback ? applyAutoSuite(fallback, workspace) : false;
  }

  // Auto-select the verification suite for parallel coding only when project
  // inspection is unambiguous. The user can still change or turn it off.
  function autoSelectParallelSuite(force = false) {
    if (!parallelCoding) return false;
    const input = el('suite');
    if (!input) return false;
    const workspace = currentWorkspace();
    if (!input.value && autoSuite && !manualSuite) {
      // The value was changed outside the change listener, so treat it as a
      // deliberate user override rather than refilling the field.
      manualSuite = true;
      return false;
    }
    if (input.value) {
      const isAuto = autoSuite && autoSuite.suite === input.value && !manualSuite;
      if (!isAuto || autoSuite.workspace === workspace) return false;
      // The automatic choice came from a previous workspace; detect again.
      input.value = '';
      autoSuite = null;
    } else if (manualSuite) {
      return false;
    }
    const tools = currentTools();
    if (!workspace || typeof api !== 'function')
      return applyAutoSuite(detectedSuiteFromTools(tools), workspace);
    if (suiteLookup.workspace === workspace && suiteLookup.status === 'ready')
      return applySuiteFromPaths(suiteLookup.paths, tools, workspace);
    if (suiteLookup.workspace === workspace && suiteLookup.status === 'loading') return false;
    if (!force && suiteLookup.workspace === workspace && suiteLookup.status === 'error')
      return false;
    const ticket = ++suiteLookupTicket;
    suiteLookup = { workspace, status: 'loading', paths: [], ticket };
    Promise.resolve(api('sessions/current/files?project=' + encodeURIComponent(workspace)))
      .then((rows) => {
        if (suiteLookup.ticket !== ticket || suiteLookup.workspace !== workspace) return;
        const paths = (Array.isArray(rows) ? rows : [])
          .map((row) => (row && typeof row.path === 'string' ? row.path : ''))
          .filter(Boolean);
        suiteLookup = { workspace, status: 'ready', paths, ticket };
        if (!parallelCoding || currentWorkspace() !== workspace) return;
        applySuiteFromPaths(paths, currentTools(), workspace);
      })
      .catch(() => {
        if (suiteLookup.ticket === ticket && suiteLookup.workspace === workspace)
          suiteLookup = { workspace, status: 'error', paths: [], ticket };
      });
    return false;
  }

  function chooseParallelCodingMode() {
    const button = el('teamModeParallelCoding');
    if (button && button.disabled) return;
    if (composerLocked()) return;
    if (parallelActive && parallelCoding) return;
    if (!enterParallelTeam(true)) return;
    autoSelectParallelSuite(true);
    refreshParallelComposer();
  }

  // External mode changes call this before their own refresh.
  function deactivateParallelTeam() {
    captureParallelRepairs();
    parallelActive = false;
    parallelCoding = false;
  }

  function resetParallelTeam() {
    parallelActive = false;
    parallelCoding = false;
    selectedWorkers = [];
    parallelRepairs = DEFAULT_PARALLEL_REPAIRS;
    autoSuite = null;
    manualSuite = false;
    // Fresh tasks and unseeded sessions return to the default one-step flow.
    planReviewState().enabled = false;
    writeVerificationMode('legacy', '');
  }

  function restoreParallelTeamDraft(draft) {
    const leadId = el('lead')?.value || '';
    selectedWorkers = parallelNormalizeWorkerIds(draft?.parallelWorkers, leadId, currentProfiles());
    parallelActive = draft?.parallel === true && !el('flow')?.value;
    parallelCoding = parallelActive && draft?.parallelCoding === true;
    if (parallelCoding) {
      // Draft and history restores keep the saved setting; legacy records
      // without a repair value fall back to zero.
      parallelRepairs = normalizeParallelRepairs(draft?.repairs);
      const repairs = el('repairs');
      if (repairs) repairs.value = parallelRepairs;
    }
    if (parallelActive) {
      const peerInput = el('peer');
      if (peerInput && peerInput.checked) peerInput.checked = false;
    }
    return parallelActive;
  }

  function isParallelTeamActive() {
    return parallelActive;
  }

  function isParallelCodingActive() {
    return parallelActive && parallelCoding;
  }

  function parallelTeamWorkers() {
    return selectedWorkers.slice();
  }

  function parallelTeamIssue() {
    if (!parallelActive) return '';
    return issueText(currentIssueModel());
  }

  function parallelTeamSummary() {
    if (!parallelActive) return '';
    const lead = leadPerson()?.name || t('Lead');
    if (!selectedWorkers.length) {
      // With no workers chosen yet, tell the user what to pick instead of
      // describing a run with zero participants.
      return parallelCoding
        ? format(
            'Parallel coding: {lead} searches and reads project files and splits the task; choose 2–8 workers to edit or create safe files in separate worktrees, then {lead} merges and resolves conflicts.',
            { lead },
          )
        : format(
            'Parallel team: {lead} splits the task; choose 2–8 workers to run concurrently, then {lead} synthesizes.',
            { lead },
          );
    }
    if (parallelCoding) {
      return format(
        'Parallel coding: {lead} searches and reads project files, splits the task, {count} workers search, read and edit or create safe files in separate worktrees, then {lead} merges and resolves conflicts.',
        { lead, count: selectedWorkers.length },
      );
    }
    return format(
      'Parallel team: {lead} splits the task, {count} workers run concurrently, then {lead} synthesizes.',
      { lead, count: selectedWorkers.length },
    );
  }

  function parallelTeamTone() {
    return currentIssueModel() ? 'error' : 'normal';
  }

  function parallelTeamDraftState() {
    return {
      active: parallelActive,
      coding: parallelActive && parallelCoding,
      workers: selectedWorkers.slice(),
      repairs: parallelActive && parallelCoding ? captureParallelRepairs() : parallelRepairs,
    };
  }

  function initParallelTeam() {
    const modeButton = el('teamModeParallel');
    if (modeButton && !modeButton.dataset.parallelBound) {
      modeButton.dataset.parallelBound = 'true';
      modeButton.addEventListener('click', chooseParallelTeamMode);
    }
    const codingButton = el('teamModeParallelCoding');
    if (codingButton && !codingButton.dataset.parallelBound) {
      codingButton.dataset.parallelBound = 'true';
      codingButton.addEventListener('click', chooseParallelCodingMode);
    }
    const suiteInput = el('suite');
    if (suiteInput && !suiteInput.dataset.parallelBound) {
      suiteInput.dataset.parallelBound = 'true';
      suiteInput.addEventListener('change', () => {
        // Any explicit user selection, including clearing, is preserved.
        manualSuite = true;
        autoSuite = null;
        if (!parallelActive) return;
        // Refresh the issue, team summary and hero paragraph in both
        // directions without resetting workers, suite or approved files.
        syncParallelTeam();
        if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
        if (typeof preferences === 'function') preferences();
      });
    }
    const repairsInput = el('repairs');
    if (repairsInput && !repairsInput.dataset.parallelRepairBound) {
      repairsInput.dataset.parallelRepairBound = 'true';
      const remember = () => {
        if (parallelActive && parallelCoding) rememberParallelRepairs(repairsInput.value);
      };
      repairsInput.addEventListener('change', remember);
      repairsInput.addEventListener('input', remember);
    }
    syncParallelTeam();
  }

  const exported = {
    MIN_WORKERS,
    MAX_WORKERS,
    MIN_REPAIRS,
    MAX_REPAIRS,
    DEFAULT_PARALLEL_REPAIRS,
    parallelRepairLimitValue,
    normalizeParallelRepairs,
    rememberParallelRepairs,
    parallelWorkerCandidates,
    parallelNormalizeWorkerIds,
    detectedSuiteFromTools,
    parallelCodingSuiteFromPaths,
    autoSelectParallelSuite,
    verificationModeFor,
    writeVerificationMode,
    parallelTeamIssueModel,
    parallelTeamConsentModel,
    parallelTeamConnectionRevisions,
    fallbackApiProfileIssue,
    isParallelTeamActive,
    isParallelCodingActive,
    parallelTeamWorkers,
    parallelTeamIssue,
    parallelTeamSummary,
    parallelTeamTone,
    parallelTeamDraftState,
    syncParallelTeam,
    chooseParallelTeamMode,
    chooseParallelCodingMode,
    deactivateParallelTeam,
    resetParallelTeam,
    restoreParallelTeamDraft,
    toggleParallelWorker,
  };

  Object.assign(globalThis, exported);
  globalThis.ParallelTeam = exported;
  if (typeof module !== 'undefined') module.exports = exported;

  if (typeof document === 'undefined') return;
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initParallelTeam, { once: true });
  } else {
    queueMicrotask(initParallelTeam);
  }
})();
