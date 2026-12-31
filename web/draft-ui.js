// Draft UI, local persistence integration and recovery helpers for the
// workbench (P0-03). These functions share the classic workbench scope with
// app.js: state and send-snapshot protection stay in app.js while the UI,
// controller wiring, restore validation and recovery flow live here.

function draftMemoryKey() {
  return draftKey();
}

function draftScopeId() {
  const root = typeof conversation === 'function' ? conversation(selected)[0]?.id : '';
  return root || selected || 'new';
}

// Storage key parts: schema version, stable service instance, active project,
// conversation root (or "new") and this page's writer id.
function draftStorageMeta() {
  if (!draftsAvailable() || !config) return null;
  const project = typeof config.workspace === 'string' ? config.workspace : '';
  if (!project) return null;
  if (!draftInstanceId) {
    draftInstanceId = NavoDrafts.resolveInstanceId(
      config,
      typeof localStorage !== 'undefined' ? localStorage : null,
    );
  }
  if (!draftInstanceId) return null;
  if (!draftWriterId) {
    draftWriterId = NavoDrafts.resolveWriterId(
      typeof sessionStorage !== 'undefined' ? sessionStorage : null,
    );
  }
  if (!draftWriterId) return null;
  const scope = draftScopeId();
  const targetKey = NavoDrafts.targetKey({
    schemaVersion: NavoDrafts.SCHEMA_VERSION,
    instanceId: draftInstanceId,
    project,
    scope,
  });
  return {
    schemaVersion: NavoDrafts.SCHEMA_VERSION,
    instanceId: draftInstanceId,
    project,
    scope,
    targetKey,
    writerId: draftWriterId,
  };
}

function currentDraftMeta() {
  return draftsAvailable() && config ? draftStorageMeta() : null;
}

function captureDraftSnapshot() {
  const parallel = parallelTeamMode();
  const coding = parallel && typeof isParallelCodingActive === 'function' && isParallelCodingActive();
  const mode = parallel
    ? coding
      ? 'parallel-coding'
      : 'parallel'
    : flow.value
      ? 'workflow'
      : peer.checked
        ? 'team'
        : 'single';
  let selectionStart = 0;
  let selectionEnd = 0;
  let selectionDirection = 'none';
  let scrollTop = 0;
  if (typeof task.selectionStart === 'number' && Number.isFinite(task.selectionStart))
    selectionStart = task.selectionStart;
  if (typeof task.selectionEnd === 'number' && Number.isFinite(task.selectionEnd))
    selectionEnd = Math.max(selectionStart, task.selectionEnd);
  else selectionEnd = selectionStart;
  if (task.selectionDirection === 'forward' || task.selectionDirection === 'backward')
    selectionDirection = task.selectionDirection;
  if (typeof task.scrollTop === 'number' && Number.isFinite(task.scrollTop))
    scrollTop = task.scrollTop;
  const snapshot = {
    text: typeof task.value === 'string' ? task.value : '',
    selectionStart,
    selectionEnd,
    selectionDirection,
    scrollTop,
    mode,
    lead: lead.value || '',
    review: !!peer.checked,
    reviewer: reviewer.value || '',
    workflow: flow.value || '',
    suite: el('suite')?.value || '',
    repairs: el('repairs')?.value ?? '',
    isolate: el('isolate')?.checked !== false,
    baselineReset: !!el('baselineReset')?.checked,
    limits: typeof planLimitValues === 'function' ? planLimitValues() : null,
    parallel,
    parallelCoding: coding,
    parallelWorkers: typeof parallelTeamWorkers === 'function' ? parallelTeamWorkers() : [],
    references: references.map((ref) => ({
      id: ref.id,
      part: ref.part,
      title: ref.title,
      engine: ref.engine,
    })),
  };
  if (typeof isPlanReviewEnabled === 'function') snapshot.reviewPlan = !!isPlanReviewEnabled();
  return snapshot;
}

function memoryDraftFromSnapshot(snapshot) {
  const draft = {
    text: snapshot.text,
    references: (snapshot.references || []).map((ref) => ({ ...ref })),
    lead: snapshot.lead,
    review: snapshot.review,
    reviewer: snapshot.reviewer,
    workflow: snapshot.workflow,
    suite: snapshot.suite,
    repairs: snapshot.repairs,
    isolate: snapshot.isolate !== false,
    limits: snapshot.limits || null,
    baselineReset: snapshot.baselineReset === true,
    // Handoff snapshots and approved files are never restored as authority.
    handoff: null,
    apiFiles: null,
    parallel: snapshot.parallel === true,
    parallelCoding: snapshot.parallelCoding === true,
    parallelWorkers: Array.isArray(snapshot.parallelWorkers)
      ? snapshot.parallelWorkers.slice()
      : [],
  };
  if (typeof snapshot.reviewPlan === 'boolean') draft.reviewPlan = snapshot.reviewPlan;
  return draft;
}

function draftSnapshotRecord(snapshot, meta, revision) {
  return {
    ...snapshot,
    schemaVersion: meta.schemaVersion,
    instanceId: meta.instanceId,
    project: meta.project,
    scope: meta.scope,
    writerId: meta.writerId,
    targetKey: meta.targetKey,
    revision,
    updatedAt: Date.now(),
  };
}
// --- Draft UI (created dynamically; index.html stays unchanged) -----------

function draftElement(id) {
  return typeof el === 'function' ? el(id) : null;
}

function ensureDraftUi() {
  if (!draftsAvailable()) return null;
  if (draftUiReady) return draftElement('draftPanel');
  const composer = draftElement('composer');
  if (!composer || typeof node !== 'function') return null;
  draftUiReady = true;
  draftDisclosed = draftsAvailable()
    ? NavoDrafts.disclosureSeen(typeof localStorage !== 'undefined' ? localStorage : null)
    : false;
  const panel = node('div', '', 'draftPanel', null);
  panel.id = 'draftPanel';
  panel.hidden = true;
  const anchor = draftElement('references');
  if (anchor && anchor.parentNode === composer && typeof composer.insertBefore === 'function')
    composer.insertBefore(panel, anchor);
  else if (typeof composer.insertBefore === 'function' && composer.firstChild)
    composer.insertBefore(panel, composer.firstChild);
  else if (typeof composer.appendChild === 'function') composer.appendChild(panel);
  else composer.append?.(panel);

  const row = node('div', '', 'draftRow', panel);
  const status = node('span', '', 'draftStatus', row);
  status.id = 'draftStatus';
  status.setAttribute?.('role', 'status');
  status.setAttribute?.('aria-live', 'polite');
  const retry = node('button', t('Retry save'), 'draftLink', row);
  retry.id = 'draftRetry';
  retry.type = 'button';
  retry.hidden = true;
  const showVersions = node('button', t('Saved drafts'), 'draftLink', row);
  showVersions.id = 'draftShowVersions';
  showVersions.type = 'button';
  showVersions.hidden = true;
  const clear = node('button', t('Clear local drafts'), 'draftLink draftDanger', row);
  clear.id = 'draftClear';
  clear.type = 'button';
  const toggleLabel = node('label', '', 'draftToggle', row);
  const toggle = node('input', '', '', toggleLabel);
  toggle.id = 'draftSaveToggle';
  toggle.type = 'checkbox';
  const toggleText = node('span', t('Save drafts on this device'), '', toggleLabel);

  const disclosure = node('div', '', 'draftDisclosure', panel);
  disclosure.id = 'draftDisclosure';
  disclosure.hidden = true;
  const disclosureText = node(
    'span',
    t(
      'Drafts are saved in this browser profile for this local Navo instance. They can include message text and selected team settings, but not approved files, handoffs or connection keys. Turn off local saving or use Clear local drafts to remove them from this device.',
    ),
    'draftDisclosureText',
    disclosure,
  );
  const disclosureOk = node('button', t('Got it'), 'draftLink', disclosure);
  disclosureOk.id = 'draftDisclosureOk';
  disclosureOk.type = 'button';

  const recovery = node('div', '', 'draftRecovery', panel);
  recovery.id = 'draftRecovery';
  recovery.hidden = true;

  const notice = node('div', '', 'draftNotice', panel);
  notice.id = 'draftNotice';
  notice.hidden = true;
  notice.setAttribute?.('role', 'alert');
  const noticeText = node('span', '', 'draftNoticeText', notice);
  noticeText.id = 'draftNoticeText';
  const confirmBtn = node('button', t('Confirm and continue'), 'draftLink', notice);
  confirmBtn.id = 'draftConfirm';
  confirmBtn.type = 'button';
  confirmBtn.hidden = true;

  retry.onclick = () => {
    const meta = currentDraftMeta();
    if (!meta) return;
    commitEditorDraft({ immediate: true, force: true });
    if (draftController) draftController.retry();
    renderDraftUi();
  };
  clear.onclick = clearLocalDrafts;
  toggle.onchange = () => {
    const enabled = !!toggle.checked;
    draftDisclosed = true;
    if (draftsAvailable()) {
      NavoDrafts.writeLocalSaveEnabled(
        typeof localStorage !== 'undefined' ? localStorage : null,
        enabled,
      );
      NavoDrafts.markDisclosureSeen(typeof localStorage !== 'undefined' ? localStorage : null);
    }
    if (draftController) draftController.setEnabled(enabled);
    const meta = currentDraftMeta();
    if (meta) {
      draftRecoveryVisible = false;
      if (enabled) {
        const snapshot = captureDraftSnapshot();
        if (snapshot.text || snapshot.references.length)
          commitEditorDraft({ immediate: true, force: true });
        else loadLocalDraftsForTarget(draftLastNext);
      } else {
        draftStatusByTarget.set(meta.targetKey, { status: 'disabled' });
      }
    }
    renderDraftUi();
  };
  disclosureOk.onclick = () => {
    draftDisclosed = true;
    if (draftsAvailable())
      NavoDrafts.markDisclosureSeen(typeof localStorage !== 'undefined' ? localStorage : null);
    renderDraftUi();
  };
  showVersions.onclick = () => {
    draftRecoveryVisible = true;
    renderDraftUi();
  };
  confirmBtn.onclick = () => {
    const meta = currentDraftMeta();
    if (meta) draftNeedsConfirm.delete(meta.targetKey);
    if (meta) draftNoticesByTarget.delete(meta.targetKey);
    if (meta && (task.value || references.length))
      commitEditorDraft({ immediate: true, force: true });
    preferences();
    renderDraftUi();
  };
  void toggleText;
  return panel;
}

function draftStatusTextFor(meta, enabled) {
  if (!draftsAvailable()) return '';
  if (!enabled) return t('Local saving is off — drafts are kept in memory only');
  if (!meta) return '';
  const state = draftStatusByTarget.get(meta.targetKey);
  if (!state) return '';
  if (state.status === 'saving') return t('Saving draft…');
  if (state.status === 'saved') return t('Saved on this device');
  if (state.status === 'cleared') return t('Local drafts cleared');
  if (state.status === 'error') {
    if (state.operation === 'delete') return t('Could not clear the saved draft on this device');
    if (state.operation === 'load') return t('Could not read local drafts on this device');
    return t('Draft not saved on this device');
  }
  return '';
}

function draftSettingsSummary(record) {
  const parts = [];
  const modeLabels = {
    single: t('Single agent'),
    team: t('Agent team'),
    parallel: t('Parallel team'),
    'parallel-coding': t('Parallel coding'),
    workflow: t('Workflow'),
  };
  if (record.mode && modeLabels[record.mode]) parts.push(modeLabels[record.mode]);
  const personName = (id) => {
    const person = typeof profile === 'function' ? profile(id) : null;
    return person?.name || id || '';
  };
  if (record.lead) parts.push(t('Lead') + ': ' + personName(record.lead));
  if (record.review && record.reviewer)
    parts.push(t('Reviewer') + ': ' + personName(record.reviewer));
  if (record.parallel && record.parallelWorkers?.length)
    parts.push(
      t('Workers') + ': ' + record.parallelWorkers.map(personName).filter(Boolean).join(', '),
    );
  if (record.workflow) parts.push(t('Workflow') + ': ' + record.workflow);
  if (record.suite) parts.push(t('Verify') + ': ' + record.suite);
  if (record.reviewPlan === true) parts.push(t('Review plan first'));
  return parts.join(' · ');
}

function renderDraftRecovery() {
  const box = draftElement('draftRecovery');
  if (!box) return;
  const meta = currentDraftMeta();
  const versions = meta ? draftRecoveryByTarget.get(meta.targetKey) || [] : [];
  const enabled = draftController ? draftController.isEnabled() : true;
  box.replaceChildren?.();
  if (!draftRecoveryVisible || !enabled || !versions.length) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  node('div', t('Saved drafts found on this device'), 'draftRecoveryTitle', box);
  node(
    'div',
    t('Choose a version to restore. Nothing is sent or authorized automatically.'),
    'draftRecoveryHint',
    box,
  );
  versions.forEach((entry, index) => {
    const record = entry.record;
    const card = node('div', '', 'draftVersion', box);
    const head = node('div', '', 'draftVersionHead', card);
    node('strong', format('Saved draft {n}', { n: index + 1 }), '', head);
    const updated = record.updatedAt ? new Date(record.updatedAt) : null;
    if (updated && typeof updated.toLocaleString === 'function')
      node('span', updated.toLocaleString(), 'draftVersionTime', head);
    const preview = node('pre', record.text || t('(empty)'), 'draftVersionPreview', card);
    preview.setAttribute?.('dir', 'auto');
    const summary = draftSettingsSummary(record);
    if (summary) node('div', summary, 'draftVersionMeta', card);
    const actions = node('div', '', 'draftVersionActions', card);
    const restore = node('button', t('Restore this draft'), 'draftPrimary', actions);
    restore.type = 'button';
    restore.onclick = () => chooseDraftVersion(record);
  });
  const footer = node('div', '', 'draftRecoveryFoot', box);
  const dismiss = node('button', t('Dismiss'), 'draftLink', footer);
  dismiss.type = 'button';
  dismiss.onclick = () => {
    draftRecoveryVisible = false;
    renderDraftUi();
  };
}

function renderDraftUi() {
  const panel = ensureDraftUi();
  if (!panel) return;
  const available = draftsAvailable();
  const meta = currentDraftMeta();
  const enabled = draftController
    ? draftController.isEnabled()
    : available
      ? NavoDrafts.readLocalSaveEnabled(typeof localStorage !== 'undefined' ? localStorage : null)
      : true;
  panel.hidden = !available;
  if (!available) return;
  const toggle = draftElement('draftSaveToggle');
  if (toggle) toggle.checked = enabled;
  const disclosure = draftElement('draftDisclosure');
  if (disclosure) disclosure.hidden = draftDisclosed;
  const status = draftElement('draftStatus');
  const statusText = draftStatusTextFor(meta, enabled);
  if (status) {
    status.textContent = statusText;
    status.hidden = !statusText;
    const state = meta ? draftStatusByTarget.get(meta.targetKey) : null;
    const statusState = state?.status || (enabled ? '' : 'disabled');
    if (status.dataset) status.dataset.state = statusState;
    else status.setAttribute?.('data-state', statusState);
  }
  const retry = draftElement('draftRetry');
  const state = meta ? draftStatusByTarget.get(meta.targetKey) : null;
  if (retry)
    retry.hidden = !(enabled && state?.status === 'error' && state.operation !== 'load');
  const showVersions = draftElement('draftShowVersions');
  const versions = meta ? draftRecoveryByTarget.get(meta.targetKey) || [] : [];
  if (showVersions)
    showVersions.hidden = !(enabled && versions.length && !draftRecoveryVisible);
  const notice = draftElement('draftNotice');
  const noticeData = meta ? draftNoticesByTarget.get(meta.targetKey) : null;
  if (notice) {
    notice.hidden = !noticeData;
    const noticeText = draftElement('draftNoticeText');
    if (noticeText) noticeText.textContent = noticeData?.text || '';
    const confirmBtn = draftElement('draftConfirm');
    if (confirmBtn) confirmBtn.hidden = !noticeData?.confirm;
  }
  renderDraftRecovery();
}

function showDraftNotice(text, { confirm = false } = {}) {
  const meta = currentDraftMeta();
  if (meta) draftNoticesByTarget.set(meta.targetKey, { text, confirm });
  renderDraftUi();
}

function updateDraftStatusFromStore(event) {
  if (!event) return;
  if (event.status === 'cleared' && !event.targetKey) {
    renderDraftUi();
    return;
  }
  const target = event.targetKey || event.record?.targetKey || '';
  if (!target) return;
  if (event.status === 'error') {
    draftStatusByTarget.set(target, {
      status: 'error',
      error: event.error,
      operation: event.operation || 'save',
    });
  } else if (event.status === 'saving') {
    draftStatusByTarget.set(target, { status: 'saving', revision: event.revision });
  } else if (event.status === 'saved') {
    draftStatusByTarget.set(target, { status: 'saved', revision: event.revision });
  } else if (event.status === 'disabled') {
    draftStatusByTarget.set(target, { status: 'disabled' });
  } else if (event.status === 'deleted') {
    // Deleting a submitted version clears the saved marker for that target.
    const current = draftStatusByTarget.get(target);
    if (current && (current.status === 'saved' || event.reason === 'empty'))
      draftStatusByTarget.set(target, { status: event.reason === 'empty' ? 'cleared' : 'idle' });
  }
  if (currentDraftMeta()?.targetKey === target) renderDraftUi();
}

function ensureDraftController() {
  if (draftController) return draftController;
  if (!draftsAvailable() || !config) return null;
  const meta = draftStorageMeta();
  if (!meta) return null;
  const idb = typeof indexedDB !== 'undefined' ? indexedDB : null;
  const backend = NavoDrafts.createIndexedDbBackend({ indexedDB: idb });
  draftController = NavoDrafts.createDraftController({
    backend,
    instanceId: meta.instanceId,
    writerId: meta.writerId,
    debounceMs: NavoDrafts.DEFAULT_DEBOUNCE_MS,
    onStatus: updateDraftStatusFromStore,
  });
  draftController.setEnabled(
    NavoDrafts.readLocalSaveEnabled(typeof localStorage !== 'undefined' ? localStorage : null),
  );
  ensureDraftUi();
  return draftController;
}

// --- Dual-write of editor state to memory and durable storage -------------

function commitEditorDraft({ immediate = false, force = false } = {}) {
  if (draftRestoring || !config) return null;
  const meta = currentDraftMeta();
  if (!meta) return null;
  const snapshot = captureDraftSnapshot();
  const contentSig = NavoDrafts.draftContentSignature(snapshot);
  const fullSig = NavoDrafts.draftFullSignature(snapshot);
  const empty = !snapshot.text && !(snapshot.references && snapshot.references.length);
  const lastContent = draftLastContent.get(meta.targetKey);
  if (empty && lastContent === undefined && !force) return null;
  const lastFull = draftLastFull.get(meta.targetKey);
  const lastScheduled = draftLastScheduled.get(meta.targetKey);
  let revision = draftTargetRevisions.get(meta.targetKey) || 0;
  const contentChanged = force || lastContent === undefined || contentSig !== lastContent;
  if (contentChanged) {
    revision += 1;
    draftTargetRevisions.set(meta.targetKey, revision);
    draftLastContent.set(meta.targetKey, contentSig);
  }
  draftLastFull.set(meta.targetKey, fullSig);
  const memKey = draftMemoryKey();
  if (!empty) drafts.set(memKey, memoryDraftFromSnapshot(snapshot));
  else drafts.delete(memKey);
  const controller = ensureDraftController();
  if (!controller) return null;
  const targetState = draftStatusByTarget.get(meta.targetKey);
  if (!controller.isEnabled()) {
    draftStatusByTarget.set(meta.targetKey, { status: 'disabled' });
    renderDraftUi();
    return null;
  }
  if (!force && fullSig === lastScheduled) {
    if (immediate) return controller.flush();
    return null;
  }
  draftLastScheduled.set(meta.targetKey, fullSig);
  if (empty) {
    draftStatusByTarget.set(meta.targetKey, { status: 'cleared' });
    const result = controller.deleteVersion({
      targetKey: meta.targetKey,
      writerId: meta.writerId,
      revision,
      reason: 'empty',
    });
    renderDraftUi();
    return result;
  }
  // Keep the saved marker only after the transaction completes; a new edit
  // immediately moves the target into "saving".
  if (targetState?.status === 'saved') draftStatusByTarget.delete(meta.targetKey);
  const record = draftSnapshotRecord(snapshot, meta, revision);
  const result = controller.schedule(record, { immediate, delay: immediate ? 0 : undefined });
  renderDraftUi();
  return result;
}
// --- Recovery validation and application ---------------------------------

function preparePersistedDraftForRestore(record) {
  const warnings = [];
  const draft = {
    text: record.text || '',
    references: [],
    lead: record.lead || '',
    review: record.review === true,
    reviewer: record.reviewer || '',
    workflow: record.workflow || '',
    suite: record.suite || '',
    repairs: record.repairs ?? '',
    isolate: record.isolate !== false,
    // Baseline reset is execution authority and is never restored from storage.
    baselineReset: false,
    limits: record.limits || null,
    parallel: record.parallel === true,
    parallelCoding: record.parallelCoding === true,
    parallelWorkers: Array.isArray(record.parallelWorkers) ? record.parallelWorkers.slice() : [],
    mode: record.mode || '',
  };
  if (typeof record.reviewPlan === 'boolean') draft.reviewPlan = record.reviewPlan;
  // Reference bodies and identifiers are never persisted. A saved record only
  // remembers that the draft had references; the user must select them again
  // (or explicitly confirm the restored draft) before sending.
  if (
    record.hadReferences === true ||
    (Array.isArray(record.references) && record.references.length > 0)
  ) {
    warnings.push(t('Some saved references are unavailable. Check them before sending.'));
  }
  let missingLead = false;
  if (draft.lead && !profile(draft.lead)?.enabled) {
    missingLead = true;
    warnings.push(t('The saved lead agent is unavailable. Choose a valid team before sending.'));
  }
  if (draft.review && (!draft.reviewer || !profile(draft.reviewer)?.enabled)) {
    draft.review = false;
    warnings.push(t('The saved reviewer is unavailable. Choose a reviewer before sending.'));
  }
  if (
    draft.workflow &&
    !(
      typeof catalog !== 'undefined' &&
      catalog.workflows?.some(
        (f) => f.id === draft.workflow && (typeof usable !== 'function' || usable(f)),
      )
    )
  ) {
    draft.workflow = '';
    warnings.push(t('The saved workflow is unavailable. Choose a mode before sending.'));
  }
  const workers = draft.parallelWorkers;
  const validWorkers = workers.filter(
    (id) => typeof id === 'string' && id && id !== draft.lead && profile(id)?.enabled,
  );
  if (validWorkers.length !== workers.length) {
    draft.parallelWorkers = validWorkers;
    warnings.push(
      t('Some saved team members are unavailable. Check the team before sending.'),
    );
  }
  if (draft.suite && config?.tools?.[draft.suite] === false) {
    draft.suite = '';
    warnings.push(t('The saved test runner is unavailable. Choose Verify options before sending.'));
  }
  return { draft, warnings: [...new Set(warnings)], missingLead };
}

function applyDraftSelection(record) {
  if (typeof task.setSelectionRange === 'function') {
    const length = (task.value || '').length;
    const start = Math.min(Math.max(0, Number(record.selectionStart) || 0), length);
    const end = Math.min(Math.max(start, Number(record.selectionEnd) || start), length);
    try {
      task.setSelectionRange(start, end, record.selectionDirection || 'none');
    } catch {
      // Some test doubles or older engines do not support the full signature.
    }
  }
  task.scrollTop = Number(record.scrollTop) > 0 ? Number(record.scrollTop) : 0;
}

// Refresh the existing composer layout and kitten gaze without triggering a
// send or a project file read.
function refreshComposerAfterDraftRestore() {
  if (typeof renderReferences === 'function') renderReferences();
  const suite = el('suite')?.value || '';
  if (el('budget')) el('budget').hidden = !suite;
  if (el('checkNotice')) {
    el('checkNotice').hidden = !suite;
    if (suite) {
      const project = config?.workspace ? shortName(config.workspace) + ' · ' : '';
      const runner = typeof runners !== 'undefined' && runners[suite] ? runners[suite] + ' · ' : '';
      el('checkNotice').textContent =
        project +
        runner +
        t('Trusted projects only. Changed test files trigger a separate run with the originals.');
    } else {
      el('checkNotice').textContent = '';
    }
  }
  if (typeof updateOrdinaryWarning === 'function') updateOrdinaryWarning();
  if (typeof renderPlan === 'function') renderPlan();
  if (typeof renderPolicyBar === 'function') renderPolicyBar();
  if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
  else if (typeof syncParallelTeam === 'function') syncParallelTeam();
  preferences();
  // Let the existing input/selection listeners refresh textarea layout and
  // kitten gaze without marking the restored draft as a new edit.
  if (typeof Event === 'function' && typeof task.dispatchEvent === 'function') {
    try {
      task.dispatchEvent(new Event('input', { bubbles: true }));
      task.dispatchEvent(new Event('select', { bubbles: true }));
    } catch {
      // Synthetic events are best-effort in minimal DOM environments.
    }
  }
  if (
    typeof document !== 'undefined' &&
    typeof document.dispatchEvent === 'function' &&
    typeof Event === 'function'
  ) {
    try {
      document.dispatchEvent(new Event('selectionchange'));
    } catch {
      // Ignore synthetic event failures.
    }
  }
}

function applyPersistedDraft(record, next = null) {
  const meta = currentDraftMeta();
  if (!meta || !record) return;
  // A late restore must never overwrite the composer while a send is pending.
  if (typeof busy !== 'undefined' && busy) return;
  const prepared = preparePersistedDraftForRestore(record);
  const draft = prepared.draft;
  draftRestoring = true;
  try {
    draftLastNext = next;
    applyDraftToComposer(draft, next, { skipCheck: true });
    if (prepared.missingLead) {
      // Keep safe verification options even when the saved lead is gone.
      if (draft.suite) el('suite').value = draft.suite;
      if (typeof restorePlanDraft === 'function')
        restorePlanDraft({ ...draft, handoff: null, apiFiles: null });
    }
    applyDraftSelection(record);
    const snapshotAfter = captureDraftSnapshot();
    const memKey = draftMemoryKey();
    if (snapshotAfter.text || snapshotAfter.references.length)
      drafts.set(memKey, memoryDraftFromSnapshot(snapshotAfter));
    else drafts.delete(memKey);
    draftLastContent.set(meta.targetKey, NavoDrafts.draftContentSignature(snapshotAfter));
    draftLastFull.set(meta.targetKey, NavoDrafts.draftFullSignature(snapshotAfter));
    draftLastScheduled.set(meta.targetKey, NavoDrafts.draftFullSignature(snapshotAfter));
    if (record.writerId === meta.writerId)
      draftTargetRevisions.set(
        meta.targetKey,
        Math.max(draftTargetRevisions.get(meta.targetKey) || 0, record.revision || 0),
      );
    refreshComposerAfterDraftRestore();
  } finally {
    draftRestoring = false;
  }
  if (prepared.warnings.length) {
    draftNeedsConfirm.add(meta.targetKey);
    draftNoticesByTarget.set(meta.targetKey, {
      text: prepared.warnings.join(' '),
      confirm: true,
    });
  } else {
    draftNeedsConfirm.delete(meta.targetKey);
    draftNoticesByTarget.delete(meta.targetKey);
  }
  // Refresh the Send guard so a missing saved member requires confirmation.
  preferences();
  renderDraftUi();
}

function chooseDraftVersion(record) {
  const meta = currentDraftMeta();
  if (!meta || !record) return;
  const currentSig = NavoDrafts.draftContentSignature(captureDraftSnapshot());
  const recordSig = NavoDrafts.draftContentSignature(record);
  if (
    task.value &&
    currentSig !== recordSig &&
    !confirm(t('Replace the current draft with this saved version?'))
  )
    return;
  applyPersistedDraft(record, draftLastNext);
  draftRecoveryVisible = false;
  draftRecoveryByTarget.delete(meta.targetKey);
  draftStatusByTarget.set(meta.targetKey, { status: 'saved', revision: record.revision });
  renderDraftUi();
}

// --- Loading versions and asynchronous conflict handling ------------------

// Reveal the chat shell when a reload restored a new-task draft or recovery
// chooser while the initial page was still the overview. The token is captured
// when the load starts and checked again after the async read so user
// navigation during the load is never overridden.
function revealDraftChatOnInitialOverview(token) {
  if (!token) return false;
  if (typeof page === 'undefined' || page !== 'overview') return false;
  if (selected || current) return false;
  if (epoch !== token.epoch) return false;
  if (currentDraftMeta()?.targetKey !== token.targetKey) return false;
  // The draft/chooser is already rendered into the composer; only switch the
  // shell, keeping the exact text, selection, notices and recovery state.
  page = 'chat';
  lastRender = '';
  if (typeof sidebar === 'function') sidebar();
  if (typeof render === 'function') render();
  if (typeof navigation === 'function') navigation();
  if (typeof paint === 'function') paint(true);
  // Re-apply the Send guard after chat render so restored-draft confirmation
  // protections are not lost when the shell switches from overview.
  if (typeof preferences === 'function') preferences();
  return true;
}

async function loadLocalDraftsForTarget(next = null, { revealOnOverview = false } = {}) {
  const ticket = ++draftLoadTicket;
  const meta = currentDraftMeta();
  if (!meta) {
    renderDraftUi();
    return;
  }
  const controller = ensureDraftController();
  if (!controller || !controller.isEnabled()) {
    renderDraftUi();
    return;
  }
  const revealToken =
    revealOnOverview === true &&
    meta.scope === 'new' &&
    typeof page !== 'undefined' &&
    page === 'overview' &&
    !selected &&
    !current
      ? { epoch, targetKey: meta.targetKey }
      : null;
  const startSnapshot = captureDraftSnapshot();
  const startSig = NavoDrafts.draftContentSignature(startSnapshot);
  let records;
  try {
    records = await controller.loadTarget(meta.targetKey);
  } catch (error) {
    if (ticket !== draftLoadTicket) return;
    if (currentDraftMeta()?.targetKey !== meta.targetKey) return;
    draftStatusByTarget.set(meta.targetKey, { status: 'error', operation: 'load', error });
    renderDraftUi();
    return;
  }
  if (ticket !== draftLoadTicket) return;
  // Never apply an asynchronous load result while a send owns the composer.
  if (typeof busy !== 'undefined' && busy) return;
  const nowMeta = currentDraftMeta();
  if (!nowMeta || nowMeta.targetKey !== meta.targetKey) return;
  const ownMax = (Array.isArray(records) ? records : [])
    .filter((record) => record.writerId === meta.writerId)
    .reduce((max, record) => Math.max(max, record.revision || 0), 0);
  draftTargetRevisions.set(
    meta.targetKey,
    Math.max(draftTargetRevisions.get(meta.targetKey) || 0, ownMax),
  );
  const versions = NavoDrafts.groupDraftVersions(records);
  if (!versions.length) {
    const snapshot = captureDraftSnapshot();
    if (snapshot.text || snapshot.references.length)
      commitEditorDraft({ immediate: false, force: false });
    renderDraftUi();
    if (snapshot.text || snapshot.references.length)
      revealDraftChatOnInitialOverview(revealToken);
    return;
  }
  const nowSnapshot = captureDraftSnapshot();
  const nowSig = NavoDrafts.draftContentSignature(nowSnapshot);
  if (versions.length > 1) {
    // Multiple distinct saved versions are never overwritten by the last
    // writer; show a local preview and let the user choose.
    draftRecoveryByTarget.set(meta.targetKey, versions);
    draftRecoveryVisible = true;
    renderDraftUi();
    revealDraftChatOnInitialOverview(revealToken);
    return;
  }
  const record = versions[0].record;
  if (NavoDrafts.draftContentSignature(record) === nowSig) {
    draftRecoveryByTarget.delete(meta.targetKey);
    draftLastContent.set(meta.targetKey, nowSig);
    draftLastFull.set(meta.targetKey, NavoDrafts.draftFullSignature(nowSnapshot));
    draftLastScheduled.set(meta.targetKey, NavoDrafts.draftFullSignature(nowSnapshot));
    draftStatusByTarget.set(meta.targetKey, { status: 'saved', revision: record.revision });
    renderDraftUi();
    revealDraftChatOnInitialOverview(revealToken);
    return;
  }
  const changedDuringLoad = nowSig !== startSig;
  const hasCurrentText = !!(nowSnapshot.text || nowSnapshot.references.length);
  if (changedDuringLoad || hasCurrentText) {
    // Never silently overwrite text the user already has in the editor.
    draftRecoveryByTarget.set(meta.targetKey, versions);
    draftRecoveryVisible = true;
    renderDraftUi();
    revealDraftChatOnInitialOverview(revealToken);
    return;
  }
  // Empty editor and a single stored version: restore it literally without
  // sending, reading project files or restoring execution authority.
  draftRecoveryByTarget.delete(meta.targetKey);
  applyPersistedDraft(record, next);
  draftStatusByTarget.set(meta.targetKey, { status: 'saved', revision: record.revision });
  renderDraftUi();
  revealDraftChatOnInitialOverview(revealToken);
}

function initializeDraftTarget(next = null, { revealOnOverview = false } = {}) {
  draftLastNext = next;
  draftRecoveryVisible = false;
  const meta = currentDraftMeta();
  if (!meta) {
    renderDraftUi();
    return;
  }
  ensureDraftController();
  renderDraftUi();
  if (!draftController || !draftController.isEnabled()) return;
  loadLocalDraftsForTarget(next, { revealOnOverview });
}

async function clearLocalDrafts() {
  if (!draftsAvailable()) return;
  if (!confirm(t('Clear all local drafts saved in this browser?'))) return;
  draftLoadTicket += 1;
  draftRecoveryVisible = false;
  draftRecoveryByTarget.clear();
  const controller = ensureDraftController();
  try {
    if (controller) await controller.clear();
    drafts.clear();
    draftLastContent.clear();
    draftLastFull.clear();
    draftLastScheduled.clear();
    const meta = currentDraftMeta();
    if (meta) {
      const snapshot = captureDraftSnapshot();
      draftLastContent.set(meta.targetKey, NavoDrafts.draftContentSignature(snapshot));
      draftLastFull.set(meta.targetKey, NavoDrafts.draftFullSignature(snapshot));
      draftLastScheduled.set(meta.targetKey, NavoDrafts.draftFullSignature(snapshot));
      draftStatusByTarget.set(meta.targetKey, { status: 'cleared' });
    }
  } catch (error) {
    const meta = currentDraftMeta();
    if (meta) draftStatusByTarget.set(meta.targetKey, { status: 'error', operation: 'delete', error });
  }
  renderDraftUi();
}

// --- Editor/input wiring --------------------------------------------------

function onDraftTaskInput() {
  if (draftRestoring) return;
  commitEditorDraft({ immediate: false });
}

function onDraftSelectionChange() {
  if (draftRestoring) return;
  const meta = currentDraftMeta();
  if (!meta) return;
  const controller = draftController;
  if (!controller || !controller.isEnabled()) return;
  commitEditorDraft({ immediate: false });
}

function onDraftComposerChange(event) {
  if (draftRestoring) return;
  const target = event && event.target;
  if (target === task) return;
  const panel = draftElement('draftPanel');
  if (panel && target && typeof panel.contains === 'function' && panel.contains(target)) return;
  if (target && typeof target.id === 'string' && target.id.startsWith('draft')) return;
  const meta = currentDraftMeta();
  if (!meta) return;
  // A deliberate team/verification change resolves a missing-member prompt.
  if (draftNeedsConfirm.delete(meta.targetKey)) draftNoticesByTarget.delete(meta.targetKey);
  commitEditorDraft({ immediate: false });
}

function onDraftPreferencesChanged() {
  if (draftRestoring || !config || !draftsAvailable()) return;
  const meta = draftStorageMeta();
  if (!meta) return;
  if (!task.value && !references.length && !draftLastContent.has(meta.targetKey)) return;
  if (draftNeedsConfirm.has(meta.targetKey)) {
    // Keep the confirmation gate until the user explicitly resolves it.
  }
  commitEditorDraft({ immediate: false });
}

function onDraftDocumentSelectionChange() {
  if (draftRestoring) return;
  if (typeof document === 'undefined' || !document) return;
  if (document.activeElement && document.activeElement !== task) return;
  onDraftSelectionChange();
}

function flushDraftNow() {
  if (draftRestoring || !config || !draftsAvailable()) return;
  commitEditorDraft({ immediate: true });
  if (draftController) {
    // Issuing the write synchronously on hide/pagehide avoids relying on the
    // debounce timer firing before the page unloads.
    draftController.flush();
  }
}

function onDraftVisibilityChange() {
  if (typeof document !== 'undefined' && (document.hidden || document.visibilityState === 'hidden'))
    flushDraftNow();
}

function wrapRenderReferencesForDrafts() {
  if (draftWrappedRenderReferences) return;
  if (typeof renderReferences !== 'function') return;
  draftWrappedRenderReferences = true;
  const original = renderReferences;
  const wrapped = function (...args) {
    const result = original.apply(this, args);
    if (!draftRestoring && draftsAvailable() && config) {
      const meta = draftStorageMeta();
      if (meta && (task.value || references.length)) commitEditorDraft({ immediate: false });
    }
    return result;
  };
  renderReferences = wrapped;
  if (typeof globalThis !== 'undefined') globalThis.renderReferences = wrapped;
}

function initDraftIntegration() {
  if (initDraftIntegration.done) return;
  initDraftIntegration.done = true;
  ensureDraftUi();
  if (task && typeof task.addEventListener === 'function') {
    task.addEventListener('input', onDraftTaskInput);
    task.addEventListener('keyup', onDraftSelectionChange);
    task.addEventListener('mouseup', onDraftSelectionChange);
    task.addEventListener('touchend', onDraftSelectionChange);
    task.addEventListener('select', onDraftSelectionChange);
    task.addEventListener('scroll', onDraftSelectionChange, { passive: true });
  }
  const composer = draftElement('composer');
  if (composer && typeof composer.addEventListener === 'function') {
    composer.addEventListener('input', onDraftComposerChange);
    composer.addEventListener('change', onDraftComposerChange);
  }
  if (typeof document !== 'undefined' && document && typeof document.addEventListener === 'function') {
    document.addEventListener('selectionchange', onDraftDocumentSelectionChange);
    document.addEventListener('visibilitychange', onDraftVisibilityChange);
  }
  if (typeof window !== 'undefined' && window && typeof window.addEventListener === 'function') {
    window.addEventListener('pagehide', flushDraftNow);
    window.addEventListener('beforeunload', flushDraftNow);
  }
  const wrap = () => wrapRenderReferencesForDrafts();
  if (typeof queueMicrotask === 'function') queueMicrotask(wrap);
  else Promise.resolve().then(wrap);
}
