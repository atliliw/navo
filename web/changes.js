// Patch review dialog. File names and diff lines are rendered as text nodes,
// never as HTML. Every action re-reads the candidate after the server reply.
let changesDialogRun = null;
let changesDialogTicket = 0;
let changesDialogState = {
  loading: false,
  error: '',
  recheckError: '',
  data: null,
  model: null,
  busy: false,
};
const changesStatusCache = new Map();
const changesRecheckKeys = new Map();
let changesRecheckCounter = 0;

// --- Verification recheck helpers ---------------------------------------
// Reuse one idempotency key per session, revision and fingerprint so a double
// click, lost response or retry never starts a second verification.
function recheckIdempotencyKey(runId, revision, fingerprint, storage = null) {
  const slot = String(runId || '') + ':' + String(revision) + ':' + String(fingerprint || '');
  if (changesRecheckKeys.has(slot)) return changesRecheckKeys.get(slot);
  const store =
    storage ||
    (() => {
      for (const name of ['sessionStorage', 'localStorage']) {
        try {
          const candidate = typeof globalThis !== 'undefined' ? globalThis[name] : null;
          if (candidate && typeof candidate.getItem === 'function') return candidate;
        } catch {
          // Storage may be unavailable in private contexts.
        }
      }
      return null;
    })();
  const storageKey = 'navo.recheck.' + slot;
  let key = '';
  if (store) {
    try {
      key = String(store.getItem(storageKey) || '').trim();
    } catch {
      key = '';
    }
  }
  if (!key) {
    const cryptoApi = typeof globalThis !== 'undefined' ? globalThis.crypto : null;
    if (cryptoApi && typeof cryptoApi.randomUUID === 'function') {
      try {
        key = cryptoApi.randomUUID();
      } catch {
        key = '';
      }
    }
    if (!key) {
      changesRecheckCounter += 1;
      key =
        'recheck-' +
        Date.now().toString(36) +
        '-' +
        changesRecheckCounter.toString(36) +
        '-' +
        Math.random().toString(36).slice(2, 10);
    }
  }
  if (store) {
    try {
      store.setItem(storageKey, key);
    } catch {
      // Keep the in-memory key when storage writes fail.
    }
  }
  changesRecheckKeys.set(slot, key);
  return key;
}

function recheckRevision(data, run) {
  const candidates = [
    data?.revision,
    data?.plan_revision,
    data?.candidate_revision,
    run?.plan_revision,
    run?.plan?.revision,
    run?.plan_review?.revision,
    run?.revision,
  ];
  for (const raw of candidates) {
    if (raw === undefined || raw === null || raw === '') continue;
    const value = Number(raw);
    if (Number.isFinite(value) && value >= 0 && Number.isInteger(value)) return value;
  }
  return null;
}

function recheckAvailable(model, run) {
  if (!model || !model.fingerprint) return false;
  if (['applied', 'reverted', 'discarded'].includes(model.status)) return false;
  if (!model.verificationRequired && !model.verificationModel) return false;
  return true;
}

async function recheckChanges(run = changesDialogRun, model = changesDialogState.model) {
  if (!run || !model || changesDialogState.busy || changesDialogState.loading) return null;
  if (!model.fingerprint) return null;
  const ticket = changesDialogTicket;
  changesDialogState = { ...changesDialogState, busy: true, recheckError: '' };
  renderChangesDialog();
  try {
    let revision = recheckRevision(changesDialogState.data, run);
    if (revision === null) {
      // Older session records may omit plan_revision; read the plan (GET has
      // no side effects) before asking the server for an explicit recheck.
      const plan = await api('sessions/' + encodeURIComponent(run.id) + '/plan');
      if (ticket !== changesDialogTicket) return null;
      revision = recheckRevision(plan, run);
    }
    if (revision === null) {
      changesDialogState = {
        ...changesDialogState,
        busy: false,
        recheckError: t('Recheck needs the current candidate revision. Refresh and try again.'),
      };
      renderChangesDialog();
      return null;
    }
    const key = recheckIdempotencyKey(run.id, revision, model.fingerprint);
    const result = await api('sessions/' + encodeURIComponent(run.id) + '/recheck', {
      revision,
      fingerprint: model.fingerprint,
      idempotency_key: key,
    });
    if (ticket !== changesDialogTicket) return null;
    const rawResult = result && typeof result === 'object' ? result : {};
    const data =
      rawResult.changes && typeof rawResult.changes === 'object' && !Array.isArray(rawResult.changes)
        ? {
            ...rawResult.changes,
            ...(rawResult.changes.revision === undefined && rawResult.revision !== undefined
              ? { revision: rawResult.revision }
              : {}),
          }
        : rawResult;
    const nextModel = changesModel(data, run);
    changesDialogState = {
      loading: false,
      error: '',
      recheckError: '',
      data,
      model: nextModel,
      busy: false,
    };
    if (nextModel) changesStatusCache.set(run.id, nextModel);
    renderChangesDialog();
    await refreshRunAfterChange(run.id);
    return nextModel;
  } catch (error) {
    if (ticket !== changesDialogTicket) return null;
    changesDialogState = {
      ...changesDialogState,
      busy: false,
      recheckError:
        (error && error.message) || t('Recheck could not be completed. The evidence is unchanged.'),
    };
    renderChangesDialog();
    return null;
  }
}

function draftVerificationFollowupFromChanges(run, model) {
  const verification =
    typeof globalThis !== 'undefined' ? globalThis.Verification : null;
  if (!model || !verification) return false;
  const payload = model.verificationModel || model;
  if (typeof verification.draftVerificationFollowup !== 'function') return false;
  const ok = verification.draftVerificationFollowup(run, payload);
  if (ok) {
    const dialog = el('changesDialog');
    if (dialog && typeof dialog.close === 'function') dialog.close();
  }
  return ok;
}

function reviewLastChanges(id) {
  return changesStatusCache.get(id) || null;
}

// True when the server could not supply a complete verified diff preview.
// Such candidates stay blocked from apply instead of applying unseen content.
function diffPreviewIncomplete(data) {
  if (!data || typeof data !== 'object') return false;
  if (data.diff_truncated === true) return true;
  return Array.isArray(data.files) && data.files.some((file) => file?.diff_truncated === true);
}

// Large diffs keep the complete reviewed text for a single safe text node
// instead of building one DOM node per line.
function diffViewState(data, model) {
  const text = typeof model?.diff === 'string' ? model.diff : '';
  const diff = diffModel(text);
  return { text, diff, plainText: diff.truncated, incomplete: diffPreviewIncomplete(data) };
}

async function openChanges(run) {
  if (!run?.id) return;
  const dialog = el('changesDialog');
  changesDialogRun = run;
  changesDialogTicket += 1;
  changesDialogState = {
    loading: true,
    error: '',
    recheckError: '',
    data: null,
    model: null,
    busy: false,
  };
  renderChangesDialog();
  if (!dialog.open) dialog.showModal();
  await fetchChangesDialog(changesDialogTicket);
}

async function fetchChangesDialog(ticket) {
  const run = changesDialogRun;
  if (!run) return;
  changesDialogState = { ...changesDialogState, loading: true, error: '', recheckError: '' };
  if (ticket === changesDialogTicket) renderChangesDialog();
  try {
    const data = await api('sessions/' + encodeURIComponent(run.id) + '/changes');
    if (ticket !== changesDialogTicket) return;
    const model = changesModel(data, run);
    changesDialogState = {
      loading: false,
      error: '',
      recheckError: '',
      data,
      model,
      busy: false,
    };
    if (model) changesStatusCache.set(run.id, model);
    renderChangesDialog();
    await refreshRunAfterChange(run.id);
  } catch (error) {
    if (ticket !== changesDialogTicket) return;
    changesDialogState = {
      loading: false,
      error:
        error.status === 404
          ? t('No candidate changes for this run.')
          : error.message || t('Could not load candidate changes.'),
      recheckError: '',
      notFound: error.status === 404,
      data: null,
      model: null,
      busy: false,
    };
    renderChangesDialog();
  }
}

// Keep the visible evidence in sync with a reviewed or applied candidate.
async function refreshRunAfterChange(id) {
  if (typeof selected === 'undefined' || selected !== id) return;
  try {
    const next = await api('sessions/' + encodeURIComponent(id));
    // Keep the dialog's run reference fresh so recheck uses the latest plan
    // revision after a refresh.
    if (changesDialogRun && changesDialogRun.id === id && next && typeof next === 'object')
      changesDialogRun = next;
    if (selected === id && !busy) {
      current = next;
      lastRender = '';
      render();
    }
  } catch (error) {
    // A stale background refresh must not hide the review dialog.
  }
}

function renderChangesDialog() {
  const body = el('changesBody');
  if (!body) return;
  const run = changesDialogRun;
  const state = changesDialogState;
  const model = state.model;
  el('changesTitle').textContent = t('Review changes');
  body.replaceChildren();
  if (!run) {
    node('p', t('No candidate changes for this run.'), 'meta', body);
    return;
  }
  const top = node('div', '', 'changesTop', body);
  node('div', run.task || '', 'reportTask', top);
  const facts = node('div', '', 'meta changesMeta', top);
  node('span', run.workspace || config?.workspace || '', '', facts);
  if (model) {
    const badge = node('span', t(model.statusKey), 'badge changeStatus ' + model.status, top);
    if (model.base_commit) {
      const commit = node(
        'span',
        format('Base commit · {commit}', { commit: model.base_commit.slice(0, 12) }),
        '',
        facts,
      );
      commit.title = model.base_commit;
    }
    if (model.fingerprint) {
      const value = node(
        'span',
        format('Fingerprint · {value}', { value: model.fingerprint.slice(0, 12) }),
        '',
        facts,
      );
      value.title = model.fingerprint;
    }
    node(
      'span',
      format('{n} changed file(s) · {tests} test file(s)', {
        n: model.files.length,
        tests: model.testFiles.length,
      }),
      '',
      facts,
    );
    badge.title = t(model.statusKey);
  }
  if (state.loading && !model) {
    node('p', t('Loading candidate changes…'), 'meta', body);
    return;
  }
  if (state.error) {
    node('div', state.error, 'error changesError', body);
    const actions = node('div', '', 'reportActions', body);
    if (!state.notFound)
      action(actions, 'Retry', () => {
        changesDialogTicket += 1;
        fetchChangesDialog(changesDialogTicket);
      });
    return;
  }
  if (!model) return;
  const verification =
    model.verificationModel ||
    (typeof globalThis !== 'undefined' &&
    globalThis.Verification &&
    typeof globalThis.Verification.verificationModel === 'function'
      ? globalThis.Verification.verificationModel(state.data, run)
      : null);
  if (verification && typeof globalThis.Verification.renderReport === 'function') {
    globalThis.Verification.renderReport(body, verification, {
      nameFor: (id) =>
        typeof profile === 'function' && profile(id)?.name
          ? profile(id).name
          : typeof profileName === 'function'
            ? profileName(id, run)
            : id,
      onDraftFollowup: (item) => draftVerificationFollowupFromChanges(run, model),
    });
  }
  if (state.recheckError) {
    const errorBox = node('div', '', 'error changesError changesRecheckError', body);
    node('span', state.recheckError, '', errorBox);
    action(errorBox, 'Retry', () => recheckChanges(run, model));
  }
  const outcome = deliveryOutcome(run, model, { tools: config?.tools || {} });
  if (outcome.kind !== 'ordinary') {
    const verdict = node('div', '', 'deliveryOutcome ' + outcome.tone, body);
    node('strong', t(outcome.title), '', verdict);
    if (outcome.detail) node('div', t(outcome.detail), 'outcomeDetail', verdict);
    if (outcome.next) node('div', t(outcome.next), 'outcomeNext', verdict);
  }
  if (model.blocked) {
    const blocked = node('div', '', 'changesBlocked', body);
    node('strong', t('Apply and undo are blocked'), '', blocked);
    const list = node('ul', '', '', blocked);
    for (const reason of model.blocked_reasons) node('li', t(blockedReasonText(reason)), '', list);
  }
  if (outcome.kind === 'ordinary' || !outcome.next)
    node('div', t(model.nextStepKey), 'changesNext', body);
  if (!model.hasChanges) {
    node('div', t('No candidate file changes are available yet.'), 'empty', body);
  } else {
    const files = node('section', '', 'changeFiles', body);
    node('h4', t('Changed files'), '', files);
    for (const file of model.files) {
      const row = node('div', '', 'changeFile' + (file.test ? ' testFile' : ''), files);
      const statusKey = fileStatusKey(file.status);
      node('span', t(statusKey), 'fileBadge ' + statusKey.toLowerCase(), row);
      node('span', file.path, 'filePath', row);
      if (file.test) node('span', t('Test file'), 'testMark', row);
    }
    const details = node('details', '', 'changeDiff', body);
    details.open = true;
    node('summary', t('Diff'), '', details);
    const diffView = diffViewState(state.data, model);
    if (diffView.diff.rows.length) {
      const pre = node('pre', '', 'diff', details);
      if (diffView.plainText) {
        // Large diffs render as complete plain text so every reviewed line is
        // visible without creating an unbounded number of DOM nodes.
        pre.textContent = diffView.text;
      } else {
        for (const line of diffView.diff.rows)
          node('span', line.text || ' ', 'diffRow diff-' + line.kind, pre);
      }
    } else node('div', t('No text diff is available.'), 'meta', details);
    if (diffView.incomplete)
      node(
        'div',
        t('The diff preview could not be completed and verified. Apply is blocked.'),
        'meta',
        details,
      );
  }
  const actions = node('div', '', 'reportActions changesActions', body);
  const busyNow = state.busy || state.loading;
  const diffIncomplete = diffPreviewIncomplete(state.data);
  const apply = action(actions, 'Apply patch', () => changeAction('apply'), 'primary');
  apply.disabled = busyNow || !model.canApply || diffIncomplete;
  if (diffIncomplete) apply.title = t('The complete diff is unavailable. Apply is blocked.');
  else if (model.verificationBlocked && verification)
    apply.title = t(verification.titleKey);
  else if (!model.canApply) {
    apply.title = model.blocked
      ? model.blocked_reasons.map((reason) => t(blockedReasonText(reason))).join(' · ')
      : t(model.nextStepKey);
  }
  let recheck = null;
  if (recheckAvailable(model, run)) {
    recheck = action(
      actions,
      state.busy ? 'Rechecking…' : 'Recheck candidate',
      () => recheckChanges(run, model),
      'changesRecheck',
    );
    recheck.disabled = busyNow;
    recheck.title = t('Runs only the approved scoped verification again for this exact candidate.');
  }
  const undo = action(actions, 'Undo patch', () => changeAction('undo'), 'subtle');
  undo.disabled = busyNow || !model.canUndo;
  if (!model.canUndo) undo.title = t(model.nextStepKey);
  const discard = action(actions, 'Discard candidate', () => changeAction('discard'), 'danger');
  discard.disabled = busyNow || !model.canDiscard;
  if (!model.canDiscard) discard.title = t(model.nextStepKey);
  const refresh = action(
    actions,
    'Refresh',
    () => {
      changesDialogTicket += 1;
      fetchChangesDialog(changesDialogTicket);
    },
    'subtle',
  );
  refresh.disabled = busyNow;
  if (state.loading) node('span', t('Loading…'), 'meta changesBusy', actions);
  else if (busyNow) node('span', t('Working…'), 'meta changesBusy', actions);
}

async function changeAction(kind) {
  const run = changesDialogRun;
  const model = changesDialogState.model;
  if (!run || !model || changesDialogState.busy || changesDialogState.loading) return;
  if (kind === 'apply' && (!model.canApply || diffPreviewIncomplete(changesDialogState.data)))
    return;
  if (kind === 'undo' && !model.canUndo) return;
  if (kind === 'discard' && !model.canDiscard) return;
  const prompt = changeConfirm(kind, model, run.workspace || config?.workspace || '');
  if (!confirm(format(t(prompt.key), prompt.values))) return;
  const ticket = changesDialogTicket;
  changesDialogState = { ...changesDialogState, busy: true };
  renderChangesDialog();
  try {
    await api('sessions/' + encodeURIComponent(run.id) + '/' + encodeURIComponent(kind), {
      fingerprint: model.fingerprint,
    });
    if (ticket !== changesDialogTicket) return;
    changesDialogState = { ...changesDialogState, busy: false };
    changesStatusCache.delete(run.id);
    await fetchChangesDialog(ticket);
    warn(
      t(
        {
          apply: 'Patch applied to the project folder.',
          undo: 'Patch undone. Only this patch was restored.',
          discard: 'Candidate patch discarded. The project folder was not changed.',
        }[kind],
      ),
    );
  } catch (error) {
    if (ticket !== changesDialogTicket) return;
    warn(error);
    changesDialogState = { ...changesDialogState, busy: false };
    // Conflicts change the fingerprint or blocked reasons, so re-read the server.
    await fetchChangesDialog(ticket);
  }
}

if (typeof document !== 'undefined') {
  el('changesClose').onclick = () => el('changesDialog').close();
  el('changesDialog').onclose = () => {
    changesDialogTicket += 1;
    changesDialogState = {
      loading: false,
      error: '',
      recheckError: '',
      data: null,
      model: null,
      busy: false,
    };
    changesDialogRun = null;
  };
}
if (typeof module !== 'undefined')
  module.exports = {
    reviewLastChanges,
    diffPreviewIncomplete,
    diffViewState,
    recheckIdempotencyKey,
    recheckRevision,
    recheckAvailable,
    recheckChanges,
    draftVerificationFollowupFromChanges,
  };
