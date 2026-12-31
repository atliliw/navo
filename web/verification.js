// Verification models and UI (P0-01/P0-02/P0-03).
//
// This module owns the shared verification mode state used by the composer,
// pure helpers for VerificationSpec and VerificationReport (the API contract
// is snake_case), and the scoped evidence block shown in the delivery card
// and patch review dialog. A scoped or missing proof never renders as a
// generic "Verified" badge.
(function () {
  'use strict';

  const RUNNER_COMMANDS = {
    node: 'node --test --test-reporter=tap',
    python: 'python -m unittest discover -v',
    cargo: 'cargo test --workspace --color never',
  };
  const VALID_MODES = new Set(['legacy', 'targeted', 'regression']);
  const BEFORE_AFTER_VALUES = new Set(['passed', 'assertion_failed', 'unknown', 'not_run']);
  const OUTCOME_VALUES = new Set([
    'fixed',
    'not_reproduced',
    'still_failing',
    'regressed',
    'inconclusive',
    'target_passed',
    'target_failed',
  ]);
  const MODE_LABELS = {
    legacy: 'Standard check (full suite)',
    targeted: 'Targeted tests',
    regression: 'Bug-fix regression proof',
  };
  const MODE_DESCRIPTIONS = {
    targeted:
      'The lead proposes exact test targets. Only selected tests and protected originals run after approval.',
    regression:
      'The lead proposes one regression case. The same test runs on the original commit and the candidate.',
    legacy: '',
  };
  const STATUS_LABELS = {
    passed: 'Passed',
    assertion_failed: 'Assertion failed',
    unknown: 'Unknown',
    not_run: 'Not run',
  };
  const OUTCOME_META = {
    fixed: {
      title: 'Reproduced and fixed',
      tone: 'pass',
      detail:
        'The regression test failed on the original code and now passes on the candidate.',
      next: 'Review the scoped evidence and candidate changes before applying.',
    },
    not_reproduced: {
      title: 'Not reproduced',
      tone: 'fail',
      detail:
        'The test also passes on the original code. This candidate is not shown to fix the bug.',
      next: 'Draft a follow-up test for the missing case before applying.',
    },
    still_failing: {
      title: 'Still failing',
      tone: 'fail',
      detail: 'The regression test fails on both the original code and the candidate.',
      next: 'Use the existing repair flow or revise the regression test.',
    },
    regressed: {
      title: 'Regressed',
      tone: 'fail',
      detail: 'The test passes on the original code but fails on the candidate.',
      next: 'Repair the candidate before applying; this result blocks apply.',
    },
    inconclusive: {
      title: 'Inconclusive',
      tone: 'warn',
      detail:
        'The comparison could not establish a reliable result. Missing dependencies, unsupported output, skips, timeouts or inconsistent conditions are not a fix.',
      next: 'Review the reason, fix the test or environment, then recheck.',
    },
    target_passed: {
      title: 'Target passed',
      tone: 'pass',
      detail: 'Only the selected tests ran. This is not full-suite or regression proof.',
      next: 'Review the scoped evidence and candidate changes before applying.',
    },
    target_failed: {
      title: 'Target failed',
      tone: 'fail',
      detail: 'The selected tests did not pass on the candidate.',
      next: 'Repair the candidate or review the failure details.',
    },
    protected_failed: {
      title: 'Protected tests failed',
      tone: 'fail',
      detail: 'The scoped target passed, but the protected original tests did not.',
      next: 'Repair the regression or restore the protected tests before applying.',
    },
    missing: {
      title: 'Verification evidence missing',
      tone: 'fail',
      detail: 'This task requires verification evidence, but the report is missing or not ready.',
      next: 'Recheck the candidate or review the blocking reasons.',
    },
  };

  function translate(key) {
    if (typeof t === 'function') {
      try {
        const value = t(key);
        if (typeof value === 'string' && value) return value;
      } catch {
        // Fall back to the English source key.
      }
    }
    return key;
  }

  function formatKey(key, values = {}) {
    if (typeof format === 'function') {
      try {
        return format(key, values);
      } catch {
        // Use the local placeholder replacement below.
      }
    }
    return translate(key).replace(/\{(\w+)\}/g, (match, name) =>
      Object.hasOwn(values, name) ? String(values[name]) : match,
    );
  }

  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function clean(value) {
    return text(value).trim();
  }

  function object(value) {
    return value && typeof value === 'object' && !Array.isArray(value) ? value : null;
  }

  function optionalNumber(value) {
    if (value === undefined || value === null || value === '' || typeof value === 'boolean')
      return null;
    const number = Number(value);
    return Number.isFinite(number) && number >= 0 ? number : null;
  }

  // --- Composer mode state ------------------------------------------------

  function verificationState() {
    const root = typeof globalThis !== 'undefined' ? globalThis : null;
    if (!root) return { mode: 'legacy' };
    if (!root.__navoVerificationState || typeof root.__navoVerificationState !== 'object')
      root.__navoVerificationState = { mode: 'legacy' };
    const state = root.__navoVerificationState;
    if (!VALID_MODES.has(state.mode)) state.mode = 'legacy';
    return state;
  }

  function modeAllowed(mode, suite) {
    if (mode === 'targeted') return suite === 'node' || suite === 'cargo';
    if (mode === 'regression') return suite === 'node';
    return mode === 'legacy';
  }

  // Switching away from Node downgrades an unsupported choice instead of
  // silently widening the run to the full suite.
  function normalizeVerificationMode(mode, suite) {
    const value = VALID_MODES.has(mode) ? mode : 'legacy';
    if (modeAllowed(value, suite)) return value;
    if ((value === 'targeted' || value === 'regression') && suite === 'cargo') return 'targeted';
    return 'legacy';
  }

  function verificationModeOptions(suite) {
    const modes = ['legacy'];
    if (suite === 'node' || suite === 'cargo') modes.push('targeted');
    if (suite === 'node') modes.push('regression');
    return modes.map((mode) => ({ value: mode, labelKey: MODE_LABELS[mode] }));
  }

  function getVerificationMode(suite = '') {
    const mode = normalizeVerificationMode(verificationState().mode, suite);
    return mode;
  }

  function setVerificationMode(mode, suite = '') {
    const normalized = normalizeVerificationMode(mode, suite);
    verificationState().mode = normalized;
    return normalized;
  }

  // Only Node and Cargo support the new scoped planning modes. Legacy mode
  // stays absent from the request so older sessions keep their behavior.
  function verificationModeForRequest(suite = '') {
    const mode = getVerificationMode(suite);
    return mode === 'targeted' || mode === 'regression' ? mode : '';
  }

  function verificationModeLabel(mode) {
    return MODE_LABELS[VALID_MODES.has(mode) ? mode : 'legacy'];
  }

  // --- VerificationSpec ---------------------------------------------------

  function normalizeSpec(raw) {
    const value = object(raw);
    if (!value) return null;
    const scopeRaw = clean(value.scope).toLowerCase();
    const scope = scopeRaw === 'suite' || scopeRaw === 'targeted' ? scopeRaw : 'targeted';
    const targets = Array.isArray(value.targets)
      ? value.targets.map(clean).filter(Boolean)
      : [];
    const regressionRaw = object(value.regression);
    const regression = regressionRaw
      ? {
          case_id: clean(regressionRaw.case_id),
          worker_id: clean(regressionRaw.worker_id),
          expected: text(regressionRaw.expected),
          path: clean(regressionRaw.path),
          name: clean(regressionRaw.name),
          new_file: regressionRaw.new_file === true,
        }
      : null;
    return {
      scope,
      targets,
      regression,
      reason: text(value.reason),
      suite: clean(value.suite),
    };
  }

  function cloneSpec(raw) {
    const spec = normalizeSpec(raw);
    if (!spec) return null;
    return {
      scope: spec.scope,
      targets: spec.targets.slice(),
      regression: spec.regression ? { ...spec.regression } : null,
      reason: spec.reason,
      ...(spec.suite ? { suite: spec.suite } : {}),
    };
  }

  function specEqual(left, right) {
    const a = cloneSpec(left);
    const b = cloneSpec(right);
    if (!a && !b) return true;
    if (!a || !b) return false;
    return JSON.stringify(a) === JSON.stringify(b);
  }

  // Node targets must include the regression file; keep both fields in sync
  // before sending the plan patch.
  function canonicalSpec(raw) {
    const spec = cloneSpec(raw);
    if (!spec) return null;
    if (spec.regression && spec.regression.path && !spec.targets.includes(spec.regression.path))
      spec.targets = [...spec.targets, spec.regression.path];
    // The API contract carries only these fields; internal hints stay local.
    return {
      scope: spec.scope,
      targets: spec.targets,
      regression: spec.regression ? { ...spec.regression } : null,
      reason: spec.reason,
    };
  }

  function specSuite(spec, suite = '') {
    if (suite === 'node' || suite === 'cargo' || suite === 'python') return suite;
    const normalized = normalizeSpec(spec);
    if (!normalized) return '';
    if (normalized.suite === 'node' || normalized.suite === 'cargo' || normalized.suite === 'python')
      return normalized.suite;
    if (normalized.regression) return 'node';
    if (normalized.targets.some((target) => target.includes(':'))) return 'cargo';
    return 'node';
  }

  function cargoTargetCommand(target) {
    const index = target.indexOf(':');
    const packageName = index > 0 ? target.slice(0, index).trim() : '';
    const testName = index >= 0 ? target.slice(index + 1).trim() : '';
    if (!packageName || !testName) return '';
    return 'cargo test --locked -p ' + packageName + ' --test ' + testName + ' --color never';
  }

  // Node runs all targeted files in one bundled `node --test` argv. The
  // regression file is always run as part of that bundle, and may be declared
  // in targets or only in the regression block. Duplicates are removed.
  function nodeTargetFiles(spec) {
    const targets = [];
    for (const raw of Array.isArray(spec.targets) ? spec.targets : []) {
      const target = clean(raw);
      if (target && !targets.includes(target)) targets.push(target);
    }
    const regressionPath = clean(spec.regression?.path);
    if (regressionPath && !targets.includes(regressionPath)) targets.push(regressionPath);
    return targets;
  }

  // Returns the exact runner commands shown in the plan preview. Empty or
  // invalid targeted specs return no command; they never preview a full-suite
  // fallback.
  function verificationCommands(spec, suite = '') {
    const normalized = normalizeSpec(spec);
    if (!normalized) return [];
    const runner = specSuite(normalized, suite);
    if (normalized.scope === 'suite') {
      const command = RUNNER_COMMANDS[runner] || RUNNER_COMMANDS.node;
      return [command];
    }
    if (runner === 'python') return [RUNNER_COMMANDS.python];
    if (runner === 'cargo') {
      return normalized.targets.map(cargoTargetCommand).filter(Boolean);
    }
    if (runner === 'node') {
      const targets = nodeTargetFiles(normalized);
      if (!targets.length) return [];
      return [RUNNER_COMMANDS.node + ' ' + targets.join(' ')];
    }
    return [];
  }

  function verificationScopeNote(spec) {
    const normalized = normalizeSpec(spec);
    if (!normalized) return '';
    if (normalized.scope === 'suite') return 'Runs the full test suite command.';
    if (normalized.regression)
      return 'Only selected test files run. The same regression test runs on the original commit and the candidate.';
    return 'Only selected tests will run. The full project test suite will not run.';
  }

  // Estimation mirrors the actual execution plan:
  // - one bundled Node argv for all listed files (or one Cargo target command);
  // - two structured runs of the single regression file (base and candidate);
  // - one optional protected-originals replay only when originals were modified;
  // - each repair round has the same upper bound.
  function verificationRunEstimate(spec, suite = '', repairs = 0) {
    const normalized = normalizeSpec(spec);
    if (!normalized) return null;
    const runner = specSuite(normalized, suite);
    const isSuite = normalized.scope === 'suite';
    const commands = verificationCommands(normalized, runner);
    const targetCommands = commands.length;
    const regressionRuns = !isSuite && normalized.regression ? 2 : 0;
    const protectedReplay = 1;
    const valid = isSuite || targetCommands > 0 || regressionRuns > 0;
    const baseRuns = !valid ? 0 : isSuite ? 1 : targetCommands + regressionRuns;
    const repairLimit = Math.max(0, Math.min(3, Math.trunc(Number(repairs) || 0)));
    const perRepair = baseRuns > 0 ? baseRuns + protectedReplay : 0;
    const maxRuns =
      baseRuns > 0 ? baseRuns + protectedReplay + repairLimit * perRepair : 0;
    return {
      targets:
        runner === 'node' && !isSuite
          ? nodeTargetFiles(normalized).length
          : normalized.targets.length,
      targetCommands,
      regressionRuns,
      protectedReplay,
      optionalReplay: protectedReplay,
      repairs: repairLimit,
      baseRuns,
      maxRuns,
      mayCompileDependencies: runner === 'cargo',
      missingTargets: !isSuite && !valid,
    };
  }

  // --- VerificationReport -------------------------------------------------

  function normalizeStatus(value, fallback = 'unknown') {
    const status = clean(value).toLowerCase();
    return BEFORE_AFTER_VALUES.has(status) ? status : fallback;
  }

  function normalizeCounts(raw, source = null) {
    const value = object(raw) || {};
    const pick = (key) =>
      optionalNumber(value[key] !== undefined ? value[key] : source ? source[key] : undefined);
    const counts = {
      tests: pick('tests'),
      passed: pick('passed'),
      failed: pick('failed'),
      skipped: pick('skipped'),
    };
    return Object.values(counts).some((item) => item !== null) ? counts : null;
  }

  function normalizeReport(raw) {
    const value = object(raw);
    if (!value) return null;
    const outcomeRaw = clean(value.outcome).toLowerCase();
    if (!OUTCOME_VALUES.has(outcomeRaw) && !value.spec) return null;
    const spec = normalizeSpec(value.spec);
    const counts = normalizeCounts(value.counts, value);
    const commandList = Array.isArray(value.commands)
      ? value.commands.map(clean).filter(Boolean)
      : typeof value.command === 'string' && value.command.trim()
        ? [value.command.trim()]
        : [];
    const testSource =
      typeof value.test_source === 'string'
        ? value.test_source
        : typeof value.source === 'string'
          ? value.source
          : '';
    const protectedKnown = typeof value.protected_passed === 'boolean';
    return {
      spec,
      outcome: OUTCOME_VALUES.has(outcomeRaw) ? outcomeRaw : 'inconclusive',
      before: normalizeStatus(value.before),
      after: normalizeStatus(value.after),
      detail: text(value.detail),
      elapsed_ms: optionalNumber(value.elapsed_ms) || 0,
      test_digest: clean(value.test_digest),
      protected_passed: value.protected_passed === true,
      protected_known: protectedKnown,
      counts,
      before_counts: normalizeCounts(value.before_counts),
      after_counts: normalizeCounts(value.after_counts),
      commands: commandList,
      test_source: testSource,
      runner: clean(value.runner),
      updated_at_ms: optionalNumber(value.updated_at_ms),
    };
  }

  // Never trust a mismatched status pair: a "fixed" report needs an assertion
  // failure on the old code and a pass on the candidate.
  function effectiveOutcome(report) {
    if (!report) return 'missing';
    const outcome = report.outcome;
    if (outcome === 'fixed') {
      if (report.before !== 'assertion_failed' || report.after !== 'passed') return 'inconclusive';
      return report.protected_passed === false ? 'protected_failed' : 'fixed';
    }
    if (outcome === 'not_reproduced') {
      return report.before === 'passed' && report.after === 'passed' ? 'not_reproduced' : 'inconclusive';
    }
    if (outcome === 'still_failing') {
      return report.before === 'assertion_failed' && report.after === 'assertion_failed'
        ? 'still_failing'
        : 'inconclusive';
    }
    if (outcome === 'regressed') {
      return report.before === 'passed' && report.after === 'assertion_failed'
        ? 'regressed'
        : 'inconclusive';
    }
    if (outcome === 'target_passed') {
      if (report.protected_passed === false) return 'protected_failed';
      return report.after === 'passed' || report.after === 'not_run'
        ? 'target_passed'
        : 'inconclusive';
    }
    if (outcome === 'target_failed') return 'target_failed';
    return 'inconclusive';
  }

  function verificationApplyBlocked(report, required = false) {
    if (required && !report) return true;
    if (!report) return false;
    const outcome = effectiveOutcome(report);
    if (outcome === 'fixed') return report.protected_passed !== true;
    if (outcome === 'target_passed') return report.protected_passed !== true;
    return true;
  }

  function verificationRequiredFrom(changes, run = null) {
    const data = object(changes) || {};
    if (data.verification && typeof data.verification === 'object') return true;
    if (data.verification_required === true) return true;
    if (object(data.verification_spec) || object(data.plan?.verification)) return true;
    const record = object(run) || {};
    const mode = clean(record.delivery?.verification_mode || record.verification_mode);
    if (mode && mode !== 'legacy') return true;
    if (record.delivery?.verification_required === true) return true;
    if (object(record.plan?.verification) || object(record.plan_review?.verification)) return true;
    if (object(record.verification_spec)) return true;
    if (object(record.verification?.spec)) return true;
    return false;
  }

  function verificationModel(changes, run = null) {
    const data = object(changes) || {};
    const record = object(run) || {};
    const rawReport = object(data.verification) || object(record.verification);
    const report = normalizeReport(rawReport);
    const rawSpec =
      report?.spec ||
      normalizeSpec(
        object(data.verification_spec) ||
          object(record.plan?.verification) ||
          object(record.plan_review?.verification) ||
          object(record.verification_spec) ||
          object(record.verification?.spec) ||
          object(record.delivery?.verification),
      );
    const required = verificationRequiredFrom(data, record);
    if (!required && !report) return null;
    const outcome = report ? effectiveOutcome(report) : 'missing';
    const meta = OUTCOME_META[outcome] || OUTCOME_META.inconclusive;
    const suite = specSuite(rawSpec, clean(record.delivery?.suite || data.suite));
    const commands =
      report?.commands?.length ? report.commands : rawSpec ? verificationCommands(rawSpec, suite) : [];
    const scoped =
      rawSpec?.scope === 'targeted' || !!rawSpec?.regression || outcome === 'target_passed';
    const blockApply = verificationApplyBlocked(report, required);
    return {
      spec: rawSpec,
      report,
      required,
      outcome,
      rawOutcome: report?.outcome || '',
      titleKey: meta.title,
      title: meta.title,
      tone: meta.tone,
      detail: report?.detail || meta.detail,
      next: meta.next,
      scopeNote: rawSpec ? verificationScopeNote(rawSpec) : '',
      commands,
      scoped,
      blockApply,
      protectedPassed: report ? report.protected_passed === true : false,
      protectedKnown: report ? report.protected_known : false,
      before: report?.before || '',
      after: report?.after || '',
      elapsedMs: report?.elapsed_ms || 0,
      testDigest: report?.test_digest || '',
      counts: report?.counts || null,
      beforeCounts: report?.before_counts || null,
      afterCounts: report?.after_counts || null,
      source: report?.test_source || '',
      suite,
      canDraftFollowup: outcome === 'not_reproduced',
    };
  }

  function applyStatusLabel(status) {
    return translate(STATUS_LABELS[status] || 'Unknown');
  }

  function formatDuration(ms) {
    const value = Math.max(0, Number(ms) || 0);
    return (value / 1000).toFixed(2) + ' s';
  }

  function formatBytes(bytes) {
    const value = optionalNumber(bytes);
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

  // --- Evidence rendering -------------------------------------------------

  function make(tag, cls, value, parent) {
    if (typeof document === 'undefined' || typeof document.createElement !== 'function')
      return null;
    const item = document.createElement(tag);
    if (cls) item.className = cls;
    if (value !== undefined && value !== null && value !== '') item.textContent = String(value);
    if (parent) {
      if (typeof parent.append === 'function') parent.append(item);
      else if (typeof parent.appendChild === 'function') parent.appendChild(item);
    }
    return item;
  }

  function makeButton(label, cls, onClick) {
    const button = make('button', cls, label);
    if (!button) return null;
    button.type = 'button';
    if (typeof onClick === 'function') button.onclick = onClick;
    return button;
  }

  function appendButton(parent, button) {
    if (!parent || !button) return;
    if (typeof parent.append === 'function') parent.append(button);
    else if (typeof parent.appendChild === 'function') parent.appendChild(button);
  }

  function countRow(label, counts) {
    if (!counts) return '';
    const parts = [];
    for (const key of ['tests', 'passed', 'failed', 'skipped']) {
      if (counts[key] !== null && counts[key] !== undefined)
        parts.push(formatKey('{n} ' + key, { n: counts[key] }));
    }
    return parts.length ? label + ': ' + parts.join(' · ') : '';
  }

  function commandsBox(parent, commands, label = 'Commands') {
    if (!Array.isArray(commands) || !commands.length) return null;
    const details = make('details', 'verificationCommands', '', parent);
    make('summary', '', translate(label), details);
    for (const command of commands) make('code', 'verificationCommand', command, details);
    return details;
  }

  // Renders one scoped verification block. Callers pass callbacks so the same
  // block works inside the delivery card and the patch review dialog.
  function renderReport(parent, model, options = {}) {
    if (!parent || !model) return null;
    const box = make('section', 'verificationEvidence', '', parent);
    if (!box) return null;
    box.dataset.outcome = model.outcome;
    box.dataset.tone = model.tone || '';
    const head = make('div', 'verificationEvidenceHead', '', box);
    make('strong', 'verificationTitle', translate('Verification evidence'), head);
    const badge = make('span', 'verificationBadge', translate(model.titleKey), head);
    badge.dataset.outcome = model.outcome;
    if (model.spec) {
      const scopeBadge = make(
        'span',
        'verificationScope',
        model.spec.scope === 'suite'
          ? translate('Full test suite')
          : model.spec.regression
            ? translate('Regression comparison')
            : translate('Selected tests only'),
        head,
      );
      scopeBadge.dataset.scope = model.spec.scope;
    }
    if (model.scopeNote) make('div', 'verificationScopeNote', translate(model.scopeNote), box);
    if (model.outcome === 'missing') {
      make('div', 'verificationDetail', translate(model.detail), box);
      make('div', 'verificationNext', translate(model.next), box);
      if (typeof options.onRecheck === 'function') {
        const button = makeButton(translate('Recheck candidate'), 'verificationRecheck', () =>
          options.onRecheck(model),
        );
        appendButton(box, button);
      }
      return box;
    }
    const report = model.report || {};
    const spec = model.spec || report.spec || null;
    if (spec?.regression) {
      const reg = spec.regression;
      const caseBox = make('div', 'verificationCase', '', box);
      const title = [reg.path, reg.name || reg.case_id].filter(Boolean).join(' · ');
      if (title) make('code', 'verificationCaseName', title, caseBox);
      if (reg.expected)
        make('div', 'verificationExpected', formatKey('Expected: {text}', { text: reg.expected }), caseBox);
      const worker =
        typeof options.nameFor === 'function'
          ? options.nameFor(reg.worker_id)
          : reg.worker_id;
      if (worker)
        make('div', 'verificationMember', formatKey('Member: {name}', { name: worker }), caseBox);
      if (reg.new_file) make('div', 'verificationNote', translate('New test file'), caseBox);
    }
    const outcome = model.outcome;
    const grid = make('div', 'verificationGrid', '', box);
    if (spec?.regression || model.before !== 'not_run' || model.after !== 'not_run') {
      const rows = [
        ['Original code', model.before || 'unknown'],
        ['Candidate', model.after || 'unknown'],
      ];
      for (const [caption, status] of rows) {
        const cell = make('div', 'verificationCell', '', grid);
        make('span', 'verificationCellLabel', translate(caption), cell);
        const value = make('strong', 'verificationCellValue', applyStatusLabel(status), cell);
        value.dataset.status = status;
      }
      const protectedCell = make('div', 'verificationCell', '', grid);
      make('span', 'verificationCellLabel', translate('Protected original tests'), protectedCell);
      const protectedValue = make(
        'strong',
        'verificationCellValue',
        !model.protectedKnown
          ? translate('Unknown')
          : model.protectedPassed
            ? translate('Passed')
            : translate('Did not pass'),
        protectedCell,
      );
      protectedValue.dataset.passed = model.protectedKnown ? String(model.protectedPassed) : '';
    }
    if (model.counts) {
      const counts = countRow(translate('Test counts'), model.counts);
      if (counts) make('div', 'verificationCounts', counts, box);
    } else if (outcome === 'target_passed' || outcome === 'target_failed') {
      make('div', 'verificationCounts', translate('Test counts unavailable.'), box);
    }
    if (model.detail) make('div', 'verificationDetail', translate(model.detail), box);
    if (outcome === 'fixed' && model.protectedPassed)
      make(
        'div',
        'verificationProtected',
        translate('Existing protected behavior passed.'),
        box,
      );
    const meta = [];
    if (model.elapsedMs) meta.push(formatDuration(model.elapsedMs));
    if (model.testDigest)
      meta.push(formatKey('Test digest: {digest}', { digest: model.testDigest.slice(0, 12) }));
    if (meta.length) make('div', 'verificationMeta', meta.join(' · '), box);
    if (model.commands.length) commandsBox(box, model.commands);
    if (model.source) {
      const sourceDetails = make('details', 'verificationSource', '', box);
      make('summary', '', translate('Test source'), sourceDetails);
      make('pre', 'verificationTestSource', model.source, sourceDetails);
    }
    if (model.next) make('div', 'verificationNext', translate(model.next), box);
    if (model.canDraftFollowup) {
      const actions = make('div', 'verificationActions', '', box);
      if (typeof options.onDraftFollowup === 'function') {
        const button = makeButton(
          translate('Draft follow-up test'),
          'verificationDraftFollowup',
          () => options.onDraftFollowup(model),
        );
        appendButton(actions, button);
      }
      make(
        'div',
        'verificationDraftNote',
        translate('Creates an editable draft. Nothing is sent automatically.'),
        actions,
      );
    }
    if (typeof options.onRecheck === 'function') {
      const actions = box.querySelector?.('.verificationActions') || make('div', 'verificationActions', '', box);
      const button = makeButton(translate('Recheck candidate'), 'verificationRecheck', () =>
        options.onRecheck(model),
      );
      appendButton(actions, button);
    }
    return box;
  }

  // --- Follow-up draft ----------------------------------------------------

  function workerDisplayName(id, run = null) {
    const cleanId = clean(id);
    if (!cleanId) return '';
    if (typeof profile === 'function') {
      try {
        const person = profile(cleanId);
        if (person && clean(person.name)) return clean(person.name);
      } catch {
        // Fall back to recorded names.
      }
    }
    const team = [run?.assignment?.lead, run?.assignment?.reviewer, ...(run?.assignment?.workers || [])];
    for (const person of team) {
      if (person && clean(person.id) === cleanId && clean(person.name)) return clean(person.name);
    }
    return cleanId;
  }

  // Collects regression details from every place a report or model can nest
  // the spec, so draft generation works for both flat and nested payloads.
  function followupRegression(model, run) {
    const report = object(model?.report);
    const specCandidates = [
      object(model?.spec),
      object(report?.spec),
      object(model?.verification_spec),
      object(report?.verification_spec),
      object(model?.spec?.verification),
      object(report?.spec?.verification),
      object(report?.verification),
    ].filter(Boolean);
    const regressionCandidates = [
      ...specCandidates.map((item) => object(item.regression)),
      object(model?.regression),
      object(report?.regression),
    ].filter(Boolean);

    const pick = (field) => {
      for (const candidate of regressionCandidates) {
        const value = clean(candidate[field]);
        if (value) return value;
      }
      return '';
    };
    const reg = {
      case_id: pick('case_id'),
      worker_id: pick('worker_id'),
      expected: text(pick('expected')),
      path: pick('path'),
      name: pick('name'),
      new_file: regressionCandidates.some((candidate) => candidate.new_file === true),
    };
    if (!reg.path) {
      for (const candidate of specCandidates) {
        if (Array.isArray(candidate.targets)) {
          const target = candidate.targets.map(clean).find(Boolean);
          if (target) {
            reg.path = target;
            break;
          }
        }
      }
    }
    if (!reg.worker_id) {
      const assignment = object(run?.assignment);
      const lead = object(assignment?.lead);
      const workers = Array.isArray(assignment?.workers) ? assignment.workers : [];
      const fallback = lead?.id || object(workers[0])?.id || '';
      reg.worker_id = clean(fallback);
    }
    return reg;
  }

  // Produces an editable prompt for the missing case. It never sends a model
  // call and never switches provider.
  function verificationFollowupDraft(model, run = null) {
    const reg = followupRegression(model, run);
    const member = workerDisplayName(reg.worker_id, run) || reg.worker_id || '';
    const lines = [
      translate(
        'Add or strengthen one regression test for the missing case. Keep existing tests unchanged.',
      ),
    ];
    if (reg.expected) lines.push(formatKey('Expected behavior: {text}', { text: reg.expected }));
    if (reg.path) lines.push(formatKey('Test file: {path}', { path: reg.path }));
    if (reg.name || reg.case_id)
      lines.push(formatKey('Test case: {name}', { name: reg.name || reg.case_id }));
    if (member) lines.push(formatKey('Assigned member: {name}', { name: member }));
    if (model?.detail) lines.push(formatKey('Gap: {reason}', { reason: model.detail }));
    lines.push(
      translate(
        'Make the new test fail on the original code before changing the implementation, then verify the candidate.',
      ),
    );
    return lines.join('\n');
  }

  function draftVerificationFollowup(run, model) {
    const host =
      typeof globalThis !== 'undefined' && globalThis ? globalThis : null;
    try {
      if (typeof busy !== 'undefined' && busy) return false;
      if (typeof active === 'function' && typeof current !== 'undefined' && active(current))
        return false;
      if (typeof task === 'undefined' || !task) return false;
      const refs =
        typeof references !== 'undefined' && Array.isArray(references) ? references : [];
      if (task.value.trim() || refs.length) {
        if (typeof warn === 'function')
          warn(translate('Finish or clear your draft first.'));
        return false;
      }
      task.value = verificationFollowupDraft(model, run);
      if (typeof saveDraft === 'function') saveDraft();
      if (typeof task.focus === 'function') task.focus();
      if (typeof log !== 'undefined' && log && typeof log.scrollHeight === 'number')
        log.scrollTop = log.scrollHeight;
      if (typeof warn === 'function')
        warn(translate('Draft created. Review it before sending.'));
      return true;
    } catch {
      // Keep the draft action non-fatal in isolated hosts.
      return false;
    }
  }

  const exported = {
    RUNNER_COMMANDS,
    VALID_MODES,
    MODE_LABELS,
    MODE_DESCRIPTIONS,
    MODE_DESCRIPTION_KEYS: MODE_DESCRIPTIONS,
    OUTCOME_META,
    verificationState,
    modeAllowed,
    normalizeVerificationMode,
    verificationModeOptions,
    getVerificationMode,
    setVerificationMode,
    verificationModeForRequest,
    verificationModeLabel,
    normalizeSpec,
    cloneSpec,
    specEqual,
    canonicalSpec,
    specSuite,
    verificationCommands,
    verificationScopeNote,
    verificationRunEstimate,
    normalizeStatus,
    normalizeReport,
    effectiveOutcome,
    verificationApplyBlocked,
    verificationRequiredFrom,
    verificationModel,
    applyStatusLabel,
    formatDuration,
    formatBytes,
    renderReport,
    verificationFollowupDraft,
    draftVerificationFollowup,
    workerDisplayName,
  };

  if (typeof globalThis !== 'undefined') globalThis.Verification = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})();
