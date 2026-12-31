// Composer planning UI for P0-01, P0-03 and P0-04. It shows the Git baseline,
// uncommitted paths, execution folder, agent recommendation and run limits
// before a verified task starts.
let planPreflight = null;
let pendingHandoff = null;
// The preflight limit inputs are canonical. Parallel coding shows a mirrored
// editor inside the composer builder; both edit the same limit values through
// shared parsing and validation so submit, drafts and handoffs stay aligned.
const budgetFieldPairs = [
  {
    key: 'max_seconds',
    planId: 'limitSeconds',
    parallelId: 'parallelBudgetSeconds',
    summaryKey: 'Seconds: {value}',
  },
  {
    key: 'max_agent_calls',
    planId: 'limitCalls',
    parallelId: 'parallelBudgetCalls',
    summaryKey: 'Calls: {value}',
  },
  {
    key: 'max_reported_tokens',
    planId: 'limitTokens',
    parallelId: 'parallelBudgetTokens',
    summaryKey: 'Reported tokens: {value}',
  },
];
let budgetSyncing = false;
// Remember disclosure state across plan re-renders so polls do not close a
// section the user opened.
let planFactsOpen = false;
let planRecommendationOpen = false;

function planKey() {
  return (config?.workspace || '') + '\0' + (el('suite')?.value || '');
}

function planLimitValues() {
  const values = {};
  for (const { key, planId, parallelId } of budgetFieldPairs) {
    const plan = el(planId);
    const parallel = el(parallelId);
    values[key] = plan ? plan.value : parallel ? parallel.value : '';
  }
  return values;
}

function applyPlanLimits(values = {}) {
  for (const { key, planId, parallelId } of budgetFieldPairs) {
    const raw = values?.[key];
    const value = raw === undefined || raw === null ? '' : String(raw);
    for (const id of [planId, parallelId]) {
      const input = el(id);
      if (input) input.value = value;
    }
  }
}

// Show a visible summary without hiding partial input: empty fields are
// explicitly unset, invalid text is called out and the rest still shows.
function renderParallelBudgetSummary(result = null) {
  const summary = el('parallelBudgetSummary');
  if (!summary) return;
  const values = planLimitValues();
  const parsed = result || parseLimitsInput(values);
  const anySet = budgetFieldPairs.some(({ key }) => String(values[key] ?? '').trim() !== '');
  const invalid = budgetFieldPairs.some(({ key }) => !!parsed.errors[key]);
  const segments = budgetFieldPairs.map(({ key, summaryKey }) => {
    const raw = String(values[key] ?? '').trim();
    let value = t('Unset');
    if (raw) {
      value = parsed.errors[key] ? t('Invalid value') : String(parsed.limits?.[key] ?? raw);
    }
    return format(summaryKey, { value });
  });
  summary.textContent = anySet ? segments.join(' · ') : t('No limits set');
  if (summary.classList) {
    summary.classList.toggle('has-limits', anySet && !invalid);
    summary.classList.toggle('is-invalid', invalid);
  }
}

function validatePlanLimits() {
  const result = parseLimitsInput(planLimitValues());
  for (const { key, planId, parallelId } of budgetFieldPairs) {
    const error = result.errors[key] || '';
    for (const id of [planId, parallelId]) {
      const input = el(id);
      if (input) input.setAttribute('aria-invalid', error ? 'true' : 'false');
      const hint = el(id + 'Error');
      if (hint) hint.textContent = error ? t(error) : '';
    }
  }
  renderParallelBudgetSummary(result);
  return result;
}

// Mirror the canonical plan values into the parallel coding editor, refresh
// validation and disable editing while a run locks the composer. The mirror
// never clears user input, so mode switches and preflight refreshes are safe.
function syncParallelBudget(options = {}) {
  if (budgetSyncing) return null;
  budgetSyncing = true;
  try {
    const locked = options.locked !== undefined ? !!options.locked : planInputsLocked();
    for (const { planId, parallelId } of budgetFieldPairs) {
      const plan = el(planId);
      const parallel = el(parallelId);
      if (parallel) {
        if (plan && parallel.value !== plan.value) parallel.value = plan.value;
        parallel.placeholder = t('No limit');
        parallel.disabled = locked;
      }
      if (plan) plan.placeholder = t('No limit');
    }
    return validatePlanLimits();
  } finally {
    budgetSyncing = false;
  }
}

// Editing the parallel editor copies into the canonical inputs first; editing
// the preflight inputs flows back through the same sync helper.
function applyBudgetInput(source) {
  if (source === 'parallel') {
    for (const { planId, parallelId } of budgetFieldPairs) {
      const parallel = el(parallelId);
      const plan = el(planId);
      if (parallel && plan) plan.value = parallel.value;
    }
  }
  syncParallelBudget();
  refreshSendButton();
}

function readPlanLimits() {
  const result = validatePlanLimits();
  if (!result.valid) throw Error(t(result.firstError));
  return result.limits;
}

function resetPlanControls() {
  pendingHandoff = null;
  applyPlanLimits({});
  const isolate = el('isolate');
  if (isolate) isolate.checked = true;
  const baseline = el('baselineReset');
  if (baseline) baseline.checked = false;
  syncParallelBudget();
}

function restorePlanDraft(draft) {
  const handoff = draft?.handoff;
  pendingHandoff =
    handoff && typeof handoff === 'object' && typeof handoff.parentId === 'string' ? handoff : null;
  applyPlanLimits(draft?.limits || {});
  const isolate = el('isolate');
  if (isolate) isolate.checked = draft?.isolate !== false;
  const baseline = el('baselineReset');
  if (baseline) baseline.checked = draft?.baselineReset === true;
  syncParallelBudget();
  renderPlan();
}

function beginPlanHandoff(handoff) {
  pendingHandoff = handoff || null;
  applyPlanLimits(limitsFromBudget({ limits: handoff?.limits || {} }));
  const isolate = el('isolate');
  if (isolate) isolate.checked = true;
  syncParallelBudget();
  renderPlan();
}

function planInputsLocked() {
  const running = typeof busy !== 'undefined' && busy;
  const session = typeof current !== 'undefined' ? current : null;
  return !!running || (typeof active === 'function' && !!active(session));
}

function planLocalCheck() {
  const suite = el('suite')?.value || '';
  if (!suite || planInputsLocked()) return;
  submitRun(suite);
}

async function ensurePreflight(force = false) {
  const workspace = config?.workspace || '';
  const suite = el('suite')?.value || '';
  if (!workspace || !suite) return null;
  const key = workspace + '\0' + suite;
  if (!force && planPreflight?.key === key && planPreflight.status !== 'loading')
    return planPreflight;
  if (!force && planPreflight?.key === key && planPreflight.promise) return planPreflight.promise;
  const record = { key, status: 'loading', data: null, error: '', promise: null };
  planPreflight = record;
  record.promise = api(
    'preflight?workspace=' + encodeURIComponent(workspace) + '&suite=' + encodeURIComponent(suite),
  )
    .then((data) => {
      if (planPreflight === record)
        planPreflight = { key, status: 'ready', data, error: '', promise: null };
      renderPlan();
      return planPreflight;
    })
    .catch((error) => {
      if (planPreflight === record)
        planPreflight = {
          key,
          status: 'error',
          data: null,
          error: error.message || String(error),
          promise: null,
        };
      renderPlan();
      return planPreflight;
    });
  renderPlan();
  return record.promise;
}

function planIssue() {
  const suite = el('suite')?.value || '';
  if (!suite || !config) return '';
  if (config.tools?.[suite] === false)
    return t('Test runner not found. Install it on PATH and restart Navo.');
  const limits = validatePlanLimits();
  if (!limits.valid) return t(limits.firstError);
  const key = planKey();
  if (!planPreflight || planPreflight.key !== key || planPreflight.status === 'loading')
    return t('Checking isolation before start…');
  if (planPreflight.status === 'error')
    return t('Isolation could not be checked. Retry or run a local check instead.');
  const data = planPreflight.data;
  if (!data || data.available !== true) {
    const reason = data && typeof data.reason === 'string' && data.reason ? data.reason : '';
    return reason
      ? format('Isolation is unavailable: {reason}. Run a local check instead.', { reason })
      : t('Isolation is unavailable. Run a local check instead.');
  }
  const isolateChecked = el('isolate')?.checked !== false;
  const dirtyTestFiles =
    Array.isArray(data.dirty_paths) && data.dirty_paths.some(looksLikeTestPath);
  if (isolateChecked && dirtyTestFiles && !el('baselineReset')?.checked)
    return t(
      'Uncommitted test changes need a baseline choice. Reset the baseline or stop before starting.',
    );
  if (typeof apiFilesIssueText === 'function') {
    const apiProblem = apiFilesIssueText();
    if (apiProblem) return apiProblem;
  }
  return '';
}

function refreshSendButton() {
  if (typeof config === 'undefined' || !config) return;
  const button = el('send');
  if (!button) return;
  const issue = (typeof teamIssue === 'function' ? teamIssue() : '') || planIssue();
  button.disabled = !!(typeof busy !== 'undefined' && busy) || !config || !!issue;
  // The composer button label follows the plan-review toggle for automatic
  // project parallel coding without changing the base send behavior.
  if (typeof syncPlanReviewSendButton === 'function') syncPlanReviewSendButton();
}

function renderPlanFacts(facts, model, state) {
  const workspace = model.workspace;
  // Successful preflight facts are optional once nothing blocks the start;
  // collapse them behind a summary while warnings stay outside the details.
  const success = state === 'ready' && model.available;
  let target = facts;
  if (success) {
    const details = node('details', '', 'planDetails', facts);
    details.open = planFactsOpen;
    details.ontoggle = () => {
      planFactsOpen = !!details.open;
    };
    const summary = node('summary', '', 'planSummary', details);
    node('strong', t('Project'), '', summary);
    node('span', workspace, 'planPath', summary);
    target = details;
  } else {
    const projectLine = node('div', '', 'planLine', facts);
    node('strong', t('Project'), '', projectLine);
    node('span', workspace, 'planPath', projectLine);
  }
  const leadProfile = typeof profile === 'function' && lead ? profile(lead.value) : null;
  if (isApiProfile(leadProfile)) {
    const dest = apiDestination(
      leadProfile,
      typeof apiConnections !== 'undefined' ? apiConnections : [],
    );
    const apiTarget = dest?.endpoint && dest?.model ? target : facts;
    const targetLine = node('div', '', 'planLine', apiTarget);
    node('strong', t('Target address'), '', targetLine);
    node('code', dest?.endpoint || t('Connection missing'), '', targetLine);
    const modelLine = node('div', '', 'planLine', apiTarget);
    node('strong', t('Model'), '', modelLine);
    node('span', dest?.model || t('Model missing'), '', modelLine);
    const accessLine = node('div', '', 'planLine', apiTarget);
    node('strong', t('Permissions'), '', accessLine);
    const parallelCoding = typeof isParallelCodingActive === 'function' && isParallelCodingActive();
    node(
      'span',
      parallelCoding
        ? t('Automatic project scope')
        : t(leadProfile.allow_edits ? 'Can edit approved files' : 'Read-only'),
      'apiPlanAccess',
      accessLine,
    );
  }
  const commandLine = node('div', '', 'planLine', target);
  node('strong', t('Command'), '', commandLine);
  const scopedMode =
    model.verificationMode === 'targeted' || model.verificationMode === 'regression';
  node(
    'code',
    scopedMode ? t('Targets are chosen in the plan') : model.command,
    '',
    commandLine,
  );
  const toolMissing = config?.tools?.[model.suite] === false;
  const toolLine = node('div', '', 'planLine', toolMissing ? facts : target);
  node('strong', t('Test runner'), '', toolLine);
  node(
    'span',
    t(toolMissing ? 'Not found on PATH' : 'Found on PATH'),
    toolMissing ? 'error' : 'foundText',
    toolLine,
  );
  if (model.scopeKey) node('div', t(model.scopeKey), 'planScope', target);
  if (scopedMode) {
    node(
      'div',
      t(
        model.verificationMode === 'regression'
          ? 'Runs the regression test on the original commit and the candidate. Other tests are not started.'
          : 'Only the selected test files run. The full project test suite is not started.',
      ),
      'planScope',
      target,
    );
    node(
      'div',
      t('Targets, commands and expected runs appear in the plan before approval.'),
      'planNote',
      target,
    );
    if (model.suite === 'cargo')
      node(
        'div',
        t(
          'Cargo may compile dependencies for this target. A single integration test is not a single-file compile.',
        ),
        'planWarning',
        facts,
      );
  } else if (model.fullSuite) {
    node(
      'div',
      t(
        'This runs the full test suite. You will confirm the full-suite scope before starting.',
      ),
      'planWarning',
      facts,
    );
  }
  // Disk estimates are advisory; the back end rechecks free space before any
  // test process starts and stops with a clear reason when space is short.
  // The reported free space is the tighter bound across the app data and
  // temporary volumes, so the UI must not attribute it to one drive.
  const diskLine = node('div', '', 'planLine', target);
  node('strong', t('Available disk space'), '', diskLine);
  node(
    'span',
    model.free_bytes !== null
      ? model.free_bytes_text
      : t('Unknown (checked again before starting)'),
    model.low_disk ? 'planWarningText' : '',
    diskLine,
  );
  if (model.temp_volume)
    node(
      'div',
      format('Temporary drive: {volume}', { volume: model.temp_volume }),
      'planNote',
      target,
    );
  node(
    'div',
    t('Available disk space is the minimum across app data and temporary volumes.'),
    'planNote',
    target,
  );
  if (model.low_disk)
    node(
      'div',
      model.temp_volume
        ? format(
            'Low disk space: {free} is the minimum across app data and temporary volumes ({volume}). Verification may stop before tests start.',
            { free: model.free_bytes_text, volume: model.temp_volume },
          )
        : format(
            'Low disk space: {free} is the minimum across app data and temporary volumes. Verification may stop before tests start.',
            { free: model.free_bytes_text },
          ),
      'planWarning',
      facts,
    );
  node(
    'div',
    model.temp_volume
      ? format('Temporary verification files are stored on {volume} and are cleaned up after the run.', {
          volume: model.temp_volume,
        })
      : t(
          'Temporary verification files are stored in the system temporary folder and are cleaned up after the run.',
        ),
    'planNote',
    target,
  );
  if (state === 'loading') {
    node('div', t('Checking Git baseline and isolated worktree…'), 'planNote', facts);
    return;
  }
  if (state === 'error') {
    node(
      'div',
      format('Isolation could not be checked: {error}', { error: model.error }),
      'planWarning',
      facts,
    );
    const actions = node('div', '', 'planActions', facts);
    action(actions, 'Retry preflight', () => ensurePreflight(true), 'subtle');
    const local = action(actions, 'Run local check', planLocalCheck, 'subtle');
    local.disabled = planInputsLocked() || config?.tools?.[model.suite] === false;
    local.title = t('Runs tests in the project folder without calling an agent.');
    return;
  }
  if (!model.available) {
    const reason = model.reason || t('Unknown reason');
    node(
      'div',
      format('Isolation is unavailable: {reason}. Only local checks can run for this project.', {
        reason,
      }),
      'planWarning',
      facts,
    );
    const actions = node('div', '', 'planActions', facts);
    const local = action(actions, 'Run local check', planLocalCheck, 'primary');
    local.disabled = planInputsLocked() || config?.tools?.[model.suite] === false;
    local.title = t('Runs tests in the project folder without calling an agent.');
    node(
      'div',
      t('No agent will edit your project folder while isolation is unavailable.'),
      'planNote',
      facts,
    );
    return;
  }
  const commitLine = node('div', '', 'planLine', target);
  node('strong', t('Base commit'), '', commitLine);
  const commit = node('code', model.base_commit_short || t('Unknown'), '', commitLine);
  if (model.base_commit) commit.title = model.base_commit;
  // Keep uncommitted-change warnings visible outside the collapsed facts.
  const dirtyLine = node('div', '', 'planLine', model.dirty_paths.length ? facts : target);
  node('strong', t('Uncommitted changes'), '', dirtyLine);
  node(
    'span',
    model.dirty_paths.length
      ? format('{n} path(s) stay in the project folder and are not copied', {
          n: model.dirty_paths.length,
        })
      : t('No uncommitted changes in the project folder.'),
    model.dirty_paths.length ? 'planWarningText' : '',
    dirtyLine,
  );
  if (model.dirty_paths.length) {
    const details = node('details', '', 'planDirty', target);
    node('summary', t('Show uncommitted paths'), '', details);
    for (const path of model.dirty_paths) node('div', path, 'planDirtyPath', details);
  }
  const execLine = node('div', '', 'planLine', target);
  node('strong', t('Execution folder'), '', execLine);
  node(
    'code',
    model.mode === 'isolated' ? model.execution || t('Managed isolated worktree') : model.workspace,
    '',
    execLine,
  );
  if (model.mode === 'isolated') {
    node(
      'div',
      t(
        'The agent and tests run in a separate Git worktree at the base commit. Your project folder stays untouched until you apply a patch.',
      ),
      'planNote',
      target,
    );
  } else {
    node(
      'div',
      format('Direct edit: the agent writes to {path} and may overwrite uncommitted changes.', {
        path: model.workspace,
      }),
      'planWarning',
      facts,
    );
  }
  if (model.needsBaselineChoice) {
    node(
      'div',
      format('Uncommitted test changes are not copied into the isolated worktree: {paths}', {
        paths: model.dirty_test_paths.join(', '),
      }),
      'planWarning',
      facts,
    );
    node(
      'div',
      model.baselineReset
        ? t('Confirmed reset: the next baseline uses the current test files.')
        : t(
            'Check reset to rebuild the baseline from the current test files, or stop and run a local check instead.',
          ),
      'planNote',
      facts,
    );
    const actions = node('div', '', 'planActions', facts);
    const local = action(actions, 'Run local check', planLocalCheck, 'subtle');
    local.disabled = planInputsLocked() || config?.tools?.[model.suite] === false;
  }
  node(
    'div',
    t(
      'Isolation separates file changes only; commands, hooks and network access still run with your account.',
    ),
    'planNote',
    target,
  );
}

function renderPlanRecommendation(box, recommendation, locked) {
  box.replaceChildren();
  if (!recommendation) {
    node('div', t('No recommendation yet. Choose an agent manually.'), 'meta', box);
    return;
  }
  const name = recommendation.name || recommendation.agent || '—';
  const samples = format(recommendation.samples === 1 ? '{n} sample' : '{n} samples', {
    n: recommendation.samples,
  });
  const coding = typeof isParallelCodingActive === 'function' && isParallelCodingActive();
  let target = box;
  if (coding) {
    // Project coding keeps the composer compact: the summary shows only the
    // primary recommendation while full advice and actions stay in details.
    const details = node('details', '', 'planRecDetails', box);
    details.open = planRecommendationOpen;
    details.ontoggle = () => {
      planRecommendationOpen = !!details.open;
    };
    const summary = node('summary', '', 'planRecSummary', details);
    node('strong', format('Recommended: {name}', { name }), '', summary);
    node('span', samples, 'meta', summary);
    target = node('div', '', 'planRecBody', details);
  } else {
    const title = node('div', '', 'planRecTitle', box);
    node('strong', format('Recommended: {name}', { name }), '', title);
    node('span', samples, 'meta', title);
  }
  const reason = recommendation.reasonKey
    ? format(recommendation.reasonKey, recommendation.reasonValues)
    : recommendation.reason;
  if (reason) node('div', reason, 'planRecReason', target);
  if (recommendation.insufficient)
    node('div', t('Limited evidence (fewer than five comparable runs).'), 'planNote', target);
  // Availability blockers stay visible even when the advice is collapsed.
  if (!recommendation.available)
    node('div', t('The recommended agent is disabled or not available.'), 'planWarning', box);
  if (recommendation.manual) {
    const manualLine = node('div', '', 'planRecManual', target);
    node(
      'span',
      format('Manual selection: {name}. Your choice is respected.', {
        name: recommendation.currentName || t('Custom'),
      }),
      'meta',
      manualLine,
    );
    if (flow?.value) {
      node(
        'span',
        t('Workflow controls the lead agent. Choose Custom team to change it.'),
        'meta',
        target,
      );
    } else {
      const use = action(
        manualLine,
        'Use recommendation',
        () => {
          const id = recommendation.agent;
          const candidate = profile(id);
          if (
            !id ||
            !candidate?.enabled ||
            (isApiProfile(candidate)
              ? !!apiProfileIssue(candidate)
              : config?.tools?.[candidate.engine] === false)
          )
            return;
          localStorage.setItem('agentHub.lead', id);
          selectors(id, reviewer.value, '');
          preferences();
        },
        'subtle',
      );
      use.disabled = locked || !recommendation.available;
    }
  } else if (recommendation.matches) {
    node('div', t('Your manual agent selection matches the recommendation.'), 'meta', target);
  }
  node(
    'div',
    t('A found CLI is not proof of sign-in or remaining provider quota.'),
    'planNote',
    target,
  );
}

function handoffBudgetLine(handoff) {
  const remaining = handoff?.remaining;
  if (!remaining || !remaining.hasLimits)
    return [t('No execution limits were set on the previous run.')];
  const lines = [];
  if (remaining.seconds_ms !== null)
    lines.push(
      format('Time left: {seconds} s', { seconds: Math.floor(remaining.seconds_ms / 1000) }),
    );
  if (remaining.calls !== null) lines.push(format('Agent calls left: {n}', { n: remaining.calls }));
  if (remaining.tokens !== null && remaining.tokens !== undefined)
    lines.push(format('Reported tokens left: {n}', { n: remaining.tokens }));
  else if (handoff?.limits?.max_reported_tokens && remaining.tokensKnown === false)
    lines.push(t('Reported tokens left: unknown (usage missing)'));
  if (remaining.missing_usage > 0)
    lines.push(t('Some usage was not reported on the previous run.'));
  return lines;
}

function renderPlanHandoff(box) {
  box.replaceChildren();
  if (!pendingHandoff) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const head = node('div', '', 'planHandoffHead', box);
  node('strong', t('Repair handoff from the previous run'), '', head);
  action(
    head,
    'Clear handoff',
    () => {
      pendingHandoff = null;
      renderPlan();
    },
    'subtle',
  );
  const target =
    pendingHandoff.targetName || pendingHandoff.targetId || t('Choose an agent manually');
  const providerNote = t(
    pendingHandoff.switchesProvider
      ? 'Different provider; you will confirm before sending.'
      : 'Same provider; you will confirm before sending.',
  );
  node(
    'div',
    format('Target agent: {name}', { name: target }) + ' · ' + providerNote,
    'planLine',
    box,
  );
  const goal = node('div', '', 'planHandoffGoal', box);
  node('strong', t('Task goal'), '', goal);
  node('div', pendingHandoff.task || '', 'planHandoffText', goal);
  const originalLine = pendingHandoff.originalTests
    ? format('Original tests preserved · {n} file(s)', { n: pendingHandoff.originalFiles }) +
      (pendingHandoff.originalDigest
        ? ' · SHA-256 ' + pendingHandoff.originalDigest.slice(0, 12)
        : '')
    : t('No protected original test files; only current tests apply.');
  node('div', originalLine, 'planLine', box);
  const budget = node('div', '', 'planHandoffBudget', box);
  node('strong', t('Remaining budget'), '', budget);
  for (const line of handoffBudgetLine(pendingHandoff)) node('div', line, '', budget);
  node(
    'div',
    t(
      'Candidate changes and failure evidence stay attached to the parent run until a new patch is applied.',
    ),
    'meta',
    box,
  );
  node('div', t('Nothing is sent until you review the draft and confirm Send.'), 'meta', box);
}

function renderPlan() {
  refreshSendButton();
  const box = el('plan');
  if (!box) return;
  const suite = el('suite')?.value || '';
  const workspace = config?.workspace || '';
  const locked = planInputsLocked();
  const coding = typeof isParallelCodingActive === 'function' && isParallelCodingActive();
  // Parallel coding shows the shared budget editor inside its own builder, so
  // hide the mirror in the preflight panel to avoid duplicate controls.
  const limitsBox = el('planLimits');
  if (limitsBox) limitsBox.hidden = coding;
  // Parallel coding always runs isolated. Its repair limit stays editable in
  // the shared 0-3 range instead of being forced to zero.
  const isolate = el('isolate');
  if (coding && isolate) isolate.checked = true;
  const repairs = el('repairs');
  if (repairs && coding) {
    if (!/^[0-3]$/.test(String(repairs.value ?? '').trim())) repairs.value = '0';
    repairs.disabled = locked;
    if (repairs.dataset) repairs.dataset.parallelCodingLocked = '0';
  } else if (repairs && repairs.dataset?.parallelCodingLocked === '1') {
    repairs.disabled = locked;
    repairs.dataset.parallelCodingLocked = '0';
  }
  syncParallelBudget({ locked });
  if (!suite || !workspace) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const key = planKey();
  const state =
    planPreflight?.key === key ? planPreflight.status : planPreflight ? 'stale' : 'loading';
  const data = state === 'ready' ? planPreflight.data : null;
  const error = state === 'error' ? planPreflight?.error || '' : '';
  const verificationMode =
    typeof planReviewCreateRequested === 'function' &&
    planReviewCreateRequested() &&
    typeof globalThis !== 'undefined' &&
    globalThis.Verification &&
    typeof globalThis.Verification.verificationModeForRequest === 'function'
      ? globalThis.Verification.verificationModeForRequest(suite) || 'legacy'
      : 'legacy';
  const model = preflightPlan({
    preflight: data,
    error,
    suite,
    workspace,
    tools: config?.tools || {},
    profiles: typeof catalog !== 'undefined' ? catalog.profiles : [],
    leadId: lead?.value || '',
    isolateChecked: el('isolate')?.checked !== false,
    handoff: pendingHandoff,
    baselineReset: !!el('baselineReset')?.checked,
    verificationMode,
  });
  const facts = el('planFacts');
  const note = el('planNote');
  const controls = el('planControls');
  const recommendation = el('planRecommendation');
  const handoff = el('planHandoff');
  const baselineWrap = el('baselineResetWrap');
  const baselineInput = el('baselineReset');
  facts.replaceChildren();
  note.replaceChildren();
  recommendation.replaceChildren();
  renderPlanFacts(facts, model, state === 'ready' || state === 'error' ? state : 'loading');
  // Automatic project scope guidance lives in the single #parallelScopeNotice
  // disclosure below the shared budget editor, so plan facts stay compact.
  const readyAvailable = state === 'ready' && model.available;
  if (controls) controls.hidden = !readyAvailable;
  if (isolate) isolate.disabled = locked || !readyAvailable || coding;
  for (const id of ['limitSeconds', 'limitCalls', 'limitTokens']) {
    const input = el(id);
    if (input) {
      input.placeholder = t('No limit');
      input.disabled = locked || !readyAvailable;
    }
  }
  if (baselineWrap) {
    baselineWrap.hidden = !model.needsBaselineChoice;
    if (!model.needsBaselineChoice && baselineInput) baselineInput.checked = false;
  }
  if (baselineInput) baselineInput.disabled = locked || !model.needsBaselineChoice;
  if (readyAvailable) {
    renderPlanRecommendation(recommendation, model.recommendation, locked);
    note.textContent = '';
  } else {
    recommendation.replaceChildren();
  }
  renderPlanHandoff(handoff);
  if (typeof renderApiFilesPanel === 'function') renderApiFilesPanel();
  refreshSendButton();
}

// The ordinary warning stays compact by default. The full risk text and Verify
// guidance remain available through a native details/summary disclosure.
let ordinaryWarningOpen = false;

function ordinaryWarningContent(api) {
  return api
    ? {
        summary: t('API chat · Messages and references may be sent'),
        detail: t(
          "Plain API chat may send this agent's role instructions, your messages, conversation history and selected references. It does not access project files automatically; choose Verify to approve files for a candidate patch.",
        ),
      }
    : {
        summary: t('Direct access · Can read and edit project files'),
        detail: t(
          'Ordinary chat works directly in the project folder and can read or change files. Choose Verify to run an agent in an isolated copy and review changes before applying.',
        ),
      };
}

function canRenderOrdinaryDisclosure(box) {
  return (
    typeof document !== 'undefined' &&
    typeof document.createElement === 'function' &&
    typeof box.replaceChildren === 'function' &&
    typeof box.appendChild === 'function' &&
    typeof box.querySelector === 'function'
  );
}

function updateOrdinaryWarning() {
  const box = el('ordinaryWarning');
  if (!box) return;
  const suite = el('suite')?.value || '';
  box.hidden = !!suite;
  if (suite) {
    box.textContent = '';
    return;
  }
  const leadProfile = typeof profile === 'function' && lead ? profile(lead.value) : null;
  const content = ordinaryWarningContent(isApiProfile(leadProfile));
  // Mock DOM nodes without element APIs still receive the original plain text.
  if (!canRenderOrdinaryDisclosure(box)) {
    box.textContent = content.detail;
    return;
  }
  const existing = box.querySelector('details');
  if (existing && typeof existing.open === 'boolean') ordinaryWarningOpen = existing.open;
  const disclosure = document.createElement('details');
  const label = document.createElement('summary');
  const detail = document.createElement('div');
  // A partial mock that cannot build the disclosure still gets the plain text.
  if (!disclosure || !label || !detail || typeof disclosure.append !== 'function') {
    box.textContent = content.detail;
    return;
  }
  box.replaceChildren();
  disclosure.className = 'ordinaryWarningDetails';
  disclosure.open = ordinaryWarningOpen;
  disclosure.ontoggle = () => {
    ordinaryWarningOpen = !!disclosure.open;
  };
  label.className = 'ordinaryWarningSummary';
  label.textContent = content.summary;
  detail.className = 'ordinaryWarningDetail meta';
  detail.textContent = content.detail;
  disclosure.append(label, detail);
  box.appendChild(disclosure);
}

if (typeof document !== 'undefined') {
  for (const { planId, parallelId } of budgetFieldPairs) {
    const plan = el(planId);
    if (plan) plan.oninput = () => applyBudgetInput('plan');
    const parallel = el(parallelId);
    if (parallel) parallel.oninput = () => applyBudgetInput('parallel');
  }
  const isolate = el('isolate');
  if (isolate) isolate.onchange = () => renderPlan();
  const baselineReset = el('baselineReset');
  if (baselineReset) baselineReset.onchange = () => renderPlan();
}
