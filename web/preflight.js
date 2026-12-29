// Composer planning UI for P0-01, P0-03 and P0-04. It shows the Git baseline,
// uncommitted paths, execution folder, agent recommendation and run limits
// before a verified task starts.
let planPreflight = null;
let pendingHandoff = null;

function planKey() {
  return (config?.workspace || '') + '\0' + (el('suite')?.value || '');
}

function planLimitValues() {
  return {
    max_seconds: el('limitSeconds')?.value ?? '',
    max_agent_calls: el('limitCalls')?.value ?? '',
    max_reported_tokens: el('limitTokens')?.value ?? '',
  };
}

function applyPlanLimits(values = {}) {
  const fields = [
    ['limitSeconds', 'max_seconds'],
    ['limitCalls', 'max_agent_calls'],
    ['limitTokens', 'max_reported_tokens'],
  ];
  for (const [id, key] of fields) {
    const input = el(id);
    if (input) input.value = values?.[key] ?? '';
  }
}

function validatePlanLimits() {
  const result = parseLimitsInput(planLimitValues());
  const map = {
    max_seconds: 'limitSeconds',
    max_agent_calls: 'limitCalls',
    max_reported_tokens: 'limitTokens',
  };
  for (const [key, id] of Object.entries(map)) {
    const input = el(id);
    const hint = el(id + 'Error');
    const error = result.errors[key] || '';
    if (input) input.setAttribute('aria-invalid', error ? 'true' : 'false');
    if (hint) hint.textContent = error ? t(error) : '';
  }
  return result;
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
  validatePlanLimits();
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
  validatePlanLimits();
  renderPlan();
}

function beginPlanHandoff(handoff) {
  pendingHandoff = handoff || null;
  applyPlanLimits(limitsFromBudget({ limits: handoff?.limits || {} }));
  const isolate = el('isolate');
  if (isolate) isolate.checked = true;
  validatePlanLimits();
  renderPlan();
}

function planInputsLocked() {
  const running = typeof busy !== 'undefined' && busy;
  const session = typeof current !== 'undefined' ? current : null;
  return !!running || (typeof active === 'function' && active(session));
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
}

function renderPlanFacts(facts, model, state) {
  const workspace = model.workspace;
  const projectLine = node('div', '', 'planLine', facts);
  node('strong', t('Project'), '', projectLine);
  node('span', workspace, 'planPath', projectLine);
  const leadProfile = typeof profile === 'function' && lead ? profile(lead.value) : null;
  if (isApiProfile(leadProfile)) {
    const dest = apiDestination(
      leadProfile,
      typeof apiConnections !== 'undefined' ? apiConnections : [],
    );
    const targetLine = node('div', '', 'planLine', facts);
    node('strong', t('Target address'), '', targetLine);
    node('code', dest?.endpoint || t('Connection missing'), '', targetLine);
    const modelLine = node('div', '', 'planLine', facts);
    node('strong', t('Model'), '', modelLine);
    node('span', dest?.model || t('Model missing'), '', modelLine);
    const accessLine = node('div', '', 'planLine', facts);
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
  const commandLine = node('div', '', 'planLine', facts);
  node('strong', t('Command'), '', commandLine);
  node('code', model.command, '', commandLine);
  const toolLine = node('div', '', 'planLine', facts);
  node('strong', t('Test runner'), '', toolLine);
  node(
    'span',
    t(config?.tools?.[model.suite] === false ? 'Not found on PATH' : 'Found on PATH'),
    config?.tools?.[model.suite] === false ? 'error' : 'foundText',
    toolLine,
  );
  if (model.scopeKey) node('div', t(model.scopeKey), 'planScope', facts);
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
  const commitLine = node('div', '', 'planLine', facts);
  node('strong', t('Base commit'), '', commitLine);
  const commit = node('code', model.base_commit_short || t('Unknown'), '', commitLine);
  if (model.base_commit) commit.title = model.base_commit;
  const dirtyLine = node('div', '', 'planLine', facts);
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
    const details = node('details', '', 'planDirty', facts);
    node('summary', t('Show uncommitted paths'), '', details);
    for (const path of model.dirty_paths) node('div', path, 'planDirtyPath', details);
  }
  const execLine = node('div', '', 'planLine', facts);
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
      facts,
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
    facts,
  );
}

function renderPlanRecommendation(box, recommendation, locked) {
  box.replaceChildren();
  if (!recommendation) {
    node('div', t('No recommendation yet. Choose an agent manually.'), 'meta', box);
    return;
  }
  const name = recommendation.name || recommendation.agent || '—';
  const title = node('div', '', 'planRecTitle', box);
  node('strong', format('Recommended: {name}', { name }), '', title);
  node(
    'span',
    format(recommendation.samples === 1 ? '{n} sample' : '{n} samples', {
      n: recommendation.samples,
    }),
    'meta',
    title,
  );
  const reason = recommendation.reasonKey
    ? format(recommendation.reasonKey, recommendation.reasonValues)
    : recommendation.reason;
  if (reason) node('div', reason, 'planRecReason', box);
  if (recommendation.insufficient)
    node('div', t('Limited evidence (fewer than five comparable runs).'), 'planNote', box);
  if (!recommendation.available)
    node('div', t('The recommended agent is disabled or not available.'), 'planWarning', box);
  if (recommendation.manual) {
    const manualLine = node('div', '', 'planRecManual', box);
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
        box,
      );
    } else {
      const use = action(
        manualLine,
        'Use recommendation',
        () => {
          const id = recommendation.agent;
          const target = profile(id);
          if (
            !id ||
            !target?.enabled ||
            (isApiProfile(target)
              ? !!apiProfileIssue(target)
              : config?.tools?.[target.engine] === false)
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
    node('div', t('Your manual agent selection matches the recommendation.'), 'meta', box);
  }
  node(
    'div',
    t('A found CLI is not proof of sign-in or remaining provider quota.'),
    'planNote',
    box,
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
  // Parallel coding always runs isolated with no repair attempts.
  const isolate = el('isolate');
  if (coding && isolate) isolate.checked = true;
  const repairs = el('repairs');
  if (repairs) {
    if (coding) {
      repairs.value = '0';
      repairs.disabled = true;
      repairs.dataset.parallelCodingLocked = '1';
    } else if (repairs.dataset.parallelCodingLocked === '1') {
      repairs.disabled = locked;
      repairs.dataset.parallelCodingLocked = '0';
    }
  }
  validatePlanLimits();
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
  if (coding && facts) {
    node(
      'div',
      t(
        'Automatic project discovery: the lead analyzes a filtered manifest of safe tracked source files and splits the task; workers independently choose reads and edit or create safe source and test files in isolated worktrees. No shell tools. The lead merges results and resolves conflicts, then verification runs before you apply. Project files stay unchanged until you apply.',
      ),
      'planNote',
      facts,
    );
  }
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
  box.textContent = isApiProfile(leadProfile)
    ? t(
        "Plain API chat may send this agent's role instructions, your messages, conversation history and selected references. It does not access project files automatically; choose Verify to approve files for a candidate patch.",
      )
    : t(
        'Ordinary chat works directly in the project folder and can read or change files. Choose Verify to run an agent in an isolated copy and review changes before applying.',
      );
}

if (typeof document !== 'undefined') {
  el('limitSeconds').oninput =
    el('limitCalls').oninput =
    el('limitTokens').oninput =
      () => {
        validatePlanLimits();
        refreshSendButton();
      };
  el('isolate').onchange = () => renderPlan();
  el('baselineReset').onchange = () => renderPlan();
}
