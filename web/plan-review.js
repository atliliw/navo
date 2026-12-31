// Plan review UI (P0-01/P0-02) and plan evidence view (P1-01).
//
// The lead drafts assignments before any worker is called. This module owns:
// - the shared plan-review toggle state used by drafts and parallel-team.js;
// - the chat plan card with editable tasks/acceptance criteria, revision-safe
//   save, reset, cancel, idempotent approve and a live budget/deadline footer;
// - read-only status, recovery after refresh and per-assignment evidence that
//   never treats a passing global check as proof of every assignment.
//
// Pure helpers are exported for Node tests. DOM work is created dynamically so
// the workbench markup and app.js stay unchanged.
(function () {
  'use strict';

  const STATUS_KEYS = {
    planning: 'Planning assignments',
    awaiting_review: 'Plan awaiting review',
    starting: 'Starting approved plan',
    running: 'Running approved plan',
    approved: 'Plan approved',
    expired: 'Plan expired',
    invalidated: 'Plan invalidated',
    cancelled: 'Plan cancelled',
    failed: 'Plan failed',
  };
  const REASON_KEYS = {
    commit_changed: 'The project commit changed. Generate a new plan before running.',
    team_changed: 'The team or permissions changed. Generate a new plan before running.',
    connection_changed: 'A connection configuration changed. Generate a new plan before running.',
    budget_exhausted: 'The plan budget is exhausted.',
    budget_invalid: 'The plan budget is no longer valid.',
    deadline: 'The plan deadline passed.',
    expired: 'The plan expired before it was approved.',
    cancelled: 'The plan was cancelled.',
    invalidated: 'The plan is no longer valid.',
  };
  const PROFILE_NAMES = { claude: 'Claude Code', codex: 'Codex', api: 'Custom API' };
  const TERMINAL_STATUSES = new Set([
    'approved',
    'expired',
    'invalidated',
    'cancelled',
  ]);
  const HAS_DOM = typeof document !== 'undefined';
  const entries = new Map();
  let fallbackKeyCounter = 0;
  let timerHandle = null;

  function translate(key) {
    if (typeof t === 'function') {
      try {
        const value = t(key);
        if (typeof value === 'string' && value) return value;
      } catch {
        // Fall back to the English source key.
      }
    }
    return key;
  }

  function formatLabel(key, values = {}) {
    if (typeof format === 'function') {
      try {
        return format(key, values);
      } catch {
        // Fall back to the local placeholder replacement below.
      }
    }
    return translate(key).replace(/\{(\w+)\}/g, (match, name) =>
      Object.hasOwn(values, name) ? String(values[name]) : match,
    );
  }

  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function clean(value) {
    return text(value).trim();
  }

  function lower(value) {
    return clean(value).toLowerCase();
  }

  // --- Verification helpers ----------------------------------------------
  // The standalone plan card works with or without verification.js loaded
  // (limited Node test sandboxes load this file alone), so small fallbacks
  // keep the spec editor functional while the full module owns API models.
  function verificationLibrary() {
    if (
      typeof globalThis !== 'undefined' &&
      globalThis.Verification &&
      typeof globalThis.Verification.normalizeSpec === 'function'
    )
      return globalThis.Verification;
    if (typeof module !== 'undefined' && typeof require === 'function') {
      try {
        return require('./verification.js');
      } catch {
        return null;
      }
    }
    return null;
  }

  function fallbackNormalizeVerification(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const scope = lower(raw.scope) === 'suite' ? 'suite' : 'targeted';
    const targets = Array.isArray(raw.targets)
      ? raw.targets.map((item) => clean(item)).filter(Boolean)
      : [];
    const regressionRaw =
      raw.regression && typeof raw.regression === 'object' ? raw.regression : null;
    const regression = regressionRaw
      ? {
          case_id: clean(regressionRaw.case_id),
          worker_id: clean(regressionRaw.worker_id),
          expected: text(regressionRaw.expected),
          path: clean(regressionRaw.path),
          name: clean(regressionRaw.name),
          new_file: regressionRaw.new_file === true,
        }
      : null;
    return { scope, targets, regression, reason: text(raw.reason) };
  }

  function normalizeVerification(raw) {
    const lib = verificationLibrary();
    if (lib) return lib.normalizeSpec(raw);
    return fallbackNormalizeVerification(raw);
  }

  function cloneVerification(raw) {
    const spec = normalizeVerification(raw);
    if (!spec) return null;
    // Only the agreed API fields are persisted or sent; internal hints such as
    // a detected suite stay local to the view.
    return {
      scope: spec.scope,
      targets: spec.targets.slice(),
      regression: spec.regression ? { ...spec.regression } : null,
      reason: spec.reason,
    };
  }

  function verificationEqual(left, right) {
    const lib = verificationLibrary();
    if (lib && typeof lib.specEqual === 'function') return lib.specEqual(left, right);
    return JSON.stringify(cloneVerification(left)) === JSON.stringify(cloneVerification(right));
  }

  function verificationPatchSpec(raw) {
    const spec = cloneVerification(raw);
    if (!spec) return null;
    if (spec.regression && spec.regression.path && !spec.targets.includes(spec.regression.path))
      spec.targets = [...spec.targets, spec.regression.path];
    return spec;
  }

  function verificationSuite(plan, record) {
    const candidates = [
      record?.delivery?.suite,
      plan?.suite,
      plan?.runner,
      plan?.verification?.suite,
    ];
    for (const value of candidates) {
      const suite = lower(value);
      if (suite === 'node' || suite === 'cargo' || suite === 'python') return suite;
    }
    const spec = plan?.verification;
    if (spec?.regression) return 'node';
    if (Array.isArray(spec?.targets) && spec.targets.some((target) => clean(target).includes(':')))
      return 'cargo';
    return spec ? 'node' : '';
  }

  const FALLBACK_COMMANDS = {
    node: 'node --test --test-reporter=tap',
    cargo: 'cargo test --workspace --color never',
    python: 'python -m unittest discover -v',
  };

  function fallbackNodeTargets(spec) {
    const targets = [];
    for (const raw of spec?.targets || []) {
      const target = clean(raw);
      if (target && !targets.includes(target)) targets.push(target);
    }
    const regressionPath = clean(spec?.regression?.path);
    if (regressionPath && !targets.includes(regressionPath)) targets.push(regressionPath);
    return targets;
  }

  function fallbackVerificationCommands(spec, suite) {
    if (!spec) return [];
    if (spec.scope === 'suite') return [FALLBACK_COMMANDS[suite] || FALLBACK_COMMANDS.node];
    const runner = suite || (spec.regression ? 'node' : '');
    if (runner === 'cargo') {
      return (spec.targets || [])
        .map((target) => {
          const index = String(target).indexOf(':');
          if (index <= 0) return '';
          const packageName = String(target).slice(0, index).trim();
          const testName = String(target).slice(index + 1).trim();
          return packageName && testName
            ? 'cargo test --locked -p ' + packageName + ' --test ' + testName + ' --color never'
            : '';
        })
        .filter(Boolean);
    }
    if (runner === 'python') return [FALLBACK_COMMANDS.python];
    const targets = fallbackNodeTargets(spec);
    if (!targets.length) return [];
    return [FALLBACK_COMMANDS.node + ' ' + targets.join(' ')];
  }

  function verificationCommandsFor(spec, suite) {
    const lib = verificationLibrary();
    if (lib && typeof lib.verificationCommands === 'function')
      return lib.verificationCommands(spec, suite);
    return fallbackVerificationCommands(spec, suite);
  }

  function verificationEstimateFor(spec, suite, repairs) {
    const lib = verificationLibrary();
    if (lib && typeof lib.verificationRunEstimate === 'function')
      return lib.verificationRunEstimate(spec, suite, repairs);
    const isSuite = spec?.scope === 'suite';
    const commands = fallbackVerificationCommands(spec, suite).length;
    const regression = !isSuite && spec?.regression ? 2 : 0;
    const protectedReplay = 1;
    const base = isSuite ? 1 : commands + regression;
    const limit = Math.max(0, Math.min(3, Math.trunc(Number(repairs) || 0)));
    const perRepair = base > 0 ? base + protectedReplay : 0;
    return {
      targetCommands: commands,
      regressionRuns: regression,
      protectedReplay,
      optionalReplay: protectedReplay,
      baseRuns: base,
      maxRuns: base > 0 ? base + protectedReplay + limit * perRepair : 0,
      repairs: limit,
      mayCompileDependencies: suite === 'cargo',
      missingTargets: !isSuite && base === 0,
    };
  }

  function finiteNumber(value) {
    if (value === undefined || value === null || value === '' || typeof value === 'boolean')
      return null;
    const number = Number(value);
    return Number.isFinite(number) ? number : null;
  }

  function positiveLimit(value) {
    const number = finiteNumber(value);
    return number !== null && number > 0 ? number : null;
  }

  // --- Shared toggle state ------------------------------------------------

  function sharedState() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (!root) return { enabled: false };
    if (!root.__navoPlanReviewState || typeof root.__navoPlanReviewState !== 'object') {
      root.__navoPlanReviewState = { enabled: false };
    }
    return root.__navoPlanReviewState;
  }

  function isPlanReviewEnabled() {
    return sharedState().enabled === true;
  }

  function setPlanReviewEnabled(value) {
    sharedState().enabled = value === true;
    syncPlanReviewUi();
    return sharedState().enabled;
  }

  // The create request flag is only active for automatic project parallel
  // coding through the composer toggle. Other modes never send review_plan.
  function planReviewCreateRequested() {
    if (!isPlanReviewEnabled()) return false;
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    const coding =
      typeof isParallelCodingActive === 'function'
        ? isParallelCodingActive()
        : root && typeof root.isParallelCodingActive === 'function'
          ? root.isParallelCodingActive()
          : false;
    if (coding !== true) return false;
    const team =
      typeof isParallelTeamActive === 'function'
        ? isParallelTeamActive()
        : root && typeof root.isParallelTeamActive === 'function'
          ? root.isParallelTeamActive()
          : true;
    if (team !== true) return false;
    return true;
  }

  // --- Pure plan helpers --------------------------------------------------

  function cloneAssignments(list) {
    return (Array.isArray(list) ? list : []).map((item) => ({
      agent_id: clean(item?.agent_id),
      task: typeof item?.task === 'string' ? item.task : text(item?.task),
      acceptance: typeof item?.acceptance === 'string' ? item.acceptance : text(item?.acceptance),
    }));
  }

  function normalizeAssignments(raw) {
    return cloneAssignments(
      (Array.isArray(raw) ? raw : []).filter((item) => item && typeof item === 'object'),
    );
  }

  function assignmentsEqual(left, right) {
    const a = cloneAssignments(left);
    const b = cloneAssignments(right);
    if (a.length !== b.length) return false;
    for (let index = 0; index < a.length; index += 1) {
      if (a[index].agent_id !== b[index].agent_id) return false;
      if (a[index].task !== b[index].task) return false;
      if (a[index].acceptance !== b[index].acceptance) return false;
    }
    return true;
  }

  function syncPlanDirty(state) {
    state.dirty =
      !assignmentsEqual(state.assignments, state.savedAssignments) ||
      !verificationEqual(state.verificationDraft, state.savedVerification);
    return state.dirty;
  }

  function normalizePlan(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const revision = finiteNumber(raw.revision);
    const deadline = finiteNumber(raw.deadline_ms);
    return {
      session_id: typeof raw.session_id === 'string' ? raw.session_id : '',
      status: lower(raw.status),
      revision: revision !== null ? Math.trunc(revision) : 0,
      assignments: normalizeAssignments(raw.assignments),
      execution_id: typeof raw.execution_id === 'string' ? raw.execution_id : '',
      deadline_ms: deadline !== null && deadline > 0 ? deadline : null,
      budget: raw.budget && typeof raw.budget === 'object' ? raw.budget : null,
      reason: typeof raw.reason === 'string' ? raw.reason : '',
      attribution: raw.attribution && typeof raw.attribution === 'object' ? raw.attribution : null,
      contributors: raw.contributors && typeof raw.contributors === 'object' ? raw.contributors : null,
      worker_files:
        raw.worker_files && typeof raw.worker_files === 'object' ? raw.worker_files : null,
      checks: Array.isArray(raw.checks) ? raw.checks : null,
      repairs: Array.isArray(raw.repairs) ? raw.repairs : null,
      verification: normalizeVerification(raw.verification),
    };
  }

  function planDraftIssue(assignments) {
    const list = Array.isArray(assignments) ? assignments : [];
    if (!list.length) return 'The plan has no assignments.';
    const seen = new Set();
    for (const item of list) {
      const agent = clean(item?.agent_id);
      if (!agent) return 'An assignment is missing its member.';
      if (seen.has(agent)) return 'Each member can have only one assignment.';
      seen.add(agent);
      if (!text(item?.task).trim()) return 'Each assignment needs a task.';
    }
    return '';
  }

  function planStatusLabel(status) {
    const key = STATUS_KEYS[lower(status)];
    return key ? translate(key) : clean(status);
  }

  function planReasonText(reason) {
    const raw = clean(reason);
    if (!raw) return '';
    const key = REASON_KEYS[lower(raw)];
    return key ? translate(key) : raw;
  }

  function formatPlanCountdown(ms) {
    const value = finiteNumber(ms);
    if (value === null) return '';
    const total = Math.max(0, Math.floor(value / 1000));
    const hours = Math.floor(total / 3600);
    const minutes = Math.floor((total % 3600) / 60);
    const seconds = total % 60;
    const pad = (number) => String(number).padStart(2, '0');
    if (hours > 0) return hours + ':' + pad(minutes) + ':' + pad(seconds);
    return minutes + ':' + pad(seconds);
  }

  function metricNumber(value) {
    const number = finiteNumber(value);
    return number !== null && number >= 0 ? number : 0;
  }

  function planBudgetView(plan, now = Date.now()) {
    const budget = plan?.budget && typeof plan.budget === 'object' ? plan.budget : null;
    const limits = budget?.limits && typeof budget.limits === 'object' ? budget.limits : {};
    const calls = metricNumber(budget?.calls);
    const reportedTokens = metricNumber(budget?.reported_tokens);
    const elapsedMs = metricNumber(budget?.elapsed_ms);
    const missingUsage =
      typeof budget?.missing_usage === 'number'
        ? Math.max(0, Math.trunc(budget.missing_usage))
        : budget?.missing_usage === true
          ? 1
          : 0;
    const maxSeconds = positiveLimit(limits.max_seconds);
    const maxCalls = positiveLimit(limits.max_agent_calls);
    const maxTokens = positiveLimit(limits.max_reported_tokens);
    const deadlineMs = positiveLimit(plan?.deadline_ms);
    const tokensKnown = missingUsage === 0;
    let secondsLeftMs = null;
    if (deadlineMs !== null) secondsLeftMs = Math.max(0, deadlineMs - now);
    else if (maxSeconds !== null) secondsLeftMs = Math.max(0, maxSeconds * 1000 - elapsedMs);
    const expired = deadlineMs !== null && deadlineMs <= now;
    const tokensUnknown = missingUsage > 0;
    return {
      known: !!budget,
      calls,
      reportedTokens,
      elapsedMs,
      missingUsage,
      tokensKnown,
      tokensUnknown,
      maxSeconds,
      maxCalls,
      maxTokens,
      deadlineMs,
      hasDeadline: deadlineMs !== null,
      secondsLeftMs,
      countdown: secondsLeftMs === null ? '' : formatPlanCountdown(secondsLeftMs),
      expired,
      callsLeft: maxCalls === null ? null : Math.max(0, maxCalls - calls),
      tokensLeft:
        maxTokens === null ? null : tokensKnown ? Math.max(0, maxTokens - reportedTokens) : null,
      hasLimits: maxSeconds !== null || maxCalls !== null || maxTokens !== null || deadlineMs !== null,
    };
  }

  function budgetTimeText(view) {
    if (!view) return '';
    if (view.expired) return translate('Deadline passed');
    if (view.hasDeadline || view.secondsLeftMs !== null)
      return formatLabel('Time left: {time}', { time: view.countdown || '0:00' });
    return translate('No deadline');
  }

  function generateIdempotencyKey() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (root && root.crypto && typeof root.crypto.randomUUID === 'function') {
      try {
        return root.crypto.randomUUID();
      } catch {
        // Fall through to the local key generator.
      }
    }
    fallbackKeyCounter += 1;
    return (
      'plan-' +
      Date.now().toString(36) +
      '-' +
      fallbackKeyCounter.toString(36) +
      '-' +
      Math.random().toString(36).slice(2, 10)
    );
  }

  function storageFor(storage) {
    if (storage && typeof storage.getItem === 'function' && typeof storage.setItem === 'function')
      return storage;
    for (const name of ['sessionStorage', 'localStorage']) {
      try {
        const root = typeof globalThis !== 'undefined' ? globalThis : null;
        const candidate = root ? root[name] : null;
        if (candidate && typeof candidate.getItem === 'function') return candidate;
      } catch {
        // Storage may be unavailable in private or isolated contexts.
      }
    }
    return null;
  }

  function idempotencyStorageKey(sessionId, revision) {
    return 'navo.planReview.approve.' + text(sessionId) + '.' + text(revision);
  }

  // Reuse one idempotency key per session and revision so duplicate clicks,
  // retries after an unclear response and reloads never create two executions.
  function approvalKeyFor(state, revision, storage = null) {
    const slot = text(state.id) + ':' + text(revision);
    const store = storageFor(storage);
    const storageKey = idempotencyStorageKey(state.id, revision);
    if (state.approvalKeys.has(slot)) return state.approvalKeys.get(slot);
    let key = '';
    if (store) {
      try {
        key = clean(store.getItem(storageKey));
      } catch {
        key = '';
      }
    }
    if (!key) key = generateIdempotencyKey();
    if (store) {
      try {
        store.setItem(storageKey, key);
      } catch {
        // Keep the in-memory key when storage writes fail.
      }
    }
    state.approvalKeys.set(slot, key);
    return key;
  }

  // --- Card state ---------------------------------------------------------

  function listPlanStatus(id) {
    try {
      if (typeof allSessions !== 'undefined' && Array.isArray(allSessions)) {
        const row = allSessions.find((item) => item && clean(item.id) === clean(id));
        if (row && typeof row.plan_status === 'string' && row.plan_status.trim())
          return row.plan_status.trim();
      }
    } catch {
      // Session rows may be unavailable in isolated tests.
    }
    return '';
  }

  function planStatusHint(record) {
    return clean(
      record?.plan_status || record?.plan_review?.status || listPlanStatus(record?.id),
    );
  }

  function stateFor(record) {
    const id = clean(record?.id);
    let state = entries.get(id);
    if (!state) {
      state = {
        id,
        record: record || null,
        statusHint: '',
        plan: null,
        savedAssignments: [],
        assignments: [],
        dirty: false,
        loading: false,
        loaded: false,
        loadedAt: 0,
        fetchToken: 0,
        fetchPromise: null,
        saving: false,
        approving: false,
        cancelling: false,
        error: '',
        loadError: '',
        notice: '',
        conflict: null,
        editing: false,
        pendingRender: false,
        approvalKeys: new Map(),
        changes: null,
        changesTried: new Set(),
        changesToken: 0,
        changesPromise: null,
        verificationDraft: null,
        savedVerification: null,
        node: null,
        refs: null,
        signature: '',
      };
      entries.set(id, state);
    }
    const hint = planStatusHint(record);
    if (hint) state.statusHint = lower(hint);
    return state;
  }

  function effectiveStatus(state, record) {
    const hint = state.statusHint || lower(planStatusHint(record));
    const planStatus = lower(state.plan?.status);
    if (!planStatus) return hint;
    if (!hint || hint === planStatus) return planStatus;
    // A newer record status supersedes a stale waiting or planning snapshot
    // until GET plan returns the authoritative state.
    if (planStatus === 'awaiting_review' && hint !== 'awaiting_review') return hint;
    if (planStatus === 'planning' && hint !== 'planning') return hint;
    if (TERMINAL_STATUSES.has(hint) && !TERMINAL_STATUSES.has(planStatus)) return hint;
    return planStatus;
  }

  function adoptPlan(state, plan, resetDraft = true) {
    state.plan = plan;
    state.savedAssignments = cloneAssignments(plan.assignments);
    state.savedVerification = cloneVerification(plan.verification);
    if (resetDraft) {
      state.assignments = cloneAssignments(plan.assignments);
      state.verificationDraft = cloneVerification(plan.verification);
      state.dirty = false;
      state.editing = false;
      state.pendingRender = false;
    }
    state.conflict = null;
    state.loadError = '';
  }

  function mergePlanResult(state, raw, fallbackAssignments) {
    const base = state.plan || normalizePlan({ assignments: fallbackAssignments || [] });
    const incoming = normalizePlan(raw || {});
    if (!incoming) return null;
    const hasAssignments = raw && typeof raw === 'object' && Array.isArray(raw.assignments);
    const hasField = (key) => raw && typeof raw === 'object' && Object.hasOwn(raw, key);
    const merged = normalizePlan({
      session_id: incoming.session_id || base.session_id || state.id,
      status: incoming.status || base.status,
      revision: hasField('revision') ? incoming.revision : base.revision,
      assignments: hasAssignments ? incoming.assignments : fallbackAssignments || base.assignments,
      execution_id: hasField('execution_id') ? incoming.execution_id : base.execution_id,
      deadline_ms: hasField('deadline_ms') ? incoming.deadline_ms : base.deadline_ms,
      budget: hasField('budget') ? incoming.budget : base.budget,
      reason: hasField('reason') ? incoming.reason : base.reason,
      attribution: incoming.attribution || base.attribution || null,
      contributors: incoming.contributors || base.contributors || null,
      worker_files: incoming.worker_files || base.worker_files || null,
      checks: incoming.checks || base.checks || null,
      repairs: incoming.repairs || base.repairs || null,
      verification: hasField('verification')
        ? incoming.verification
        : base.verification || null,
    });
    if (!merged) return null;
    if (!merged.status) merged.status = base.status;
    if (merged.execution_id && merged.status === 'awaiting_review') merged.status = 'approved';
    return merged;
  }

  function actionErrorMessage(error) {
    if (typeof error === 'string' && error.trim()) return error.trim();
    if (error && typeof error.message === 'string' && error.message.trim())
      return error.message.trim();
    return translate('The plan action could not be completed.');
  }

  // The server attaches the current PlanView to 409 responses. A stale
  // revision keeps the user's edits and shows a reload action; a terminal or
  // already-approved plan is adopted so the card reflects the real state; a
  // busy project leaves the plan awaiting review and stays retryable.
  function handleConflict(state, error) {
    const data = error && error.data && typeof error.data === 'object' ? error.data : {};
    const rawPlan =
      data.plan && typeof data.plan === 'object'
        ? data.plan
        : Array.isArray(data.assignments)
          ? data
          : null;
    const conflictPlan = rawPlan ? normalizePlan(rawPlan) : null;
    const revisionRaw =
      data.revision ??
      data.current_revision ??
      data.currentRevision ??
      data.current?.revision ??
      rawPlan?.revision;
    const revision = finiteNumber(revisionRaw);
    const message = actionErrorMessage(error) || clean(data.error);
    if (conflictPlan) {
      const remoteStatus = conflictPlan.status;
      if (remoteStatus && remoteStatus !== 'awaiting_review') {
        // Approved, running, expired, invalidated or cancelled: show the
        // authoritative plan instead of an approval button.
        const adopted = normalizePlan({
          ...conflictPlan,
          reason: conflictPlan.reason || message,
        });
        adoptPlan(state, adopted || conflictPlan, true);
        state.conflict = null;
        state.error = '';
        state.notice =
          remoteStatus === 'starting' || remoteStatus === 'running' || remoteStatus === 'approved'
            ? message || translate('Plan approved. Execution is starting.')
            : '';
        return;
      }
      if (
        remoteStatus === 'awaiting_review' &&
        conflictPlan.revision !== (state.plan?.revision ?? null)
      ) {
        // Another window saved a newer revision. Preserve local edits and
        // require an explicit reload instead of silently overwriting them.
        state.conflict = {
          revision: conflictPlan.revision,
          status: remoteStatus,
          plan: conflictPlan,
        };
        state.error = '';
        return;
      }
      // Same revision, still awaiting review: for example a busy project.
      // Keep the plan editable and retryable with the server message.
      state.error = message || translate('The plan action could not be completed.');
      return;
    }
    state.conflict = {
      revision: revision !== null ? Math.trunc(revision) : null,
      status: '',
      plan: null,
    };
    state.error = '';
  }

  // --- API actions --------------------------------------------------------

  function applyFetchedPlan(state, data, options = {}) {
    if (state.saving || state.approving || state.cancelling) return;
    const incoming = normalizePlan(data);
    if (!incoming) throw Error(translate('The plan response was invalid.'));
    state.loaded = true;
    state.loadedAt = Date.now();
    state.loadError = '';
    if (!state.plan || (options.resetDraft && !state.editing) || incoming.status !== 'awaiting_review') {
      adoptPlan(state, incoming, true);
    } else if (state.editing || state.dirty) {
      if (incoming.revision !== state.plan.revision) {
        state.conflict = {
          revision: incoming.revision,
          status: incoming.status,
          plan: incoming,
        };
      } else {
        state.plan = {
          ...state.plan,
          status: incoming.status,
          execution_id: incoming.execution_id || state.plan.execution_id,
          deadline_ms: incoming.deadline_ms ?? state.plan.deadline_ms,
          budget: incoming.budget ?? state.plan.budget,
          reason: incoming.reason || state.plan.reason,
          verification: incoming.verification ?? state.plan.verification,
        };
      }
    } else {
      adoptPlan(state, incoming, true);
    }
    state.pendingRender = false;
  }

  function fetchPlan(state, record, options = {}) {
    if (state.fetchPromise && !options.force) return state.fetchPromise;
    if ((state.saving || state.approving || state.cancelling) && !options.force) return null;
    const token = ++state.fetchToken;
    if (!state.plan) {
      state.loading = true;
      state.error = '';
    }
    const promise = Promise.resolve()
      .then(() =>
        typeof api === 'function'
          ? api('sessions/' + encodeURIComponent(state.id) + '/plan')
          : Promise.reject(Error('API unavailable')),
      )
      .then((data) => {
        if (state.fetchToken !== token) return;
        state.loading = false;
        state.fetchPromise = null;
        try {
          applyFetchedPlan(state, data, options);
        } catch (error) {
          state.loadError = actionErrorMessage(error);
        }
        renderState(state);
        maybeFetchChanges(state, state.record);
      })
      .catch((error) => {
        if (state.fetchToken !== token) return;
        state.loading = false;
        state.fetchPromise = null;
        if (error && error.status === 404)
          state.loadError = translate('This plan is no longer available.');
        else state.loadError = actionErrorMessage(error);
        renderState(state);
      });
    state.fetchPromise = promise;
    renderState(state);
    return promise;
  }

  function schedulePlanFetch(state, record, immediate = false) {
    if (!state || state.fetchPromise) return null;
    if (state.saving || state.approving || state.cancelling) return null;
    const status = effectiveStatus(state, record);
    if (!status && !state.plan) return null;
    if (!state.loaded) return fetchPlan(state, record, { force: true, resetDraft: immediate });
    if (immediate) return fetchPlan(state, record, { force: true });
    const hint = lower(planStatusHint(record));
    const planStatus = lower(state.plan?.status);
    if (hint && planStatus && hint !== planStatus)
      return fetchPlan(state, record, { force: true });
    const interval =
      status === 'awaiting_review'
        ? 2200
        : status === 'planning' || status === 'starting' || status === 'running'
          ? 1600
          : 0;
    if (!interval) return null;
    if (Date.now() - (state.loadedAt || 0) < interval) return null;
    return fetchPlan(state, record, { force: true });
  }

  function maybeFetchChanges(state, record) {
    if (!state.plan || state.changesPromise) return;
    const status = effectiveStatus(state, record);
    if (
      status === 'awaiting_review' ||
      status === 'planning' ||
      status === 'expired' ||
      status === 'invalidated'
    )
      return;
    const recordStatus = lower(record?.status || '');
    const recordTerminal = ['completed', 'failed', 'cancelled'].includes(recordStatus);
    const existingFiles = Array.isArray(state.changes?.files) ? state.changes.files.length : 0;
    // Keep final evidence fresh: retry an empty preliminary fetch once the
    // execution reaches a terminal status.
    if (state.changes && (existingFiles > 0 || !recordTerminal)) return;
    if (!['approved', 'starting', 'running'].includes(status) && !recordTerminal) return;
    if (record?.changes?.files) return;
    const executionId = state.plan.execution_id || state.id;
    const key = executionId + ':' + recordStatus;
    if (state.changesTried.has(key)) return;
    state.changesTried.add(key);
    const token = ++state.changesToken;
    const attempt = (id, fallback) =>
      Promise.resolve()
        .then(() =>
          typeof api === 'function'
            ? api('sessions/' + encodeURIComponent(id) + '/changes')
            : Promise.reject(Error('API unavailable')),
        )
        .catch((error) => {
          if (fallback && error && error.status === 404 && id !== state.id) return attempt(state.id, false);
          throw error;
        });
    state.changesPromise = attempt(executionId, executionId !== state.id)
      .then((data) => {
        if (state.changesToken !== token) return;
        const next = data && typeof data === 'object' ? data : null;
        const hadFiles = Array.isArray(state.changes?.files) && state.changes.files.length > 0;
        const nextFiles = Array.isArray(next?.files) && next.files.length > 0;
        if (next && (!hadFiles || nextFiles)) state.changes = next;
        state.changesPromise = null;
        renderState(state);
      })
      .catch(() => {
        if (state.changesToken !== token) return;
        state.changesPromise = null;
      });
  }

  async function reloadLatestPlan(state) {
    state.conflict = null;
    state.error = '';
    state.loadError = '';
    const promise = fetchPlan(state, state.record, { force: true, resetDraft: true });
    if (promise) await promise;
    renderState(state);
  }

  async function savePlan(state) {
    if (!state.plan || state.saving || state.approving || state.cancelling) return false;
    if (state.conflict) return false;
    const issue = planDraftIssue(state.assignments);
    if (issue) {
      state.error = translate(issue);
      renderState(state);
      return false;
    }
    const revision = state.plan.revision;
    const assignments = cloneAssignments(state.assignments);
    const payload = { revision, assignments };
    // Legacy plans without a VerificationSpec keep the original patch shape.
    if (state.verificationDraft || state.plan.verification) {
      const verification = verificationPatchSpec(state.verificationDraft);
      if (verification) payload.verification = verification;
    }
    state.saving = true;
    state.error = '';
    state.notice = '';
    renderState(state);
    try {
      if (typeof api !== 'function') throw Error('API unavailable');
      const result = await api(
        'sessions/' + encodeURIComponent(state.id) + '/plan',
        payload,
        'PATCH',
      );
      state.saving = false;
      const normalizedResult =
        result &&
        typeof result === 'object' &&
        !Object.hasOwn(result, 'verification') &&
        payload.verification
          ? { ...result, verification: payload.verification }
          : result;
      const merged = mergePlanResult(state, normalizedResult, assignments);
      if (!merged) throw Error(translate('The plan response was invalid.'));
      adoptPlan(state, merged, true);
      state.notice = translate('Plan saved.');
      renderState(state);
      return true;
    } catch (error) {
      state.saving = false;
      if (error && error.status === 409) handleConflict(state, error);
      else state.error = actionErrorMessage(error);
      renderState(state);
      return false;
    }
  }

  function approveBlockReason(state, record) {
    if (!state.plan || !state.loaded) return translate('Load the plan before approving.');
    const status = effectiveStatus(state, record);
    if (status !== 'awaiting_review')
      return translate('Only a plan awaiting review can be approved.');
    if (state.loading || state.saving || state.approving || state.cancelling)
      return translate('Wait for the current plan action to finish.');
    if (state.conflict) return translate('Reload the latest plan before approving.');
    if (state.loadError) return translate('The plan could not be refreshed. Retry before approving.');
    if (!state.plan.assignments.length || !state.assignments.length)
      return translate('The plan has no assignments.');
    if (state.dirty) return translate('Save changes before approving.');
    const issue = planDraftIssue(state.assignments);
    if (issue) return translate(issue);
    if (planBudgetView(state.plan, Date.now()).expired)
      return translate('The plan deadline passed.');
    return '';
  }

  async function approvePlan(state) {
    if (approveBlockReason(state, state.record)) return false;
    const revision = state.plan.revision;
    state.approving = true;
    state.error = '';
    state.notice = '';
    renderState(state);
    try {
      if (typeof api !== 'function') throw Error('API unavailable');
      const key = approvalKeyFor(state, revision);
      const result = await api(
        'sessions/' + encodeURIComponent(state.id) + '/plan/approve',
        { revision, idempotency_key: key },
      );
      state.approving = false;
      const merged = mergePlanResult(state, result, state.plan.assignments);
      if (!merged) throw Error(translate('The plan response was invalid.'));
      adoptPlan(state, merged, true);
      if (!merged.status) merged.status = 'approved';
      state.notice = translate('Plan approved. Execution is starting.');
      renderState(state);
      refreshSessionRecord(state);
      return true;
    } catch (error) {
      state.approving = false;
      if (error && error.status === 409) {
        handleConflict(state, error);
        if (!state.conflict && effectiveStatus(state, state.record) === 'awaiting_review') {
          if (!state.error) state.error = actionErrorMessage(error);
          fetchPlan(state, state.record, { force: true });
        }
      } else {
        // Keep the idempotency key so retrying an unclear response returns the
        // same execution instead of creating another one.
        state.error = actionErrorMessage(error);
        // Recovery after a lost response: read the authoritative plan state.
        // GET is side-effect free and a pending plan still allows retry.
        fetchPlan(state, state.record, { force: true });
      }
      renderState(state);
      return false;
    }
  }

  async function cancelPlan(state) {
    if (state.cancelling || state.saving || state.approving) return false;
    state.cancelling = true;
    state.error = '';
    state.notice = '';
    renderState(state);
    try {
      if (typeof api !== 'function') throw Error('API unavailable');
      await api('sessions/' + encodeURIComponent(state.id) + '/cancel', {});
      state.cancelling = false;
      if (state.plan) {
        const next = normalizePlan({
          ...state.plan,
          status: 'cancelled',
          reason: state.plan.reason || 'cancelled',
        });
        state.plan = next || state.plan;
      }
      state.statusHint = 'cancelled';
      state.dirty = false;
      state.conflict = null;
      state.notice = translate('Plan cancelled. No worker was started.');
      renderState(state);
      refreshSessionRecord(state);
      return true;
    } catch (error) {
      state.cancelling = false;
      state.error = actionErrorMessage(error);
      renderState(state);
      return false;
    }
  }

  function resetChanges(state) {
    state.assignments = cloneAssignments(state.savedAssignments);
    state.verificationDraft = cloneVerification(state.savedVerification);
    state.dirty = false;
    state.error = '';
    state.notice = '';
    state.editing = false;
    state.signature = '';
    renderState(state);
  }

  function refreshSessionRecord(state) {
    if (typeof api !== 'function') return null;
    return Promise.resolve()
      .then(() => api('sessions/' + encodeURIComponent(state.id)))
      .then((next) => {
        if (!next || typeof next !== 'object') return null;
        state.record = next;
        const hint = planStatusHint(next);
        if (hint) state.statusHint = lower(hint);
        try {
          if (
            typeof current !== 'undefined' &&
            current &&
            current.id === state.id &&
            typeof render === 'function'
          ) {
            current = next;
            if (typeof lastRender !== 'undefined') lastRender = '';
            render();
          }
        } catch {
          // The host may be absent in isolated tests.
        }
        renderState(state);
        return next;
      })
      .catch(() => null);
  }

  // --- DOM rendering ------------------------------------------------------

  function make(tag, cls, value, parent) {
    if (typeof document === 'undefined' || typeof document.createElement !== 'function')
      return null;
    const item = document.createElement(tag);
    if (cls) item.className = cls;
    if (value !== undefined && value !== null && value !== '') item.textContent = String(value);
    if (parent) {
      if (typeof parent.append === 'function') parent.append(item);
      else if (typeof parent.appendChild === 'function') parent.appendChild(item);
    }
    return item;
  }

  function makeButton(label, cls, onClick) {
    const button = make('button', cls, label);
    if (!button) return null;
    button.type = 'button';
    if (typeof onClick === 'function') button.onclick = onClick;
    return button;
  }

  function removeNode(node) {
    if (!node) return;
    if (typeof node.remove === 'function') node.remove();
    else if (node.parentNode && typeof node.parentNode.removeChild === 'function')
      node.parentNode.removeChild(node);
    else if (node.parentNode && Array.isArray(node.parentNode.children)) {
      const list = node.parentNode.children;
      const index = list.indexOf(node);
      if (index >= 0) list.splice(index, 1);
    }
  }

  function profileName(id, record) {
    const cleanId = clean(id);
    if (!cleanId) return '';
    for (const source of [record?.assignment?.lead, record?.assignment?.reviewer]) {
      if (source && clean(source.id) === cleanId && clean(source.name)) return clean(source.name);
    }
    if (typeof catalog !== 'undefined' && Array.isArray(catalog?.profiles)) {
      const listed = catalog.profiles.find((person) => person && clean(person.id) === cleanId);
      if (listed && clean(listed.name)) return clean(listed.name);
    }
    if (typeof profile === 'function') {
      try {
        const person = profile(cleanId);
        if (person && clean(person.name)) return clean(person.name);
      } catch {
        // Fall through to the built-in labels.
      }
    }
    return PROFILE_NAMES[cleanId] || cleanId;
  }

  function syncSendButton() {
    if (typeof document === 'undefined') return;
    const button =
      typeof el === 'function'
        ? el('send')
        : typeof document.getElementById === 'function'
          ? document.getElementById('send')
          : null;
    if (!button) return;
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    const coding =
      typeof isParallelCodingActive === 'function'
        ? isParallelCodingActive() === true
        : !!(root && typeof root.isParallelCodingActive === 'function' && root.isParallelCodingActive() === true);
    const enabled = isPlanReviewEnabled() && coding;
    let running = false;
    try {
      running =
        typeof active === 'function' &&
        typeof current !== 'undefined' &&
        active(current) === true;
    } catch {
      running = false;
    }
    const labelText = translate('Generate plan');
    let label =
      button.__planReviewSendLabel ||
      (typeof button.querySelector === 'function'
        ? button.querySelector('.planReviewSendLabel')
        : null);
    if (!enabled || running) {
      if (label) removeNode(label);
      button.__planReviewSendLabel = null;
      if (button.classList) button.classList.remove('plan-review-send');
      return;
    }
    if (!label) {
      label = make('span', 'planReviewSendLabel planReviewSendLabelText', labelText);
      if (!label) return;
      label.setAttribute('aria-hidden', 'true');
      if (typeof button.append === 'function') button.append(label);
      else if (typeof button.appendChild === 'function') button.appendChild(label);
      button.__planReviewSendLabel = label;
    }
    label.textContent = labelText;
    if (button.classList) button.classList.add('plan-review-send');
    button.title = labelText;
    if (typeof button.setAttribute === 'function') button.setAttribute('aria-label', labelText);
  }

  function syncPlanReviewUi() {
    syncSendButton();
    if (typeof syncParallelTeam === 'function') {
      try {
        syncParallelTeam();
      } catch {
        // The composer may not be ready during early initialization.
      }
    }
    for (const state of entries.values()) {
      if (state.node) renderState(state);
    }
  }

  function cardSignature(state, record) {
    const plan = state.plan;
    return JSON.stringify([
      state.statusHint,
      state.loading,
      state.loaded,
      state.loadError,
      state.error,
      state.notice,
      state.saving,
      state.approving,
      state.cancelling,
      state.conflict ? [state.conflict.revision, state.conflict.status] : null,
      plan
        ? [
            plan.status,
            plan.revision,
            plan.assignments,
            plan.execution_id,
            plan.deadline_ms,
            plan.reason,
            plan.budget,
            plan.attribution ? 1 : 0,
            plan.checks ? 1 : 0,
            plan.repairs ? 1 : 0,
            plan.verification ? JSON.stringify(plan.verification) : null,
            state.verificationDraft ? JSON.stringify(state.verificationDraft) : null,
          ]
        : null,
      record
        ? [
            record.status,
            record.plan_status,
            record.events?.length || 0,
            record.candidate_id || '',
            record.delivery?.suite || '',
            record.last_check?.passed ?? null,
          ]
        : null,
      state.changes
        ? Array.isArray(state.changes.files)
          ? state.changes.files.map((file) => file?.path || '')
          : 1
        : 0,
    ]);
  }

  function planEvidenceFor(state, record) {
    let builder = null;
    if (typeof planEvidenceModel === 'function') builder = planEvidenceModel;
    else if (
      typeof globalThis !== 'undefined' &&
      typeof globalThis.planEvidenceModel === 'function'
    )
      builder = globalThis.planEvidenceModel;
    else if (typeof module !== 'undefined' && typeof require === 'function') {
      try {
        builder = require('./review.js').planEvidenceModel;
      } catch {
        builder = null;
      }
    }
    if (typeof builder !== 'function') return null;
    return builder({
      plan: state.plan,
      assignments: state.plan?.assignments || state.assignments,
      record,
      changes: state.changes,
      attribution:
        state.plan?.attribution || state.changes?.attribution || record?.attribution || null,
      contributors: state.plan?.contributors || record?.contributors || null,
      workerFiles: state.plan?.worker_files || record?.worker_files || record?.workerFiles || null,
      checks: state.plan?.checks || record?.checks || null,
      repairs: state.plan?.repairs || record?.repairs || null,
    });
  }

  function evidenceFileLine(file, record) {
    const names = (file.contributors || [])
      .map((person) => person.name || profileName(person.id, record))
      .filter(Boolean);
    const shared = file.shared && names.length > 1;
    return (
      file.path +
      (names.length ? ' · ' + names.join(', ') : '') +
      (shared ? ' · ' + translate('Shared file') : '')
    );
  }

  function renderEvidence(state, record) {
    const box = make('section', 'planEvidence');
    if (!box) return null;
    const model = planEvidenceFor(state, record);
    if (!model) {
      make('div', 'meta', translate('Evidence is unavailable for this plan.'), box);
      return box;
    }
    const head = make('div', 'planEvidenceHead', '', box);
    make('strong', '', translate('Plan evidence'), head);
    make('span', 'meta', translate('Checked against approved assignments'), head);
    for (const assignment of model.assignments) {
      const row = make('div', 'planEvidenceRow', '', box);
      row.dataset.status = assignment.status;
      const rowHead = make('div', 'planEvidenceRowHead', '', row);
      make('strong', 'planEvidenceName', assignment.name || assignment.agent_id, rowHead);
      const badge = make('span', 'planEvidenceStatus', '', rowHead);
      badge.dataset.status = assignment.status;
      badge.textContent = translate(assignment.statusKey);
      if (assignment.files.length) {
        const files = make('div', 'planEvidenceFiles', '', row);
        for (const file of assignment.files) {
          const line = make('div', 'planEvidenceFile', evidenceFileLine(file, record), files);
          if (file.shared) line.dataset.shared = 'true';
        }
      } else {
        make('div', 'planEvidenceMeta', translate('No final contributor files linked.'), row);
      }
      if (assignment.droppedFiles.length) {
        make(
          'div',
          'planEvidenceMeta',
          formatLabel('Not in final changes: {files}', {
            files: assignment.droppedFiles.join(', '),
          }),
          row,
        );
      }
      if (assignment.checks.length) {
        for (const check of assignment.checks) {
          const label = [
            check.label,
            check.passed === true
              ? translate('Passed')
              : check.passed === false
                ? translate('Failed')
                : translate('Unknown'),
            check.command,
          ]
            .filter(Boolean)
            .join(' · ');
          const line = make('div', 'planEvidenceCheck', label, row);
          line.dataset.passed =
            check.passed === true ? 'true' : check.passed === false ? 'false' : '';
        }
      } else {
        make('div', 'planEvidenceMeta', translate('No linked check result yet.'), row);
      }
      for (const repair of assignment.repairs) {
        const parts = [
          repair.round !== null && repair.round !== undefined
            ? formatLabel('Round {n}', { n: repair.round })
            : '',
          translate('Repairer') + ': ' + (repair.name || repair.agent_id || '—'),
          repair.verified === true
            ? translate('Recheck passed')
            : repair.verified === false
              ? translate('Recheck failed')
              : '',
          repair.failure ? translate('Failure') + ': ' + repair.failure : '',
          repair.reason ? translate('Selection reason') + ': ' + repair.reason : '',
        ].filter(Boolean);
        const line = make('div', 'planEvidenceRepair', parts.join(' · '), row);
        if (repair.verified === true) line.dataset.verified = 'true';
        if (repair.verified === false) line.dataset.verified = 'false';
      }
    }
    if (model.finalFiles.length) {
      const globalFiles = make('div', 'planEvidenceGlobal', '', box);
      make('strong', '', translate('Final files'), globalFiles);
      for (const file of model.finalFiles) {
        const line = make('div', 'planEvidenceFile', evidenceFileLine(file, record), globalFiles);
        if (file.shared) line.dataset.shared = 'true';
        if (file.unattributed) line.dataset.unattributed = 'true';
        if (file.unattributed)
          line.textContent += ' · ' + translate('No contributor recorded');
      }
    }
    if (model.globalChecks.length) {
      const passed = model.globalChecks.filter((check) => check.passed === true).length;
      const failed = model.globalChecks.filter((check) => check.passed === false).length;
      const global = make('div', 'planEvidenceGlobal', '', box);
      make('strong', '', translate('Global checks'), global);
      make(
        'div',
        'planEvidenceMeta',
        formatLabel('{passed} passed · {failed} failed', { passed, failed }),
        global,
      );
      make(
        'div',
        'planEvidenceMeta',
        translate('Global checks do not prove every assignment.'),
        global,
      );
    }
    if (model.unlinkedRepairs.length) {
      const global = make('div', 'planEvidenceGlobal', '', box);
      make('strong', '', translate('Other repair records'), global);
      for (const repair of model.unlinkedRepairs) {
        const line = make(
          'div',
          'planEvidenceRepair',
          [
            repair.name || repair.agent_id || '—',
            repair.round !== null && repair.round !== undefined
              ? formatLabel('Round {n}', { n: repair.round })
              : '',
            repair.verified === true
              ? translate('Recheck passed')
              : repair.verified === false
                ? translate('Recheck failed')
                : '',
            repair.failure ? translate('Failure') + ': ' + repair.failure : '',
          ]
            .filter(Boolean)
            .join(' · '),
          global,
        );
        if (repair.verified === true) line.dataset.verified = 'true';
        if (repair.verified === false) line.dataset.verified = 'false';
      }
    }
    return box;
  }

  function acceptanceFlag(flag, value) {
    if (!flag) return;
    const missing = !text(value).trim();
    flag.hidden = !missing;
    flag.textContent = missing ? translate('Acceptance missing') : '';
  }

  function buildBudgetFooter(state) {
    const footer = make('div', 'planReviewBudget');
    if (!footer) return null;
    const view = planBudgetView(state.plan, Date.now());
    const refs = state.refs;
    const lines = [];
    if (!view.known) {
      lines.push(make('div', 'planReviewBudgetLine is-muted', translate('Budget details unavailable.'), footer));
    } else {
      lines.push(
        make(
          'div',
          'planReviewBudgetLine',
          view.maxCalls === null
            ? formatLabel('Calls used: {used}', { used: view.calls })
            : formatLabel('Calls used: {used} / {limit}', {
                used: view.calls,
                limit: view.maxCalls,
              }),
          footer,
        ),
      );
      const reported = view.tokensUnknown
        ? translate('Unknown')
        : String(view.reportedTokens);
      lines.push(
        make(
          'div',
          'planReviewBudgetLine',
          view.maxTokens === null
            ? formatLabel('Reported tokens: {used}', { used: reported })
            : formatLabel('Reported tokens: {used} / {limit}', {
                used: reported,
                limit: view.maxTokens,
              }),
          footer,
        ),
      );
      const remainingParts = [];
      remainingParts.push(
        view.callsLeft === null
          ? translate('Calls left: no limit')
          : formatLabel('Calls left: {n}', { n: view.callsLeft }),
      );
      remainingParts.push(
        view.tokensLeft === null
          ? view.maxTokens === null
            ? translate('Reported tokens left: no limit')
            : translate('Reported tokens left: unknown (usage missing)')
          : formatLabel('Reported tokens left: {n}', { n: view.tokensLeft }),
      );
      lines.push(
        make(
          'div',
          'planReviewBudgetLine',
          formatLabel('Remaining budget: {parts}', { parts: remainingParts.join(' · ') }),
          footer,
        ),
      );
    }
    const timeLine = make('div', 'planReviewTime', budgetTimeText(view), footer);
    timeLine.dataset.planTime = 'true';
    if (refs) refs.timeLine = timeLine;
    if (view.missingUsage > 0)
      make(
        'div',
        'planReviewWarning',
        translate('Some usage was not reported; remaining tokens are unknown.'),
        footer,
      );
    make(
      'div',
      'planReviewNote',
      translate(
        'Reported tokens only. Actual cost depends on your provider and is not estimated here.',
      ),
      footer,
    );
    return footer;
  }

  function buildCard(state, record, status) {
    const section = state.node;
    if (!section) return;
    if (typeof section.replaceChildren === 'function') section.replaceChildren();
    state.editing = false;
    state.pendingRender = false;
    const plan = state.plan;
    const refs = {};
    state.refs = refs;
    section.dataset.planStatus = status || '';
    section.setAttribute('aria-label', translate('Plan review'));
    const head = make('div', 'planReviewHead', '', section);
    refs.head = head;
    const mark = make('span', 'planReviewMark', '', head);
    if (mark) mark.setAttribute('aria-hidden', 'true');
    const heading = make('div', 'planReviewHeading', '', head);
    make('strong', 'planReviewTitle', translate('Work plan'), heading);
    const meta = make('div', 'planReviewMeta', '', heading);
    if (status) {
      const badge = make('span', 'planReviewStatus', planStatusLabel(status), meta);
      badge.dataset.status = status;
      refs.statusBadge = badge;
    }
    if (plan && Number.isFinite(plan.revision)) {
      make('span', 'planReviewRevision', formatLabel('Revision {n}', { n: plan.revision }), meta);
    }
    if (plan?.execution_id) {
      const exec = make(
        'span',
        'planReviewExecution',
        formatLabel('Execution {id}', { id: plan.execution_id }),
        meta,
      );
      exec.title = plan.execution_id;
    }
    if (status === 'awaiting_review' && !state.loading) {
      make(
        'div',
        'planReviewHint',
        translate(
          'Review each member task and acceptance criteria. Workers start only after you approve.',
        ),
        section,
      );
    } else if (status === 'planning' && !state.loading) {
      make(
        'div',
        'planReviewHint',
        translate(
          'The lead is reading the project and drafting assignments. Workers are not called yet.',
        ),
        section,
      );
    }
    if (state.loadError) {
      const loadError = make('div', 'planReviewError', state.loadError, section);
      loadError.setAttribute('role', 'alert');
      const retry = makeButton(translate('Retry'), 'planReviewRetry subtle', () => {
        state.loadError = '';
        fetchPlan(state, state.record, { force: true, resetDraft: true });
      });
      if (retry) {
        if (typeof loadError.append === 'function') loadError.append(retry);
        else if (typeof loadError.appendChild === 'function') loadError.appendChild(retry);
      }
    }
    if (state.loading && !plan) {
      make('div', 'planReviewLoading', translate('Loading plan…'), section);
      return;
    }
    if (!plan) return;
    if (plan.reason && status !== 'awaiting_review') {
      const reason = make('div', 'planReviewReason', planReasonText(plan.reason), section);
      reason.dataset.reason = plan.reason;
    }
    const editable = status === 'awaiting_review';
    const source = editable ? state.assignments : plan.assignments;
    const rows = make('div', 'planReviewRows', '', section);
    refs.rows = rows;
    if (editable) {
      source.forEach((assignment, index) => {
        const row = make('div', 'planReviewRow', '', rows);
        row.dataset.agentId = assignment.agent_id;
        const rowHead = make('div', 'planReviewRowHead', '', row);
        make('strong', 'planReviewMember', profileName(assignment.agent_id, record), rowHead);
        const idLabel = make('span', 'planReviewAgent', assignment.agent_id, rowHead);
        if (idLabel) idLabel.title = assignment.agent_id;
        const flag = make('span', 'planReviewAcceptanceFlag', '', rowHead);
        acceptanceFlag(flag, assignment.acceptance);
        const taskField = make('label', 'planReviewField', '', row);
        make('span', 'planReviewFieldLabel', translate('Task'), taskField);
        const taskInput = make('textarea', 'planReviewTask', '', taskField);
        taskInput.rows = 2;
        taskInput.value = assignment.task;
        taskInput.setAttribute(
          'aria-label',
          formatLabel('Task for {name}', { name: profileName(assignment.agent_id, record) }),
        );
        const acceptanceField = make('label', 'planReviewField', '', row);
        make(
          'span',
          'planReviewFieldLabel',
          translate('Acceptance criteria'),
          acceptanceField,
        );
        const acceptanceInput = make('textarea', 'planReviewAcceptance', '', acceptanceField);
        acceptanceInput.rows = 2;
        acceptanceInput.value = assignment.acceptance;
        acceptanceInput.placeholder = translate('Add acceptance criteria');
        acceptanceInput.setAttribute(
          'aria-label',
          formatLabel('Acceptance criteria for {name}', {
            name: profileName(assignment.agent_id, record),
          }),
        );
        const update = () => {
          state.assignments[index].task = taskInput.value;
          state.assignments[index].acceptance = acceptanceInput.value;
          syncPlanDirty(state);
          acceptanceFlag(flag, acceptanceInput.value);
          updateControlState(state);
        };
        const focus = () => {
          state.editing = true;
        };
        const blur = () => {
          state.editing = false;
          if (state.pendingRender) {
            state.pendingRender = false;
            renderState(state);
          }
        };
        taskInput.onfocus = focus;
        taskInput.onblur = blur;
        taskInput.oninput = update;
        acceptanceInput.onfocus = focus;
        acceptanceInput.onblur = blur;
        acceptanceInput.oninput = update;
      });
    } else {
      source.forEach((assignment) => {
        const row = make('div', 'planReviewRow is-readonly', '', rows);
        row.dataset.agentId = assignment.agent_id;
        const rowHead = make('div', 'planReviewRowHead', '', row);
        make('strong', 'planReviewMember', profileName(assignment.agent_id, record), rowHead);
        const missing = !text(assignment.acceptance).trim();
        const flag = make('span', 'planReviewAcceptanceFlag', missing ? translate('Acceptance missing') : '', rowHead);
        flag.hidden = !missing;
        make('div', 'planReviewReadonlyText', assignment.task, row);
        make(
          'div',
          'planReviewReadonlyAcceptance',
          text(assignment.acceptance).trim()
            ? assignment.acceptance
            : translate('Acceptance criteria not provided.'),
          row,
        );
      });
    }
    if (plan.verification) {
      if (editable) renderVerificationEditor(state, section, plan, record, refs);
      else renderVerificationReadonly(section, plan, record);
    }
    const conflict = state.conflict;
    if (conflict) {
      const box = make('div', 'planReviewConflict', '', section);
      box.setAttribute('role', 'alert');
      make(
        'strong',
        '',
        translate('This plan changed or is no longer awaiting review. Reload the latest version before saving.'),
        box,
      );
      if (conflict.revision !== null && conflict.revision !== undefined)
        make('div', 'meta', formatLabel('Current revision: {n}', { n: conflict.revision }), box);
      const reload = makeButton(translate('Reload latest plan'), 'planReviewReload', () =>
        reloadLatestPlan(state),
      );
      if (reload) {
        if (typeof box.append === 'function') box.append(reload);
        else if (typeof box.appendChild === 'function') box.appendChild(reload);
      }
    }
    if (state.error) {
      const box = make('div', 'planReviewError', state.error, section);
      box.setAttribute('role', 'alert');
    }
    if (state.notice) {
      const note = make('div', 'planReviewNotice', state.notice, section);
      note.setAttribute('role', 'status');
    }
    if (editable) {
      const actions = make('div', 'planReviewActions', '', section);
      refs.actions = actions;
      const save = makeButton(translate('Save changes'), 'planReviewSave primary', () => savePlan(state));
      const reset = makeButton(translate('Reset changes'), 'planReviewReset subtle', () =>
        resetChanges(state),
      );
      const cancel = makeButton(translate('Cancel plan'), 'planReviewCancel danger', () =>
        cancelPlan(state),
      );
      const approve = makeButton(translate('Start execution'), 'planReviewApprove primary', () =>
        approvePlan(state),
      );
      for (const button of [reset, cancel, save, approve]) if (button) actions.append(button);
      refs.saveBtn = save;
      refs.resetBtn = reset;
      refs.cancelBtn = cancel;
      refs.approveBtn = approve;
      if (save && reset && cancel && approve) {
        refs.dirtyHint = make('div', 'planReviewDirtyHint', '', actions);
      }
    }
    if (status !== 'awaiting_review' && status !== 'planning') {
      const evidence = renderEvidence(state, record);
      if (evidence) section.append(evidence);
    }
    const budget = buildBudgetFooter(state);
    if (budget) section.append(budget);
    refs.timeLine = refs.timeLine || null;
    updateControlState(state);
    updateDynamic(state);
  }

  // --- Verification plan editor and read-only summary --------------------

  function option(value, label, parent) {
    const item = make('option', '', label, parent);
    if (item) item.value = value;
    return item;
  }

  function fieldLabel(label, parent) {
    return make('span', 'planReviewFieldLabel', translate(label), parent);
  }

  function verificationPreviewModel(state, record) {
    const spec = normalizeVerification(state.verificationDraft || state.plan?.verification);
    if (!spec) return null;
    const suite = verificationSuite({ ...state.plan, verification: spec }, record);
    const repairs = Math.max(0, Math.min(3, Number(record?.delivery?.repairs) || 0));
    return {
      spec,
      suite,
      commands: verificationCommandsFor(spec, suite),
      estimate: verificationEstimateFor(spec, suite, repairs),
      scopeNote:
        spec.scope === 'suite'
          ? 'Runs the full test suite command.'
          : spec.regression
            ? 'Only selected test files run. The same regression test runs on the original commit and the candidate.'
            : 'Only selected tests will run. The full project test suite will not run.',
    };
  }

  function appendCommandLines(box, commands) {
    for (const command of commands) make('code', 'planVerificationCommand', command, box);
  }

  function renderVerificationPreview(state, record) {
    const box = state.refs?.verificationPreview;
    if (!box) return;
    const model = verificationPreviewModel(state, record);
    if (!model) {
      box.replaceChildren();
      return;
    }
    if (typeof box.replaceChildren === 'function') box.replaceChildren();
    else box.textContent = '';
    const targetCount = model.estimate?.targets ?? model.spec.targets.length;
    if (targetCount)
      make(
        'div',
        'planVerificationMeta',
        formatLabel('{n} target(s)', { n: targetCount }),
        box,
      );
    if (model.commands.length) {
      const commandBox = make('div', 'planVerificationCommands', '', box);
      make('span', 'planReviewFieldLabel', translate('Commands'), commandBox);
      appendCommandLines(commandBox, model.commands);
    } else if (model.estimate?.missingTargets) {
      make(
        'div',
        'planVerificationNote',
        translate('Add at least one test target to preview commands.'),
        box,
      );
    }
    if (model.spec.regression)
      make(
        'div',
        'planVerificationMeta',
        translate('Baseline and candidate run the same test content and runner.'),
        box,
      );
    make('div', 'planVerificationMeta', translate(model.scopeNote), box);
    if (model.estimate && model.estimate.baseRuns > 0) {
      make(
        'div',
        'planVerificationMeta',
        model.estimate.repairs
          ? formatLabel('{n} run(s) planned. Up to {max} with {repairs} repair round(s).', {
              n: model.estimate.baseRuns,
              max: model.estimate.maxRuns,
              repairs: model.estimate.repairs,
            })
          : formatLabel('{n} run(s) planned.', { n: model.estimate.baseRuns }),
        box,
      );
      make(
        'div',
        'planVerificationNote planVerificationOptionalNote',
        translate('Optional replay: 1 run only if protected original tests were modified.'),
        box,
      );
    }
    if (model.estimate?.mayCompileDependencies)
      make(
        'div',
        'planVerificationNote',
        translate(
          'Cargo may compile dependencies for this target. A single integration test is not a single-file compile.',
        ),
        box,
      );
    make(
      'div',
      'planVerificationNote',
      translate('Temporary verification files are cleaned up after the run.'),
      box,
    );
  }

  function renderVerificationEditor(state, section, plan, record, refs) {
    const spec = normalizeVerification(state.verificationDraft || plan.verification);
    if (!spec) return;
    state.verificationDraft = cloneVerification(spec);
    const box = make('section', 'planVerification', '', section);
    if (!box) return;
    box.dataset.scope = spec.scope;
    const head = make('div', 'planVerificationHead', '', box);
    make('strong', 'planVerificationTitle', translate('Verification plan'), head);
    make(
      'span',
      'planVerificationScopeBadge',
      translate(spec.scope === 'suite' ? 'Full test suite' : 'Selected tests only'),
      head,
    );
    // Scope is fixed to the reviewed plan for this version. The editor never
    // offers a full-suite switch and keeps the badge as the single scope hint.
    if (clean(spec.reason)) make('div', 'planVerificationReasonNote', spec.reason, box);

    const targetsField = make('label', 'planReviewField', '', box);
    fieldLabel('Test targets', targetsField);
    const targetsInput = make('textarea', 'planVerificationTargets', '', targetsField);
    targetsInput.rows = 2;
    targetsInput.value = spec.targets.join('\n');
    targetsInput.placeholder = translate('One test file or package:test per line');
    targetsInput.setAttribute('aria-label', translate('Test targets'));

    let regressionRefs = null;
    if (spec.regression) {
      const reg = spec.regression;
      const regBox = make('div', 'planVerificationRegression', '', box);
      make('strong', 'planVerificationSubTitle', translate('Regression case'), regBox);
      // Compact two-column rows keep member/test name and path/new-file
      // together so the regression case stays readable at narrow widths.
      const grid = make('div', 'planVerificationGrid', '', regBox);
      const workerField = make('label', 'planReviewField planVerificationCell', '', grid);
      fieldLabel('Member', workerField);
      const workerSelect = make('select', 'planVerificationWorker', '', workerField);
      option('', translate('Choose a member'), workerSelect);
      const seen = new Set();
      for (const assignment of plan.assignments || []) {
        const id = clean(assignment.agent_id);
        if (!id || seen.has(id)) continue;
        seen.add(id);
        option(id, profileName(id, record), workerSelect);
      }
      if (reg.worker_id && !seen.has(reg.worker_id)) {
        seen.add(reg.worker_id);
        option(reg.worker_id, profileName(reg.worker_id, record), workerSelect);
      }
      workerSelect.value = reg.worker_id;
      workerSelect.setAttribute('aria-label', translate('Regression member'));

      const nameField = make('label', 'planReviewField planVerificationCell', '', grid);
      fieldLabel('Test name', nameField);
      const nameInput = make('input', 'planVerificationCaseName', '', nameField);
      nameInput.type = 'text';
      nameInput.value = reg.name;
      nameInput.placeholder = translate('Exact top-level test name');
      nameInput.setAttribute('aria-label', translate('Regression test name'));

      const pathField = make('label', 'planReviewField planVerificationCell', '', grid);
      fieldLabel('Test file', pathField);
      const pathInput = make('input', 'planVerificationPath', '', pathField);
      pathInput.type = 'text';
      pathInput.value = reg.path;
      pathInput.placeholder = translate('Relative test file path');
      pathInput.setAttribute('aria-label', translate('Regression test file'));

      const newFileLabel = make(
        'label',
        'planVerificationNewFile planVerificationCell',
        '',
        grid,
      );
      const newFileInput = make('input', '', '', newFileLabel);
      newFileInput.type = 'checkbox';
      newFileInput.className = 'planVerificationNewFileInput';
      newFileInput.checked = reg.new_file === true;
      make('span', '', translate('Create a new test file'), newFileLabel);

      const expectedField = make('label', 'planReviewField', '', regBox);
      fieldLabel('Expected behavior', expectedField);
      const expectedInput = make('textarea', 'planVerificationExpected', '', expectedField);
      expectedInput.rows = 2;
      expectedInput.value = reg.expected;
      expectedInput.placeholder = translate('Describe the behavior this test proves');
      expectedInput.setAttribute('aria-label', translate('Expected behavior'));

      // Case ID stays in the draft and is preserved on save; it is an internal
      // identifier and is hidden from the editor to reduce clutter.
      regressionRefs = {
        workerSelect,
        nameInput,
        pathInput,
        expectedInput,
        newFileInput,
      };
    }
    const preview = make('div', 'planVerificationPreview', '', box);
    refs.verificationPreview = preview;

    const update = () => {
      const draft = state.verificationDraft;
      draft.targets = targetsInput.value
        .split(/\r?\n/)
        .map((item) => item.trim())
        .filter(Boolean);
      if (draft.regression && regressionRefs) {
        draft.regression.worker_id = regressionRefs.workerSelect.value;
        draft.regression.name = regressionRefs.nameInput.value.trim();
        draft.regression.path = regressionRefs.pathInput.value.trim();
        draft.regression.expected = regressionRefs.expectedInput.value;
        draft.regression.new_file = regressionRefs.newFileInput.checked;
      }
      box.dataset.scope = draft.scope;
      syncPlanDirty(state);
      renderVerificationPreview(state, record);
      updateControlState(state);
    };
    const focus = () => {
      state.editing = true;
    };
    const blur = () => {
      state.editing = false;
      if (state.pendingRender) {
        state.pendingRender = false;
        renderState(state);
      }
    };
    const bind = (input, eventName = 'input') => {
      if (!input) return;
      input.onfocus = focus;
      input.onblur = blur;
      if (eventName === 'change') input.onchange = update;
      else input.oninput = update;
    };
    bind(targetsInput);
    if (regressionRefs) {
      bind(regressionRefs.workerSelect, 'change');
      bind(regressionRefs.nameInput);
      bind(regressionRefs.pathInput);
      bind(regressionRefs.expectedInput);
      bind(regressionRefs.newFileInput, 'change');
      bind(regressionRefs.newFileInput);
    }
    renderVerificationPreview(state, record);
  }

  function targetBadge(box, spec) {
    const badge = box?.querySelector?.('.planVerificationScopeBadge');
    if (badge)
      badge.textContent = translate(
        spec.scope === 'suite' ? 'Full test suite' : 'Selected tests only',
      );
  }

  function renderVerificationReadonly(section, plan, record) {
    const spec = normalizeVerification(plan.verification);
    if (!spec) return;
    const box = make('section', 'planVerification is-readonly', '', section);
    if (!box) return;
    box.dataset.scope = spec.scope;
    const head = make('div', 'planVerificationHead', '', box);
    make('strong', 'planVerificationTitle', translate('Verification plan'), head);
    make(
      'span',
      'planVerificationScopeBadge',
      translate(spec.scope === 'suite' ? 'Full test suite' : 'Selected tests only'),
      head,
    );
    if (spec.reason) make('div', 'planVerificationMeta', spec.reason, box);
    if (spec.targets.length) {
      const targetBox = make('div', 'planVerificationTargetsView', '', box);
      make('span', 'planReviewFieldLabel', translate('Test targets'), targetBox);
      for (const target of spec.targets) make('code', 'planVerificationTarget', target, targetBox);
    }
    if (spec.regression) {
      const reg = spec.regression;
      const regBox = make('div', 'planVerificationRegression', '', box);
      make('strong', 'planVerificationSubTitle', translate('Regression case'), regBox);
      const title = [reg.path, reg.name || reg.case_id].filter(Boolean).join(' · ');
      if (title) make('code', 'planVerificationCase', title, regBox);
      if (reg.expected) make('div', 'planVerificationMeta', reg.expected, regBox);
      if (reg.worker_id)
        make(
          'div',
          'planVerificationMeta',
          formatLabel('Member: {name}', { name: profileName(reg.worker_id, record) }),
          regBox,
        );
      if (reg.new_file)
        make('div', 'planVerificationNote', translate('New test file'), regBox);
    }
    const suite = verificationSuite(plan, record);
    const repairs = Math.max(0, Math.min(3, Number(record?.delivery?.repairs) || 0));
    const commands = verificationCommandsFor(spec, suite);
    if (commands.length) {
      const commandBox = make('div', 'planVerificationCommands', '', box);
      make('span', 'planReviewFieldLabel', translate('Commands'), commandBox);
      appendCommandLines(commandBox, commands);
    }
    const estimate = verificationEstimateFor(spec, suite, repairs);
    if (estimate && estimate.baseRuns > 0) {
      make(
        'div',
        'planVerificationMeta',
        estimate.repairs
          ? formatLabel('{n} run(s) planned. Up to {max} with {repairs} repair round(s).', {
              n: estimate.baseRuns,
              max: estimate.maxRuns,
              repairs: estimate.repairs,
            })
          : formatLabel('{n} run(s) planned.', { n: estimate.baseRuns }),
        box,
      );
      make(
        'div',
        'planVerificationNote planVerificationOptionalNote',
        translate('Optional replay: 1 run only if protected original tests were modified.'),
        box,
      );
    }
    if (estimate?.mayCompileDependencies)
      make(
        'div',
        'planVerificationNote',
        translate(
          'Cargo may compile dependencies for this target. A single integration test is not a single-file compile.',
        ),
        box,
      );
  }

  function updateControlState(state) {
    const refs = state.refs;
    if (!refs) return;
    const record = state.record || {};
    const status = effectiveStatus(state, record);
    const busy = state.saving || state.approving || state.cancelling || state.loading;
    const issue = planDraftIssue(state.assignments);
    if (refs.saveBtn) {
      refs.saveBtn.textContent = state.saving
        ? translate('Saving…')
        : translate('Save changes');
      refs.saveBtn.disabled =
        !state.plan ||
        status !== 'awaiting_review' ||
        busy ||
        !!state.conflict ||
        !state.dirty ||
        !!issue;
      refs.saveBtn.title = issue
        ? translate(issue)
        : state.dirty
          ? translate('Save this revision before approving.')
          : '';
    }
    if (refs.resetBtn) {
      refs.resetBtn.disabled = busy || !state.dirty;
      refs.resetBtn.title = translate('Restore the last saved assignments.');
    }
    if (refs.cancelBtn) {
      refs.cancelBtn.textContent = state.cancelling
        ? translate('Cancelling…')
        : translate('Cancel plan');
      refs.cancelBtn.disabled = busy;
      refs.cancelBtn.title = translate('Cancel this plan without starting any worker.');
    }
    if (refs.approveBtn) {
      const reason = approveBlockReason(state, record);
      refs.approveBtn.textContent = state.approving
        ? translate('Starting…')
        : translate('Start execution');
      refs.approveBtn.disabled = !!reason;
      refs.approveBtn.title = reason || translate('Start the approved assignments.');
    }
    if (refs.dirtyHint) {
      let hint = '';
      if (state.saving) hint = translate('Saving changes…');
      else if (issue) hint = translate(issue);
      else if (state.dirty) hint = translate('Save changes before approving.');
      else if (status === 'awaiting_review' && planBudgetView(state.plan, Date.now()).expired)
        hint = translate('The plan deadline passed.');
      refs.dirtyHint.textContent = hint;
      refs.dirtyHint.hidden = !hint;
    }
  }

  function updateDynamic(state) {
    if (!state.refs) return;
    const view = planBudgetView(state.plan, Date.now());
    if (state.refs.timeLine) {
      const next = budgetTimeText(view);
      if (state.refs.timeLine.textContent !== next) state.refs.timeLine.textContent = next;
    }
    updateControlState(state);
    ensureTimer();
  }

  function ensureTimer() {
    if (typeof window === 'undefined' || typeof setInterval !== 'function') return;
    let needsTimer = false;
    for (const state of entries.values()) {
      if (!state.node || state.node.isConnected === false) continue;
      if (
        effectiveStatus(state, state.record) === 'awaiting_review' &&
        state.plan &&
        state.plan.deadline_ms
      ) {
        needsTimer = true;
        break;
      }
    }
    if (needsTimer && !timerHandle) {
      timerHandle = setInterval(() => {
        for (const state of entries.values()) {
          if (state.node && state.node.isConnected !== false) updateDynamic(state);
        }
        ensureTimer();
      }, 1000);
    } else if (!needsTimer && timerHandle) {
      clearInterval(timerHandle);
      timerHandle = null;
    }
  }

  function renderState(state) {
    if (!HAS_DOM || !state || !state.node) return;
    const record = state.record || {};
    const signature = cardSignature(state, record);
    const status = effectiveStatus(state, record);
    if (state.refs && state.signature === signature) {
      updateDynamic(state);
      return;
    }
    if (
      state.editing &&
      state.refs &&
      state.signature !== signature &&
      status === 'awaiting_review' &&
      !state.conflict &&
      !state.loadError
    ) {
      state.pendingRender = true;
      updateDynamic(state);
      return;
    }
    state.signature = signature;
    buildCard(state, record, status);
  }

  function planReviewMount(record, parent) {
    if (!HAS_DOM || !record || !parent) return null;
    const id = clean(record.id);
    if (!id) return null;
    const hint = planStatusHint(record);
    const existing = entries.get(id);
    if (!hint && !existing) return null;
    const state = stateFor(record);
    state.record = record;
    let section = state.node;
    if (!section || section.parentNode !== parent || section.isConnected === false) {
      section = make('section', 'planReviewCard', '', parent);
      if (!section) return null;
      section.dataset.planReview = id;
      section.setAttribute('aria-label', translate('Plan review'));
      state.node = section;
      state.refs = null;
      state.signature = '';
    }
    renderState(state);
    schedulePlanFetch(state, record, !state.loaded);
    maybeFetchChanges(state, record);
    return section;
  }

  function planReviewSync(record) {
    if (!HAS_DOM || !record) return null;
    const id = clean(record.id);
    const state = entries.get(id);
    if (!state) return null;
    state.record = record;
    const hint = planStatusHint(record);
    if (hint) state.statusHint = lower(hint);
    renderState(state);
    schedulePlanFetch(state, record, false);
    maybeFetchChanges(state, record);
    return state.node;
  }

  function planReviewIsEditing(id) {
    const state = entries.get(clean(id));
    return !!(state && state.editing === true);
  }

  // --- Global exports and tests ------------------------------------------

  const exported = {
    isPlanReviewEnabled,
    setPlanReviewEnabled,
    planReviewCreateRequested,
    normalizePlan,
    normalizeAssignments,
    assignmentsEqual,
    planDraftIssue,
    planStatusLabel,
    planReasonText,
    formatPlanCountdown,
    planBudgetView,
    budgetTimeText,
    approvalKeyFor,
    planReviewMount,
    planReviewSync,
    planReviewIsEditing,
    syncPlanReviewSendButton: syncSendButton,
    // Test helpers keep isolated runs deterministic without touching the UI.
    __entries: entries,
    __stateFor: stateFor,
    __fetchPlan: fetchPlan,
    __savePlan: savePlan,
    __approvePlan: approvePlan,
    __cancelPlan: cancelPlan,
    __resetChanges: resetChanges,
    __buildCard: buildCard,
    __renderState: renderState,
    __updateDynamic: updateDynamic,
    __reloadLatestPlan: reloadLatestPlan,
  };

  if (typeof globalThis !== 'undefined') {
    globalThis.isPlanReviewEnabled = isPlanReviewEnabled;
    globalThis.setPlanReviewEnabled = setPlanReviewEnabled;
    globalThis.planReviewCreateRequested = planReviewCreateRequested;
    globalThis.planReviewMount = planReviewMount;
    globalThis.planReviewSync = planReviewSync;
    globalThis.planReviewIsEditing = planReviewIsEditing;
    globalThis.syncPlanReviewSendButton = syncSendButton;
  }
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})();
