// Repair handoff helpers for failed local checks.
//
// Only an explicit still-failing assertion result can open a repair preview.
// The prompt is built from whitelisted fields (failure stage, source version,
// named case, protected test paths) and never includes raw details, logs,
// source text or sample values. Creating a Navo draft fills the existing
// composer draft flow without sending, switching projects or writing files.
(function (root) {
  'use strict';

  const model =
    root.LocalChecksModel ||
    (typeof require === 'function' ? require('./local-checks-model.js') : null);
  if (!model) return;

  const t = (key) => model.translate(key);
  const format = (key, values = {}) => model.formatKey(key, values);

  function make(tag, cls, value, parent, doc) {
    const item = doc.createElement(tag);
    if (cls) item.className = cls;
    if (value !== undefined && value !== null && value !== '') item.textContent = String(value);
    if (parent) parent.append(item);
    return item;
  }

  function safeStatus(value) {
    const status = model.clean(value).toLowerCase();
    if (status === 'passed') return 'passed';
    if (status === 'assertion_failed') return 'assertion failed';
    if (status === 'not_run') return 'not run';
    return 'unknown';
  }

  function repairEligibility(report) {
    if (!report || report.status !== 'completed' || !model.isObject(report.result))
      return { eligible: false, reason: 'not_completed' };
    if (report.cleanup_error) return { eligible: false, reason: 'cleanup_error' };
    const result = report.result;
    const outcome = model.effectiveOutcome(result);
    if (
      outcome === 'still_failing' &&
      result.before === 'assertion_failed' &&
      result.after === 'assertion_failed' &&
      result.protected_passed !== false
    )
      return { eligible: true, reason: '' };
    return { eligible: false, reason: outcome };
  }

  function repairAdvice(report) {
    if (!report || report.status !== 'completed' || !model.isObject(report.result))
      return report && (report.status === 'failed' || report.error)
        ? t('The check did not complete. Review the error and verify again before handing off.')
        : t('Wait for the check to complete with a test result before preparing a repair.');
    if (report.cleanup_error)
      return t('Temporary copy cleanup failed. Verify again before trusting this result.');
    const outcome = model.effectiveOutcome(report.result);
    if (outcome === 'not_reproduced')
      return t(
        'The test passed before and after the change. Check that this case reproduces your issue.',
      );
    if (outcome === 'protected_failed')
      return t('Protected tests failed. Restore their behavior instead of changing the tests.');
    if (outcome === 'fixed' || outcome === 'sample_only')
      return t('This case already passes. Prepare a repair only while a check still fails.');
    if (outcome === 'regressed')
      return t('The case passed before and now fails. Fix this regression before handing off.');
    if (outcome === 'inconclusive')
      return t(
        'No comparable test verdict was produced. Check blockers, source selection and whether this version changes source files.',
      );
    return t('Review the result and verify again before handing off.');
  }

  function normalizedCondition(report) {
    if (!report) return null;
    if (report.replay && report.replay.case_path) return report.replay;
    return model.normalizeReplayCondition(report.replay);
  }

  // Build an editable prompt using only whitelisted, non-sensitive fields.
  function buildRepairPrompt(report, meta = null) {
    const value = report || {};
    const info = model.isObject(meta) ? meta : null;
    const result = model.isObject(value.result) ? value.result : null;
    const condition = normalizedCondition(value);
    const source = model.normalizeSource(value.source);
    const sourceText = source === 'index' ? 'Staged area (index)' : 'Worktree';
    const baseline = model.shortHash(value.head, 7) || '';
    let casePath = '';
    let caseName = '';
    if (condition) {
      casePath = model.safeRelativePath(condition.case_path) || '';
      caseName = model.safeInline(condition.case_name, 300);
    } else if (info && model.isObject(info.regression)) {
      casePath = model.safeRelativePath(info.regression.path) || '';
      caseName = model.safeInline(info.regression.name, 300);
    }
    const protectedSource = condition
      ? condition.protected.map((file) => file.path)
      : Array.isArray(info?.targets)
        ? info.targets
        : Array.isArray(value.targets)
          ? value.targets
          : [];
    const protectedPaths = [];
    for (const raw of Array.isArray(protectedSource) ? protectedSource : []) {
      const path = model.safeRelativePath(raw);
      if (path && !protectedPaths.includes(path)) protectedPaths.push(path);
    }
    const lines = ['Repair request'];
    lines.push(
      'Failure stage: before=' +
        safeStatus(result?.before || 'not_run') +
        ', after=' +
        safeStatus(result?.after || 'not_run'),
    );
    lines.push('Source version: ' + sourceText + (baseline ? ' (baseline ' + baseline + ')' : ''));
    if (caseName || casePath) {
      lines.push(
        'Regression case: ' +
          (caseName ? JSON.stringify(caseName) : '(name not saved)') +
          (casePath ? ' in ' + casePath : ''),
      );
    } else {
      lines.push(
        'Regression case: details were not saved for this report. Identify the failing case from the verification scope.',
      );
    }
    lines.push(
      protectedPaths.length
        ? 'Protected tests that must not be changed: ' + protectedPaths.join(', ')
        : 'Protected tests: none selected.',
    );
    lines.push('Rules:');
    lines.push(
      '- Do not modify, delete, rename or weaken the regression test or any protected test.',
    );
    lines.push(
      '- Fix the implementation so the regression case fails on the baseline and passes on the new implementation.',
    );
    lines.push(
      protectedPaths.length
        ? '- All protected tests must keep passing.'
        : '- No protected tests were selected; only the original case is verified.',
    );
    if (source === 'index')
      lines.push(
        '- If the staged area is missing implementation changes, inspect the worktree comparison first; do not assume a fix was forgotten.',
      );
    return {
      text: lines.join('\n'),
      case_path: casePath,
      case_name: caseName,
      protected: protectedPaths,
      source,
      baseline,
    };
  }

  function draftNoticeFor(reason) {
    if (reason === 'ok')
      return t('Draft prepared in the composer. Choose an agent and send it yourself.');
    if (reason === 'draft_exists')
      return t('An existing draft was kept. Copy the repair instructions instead.');
    if (reason === 'project_mismatch')
      return t(
        'The checked project is not the current workspace. Switch projects yourself or copy the instructions.',
      );
    if (reason === 'busy')
      return t('A task is running. Wait for it to finish or copy the instructions.');
    return t('A Navo draft could not be prepared. Copy the instructions instead.');
  }

  async function copyRepairText(text) {
    try {
      const clipboard = root.navigator?.clipboard;
      if (clipboard && typeof clipboard.writeText === 'function') {
        await clipboard.writeText(String(text || ''));
        return true;
      }
    } catch {
      return false;
    }
    return false;
  }

  async function fillDefaultNavoDraft(project, text) {
    if (typeof config === 'undefined' || !config || !config.workspace)
      return { ok: false, reason: 'workspace_unavailable' };
    if (config.workspace !== project) return { ok: false, reason: 'project_mismatch' };
    if (typeof busy !== 'undefined' && busy) return { ok: false, reason: 'busy' };
    const hasDraft = () =>
      (typeof task !== 'undefined' && task && String(task.value || '').trim().length > 0) ||
      (typeof references !== 'undefined' && Array.isArray(references) && references.length > 0) ||
      (typeof draftConfirmationPending === 'function' && draftConfirmationPending());
    if (hasDraft()) return { ok: false, reason: 'draft_exists' };
    if (typeof openSession === 'function') await openSession('', { folder: project });
    else if (typeof compose === 'function') await compose();
    else if (typeof el === 'function' && el('tab-chat')) el('tab-chat').click();
    if (typeof config === 'undefined' || !config || config.workspace !== project)
      return { ok: false, reason: 'project_mismatch' };
    if (hasDraft()) return { ok: false, reason: 'draft_exists' };
    if (typeof task === 'undefined' || !task) return { ok: false, reason: 'composer_unavailable' };
    task.value = String(text || '');
    if (typeof references !== 'undefined' && Array.isArray(references))
      references.splice(0, references.length);
    if (typeof renderReferences === 'function') renderReferences();
    if (typeof pendingHandoff !== 'undefined') pendingHandoff = null;
    if (typeof resetApiFiles === 'function') resetApiFiles();
    if (typeof resetPlan === 'function') resetPlan();
    if (typeof commitEditorDraft === 'function')
      commitEditorDraft({ immediate: true, force: true });
    else if (typeof saveDraft === 'function') saveDraft();
    return { ok: true, reason: 'ok' };
  }

  async function createNavoDraft(project, text) {
    const custom = root.NavoLocalRepairBridge;
    if (custom && typeof custom.fillDraft === 'function') {
      try {
        const result = await custom.fillDraft(project, String(text || ''));
        if (result && typeof result === 'object') {
          return {
            ok: result.ok === true,
            reason: result.ok === true ? 'ok' : model.clean(result.reason) || 'unavailable',
          };
        }
        return { ok: false, reason: 'unavailable' };
      } catch {
        return { ok: false, reason: 'error' };
      }
    }
    try {
      return await fillDefaultNavoDraft(project, text);
    } catch {
      return { ok: false, reason: 'error' };
    }
  }

  function renderRepairPanel(doc, parent, options = {}) {
    const box = make('div', 'localChecksRepairPanel', '', parent, doc);
    if (options.runId) box.dataset.runId = options.runId;
    make('strong', 'localChecksRepairTitle', t('Repair instructions'), box, doc);
    make(
      'p',
      'localChecksRepairNote',
      t(
        'Editable text built only from the failing case, source version and protection scope. Test source, logs and sample values are not included.',
      ),
      box,
      doc,
    );
    const area = make('textarea', 'localChecksRepairText', '', box, doc);
    area.rows = 10;
    area.value = String(options.text || '');
    area.setAttribute('spellcheck', 'false');
    area.setAttribute('aria-label', t('Repair instructions'));
    area.oninput = () => {
      if (typeof options.onChange === 'function') options.onChange(area.value);
    };
    const actions = make('div', 'localChecksRepairActions', '', box, doc);
    const copy = make(
      'button',
      'subtle localChecksRepairCopy',
      options.copied ? t('Copied') : t('Copy repair instructions'),
      actions,
      doc,
    );
    copy.type = 'button';
    copy.onclick = () => {
      if (typeof options.onCopy === 'function') options.onCopy();
    };
    const draft = make(
      'button',
      'subtle localChecksRepairDraft',
      t('Create Navo draft'),
      actions,
      doc,
    );
    draft.type = 'button';
    draft.onclick = () => {
      if (typeof options.onDraft === 'function') options.onDraft();
    };
    const close = make('button', 'subtle localChecksRepairClose', t('Close'), actions, doc);
    close.type = 'button';
    close.onclick = () => {
      if (typeof options.onClose === 'function') options.onClose();
    };
    if (options.copyError) {
      const error = make(
        'div',
        'localChecksRepairNotice localChecksError',
        options.copyError,
        box,
        doc,
      );
      error.setAttribute('role', 'alert');
    }
    if (options.draftNotice) {
      const notice = make('div', 'localChecksRepairNotice', options.draftNotice, box, doc);
      notice.dataset.tone = options.draftTone || 'info';
    }
    return box;
  }

  const exported = {
    repairEligibility,
    repairAdvice,
    buildRepairPrompt,
    draftNoticeFor,
    copyRepairText,
    createNavoDraft,
    renderRepairPanel,
  };
  root.LocalChecksRepair = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})(typeof globalThis !== 'undefined' ? globalThis : this);
