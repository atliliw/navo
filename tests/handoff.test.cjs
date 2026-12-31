const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {
  utf8Bytes,
  handoffCanDiagnose,
  handoffClaudeCandidate,
  backendTextSegments,
  handoffBackendText,
  previewBudgetModel,
  previewBudgetEntries,
  previewBudgetUsed,
  handoffRiskWarning,
  previewModel,
  handoffFullSuiteRequired,
  handoffPayload,
  handoffConfirmLabel,
} = require('../web/handoff.js');
const { usageModel, deliveryOutcome, purposeLabel, stopReasonKey } = require('../web/review.js');
const { usageCallStopReasonKey } = require('../web/usage.js');

function read(...parts) {
  return fs.readFileSync(path.join(__dirname, '..', ...parts), 'utf8');
}
const zhCN = JSON.parse(read('web', 'locales', 'zh-CN.json'));

test('preview keeps the exact prompt, UTF-8 bytes, recipient and expiry', () => {
  const prompt = 'Repair shipping boundary\r\n  indentation\n\t"quoted"\n\u4e2d\u6587\u5185\u5bb9';
  const data = {
    preview_id: 'preview-1',
    expires_at_ms: 2500,
    profile_id: 'codex',
    recipient: 'Codex',
    purpose: 'diagnose',
    prompt,
    prompt_bytes: Buffer.byteLength(prompt, 'utf8'),
    omissions: ['Old log excerpt', 42],
    budget: { limits: { max_agent_calls: 2 }, calls: 1 },
    warning: 'A single turn may still exceed the remaining limit.',
  };
  assert.equal(utf8Bytes('\u4e2d\u6587'), 6);
  assert.equal(data.prompt_bytes, utf8Bytes(prompt));
  const preview = previewModel(data, 1000);
  assert.equal(preview.prompt, prompt);
  assert.equal(preview.prompt_bytes, data.prompt_bytes);
  assert.equal(preview.recipient, 'Codex');
  assert.equal(preview.canConfirm, true);
  assert.equal(preview.expired, false);
  assert.equal(preview.remainingMs, 1500);
  assert.deepEqual(preview.omissions, ['Old log excerpt']);
  assert.equal(preview.warning, data.warning);
  // Missing prompt_bytes falls back to the exact UTF-8 length.
  assert.equal(
    previewModel({ ...data, prompt_bytes: undefined }, 1000).prompt_bytes,
    utf8Bytes(prompt),
  );
  // Expired previews cannot be confirmed.
  const expired = previewModel(data, 2500);
  assert.equal(expired.expired, true);
  assert.equal(expired.canConfirm, false);
  // Blocked previews cannot be confirmed even before expiry.
  const blocked = previewModel(
    { ...data, blocked: 'Enforced read-only diagnosis is unavailable for this agent.' },
    1000,
  );
  assert.equal(blocked.canConfirm, false);
  assert.equal(blocked.prompt, prompt);
  // A preview without an ID cannot be confirmed.
  assert.equal(previewModel({ ...data, preview_id: '' }, 1000).canConfirm, false);
  assert.equal(previewModel(null), null);
  assert.deepEqual(handoffPayload('preview-1', 'key-1'), {
    preview_id: 'preview-1',
    idempotency_key: 'key-1',
  });
  const confirm = handoffConfirmLabel(preview);
  assert.equal(confirm.values.name, 'Codex');
  assert.ok(zhCN[confirm.key]);
});

test('preview budget separates remaining limits from missing usage', () => {
  const full = {
    limits: { max_seconds: 300, max_agent_calls: 4, max_reported_tokens: 1000 },
    elapsed_ms: 60000,
    calls: 1,
    reported_tokens: 400,
    missing_usage: 0,
    phases: [],
  };
  const model = previewBudgetModel(full);
  assert.equal(model.hasLimits, true);
  assert.equal(model.remaining.seconds_ms, 240000);
  assert.equal(model.remaining.calls, 3);
  assert.equal(model.remaining.tokens, 600);
  assert.deepEqual(previewBudgetEntries(full), [
    { key: 'Time left: {seconds} s', values: { seconds: 240 } },
    { key: 'Agent calls left: {n}', values: { n: 3 } },
    { key: 'Reported tokens left: {n}', values: { n: 600 } },
  ]);
  const missing = {
    limits: { max_reported_tokens: 1000 },
    elapsed_ms: 1000,
    calls: 2,
    reported_tokens: 300,
    missing_usage: 1,
  };
  const missingModel = previewBudgetModel(missing);
  assert.equal(missingModel.remaining.tokensKnown, false);
  assert.equal(missingModel.remaining.tokens, null);
  assert.deepEqual(previewBudgetEntries(missing), [
    { key: 'Reported tokens left: unknown (usage missing)', values: {} },
    { key: 'Some usage was not reported on the previous run.', values: {} },
  ]);
  // Handoff-style remaining fields are accepted as well.
  const remainingStyle = {
    limits: { max_seconds: 100, max_agent_calls: 2, max_reported_tokens: 500 },
    hasLimits: true,
    remaining: { seconds_ms: 50000, calls: 1, tokens: 200, tokensKnown: true },
  };
  const remainingModel = previewBudgetModel(remainingStyle);
  assert.equal(remainingModel.remaining.seconds_ms, 50000);
  assert.equal(remainingModel.remaining.calls, 1);
  assert.equal(remainingModel.remaining.tokens, 200);
  assert.deepEqual(previewBudgetEntries({}), [
    { key: 'No execution limits were set on the previous run.', values: {} },
  ]);
  assert.deepEqual(previewBudgetEntries(null), [
    { key: 'No execution limits were set on the previous run.', values: {} },
  ]);
  assert.deepEqual(previewBudgetUsed(full), {
    key: 'Used so far: {calls} call(s) · {tokens} reported tokens · {seconds} s',
    values: { calls: 1, tokens: 400, seconds: '60.0' },
  });
  assert.equal(previewBudgetUsed(remainingStyle), null);
  assert.equal(previewBudgetUsed({}), null);
  assert.ok(zhCN['Used so far: {calls} call(s) · {tokens} reported tokens · {seconds} s']);
  for (const entry of [
    ...previewBudgetEntries(full),
    ...previewBudgetEntries(missing),
    ...previewBudgetEntries({}),
    ...previewBudgetEntries(null),
  ]) {
    assert.equal(typeof zhCN[entry.key], 'string', entry.key);
    assert.notEqual(zhCN[entry.key], entry.key, entry.key);
  }
});

test('risk reminder covers exhausted limits, missing usage and earlier costs', () => {
  const base = {
    purpose: 'diagnose',
    profile_id: 'codex',
    recipient: 'Codex',
    budget: {
      limits: { max_seconds: 100, max_agent_calls: 2, max_reported_tokens: 1000 },
      elapsed_ms: 10000,
      calls: 1,
      reported_tokens: 200,
      missing_usage: 0,
    },
  };
  assert.equal(handoffRiskWarning(base), '');
  assert.equal(
    handoffRiskWarning({
      ...base,
      budget: { ...base.budget, reported_tokens: 1000 },
    }),
    'The reported token limit is reached. Further agent calls are blocked.',
  );
  assert.equal(
    handoffRiskWarning({
      ...base,
      budget: { ...base.budget, calls: 2 },
    }),
    'The agent call limit is reached. Further agent calls are blocked.',
  );
  assert.equal(
    handoffRiskWarning({
      ...base,
      budget: { ...base.budget, elapsed_ms: 100000 },
    }),
    'The time limit is reached. Further agent calls are blocked.',
  );
  assert.equal(
    handoffRiskWarning({
      ...base,
      budget: { ...base.budget, missing_usage: 1 },
    }),
    'Usage is missing on this task, so the remaining token budget cannot be confirmed.',
  );
  const usage = {
    calls: [
      {
        profile_id: 'codex',
        phase: 'diagnose',
        input_tokens: 700,
        output_tokens: 500,
        missing_usage: false,
      },
      {
        profile_id: 'claude',
        phase: 'diagnose',
        input_tokens: 5000,
        output_tokens: 5000,
        missing_usage: false,
      },
      {
        profile_id: 'codex',
        phase: 'implement',
        input_tokens: 5000,
        output_tokens: 5000,
        missing_usage: false,
      },
    ],
  };
  // Remaining tokens = 800, earlier codex diagnosis spent 1200.
  assert.match(handoffRiskWarning(base, usage), /used more reported tokens/);
  const otherUsage = {
    calls: [
      {
        profile_id: 'claude',
        phase: 'diagnose',
        input_tokens: 5000,
        output_tokens: 5000,
        missing_usage: false,
      },
    ],
  };
  assert.equal(handoffRiskWarning(base, otherUsage), '');
  const strings = [
    handoffRiskWarning({ ...base, budget: { ...base.budget, reported_tokens: 1000 } }),
    handoffRiskWarning({ ...base, budget: { ...base.budget, calls: 2 } }),
    handoffRiskWarning({ ...base, budget: { ...base.budget, elapsed_ms: 100000 } }),
    handoffRiskWarning({ ...base, budget: { ...base.budget, missing_usage: 1 } }),
    handoffRiskWarning(base, usage),
  ];
  for (const key of strings) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});

test('usage deduplicates call IDs, separates cache fields and marks missing usage', () => {
  const model = usageModel({
    calls: [
      {
        call_id: 'a',
        phase: 'implement',
        profile_id: 'claude',
        prompt_bytes: 100,
        elapsed_ms: 1000,
        input_tokens: 20000,
        output_tokens: 21141,
        missing_usage: false,
        cache_read_tokens: 5,
        cache_write_tokens: 7,
        stop_reason: 'end_turn',
      },
      {
        call_id: 'b',
        phase: 'diagnose',
        profile_id: 'codex',
        prompt_bytes: 200,
        elapsed_ms: 2000,
        input_tokens: 80000,
        output_tokens: 7675,
        missing_usage: false,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        stop_reason: null,
      },
      {
        call_id: 'b',
        phase: 'diagnose',
        profile_id: 'codex',
        prompt_bytes: 200,
        elapsed_ms: 2000,
        input_tokens: 80000,
        output_tokens: 7675,
        missing_usage: false,
      },
      {
        call_id: 'c',
        phase: 'repair',
        profile_id: 'claude',
        prompt_bytes: 50,
        elapsed_ms: 500,
        input_tokens: 0,
        output_tokens: 0,
        missing_usage: true,
      },
    ],
    total_tokens: 143310,
    missing_usage: 1,
    prompt_bytes: 350,
    legacy: false,
  });
  assert.equal(model.calls.length, 3);
  assert.equal(model.total_tokens, 143310);
  assert.equal(model.prompt_bytes, 350);
  assert.equal(model.missing_usage, 1);
  assert.equal(model.complete, false);
  assert.equal(model.legacy, false);
  assert.equal(model.calls[0].cache_read_tokens, 5);
  assert.equal(model.calls[0].cache_write_tokens, 7);
  assert.equal(model.calls[0].stop_reason, 'end_turn');
  assert.equal(model.phases.length, 3);
  const diagnose = model.phases.find((phase) => phase.phase === 'diagnose');
  assert.equal(diagnose.calls, 1);
  assert.equal(diagnose.reported_tokens, 87675);
  const repair = model.phases.find((phase) => phase.phase === 'repair');
  assert.equal(repair.missing_usage, 1);
  assert.equal(repair.reported_tokens, 0);
  // Server total is used as-is; a derived total also deduplicates.
  const derived = usageModel({
    calls: [
      {
        call_id: 'x',
        phase: 'implement',
        input_tokens: 10,
        output_tokens: 5,
        missing_usage: false,
      },
      {
        call_id: 'x',
        phase: 'implement',
        input_tokens: 10,
        output_tokens: 5,
        missing_usage: false,
      },
      {
        call_id: 'y',
        phase: 'repair',
        input_tokens: 3,
        output_tokens: 2,
        missing_usage: false,
      },
    ],
    missing_usage: 0,
  });
  assert.equal(derived.total_tokens, 20);
  assert.equal(derived.calls.length, 2);
  assert.equal(derived.complete, true);
  const legacy = usageModel({
    total_tokens: 9059,
    missing_usage: 0,
    prompt_bytes: 120,
    legacy: true,
    calls: [],
  });
  assert.equal(legacy.legacy, true);
  assert.equal(legacy.total_tokens, 9059);
  assert.equal(legacy.calls.length, 0);
  assert.equal(usageModel(null), null);
});

test('diagnosis outcomes never count as acceptance and guide repair or retry', () => {
  const completed = deliveryOutcome({
    task: 'Diagnose failure',
    status: 'completed',
    purpose: 'diagnose',
    candidate_id: 'cand-1',
    implementer_id: 'claude',
    events: [],
  });
  assert.equal(completed.kind, 'diagnosis');
  assert.equal(completed.tone, 'info');
  assert.equal(completed.title, 'Diagnosis ready');
  assert.notEqual(completed.kind, 'verified');
  const withChanges = deliveryOutcome(
    { task: 'Diagnose', status: 'completed', purpose: 'diagnose', events: [] },
    { status: 'review_ready' },
  );
  assert.equal(withChanges.kind, 'diagnosis');
  const running = deliveryOutcome({
    task: 'Diagnose',
    status: 'running',
    purpose: 'diagnose',
    events: [],
  });
  assert.equal(running.kind, 'diagnosis_running');
  assert.equal(running.title, 'Diagnosing');
  const queued = deliveryOutcome({
    task: 'Diagnose',
    status: 'queued',
    purpose: 'diagnose',
    events: [],
  });
  assert.equal(queued.kind, 'queued');
  const failed = deliveryOutcome({
    task: 'Diagnose',
    status: 'failed',
    purpose: 'diagnose',
    events: [],
  });
  assert.equal(failed.kind, 'diagnosis_failed');
  assert.equal(failed.title, 'Diagnosis did not finish');
  const stopped = deliveryOutcome({
    task: 'Diagnose',
    status: 'cancelled',
    purpose: 'diagnose',
    events: [],
  });
  assert.equal(stopped.kind, 'diagnosis_stopped');
  assert.equal(purposeLabel('diagnose'), 'Diagnosis');
  assert.equal(purposeLabel('repair'), 'Repair');
  assert.equal(purposeLabel(''), '');
  const keys = new Set();
  for (const outcome of [completed, running, queued, failed, stopped]) {
    keys.add(outcome.title);
    if (outcome.detail) keys.add(outcome.detail);
    if (outcome.next) keys.add(outcome.next);
  }
  keys.add('Diagnosis in progress. The candidate is unchanged.');
  keys.add('Diagnosis');
  keys.add('Verifying');
  for (const key of keys) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
});

test('diagnosis preview describes inline-only access and labels real-mode Codex', () => {
  const source = read('web', 'handoff.js');
  const locale = read('web', 'locales', 'zh-CN.json');
  const accessKey =
    'This is the exact text sent to {name}. In diagnosis, the agent has no tools and no file access; it only receives this inline text. The project and candidate are never shared.';
  assert.ok(source.includes(accessKey));
  assert.ok(!source.includes('read only the prepared read-only snapshot'));
  assert.equal(typeof zhCN[accessKey], 'string');
  assert.notEqual(zhCN[accessKey], accessKey);
  assert.ok(locale.includes(JSON.stringify(accessKey)));

  const profiles = [
    { id: 'claude', name: 'Claude Code', engine: 'claude', enabled: true },
    { id: 'codex', name: 'Codex', engine: 'codex', enabled: true },
  ];
  const tools = { claude: true, codex: true };
  assert.equal(handoffCanDiagnose(profiles[0], tools), true);
  assert.equal(handoffCanDiagnose(profiles[1], tools), false);
  assert.equal(handoffCanDiagnose(profiles[1], tools, { mock: true }), true);
  assert.equal(handoffCanDiagnose(profiles[1], { codex: false }, { mock: true }), false);
  assert.equal(handoffClaudeCandidate(profiles, tools, { lead_id: 'codex' }).id, 'claude');
  assert.equal(handoffClaudeCandidate(profiles, tools, { lead_id: 'claude' }).id, 'claude');
  assert.ok(source.includes("t('Read-only diagnosis unavailable')"));
  assert.ok(source.includes("format('Use {name} for diagnosis'"));
});

test('backend omissions and blocked explanations map to localized segments', () => {
  const blocked = [
    'Required handoff evidence exceeds the preview size limit. Reduce the task or remove references and generate a new preview.',
    'Read-only diagnosis is unavailable for this configuration: Read-only diagnosis is unavailable for Codex: its CLI cannot be proven tool-free',
    'Agent call limit reached: 2 of 2 call(s).',
    'Reported token limit reached: 100 of 100 tokens.',
    'Cannot verify the remaining token budget because prior usage was not reported.',
    'Execution time limit reached: maximum of 30 second(s).',
    'Execution budget is exhausted: max_seconds',
  ].join(' ');
  const segments = backendTextSegments(blocked);
  const keys = segments.filter((segment) => segment.key).map((segment) => segment.key);
  assert.ok(
    keys.includes(
      'Required handoff evidence exceeds the preview size limit. Reduce the task or remove references and generate a new preview.',
    ),
  );
  assert.ok(keys.includes('Read-only diagnosis is unavailable for this configuration: '));
  assert.ok(
    keys.includes(
      'Read-only diagnosis is unavailable for Codex: its CLI cannot be proven tool-free',
    ),
  );
  assert.ok(keys.includes('Agent call limit reached: {calls} of {max} call(s).'));
  assert.ok(keys.includes('Execution budget is exhausted: {reason}'));
  for (const key of keys) {
    assert.equal(typeof zhCN[key], 'string', key);
    assert.notEqual(zhCN[key], key, key);
  }
  const omitted = [
    'Raw test runner logs are excluded; only structured failure diagnostics are included.',
    'Diff excerpt for src/shipping.js was truncated.',
    'Diff excerpts for 2 changed file(s) were omitted to bound the preview.',
    '3 selected project reference(s) were shortened to fit the preview limit.',
    'Unrelated conversation history is excluded from this handoff prompt.',
    'No live filesystem or tool access is provided to the diagnostician.',
    'Likely credentials were redacted from the handoff prompt.',
  ];
  for (const item of omitted) {
    const parts = backendTextSegments(item);
    assert.ok(
      parts.some((part) => part.key),
      item,
    );
    for (const part of parts.filter((p) => p.key)) {
      assert.equal(typeof zhCN[part.key], 'string', part.key);
      assert.notEqual(zhCN[part.key], part.key, part.key);
    }
  }
  // Without a translator the helper returns the original text unchanged.
  assert.equal(handoffBackendText(blocked), blocked);
  assert.equal(
    backendTextSegments('Diff excerpt for src/a.js was truncated.')[0].values.path,
    'src/a.js',
  );
  // The exact prompt is preserved even when the preview is blocked.
  const prompt = `# Read-only diagnosis handoff\n${blocked}`;
  const preview = previewModel(
    {
      preview_id: 'p',
      expires_at_ms: 2000,
      profile_id: 'codex',
      purpose: 'diagnose',
      prompt,
      prompt_bytes: utf8Bytes(prompt),
      blocked,
    },
    1000,
  );
  assert.equal(preview.prompt, prompt);
  assert.equal(preview.blocked, blocked);
  assert.equal(preview.canConfirm, false);
});

test('full-suite confirmation is only sent for an explicit, unblocked repair', () => {
  const source = read('web', 'handoff.js');
  const labelKey =
    'Confirm that this repair handoff will run the full test suite, including the preserved original tests.';
  assert.ok(source.includes(labelKey));
  assert.ok(source.includes('full_suite_confirmed'));
  assert.equal(typeof zhCN[labelKey], 'string');
  assert.notEqual(zhCN[labelKey], labelKey);
  const locale = read('web', 'locales', 'zh-CN.json');
  assert.ok(locale.includes(JSON.stringify(labelKey)));

  assert.deepEqual(handoffPayload('preview-1', 'key-1', true), {
    preview_id: 'preview-1',
    idempotency_key: 'key-1',
    full_suite_confirmed: true,
  });
  assert.deepEqual(handoffPayload('preview-1', 'key-1', false), {
    preview_id: 'preview-1',
    idempotency_key: 'key-1',
  });
  assert.deepEqual(handoffPayload('preview-1', 'key-1'), {
    preview_id: 'preview-1',
    idempotency_key: 'key-1',
  });

  const repair = previewModel(
    {
      preview_id: 'preview-1',
      expires_at_ms: 5000,
      profile_id: 'claude',
      purpose: 'repair',
      prompt: 'repair prompt',
      full_suite_confirmation_required: true,
      verification_scope: 'suite',
    },
    1000,
  );
  assert.equal(repair.purpose, 'repair');
  assert.equal(repair.full_suite_confirmation_required, true);
  assert.equal(repair.verification_scope, 'suite');
  assert.equal(handoffFullSuiteRequired(repair), true);

  const diagnose = previewModel(
    {
      preview_id: 'preview-2',
      expires_at_ms: 5000,
      profile_id: 'claude',
      purpose: 'diagnose',
      prompt: 'diagnose prompt',
      full_suite_confirmation_required: true,
    },
    1000,
  );
  assert.equal(handoffFullSuiteRequired(diagnose), false);

  const blocked = previewModel(
    {
      preview_id: 'preview-3',
      expires_at_ms: 5000,
      profile_id: 'claude',
      purpose: 'repair',
      prompt: 'repair prompt',
      full_suite_confirmation_required: true,
      blocked: 'Repair handoffs cannot run broad verification.',
    },
    1000,
  );
  assert.equal(blocked.canConfirm, false);
  assert.equal(handoffFullSuiteRequired(blocked), false);

  const scoped = previewModel(
    {
      preview_id: 'preview-4',
      expires_at_ms: 5000,
      profile_id: 'claude',
      purpose: 'repair',
      prompt: 'repair prompt',
      full_suite_confirmation_required: false,
      verification_scope: 'targeted',
    },
    1000,
  );
  assert.equal(handoffFullSuiteRequired(scoped), false);
});

test('missing-usage calls show unknown instead of a blocked stop reason', () => {
  global.stopReasonKey = stopReasonKey;
  assert.equal(
    usageCallStopReasonKey({ missing_usage: true, stop_reason: 'missing_usage' }),
    'Usage unknown',
  );
  assert.equal(usageCallStopReasonKey({ missing_usage: true, stop_reason: null }), '');
  assert.equal(
    usageCallStopReasonKey({ missing_usage: true, stop_reason: 'max_seconds' }),
    'Time limit reached',
  );
  assert.equal(typeof zhCN['Usage unknown'], 'string');
  assert.notEqual(zhCN['Usage unknown'], 'Usage unknown');
  const source = read('web', 'usage.js');
  assert.ok(source.includes('usageCallStopReasonKey(call)'));
});

test('workbench exposes usage and handoff controls in the expected assets', () => {
  const html = read('web', 'index.html');
  assert.match(html, /id="handoffDialog"/);
  assert.match(html, /id="handoffBody"/);
  assert.match(html, /id="policyBar"/);
  const usage = read('web', 'usage.js');
  assert.match(usage, /renderUsagePanel/);
  assert.match(usage, /Refresh usage/);
  assert.match(usage, /Usage by call/);
  const delivery = read('web', 'delivery.js');
  assert.match(delivery, /renderUsagePanel/);
  assert.match(delivery, /openHandoffPreview/);
  assert.match(delivery, /Return to \{name\} to repair/);
  const manager = read('web', 'manager.js');
  assert.match(manager, /Usage by task/);
  const css = read('web', 'handoff.css');
  assert.match(css, /#handoffDialog/);
  assert.match(css, /\.usageReport/);
  assert.match(css, /\.policyLine/);
});
