// Pure helpers for isolation preflight, patch review, execution limits and
// handoff evidence. The browser UI and Node tests share these functions.
const verificationCommands = {
  node: 'node --test --test-reporter=tap',
  python: 'python -m unittest discover -v',
  cargo: 'cargo test --workspace --color never',
};
const limitFields = ['max_seconds', 'max_agent_calls', 'max_reported_tokens'];
const changeStatusLabels = {
  preparing: 'Preparing candidate',
  running: 'Preparing candidate',
  review_ready: 'Ready for review',
  needs_repair: 'Needs repair',
  blocked: 'Blocked',
  applied: 'Patch applied',
  reverted: 'Patch undone',
  discarded: 'Candidate discarded',
  unknown: 'Status unavailable',
};
// Phase identifiers come from delivery and budget events. Keep the label map
// here so every view translates a phase identically.
const phaseKeys = {
  snapshot: 'Checking original tests',
  replay: 'Replaying original tests',
  replayed: 'Original tests checked',
  implement: 'Implement',
  test: 'Testing',
  repair: 'Repair',
  diagnose: 'Diagnosis',
  diagnosis: 'Diagnosis',
  verify: 'Verifying',
  review: 'Review',
  revision: 'Changes requested',
  retest: 'Retesting',
  tested: 'Test finished',
  blocked: 'Blocked',
  review_ready: 'Ready for review',
  needs_repair: 'Needs repair',
  applied: 'Patch applied',
  reverted: 'Patch undone',
  discarded: 'Candidate discarded',
  handoff: 'Preparing handoff',
  budget: 'Checking limits',
};
const blockedReasonKeys = {
  original_tests_failed: 'Original tests still fail',
  tests_not_verified: 'Final verification has not passed',
  candidate_changed: 'Candidate changes are no longer approved',
  unsupported_file: 'Unsupported file changes',
  excluded_files: 'Some files are excluded from the candidate',
  conflict: 'The project changed since review',
  stale: 'The approval is stale',
  staged_conflict: 'Staged changes affect the same files',
  untracked_conflict: 'Untracked files affect the same files',
  no_changes: 'No candidate changes to apply',
  not_ready: 'The candidate is not ready for this action',
  patch_too_large: 'The patch is too large',
  binary_file: 'Binary files are not supported',
  symlink: 'Symbolic links are not supported',
  submodule: 'Submodules are not supported',
  running: 'A task is still running',
  not_owned: 'The workspace is not owned by this run',
};
// Per-call reasons recorded when a usage report is missing. They let the UI
// separate failed attempts from completed replies without stats while older
// records without a reason stay unknown.
const usageReasonKeys = {
  transport_error: 'Network error before a reply; usage not reported',
  request_failed: 'Request failed; usage not reported',
  provider_omitted: 'Reply completed without usage stats',
  interrupted: 'Interrupted before usage was reported',
};
const stopReasonKeys = {
  time_limit: 'Time limit reached',
  max_seconds: 'Time limit reached',
  agent_calls: 'Agent call limit reached',
  max_agent_calls: 'Agent call limit reached',
  tokens: 'Reported token limit reached',
  max_reported_tokens: 'Reported token limit reached',
  missing_usage: 'Usage missing; further agent calls were blocked',
  no_progress: 'Stopped after repeated attempts made no progress',
  budget_exhausted: 'Execution limit reached',
  cancelled: 'Stopped by user',
  user: 'Stopped by user',
  provider_error: 'Agent CLI failed',
  cli_failed: 'Agent CLI failed',
  auth_failed: 'Agent sign-in failed',
  blocked: 'Verification blocked',
};

function nonNegative(value) {
  const n = Number(value);
  return Number.isFinite(n) && n >= 0 ? n : 0;
}

// Optional totals distinguish an explicit zero from an omitted or null field.
function optionalNonNegative(value) {
  if (value === undefined || value === null || typeof value === 'boolean') return null;
  if (typeof value === 'string' && value.trim() === '') return null;
  const n = Number(value);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

function positiveOrNull(value) {
  const n = Number(value);
  return Number.isFinite(n) && n > 0 ? n : null;
}

function missingUsageCount(value) {
  if (typeof value === 'number') return Number.isFinite(value) && value > 0 ? value : 0;
  return value === true ? 1 : 0;
}

// Optional limits are positive whole numbers. Empty fields mean no limit.
function parseLimitsInput(input = {}) {
  const errors = {};
  const limits = {};
  for (const key of limitFields) {
    const raw = input?.[key];
    if (raw === undefined || raw === null || String(raw).trim() === '') continue;
    const text = String(raw).trim();
    const value = /^\d+$/.test(text) ? Number(text) : NaN;
    if (!/^\d+$/.test(text) || !Number.isSafeInteger(value) || value < 1) {
      errors[key] = 'Enter a positive whole number or leave this field empty.';
      continue;
    }
    limits[key] = value;
  }
  let firstError = '';
  for (const key of limitFields) {
    if (errors[key]) {
      firstError = errors[key];
      break;
    }
  }
  return {
    limits: Object.keys(limits).length ? limits : null,
    errors,
    firstError,
    valid: !firstError,
  };
}

function limitsFromBudget(budget) {
  const model = budgetModel(budget);
  const values = { max_seconds: '', max_agent_calls: '', max_reported_tokens: '' };
  if (!model) return values;
  for (const key of limitFields) {
    if (model.limits[key] !== null) values[key] = String(model.limits[key]);
  }
  return values;
}

function budgetModel(budget) {
  if (!budget || typeof budget !== 'object') return null;
  const rawLimits = budget.limits && typeof budget.limits === 'object' ? budget.limits : {};
  const limits = {
    max_seconds: positiveOrNull(rawLimits.max_seconds),
    max_agent_calls: positiveOrNull(rawLimits.max_agent_calls),
    max_reported_tokens: positiveOrNull(rawLimits.max_reported_tokens),
  };
  const phases = Array.isArray(budget.phases)
    ? budget.phases
        .filter((phase) => phase && typeof phase === 'object')
        .map((phase) => ({
          phase: typeof phase.phase === 'string' ? phase.phase : '',
          elapsed_ms: nonNegative(phase.elapsed_ms),
          calls: nonNegative(phase.calls),
          reported_tokens: nonNegative(phase.reported_tokens),
          missing_usage: missingUsageCount(phase.missing_usage),
        }))
    : [];
  const elapsed_ms = nonNegative(budget.elapsed_ms);
  const calls = nonNegative(budget.calls);
  const reported_tokens = nonNegative(budget.reported_tokens);
  const missing_usage = missingUsageCount(budget.missing_usage);
  const stop_reason =
    typeof budget.stop_reason === 'string' && budget.stop_reason ? budget.stop_reason : null;
  const hasLimits =
    limits.max_seconds !== null ||
    limits.max_agent_calls !== null ||
    limits.max_reported_tokens !== null;
  const tokensKnown = limits.max_reported_tokens !== null && missing_usage === 0;
  return {
    limits,
    hasLimits,
    elapsed_ms,
    calls,
    reported_tokens,
    missing_usage,
    missing_usage_exact: typeof budget.missing_usage === 'number',
    stop_reason,
    phases,
    remaining: {
      seconds_ms:
        limits.max_seconds === null ? null : Math.max(0, limits.max_seconds * 1000 - elapsed_ms),
      calls: limits.max_agent_calls === null ? null : Math.max(0, limits.max_agent_calls - calls),
      tokens:
        limits.max_reported_tokens === null
          ? null
          : tokensKnown
            ? Math.max(0, limits.max_reported_tokens - reported_tokens)
            : null,
      tokensKnown,
    },
    usageComplete: missing_usage === 0,
  };
}

function budgetOverview(rows = []) {
  let tasks = 0;
  let calls = 0;
  let tokens = 0;
  let missing = 0;
  let stopped = 0;
  for (const row of Array.isArray(rows) ? rows : []) {
    const budget = row?.budget;
    if (!budget || typeof budget !== 'object') continue;
    tasks += 1;
    calls += nonNegative(budget.calls);
    tokens += nonNegative(budget.reported_tokens);
    missing += missingUsageCount(budget.missing_usage);
    if (budget.stop_reason) stopped += 1;
  }
  return { tasks, calls, tokens, missing, stopped };
}

// A budget report can record missing_usage even when every missing call was a
// flagged transient transport retry. Transient retries still spend calls and
// leave usage unknown, but they must not claim that further calls were blocked.
function budgetTransportOnlyMissing(budget) {
  if (!budget || typeof budget !== 'object') return false;
  const missing = missingUsageCount(budget.missing_usage);
  if (!missing) return false;
  const ledger = Array.isArray(budget.ledger) ? budget.ledger : [];
  const missingCalls = ledger.filter(
    (call) => call && typeof call === 'object' && call.missing_usage === true,
  );
  if (missingCalls.length !== missing) return false;
  return missingCalls.every(
    (call) => call.usage_reason === 'transport_error' && call.transient_retry === true,
  );
}

function effectiveBudgetStopReason(budget) {
  if (!budget || typeof budget !== 'object') return '';
  const reason = typeof budget.stop_reason === 'string' ? budget.stop_reason : '';
  if (!reason) return '';
  if (reason === 'missing_usage' && budgetTransportOnlyMissing(budget)) return '';
  return reason;
}

function stopReasonKey(reason, budget = null) {
  if (!reason) return '';
  if (reason === 'missing_usage' && budget && budgetTransportOnlyMissing(budget))
    return 'Usage unknown';
  return stopReasonKeys[reason] || 'Execution stopped';
}

function budgetStopReasonKey(budget) {
  const reason = effectiveBudgetStopReason(budget);
  return reason ? stopReasonKey(reason) : '';
}

function usageReasonKey(reason) {
  return Object.hasOwn(usageReasonKeys, reason) ? usageReasonKeys[reason] : '';
}

function deliveryPhaseKey(phase) {
  return phaseKeys[phase] || 'Preparing';
}

// Purpose labels come from session records. Older records have no purpose.
function purposeLabel(purpose) {
  if (purpose === 'diagnose') return 'Diagnosis';
  if (purpose === 'repair') return 'Repair';
  return '';
}

// One usage record per physical call. A call ID may appear in several
// handoff views, so deduplicate by call_id before summing anything.
function usageModel(data) {
  if (!data || typeof data !== 'object') return null;
  const seen = new Set();
  const calls = [];
  for (const raw of Array.isArray(data.calls) ? data.calls : []) {
    if (!raw || typeof raw !== 'object') continue;
    const id = typeof raw.call_id === 'string' ? raw.call_id : '';
    if (id) {
      if (seen.has(id)) continue;
      seen.add(id);
    }
    const rawReason = typeof raw.usage_reason === 'string' ? raw.usage_reason.trim() : '';
    const usage_reason = Object.hasOwn(usageReasonKeys, rawReason) ? rawReason : '';
    // A recorded reason always means the call has no complete usage report.
    const missing_usage = raw.missing_usage === true || rawReason !== '';
    const tokens_reported =
      !missing_usage &&
      ((raw.input_tokens !== undefined && raw.input_tokens !== null) ||
        (raw.output_tokens !== undefined && raw.output_tokens !== null));
    calls.push({
      call_id: id,
      phase: typeof raw.phase === 'string' ? raw.phase : '',
      profile_id: typeof raw.profile_id === 'string' ? raw.profile_id : '',
      prompt_bytes: nonNegative(raw.prompt_bytes),
      elapsed_ms: nonNegative(raw.elapsed_ms),
      input_tokens: nonNegative(raw.input_tokens),
      output_tokens: nonNegative(raw.output_tokens),
      missing_usage,
      tokens_reported,
      usage_reason,
      cache_read_tokens: nonNegative(raw.cache_read_tokens),
      cache_write_tokens: nonNegative(raw.cache_write_tokens),
      stop_reason: typeof raw.stop_reason === 'string' && raw.stop_reason ? raw.stop_reason : null,
      endpoint: typeof raw.endpoint === 'string' ? raw.endpoint : '',
      model: typeof raw.model === 'string' ? raw.model : '',
      protocol: typeof raw.protocol === 'string' ? raw.protocol : '',
    });
  }
  const legacy = data.legacy === true;
  const reportedMissing = nonNegative(data.missing_usage);
  const flaggedMissing = calls.filter((call) => call.missing_usage).length;
  const missing_usage = calls.length ? Math.max(reportedMissing, flaggedMissing) : reportedMissing;
  const reasonCount = (...reasons) =>
    calls.filter((call) => call.missing_usage && reasons.includes(call.usage_reason)).length;
  // Group failed and interrupted attempts apart from completed replies that
  // omitted stats. Calls recorded before reasons existed remain unknown.
  const failed_without_usage = reasonCount('transport_error', 'request_failed');
  const successful_without_usage = reasonCount('provider_omitted');
  const interrupted_without_usage = reasonCount('interrupted');
  const unknown_missing_usage = calls.filter(
    (call) => call.missing_usage && !call.usage_reason,
  ).length;
  const reason_counts = {
    transport_error: reasonCount('transport_error'),
    request_failed: reasonCount('request_failed'),
    provider_omitted: reasonCount('provider_omitted'),
    interrupted: reasonCount('interrupted'),
    unknown: unknown_missing_usage,
  };
  const computedTokens = calls.reduce(
    (sum, call) => sum + (call.missing_usage ? 0 : call.input_tokens + call.output_tokens),
    0,
  );
  const reportedTotal = optionalNonNegative(data.total_tokens);
  const total_tokens_explicit = reportedTotal !== null;
  const total_tokens = total_tokens_explicit ? reportedTotal : computedTokens;
  const reportedPrompt = optionalNonNegative(data.prompt_bytes);
  const prompt_bytes =
    reportedPrompt !== null
      ? reportedPrompt
      : calls.reduce((sum, call) => sum + call.prompt_bytes, 0);
  const reported_calls = calls.filter((call) => call.tokens_reported).length;
  const has_reported_usage =
    total_tokens_explicit || calls.some((call) => call.tokens_reported) || total_tokens > 0;
  const total_tokens_known =
    !legacy &&
    (total_tokens > 0 ||
      (missing_usage === 0 &&
        (total_tokens_explicit || calls.some((call) => call.tokens_reported))));
  const phases = [];
  const byPhase = new Map();
  for (const call of calls) {
    const key = call.phase || '';
    if (!byPhase.has(key)) {
      const phase = {
        phase: key,
        calls: 0,
        elapsed_ms: 0,
        prompt_bytes: 0,
        reported_tokens: 0,
        missing_usage: 0,
        failed_without_usage: 0,
        successful_without_usage: 0,
        interrupted_without_usage: 0,
        unknown_missing_usage: 0,
      };
      byPhase.set(key, phase);
      phases.push(phase);
    }
    const phase = byPhase.get(key);
    phase.calls += 1;
    phase.elapsed_ms += call.elapsed_ms;
    phase.prompt_bytes += call.prompt_bytes;
    if (call.missing_usage) {
      phase.missing_usage += 1;
      if (call.usage_reason === 'transport_error' || call.usage_reason === 'request_failed')
        phase.failed_without_usage += 1;
      else if (call.usage_reason === 'provider_omitted') phase.successful_without_usage += 1;
      else if (call.usage_reason === 'interrupted') phase.interrupted_without_usage += 1;
      else phase.unknown_missing_usage += 1;
    } else phase.reported_tokens += call.input_tokens + call.output_tokens;
  }
  return {
    calls,
    phases,
    total_tokens,
    total_tokens_explicit,
    total_tokens_known,
    has_reported_usage,
    reported_calls,
    missing_usage,
    failed_without_usage,
    successful_without_usage,
    interrupted_without_usage,
    unknown_missing_usage,
    reason_counts,
    prompt_bytes,
    legacy,
    complete: missing_usage === 0 && !legacy && total_tokens_known,
  };
}

// Backend recommendation reasons are English sentences with positional
// values. Convert known templates so the UI can localize them with format().
function recommendationReasonModel(reason) {
  const text = typeof reason === 'string' ? reason.trim() : '';
  if (!text) return null;
  if (text === 'No enabled agent CLI is available.') return { key: text, values: {} };
  let match = text.match(
    /^(\d+)\/(\d+) accepted runs; median (\d+) ms across (\d+) comparable samples\.$/,
  );
  if (match)
    return {
      key: '{accepted}/{total} accepted runs; median {ms} ms across {samples} comparable samples.',
      values: { accepted: match[1], total: match[2], ms: match[3], samples: match[4] },
    };
  match = text.match(
    /^Default agent is unavailable; selected (.+?) with (\d+) comparable sample\(s\), fewer than (\d+) needed to rank\.$/,
  );
  if (match)
    return {
      key: 'Default agent is unavailable; selected {agent} with {samples} comparable sample(s), fewer than {min} needed to rank.',
      values: { agent: match[1], samples: match[2], min: match[3] },
    };
  match = text.match(
    /^Default agent selected: (\d+) comparable sample\(s\), fewer than (\d+) needed to rank\.$/,
  );
  if (match)
    return {
      key: 'Default agent selected: {samples} comparable sample(s), fewer than {min} needed to rank.',
      values: { samples: match[1], min: match[2] },
    };
  return null;
}

function budgetStopNextKey(reason) {
  const limitReasons = [
    'no_progress',
    'time_limit',
    'max_seconds',
    'agent_calls',
    'max_agent_calls',
    'tokens',
    'max_reported_tokens',
    'budget_exhausted',
  ];
  if (limitReasons.includes(reason))
    return 'Review the failure, adjust the limits if needed, then hand off to another agent or run again.';
  if (['provider_error', 'cli_failed', 'auth_failed'].includes(reason))
    return 'Check the CLI sign-in and availability, then hand off to another agent or run a local check.';
  if (['cancelled', 'user'].includes(reason))
    return 'You stopped this task. Review any file changes before retrying.';
  return 'Review the report before starting another run.';
}

// Uncommitted test files need an explicit baseline choice before isolation.
function looksLikeTestPath(path) {
  const value = String(path || '').replace(/\\/g, '/');
  return (
    /(^|\/)(tests?|__tests__|spec)\//i.test(value) ||
    /(^|\/)test_[^/]+\.py$/i.test(value) ||
    /_test\.[a-z0-9]+$/i.test(value) ||
    /\.(test|spec)\.[cm]?[jt]sx?$/i.test(value) ||
    /Tests?\.(cs|java|kt)$/i.test(value)
  );
}

function runnerScopeKey(suite) {
  return (
    {
      node: 'Runs Node.js built-in tests. Protected originals are the test files found by Navo.',
      python:
        'Runs Python unittest discovery. Protected originals are the test files found by Navo.',
      cargo:
        'Runs Cargo tests. Only Rust integration tests in tests/ are protected; inline tests run with the current code.',
    }[suite] || ''
  );
}

function recommendationModel(recommendation, profiles = [], leadId = '', tools = {}) {
  if (!recommendation || typeof recommendation !== 'object') return null;
  const agent = typeof recommendation.agent === 'string' ? recommendation.agent : '';
  const list = Array.isArray(profiles)
    ? profiles.filter((profile) => profile && typeof profile === 'object')
    : [];
  const target =
    list.find((profile) => profile.id === agent) ||
    list.find((profile) => profile.engine === agent) ||
    null;
  const current = list.find((profile) => profile.id === leadId) || null;
  const samples = nonNegative(recommendation.samples);
  const engine = target?.engine || agent;
  const name =
    target?.name ||
    { claude: 'Claude Code', codex: 'Codex', api: 'Custom API' }[agent] ||
    agent ||
    '';
  const reason = typeof recommendation.reason === 'string' ? recommendation.reason : '';
  const reasonModel = recommendationReasonModel(reason);
  const apiIssue = target && typeof apiProfileIssue === 'function' ? apiProfileIssue(target) : '';
  return {
    agent: target?.id || agent,
    engine,
    name,
    reason,
    reasonKey: reasonModel?.key || '',
    reasonValues: reasonModel?.values || {},
    samples,
    insufficient: samples < 5,
    profile: target,
    available:
      !!target?.enabled && !apiIssue && (!engine || engine === 'api' || tools?.[engine] !== false),
    matches: !!target && target.id === leadId,
    manual: !!leadId && target?.id !== leadId,
    currentName: current?.name || leadId || '',
  };
}

function preflightPlan(input = {}) {
  const {
    preflight = null,
    error = '',
    suite = '',
    checkOnly = false,
    workspace = '',
    tools = {},
    profiles = [],
    leadId = '',
    isolateChecked = true,
    handoff = null,
    baselineReset = false,
    verificationMode = '',
  } = input;
  const data = preflight && typeof preflight === 'object' ? preflight : null;
  const available = data?.available === true;
  const base_commit = typeof data?.base_commit === 'string' ? data.base_commit : '';
  const dirty_paths = Array.isArray(data?.dirty_paths)
    ? data.dirty_paths.filter((path) => typeof path === 'string')
    : [];
  const reason = typeof data?.reason === 'string' && data.reason ? data.reason : null;
  const execution = typeof data?.execution === 'string' ? data.execution : '';
  const recommendation = recommendationModel(data?.recommendation, profiles, leadId, tools);
  const dirty_test_paths = dirty_paths.filter(looksLikeTestPath);
  const free_bytes = optionalNonNegative(data?.free_bytes);
  // Public display label for the temporary volume (for example "C:"), when the
  // backend can determine it. The display never exposes a private path.
  const temp_volume =
    typeof data?.temp_volume === 'string' && data.temp_volume.trim()
      ? data.temp_volume.trim()
      : '';
  const mode =
    (verificationMode === 'targeted' && (suite === 'node' || suite === 'cargo')) ||
    (verificationMode === 'regression' && suite === 'node')
      ? verificationMode
      : 'legacy';
  let stateMode = 'chat';
  if (suite) {
    if (checkOnly) stateMode = 'local';
    else if (available) stateMode = isolateChecked ? 'isolated' : 'direct';
    else stateMode = 'unavailable';
  }
  return {
    mode: stateMode,
    suite,
    checkOnly,
    workspace,
    project: workspace,
    runnerMissing: !!suite && tools?.[suite] === false,
    command: verificationCommands[suite] || '',
    scopeKey: runnerScopeKey(suite),
    available,
    canIsolate: available,
    base_commit,
    base_commit_short: base_commit ? base_commit.slice(0, 12) : '',
    dirty_paths,
    dirty_test_paths,
    reason,
    execution: !checkOnly && available && isolateChecked ? execution : '',
    recommendation,
    handoff: handoff && typeof handoff === 'object' ? handoff : null,
    baselineReset: !!baselineReset,
    error: typeof error === 'string' ? error : '',
    needsBaselineChoice: !checkOnly && available && isolateChecked && dirty_test_paths.length > 0,
    verificationMode: suite === 'python' ? 'legacy' : mode,
    fullSuite: suite !== '' && mode === 'legacy',
    free_bytes,
    free_bytes_text: free_bytes === null ? '' : formatByteCount(free_bytes),
    // free_bytes is the tighter bound across the app data and temporary
    // volumes, not the free space of a single drive.
    temp_volume,
    temp_volume_text: temp_volume ? 'Temporary drive: ' + temp_volume : '',
    low_disk: free_bytes !== null && free_bytes < LOW_DISK_WARNING_BYTES,
  };
}

const LOW_DISK_WARNING_BYTES = 128 * 1024 * 1024;

function formatByteCount(bytes) {
  const value = optionalNonNegative(bytes);
  if (value === null) return '';
  if (value < 1024) return value + ' B';
  const units = ['KB', 'MB', 'GB', 'TB'];
  let amount = value;
  let unit = 'B';
  for (const next of units) {
    if (amount < 1024) break;
    amount /= 1024;
    unit = next;
  }
  const digits = amount >= 100 ? 0 : amount >= 10 ? 1 : 2;
  return amount.toFixed(digits) + ' ' + unit;
}

function sessionRequestExtras(options = {}) {
  const {
    suite = '',
    checkOnly = false,
    isolate = true,
    limits = null,
    resumeCandidate = false,
    newBaseline = false,
    planReview = undefined,
    verificationMode = '',
    fullSuiteConfirmed = false,
  } = options;
  const extras = {};
  if (!suite) return extras;
  if (limits && typeof limits === 'object') {
    const cleaned = {};
    for (const key of limitFields) {
      const value = positiveOrNull(limits[key]);
      if (value !== null) cleaned[key] = value;
    }
    if (Object.keys(cleaned).length) extras.limits = cleaned;
  }
  if (!checkOnly) {
    // Verified tasks default to an isolated worktree; check-only checks stay local.
    extras.isolate = isolate !== false;
    if (resumeCandidate) extras.resume_candidate = true;
    if (newBaseline) extras.new_baseline = true;
  } else if (newBaseline) {
    extras.new_baseline = true;
  }
  // Plan review is opt-in and only applies to automatic project parallel
  // coding. Ordinary verified tasks and local checks must never send it.
  const planRoot = typeof globalThis !== 'undefined' ? globalThis : null;
  const planEnabled =
    typeof isPlanReviewEnabled === 'function'
      ? isPlanReviewEnabled() === true
      : !!(planRoot && typeof planRoot.isPlanReviewEnabled === 'function' && planRoot.isPlanReviewEnabled() === true);
  const parallelCoding =
    typeof isParallelCodingActive === 'function'
      ? isParallelCodingActive() === true
      : !!(planRoot && typeof planRoot.isParallelCodingActive === 'function' && planRoot.isParallelCodingActive() === true);
  const reviewPlan = typeof planReview === 'boolean' ? planReview : planEnabled && parallelCoding;
  if (!checkOnly && reviewPlan) {
    extras.review_plan = true;
    // Only the supported scoped modes are sent; legacy planning stays absent.
    const scopedMode =
      (verificationMode === 'targeted' && (suite === 'node' || suite === 'cargo')) ||
      (verificationMode === 'regression' && suite === 'node')
        ? verificationMode
        : '';
    if (scopedMode) extras.verification_mode = scopedMode;
  }
  if (fullSuiteConfirmed === true && !extras.verification_mode)
    extras.full_suite_confirmed = true;
  return extras;
}

// An ordinary request without a scoped verification mode runs the full test
// suite. Target/regression requests never widen to the full suite.
function needsFullSuiteConfirmation(request) {
  if (!request || typeof request !== 'object') return false;
  const delivery = request.delivery;
  if (!delivery || typeof delivery !== 'object') return false;
  if (typeof delivery.suite !== 'string' || !delivery.suite) return false;
  if (request.verification_mode === 'targeted' || request.verification_mode === 'regression')
    return false;
  return true;
}

function fullSuiteConfirmationModel(suite) {
  if (!suite) return null;
  return {
    key:
      'Start an ordinary full-suite run?\nCommand: {command}\nScope: {scope}\nThis runs the whole test suite for the project and starts tests outside any plan targets.',
    values: { command: verificationCommands[suite] || '', scope: runnerScopeKey(suite) },
  };
}

function reviewVerification() {
  if (
    typeof globalThis !== 'undefined' &&
    globalThis.Verification &&
    typeof globalThis.Verification.verificationModel === 'function'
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

function reviewVerificationModel(changes, run = null) {
  const existing =
    changes && typeof changes === 'object' && changes.verificationModel
      ? changes.verificationModel
      : null;
  if (existing && (existing.required || existing.report)) return existing;
  const lib = reviewVerification();
  if (lib && typeof lib.verificationModel === 'function') {
    const model = lib.verificationModel(changes, run);
    if (model) return model;
  }
  return existing || null;
}

function reviewVerificationRequired(changes, run = null) {
  const model = reviewVerificationModel(changes, run);
  if (model) return model.required === true;
  const lib = reviewVerification();
  if (lib && typeof lib.verificationRequiredFrom === 'function')
    return lib.verificationRequiredFrom(changes, run) === true;
  return false;
}

function changesModel(changes, run = null) {
  if (!changes || typeof changes !== 'object') return null;
  const files = Array.isArray(changes.files)
    ? changes.files
        .filter((file) => file && typeof file === 'object' && typeof file.path === 'string')
        .map((file) => ({
          path: file.path,
          status: typeof file.status === 'string' ? file.status : 'modified',
          test: file.test === true,
        }))
    : [];
  const blocked_reasons = Array.isArray(changes.blocked_reasons)
    ? changes.blocked_reasons.filter((reason) => typeof reason === 'string')
    : [];
  const status = typeof changes.status === 'string' && changes.status ? changes.status : 'unknown';
  const fingerprint = typeof changes.fingerprint === 'string' ? changes.fingerprint : '';
  const base_commit = typeof changes.base_commit === 'string' ? changes.base_commit : '';
  const diff = typeof changes.diff === 'string' ? changes.diff : '';
  const testFiles = files.filter((file) => file.test);
  const sourceFiles = files.filter((file) => !file.test);
  const verificationModel = reviewVerificationModel(changes, run);
  const verification = verificationModel ? verificationModel.report : null;
  const verificationRequired = verificationModel ? verificationModel.required === true : false;
  const verificationBlocked = verificationModel ? verificationModel.blockApply === true : false;
  const revisionRaw = changes.revision ?? changes.plan_revision ?? changes.candidate_revision;
  const revision =
    revisionRaw !== undefined && revisionRaw !== null && Number.isFinite(Number(revisionRaw))
      ? Math.trunc(Number(revisionRaw))
      : null;
  return {
    status,
    statusKey: changeStatusLabels[status] || status,
    base_commit,
    fingerprint,
    revision,
    diff,
    files,
    testFiles,
    sourceFiles,
    blocked_reasons,
    blocked: blocked_reasons.length > 0,
    hasChanges: files.length > 0 || diff.length > 0,
    verification,
    verificationModel,
    verificationRequired,
    verification_required: verificationRequired,
    verificationBlocked,
    canApply:
      status === 'review_ready' &&
      !!fingerprint &&
      files.length > 0 &&
      blocked_reasons.length === 0 &&
      !verificationBlocked,
    canUndo: status === 'applied' && !!fingerprint && blocked_reasons.length === 0,
    canDiscard: ['review_ready', 'needs_repair', 'blocked'].includes(status) && !!fingerprint,
    nextStepKey: changeNextStepKey(status),
  };
}

function changeNextStepKey(status) {
  return (
    {
      preparing: 'Wait for the run to finish preparing the candidate patch.',
      running: 'Wait for the run to finish preparing the candidate patch.',
      review_ready: 'Review every file and the diff before applying the patch.',
      needs_repair: 'Use Prepare fix or Hand off in the report to repair the candidate patch.',
      blocked: 'Follow the blocking reasons, discard the candidate, or hand off the task.',
      applied: 'Undo restores only this patch and refuses if affected files changed.',
      reverted: 'The patch was undone. The candidate can be reviewed or discarded.',
      discarded: 'The candidate was discarded. The project folder was not changed.',
    }[status] || 'Inspect the candidate state before taking another action.'
  );
}

function changeConfirm(action, model, workspace = '') {
  const n = model?.files?.length || 0;
  if (action === 'apply')
    return {
      key: 'Apply {n} changed file(s) to {path}? Your staged changes stay untouched.',
      values: { n, path: workspace },
    };
  if (action === 'undo')
    return {
      key: 'Undo this patch in {path}? {n} file(s) will be restored. Later edits to affected files block undo.',
      values: { n, path: workspace },
    };
  if (action === 'discard')
    return {
      key: 'Discard this candidate patch ({n} files) for {path}? The project folder is not changed.',
      values: { n, path: workspace },
    };
  return { key: 'Continue?', values: {} };
}

function blockedReasonText(reason) {
  return blockedReasonKeys[reason] || reason;
}

function fileStatusKey(status) {
  const value = String(status || '')
    .trim()
    .toLowerCase();
  if (value === 'a' || value === 'added' || value === 'new' || value === '??' || value === '?')
    return 'Added';
  if (value === 'd' || value === 'deleted') return 'Deleted';
  if (value === 'r' || value === 'renamed' || /^r\d*$/.test(value)) return 'Renamed';
  if (value === 'c' || value === 'copied' || /^c\d*$/.test(value)) return 'Copied';
  if (value.startsWith('t')) return 'Type changed';
  return 'Modified';
}

function diffModel(diff, maxLines = 3000) {
  const text = typeof diff === 'string' ? diff : '';
  if (!text) return { rows: [], truncated: false };
  const lines = text.split('\n');
  const truncated = lines.length > maxLines;
  const rows = lines.slice(0, maxLines).map((line) => {
    let kind = 'context';
    if (line.startsWith('@@')) kind = 'hunk';
    else if (
      line.startsWith('diff --git ') ||
      line.startsWith('index ') ||
      line.startsWith('--- ') ||
      line.startsWith('+++ ') ||
      line.startsWith('new file mode') ||
      line.startsWith('deleted file mode') ||
      line.startsWith('old mode') ||
      line.startsWith('new mode') ||
      line.startsWith('similarity index') ||
      line.startsWith('rename from ') ||
      line.startsWith('rename to ') ||
      line.startsWith('Binary files ')
    )
      kind = 'meta';
    else if (line.startsWith('+')) kind = 'add';
    else if (line.startsWith('-')) kind = 'del';
    return { kind, text: line };
  });
  return { rows, truncated };
}

function latestReportOf(run) {
  const events = Array.isArray(run?.events) ? run.events : [];
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i];
    if (event && event.type === 'delivery' && event.report) return event.report;
  }
  return null;
}

function latestDeliveryPhase(run) {
  if (run?.phase) return run.phase;
  const events = Array.isArray(run?.events) ? run.events : [];
  for (let i = events.length - 1; i >= 0; i--) {
    if (events[i]?.type === 'delivery' && events[i].phase) return events[i].phase;
  }
  return '';
}

// Outcome helpers run in the browser and in Node tests. Translate only when
// the workbench translator is available.
function outcomeTranslate(key) {
  return typeof t === 'function' ? t(key) : key;
}

function outcomeFormat(key, values) {
  if (typeof format === 'function') return format(key, values);
  return outcomeTranslate(key).replace(/\{(\w+)\}/g, (_, name) => values[name]);
}

function verificationCallout(model, hasChanges) {
  if (!model) return null;
  if (model.outcome === 'missing' && !hasChanges)
    return {
      kind: 'verification_pending',
      tone: 'pending',
      title: 'Verification evidence pending',
      detail: 'Required verification evidence is not attached to this candidate yet.',
      next: 'Review changes to inspect the scope and recheck the candidate.',
    };
  const tone = model.tone === 'pass' ? 'pass' : 'fail';
  let detail = model.detail || '';
  let next = model.next || '';
  if (model.outcome === 'fixed' && model.protectedPassed)
    detail =
      'The regression test failed on the original code and passes on the candidate. Protected original tests also passed.';
  else if (model.outcome === 'target_passed')
    detail = 'Only the selected tests ran. This is not full-suite or regression proof.';
  else if (model.outcome === 'not_reproduced')
    detail = 'The test also passes on the original code. This candidate is not shown to fix the bug.';
  return {
    kind: 'verification_' + model.outcome,
    tone,
    title: model.titleKey,
    detail,
    next,
  };
}

function deliveryOutcome(run, changes = null, options = {}) {
  const tools = options.tools || {};
  const delivery = run?.delivery;
  const phase = latestDeliveryPhase(run);
  const report = latestReportOf(run);
  const status = run?.status;
  const changeStatus = changes?.status || '';
  const activeStatus = ['queued', 'running'].includes(status);
  // Serialized session records carry the lead/reviewer engine inside the
  // assignment; summaries may expose lead_engine/reviewer_engine directly.
  const leadIsApi =
    run?.lead_engine === 'api' ||
    run?.lead_agent === 'api' ||
    run?.assignment?.lead?.engine === 'api';
  const apiRun =
    leadIsApi || run?.reviewer_engine === 'api' || run?.assignment?.reviewer?.engine === 'api';
  // A read-only diagnosis is advice for the implementer. It never counts as
  // acceptance and never unlocks a patch, even when the diagnosis finished.
  if (run?.purpose === 'diagnose') {
    if (activeStatus)
      return {
        kind: status === 'queued' ? 'queued' : 'diagnosis_running',
        tone: 'pending',
        title: status === 'queued' ? 'Queued' : 'Diagnosing',
        detail:
          phase && status === 'running'
            ? outcomeFormat('Current phase: {phase}', {
                phase: outcomeTranslate(deliveryPhaseKey(phase)),
              })
            : outcomeTranslate('Diagnosis in progress. The candidate is unchanged.'),
        next: 'Wait for the diagnosis to finish or stop the task.',
      };
    if (status === 'completed')
      return {
        kind: 'diagnosis',
        tone: 'info',
        title: 'Diagnosis ready',
        detail:
          'Diagnosis findings are advice only. The candidate is unchanged and acceptance still requires the original tests.',
        next: 'Return the diagnosis to the implementer to repair the candidate, or review the findings.',
      };
    if (status === 'cancelled')
      return {
        kind: 'diagnosis_stopped',
        tone: 'info',
        title: 'Diagnosis stopped',
        detail: 'The diagnosis was stopped. The candidate is unchanged.',
        next: 'Try the diagnosis again or continue repairing the candidate.',
      };
    return {
      kind: 'diagnosis_failed',
      tone: 'fail',
      title: 'Diagnosis did not finish',
      detail: run.error || 'No diagnosis was produced. The candidate is unchanged.',
      next: 'Try the diagnosis again or continue repairing the candidate.',
    };
  }
  if (!delivery) {
    // Only an API lead makes ordinary chat read-only. A CLI lead paired with an
    // API reviewer still works directly in the project folder.
    if (!leadIsApi)
      return {
        kind: 'ordinary',
        tone: 'info',
        title: 'Ordinary chat',
        detail: 'Ordinary chat works directly in the project folder and can change files.',
        next: 'Choose Verify to run an agent in an isolated copy and require review before applying.',
      };
    // Plain API chat has no delivery plan and never writes project files
    // automatically, so keep its outcome read-only and separate from CLI chat.
    if (activeStatus)
      return {
        kind: status === 'queued' ? 'queued' : 'running',
        tone: 'pending',
        title:
          status === 'queued' ? 'Queued' : phase === 'blocked' ? 'Check incomplete' : 'Running',
        detail: phase
          ? outcomeFormat('Current phase: {phase}', {
              phase: outcomeTranslate(deliveryPhaseKey(phase)),
            })
          : outcomeTranslate('Preparing the run.'),
        next: 'Wait for the current check to finish or stop the task.',
      };
    if (status === 'failed') {
      const stopReason = effectiveBudgetStopReason(run.budget);
      const stopKey = stopReason ? stopReasonKey(stopReason) : '';
      return {
        kind: stopKey ? 'budget_stopped' : 'cli_failed',
        tone: 'fail',
        title: stopKey ? 'Execution stopped' : 'Agent request failed',
        detail: stopKey || run.error || 'No verified patch was produced.',
        next: stopKey
          ? budgetStopNextKey(stopReason)
          : 'Review the provider error, then hand off to another agent or run a local check.',
      };
    }
    return {
      kind: 'api_ordinary',
      tone: 'info',
      title: 'Ordinary chat',
      detail:
        "Plain API chat may send this agent's role instructions, your messages, conversation history and selected references. It does not access project files automatically; choose Verify to approve files for a candidate patch.",
      next: 'Choose Verify to run an agent in an isolated copy and require review before applying.',
    };
  }
  const suite = delivery.suite;
  const baseline = Array.isArray(run.events)
    ? run.events.find((event) => event?.type === 'test_baseline')
    : null;
  if (tools[suite] === false)
    return {
      kind: 'runner_missing',
      tone: 'fail',
      title: 'Test runner not found. Install it on PATH and restart Navo.',
      detail: 'The selected test command could not run on this device.',
      next: 'Install the test runner and restart Navo, or choose another test suite.',
    };
  if (activeStatus)
    return {
      kind: status === 'queued' ? 'queued' : 'running',
      tone: 'pending',
      title: status === 'queued' ? 'Queued' : phase === 'blocked' ? 'Check incomplete' : 'Running',
      detail: phase
        ? outcomeFormat('Current phase: {phase}', {
            phase: outcomeTranslate(deliveryPhaseKey(phase)),
          })
        : outcomeTranslate('Preparing the run.'),
      next: 'Wait for the current check to finish or stop the task.',
    };
  // Scoped verification and regression proof own the verdict instead of the
  // generic "Verified" label. Missing or inconsistent proof never unlocks it.
  if (!['applied', 'reverted', 'discarded'].includes(changeStatus)) {
    const verification = reviewVerificationModel(changes, run);
    if (verification) {
      const callout = verificationCallout(verification, !!changes);
      // Keep genuine runner failures visible when no candidate/report exists.
      if (
        callout &&
        (verification.outcome !== 'missing' || changes || status === 'completed')
      )
        return callout;
    }
  }
  if (status === 'failed' && phase === 'blocked') {
    const stoppedDetail = report?.problem || 'The run stopped before verification completed.';
    return {
      kind: 'blocked',
      tone: 'fail',
      title: 'Verification blocked',
      detail: run.error || stoppedDetail,
      next: 'Run a local check, review the failure, or discard the candidate patch.',
    };
  }
  const noTests =
    !!report &&
    report.tests === 0 &&
    (report.problem === 'No successful tests detected' || report.exit_code === 0);
  const originalFailed = !!report && report.original?.replay === true && report.passed === false;
  const currentFailed = !!report && report.passed === false && !noTests && !originalFailed;
  const noOriginals = !baseline || !baseline.files;
  if (status === 'failed' && !report) {
    const stopReason = effectiveBudgetStopReason(run.budget);
    const stopKey = stopReason ? stopReasonKey(stopReason) : '';
    return {
      kind: stopKey ? 'budget_stopped' : 'cli_failed',
      tone: 'fail',
      title: stopKey
        ? 'Execution stopped'
        : apiRun
          ? 'Agent request failed'
          : 'Agent CLI failed',
      detail: stopKey || run.error || 'No verified patch was produced.',
      next: stopKey
        ? budgetStopNextKey(stopReason)
        : apiRun
          ? 'Review the provider error, then hand off to another agent or run a local check.'
          : 'Review the failure, then hand off to another agent or run a local check.',
    };
  }
  if (status === 'failed' || status === 'cancelled') {
    if (originalFailed)
      return {
        kind: 'original_failed',
        tone: 'fail',
        title: 'Original tests still fail',
        detail:
          'The current tests may pass, but the original tests did not. This candidate is not ready to apply.',
        next: 'Prepare a repair handoff that preserves the original tests, or discard the candidate.',
      };
    if (noTests)
      return {
        kind: 'no_tests',
        tone: 'fail',
        title: 'No tests were found',
        detail: 'The test command ran but did not detect any passing tests.',
        next: 'Add tests or check the runner command, then run again.',
      };
    if (currentFailed)
      return {
        kind: 'current_failed',
        tone: 'fail',
        title: 'Current tests failed',
        detail: 'The test suite did not pass.',
        next: 'Prepare a fix or hand off to another agent with the failure evidence.',
      };
    return {
      kind: 'not_verified',
      tone: 'fail',
      title: 'Not verified',
      detail: run.error || 'The run did not complete final verification.',
      next: 'Run tests again, prepare a repair draft, or run a local check.',
    };
  }
  if (changeStatus === 'applied')
    return {
      kind: 'applied',
      tone: 'pass',
      title: 'Patch applied',
      detail: 'The reviewed patch is now in the project folder.',
      next: 'Undo restores only this patch and refuses if affected files changed.',
    };
  if (changeStatus === 'reverted')
    return {
      kind: 'reverted',
      tone: 'info',
      title: 'Patch undone',
      detail: 'The project files were restored to their state before the patch.',
      next: 'Review the candidate again or discard it.',
    };
  if (changeStatus === 'discarded')
    return {
      kind: 'discarded',
      tone: 'info',
      title: 'Candidate discarded',
      detail: 'The candidate patch was removed. The project folder was not changed.',
      next: 'Start another task or run a local check.',
    };
  if (changes?.blocked)
    return {
      kind: 'candidate_blocked',
      tone: 'fail',
      title: 'Patch blocked',
      detail: 'The candidate cannot be applied for the reasons shown in Review changes.',
      next: 'Review the blocking reasons, discard the candidate, or prepare a repair handoff.',
    };
  if (originalFailed)
    return {
      kind: 'original_failed',
      tone: 'fail',
      title: 'Original tests still fail',
      detail:
        'The current tests may pass, but the original tests did not. This candidate is not ready to apply.',
      next: 'Prepare a repair handoff that preserves the original tests, or discard the candidate.',
    };
  if (noTests)
    return {
      kind: 'no_tests',
      tone: 'fail',
      title: 'No tests were found',
      detail: 'The test command ran but did not detect any tests.',
      next: 'Add tests or check the runner command, then run again.',
    };
  if (currentFailed)
    return {
      kind: 'current_failed',
      tone: 'fail',
      title: 'Current tests failed',
      detail: 'The test suite did not pass.',
      next: 'Prepare a fix or hand off to another agent with the failure evidence.',
    };
  // A task that requires verification proof cannot fall through to Verified
  // when the proof was not fetched or not attached.
  if (reviewVerificationRequired(changes, run)) {
    return {
      kind: 'verification_pending',
      tone: 'pending',
      title: 'Verification evidence pending',
      detail: 'Required verification evidence is not attached to this candidate yet.',
      next: 'Review changes to inspect the scope and recheck the candidate.',
    };
  }
  if (status === 'completed' && report && report.passed) {
    if (delivery.check_only) {
      if (noOriginals)
        return {
          kind: 'current_only',
          tone: 'pass',
          title: 'Current tests passed',
          detail: 'No original test files were found, so only the current suite was checked.',
          next: 'Only current tests ran, so no original assertions were protected.',
        };
      if (report.original?.replay)
        return {
          kind: 'local_passed',
          tone: 'pass',
          title: 'Current tests passed',
          detail: 'Original tests were replayed and passed.',
          next: 'Review the result or continue editing and retest.',
        };
      return {
        kind: 'local_passed',
        tone: 'pass',
        title: 'Current tests passed',
        detail: 'Original test files were unchanged.',
        next: 'Review the result or continue editing and retest.',
      };
    }
    if (noOriginals)
      return {
        kind: 'current_only',
        tone: 'pass',
        title: 'Current tests passed',
        detail: 'No original test files were found, so only the current suite was checked.',
        next: 'Review the candidate changes and their blocked reasons before applying.',
      };
    const replayed = report.original?.replay === true;
    return {
      kind: 'verified',
      tone: 'pass',
      title: 'Verified',
      // Unchanged original files are the current suite; do not claim they
      // were replayed separately.
      detail: replayed
        ? 'Current tests and replayed original tests passed.'
        : 'Current tests passed; protected original test files were unchanged.',
      next: 'Review the candidate patch, then apply it to the project folder.',
    };
  }
  if (changeStatus === 'review_ready')
    return {
      kind: 'review_ready',
      tone: 'info',
      title: 'Ready for review',
      detail: 'The candidate patch is ready for review.',
      next: 'Review every file and the diff before applying.',
    };
  return {
    kind: 'completed',
    tone: 'info',
    title: 'Completed',
    detail: report?.problem || '',
    next: 'Open the test report for details.',
  };
}

function handoffModel(run, targetProfile = null, profiles = []) {
  if (!run) return null;
  const providerKey = (profile) => {
    if (!profile) return '';
    return profile.engine === 'api' ? 'api:' + (profile.connection_id || '') : profile.engine || '';
  };
  const lead = run.assignment?.lead || null;
  const previousEngine = providerKey(lead) || run.lead_engine || run.lead_agent || '';
  const targetEngine = providerKey(targetProfile);
  const budget = budgetModel(run.budget);
  const stopReason = effectiveBudgetStopReason(run.budget);
  const baseline = Array.isArray(run.events)
    ? run.events.find((event) => event?.type === 'test_baseline')
    : null;
  const report = latestReportOf(run);
  return {
    parentId: run.id,
    task: run.task || '',
    targetId: targetProfile?.id || '',
    targetName: targetProfile?.name || '',
    targetEngine,
    previousEngine,
    switchesProvider: !!(targetEngine && previousEngine && targetEngine !== previousEngine),
    originalTests: !!(baseline && baseline.files > 0),
    originalFiles: baseline?.files || 0,
    originalDigest: typeof baseline?.digest === 'string' ? baseline.digest : '',
    remaining: budget
      ? {
          ...budget.remaining,
          missing_usage: budget.missing_usage,
          hasLimits: budget.hasLimits,
        }
      : null,
    limits: budget?.limits || null,
    failure: report
      ? report.original?.replay && !report.passed
        ? 'original_failed'
        : !report.passed
          ? 'current_failed'
          : 'not_verified'
      : stopReason
        ? 'stopped'
        : 'cli_failed',
    stopReason: stopReason || null,
  };
}

function handoffConfirmKey(handoff) {
  if (handoff?.switchesProvider)
    return 'Send this repair handoff to {name}? It will call another provider with the task goal, candidate changes, original tests and remaining budget. Nothing has been sent yet.';
  return 'Send this repair handoff to {name}? It keeps the task goal, candidate changes, original tests and remaining budget. Nothing has been sent yet.';
}

// --- Plan evidence (P1-01) ------------------------------------------------
// Approved assignments are linked only to explicitly associated checks and
// real contributor/repair records. A passing global suite never proves an
// individual assignment; missing or unlinked evidence stays pending.
const planEvidenceStatusKeys = {
  evidenced: 'Has evidence',
  unchecked: 'Pending check',
  failed: 'Failed',
};

function planEvidenceText(value) {
  return typeof value === 'string' ? value.trim() : value == null ? '' : String(value).trim();
}

function planEvidenceStrings(value) {
  if (Array.isArray(value)) return value.map(planEvidenceText).filter(Boolean);
  const text = planEvidenceText(value);
  return text ? [text] : [];
}

function planEvidencePath(value) {
  return planEvidenceText(value)
    .replace(/\\/g, '/')
    .replace(/^(?:\.\/)+/, '')
    .replace(/^\/+/, '');
}

function planEvidenceUnique(values) {
  const seen = new Set();
  const result = [];
  for (const raw of Array.isArray(values) ? values : []) {
    const text = planEvidenceText(raw);
    if (!text || seen.has(text)) continue;
    seen.add(text);
    result.push(text);
  }
  return result;
}

function planEvidenceRecheck(raw) {
  if (!raw || typeof raw !== 'object') return null;
  for (const key of [
    'verified',
    'rechecked',
    'retest_passed',
    'verification_passed',
    'retested',
    'passed',
    'recheck',
    'retest',
    'verification',
  ]) {
    if (!Object.hasOwn(raw, key) || raw[key] === undefined || raw[key] === null) continue;
    const value = raw[key];
    if (typeof value === 'boolean') return value;
    if (typeof value === 'object') {
      if (typeof value.passed === 'boolean') return value.passed;
      const summary = planEvidenceText(
        value.summary || value.message || value.text || value.status || value.detail || '',
      ).toLowerCase();
      if (['passed', 'pass', 'ok', 'true', 'success', 'completed', 'green'].includes(summary))
        return true;
      if (['failed', 'fail', 'false', 'error', 'rejected', 'red'].includes(summary)) return false;
      continue;
    }
    const text = planEvidenceText(value).toLowerCase();
    if (['passed', 'pass', 'ok', 'true', 'success', 'completed', 'green'].includes(text))
      return true;
    if (['failed', 'fail', 'false', 'error', 'rejected', 'red'].includes(text)) return false;
  }
  return null;
}

function planEvidencePositiveInt(value) {
  const number = Number(value);
  return Number.isInteger(number) && number > 0 ? number : null;
}

function planEvidenceRoundOf(raw) {
  for (const key of [
    'round',
    'attempt',
    'repair_round',
    'repairRound',
    'iteration',
    'repair_index',
    'index',
  ]) {
    const value = planEvidencePositiveInt(raw?.[key]);
    if (value !== null) return value;
  }
  const match = /\b(?:round|attempt)\s*#?\s*(\d+)\b/i.exec(planEvidenceText(raw?.task));
  if (match) return planEvidencePositiveInt(match[1]);
  return null;
}

function planEvidenceModel(options = {}) {
  const plan = options.plan && typeof options.plan === 'object' ? options.plan : null;
  const record = options.record && typeof options.record === 'object' ? options.record : null;
  const changes = options.changes && typeof options.changes === 'object' ? options.changes : null;
  const attribution =
    (options.attribution && typeof options.attribution === 'object' ? options.attribution : null) ||
    (changes?.attribution && typeof changes.attribution === 'object' ? changes.attribution : null) ||
    (record?.attribution && typeof record.attribution === 'object' ? record.attribution : null) ||
    (plan?.attribution && typeof plan.attribution === 'object' ? plan.attribution : null);

  const names = new Map();
  const addName = (person) => {
    if (!person || typeof person !== 'object') return;
    const id = planEvidenceText(person.id || person.agent_id || person.profile_id);
    const name = planEvidenceText(person.name);
    if (id && name && !names.has(id)) names.set(id, name);
  };
  addName(record?.assignment?.lead);
  addName(record?.assignment?.reviewer);
  for (const key of ['workers', 'parallel', 'participants']) {
    if (Array.isArray(record?.assignment?.[key])) record.assignment[key].forEach(addName);
  }
  if (Array.isArray(record?.workers)) record.workers.forEach(addName);
  if (Array.isArray(options.profiles)) options.profiles.forEach(addName);
  if (options.names instanceof Map) {
    for (const [key, value] of options.names) {
      const id = planEvidenceText(key);
      const name = planEvidenceText(value);
      if (id && name && !names.has(id)) names.set(id, name);
    }
  } else if (options.names && typeof options.names === 'object') {
    for (const [key, value] of Object.entries(options.names)) {
      const id = planEvidenceText(key);
      const name = planEvidenceText(value);
      if (id && name && !names.has(id)) names.set(id, name);
    }
  }
  if (typeof catalog !== 'undefined' && Array.isArray(catalog?.profiles)) {
    catalog.profiles.forEach(addName);
  }
  const fallbackNames = { claude: 'Claude Code', codex: 'Codex', api: 'Custom API' };
  const resolveName = (id) => {
    const clean = planEvidenceText(id);
    if (!clean) return '';
    if (typeof options.nameFor === 'function') {
      try {
        const value = planEvidenceText(options.nameFor(clean));
        if (value) return value;
      } catch {
        // Fall back to recorded profile names.
      }
    }
    if (names.has(clean)) return names.get(clean);
    if (typeof profile === 'function') {
      try {
        const person = profile(clean);
        if (person && typeof person.name === 'string' && person.name.trim())
          return person.name.trim();
      } catch {
        // The global profile lookup is optional in isolated tests.
      }
    }
    return fallbackNames[clean] || clean;
  };

  // Final merged files come from the candidate changes or recorded final
  // attribution paths. Contributor records from dropped files never count.
  const finalPaths = [];
  const addFinalFiles = (value) => {
    const list = typeof value === 'string' ? [value] : Array.isArray(value) ? value : [];
    for (const item of list) {
      const raw =
        typeof item === 'string'
          ? item
          : item && typeof item === 'object'
            ? item.path || item.file || ''
            : '';
      const path = planEvidencePath(raw);
      if (path && !finalPaths.includes(path)) finalPaths.push(path);
    }
  };
  addFinalFiles(changes?.files);
  addFinalFiles(record?.changes?.files);
  addFinalFiles(record?.candidate_changes?.files);
  addFinalFiles(record?.final_files);
  addFinalFiles(record?.finalFiles);
  if (attribution) {
    addFinalFiles(attribution.paths);
    addFinalFiles(attribution.files);
    addFinalFiles(attribution.final_files);
  }

  const contributors = new Map();
  const addContributor = (path, ids) => {
    const clean = planEvidencePath(path);
    if (!clean) return;
    const list = contributors.get(clean) || [];
    for (const id of planEvidenceStrings(ids)) {
      if (!list.includes(id)) list.push(id);
    }
    if (list.length) contributors.set(clean, list);
  };
  const contributorIdsOf = (raw) =>
    planEvidenceUnique([
      ...planEvidenceStrings(raw?.contributors),
      ...planEvidenceStrings(raw?.agents),
      ...planEvidenceStrings(raw?.agent_ids),
      ...planEvidenceStrings(raw?.agent_id),
      ...planEvidenceStrings(raw?.profile_id),
    ]);
  const addContributorSource = (source, fallbackPath = '') => {
    if (!source) return;
    if (typeof source === 'string') {
      if (fallbackPath) addContributor(fallbackPath, [source]);
      return;
    }
    if (Array.isArray(source)) {
      if (fallbackPath) {
        for (const item of source) {
          if (typeof item === 'string') addContributor(fallbackPath, [item]);
          else if (item && typeof item === 'object')
            addContributor(fallbackPath, contributorIdsOf(item));
        }
        return;
      }
      for (const item of source) addContributorSource(item, '');
      return;
    }
    if (typeof source !== 'object') return;
    if (fallbackPath) {
      addContributor(fallbackPath, contributorIdsOf(source));
      return;
    }
    if (typeof source.path === 'string' || typeof source.file === 'string') {
      addContributor(source.path || source.file, contributorIdsOf(source));
      return;
    }
    for (const [key, value] of Object.entries(source)) {
      if (key === 'contributors' || key === 'paths' || key === 'files') continue;
      if (typeof value === 'string') addContributor(key, [value]);
      else if (Array.isArray(value)) addContributor(key, value);
      else if (value && typeof value === 'object') addContributor(key, contributorIdsOf(value));
    }
  };
  addContributorSource(attribution?.contributors, '');
  addContributorSource(changes?.attribution?.contributors, '');
  addContributorSource(plan?.contributors, '');
  addContributorSource(record?.contributors, '');
  addContributorSource(changes?.contributors, '');
  addContributorSource(options.contributors, '');
  for (const list of [changes?.files, record?.changes?.files, record?.candidate_changes?.files]) {
    if (!Array.isArray(list)) continue;
    for (const file of list) {
      if (!file || typeof file !== 'object') continue;
      const path = planEvidencePath(file.path || file.file);
      const ids = contributorIdsOf(file);
      if (path && ids.length) addContributor(path, ids);
    }
  }
  const addWorkerFiles = (source) => {
    if (!source) return;
    if (Array.isArray(source)) {
      for (const item of source) {
        if (!item || typeof item !== 'object') continue;
        const id = planEvidenceText(item.agent_id || item.agent || item.profile_id || item.id);
        if (!id) continue;
        for (const path of [
          ...planEvidenceStrings(item.files),
          ...planEvidenceStrings(item.file),
          ...planEvidenceStrings(item.paths),
        ]) {
          addContributor(path, [id]);
        }
      }
      return;
    }
    if (typeof source === 'object') {
      for (const [id, value] of Object.entries(source)) {
        const agentId = planEvidenceText(id);
        if (!agentId) continue;
        const list = Array.isArray(value)
          ? value
          : value && typeof value === 'object'
            ? value.files || value.file || value.paths
            : value;
        for (const path of planEvidenceStrings(list)) addContributor(path, [agentId]);
      }
    }
  };
  addWorkerFiles(options.workerFiles);
  addWorkerFiles(record?.worker_files);
  addWorkerFiles(record?.workerFiles);
  addWorkerFiles(plan?.worker_files);

  const events = Array.isArray(record?.events) ? record.events : [];
  const repairs = [];
  const repairIndex = new Map();
  const upsertRepair = (raw, fromEvent, index) => {
    if (!raw || typeof raw !== 'object') return;
    const agentId = planEvidenceText(raw.agent || raw.agent_id || raw.profile_id || raw.id);
    const round = planEvidenceRoundOf(raw);
    const turn = planEvidencePositiveInt(raw.turn);
    const task = planEvidenceText(raw.task);
    let files = planEvidenceUnique(
      [
        ...planEvidenceStrings(raw.files),
        ...planEvidenceStrings(raw.file),
        ...planEvidenceStrings(raw.paths),
      ].map(planEvidencePath),
    );
    // Parallel repair event tasks end with "; files: a, b" in existing runs.
    if (fromEvent && !files.length && task) {
      const match = /files:\s*([^;]+?)(?:;|$)/i.exec(task);
      if (match) {
        files = planEvidenceUnique(
          match[1]
            .split(',')
            .map((item) => planEvidencePath(item))
            .filter((item) => item && item !== '(none)'),
        );
      }
    }
    let key = '';
    if (round !== null) key = 'round:' + round + ':' + agentId;
    else if (turn !== null) key = 'turn:' + turn + ':' + agentId;
    else if (fromEvent && task) key = 'task:' + agentId + ':' + task;
    else if (fromEvent) key = 'event:' + agentId + ':' + files.join(',');
    else key = 'explicit:' + index + ':' + agentId;
    let entry = repairIndex.get(key);
    if (!entry) {
      entry = {
        key,
        agent_id: agentId,
        name: resolveName(agentId),
        round,
        files: [],
        verified: null,
        failure: '',
        stop_reason: '',
        state: '',
        reason: '',
      };
      repairIndex.set(key, entry);
      repairs.push(entry);
    }
    if (round !== null) entry.round = round;
    if (agentId) entry.agent_id = agentId;
    if (agentId) entry.name = resolveName(agentId);
    for (const path of files) if (!entry.files.includes(path)) entry.files.push(path);
    const verified = planEvidenceRecheck(raw);
    if (verified !== null) entry.verified = verified;
    const failure = planEvidenceText(
      raw.failure || raw.failure_text || raw.problem || raw.diagnostic || raw.error || '',
    );
    if (failure) entry.failure = failure;
    const stopReason = planEvidenceText(raw.stop_reason ?? raw.stopReason ?? '');
    if (stopReason) entry.stop_reason = stopReason;
    const state = planEvidenceText(raw.state || raw.status || '').toLowerCase();
    if (state) entry.state = state;
    const reason = planEvidenceText(raw.reason || raw.selection_reason || '');
    if (reason) entry.reason = reason;
  };
  events.forEach((event) => {
    if (!event || typeof event !== 'object') return;
    if (planEvidenceText(event.type).toLowerCase() !== 'parallel') return;
    const phase = planEvidenceText(event.phase).toLowerCase();
    const agentId = planEvidenceText(event.agent || event.agent_id);
    const eventFiles = planEvidenceUnique(
      [...planEvidenceStrings(event.files), ...planEvidenceStrings(event.file)].map(
        planEvidencePath,
      ),
    );
    if (phase === 'repair') {
      upsertRepair(event, true, 0);
      if (agentId && planEvidenceRecheck(event) !== false) {
        for (const path of eventFiles) addContributor(path, [agentId]);
      }
      return;
    }
    if (
      agentId &&
      eventFiles.length &&
      ['worker', 'merge', 'conflict', 'synthesis'].includes(phase)
    ) {
      for (const path of eventFiles) addContributor(path, [agentId]);
    }
  });
  const explicitRepairs = [
    ...(Array.isArray(options.repairs) ? options.repairs : []),
    ...(Array.isArray(record?.repairs) ? record.repairs : []),
    ...(Array.isArray(plan?.repairs) ? plan.repairs : []),
  ];
  explicitRepairs.forEach((raw, index) => upsertRepair(raw, false, index));
  // A completed repair really changed its edited paths; record that authorship
  // when the backend did not include a separate attribution map.
  for (const repair of repairs) {
    if (!repair.agent_id || repair.verified === false || repair.state === 'failed') continue;
    const completed =
      repair.verified === true || repair.state === 'completed' || !repair.state;
    if (!completed) continue;
    for (const path of repair.files) addContributor(path, [repair.agent_id]);
  }

  const rawChecks = [];
  const pushChecks = (list, source) => {
    if (!Array.isArray(list)) return;
    for (const raw of list) {
      if (!raw || typeof raw !== 'object') continue;
      rawChecks.push({ raw, event: source === 'event' ? raw : null });
    }
  };
  pushChecks(options.checks, 'options');
  pushChecks(record?.checks, 'record');
  pushChecks(plan?.checks, 'plan');
  let hasEventReport = false;
  events.forEach((event) => {
    if (!event || typeof event !== 'object') return;
    if (planEvidenceText(event.type).toLowerCase() !== 'delivery') return;
    if (!event.report || typeof event.report !== 'object') return;
    hasEventReport = true;
    rawChecks.push({ raw: event.report, event });
  });
  if (!hasEventReport && record?.last_check && typeof record.last_check === 'object') {
    rawChecks.push({ raw: record.last_check, event: null, summary: true });
  }
  const associationOf = (raw, event) =>
    planEvidenceUnique([
      ...planEvidenceStrings(raw?.agent_ids),
      ...planEvidenceStrings(raw?.assignment_ids),
      ...planEvidenceStrings(raw?.requirements),
      ...planEvidenceStrings(raw?.requirement_ids),
      ...planEvidenceStrings(raw?.agents),
      ...planEvidenceStrings(raw?.agent_id),
      ...planEvidenceStrings(raw?.assignment_id),
      ...planEvidenceStrings(raw?.requirement_id),
      ...planEvidenceStrings(event?.agent_ids),
      ...planEvidenceStrings(event?.assignment_ids),
      ...planEvidenceStrings(event?.requirements),
      ...planEvidenceStrings(event?.requirement_ids),
      ...planEvidenceStrings(event?.agent_id),
      ...planEvidenceStrings(event?.assignment_id),
      ...planEvidenceStrings(event?.requirement_id),
    ]);
  const checks = rawChecks.map(({ raw, event, summary }) => {
    const passed =
      raw.passed === true
        ? true
        : raw.passed === false
          ? false
          : planEvidenceText(raw.status).toLowerCase() === 'passed'
            ? true
            : planEvidenceText(raw.status).toLowerCase() === 'failed'
              ? false
              : null;
    const original = !!raw.original?.replay;
    const label =
      planEvidenceText(raw.label || raw.name || (original ? 'Original tests' : 'Check')) ||
      (original ? 'Original tests' : 'Check');
    const command = planEvidenceText(raw.command);
    const associated = associationOf(raw, event);
    return {
      label,
      command,
      passed,
      associated,
      scope: associated.length ? 'assignment' : 'global',
      failed: passed === false,
      summary: summary === true,
      problem: planEvidenceText(raw.problem || raw.error || ''),
    };
  });

  const rawAssignments = Array.isArray(options.assignments)
    ? options.assignments
    : Array.isArray(plan?.assignments)
      ? plan.assignments
      : [];
  const assignments = rawAssignments
    .filter((item) => item && typeof item === 'object')
    .map((item) => ({
      agent_id: planEvidenceText(item.agent_id || item.agentId || item.profile_id || item.id),
      id: planEvidenceText(item.id || item.assignment_id),
      task: typeof item.task === 'string' ? item.task : planEvidenceText(item.task),
      acceptance: typeof item.acceptance === 'string' ? item.acceptance : '',
    }))
    .filter((item) => item.agent_id);
  const finalSet = new Set(finalPaths);
  const linkedChecks = new Set();
  const linkedRepairs = new Set();
  const results = assignments.map((assignment) => {
    const contributed = [];
    for (const [path, ids] of contributors) {
      if (ids.includes(assignment.agent_id)) contributed.push(path);
    }
    const files = [];
    const droppedFiles = [];
    for (const path of contributed) {
      if (finalSet.has(path)) files.push(path);
      else droppedFiles.push(path);
    }
    const fileModels = files.map((path) => {
      const ids = contributors.get(path) || [];
      const people = ids.map((id) => ({ id, name: resolveName(id) }));
      return {
        path,
        shared: ids.length > 1,
        contributors: people,
      };
    });
    const assignmentChecks = checks.filter(
      (check) =>
        check.associated.includes(assignment.agent_id) ||
        (assignment.id && check.associated.includes(assignment.id)),
    );
    for (const check of assignmentChecks) linkedChecks.add(check);
    const assignmentRepairs = repairs.filter((repair) => {
      if (repair.agent_id && repair.agent_id === assignment.agent_id) return true;
      return repair.files.some((path) => files.includes(path));
    });
    for (const repair of assignmentRepairs) linkedRepairs.add(repair);
    const failedChecks = assignmentChecks.filter((check) => check.passed === false);
    const passedChecks = assignmentChecks.filter((check) => check.passed === true);
    const failedRepairs = assignmentRepairs.filter((repair) => repair.verified === false);
    let status = 'unchecked';
    if (failedChecks.length || failedRepairs.length) status = 'failed';
    else if (passedChecks.length) status = 'evidenced';
    return {
      agent_id: assignment.agent_id,
      name: resolveName(assignment.agent_id),
      task: assignment.task,
      acceptance: assignment.acceptance,
      status,
      statusKey: planEvidenceStatusKeys[status],
      files: fileModels,
      droppedFiles,
      checks: assignmentChecks,
      repairs: assignmentRepairs,
    };
  });
  const finalFiles = finalPaths.map((path) => {
    const ids = contributors.get(path) || [];
    return {
      path,
      shared: ids.length > 1,
      unattributed: ids.length === 0,
      contributors: ids.map((id) => ({ id, name: resolveName(id) })),
    };
  });
  return {
    assignments: results,
    finalFiles,
    unattributedFiles: finalPaths.filter((path) => !(contributors.get(path) || []).length),
    checks,
    globalChecks: checks.filter((check) => !linkedChecks.has(check)),
    repairs,
    unlinkedRepairs: repairs.filter((repair) => !linkedRepairs.has(repair)),
    hasContributorEvidence: contributors.size > 0,
  };
}

if (typeof module !== 'undefined')
  module.exports = {
    verificationCommands,
    limitFields,
    changeStatusLabels,
    blockedReasonKeys,
    stopReasonKeys,
    usageReasonKeys,
    usageReasonKey,
    phaseKeys,
    deliveryPhaseKey,
    purposeLabel,
    usageModel,
    recommendationReasonModel,
    parseLimitsInput,
    limitsFromBudget,
    budgetModel,
    budgetOverview,
    budgetTransportOnlyMissing,
    effectiveBudgetStopReason,
    budgetStopReasonKey,
    stopReasonKey,
    budgetStopNextKey,
    looksLikeTestPath,
    runnerScopeKey,
    recommendationModel,
    preflightPlan,
    sessionRequestExtras,
    needsFullSuiteConfirmation,
    fullSuiteConfirmationModel,
    changesModel,
    changeNextStepKey,
    changeConfirm,
    blockedReasonText,
    fileStatusKey,
    diffModel,
    latestReportOf,
    latestDeliveryPhase,
    deliveryOutcome,
    verificationCallout,
    reviewVerificationModel,
    reviewVerificationRequired,
    handoffModel,
    handoffConfirmKey,
    planEvidenceStatusKeys,
    planEvidenceModel,
  };
