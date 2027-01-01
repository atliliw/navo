const runners = verificationCommands;
const phaseName = (p) => t(deliveryPhaseKey(p));

function scopedVerificationRun(r) {
  if (!r?.delivery || r.delivery.check_only) return false;
  const mode = r.delivery.verification_mode || r.verification_mode || '';
  if (mode === 'targeted' || mode === 'regression') return true;
  return !!(
    r.delivery.verification_required ||
    r.verification ||
    r.verification_spec ||
    r.plan?.verification ||
    r.plan_review?.verification
  );
}

function runLabel(r) {
  if (r.purpose === 'diagnose') {
    if (r.status === 'queued') return label('queued');
    if (r.status === 'running') return t('Diagnosing');
    if (r.status === 'completed') return t('Diagnosis ready');
    if (r.status === 'failed') return t('Diagnosis failed');
    if (r.status === 'cancelled') return label('cancelled');
  }
  if (r.purpose === 'repair' && r.status === 'running' && !r.phase) return t('Repairing');
  if (!r.delivery || ['cancelled', 'queued'].includes(r.status)) return label(r.status);
  const report = r.last_check || latestReport(r);
  const phase = r.phase || r.events?.findLast((e) => e.type === 'delivery')?.phase;
  if (r.status === 'running' && ['snapshot', 'replay'].includes(phase)) return phaseName(phase);
  if (r.status === 'failed' && phase === 'blocked') return t('Check incomplete');
  if (r.status === 'failed' && report?.original?.replay && !report.passed)
    return t('Original check failed');
  if (r.status === 'completed' && report?.original?.files === 0) return t('Current tests passed');
  if (r.delivery.check_only)
    return t(
      r.status === 'completed' ? 'Passed' : r.status === 'failed' ? 'Test failed' : 'Testing',
    );
  // Scoped or regression verification never uses the generic Verified label.
  if (scopedVerificationRun(r) && (r.status === 'completed' || r.status === 'failed')) {
    const verification = verificationEvidenceModel(r);
    if (verification && verification.outcome !== 'missing')
      return t(verification.titleKey);
    return t('Verification evidence pending');
  }
  if (r.status === 'completed') return t('Verified');
  if (r.status === 'failed') return t('Not verified');
  return phaseName(phase);
}
function checkNotice() {
  const suite = el('suite').value;
  el('budget').hidden = el('checkNotice').hidden = !suite;
  if (typeof updateOrdinaryWarning === 'function') updateOrdinaryWarning();
  if (typeof renderPlan === 'function') renderPlan();
  if (!suite) return;
  const project = config?.workspace ? shortName(config.workspace) + ' · ' : '';
  // verification.js exposes its helpers on globalThis.Verification; there is
  // no bare verificationModeForRequest function in the browser bundle.
  const mode =
    typeof planReviewCreateRequested === 'function' &&
    planReviewCreateRequested() &&
    typeof globalThis !== 'undefined' &&
    globalThis.Verification &&
    typeof globalThis.Verification.verificationModeForRequest === 'function'
      ? globalThis.Verification.verificationModeForRequest(suite) || ''
      : '';
  if (mode) {
    el('checkNotice').textContent =
      project +
      t('Targets are chosen in the plan') +
      ' · ' +
      t(
        mode === 'regression'
          ? 'The same regression test runs on the original commit and the candidate.'
          : 'Only selected tests will run. The full project test suite will not run.',
      );
  } else {
    el('checkNotice').textContent =
      project +
      runners[suite] +
      ' · ' +
      t('Full test suite: confirm before starting.') +
      ' ' +
      t('Trusted projects only. Changed test files trigger a separate run with the originals.');
  }
  if (typeof ensurePreflight === 'function') ensurePreflight();
}
el('suite').onchange = checkNotice;

function latestReport(r) {
  return r.events?.findLast((e) => e.type === 'delivery' && e.report)?.report;
}

// Verification evidence is read from GET changes. Keep one quiet cache so the
// delivery card can show the scoped report without opening the dialog and
// without refetching on every poll. Recheck updates the shared changes cache.
const verificationEvidenceCache = new Map();

function verificationEvidenceModel(run) {
  if (!run?.id) return null;
  const verification =
    typeof globalThis !== 'undefined' ? globalThis.Verification : null;
  if (!verification || typeof verification.verificationModel !== 'function') return null;
  const fresh = typeof reviewLastChanges === 'function' ? reviewLastChanges(run.id) : null;
  if (fresh && fresh.verificationModel) return fresh.verificationModel;
  const candidate = run.candidate_id || '';
  const entry = verificationEvidenceCache.get(run.id);
  const data =
    entry && entry.candidate === candidate && entry.model
      ? entry.model
      : fresh || null;
  if (!data && !active(run)) loadVerificationEvidence(run);
  return verification.verificationModel(data, run);
}

function loadVerificationEvidence(run) {
  if (!run?.id || typeof api !== 'function') return null;
  if (!run.delivery || run.delivery.check_only) return null;
  const candidate = run.candidate_id || '';
  const entry = verificationEvidenceCache.get(run.id);
  if (entry && entry.candidate === candidate) return entry.promise || null;
  if (
    !run.verification_mode &&
    !run.delivery.verification_mode &&
    !run.delivery.verification_required &&
    !run.verification &&
    !run.verification_spec &&
    !run.plan?.verification &&
    !run.plan_review?.verification &&
    !run.plan_status &&
    run.plan_revision === undefined
  )
    return null;
  const record = { candidate, status: 'loading', model: null, promise: null };
  verificationEvidenceCache.set(run.id, record);
  record.promise = Promise.resolve()
    .then(() => api('sessions/' + encodeURIComponent(run.id) + '/changes'))
    .then((data) => {
      if (verificationEvidenceCache.get(run.id) !== record) return;
      const model = typeof changesModel === 'function' ? changesModel(data, run) : null;
      record.status = 'ready';
      record.model = model;
      record.promise = null;
      if (typeof refreshRunAfterChange === 'function') refreshRunAfterChange(run.id);
      else if (typeof render === 'function') render();
    })
    .catch(() => {
      if (verificationEvidenceCache.get(run.id) !== record) return;
      record.status = 'error';
      record.promise = null;
    });
  return record.promise;
}

function draftVerificationFollowupFromDelivery(run, verification) {
  const lib = typeof globalThis !== 'undefined' ? globalThis.Verification : null;
  if (!lib || typeof lib.draftVerificationFollowup !== 'function') return false;
  return lib.draftVerificationFollowup(run, verification);
}

function checkCounts(report) {
  const { failed, skipped } = report.diagnostic || {};
  return [
    format('{n} passed', { n: report.tests }),
    failed ? format('{n} failed', { n: failed }) : '',
    skipped ? format('{n} skipped', { n: skipped }) : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

function renderCheck(report, parent) {
  const diag = report.diagnostic || {};
  const box = node('div', '', 'testFacts ' + (report.passed ? 'green' : 'red'), parent);
  node('strong', report.exit_code === null ? t('Check incomplete') : checkCounts(report), '', box);
  if (report.duration_ms !== undefined)
    node('span', (report.duration_ms / 1000).toFixed(2) + ' s', '', box);
  if (!report.passed) {
    const failure = [diag.case, diag.location, diag.detail].filter(Boolean);
    if (diag.expected && diag.actual)
      failure.push(format('Expected {expected}, got {actual}', diag));
    if (!failure.length) failure.push(t(report.problem || 'Test failed'));
    node('div', failure.join('  ·  '), 'caseDetail', box);
  }
}

function baselineNote(original) {
  if (!original.files)
    return t('No original test files found. Only the current suite was checked.');
  if (!original.changed)
    return format('{n} original test file(s) unchanged', { n: original.files });
  return (
    format('{n} of {total} original test files changed', {
      n: original.changed,
      total: original.files,
    }) +
    ' · ' +
    original.paths.join(', ') +
    (original.paths.length < original.changed ? ' …' : '')
  );
}

// Keep the two checks from the same attempt paired, including post-review
// checks. Never compare a repair with the preceding attempt's outcome.
function renderComparison(r, reports, parent) {
  const report = reports.at(-1)?.report;
  if (!report) return;
  const original = report.original;
  const current = reports.at(-2)?.report;
  if (original?.replay && current) {
    const grid = node('div', '', 'comparison', parent);
    for (const [name, check] of [
      ['Current tests', current],
      ['Original tests', report],
    ]) {
      const cell = node('div', '', 'comparisonCell', grid);
      node('div', t(name), 'meta', cell);
      renderCheck(check, cell);
    }
  } else renderCheck(report, parent);
  if (!original) return;
  node('div', baselineNote(original), 'baselineNote', parent);
  if (r.delivery.suite === 'cargo')
    node(
      'div',
      t(
        'Only Rust integration tests in tests/ are protected. Inline tests run with the current code.',
      ),
      'baselineNote',
      parent,
    );
  if (original.files && r.delivery.check_only && !r.parent_id && !active(r)) {
    node(
      'div',
      t('After editing in any tool, run tests again here to compare against these files.'),
      'baselineNote',
      parent,
    );
  }
}

function restoreVerification(r) {
  el('suite').value = r.delivery.suite;
  el('repairs').value = r.delivery.repairs;
  checkNotice();
}

function repairStopLabel(code) {
  const raw = typeof code === 'string' ? code.trim() : '';
  if (!raw) return '';
  try {
    if (typeof stopReasonKey === 'function') return t(stopReasonKey(raw));
  } catch {
    // Older bundles may not expose stop reason helpers.
  }
  return raw;
}

function repairEntriesForRecord(r) {
  if (!r || !Array.isArray(r.events)) return [];
  if (typeof parallelTraceRepairEntries === 'function') return parallelTraceRepairEntries(r) || [];
  return [];
}

// Render the actual repairer, ownership reason, round and recheck outcome from
// persisted parallel events instead of assuming the lead performed repairs.
function renderRepairEvidence(r, parent) {
  const repairs = repairEntriesForRecord(r);
  const parallelCoding =
    Array.isArray(r?.events) && r.events.some((event) => event && event.type === 'parallel');
  const configured =
    parallelCoding &&
    r?.delivery &&
    !r.delivery.check_only &&
    Number(r.delivery.repairs) > 0;
  if (!repairs.length && !configured) return;
  const box = node('div', '', 'repairReport', parent);
  node('b', t('Automatic repairs'), '', box);
  if (!repairs.length) {
    node('div', t('No repair calls were needed.'), 'meta', box);
  }
  for (const entry of repairs) {
    const row = node('div', '', 'repairEntry', box);
    const line = node('div', '', 'repairEntryHead', row);
    if (entry.round !== null && entry.round !== undefined) {
      node('span', format('Round {n}', { n: entry.round }), 'repairRound', line);
    }
    node('span', t('Repairer') + ': ' + (entry.name || entry.id || '—'), 'repairRepairer', line);
    if (entry.stateLabel || entry.state) {
      node('span', entry.stateLabel || entry.state, 'repairState', line);
    }
    if (entry.reasonLabel || entry.reason) {
      node(
        'div',
        t('Selection reason') + ': ' + (entry.reasonLabel || entry.reason),
        'repairReason',
        row,
      );
    }
    if (entry.failure) {
      node('div', t('Failure') + ': ' + entry.failure, 'repairFailure', row);
    }
    if (entry.verified === true) node('div', t('Recheck passed'), 'repairRecheck', row);
    else if (entry.verified === false) node('div', t('Recheck failed'), 'repairRecheck', row);
    if (entry.verification) node('div', entry.verification, 'repairRecheck', row);
    if (entry.error) node('div', entry.error, 'repairError', row);
    if (entry.stopReason) {
      node(
        'div',
        format('Stop reason: {reason}', { reason: repairStopLabel(entry.stopReason) }),
        'repairStop',
        row,
      );
    }
  }
  if (r?.budget?.stop_reason) {
    node(
      'div',
      format('Stop reason: {reason}', { reason: repairStopLabel(r.budget.stop_reason) }),
      'repairStop',
      box,
    );
  }
}

function deliveryProfileUnavailable(person) {
  if (!person || !person.enabled) return true;
  if (isApiProfile(person)) return person.allow_edits !== true || !!apiProfileIssue(person);
  return config?.tools?.[person.engine] === false;
}

function repairDraft(r, next = null) {
  if (busy || active(current)) return;
  if (task.value.trim() || references.length) return warn(t('Finish or clear your draft first.'));
  if (current?.id !== r.id || config.workspace !== r.workspace) return;
  if (next) {
    if (deliveryProfileUnavailable(profile(next)))
      return warn(t('Previous configuration unavailable. Check the team before sending.'));
    peer.checked = false;
    if (typeof resetApiFiles === 'function') resetApiFiles();
    selectors(next, '', '');
  }
  restoreVerification(r);
  const report = latestReport(r);
  const targetProfile =
    profile(lead.value) ||
    (r.assignment?.lead ? profile(r.assignment.lead.id) || r.assignment.lead : null);
  if (!r.delivery.check_only && typeof beginPlanHandoff === 'function')
    beginPlanHandoff(handoffModel(r, targetProfile, catalog.profiles));
  else if (typeof pendingHandoff !== 'undefined') pendingHandoff = null;
  references = next ? [] : r.references || [];
  renderReferences();
  if (report?.original?.replay && !report.passed) {
    task.value = t(
      'The current tests passed, but the original tests did not. Compare the two results, fix the implementation and preserve the original assertions. Verify both suites.',
    );
  } else if (report && !report.passed) {
    task.value = t(
      'Fix the failed tests above. Preserve the original assertions and verify the fix.',
    );
  } else if (r.budget?.stop_reason) {
    task.value = format(
      'The previous run stopped: {reason}. Continue from the candidate changes, preserve the original tests and finish verification.',
      { reason: t(stopReasonKey(r.budget.stop_reason)) },
    );
  } else {
    task.value = t(
      'The previous agent run failed. Continue from the candidate changes, preserve the original task and tests, and verify the fix.',
    );
  }
  if (!r.delivery.check_only) task.value += '\n\n' + t('Original task') + '\n' + r.task;
  saveDraft();
  task.focus();
  log.scrollTop = log.scrollHeight;
}

async function openReport(turn) {
  const ticket = epoch;
  try {
    const run = turn.events ? turn : await api('sessions/' + turn.id);
    if (ticket !== epoch) return;
    const body = el('reportBody');
    body.replaceChildren();
    node('div', run.task, 'reportTask', body);
    evidence(run, body, true);
    const baseline = run.events.find((e) => e.type === 'test_baseline');
    if (baseline?.files)
      node('div', t('Original tests') + ' · SHA-256 ' + baseline.digest, 'baselineNote', body);
    for (const event of run.events.filter((e) => e.type === 'delivery' && e.report)) {
      const details = milestone(event, body);
      details.open = !event.report.passed;
    }
    el('testReport').showModal();
  } catch (e) {
    warn(e);
  }
}
el('closeReport').onclick = () => el('testReport').close();
function milestone(e, parent) {
  if (e.report) {
    const r = e.report,
      d = node('details', '', r.passed ? 'proof pass' : 'proof fail', parent);
    node(
      'summary',
      [
        r.original?.replay ? t('Original tests') : t('Current tests'),
        r.passed ? t('Passed') : r.exit_code === null ? t('Check incomplete') : t('Not verified'),
        r.command,
        t('Exit code ') + (r.exit_code ?? '—'),
        (r.duration_ms / 1000).toFixed(2) + 's',
      ].join(' · '),
      '',
      d,
    );
    node('pre', [r.problem && t(r.problem), r.log].filter(Boolean).join('\n'), 'trace', d);
    return d;
  }
  const line = node('div', '', 'stageLine', parent);
  node('span', String(e.attempt).padStart(2, '0'), '', line);
  node('b', phaseName(e.phase), '', line);
}
function evidence(r, parent, readOnly = false) {
  const events = r.events.filter((e) => e.type === 'delivery'),
    last = events.at(-1),
    reports = events.filter((e) => e.report);
  const n = reports.filter((e) => e.report.passed).length;
  const box = node(
    'div',
    '',
    'evidence ' + (r.status === 'completed' ? 'pass' : r.status === 'failed' ? 'fail' : ''),
    parent,
  );
  const title = node('div', '', 'grouphead', box);
  node('b', runLabel(r), '', title);
  action(
    title,
    'Export report ↓',
    () => {
      const blob = new Blob(
        [
          JSON.stringify(
            {
              id: r.id,
              task: r.task,
              status: r.status,
              workspace: r.workspace,
              created_at_ms: r.created_at_ms,
              updated_at_ms: r.updated_at_ms,
              plan: r.delivery,
              references: r.references,
              lead: r.assignment?.lead.name,
              reviewer: r.assignment?.reviewer?.name,
              events: r.events,
              output: r.output,
              error: r.error,
            },
            null,
            2,
          ),
        ],
        { type: 'application/json' },
      );
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = 'delivery-' + r.id + '.json';
      a.click();
      setTimeout(() => URL.revokeObjectURL(a.href), 3000);
    },
    'subtle',
  );
  if (!r.delivery) {
    if (r.purpose === 'diagnose') node('div', t('Read-only diagnosis'), 'meta purposeNote', box);
    else if (r.purpose === 'repair')
      node('div', t('Repair handoff · same candidate and original tests'), 'meta purposeNote', box);
  } else if (r.delivery.check_only) {
    node('div', runners[r.delivery.suite] + ' · ' + t('Local tests only'), 'meta', box);
  } else
    node(
      'div',
      [
        r.delivery.suite.toUpperCase(),
        t('Repairs ') + Math.max(0, (last?.attempt || 1) - 1) + ' / ' + r.delivery.repairs,
        t('Checks passed ') + n + ' / ' + reports.length,
        // Parallel coding runs emit "parallel" events; label the run accordingly.
        r.events?.some((e) => e.type === 'parallel')
          ? t('Parallel coding')
          : r.peer_review
            ? t('Peer review')
            : t('Solo'),
      ].join('   ·   '),
      'meta',
      box,
    );
  if (r.delivery && !r.delivery.check_only)
    node(
      'div',
      t(r.isolate === true ? 'Isolated Git worktree' : 'Direct project folder'),
      'baselineNote',
      box,
    );
  if (r.delivery && r.purpose === 'diagnose')
    node('div', t('Read-only diagnosis'), 'baselineNote purposeNote', box);
  else if (r.delivery && r.purpose === 'repair')
    node(
      'div',
      t('Repair handoff · same candidate and original tests'),
      'baselineNote purposeNote',
      box,
    );
  if (r.candidate_id)
    node(
      'div',
      format('Candidate · {value}', { value: String(r.candidate_id).slice(0, 12) }),
      'baselineNote',
      box,
    );
  const cachedEvidence = verificationEvidenceCache.get(r.id);
  const changes =
    (typeof reviewLastChanges === 'function' ? reviewLastChanges(r.id) : null) ||
    (cachedEvidence &&
    cachedEvidence.candidate === (r.candidate_id || '') &&
    cachedEvidence.model
      ? cachedEvidence.model
      : null);
  const verification = verificationEvidenceModel(r);
  if (
    verification &&
    typeof globalThis !== 'undefined' &&
    globalThis.Verification &&
    typeof globalThis.Verification.renderReport === 'function'
  ) {
    globalThis.Verification.renderReport(box, verification, {
      nameFor: (id) =>
        typeof profile === 'function' && profile(id)?.name
          ? profile(id).name
          : typeof profileName === 'function'
            ? profileName(id, r)
            : id,
      onDraftFollowup: (item) => draftVerificationFollowupFromDelivery(r, item),
    });
  }
  const report = latestReport(r);
  renderComparison(r, reports, box);
  renderBudget(r, box);
  renderRepairEvidence(r, box);
  const diagnosis = r.purpose === 'diagnose';
  if (
    !active(r) &&
    typeof renderUsagePanel === 'function' &&
    (r.delivery || r.purpose || r.usage || r.budget)
  ) {
    const slot = node('div', '', 'usageSlot', box);
    renderUsagePanel(r.id, slot);
  }
  const outcome = deliveryOutcome(r, changes, { tools: config?.tools || {} });
  if (outcome.kind !== 'ordinary') {
    const callout = node('div', '', 'deliveryOutcome ' + outcome.tone, box);
    node('strong', t(outcome.title), '', callout);
    if (outcome.detail) node('div', t(outcome.detail), 'outcomeDetail', callout);
    if (outcome.next) node('div', t(outcome.next), 'outcomeNext', callout);
  }
  if (
    !diagnosis &&
    r.delivery &&
    !r.delivery.check_only &&
    r.status === 'failed' &&
    !active(r) &&
    config?.tools?.[r.delivery.suite] !== false &&
    typeof diagnoseTargetFor === 'function'
  ) {
    const target = diagnoseTargetFor(r);
    if (target?.suggest && !target.issue)
      node(
        'div',
        format(
          'Suggested by project default: ask {name} to diagnose the failure before repairing.',
          { name: target.name },
        ),
        'handoffSuggestion',
        box,
      );
  }
  if (!active(r)) keepOriginals(r, box);
  if (r.status === 'failed') {
    // A failed assertion alone cannot explain a denied edit or a blocked
    // review. Keep the agent's account separate from independent evidence.
    const note = r.events.findLast((e) => e.type === 'turn_finished' && e.final_text);
    if (note) {
      const details = node('details', '', 'agentNote', box);
      const author = [r.assignment?.lead, r.assignment?.reviewer].find(
        (p) => p?.engine === note.agent || p?.id === note.agent,
      );
      node('summary', (author?.name || agent(note.agent)) + ' · ' + t('Agent notes'), '', details);
      node('div', note.final_text, 'content', details);
    }
  }
  if (readOnly) return;
  const actions = node('div', '', 'reportActions', box);
  const failedReport = !!report && report.passed === false;
  const canRepair =
    r.delivery &&
    r.status === 'failed' &&
    !active(r) &&
    (failedReport || !report || report.exit_code === null || !!r.budget?.stop_reason);
  if (verification?.canDraftFollowup && !active(r)) {
    action(actions, 'Draft follow-up test', () =>
      draftVerificationFollowupFromDelivery(r, verification),
    ).title = t('Creates an editable draft. Nothing is sent automatically.');
  }
  if (canRepair && !diagnosis) {
    action(actions, 'Prepare fix', () => repairDraft(r), 'repairAction');
    if (!r.delivery.check_only) {
      // Stay in this conversation so the next agent inherits the same
      // original tests. A click creates an editable draft, never a model call.
      const previousProfile = r.assignment?.lead || profile(lead.value) || null;
      const previousKey =
        typeof profileProviderKey === 'function'
          ? profileProviderKey(previousProfile)
          : previousProfile?.engine;
      const candidates = enabled().filter(
        (p) => p.id !== previousProfile?.id && !deliveryProfileUnavailable(p),
      );
      const next =
        candidates.find(
          (p) =>
            (typeof profileProviderKey === 'function' ? profileProviderKey(p) : p.engine) !==
            previousKey,
        ) || candidates[0];
      if (next) {
        const button = action(actions, '', () => repairDraft(r, next.id));
        button.textContent = format('Hand off to {name}', { name: next.name });
        button.title = t(
          'Create a repair handoff draft with the task goal, candidate changes, remaining budget and original tests. Nothing is sent until you confirm.',
        );
      }
    }
  }
  if (
    r.delivery &&
    !r.delivery.check_only &&
    !diagnosis &&
    !active(r) &&
    typeof openChanges === 'function'
  ) {
    action(actions, 'Review changes', () => openChanges(r)).title = t(
      'Inspect the candidate patch, apply it, undo an applied patch, or discard it.',
    );
  }
  if (r.delivery && !r.delivery.check_only && !diagnosis && r.status === 'failed' && !active(r)) {
    action(actions, 'Run local check', () => submitRun(r.delivery.suite, r.id)).title = t(
      'Runs tests in the project folder without calling an agent.',
    );
  }
  if (
    !diagnosis &&
    r.delivery &&
    !r.delivery.check_only &&
    r.status === 'failed' &&
    !active(r) &&
    config?.tools?.[r.delivery.suite] !== false &&
    typeof diagnoseTargetFor === 'function'
  ) {
    const target = diagnoseTargetFor(r);
    if (target) {
      const button = action(
        actions,
        '',
        () => openHandoffPreview(r, 'diagnose', target.id),
        'diagnoseAction',
      );
      button.textContent = target.name
        ? format('Ask {name} to diagnose', { name: target.name })
        : t('Ask for diagnosis');
      button.disabled = !!target.issue;
      button.title = target.issue
        ? t(policyIssueText(target.issue))
        : t('Preview the exact handoff text and read-only diagnosis access before any model call.');
      if (target.issue && typeof openPolicyDialog === 'function')
        action(actions, 'Fix team', () => openPolicyDialog(), 'subtle').title = t(
          policyIssueText(target.issue),
        );
    }
  }
  if (diagnosis && !active(r)) {
    if (r.status === 'completed' && typeof returnTargetFor === 'function') {
      const target = returnTargetFor(r);
      if (target) {
        const button = action(
          actions,
          '',
          () => openHandoffPreview(r, 'repair', target.id),
          'repairAction',
        );
        button.textContent = format('Return to {name} to repair', { name: target.name });
        button.disabled = !!target.issue;
        button.title = target.issue
          ? t(policyIssueText(target.issue))
          : t(
              'Preview a repair handoff for the same candidate, original tests and remaining budget.',
            );
        if (target.issue && typeof openPolicyDialog === 'function')
          action(actions, 'Fix team', () => openPolicyDialog(), 'subtle').title = t(
            policyIssueText(target.issue),
          );
      }
    }
    if (
      (r.status === 'failed' || r.status === 'cancelled') &&
      typeof diagnoseTargetFor === 'function'
    ) {
      const target = diagnoseTargetFor(r);
      if (target) {
        const button = action(
          actions,
          'Try diagnosis again',
          () => openHandoffPreview(r, 'diagnose', target.id),
          'subtle',
        );
        button.disabled = !!target.issue;
        if (target.issue) button.title = t(policyIssueText(target.issue));
      }
    }
  }
  if (!active(r) && report && r.delivery && !diagnosis) {
    action(actions, 'Run tests again', () => submitRun(r.delivery.suite, r.id)).title =
      runners[r.delivery.suite];
  }
  if (report) action(actions, 'View test report', () => openReport(r));
  if (!active(r) && report && r.delivery) {
    action(actions, 'Copy summary', async () => {
      try {
        await navigator.clipboard.writeText(verificationSummary(r, t));
        warn(t('Copied'));
      } catch (e) {
        warn(e);
      }
    }).title = t('Only the runner, verdict, counts and original test fingerprint are included.');
  }
}

function renderBudget(r, parent) {
  const budget = budgetModel(r?.budget);
  if (!budget) return;
  const box = node('div', '', 'budgetReport', parent);
  const headRow = node('div', '', 'grouphead', box);
  node('b', t('Execution limits'), '', headRow);
  if (budget.stop_reason) {
    const stop = node('span', t(stopReasonKey(budget.stop_reason)), 'badge stopReason', headRow);
    stop.title = budget.stop_reason;
  }
  const grid = node('div', '', 'budgetStats', box);
  const noLimit = ' / ' + t('No limit');
  const elapsed = (budget.elapsed_ms / 1000).toFixed(1) + ' s';
  const elapsedValue =
    budget.limits.max_seconds === null
      ? elapsed + noLimit
      : elapsed + ' / ' + budget.limits.max_seconds + ' s';
  const callValue =
    budget.limits.max_agent_calls === null
      ? String(budget.calls) + noLimit
      : String(budget.calls) + ' / ' + budget.limits.max_agent_calls;
  // A zero total next to missing usage is unknown, not zero consumption.
  const tokensUnknown = budget.missing_usage > 0 && budget.reported_tokens === 0;
  const tokenValue =
    budget.limits.max_reported_tokens === null
      ? (tokensUnknown ? t('Unknown') : metric(budget.reported_tokens)) + noLimit
      : (tokensUnknown ? t('Unknown') : metric(budget.reported_tokens)) +
        ' / ' +
        metric(budget.limits.max_reported_tokens);
  const missingValue =
    budget.missing_usage > 0
      ? budget.missing_usage_exact
        ? format('{n} call(s)', { n: budget.missing_usage })
        : t('Some calls')
      : t('None');
  const cards = [
    ['Elapsed time', elapsedValue, false],
    ['Agent calls', callValue, false],
    ['Reported tokens', tokenValue, false],
    ['Missing usage', missingValue, budget.missing_usage > 0],
  ];
  for (const [caption, value, missing] of cards) {
    const card = node('div', '', 'budgetCard' + (missing ? ' missing' : ''), grid);
    node('small', t(caption), '', card);
    node('b', value, '', card);
  }
  if (budget.missing_usage > 0)
    node(
      'div',
      t('Some agent calls did not report usage; remaining token budget cannot be confirmed.'),
      'budgetWarning',
      box,
    );
  if (budget.limits.max_reported_tokens !== null && budget.missing_usage > 0)
    node('div', t('Reported tokens left: unknown (usage missing)'), 'budgetWarning', box);
  if (budget.phases.length) {
    const details = node('details', '', 'budgetPhases', box);
    details.open = true;
    node('summary', t('Usage by phase'), '', details);
    for (const phase of budget.phases) {
      const row = node('div', '', 'budgetPhase', details);
      node('span', phaseName(phase.phase), 'budgetPhaseName', row);
      node('span', (phase.elapsed_ms / 1000).toFixed(1) + ' s', '', row);
      node('span', format('{n} call(s)', { n: phase.calls }), '', row);
      node(
        'span',
        phase.missing_usage > 0 && phase.reported_tokens === 0
          ? t('Usage unknown')
          : metric(phase.reported_tokens) + t(' tokens'),
        '',
        row,
      );
      node(
        'span',
        phase.missing_usage > 0
          ? format('Missing usage: {n}', { n: phase.missing_usage })
          : t('Usage reported'),
        phase.missing_usage > 0 ? 'missing' : '',
        row,
      );
    }
  }
  if (budget.stop_reason) {
    node('div', t(stopReasonKey(budget.stop_reason)), 'budgetStop', box);
    node('div', t(budgetStopNextKey(budget.stop_reason)), 'budgetNext', box);
  }
  node(
    'div',
    t('Reported tokens only. Actual cost depends on your provider and is not estimated here.'),
    'budgetNote',
    box,
  );
}

// Background polls can repaint this page while a user chooses a runner.
const selectedRunners = new Map();
function localRunner() {
  const box = node('section', '', 'localRunner', manager);
  const info = node('div', '', '', box);
  node('strong', t('Local tests only'), '', info);
  node(
    'p',
    t(
      'Run before editing. Navo rechecks changed tests against the originals. No model calls. Trusted projects only.',
    ),
    '',
    info,
  );
  const command = node('code', '', '', info);
  const scope = node('div', '', 'baselineHint', info);
  node('div', format('Project: {path}', { path: config.workspace }), 'baselineHint', info);
  node('div', t('Local checks need no agent sign-in.'), 'baselineHint', info);
  node(
    'div',
    t(
      'History and reports survive restarts. Original tests are reusable after a restart only when an encrypted copy is kept.',
    ),
    'baselineHint',
    info,
  );
  const notice = node('div', '', 'baselineHint', info);
  const controls = node('div', '', 'localControls', box);
  const suite = node('select', '', '', controls);
  suite.setAttribute('aria-label', t('Test suite'));
  const recent = list.find((r) => r.delivery);
  options(
    suite,
    [
      { id: 'node', name: 'Node.js' },
      { id: 'cargo', name: 'Cargo' },
      { id: 'python', name: 'Python' },
    ],
    selectedRunners.get(config.workspace) ||
      recent?.delivery.suite ||
      Object.keys(runners).find((k) => config.tools?.[k]) ||
      'node',
  );
  let baseline;
  const run = action(controls, 'Run tests', () => submitRun(suite.value, baseline?.id), 'runLocal');
  const reset = action(
    controls,
    'New baseline',
    () => {
      if (
        confirm(
          t(
            'Use today’s files as a new baseline? This check will ignore earlier tests. Previous reports will stay in history.',
          ),
        )
      )
        submitRun(suite.value, null, { newBaseline: true });
    },
    'subtle',
  );
  function update() {
    command.textContent = runners[suite.value];
    scope.textContent = t(runnerScopeKey(suite.value));
    baseline = recentBaseline(list, config.workspace, suite.value);
    const first =
      baseline &&
      conversation(baseline.id).find(
        (row) => row.delivery?.suite === suite.value && row.last_check?.original?.files > 0,
      );
    const missing = config.tools?.[suite.value] === false;
    run.disabled = missing;
    reset.hidden = !baseline || missing;
    run.textContent = t(baseline ? 'Retest against originals' : 'Run tests');
    notice.textContent = missing
      ? t('Test runner not found. Install it on PATH and restart Navo.')
      : baseline
        ? format('Using original tests from the check at {time} · {n} files', {
            time: time((first || baseline).created_at_ms),
            n: baseline.last_check.original.files,
          })
        : t('The first check saves the original tests for this conversation.');
  }
  suite.onchange = () => {
    selectedRunners.set(config.workspace, suite.value);
    update();
  };
  update();
  return suite;
}
function deliveryPage(top) {
  // The primary local-changes check runs before the existing full-suite runner
  // so both operations stay visible and clearly scoped.
  if (
    typeof globalThis !== 'undefined' &&
    globalThis.LocalChecks &&
    typeof globalThis.LocalChecks.mount === 'function'
  )
    globalThis.LocalChecks.mount(manager);
  const runner = localRunner();
  savedOriginals();
  const guide = node('div', '', 'box deliveryGuide', manager);
  head(guide, 'How verified changes are protected');
  for (const line of [
    'Verified tasks run in a separate Git worktree when available; your project folder stays untouched until you apply a patch.',
    'Review changed files and the diff. Applying requires final verification and the reviewed fingerprint; undo refuses if affected files changed.',
    'Limits cap time, agent calls and reported tokens. Missing usage is marked and no cost estimate is shown.',
    'Local checks need no agent sign-in. History and reports survive restarts; keep an encrypted copy to reuse original tests after a restart.',
  ])
    node('div', t(line), 'guideLine', guide);
  const button = top.querySelector('button');
  button.textContent = t('+ Verified task');
  button.onclick = async () => {
    await compose();
    el('suite').value = runner.value;
    checkNotice();
    el('suite').focus();
  };
  const runs = list.filter((r) => r.delivery);
  if (runs.length) {
    const grid = node('div', '', 'metrics', manager);
    for (const [key, value] of deliveryStats(runs)) {
      const card = node('div', '', 'metric', grid);
      node('div', t(key), '', card);
      node('b', String(value), '', card);
    }
  }
  const box = node('div', '', 'box', manager);
  head(box, 'Verification history');
  const accepted = runs.filter((r) => !r.delivery.check_only && r.status === 'completed');
  if (accepted.length) {
    node(
      'p',
      format('Agent checks · {first} first pass · {recovered} after repairs', {
        first: accepted.filter((r) => r.attempt === 1).length,
        recovered: accepted.filter((r) => r.attempt > 1).length,
      }),
      'meta',
      box,
    );
  }
  if (!runs.length) {
    node(
      'p',
      t(
        'Your first report will appear here. Local tests run without agents. For automatic repairs, start a verified task.',
      ),
      '',
      box,
    );
  }
  for (const r of runs) row(box, r);
}
