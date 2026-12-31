// Shared browser state, user commands, and the desktop API polling loop.
// Bootstrap runs only after all view modules have registered their handlers.
const $ = (s) => document.querySelector(s),
  el = (id) => document.getElementById(id);
const icons = {
  navo: 'M5 19V5l14 14V5',
  memory: 'M3 7l9-4 9 4-9 4-9-4zm0 5 9 4 9-4M3 17l9 4 9-4',
  plus: 'M12 5v14M5 12h14',
  search: 'M20 20l-5-5M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0',
  panel: 'M3 4h18v16H3zM9 4v16',
  power: 'M12 2v10M6 5a9 9 0 1 0 12 0',
  folder: 'M2 6q0-2 2-2h5l3 3h8q2 0 2 2v9q0 2-2 2H4q-2 0-2-2z',
  close: 'M6 6l12 12M6 18L18 6',
  refresh: 'M21 10a9 9 0 1 0-1 7M21 4v6h-6',
  down: 'M6 9l6 6 6-6',
  up: 'M12 20V4M5 11l7-7 7 7',
  stop: 'M6 6h12v12H6z',
  code: 'M7 6l-6 6 6 6M17 6l6 6-6 6M14 3l-4 18',
  bug: 'M7 11a5 5 0 0 1 10 0v5a5 5 0 0 1-10 0zM3 13h4m10 0h4M3 7l4 3m10 0 4-3M3 20l4-3m10 0 4 3M8 3l2 3m4 0 2-3M12 13v7',
  test: 'M12 2l9 4v6q-1 6-9 10-8-4-9-10V6zM8 12l3 3 5-6',
  arrow: 'M6 18L18 6M6 6h12v12',
  file: 'M5 2h9l5 5v15H5zM14 2v6h5',
  claude: 'M12 1v22M1 12h22M4 4l16 16M4 20L20 4M8 2l8 20M2 8l20 8M2 16l20-8M8 22l8-20',
  codex: 'M12 2l10 6v9l-10 5-10-5V8zM7 10l3 3-3 3m6-1h4',
  api: 'M8 3v4M16 3v4M8 17v4M16 17v4M3 8h4M3 16h4M17 8h4M17 16h4M7 7h10v10H7z',
  connections: 'M8 3v4M16 3v4M8 17v4M16 17v4M3 8h4M3 16h4M17 8h4M17 16h4M7 7h10v10H7z',
};
const icon = (name, size = 17) =>
  '<svg aria-hidden="true" width="' +
  size +
  '" height="' +
  size +
  '" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="' +
  (name === 'stop' ? 'currentColor' : 'none') +
  '"><path d="' +
  icons[name] +
  '"/></svg>';
document
  .querySelectorAll('[data-icon]')
  .forEach((n) => n.insertAdjacentHTML('afterbegin', icon(n.dataset.icon)));
let en =
    (localStorage.getItem('navo.locale') ??
      localStorage.getItem('pairkeel.locale') ??
      (navigator.language.toLowerCase().startsWith('zh') ? 'zh-CN' : 'en')) !== 'zh-CN',
  config,
  list = [],
  current = null,
  selected = '',
  busy = false,
  timer,
  lastRender = '',
  lastList = '';
const task = el('task'),
  peer = el('peer'),
  lead = el('lead'),
  log = el('log'),
  article = $('article');
const t = (key) => (en ? key : Object.hasOwn(zhCN, key) ? zhCN[key] : key);
const format = (key, values) => t(key).replace(/\{(\w+)\}/g, (_, name) => values[name]);
const label = (s) =>
  t(
    {
      queued: 'Queued',
      running: 'Running',
      completed: 'Done',
      failed: 'Failed',
      cancelled: 'Stopped',
    }[s],
  );
const active = (r) => r && ['queued', 'running'].includes(r.status);
const parallelTeamMode = () => typeof isParallelTeamActive === 'function' && isParallelTeamActive();
const agent = (a) => {
  const name =
    typeof profileEngineName === 'function'
      ? profileEngineName(a)
      : a === 'claude'
        ? 'Claude Code'
        : a === 'codex'
          ? 'Codex'
          : a === 'api'
            ? 'Custom API'
            : a || '';
  return a === 'api' ? t(name) : name;
};
function node(tag, text, cls, parent) {
  const n = document.createElement(tag);
  n.textContent = text || '';
  n.className = cls || '';
  parent?.append(n);
  return n;
}
function warn(e) {
  el('toast').textContent = t(e.message || e);
  el('toast').hidden = false;
  clearTimeout(timer);
  timer = setTimeout(() => (el('toast').hidden = true), 4200);
}
async function api(path, body, method) {
  const verb = method || (body !== undefined ? 'POST' : 'GET');
  const r = await fetch(
    '/api/' + path,
    verb === 'GET'
      ? { cache: 'no-store' }
      : {
          method: verb,
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body ?? {}),
        },
  );
  if (r.status === 202) return;
  const data = await r.json();
  if (!r.ok) {
    const error = Error(t(data.error || r.statusText));
    error.status = r.status;
    error.data = data;
    throw error;
  }
  return data;
}
function connection(ok) {
  $('.service').classList.toggle('online', ok);
  el('mode').textContent = ok
    ? config.mock
      ? t('Mock mode')
      : t('Local server online')
    : t('Disconnected');
}
function preferences() {
  const leadProfile = profile(lead.value),
    engine = leadProfile?.engine || 'claude',
    a = leadProfile?.name || agent(engine),
    b = profile(reviewer.value)?.name || '—';
  el('leadIcon').innerHTML = icon(engine);
  el('leadIcon').className = engine;
  const parallel = parallelTeamMode();
  if (parallel) {
    el('sub').textContent =
      typeof parallelTeamSummary === 'function' ? parallelTeamSummary() : t('Parallel team');
  } else {
    el('sub').textContent = format(
      peer.checked ? '{lead} leads · {peer} reviews' : '{lead} works independently',
      { lead: a, peer: b },
    );
    if (
      peer.checked &&
      typeof sameModelReview === 'function' &&
      sameModelReview(leadProfile, profile(reviewer.value), apiConnections)
    ) {
      el('sub').textContent +=
        ' · ' + t('Same connection and model: not an independent model check.');
    }
  }
  // Keep the hero subtitle descriptive. Validation issues are shown once in
  // the composer next to the control that resolves them.
  const issue = teamIssue();
  const planProblem = typeof planIssue === 'function' ? planIssue() : '';
  el('send').disabled =
    busy || !config || !!issue || !!planProblem || draftConfirmationPending();
  if (typeof renderApiNotice === 'function') renderApiNotice();
  if (typeof renderPlan === 'function') renderPlan();
  if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
  else if (typeof syncParallelTeam === 'function') syncParallelTeam();
  if (typeof onDraftPreferencesChanged === 'function') onDraftPreferencesChanged();
}
function teamIssue() {
  if (!config) return '';
  if (parallelTeamMode()) return typeof parallelTeamIssue === 'function' ? parallelTeamIssue() : '';
  const required = [lead.value, peer.checked && reviewer.value].filter(Boolean);
  for (const id of required) {
    const person = profile(id);
    if (!person || !person.enabled) return t('Enable matching agents first');
    if (isApiProfile(person)) {
      const issue = apiProfileIssue(person);
      if (issue) return t(apiProfileIssueMessage(issue));
      continue;
    }
    if (config.tools?.[person.engine] === false)
      return format(
        '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
        { name: agent(person.engine) },
      );
  }
  return '';
}
function translate() {
  renderReferences();
  document.documentElement.lang = en ? 'en' : 'zh-CN';
  document.querySelectorAll('[data-t]').forEach((n) => (n.textContent = t(n.dataset.t)));
  el('lang').textContent = en ? 'ZH' : 'EN';
  el('lang').title = t('Switch language');
  el('lang').setAttribute('aria-label', el('lang').title);
  document
    .querySelectorAll('[data-label]')
    .forEach((n) => n.setAttribute('aria-label', t(n.dataset.label)));
  el('query').placeholder = t('Search projects and chats');
  for (const [id, s] of Object.entries({
    menu: 'Toggle sidebar',
    quit: 'Stop server',
    refresh: 'Refresh',
    close: 'Close',
    dismiss: 'Close',
    files: 'Workspace',
  })) {
    el(id).title = t(s);
    el(id).setAttribute('aria-label', t(s));
  }
  el('templates').replaceChildren();
  for (const [kind, title, prompt] of [
    [
      'code',
      'Explore code',
      'Map this project’s structure, stack, entry points and execution flow.',
    ],
    ['bug', 'Find bugs', 'Find reproducible bugs, explain their causes and suggest fixes.'],
    ['test', 'Add tests', 'Add edge case tests for the core logic and run the suite.'],
  ]) {
    const btn = node('button', t(title), '', el('templates'));
    btn.insertAdjacentHTML('afterbegin', icon(kind, 20));
    btn.insertAdjacentHTML('beforeend', icon('arrow', 15));
    btn.onclick = () => {
      task.value = t(prompt);
      task.focus();
    };
  }
  selectors(lead.value, reviewer.value, flow.value);
  preferences();
  lastList = lastRender = '';
  sidebar();
  render();
  if (config) connection(true);
  navigation();
  paint(true);
  if (typeof updateOrdinaryWarning === 'function') updateOrdinaryWarning();
  if (typeof renderPlan === 'function') renderPlan();
  if (typeof renderPolicyBar === 'function') renderPolicyBar();
  if (typeof renderChangesDialog === 'function' && el('changesDialog')?.open) renderChangesDialog();
}
// Navigation and submission advance this token before waiting on the server.
// An earlier poll or open must never replace a newer selection or its draft.
let epoch = 0;
let steerNoticeState = null;
const drafts = new Map();
// P0-03 local draft recovery state. The existing drafts Map stays the
// immediate in-memory cache; draftController mirrors it to IndexedDB.
let draftController = null;
let draftWriterId = '';
let draftInstanceId = '';
let draftRestoring = false;
let draftLoadTicket = 0;
let draftLastNext = null;
let draftRecoveryVisible = false;
let draftDisclosed = false;
let draftUiReady = false;
let draftWrappedRenderReferences = false;
const draftTargetRevisions = new Map();
const draftLastContent = new Map();
const draftLastFull = new Map();
const draftLastScheduled = new Map();
const draftStatusByTarget = new Map();
const draftRecoveryByTarget = new Map();
const draftNoticesByTarget = new Map();
const draftNeedsConfirm = new Set();
// The queued response has no events yet and SessionRecord does not persist
// parallel_ids. Remember submitted workers by record id until history is
// available from the persisted parallel events.
const parallelSubmissions = new Map();
function rememberParallelSubmission(recordId, workerIds, coding = false, repairs = 0) {
  if (typeof recordId !== 'string' || !recordId) return;
  const workers = (Array.isArray(workerIds) ? workerIds : []).filter(
    (id) => typeof id === 'string' && id,
  );
  const repairLimit =
    typeof normalizeParallelRepairs === 'function'
      ? Number(normalizeParallelRepairs(repairs))
      : Number(repairs) || 0;
  if (workers.length)
    parallelSubmissions.set(recordId, {
      workers,
      coding: coding === true,
      repairs: repairLimit,
    });
  else parallelSubmissions.delete(recordId);
}
function isParallelEvent(event, phase) {
  return (
    !!event &&
    typeof event === 'object' &&
    String(event.type).toLowerCase() === 'parallel' &&
    String(event.phase).toLowerCase() === phase
  );
}
// Derive stable worker profile ids in turn order from persisted events.
function parallelWorkersFromEvents(events) {
  const byAgent = new Map();
  for (const event of Array.isArray(events) ? events : []) {
    if (!isParallelEvent(event, 'worker')) continue;
    const agent = typeof event.agent === 'string' ? event.agent.trim() : '';
    const turn = Number(event.turn);
    if (!agent || !Number.isFinite(turn)) continue;
    const known = byAgent.get(agent);
    if (!known || turn < known.turn) byAgent.set(agent, { agent, turn });
  }
  return [...byAgent.values()]
    .sort((left, right) => left.turn - right.turn)
    .map((entry) => entry.agent);
}
function parallelTeamForRecord(next) {
  if (!next || typeof next !== 'object') return null;
  const events = Array.isArray(next.events) ? next.events : [];
  const eventWorkers = parallelWorkersFromEvents(events);
  const remembered =
    typeof next.id === 'string' && next.id ? parallelSubmissions.get(next.id) : null;
  const rememberedWorkers = Array.isArray(remembered)
    ? remembered
    : Array.isArray(remembered?.workers)
      ? remembered.workers
      : [];
  const workers = eventWorkers.length ? eventWorkers : rememberedWorkers.slice();
  if (!workers.length) return null;
  const plan = events.find((event) => isParallelEvent(event, 'plan'));
  const planLead = typeof plan?.agent === 'string' ? plan.agent.trim() : '';
  const leadId = [next.assignment?.lead?.id, next.lead_id, planLead]
    .map((id) => (typeof id === 'string' ? id.trim() : ''))
    .find(Boolean);
  if (!leadId) return null;
  // Parallel coding is identified by its merge/conflict/repair phases or by a
  // non-check delivery plan. Ordinary parallel chat has no delivery plan.
  const eventCoding = events.some(
    (event) =>
      isParallelEvent(event, 'merge') ||
      isParallelEvent(event, 'conflict') ||
      isParallelEvent(event, 'repair'),
  );
  const deliveryCoding = !!(next.delivery && next.delivery.check_only !== true);
  const rememberedCoding = !Array.isArray(remembered) && remembered?.coding === true;
  const coding = eventCoding || deliveryCoding || (rememberedCoding && !eventWorkers.length);
  const savedRepairs =
    next.delivery && next.delivery.repairs !== undefined && next.delivery.repairs !== null
      ? next.delivery.repairs
      : !Array.isArray(remembered)
        ? remembered?.repairs
        : undefined;
  const repairs =
    typeof normalizeParallelRepairs === 'function'
      ? normalizeParallelRepairs(savedRepairs)
      : String(Number(savedRepairs) || 0);
  return { leadId, workers, coding, repairs };
}
function restoreParallelHistory(next) {
  if (typeof restoreParallelTeamDraft !== 'function') return false;
  const team = parallelTeamForRecord(next);
  // Never guess a replacement when the recorded lead is unavailable.
  if (!team || !profile(team.leadId)?.enabled) return false;
  peer.checked = false;
  selectors(team.leadId, '', '');
  if (
    !restoreParallelTeamDraft({
      parallel: true,
      parallelCoding: team.coding,
      parallelWorkers: team.workers,
    })
  )
    return false;
  if (team.coding && next?.delivery && typeof next.delivery.suite === 'string') {
    // Coding history reopens with its verification suite and saved repair
    // limit; older records without the field fall back to zero.
    const suiteInput = el('suite');
    if (suiteInput) suiteInput.value = next.delivery.suite;
    const repairsInput = el('repairs');
    if (repairsInput) repairsInput.value = team.repairs;
  }
  if (
    team.coding &&
    next?.budget &&
    typeof limitsFromBudget === 'function' &&
    typeof applyPlanLimits === 'function'
  ) {
    // Reopen earlier parallel coding turns with the shared budget they used
    // so a follow-up starts from the visible configuration instead of blank.
    applyPlanLimits(limitsFromBudget({ limits: next.budget.limits || {} }));
    if (typeof validatePlanLimits === 'function') validatePlanLimits();
  }
  if (typeof noteTeamManual === 'function') noteTeamManual();
  preferences();
  return true;
}
function budgetHasValues(values) {
  return (
    !!values &&
    ['max_seconds', 'max_agent_calls', 'max_reported_tokens'].some(
      (key) => String(values[key] ?? '').trim() !== '',
    )
  );
}
function draftsAvailable() {
  return typeof NavoDrafts !== 'undefined' && !!NavoDrafts;
}


function draftConfirmationPending() {
  if (!draftsAvailable() || !config) return false;
  const meta = typeof draftStorageMeta === 'function' ? draftStorageMeta() : null;
  return !!meta && draftNeedsConfirm.has(meta.targetKey);
}

function saveDraft() {
  if (draftsAvailable() && config && typeof commitEditorDraft === 'function') {
    commitEditorDraft({ immediate: true });
    return;
  }
  // Legacy in-memory cache when the draft storage bundle is not loaded.
  const key = draftKey();
  if (task.value || references.length)
    drafts.set(key, {
      text: task.value,
      references,
      lead: lead.value,
      review: peer.checked,
      reviewer: reviewer.value,
      workflow: flow.value,
      suite: el('suite').value,
      repairs: el('repairs').value,
      isolate: el('isolate')?.checked !== false,
      limits: typeof planLimitValues === 'function' ? planLimitValues() : null,
      baselineReset: !!el('baselineReset')?.checked,
      handoff: typeof pendingHandoff !== 'undefined' ? pendingHandoff : null,
      apiFiles: typeof apiFilesDraft === 'function' ? apiFilesDraft() : null,
      parallel: parallelTeamMode(),
      parallelCoding: typeof isParallelCodingActive === 'function' && isParallelCodingActive(),
      parallelWorkers: typeof parallelTeamWorkers === 'function' ? parallelTeamWorkers() : [],
    });
  else drafts.delete(key);
}

// Apply the existing configuration rules for an in-memory or recovered draft.
function applyDraftToComposer(draft, next = null, { skipCheck = false } = {}) {
  task.value = draft?.text || '';
  references = Array.isArray(draft?.references) ? draft.references.map((ref) => ({ ...ref })) : [];
  renderReferences();
  const draftParallel = draft?.parallel === true && !draft?.workflow;
  // A handoff is addressed to a particular agent. Browsing another chat
  // must never silently replace it with the global default.
  if (
    draft &&
    !active(next) &&
    profile(draft.lead)?.enabled &&
    (draftParallel || !draft.review || profile(draft.reviewer)?.enabled) &&
    (!draft.workflow || catalog.workflows.some((f) => f.id === draft.workflow && usable(f)))
  ) {
    peer.checked = draftParallel ? false : draft.review;
    // A restored draft is an explicit choice for this task; project defaults
    // must not silently replace it.
    if (typeof noteTeamManual === 'function') noteTeamManual();
    selectors(draft.lead, draft.reviewer, draft.workflow);
    if (typeof restoreParallelTeamDraft === 'function')
      restoreParallelTeamDraft(draftParallel ? draft : { parallel: false, parallelWorkers: [] });
    el('suite').value = draft.suite || '';
    const repairsValue = draft.repairs ?? '';
    el('repairs').value =
      draftParallel && isParallelCodingActive()
        ? typeof normalizeParallelRepairs === 'function'
          ? normalizeParallelRepairs(repairsValue)
          : repairsValue
        : repairsValue;
    if (typeof restorePlanDraft === 'function')
      restorePlanDraft({ ...draft, handoff: null, apiFiles: null });
    // Approved files and handoffs are never restored as execution authority.
    if (typeof resetApiFiles === 'function') resetApiFiles();
    if (typeof setPlanReviewEnabled === 'function' && typeof draft.reviewPlan === 'boolean')
      setPlanReviewEnabled(draft.reviewPlan);
    preferences();
  } else {
    if (draft && !active(next))
      warn(t('Previous configuration unavailable. Check the team before sending.'));
    configureSession(next);
  }
  if (!skipCheck) checkNotice();
}

function restoreDraft(next = null, { revealOnOverview = false } = {}) {
  draftLastNext = next;
  const draft = drafts.get(draftKey());
  draftRestoring = true;
  try {
    applyDraftToComposer(draft || null, next);
  } finally {
    draftRestoring = false;
  }
  if (typeof initializeDraftTarget === 'function')
    initializeDraftTarget(next, { revealOnOverview });
}

// --- Send snapshot protection --------------------------------------------

function allowDraftEditingWhileSending() {
  // The composer textarea stays editable while a send is awaiting the server
  // so newly typed text is never lost; submit itself is still guarded by busy.
  if (task && 'readOnly' in task) task.readOnly = false;
}

function beginDraftSend() {
  const meta = draftsAvailable() && config ? draftStorageMeta() : null;
  let revision = null;
  if (meta) {
    // Cancel any in-flight draft load so a late restore cannot race the send.
    draftLoadTicket += 1;
    // Capture the exact revision that is about to be submitted and enqueue its
    // durable write before waiting on preflight or the server response.
    commitEditorDraft({ immediate: true });
    revision = draftTargetRevisions.get(meta.targetKey) || 0;
  }
  return {
    key: draftKey(),
    text: task.value,
    references: references.map((ref) => ({ id: ref.id, part: ref.part })),
    targetKey: meta?.targetKey || '',
    writerId: meta?.writerId || '',
    project: meta?.project || config?.workspace || '',
    scope: meta?.scope || '',
    revision,
    page: typeof page !== 'undefined' ? page : 'chat',
    contentSignature: meta ? NavoDrafts.draftContentSignature(captureDraftSnapshot()) : '',
    referencesFull: references.map((ref) => ({ id: ref.id, part: ref.part })),
    meta,
  };
}

function draftMatchesSendSnapshot(sent) {
  if (!sent) return false;
  if (draftKey() !== sent.key) return false;
  if (typeof page !== 'undefined' && sent.page && page !== sent.page) return false;
  if (sent.meta) {
    const meta = draftStorageMeta();
    if (!meta || meta.targetKey !== sent.targetKey) return false;
    if (sent.revision !== null && (draftTargetRevisions.get(sent.targetKey) || 0) !== sent.revision)
      return false;
  }
  return (
    task.value === sent.text &&
    references.length === sent.references.length &&
    references.every(
      (ref, index) =>
        ref &&
        ref.id === sent.references[index].id &&
        ref.part === sent.references[index].part,
    )
  );
}

function clearComposerAfterSubmit() {
  task.value = '';
  references = [];
  renderReferences();
  if (typeof pendingHandoff !== 'undefined') pendingHandoff = null;
  if (typeof resetApiFiles === 'function') resetApiFiles();
  if (typeof renderPlan === 'function') renderPlan();
}

function clearComposerAfterSteer() {
  task.value = '';
  references = [];
  renderReferences();
  if (typeof resetApiFiles === 'function') resetApiFiles();
  if (typeof renderPlan === 'function') renderPlan();
}

function finishDraftSend(sent, { sameDraft = false } = {}) {
  if (!sent || !sent.meta || !draftsAvailable()) return;
  const meta = sent.meta;
  if (draftController) {
    // Delete only the submitted revision; newer edits typed while waiting are
    // preserved and a tombstone stops queued old writes from resurrecting it.
    draftController.deleteVersion({
      targetKey: sent.targetKey,
      writerId: sent.writerId,
      revision: sent.revision ?? 0,
      reason: 'sent',
    });
  }
  if (sameDraft) {
    drafts.delete(sent.key);
    draftNoticesByTarget.delete(sent.targetKey);
    const currentMeta = currentDraftMeta();
    if (currentMeta && currentMeta.targetKey === sent.targetKey) {
      const empty = captureDraftSnapshot();
      draftLastContent.set(sent.targetKey, NavoDrafts.draftContentSignature(empty));
      draftLastFull.set(sent.targetKey, NavoDrafts.draftFullSignature(empty));
      draftLastScheduled.set(sent.targetKey, NavoDrafts.draftFullSignature(empty));
      draftStatusByTarget.set(sent.targetKey, { status: 'idle' });
    }
  } else if (currentDraftMeta()?.targetKey === sent.targetKey) {
    // New content typed while the response was pending must remain saved.
    commitEditorDraft({ immediate: true });
  }
  renderDraftUi();
}

function noteDraftSendUnconfirmed() {
  if (!draftsAvailable()) return;
  const meta = currentDraftMeta();
  if (!meta) return;
  showDraftNotice(
    t('Send was not confirmed. Check the conversation before sending again.'),
    { confirm: false },
  );
}

function configureSession(next) {
  // Fresh tasks and sessions without a draft start from the recorded team,
  // never from a stale parallel selection.
  if (typeof resetParallelTeam === 'function') resetParallelTeam();
  // Existing sessions keep their recorded assignment. Only a fresh task may
  // inherit the project default team.
  if (typeof notePolicySession === 'function') notePolicySession(next);
  const assignment = next?.assignment;
  if (assignment) {
    const { lead, reviewer, workflow } = assignment;
    if (
      !profile(lead.id)?.enabled ||
      (reviewer && !profile(reviewer.id)?.enabled) ||
      (workflow && !catalog.workflows.some((f) => f.id === workflow.id && usable(f)))
    ) {
      warn(t('Previous configuration unavailable. Check the team before sending.'));
    }
  }
  // Verification is an explicit action for one submission. A follow-up
  // question must not trigger another implementation and repair cycle.
  el('suite').value = '';
  el('repairs').value = 1;
  if (typeof resetPlanControls === 'function') resetPlanControls();
  if (typeof resetApiFiles === 'function') resetApiFiles();
  const available = enabled().filter((p) =>
    isApiProfile(p) ? !apiProfileIssue(p) : config.tools?.[p.engine] !== false,
  );
  const preferred = available.find((p) => p.id === config.lead_agent) || available[0];
  const pairAvailable = available.some(
    (p) => p.id !== preferred?.id && profilesCanPair(preferred, p),
  );
  peer.checked =
    next?.peer_review ??
    (localStorage.getItem('agentHub.peerReview') ?? String(config.peer_review && pairAvailable)) ===
      'true';
  selectors(
    assignment?.lead.id ||
      (!next?.delivery?.check_only && next?.lead_agent) ||
      localStorage.getItem('agentHub.lead') ||
      preferred?.id ||
      config.lead_agent,
    assignment?.reviewer?.id,
    assignment?.workflow?.id,
  );
  if (typeof applyProjectPolicyDefault === 'function') applyProjectPolicyDefault();
  // Parallel sessions record workers in parallel events instead of assignment
  // fields. Restore that team so queued, running and historical records show
  // the correct mode instead of falling back to single-agent defaults.
  restoreParallelHistory(next);
}

async function openSession(
  requested,
  { record = null, background = false, folder = null, revealDraftOnOverview = false } = {},
) {
  if (busy && !record) return;
  const ticket = ++epoch;
  try {
    // Clicking a historical task highlights that exchange, but new replies
    // always target the latest turn in the same chat.
    const id = record?.id || conversation(requested).at(-1)?.id || requested;
    const next = id ? record || (await api('sessions/' + id)) : null;
    if (ticket !== epoch) return;
    if (!background || id) page = 'chat';
    if (id) sessionStorage.setItem('navo.thread', conversation(id)[0]?.id || id);
    else sessionStorage.removeItem('navo.thread');
    saveDraft();
    // Any navigation dismisses the transient steering notice; subsequent
    // renders show persisted steer events from the selected run instead.
    steerNoticeState = null;
    selected = id;
    current = next;
    liveParent = null;
    activateProject(next?.workspace || folder || config.workspace);
    if (next) collapsed.delete(next.workspace);
    restoreDraft(next, { revealOnOverview: revealDraftOnOverview && !id });
    if (!background && innerWidth <= 800) document.body.classList.remove('fold');
    lastRender = '';
    sidebar();
    render();
    showFiles();
    navigation();
    paint(true);
    if (!background) task.focus({ preventScroll: true });
    if (requested !== id)
      Array.from(article.querySelectorAll('.historyTurn'))
        .find((row) => row.dataset.turn === requested)
        ?.scrollIntoView({ block: 'start' });
  } catch (e) {
    if (ticket === epoch) warn(e);
  }
}

async function initializeWorkbench(ticket) {
  // Publish a complete snapshot so a failed request can be retried on the
  // next poll without leaving a partially initialized project selector.
  const snapshot = await Promise.all([
    api('config'),
    api('registry'),
    api('projects'),
    api('sessions'),
    api('connections'),
  ]);
  if (ticket !== epoch || busy) return;
  const [settings, registry, paths, rows, connections] = snapshot;
  config = settings;
  el('pilot').hidden = !config.pilot;
  if (config.pilot) {
    el('pilot').onclick = showTrial;
    el('pilotClose').onclick = () => el('pilotDialog').close();
  }
  catalog = registry;
  setApiConnections(connections);
  folders = paths;
  const previous = localStorage.getItem('hub.folder.' + folders[0]);
  if (folders.includes(previous)) config.workspace = previous;
  indexSessions(rows);
  const resume = conversation(sessionStorage.getItem('navo.thread')).at(-1);
  // A reload with no resumed session starts on the overview shell. Let the
  // new-task draft loader reveal chat once it finds a draft or recovery
  // versions, unless the user has navigated away by then.
  const revealDraftOnOverview =
    !resume &&
    (typeof page === 'undefined' || page === 'overview') &&
    !selected &&
    !current;
  connection(true);
  await openSession(resume?.id || '', { background: true, revealDraftOnOverview });
}

async function refreshCurrentTurn(ticket) {
  const next = await api('sessions/' + selected);
  if (ticket !== epoch || busy) return;
  // A queued follow-up remains selected while an earlier answer streams.
  const previous =
    next.status === 'queued' && conversation(next.id).find((turn) => turn.status === 'running');
  const live = previous ? await api('sessions/' + previous.id) : null;
  if (ticket !== epoch || busy) return;
  current = next;
  liveParent = live;
  // Worker events arrive after the plan finishes; restore the running record's
  // team as soon as persisted events reveal it.
  if (!parallelTeamMode()) restoreParallelHistory(next);
  render();
  if (!active(next)) showFiles();
}

async function sync() {
  const ticket = epoch;
  try {
    if (!config) {
      await initializeWorkbench(ticket);
      return;
    }
    const [rows, connections] = await Promise.all([api('sessions'), api('connections')]);
    if (ticket !== epoch || busy) return;
    connection(true);
    setApiConnections(connections);
    indexSessions(rows);
    const latest = conversation(selected).at(-1);
    if (latest && latest.id !== selected) {
      await openSession(latest.id, { background: true });
      return;
    }
    sidebar();
    paint();
    if (selected && active(current)) await refreshCurrentTurn(ticket);
    else if (selected) render();
  } catch (e) {
    if (ticket === epoch) {
      connection(false);
      if (!config) warn(e);
    }
  } finally {
    setTimeout(sync, active(current) ? 400 : list.some(active) ? 900 : 2600);
  }
}

function sessionRequest(text) {
  if (!folders.includes(config.workspace)) throw Error(t('Re-add this project first'));
  if (parallelTeamMode()) {
    const issue = teamIssue();
    if (issue) throw Error(issue);
    const coding = typeof isParallelCodingActive === 'function' && isParallelCodingActive();
    const request = {
      task: text,
      references: references.map(({ id, part }) => ({ id, part })),
      project: config.workspace,
      delivery: null,
      profile_id: lead.value,
      parallel_ids: typeof parallelTeamWorkers === 'function' ? parallelTeamWorkers() : [],
      peer_review: false,
      reviewer_id: null,
      workflow_id: null,
      revision: catalog.revision,
      parent_id: current?.workspace === config.workspace ? selected : null,
    };
    if (coding) {
      // Parallel coding always runs a verified, isolated delivery. Its repair
      // limit reuses delivery.repairs (0-3, default 0) and automatic project
      // scope grants access to safe tracked files without a manual list.
      const suite = el('suite').value;
      if (!suite) throw Error(t('Select Verify to run parallel coding.'));
      const planProblem = typeof planIssue === 'function' ? planIssue() : '';
      if (planProblem) throw Error(planProblem);
      const limits = typeof readPlanLimits === 'function' ? readPlanLimits() : null;
      const repairs =
        typeof normalizeParallelRepairs === 'function'
          ? Number(normalizeParallelRepairs(el('repairs').value))
          : Number(el('repairs').value) || 0;
      request.delivery = { suite, repairs };
      request.project_scope = true;
      const verificationMode =
        typeof globalThis !== 'undefined' &&
        globalThis.Verification &&
        typeof globalThis.Verification.verificationModeForRequest === 'function'
          ? globalThis.Verification.verificationModeForRequest(suite) || ''
          : '';
      if (typeof sessionRequestExtras === 'function') {
        Object.assign(
          request,
          sessionRequestExtras({
            suite,
            checkOnly: false,
            isolate: true,
            limits,
            resumeCandidate: false,
            newBaseline: !!el('baselineReset')?.checked,
            verificationMode,
          }),
        );
      } else {
        request.isolate = true;
      }
      if (request.isolate !== true) request.isolate = true;
    }
    // Pin every API participant, including workers behind a local CLI lead.
    const involved = [lead.value, ...request.parallel_ids]
      .map((id) => profile(id))
      .filter((person) => person && isApiProfile(person));
    if (involved.length)
      request.connection_revisions =
        typeof parallelTeamConnectionRevisions === 'function'
          ? parallelTeamConnectionRevisions(involved, apiConnections)
          : connectionRevisionsFor(involved, apiConnections);
    return request;
  }
  if (!lead.value || (peer.checked && !reviewer.value))
    throw Error(t('Enable matching agents first'));
  const suite = el('suite').value;
  if (teamIssue()) throw Error(teamIssue());
  if (suite && config.tools?.[suite] === false)
    throw Error(t('Test runner not found. Install it on PATH and restart Navo.'));
  const planProblem = suite && typeof planIssue === 'function' ? planIssue() : '';
  if (planProblem) throw Error(planProblem);
  const limits = suite && typeof readPlanLimits === 'function' ? readPlanLimits() : null;
  const request = {
    task: text,
    references: references.map(({ id, part }) => ({ id, part })),
    project: config.workspace,
    delivery: suite ? { suite, repairs: Number(el('repairs').value) } : null,
    profile_id: lead.value,
    peer_review: peer.checked,
    reviewer_id: reviewer.value || null,
    workflow_id: flow.value || null,
    revision: catalog.revision,
    parent_id: current?.workspace === config.workspace ? selected : null,
  };
  if (suite) {
    const handoff =
      typeof pendingHandoff !== 'undefined' &&
      pendingHandoff &&
      pendingHandoff.parentId === request.parent_id;
    Object.assign(
      request,
      sessionRequestExtras({
        suite,
        checkOnly: false,
        isolate: el('isolate')?.checked !== false,
        limits,
        resumeCandidate: !!handoff,
        newBaseline: !!el('baselineReset')?.checked,
        verificationMode:
          typeof globalThis !== 'undefined' &&
          globalThis.Verification &&
          typeof globalThis.Verification.verificationModeForRequest === 'function'
            ? globalThis.Verification.verificationModeForRequest(suite) || ''
            : '',
      }),
    );
  }
  const leadProfile = profile(lead.value);
  const reviewerProfile = peer.checked ? profile(reviewer.value) : null;
  Object.assign(
    request,
    apiSessionExtras({
      leadProfile,
      reviewerProfile,
      connections: apiConnections,
      suite,
      checkOnly: false,
      apiFiles: typeof apiFilesPayloadCurrent === 'function' ? apiFilesPayloadCurrent() : [],
    }),
  );
  return request;
}

function submit() {
  return submitRun();
}

function showSteerNotice(id, status, data = {}, baseline = null) {
  // A stale request must never publish its state over the visible run.
  if (current?.id !== id) return;
  steerNoticeState = { id, status, data, baseline };
  const box = el('steerNotice');
  if (!box) return;
  box.hidden = false;
  box.className = 'steerNotice ' + status;
  box.textContent =
    typeof steerStatusText === 'function'
      ? steerStatusText(status, data)
      : status === 'sending'
        ? t('Sending to Navo…')
        : status === 'delivered'
          ? t('Delivered to the running turn')
          : status === 'rejected'
            ? t('Rejected by the Codex runner')
            : status === 'unknown'
              ? t('Delivery unknown · the runner did not confirm')
              : t('Accepted by Navo · waiting for runner confirmation');
}

async function steerRun(record, text) {
  const ticket = ++epoch;
  const runId = record.id;
  // Remember the submitted draft and how many events were already visible so
  // a late response only clears this exact draft and ignores older outcomes.
  const sent = beginDraftSend();
  const baseline = Array.isArray(record.events) ? record.events.length : 0;
  busy = true;
  render();
  allowDraftEditingWhileSending();
  // The host has not acknowledged the POST yet; wait for its response or a
  // persisted steer event before reporting acceptance or runner confirmation.
  showSteerNotice(runId, 'sending', {}, baseline);
  try {
    const result = await api('sessions/' + runId + '/steer', { text });
    const status = result && typeof result.status === 'string' ? result.status : 'unknown';
    // Navigation or another epoch makes this response stale for the composer,
    // but a confirmed delivery still clears only its submitted stored version.
    if (ticket !== epoch || current?.id !== runId) {
      if (status === 'delivered' && sent.meta) finishDraftSend(sent, { sameDraft: false });
      return;
    }
    const sameDraft = draftMatchesSendSnapshot(sent);
    if (status === 'delivered') {
      if (sameDraft) clearComposerAfterSteer();
      finishDraftSend(sent, { sameDraft });
      warn(t('Codex confirmed delivery to the running turn.'));
    } else if (status === 'unknown') {
      // Delivery is not confirmed: keep the draft and ask the user to check.
      noteDraftSendUnconfirmed();
      warn(t('Navo could not confirm whether the running turn received the instruction.'));
    }
    showSteerNotice(runId, status, result || {});
  } catch (e) {
    // Ignore failures that arrived after the user navigated away.
    if (ticket === epoch && current?.id === runId) {
      showSteerNotice(runId, 'rejected', { error: e.message });
      noteDraftSendUnconfirmed();
      warn(e);
    }
  } finally {
    busy = false;
    render();
  }
}

async function submitRun(checkSuite = null, parent = null, options = {}) {
  if (busy || !config) return;
  // A restored draft with unavailable members or references requires explicit
  // confirmation even when a keyboard shortcut bypasses the disabled button.
  if (!checkSuite && draftConfirmationPending()) return;
  const text = checkSuite ? runners[checkSuite] : task.value.trim();
  if (!text) {
    task.focus();
    return;
  }
  if (!checkSuite && active(current)) {
    if (current.steerable === true) {
      await steerRun(current, text);
      return;
    }
    warn(t('This run cannot accept mid-turn instructions'));
    task.focus();
    return;
  }
  const ticket = ++epoch;
  busy = true;
  render();
  allowDraftEditingWhileSending();
  let submittedRequest = null;
  let preservedLimits = null;
  let draftSendSnapshot = null;
  let draftSendAttempted = false;
  let sameDraft = false;
  try {
    let request;
    if (checkSuite) {
      request = {
        task: text,
        project: config.workspace,
        parent_id: parent,
        delivery: { suite: checkSuite, repairs: 0, check_only: true },
        peer_review: false,
      };
      if (options.newBaseline) request.new_baseline = true;
      // Local checks are ordinary full-suite runs too. Ask for explicit
      // confirmation without blocking headless hosts that have no confirm UI.
      const fullSuiteModel =
        typeof fullSuiteConfirmationModel === 'function'
          ? fullSuiteConfirmationModel(checkSuite)
          : null;
      if (fullSuiteModel) {
        const fullSuiteText = format(t(fullSuiteModel.key), {
          ...fullSuiteModel.values,
          scope: t(fullSuiteModel.values.scope),
        });
        if (typeof confirm === 'function' && !confirm(fullSuiteText)) return;
        request.full_suite_confirmed = true;
      }
    } else {
      // Capture page, project, conversation, exact text and revision before
      // any await so edits made during preflight or response wait are kept.
      draftSendSnapshot = beginDraftSend();
      const suite = el('suite').value;
      if (suite && typeof ensurePreflight === 'function') await ensurePreflight();
      request = sessionRequest(text);
      const fullSuiteModel =
        typeof needsFullSuiteConfirmation === 'function' &&
        needsFullSuiteConfirmation(request) &&
        typeof fullSuiteConfirmationModel === 'function'
          ? fullSuiteConfirmationModel(request.delivery?.suite)
          : null;
      const fullSuiteConfirmation = fullSuiteModel
        ? format(t(fullSuiteModel.key), {
            ...fullSuiteModel.values,
            scope: t(fullSuiteModel.values.scope),
          })
        : '';
      let handoffConfirmation = '';
      if (request.resume_candidate && pendingHandoff) {
        const target = profile(lead.value) || profile(pendingHandoff.targetId);
        const targetKey = profileProviderKey(target);
        const handoff = {
          ...pendingHandoff,
          targetId: target?.id || pendingHandoff.targetId,
          targetName: target?.name || pendingHandoff.targetName,
          targetEngine: targetKey,
          switchesProvider: !!(
            targetKey &&
            pendingHandoff.previousEngine &&
            targetKey !== pendingHandoff.previousEngine
          ),
        };
        const name = target?.name || pendingHandoff.targetName || agent(lead.value);
        handoffConfirmation = format(t(handoffConfirmKey(handoff)), { name });
      }
      const filesConfirmation =
        Array.isArray(request.api_files) &&
        request.api_files.length &&
        typeof apiFilesSendConfirmation === 'function'
          ? apiFilesSendConfirmation()
          : '';
      const leadProfile = profile(lead.value);
      const reviewerProfile = peer.checked ? profile(reviewer.value) : null;
      const parallelRequest =
        Array.isArray(request.parallel_ids) && request.parallel_ids.length > 0;
      const parallelCodingRequest =
        parallelRequest && typeof isParallelCodingActive === 'function' && isParallelCodingActive();
      const consent = parallelRequest
        ? typeof parallelTeamConsentModel === 'function'
          ? parallelTeamConsentModel({
              leadProfile,
              workerProfiles: request.parallel_ids.map((id) => profile(id)).filter(Boolean),
              connections: apiConnections,
              coding: parallelCodingRequest,
              repairs:
                parallelCodingRequest && request.delivery
                  ? request.delivery.repairs
                  : 0,
            })
          : { required: false, entries: [] }
        : typeof apiConsentModel === 'function'
          ? apiConsentModel({
              request,
              leadProfile,
              reviewerProfile,
              connections: apiConnections,
              handoff: request.resume_candidate ? pendingHandoff : null,
            })
          : { required: false };
      if (consent.required) {
        // Combine privacy, handoff and approved-file confirmations into one
        // dialog so the user is not asked three times for the same submission.
        const parts = [consent.entries.map((entry) => format(entry.key, entry.values)).join('\n')];
        if (handoffConfirmation) parts.push(handoffConfirmation);
        if (filesConfirmation) parts.push(filesConfirmation);
        if (fullSuiteConfirmation) parts.push(fullSuiteConfirmation);
        if (!confirm(parts.join('\n\n'))) return;
      } else {
        if (handoffConfirmation && !confirm(handoffConfirmation)) return;
        if (filesConfirmation && !confirm(filesConfirmation)) return;
        if (fullSuiteConfirmation && typeof confirm === 'function' && !confirm(fullSuiteConfirmation))
          return;
      }
      // The flag is only sent after the explicit ordinary full-suite prompt
      // above was accepted (or in a headless host without a confirm UI).
      if (fullSuiteModel) request.full_suite_confirmed = true;
    }
    submittedRequest = request;
    if (!checkSuite && typeof planLimitValues === 'function') preservedLimits = planLimitValues();
    draftSendAttempted = true;
    const record = await api('sessions', request);
    if (!checkSuite) {
      if (Array.isArray(request.parallel_ids))
        rememberParallelSubmission(
          record.id,
          request.parallel_ids,
          typeof isParallelCodingActive === 'function' && isParallelCodingActive(),
          request.delivery?.repairs ?? 0,
        );
      sameDraft = draftMatchesSendSnapshot(draftSendSnapshot);
      if (sameDraft) clearComposerAfterSubmit();
      finishDraftSend(draftSendSnapshot, { sameDraft });
    }
    // A second window may have appended a turn since our last poll.
    if (record.parent_id && record.parent_id !== request.parent_id) {
      try {
        indexSessions(await api('sessions'));
      } catch (e) {
        warn(e);
      }
    }
    if (!threadIndex.byTurn.has(record.id)) indexSessions([record, ...allSessions]);
    // Follow the new turn only while the request is still current and, for a
    // draft submission, the composer still matches the submitted snapshot.
    // A late response must not navigate away from a fresh draft or a newer
    // selection made while the request was in flight.
    const followSubmitted = ticket === epoch && (checkSuite || sameDraft);
    if (followSubmitted) {
      await openSession(record.id, { record });
      if (!checkSuite && budgetHasValues(preservedLimits)) {
        // Opening the new turn resets composer defaults; keep the user's shared
        // budget so a follow-up cannot silently run without its limits.
        if (typeof applyPlanLimits === 'function') applyPlanLimits(preservedLimits);
        if (typeof validatePlanLimits === 'function') validatePlanLimits();
        if (typeof preferences === 'function') preferences();
      }
    }
  } catch (e) {
    if (
      !checkSuite &&
      Array.isArray(submittedRequest?.api_files) &&
      submittedRequest.api_files.length &&
      typeof invalidateApiPreview === 'function'
    ) {
      invalidateApiPreview(
        'Files or connection changed. Preview the payload again before sending.',
      );
    }
    if (
      isApiProfile(profile(lead.value)) &&
      /connection|revision|configuration/i.test(String(e.message || ''))
    ) {
      try {
        await fetchConnections();
        refreshConnectionViews();
      } catch {
        // Keep the original submission error visible.
      }
    }
    if (!checkSuite && draftSendAttempted && draftSendSnapshot) {
      // Failure or unknown outcome keeps the draft in the editor and in local
      // storage; never resend automatically.
      if (
        typeof commitEditorDraft === 'function' &&
        draftMatchesSendSnapshot(draftSendSnapshot)
      )
        commitEditorDraft({ immediate: true });
      noteDraftSendUnconfirmed();
    }
    warn(e);
  } finally {
    busy = false;
    render();
  }
}

el('query').oninput = sidebar;
el('new').onclick = () => {
  if (config && !busy) {
    el('query').value = '';
    if (!selected && page === 'chat') {
      // Already composing a new task: keep the unsent draft instead of
      // clearing the composer and deleting its saved version.
      task.focus();
      return;
    }
    openSession('');
  }
};
el('stop').onclick = async () => {
  if (busy || !active(current)) return;
  const turn = conversation(selected).find(active) || current;
  ++epoch;
  busy = true;
  render();
  try {
    await api('sessions/' + turn.id + '/cancel', {});
  } catch (e) {
    warn(e);
  } finally {
    busy = false;
    render();
  }
};
el('send').onclick = submit;
task.onkeydown = (e) => {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && e.keyCode !== 229) {
    e.preventDefault();
    submit();
  }
};
document.onkeydown = (e) => {
  if (
    !document.querySelector('dialog[open]') &&
    (e.ctrlKey || e.metaKey) &&
    e.key.toLowerCase() === 'k'
  ) {
    e.preventDefault();
    el('new').click();
  }
  if (e.key === 'Escape' && !document.querySelector('dialog[open]')) {
    el('close').click();
    if (innerWidth <= 800) document.body.classList.remove('fold');
  }
};

el('lang').onclick = () => {
  const position = log.scrollTop;
  const followLatest = log.scrollHeight - position - log.clientHeight < 80;
  en = !en;
  localStorage.setItem('navo.locale', en ? 'en' : 'zh-CN');
  el('toast').hidden = true;
  translate();
  if (config) activateProject(config.workspace);
  showFiles();
  if (page === 'chat') log.scrollTop = followLatest ? log.scrollHeight : position;
};
el('quit').onclick = async () => {
  if (confirm(t('Stop the local service?'))) {
    try {
      await api('shutdown', {});
      connection(false);
      window.close();
    } catch (e) {
      warn(e);
    }
  }
};
if (typeof initDraftIntegration === 'function') initDraftIntegration();
