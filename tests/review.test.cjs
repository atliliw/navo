const test = require('node:test');
const assert = require('node:assert/strict');
const {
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
  recommendationModel,
  preflightPlan,
  sessionRequestExtras,
  changesModel,
  changeConfirm,
  blockedReasonText,
  fileStatusKey,
  diffModel,
  deliveryOutcome,
  handoffModel,
  handoffConfirmKey,
  usageModel,
  usageReasonKey,
  usageReasonKeys,
} = require('../web/review.js');
const {
  usageCallStopReasonKey,
  usageCallReasonKey,
  usageTokensUnknown,
  usageReportedTokensText,
} = require('../web/usage.js');
const { verificationSummary } = require('../web/checks.js');

const profiles = [
  { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
  { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
];

test('preflight shows baseline, dirty paths, execution folder and recommendation', () => {
  const plan = preflightPlan({
    preflight: {
      available: true,
      base_commit: 'abcdef1234567890',
      dirty_paths: ['src/app.js', 'tests/order.test.js', 'python/test_fee.py'],
      reason: null,
      execution: 'C:/Users/dev/.navo/worktrees/run-1',
      recommendation: { agent: 'codex', reason: 'Higher pass rate', samples: 7 },
    },
    suite: 'node',
    workspace: 'C:/work/shop',
    tools: { node: true, codex: true },
    profiles,
    leadId: 'claude',
  });
  assert.equal(plan.mode, 'isolated');
  assert.equal(plan.base_commit_short, 'abcdef123456');
  assert.equal(plan.execution, 'C:/Users/dev/.navo/worktrees/run-1');
  assert.equal(plan.command, 'node --test --test-reporter=tap');
  assert.deepEqual(plan.dirty_test_paths, ['tests/order.test.js', 'python/test_fee.py']);
  assert.equal(plan.needsBaselineChoice, true);
  assert.equal(plan.recommendation.name, 'Codex');
  assert.equal(plan.recommendation.samples, 7);
  assert.equal(plan.recommendation.manual, true);
  assert.equal(plan.recommendation.insufficient, false);
  assert.equal(plan.recommendation.available, true);
});

test('unavailable isolation explains why and keeps only local checks possible', () => {
  const plan = preflightPlan({
    preflight: {
      available: false,
      base_commit: '',
      dirty_paths: [],
      reason: 'Not a Git repository',
      execution: '',
      recommendation: { agent: 'claude', reason: 'Only available agent', samples: 2 },
    },
    suite: 'node',
    workspace: 'C:/work/plain',
    tools: { node: true },
    profiles,
    leadId: 'claude',
  });
  assert.equal(plan.mode, 'unavailable');
  assert.equal(plan.canIsolate, false);
  assert.equal(plan.reason, 'Not a Git repository');
  assert.equal(plan.recommendation.insufficient, true);
  assert.equal(plan.recommendation.matches, true);
  assert.equal(plan.recommendation.manual, false);
});

test('request extras default verified tasks to isolation and omit legacy fields otherwise', () => {
  assert.deepEqual(sessionRequestExtras({ suite: 'node', checkOnly: false }), { isolate: true });
  assert.deepEqual(sessionRequestExtras({ suite: 'node', checkOnly: false, isolate: false }), {
    isolate: false,
  });
  assert.deepEqual(sessionRequestExtras({ suite: 'node', checkOnly: true }), {});
  assert.deepEqual(
    sessionRequestExtras({
      suite: 'node',
      checkOnly: false,
      limits: { max_seconds: 120, max_agent_calls: 3, max_reported_tokens: 50000 },
      resumeCandidate: true,
      newBaseline: true,
    }),
    {
      isolate: true,
      limits: { max_seconds: 120, max_agent_calls: 3, max_reported_tokens: 50000 },
      resume_candidate: true,
      new_baseline: true,
    },
  );
  assert.deepEqual(sessionRequestExtras({ suite: 'python', checkOnly: true, newBaseline: true }), {
    new_baseline: true,
  });
  assert.deepEqual(sessionRequestExtras({ suite: '', isolate: true, resumeCandidate: true }), {});
  assert.deepEqual(
    sessionRequestExtras({
      suite: 'node',
      limits: { max_seconds: 0, max_agent_calls: -1, max_reported_tokens: 10 },
    }),
    { isolate: true, limits: { max_reported_tokens: 10 } },
  );
});

test('limits require positive whole numbers and empty fields stay unrestricted', () => {
  assert.deepEqual(parseLimitsInput({}).limits, null);
  assert.equal(parseLimitsInput({}).valid, true);
  const valid = parseLimitsInput({
    max_seconds: '300',
    max_agent_calls: ' 3 ',
    max_reported_tokens: '',
  });
  assert.equal(valid.valid, true);
  assert.deepEqual(valid.limits, { max_seconds: 300, max_agent_calls: 3 });
  for (const bad of ['0', '-4', '1.5', 'abc', '1e3']) {
    const result = parseLimitsInput({ max_agent_calls: bad });
    assert.equal(result.valid, false);
    assert.ok(result.errors.max_agent_calls);
    assert.equal(result.limits, null);
  }
  assert.equal(parseLimitsInput({ max_seconds: '9007199254740992' }).valid, false);
});

test('budget report marks missing usage and never claims a known token remainder', () => {
  const budget = budgetModel({
    limits: { max_seconds: 300, max_agent_calls: 3, max_reported_tokens: 80000 },
    elapsed_ms: 42000,
    calls: 2,
    reported_tokens: 30000,
    missing_usage: 1,
    stop_reason: 'no_progress',
    phases: [
      { phase: 'implement', elapsed_ms: 20000, calls: 1, reported_tokens: 12000, missing_usage: 0 },
      { phase: 'repair', elapsed_ms: 22000, calls: 1, reported_tokens: 18000, missing_usage: 1 },
    ],
  });
  assert.equal(budget.hasLimits, true);
  assert.equal(budget.remaining.seconds_ms, 258000);
  assert.equal(budget.remaining.calls, 1);
  assert.equal(budget.remaining.tokensKnown, false);
  assert.equal(budget.remaining.tokens, null);
  assert.equal(budget.missing_usage, 1);
  assert.equal(budget.usageComplete, false);
  assert.equal(budget.phases.length, 2);
  assert.equal(budget.phases[1].missing_usage, 1);
  assert.equal(
    stopReasonKey(budget.stop_reason),
    'Stopped after repeated attempts made no progress',
  );
  assert.match(budgetStopNextKey(budget.stop_reason), /adjust the limits/);
  assert.deepEqual(limitsFromBudget({ limits: budget.limits }), {
    max_seconds: '300',
    max_agent_calls: '3',
    max_reported_tokens: '80000',
  });
  const clean = budgetModel({
    limits: { max_reported_tokens: 100 },
    elapsed_ms: 1000,
    calls: 1,
    reported_tokens: 40,
    phases: [],
  });
  assert.equal(clean.remaining.tokens, 60);
  assert.equal(clean.remaining.tokensKnown, true);
  assert.deepEqual(budgetOverview([{ budget }, { budget: clean }, {}]), {
    tasks: 2,
    calls: 3,
    tokens: 30040,
    missing: 1,
    stopped: 1,
  });
});

test('transport-only missing usage requires flagged transient retries for every missing call', () => {
  const retry = {
    missing_usage: true,
    usage_reason: 'transport_error',
    transient_retry: true,
  };
  assert.equal(budgetTransportOnlyMissing({ missing_usage: 1, ledger: [retry] }), true);
  assert.equal(
    budgetTransportOnlyMissing({
      missing_usage: 2,
      ledger: [retry, { ...retry, call_id: 'b' }, { missing_usage: false }],
    }),
    true,
  );
  // Older records without the transient_retry flag stay treated as real missing usage.
  assert.equal(
    budgetTransportOnlyMissing({
      missing_usage: 1,
      ledger: [{ missing_usage: true, usage_reason: 'transport_error' }],
    }),
    false,
  );
  assert.equal(
    budgetTransportOnlyMissing({
      missing_usage: 1,
      ledger: [{ ...retry, transient_retry: false }],
    }),
    false,
  );
  // The flag alone is not enough; a transport reason must also be recorded.
  assert.equal(
    budgetTransportOnlyMissing({
      missing_usage: 1,
      ledger: [{ ...retry, usage_reason: 'request_failed' }],
    }),
    false,
  );
  // The flagged missing count must match the recorded missing usage exactly.
  assert.equal(budgetTransportOnlyMissing({ missing_usage: 2, ledger: [retry] }), false);
  assert.equal(
    budgetTransportOnlyMissing({ missing_usage: 1, ledger: [retry, { ...retry, call_id: 'b' }] }),
    false,
  );
  assert.equal(budgetTransportOnlyMissing({ missing_usage: 0, ledger: [retry] }), false);
});

test('preflight recommendation resolves profiles and respects manual selection', () => {
  const disabled = profiles.map((p) => (p.id === 'codex' ? { ...p, enabled: false } : p));
  const rec = recommendationModel(
    { agent: 'codex', reason: 'Fast', samples: 6 },
    disabled,
    'claude',
    { codex: true },
  );
  assert.equal(rec.profile.id, 'codex');
  assert.equal(rec.available, false);
  assert.equal(rec.manual, true);
  assert.equal(rec.currentName, 'Claude Code');
  const byEngine = recommendationModel(
    { agent: 'claude', reason: 'Default', samples: 0 },
    profiles,
    'claude',
    { claude: true },
  );
  assert.equal(byEngine.agent, 'claude');
  assert.equal(byEngine.matches, true);
  assert.equal(byEngine.manual, false);
  assert.equal(byEngine.insufficient, true);
  assert.equal(recommendationModel(null, profiles, 'claude'), null);
});

test('review state gates apply, undo and discard on status and blocked reasons', () => {
  const ready = changesModel({
    status: 'review_ready',
    base_commit: 'abc',
    fingerprint: 'f'.repeat(64),
    diff: '--- a/a.js\n+++ b/a.js\n@@ -1 +1 @@\n-old\n+new\n',
    files: [
      { path: 'src/a.js', status: 'modified', test: false },
      { path: 'tests/a.test.js', status: 'added', test: true },
    ],
    blocked_reasons: [],
  });
  assert.equal(ready.canApply, true);
  assert.equal(ready.canUndo, false);
  assert.equal(ready.canDiscard, true);
  assert.equal(ready.testFiles.length, 1);
  assert.equal(ready.sourceFiles.length, 1);
  assert.equal(ready.statusKey, 'Ready for review');
  const blocked = changesModel({
    status: 'review_ready',
    fingerprint: 'f'.repeat(64),
    files: [{ path: 'a.js', status: 'modified', test: false }],
    blocked_reasons: ['original_tests_failed'],
  });
  assert.equal(blocked.canApply, false);
  assert.equal(blocked.blocked, true);
  assert.equal(blockedReasonText('original_tests_failed'), 'Original tests still fail');
  const applied = changesModel({
    status: 'applied',
    fingerprint: 'a'.repeat(64),
    files: [{ path: 'a.js', status: 'modified', test: false }],
    blocked_reasons: [],
  });
  assert.equal(applied.canApply, false);
  assert.equal(applied.canUndo, true);
  assert.equal(applied.canDiscard, false);
  assert.equal(
    changesModel({
      status: 'applied',
      fingerprint: 'a'.repeat(64),
      files: [],
      blocked_reasons: ['conflict'],
    }).canUndo,
    false,
  );
  const missingFingerprint = changesModel({ status: 'review_ready', files: [{ path: 'a.js' }] });
  assert.equal(missingFingerprint.canApply, false);
  assert.equal(changesModel({ status: 'discarded', fingerprint: 'x' }).canDiscard, false);
  assert.equal(changesModel({ status: 'needs_repair', fingerprint: 'x' }).canDiscard, true);
  assert.equal(changesModel(null), null);
});

test('confirmations show the target project and affected file count', () => {
  const model = changesModel({
    status: 'review_ready',
    fingerprint: 'f',
    files: [{ path: 'a.js' }, { path: 'b.js', test: true }],
  });
  const apply = changeConfirm('apply', model, 'C:/work/shop');
  assert.match(apply.key, /Apply \{n\}/);
  assert.deepEqual(apply.values, { n: 2, path: 'C:/work/shop' });
  const undo = changeConfirm('undo', model, 'C:/work/shop');
  assert.match(undo.key, /Undo this patch/);
  assert.deepEqual(undo.values, { n: 2, path: 'C:/work/shop' });
  const discard = changeConfirm('discard', model, 'C:/work/shop');
  assert.deepEqual(discard.values, { n: 2, path: 'C:/work/shop' });
});

test('diff and file status rendering classify git output without HTML', () => {
  const diff = diffModel(
    [
      'diff --git a/a.js b/a.js',
      'index 111..222 100644',
      '--- a/a.js',
      '+++ b/a.js',
      '@@ -1 +1 @@',
      '-old',
      '+new',
      ' same',
    ].join('\n'),
  );
  assert.deepEqual(
    diff.rows.map((row) => row.kind),
    ['meta', 'meta', 'meta', 'meta', 'hunk', 'del', 'add', 'context'],
  );
  assert.equal(diff.truncated, false);
  assert.equal(diffModel('a\nb\nc', 2).truncated, true);
  assert.equal(diffModel('').rows.length, 0);
  assert.equal(fileStatusKey(' A'), 'Added');
  assert.equal(fileStatusKey('added'), 'Added');
  assert.equal(fileStatusKey('deleted'), 'Deleted');
  assert.equal(fileStatusKey('R100'), 'Renamed');
  assert.equal(fileStatusKey('T'), 'Type changed');
  assert.equal(fileStatusKey('modified'), 'Modified');
  assert.equal(looksLikeTestPath('tests/order.test.js'), true);
  assert.equal(looksLikeTestPath('src\\__tests__\\fee.js'), true);
  assert.equal(looksLikeTestPath('src/order.js'), false);
});

// Fixtures mirror the serde output of delivery::Check and
// orchestrator::CollaborationEvent.
function checkReport(overrides = {}) {
  return {
    diagnostic: {
      expected: null,
      actual: null,
      case: null,
      location: null,
      detail: null,
      failed: null,
      skipped: null,
    },
    command: 'node --test --test-reporter=tap',
    exit_code: 0,
    duration_ms: 1200,
    passed: true,
    tests: 4,
    log: '',
    problem: null,
    ...overrides,
  };
}

function originalComparison(overrides = {}) {
  return {
    files: 1,
    changed: 0,
    removed: 0,
    paths: [],
    replay: false,
    ...overrides,
  };
}

function baselineEvent(files = 1, digest = 'a'.repeat(64)) {
  return { type: 'test_baseline', digest, files };
}

function deliveryEvent(report, phase = 'tested', attempt = 1) {
  return { type: 'delivery', attempt, phase, report };
}

test('outcomes distinguish runner, empty suite, failures, verification and apply state', () => {
  const base = {
    delivery: { suite: 'node', repairs: 1, check_only: false },
    events: [baselineEvent()],
  };
  const reportEvent = (report, phase = 'tested') => ({
    ...base,
    events: [...base.events, deliveryEvent(report, phase)],
  });
  const completed = {
    ...reportEvent(checkReport({ original: originalComparison() })),
    status: 'completed',
  };
  assert.equal(deliveryOutcome(completed, null, { tools: { node: true } }).kind, 'verified');
  const zeroProtected = {
    ...completed,
    events: [
      baselineEvent(0),
      deliveryEvent(checkReport({ original: originalComparison({ files: 0 }) })),
    ],
  };
  assert.equal(
    deliveryOutcome(zeroProtected, null, { tools: { node: true } }).kind,
    'current_only',
  );
  assert.equal(
    deliveryOutcome(completed, { status: 'applied' }, { tools: { node: true } }).kind,
    'applied',
  );
  assert.equal(
    deliveryOutcome(completed, { status: 'reverted' }, { tools: { node: true } }).kind,
    'reverted',
  );
  assert.equal(
    deliveryOutcome(completed, { status: 'discarded' }, { tools: { node: true } }).kind,
    'discarded',
  );
  assert.equal(deliveryOutcome(completed, null, { tools: { node: false } }).kind, 'runner_missing');
  const empty = {
    ...reportEvent(
      checkReport({
        passed: false,
        tests: 0,
        exit_code: 0,
        problem: 'No successful tests detected',
        original: originalComparison(),
      }),
    ),
    status: 'failed',
  };
  assert.equal(deliveryOutcome(empty, null, { tools: { node: true } }).kind, 'no_tests');
  const currentFailed = {
    ...reportEvent(
      checkReport({
        passed: false,
        tests: 3,
        exit_code: 1,
        problem: 'exit status: 1',
        original: originalComparison(),
        diagnostic: { ...checkReport().diagnostic, failed: 1 },
      }),
    ),
    status: 'failed',
  };
  assert.equal(
    deliveryOutcome(currentFailed, null, { tools: { node: true } }).kind,
    'current_failed',
  );
  const originalFailed = {
    ...reportEvent(
      checkReport({
        passed: false,
        tests: 2,
        exit_code: 1,
        problem: 'exit status: 1',
        original: originalComparison({
          changed: 1,
          paths: ['tests/order.test.js'],
          replay: true,
        }),
        diagnostic: { ...checkReport().diagnostic, failed: 1 },
      }),
      'replayed',
    ),
    status: 'failed',
  };
  const originalOutcome = deliveryOutcome(originalFailed, null, { tools: { node: true } });
  assert.equal(originalOutcome.kind, 'original_failed');
  assert.match(originalOutcome.next, /repair handoff/);
  const blocked = {
    delivery: base.delivery,
    status: 'failed',
    error: 'Original tests unavailable',
    events: [
      baselineEvent(),
      deliveryEvent(
        checkReport({
          passed: false,
          tests: 0,
          exit_code: null,
          duration_ms: 0,
          problem: 'Original tests unavailable',
        }),
        'blocked',
      ),
    ],
  };
  assert.equal(deliveryOutcome(blocked, null, { tools: { node: true } }).kind, 'blocked');
  const cli = {
    delivery: base.delivery,
    status: 'failed',
    error: 'Claude CLI exited with code 1',
    events: [baselineEvent(), deliveryEvent(null, 'snapshot'), deliveryEvent(null, 'implement')],
  };
  assert.equal(deliveryOutcome(cli, null, { tools: { node: true } }).kind, 'cli_failed');
  const stopped = {
    ...cli,
    budget: { stop_reason: 'max_agent_calls', calls: 3, limits: { max_agent_calls: 3 } },
  };
  assert.equal(deliveryOutcome(stopped, null, { tools: { node: true } }).kind, 'budget_stopped');
  assert.equal(deliveryOutcome({ task: 'chat', status: 'completed', events: [] }).kind, 'ordinary');
});

test('zero protected tests and missing delivery reports never claim verification', () => {
  const delivery = { suite: 'node', repairs: 1, check_only: false };
  const zeroProtected = {
    delivery,
    status: 'completed',
    events: [
      baselineEvent(0, 'b'.repeat(64)),
      deliveryEvent(checkReport({ original: originalComparison({ files: 0 }) })),
    ],
  };
  const zeroOutcome = deliveryOutcome(zeroProtected, null, { tools: { node: true } });
  assert.equal(zeroOutcome.kind, 'current_only');
  assert.notEqual(zeroOutcome.kind, 'verified');
  assert.match(zeroOutcome.detail, /No original test files were found/);

  const missingReport = {
    delivery,
    status: 'completed',
    events: [baselineEvent(), deliveryEvent(null)],
  };
  const missingOutcome = deliveryOutcome(missingReport, null, { tools: { node: true } });
  assert.equal(missingOutcome.kind, 'completed');
  assert.notEqual(missingOutcome.kind, 'verified');
  assert.equal(missingOutcome.tone, 'info');

  const legacy = { delivery, status: 'completed', events: [baselineEvent()] };
  const legacyOutcome = deliveryOutcome(legacy, null, { tools: { node: true } });
  assert.equal(legacyOutcome.kind, 'completed');
  assert.notEqual(legacyOutcome.kind, 'verified');
});

test('handoff preserves the task, original tests, remaining budget and provider switch', () => {
  const run = {
    id: 'parent',
    task: 'Fix shipping boundary',
    status: 'failed',
    lead_agent: 'claude',
    assignment: { lead: { id: 'claude', engine: 'claude', name: 'Claude Code' } },
    delivery: { suite: 'node', repairs: 1, check_only: false },
    events: [{ type: 'test_baseline', files: 2, digest: 'b'.repeat(64) }],
    budget: {
      limits: { max_seconds: 300, max_agent_calls: 4, max_reported_tokens: 1000 },
      elapsed_ms: 60000,
      calls: 1,
      reported_tokens: 400,
      missing_usage: 0,
      phases: [],
    },
  };
  const handoff = handoffModel(run, profiles[1], profiles);
  assert.equal(handoff.parentId, 'parent');
  assert.equal(handoff.task, 'Fix shipping boundary');
  assert.equal(handoff.switchesProvider, true);
  assert.equal(handoff.originalTests, true);
  assert.equal(handoff.originalFiles, 2);
  assert.equal(handoff.remaining.seconds_ms, 240000);
  assert.equal(handoff.remaining.calls, 3);
  assert.equal(handoff.remaining.tokens, 600);
  assert.equal(handoff.limits.max_agent_calls, 4);
  assert.match(handoffConfirmKey(handoff), /another provider/);
  const same = handoffModel(run, profiles[0], profiles);
  assert.equal(same.switchesProvider, false);
  assert.doesNotMatch(handoffConfirmKey(same), /another provider/);
});

test('usage model separates reported calls from failed retries and unknown missing usage', () => {
  const model = usageModel({
    total_tokens: 350,
    prompt_bytes: 120,
    calls: [
      { call_id: 'a', phase: 'implement', input_tokens: 100, output_tokens: 40, prompt_bytes: 80 },
      { call_id: 'b', phase: 'implement', input_tokens: 160, output_tokens: 50, prompt_bytes: 40 },
      // Duplicate call IDs from handoff views are counted once.
      { call_id: 'b', phase: 'implement', input_tokens: 160, output_tokens: 50, prompt_bytes: 40 },
      { call_id: 'c', phase: 'repair', missing_usage: true, usage_reason: 'transport_error' },
      { call_id: 'd', phase: 'repair', missing_usage: true, usage_reason: 'request_failed' },
      { call_id: 'f', phase: 'review', missing_usage: true, usage_reason: 'provider_omitted' },
      { call_id: 'g', phase: 'review', missing_usage: true },
      { call_id: 'h', phase: 'review', missing_usage: true, usage_reason: 'unexpected_reason' },
    ],
  });
  assert.equal(model.calls.length, 7);
  assert.equal(model.total_tokens, 350);
  assert.equal(model.prompt_bytes, 120);
  assert.equal(model.missing_usage, 5);
  assert.equal(model.failed_without_usage, 2);
  assert.equal(model.successful_without_usage, 1);
  assert.equal(model.interrupted_without_usage, 0);
  assert.equal(model.unknown_missing_usage, 2);
  assert.deepEqual(model.reason_counts, {
    transport_error: 1,
    request_failed: 1,
    provider_omitted: 1,
    interrupted: 0,
    unknown: 2,
  });
  assert.equal(model.complete, false);
  assert.equal(model.reported_calls, 2);
  const implement = model.phases.find((phase) => phase.phase === 'implement');
  assert.equal(implement.calls, 2);
  assert.equal(implement.reported_tokens, 350);
  assert.equal(implement.missing_usage, 0);
  const repair = model.phases.find((phase) => phase.phase === 'repair');
  assert.equal(repair.failed_without_usage, 2);
  const review = model.phases.find((phase) => phase.phase === 'review');
  assert.equal(review.successful_without_usage, 1);
  assert.equal(review.unknown_missing_usage, 2);
});

test('usage model counts interrupted calls and labels per-call reasons once', () => {
  const model = usageModel({
    total_tokens: 0,
    calls: [
      { call_id: 'i1', phase: 'implement', missing_usage: true, usage_reason: 'interrupted' },
      { call_id: 'i2', phase: 'test', missing_usage: true, usage_reason: 'interrupted' },
      { call_id: 'i3', phase: 'test', input_tokens: 20, output_tokens: 5 },
    ],
  });
  assert.equal(model.interrupted_without_usage, 2);
  assert.equal(model.reason_counts.interrupted, 2);
  assert.equal(model.total_tokens, 0);
  assert.equal(model.total_tokens_known, false);
  assert.equal(model.complete, false);
  assert.equal(usageReasonKey('interrupted'), 'Interrupted before usage was reported');
  assert.equal(Object.keys(usageReasonKeys).length, 4);
  assert.equal(
    usageCallReasonKey({ usage_reason: 'transport_error' }),
    'Network error before a reply; usage not reported',
  );
  assert.equal(usageCallReasonKey({ usage_reason: 'request_failed' }), 'Request failed; usage not reported');
  assert.equal(
    usageCallReasonKey({ usage_reason: 'provider_omitted' }),
    'Reply completed without usage stats',
  );
  assert.equal(usageCallReasonKey({ usage_reason: 'interrupted' }), 'Interrupted before usage was reported');
  assert.equal(usageCallReasonKey({ usage_reason: 'unexpected_reason' }), '');
  assert.equal(usageCallStopReasonKey({ stop_reason: 'missing_usage' }), 'Usage unknown');
});

test('usage model distinguishes explicit zero totals from omitted and legacy records', () => {
  const zero = usageModel({
    total_tokens: 0,
    prompt_bytes: 0,
    calls: [
      { call_id: 'z1', phase: 'implement', input_tokens: 0, output_tokens: 0, prompt_bytes: 0 },
    ],
  });
  assert.equal(zero.total_tokens, 0);
  assert.equal(zero.total_tokens_explicit, true);
  assert.equal(zero.total_tokens_known, true);
  assert.equal(zero.has_reported_usage, true);
  assert.equal(zero.reported_calls, 1);
  assert.equal(zero.missing_usage, 0);
  assert.equal(zero.complete, true);
  assert.equal(usageReportedTokensText(zero), '0');
  assert.equal(usageTokensUnknown(zero), false);

  const callZero = usageModel({
    calls: [{ call_id: 'z2', phase: 'implement', input_tokens: 0, output_tokens: 0 }],
  });
  assert.equal(callZero.total_tokens, 0);
  assert.equal(callZero.total_tokens_explicit, false);
  assert.equal(callZero.total_tokens_known, true);
  assert.equal(usageReportedTokensText(callZero), '0');
  assert.equal(usageTokensUnknown(callZero), false);

  const omittedTotal = usageModel({
    total_tokens: null,
    prompt_bytes: null,
    calls: [
      { call_id: 'm1', phase: 'review', missing_usage: true, usage_reason: 'provider_omitted' },
    ],
  });
  assert.equal(omittedTotal.total_tokens_explicit, false);
  assert.equal(omittedTotal.total_tokens_known, false);
  assert.equal(omittedTotal.prompt_bytes, 0);
  assert.equal(omittedTotal.missing_usage, 1);
  assert.equal(omittedTotal.successful_without_usage, 1);
  assert.equal(omittedTotal.complete, false);
  assert.equal(usageReportedTokensText(omittedTotal), 'Unknown');
  assert.equal(usageTokensUnknown(omittedTotal), true);

  const omittedEmpty = usageModel({ total_tokens: null, calls: [] });
  assert.equal(omittedEmpty.total_tokens_explicit, false);
  assert.equal(omittedEmpty.total_tokens_known, false);
  assert.equal(usageReportedTokensText(omittedEmpty), 'Unknown');

  const omittedCall = usageModel({ calls: [{ call_id: 'm2', phase: 'reply' }] });
  assert.equal(omittedCall.reported_calls, 0);
  assert.equal(omittedCall.total_tokens_known, false);
  assert.equal(omittedCall.complete, false);
  assert.equal(usageReportedTokensText(omittedCall), 'Unknown');

  const legacy = usageModel({ legacy: true, total_tokens: 900, calls: [] });
  assert.equal(legacy.legacy, true);
  assert.equal(legacy.total_tokens_explicit, true);
  assert.equal(legacy.total_tokens_known, false);
  assert.equal(legacy.complete, false);
  assert.equal(usageReportedTokensText(legacy), '900');

  const legacyZero = usageModel({ legacy: true, total_tokens: 0, calls: [] });
  assert.equal(legacyZero.total_tokens_explicit, true);
  assert.equal(legacyZero.total_tokens_known, false);
  assert.equal(usageReportedTokensText(legacyZero), 'Unknown');
  assert.equal(usageTokensUnknown(legacyZero), true);
});

test('summary keeps isolate and budget facts without private logs or paths', () => {
  const run = {
    task: 'private task',
    workspace: 'private path',
    output: 'private output',
    isolate: true,
    delivery: { suite: 'node' },
    status: 'failed',
    budget: {
      limits: { max_agent_calls: 2, max_reported_tokens: 1000 },
      elapsed_ms: 1500,
      calls: 2,
      reported_tokens: 300,
      missing_usage: 1,
      stop_reason: 'max_agent_calls',
      phases: [],
    },
    events: [],
  };
  const text = verificationSummary(run, (s) => s);
  assert.match(text, /Isolated Git worktree/);
  assert.match(text, /Execution limits/);
  assert.match(text, /Stop reason · max_agent_calls/);
  assert.match(text, /did not report usage/);
  assert.doesNotMatch(text, /private/);
});
