// Pure models for local change checks (Navo 0.7.0).
//
// This module owns snapshot normalization, safe input validation, result
// classification and the minimal Markdown summary. It never touches the DOM,
// never evaluates user input and never persists sample arguments or values.
(function (root) {
  'use strict';

  const SUITES = ['node', 'cargo'];
  const NODE_MODES = ['regression', 'sample'];
  const CARGO_MODES = ['targeted'];
  const ACTIVE_STATUSES = ['queued', 'preparing', 'running', 'cleaning'];
  const TERMINAL_STATUSES = ['completed', 'failed', 'cancelled', 'interrupted'];
  const BEFORE_AFTER = ['passed', 'assertion_failed', 'not_run', 'unknown'];
  const OUTCOMES = [
    'fixed',
    'sample_only',
    'not_reproduced',
    'still_failing',
    'regressed',
    'inconclusive',
    'target_passed',
    'target_failed',
    'protected_failed',
  ];
  const MAX_JSON_CHARS = 16384;
  const MAX_JSON_DEPTH = 16;
  const MAX_PATH_LENGTH = 512;
  const MAX_TEST_NAME = 300;
  const MAX_GUARDS = 64;
  const MAX_SAMPLE_MODULES = 512;
  const SOURCES = ['worktree', 'index'];
  const MATCH_STATUSES = [
    'unchanged_head',
    'matched',
    'tree_changed',
    'base_changed',
    'unsupported',
  ];
  const MATCH_META = {
    unchanged_head: {
      titleKey: 'No new commit yet',
      detailKey: 'HEAD is still the baseline. Commit the staged changes first.',
      tone: 'warn',
    },
    matched: {
      titleKey: 'Commit matches the verified staged version',
      detailKey:
        'The latest commit has the same full file tree and parent as the verified staged version.',
      tone: 'pass',
    },
    tree_changed: {
      titleKey: 'Commit contains different content',
      detailKey:
        'The commit tree differs from the verified staged version. Do not cite this verification for that commit.',
      tone: 'fail',
    },
    base_changed: {
      titleKey: 'Content matches, different base',
      detailKey:
        'The file tree matches, but the commit parent is not the original baseline. Fix proof is not inherited.',
      tone: 'warn',
    },
    unsupported: {
      titleKey: 'Cannot check this commit directly',
      detailKey:
        'Merges, rewritten history, missing baseline or unsupported tree formats cannot be matched.',
      tone: 'warn',
    },
  };

  const STATUS_KEYS = {
    queued: 'Queued',
    preparing: 'Preparing temporary copies',
    running: 'Running selected tests',
    cleaning: 'Cleaning up temporary copies',
    completed: 'Completed',
    failed: 'Failed',
    cancelled: 'Cancelled',
    interrupted: 'Interrupted',
  };
  const STATUS_TEXT_KEYS = {
    passed: 'Passed',
    assertion_failed: 'Assertion failed',
    not_run: 'Not run',
    unknown: 'Unknown',
  };
  const OUTCOME_META = {
    fixed: {
      titleKey: 'Reproduced and fixed',
      tone: 'pass',
      detailKey: 'The case failed on HEAD and passes with your local changes.',
      nextKey:
        'Review the result and copy the summary after confirming the snapshot still matches.',
    },
    sample_only: {
      titleKey: 'Sample changed from failing to passing',
      tone: 'warn',
      detailKey:
        'Only the sample changed from failing to passing. Other project behavior was not checked.',
      nextKey: 'Add or select protected tests to verify existing behavior.',
    },
    not_reproduced: {
      titleKey: 'Not reproduced',
      tone: 'warn',
      detailKey: 'The case also passed on HEAD. Check the selected input, test name or assertion.',
      nextKey: 'Adjust the test or sample, then verify again.',
    },
    still_failing: {
      titleKey: 'Still failing',
      tone: 'fail',
      detailKey: 'The case fails on both HEAD and your local changes.',
      nextKey: 'Review the failure detail in your editor, then verify again.',
    },
    regressed: {
      titleKey: 'Regressed',
      tone: 'fail',
      detailKey: 'The case passed on HEAD but fails with your local changes.',
      nextKey: 'Fix the regression before committing.',
    },
    inconclusive: {
      titleKey: 'Inconclusive',
      tone: 'warn',
      detailKey:
        'The comparison could not establish a reliable result. Missing dependencies, skips, timeouts, export errors and inconsistent conditions are not a fix.',
      nextKey: 'Review the reason, adjust the selection, then verify again.',
    },
    target_passed: {
      titleKey: 'Target passed',
      tone: 'pass',
      detailKey:
        'Only the selected target ran on the current snapshot. No before/after comparison was made.',
      nextKey: 'This is a targeted result, not proof that a fix works.',
    },
    target_failed: {
      titleKey: 'Target failed',
      tone: 'fail',
      detailKey: 'The selected target did not pass on the current snapshot.',
      nextKey: 'Review the detail or run the target again after editing.',
    },
    protected_failed: {
      titleKey: 'Protected tests failed',
      tone: 'fail',
      detailKey: 'The case passed, but one or more protected tests failed on your local changes.',
      nextKey: 'Fix the failing protected test before committing.',
    },
  };
  // Backend result details that only restate the localized outcome sentence.
  // They are omitted to avoid showing the same conclusion twice, especially
  // as untranslated English text in the Chinese UI.
  const REDUNDANT_RESULT_DETAILS = [
    'The case failed on the base revision and passed on the candidate, and all protective tests passed.',
    'The case failed on the base revision and passed on the candidate; no protective tests were selected, so only this case is verified.',
    'The case passed on both the base revision and the candidate; the issue is not reproduced.',
    'The case failed on both the base revision and the candidate.',
    'The case passed on the base revision but failed on the candidate.',
    'The comparison was inconclusive; the case could not be evaluated on both revisions.',
    'The selected Cargo target passed.',
    'The selected Cargo target failed.',
  ];
  const SUCCESS_OUTCOMES = ['fixed', 'sample_only', 'target_passed'];

  function translate(key) {
    try {
      // The app bundle declares `t` as a top-level lexical binding, so it is
      // reachable by identifier but is not a property of globalThis.
      const translateFn =
        typeof t === 'function' ? t : root && typeof root.t === 'function' ? root.t : null;
      if (translateFn) {
        const value = translateFn(key);
        if (typeof value === 'string' && value) return value;
      }
    } catch {
      // Fall back to the English source key.
    }
    return key;
  }

  function formatKey(key, values = {}) {
    const template = translate(key);
    return template.replace(/\{(\w+)\}/g, (match, name) =>
      Object.hasOwn(values, name) ? String(values[name]) : match,
    );
  }

  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function clean(value) {
    return text(value).trim();
  }

  function isObject(value) {
    return !!value && typeof value === 'object' && !Array.isArray(value);
  }

  function stringList(value, limit = 1000) {
    if (!Array.isArray(value)) return [];
    const out = [];
    for (const item of value) {
      if (typeof item !== 'string') continue;
      const next = item.trim();
      if (next && !out.includes(next)) out.push(next);
      if (out.length >= limit) break;
    }
    return out;
  }

  function nonNegativeInt(value) {
    const number = Number(value);
    if (!Number.isFinite(number) || number < 0) return null;
    return Math.trunc(number);
  }

  // --- Snapshot and API normalization -------------------------------------

  function normalizeSource(raw) {
    const value = clean(raw).toLowerCase();
    return SOURCES.includes(value) ? value : 'worktree';
  }

  function cleanOid(raw) {
    const value = clean(raw).toLowerCase();
    return /^[a-f0-9]{40,64}$/.test(value) ? value : '';
  }

  function normalizeComparison(raw) {
    if (!isObject(raw)) {
      return {
        worktree_only: [],
        index_only: [],
        different: [],
        identical: false,
        unavailable: '',
        available: false,
      };
    }
    const unavailable = clean(raw.unavailable);
    const worktreeOnly = stringList(raw.worktree_only).filter(
      (path) => safeRelativePath(path) === path,
    );
    const indexOnly = stringList(raw.index_only).filter((path) => safeRelativePath(path) === path);
    const different = stringList(raw.different).filter((path) => safeRelativePath(path) === path);
    const identical =
      raw.identical === true &&
      !unavailable &&
      !worktreeOnly.length &&
      !indexOnly.length &&
      !different.length;
    // An unavailable comparison (for example because Git or a scan failed)
    // must never render as an empty list of differences.
    const available = !unavailable;
    return {
      worktree_only: available ? worktreeOnly : [],
      index_only: available ? indexOnly : [],
      different: available ? different : [],
      identical: available && identical,
      unavailable,
      available,
    };
  }

  const DIFF_KINDS = ['context', 'add', 'remove'];
  const DIFF_SIDES = ['head', 'worktree', 'index'];
  const MAX_DIFF_LINES = 200;

  function normalizePreviewDiff(raw) {
    if (!isObject(raw)) return null;
    const path = clean(raw.path);
    if (!path || safeRelativePath(path) !== path) return null;
    const category = ['worktree_only', 'index_only', 'different'].includes(
      clean(raw.category).toLowerCase(),
    )
      ? clean(raw.category).toLowerCase()
      : '';
    const left = DIFF_SIDES.includes(clean(raw.left).toLowerCase())
      ? clean(raw.left).toLowerCase()
      : '';
    const right = DIFF_SIDES.includes(clean(raw.right).toLowerCase())
      ? clean(raw.right).toLowerCase()
      : '';
    const lines = (Array.isArray(raw.lines) ? raw.lines : [])
      .slice(0, MAX_DIFF_LINES)
      .filter(isObject)
      .map((line) => ({
        kind: DIFF_KINDS.includes(clean(line.kind).toLowerCase())
          ? clean(line.kind).toLowerCase()
          : 'context',
        old_line: nonNegativeInt(line.old_line),
        new_line: nonNegativeInt(line.new_line),
        text: text(line.text)
          .replace(/[\u0000-\u0008\u000b-\u001f\u007f]/g, '')
          .slice(0, 1000),
      }));
    return {
      path,
      category,
      left,
      right,
      lines,
      truncated: raw.truncated === true,
      binary: raw.binary === true,
      unavailable: clean(raw.unavailable).slice(0, 400),
    };
  }

  // A counterpart report is comparable only when both runs verified the same
  // baseline, suite, targets and exact selection (case/sample) digests.
  function comparableCounterpart(report, list) {
    if (!report || !report.id || report.status !== 'completed' || !report.result) return null;
    if (!report.selection_digest) return null;
    const current = normalizeReport(report);
    const conditionDigest =
      current.replay?.condition_digest || current.replay_condition_digest || '';
    // selection_digest alone cannot prove the test file bytes are identical.
    if (!conditionDigest) return null;
    const otherSource = normalizeSource(current.source) === 'index' ? 'worktree' : 'index';
    const rows = Array.isArray(list) ? list : [];
    const sameTargets = (left, right) =>
      Array.isArray(left) &&
      Array.isArray(right) &&
      left.length === right.length &&
      left.every((item, index) => item === right[index]);
    return (
      rows.find((raw) => {
        if (!raw || !raw.id || raw.id === current.id) return false;
        const row = normalizeReport(raw);
        const rowDigest = row.replay?.condition_digest || row.replay_condition_digest || '';
        return (
          row.status === 'completed' &&
          row.result &&
          normalizeSource(row.source) === otherSource &&
          row.head &&
          row.head === current.head &&
          row.selection_digest &&
          row.selection_digest === current.selection_digest &&
          rowDigest &&
          rowDigest === conditionDigest &&
          row.suite === current.suite &&
          sameTargets(row.targets, current.targets)
        );
      }) || null
    );
  }

  const REPLAY_RESULT_TEXT = {
    proven: [
      'Fix verified with the original conditions',
      'The same named test and all selected protected tests failed on the original report and now pass on this version.',
    ],
    case_passed: [
      'Original test case passed',
      'The original test case passes on this version. No protected tests were selected, so only this case is verified.',
    ],
    still_failing: [
      'Still failing with the original conditions',
      'The same named test still fails on this version.',
    ],
    protected_failed: [
      'Protected tests failed',
      'The named test did not establish a verified fix because protected tests failed.',
    ],
    regressed: ['Case regressed', 'The case passed on the baseline but failed on this version.'],
    not_run: [
      'Replay did not run the test',
      'No compatible test verdict was produced for this replay, so the result cannot be compared.',
    ],
    not_original_failure: [
      'Original report was not an explicit failure',
      'Replay evidence only applies when the first report shows an explicit assertion failure under the same condition.',
    ],
    incomplete: [
      'Replay evidence is incomplete',
      'The original report for this saved condition is not available in the loaded history.',
    ],
  };

  function replayEvidenceModel(report, list) {
    const current = normalizeReport(report);
    if (!current.replay || current.status !== 'completed' || !current.result) return null;
    const rows = Array.isArray(list) ? list.map(normalizeReport) : [];
    const rootId = current.replay.root_report_id;
    const root = rows.find((row) => row.id === rootId) || (rootId === current.id ? current : null);
    const meta = (key, extra = {}) => {
      const [titleKey, detailKey] = REPLAY_RESULT_TEXT[key];
      return { status: key, tone: toneFor(key), titleKey, detailKey, ...extra };
    };
    if (!root || !root.replay || root.replay.condition_digest !== current.replay.condition_digest) {
      return meta('incomplete', { rootId });
    }
    if (root.status !== 'completed' || !root.result)
      return meta('not_original_failure', { rootId });
    const originalOutcome = effectiveOutcome(root.result);
    const explicitFailure =
      originalOutcome === 'still_failing' &&
      root.result.before === 'assertion_failed' &&
      root.result.after === 'assertion_failed' &&
      root.result.protected_passed !== false &&
      !root.cleanup_error;
    if (!explicitFailure) return meta('not_original_failure', { rootId });
    const outcome = effectiveOutcome(current.result);
    const protectedCount = current.replay.protected.length;
    const currentClean = !current.cleanup_error;
    if ((outcome === 'fixed' || outcome === 'sample_only') && currentClean) {
      if (protectedCount > 0 && current.result.protected_passed === true)
        return meta('proven', { rootId, protectedCount });
      if (protectedCount === 0 && current.result.protected_passed !== false)
        return meta('case_passed', { rootId, protectedCount });
      return meta('protected_failed', { rootId, protectedCount });
    }
    if (outcome === 'still_failing') return meta('still_failing', { rootId, protectedCount });
    if (outcome === 'protected_failed') return meta('protected_failed', { rootId, protectedCount });
    if (outcome === 'regressed') return meta('regressed', { rootId, protectedCount });
    return meta('not_run', { rootId, protectedCount });
  }

  function toneFor(key) {
    if (key === 'proven' || key === 'case_passed') return 'pass';
    if (key === 'still_failing' || key === 'protected_failed' || key === 'regressed') return 'fail';
    return 'warn';
  }

  function replayDifferenceText(diff) {
    const value = isObject(diff) ? diff : {};
    const path = safeRelativePath(value.path) || '';
    switch (clean(value.kind).toLowerCase()) {
      case 'baseline_changed':
        return translate('The baseline commit changed since the recorded condition.');
      case 'runner_changed':
        return translate('The test runner version changed since the recorded condition.');
      case 'runner_unavailable':
        return translate('The test runner version cannot be read now.');
      case 'case_changed':
        return formatKey('The test file content changed since the recorded condition: {path}', {
          path,
        });
      case 'case_missing':
        return formatKey('The test file is missing from this version: {path}', { path });
      case 'case_unreadable':
        return formatKey('The test file cannot be read in this version: {path}', { path });
      case 'protected_changed':
        return formatKey('A protected test file changed since the recorded condition: {path}', {
          path,
        });
      case 'protected_missing':
        return formatKey('A protected test file is missing from this version: {path}', { path });
      case 'protected_unreadable':
        return formatKey('A protected test file cannot be read in this version: {path}', { path });
      case 'no_condition':
        return translate('This report has no saved replay condition.');
      case 'condition_invalid':
        return translate('The saved replay condition is invalid.');
      case 'blocked':
        return translate('Some files are blocked or excluded in this version.');
      default:
        return translate('Replay conditions no longer match this version.');
    }
  }

  function normalizeCommitMatch(raw) {
    if (!isObject(raw)) return null;
    const statusRaw = clean(raw.status).toLowerCase();
    const status = MATCH_STATUSES.includes(statusRaw) ? statusRaw : 'unsupported';
    return {
      status,
      commit: clean(raw.commit).slice(0, 128),
      base: clean(raw.base).slice(0, 128),
      tree_matches: raw.tree_matches === true,
      parent_matches: raw.parent_matches === true,
      changed_paths: stringList(raw.changed_paths)
        .filter((path) => safeRelativePath(path) === path)
        .slice(0, 500),
    };
  }

  function matchStatusModel(status) {
    const key = clean(status).toLowerCase();
    const meta = MATCH_META[key] || MATCH_META.unsupported;
    return {
      status: MATCH_STATUSES.includes(key) ? key : 'unsupported',
      titleKey: meta.titleKey,
      detailKey: meta.detailKey,
      tone: meta.tone,
    };
  }

  // Only saved staged-area reports with a verified tree can be matched against
  // the latest commit. Legacy worktree reports never qualify.
  function commitMatchEligible(report) {
    if (!isObject(report)) return false;
    if (clean(report.status).toLowerCase() !== 'completed') return false;
    if (!isObject(report.result)) return false;
    if (normalizeSource(report.source) !== 'index') return false;
    if (report.source_recorded === false) return false;
    return !!clean(report.verified_tree);
  }

  function normalizeSnapshot(raw) {
    const value = isObject(raw) ? raw : {};
    return {
      head: clean(value.head),
      fingerprint: clean(value.fingerprint),
      staged: stringList(value.staged),
      unstaged: stringList(value.unstaged),
      untracked: stringList(value.untracked),
      partial: stringList(value.partial),
      changed: stringList(value.changed),
      tests: stringList(value.tests, MAX_SAMPLE_MODULES),
      modules: stringList(value.modules, MAX_SAMPLE_MODULES),
      blocked: stringList(value.blocked),
      estimated_bytes: nonNegativeInt(value.estimated_bytes) || 0,
    };
  }

  function normalizePreview(raw) {
    const value = isObject(raw) ? raw : {};
    const snapshot = normalizeSnapshot(value);
    const suggestedTargets = stringList(value.suggested_targets).filter(
      (path) => safeRelativePath(path) === path,
    );
    const caseRaw = isObject(value.suggested_case) ? value.suggested_case : null;
    const casePath = caseRaw ? safeRelativePath(caseRaw.path) : '';
    const caseName = caseRaw ? clean(caseRaw.name) : '';
    const suggestedCase =
      casePath && !hasControl(caseName)
        ? { path: casePath, name: caseName.slice(0, MAX_TEST_NAME) }
        : null;
    return {
      ...snapshot,
      preview_id: clean(value.preview_id),
      source: normalizeSource(value.source),
      source_recorded: SOURCES.includes(clean(value.source).toLowerCase()),
      comparison: normalizeComparison(value.comparison),
      replay: normalizeReplayPreview(value.replay),
      free_bytes:
        value.free_bytes === null || value.free_bytes === undefined
          ? null
          : nonNegativeInt(value.free_bytes),
      suggested_targets: suggestedTargets,
      suggested_case: suggestedCase,
    };
  }

  function normalizeResult(raw) {
    const value = isObject(raw) ? raw : null;
    if (!value) return null;
    const outcomeRaw = clean(value.outcome).toLowerCase();
    const before = BEFORE_AFTER.includes(clean(value.before)) ? clean(value.before) : 'unknown';
    const after = BEFORE_AFTER.includes(clean(value.after)) ? clean(value.after) : 'unknown';
    let protectedPassed = null;
    if (typeof value.protected_passed === 'boolean') protectedPassed = value.protected_passed;
    return {
      outcome: OUTCOMES.includes(outcomeRaw) ? outcomeRaw : 'inconclusive',
      before,
      after,
      protected_passed: protectedPassed,
      tests: nonNegativeInt(value.tests) || 0,
      elapsed_ms: nonNegativeInt(value.elapsed_ms) || 0,
      detail: clean(value.detail).slice(0, 2000),
    };
  }

  function validHex(value, lengths) {
    const raw = clean(value).toLowerCase();
    return lengths.includes(raw.length) && /^[a-f0-9]+$/.test(raw) ? raw : '';
  }

  function normalizeReplayCondition(raw) {
    if (!isObject(raw)) return null;
    const version = nonNegativeInt(raw.version);
    const baseHead = validHex(raw.base_head, [40, 64]);
    const digest = validHex(raw.condition_digest, [64]);
    const caseSha = validHex(raw.case_sha256, [64]);
    const runner = clean(raw.runner).toLowerCase();
    const runnerVersion = text(raw.runner_version).trim().slice(0, 80);
    const casePath = clean(raw.case_path);
    const caseName = typeof raw.case_name === 'string' ? raw.case_name : '';
    const rootId = clean(raw.root_report_id).slice(0, 64);
    const previousRaw = clean(raw.previous_report_id).slice(0, 64);
    if (
      version === null ||
      version < 1 ||
      !baseHead ||
      !digest ||
      !caseSha ||
      runner !== 'node' ||
      !runnerVersion ||
      hasControl(runnerVersion) ||
      safeRelativePath(casePath) !== casePath ||
      !caseName ||
      caseName.length > 300 ||
      hasControl(caseName) ||
      !rootId ||
      hasControl(rootId)
    )
      return null;
    const protectedRaw = Array.isArray(raw.protected) ? raw.protected.slice(0, 64) : [];
    const protectedFiles = [];
    for (const item of protectedRaw) {
      if (!isObject(item)) return null;
      const path = clean(item.path);
      const sha = validHex(item.sha256, [64]);
      if (!path || safeRelativePath(path) !== path || !sha) return null;
      if (path === casePath || protectedFiles.some((entry) => entry.path === path)) return null;
      protectedFiles.push({ path, sha256: sha });
    }
    return {
      version,
      condition_digest: digest,
      root_report_id: rootId,
      previous_report_id: previousRaw && !hasControl(previousRaw) ? previousRaw : null,
      base_head: baseHead,
      runner,
      runner_version: runnerVersion,
      case_path: casePath,
      case_name: caseName,
      case_sha256: caseSha,
      protected: protectedFiles,
    };
  }

  function normalizeReplaySelection(raw) {
    if (!isObject(raw)) return null;
    if (clean(raw.suite).toLowerCase() !== 'node') return null;
    if (!isObject(raw.regression)) return null;
    const path = clean(raw.regression.path);
    const name = typeof raw.regression.name === 'string' ? raw.regression.name : '';
    if (!path || safeRelativePath(path) !== path) return null;
    if (!name.trim() || name.length > 300 || hasControl(name)) return null;
    const targets = [];
    for (const item of stringList(raw.targets, MAX_GUARDS)) {
      const target = safeRelativePath(item);
      if (!target || target !== item || target === path || targets.includes(target)) return null;
      targets.push(target);
    }
    return {
      suite: 'node',
      targets,
      regression: { path, name },
      sample: null,
    };
  }

  function normalizeReplayDifference(raw) {
    if (!isObject(raw)) return null;
    const kind = clean(raw.kind).toLowerCase().slice(0, 64);
    if (!kind || !/^[a-z_]+$/.test(kind)) return null;
    const path = clean(raw.path);
    return {
      kind,
      path: path && safeRelativePath(path) === path ? path : '',
      detail: clean(raw.detail).slice(0, 300),
    };
  }

  function normalizeReplayPreview(raw) {
    if (!isObject(raw)) return null;
    const condition = normalizeReplayCondition(raw.condition);
    const selection = normalizeReplaySelection(raw.selection);
    const differences = (Array.isArray(raw.differences) ? raw.differences : [])
      .slice(0, 64)
      .map(normalizeReplayDifference)
      .filter(Boolean);
    const reason = clean(raw.reason).slice(0, 80);
    const available =
      raw.available === true && !reason && differences.length === 0 && !!condition && !!selection;
    return {
      available,
      condition,
      condition_digest: clean(raw.condition_digest).slice(0, 128),
      source: normalizeSource(raw.source),
      selection: available ? selection : null,
      differences,
      reason,
    };
  }

  function normalizeReport(raw) {
    const value = isObject(raw) ? raw : {};
    const id = clean(value.run_id || value.id);
    const sourceRaw = clean(value.source).toLowerCase();
    const sourceRecorded = SOURCES.includes(sourceRaw);
    const replayCondition = normalizeReplayCondition(value.replay);
    return {
      id,
      status: clean(value.status).toLowerCase() || 'completed',
      head: clean(value.head),
      fingerprint: clean(value.fingerprint),
      source: sourceRecorded ? sourceRaw : 'worktree',
      source_recorded: sourceRecorded,
      verified_tree: cleanOid(value.verified_tree),
      last_commit_match: normalizeCommitMatch(value.last_commit_match),
      selection_digest: clean(value.selection_digest).slice(0, 128),
      replay: replayCondition,
      replay_available:
        value.replay_available === true ||
        (value.replay_available === undefined && !!replayCondition),
      replay_condition_digest:
        validHex(value.replay_condition_digest, [64]) ||
        (replayCondition ? replayCondition.condition_digest : ''),
      replay_error: clean(value.replay_error).slice(0, 300),
      suite: clean(value.suite).toLowerCase(),
      targets: stringList(value.targets),
      result: normalizeResult(value.result),
      error: clean(value.error).slice(0, 2000),
      cleanup_error: clean(value.cleanup_error).slice(0, 2000),
      peak_bytes: nonNegativeInt(value.peak_bytes),
      created_at_ms: nonNegativeInt(value.created_at_ms),
      updated_at_ms: nonNegativeInt(value.updated_at_ms),
    };
  }

  function isActiveStatus(status) {
    return ACTIVE_STATUSES.includes(clean(status).toLowerCase());
  }

  function statusKey(status) {
    const value = clean(status).toLowerCase();
    return STATUS_KEYS[value] || 'Unknown';
  }

  function statusText(status) {
    const value = clean(status).toLowerCase();
    return translate(STATUS_TEXT_KEYS[value] || STATUS_TEXT_KEYS.unknown);
  }

  function protectedText(value) {
    if (value === true) return translate('Passed');
    if (value === false) return translate('Failed');
    return translate('Not run');
  }

  // Never trust mismatched status pairs or let a protected failure appear as
  // a passing fix. Mirrors the evidence rules used by the verification UI.
  function effectiveOutcome(result) {
    const raw = isObject(result) ? result : null;
    if (!raw) return 'inconclusive';
    const outcome = OUTCOMES.includes(raw.outcome) ? raw.outcome : 'inconclusive';
    const before = raw.before;
    const after = raw.after;
    const protectedPassed = raw.protected_passed;
    if (outcome === 'fixed') {
      if (before !== 'assertion_failed' || after !== 'passed') return 'inconclusive';
      if (protectedPassed === false) return 'protected_failed';
      return 'fixed';
    }
    if (outcome === 'sample_only') {
      if (before !== 'assertion_failed' || after !== 'passed') return 'inconclusive';
      if (protectedPassed === false) return 'protected_failed';
      return 'sample_only';
    }
    if (outcome === 'not_reproduced') {
      return before === 'passed' && after === 'passed' ? 'not_reproduced' : 'inconclusive';
    }
    if (outcome === 'still_failing') {
      return before === 'assertion_failed' && after === 'assertion_failed'
        ? 'still_failing'
        : 'inconclusive';
    }
    if (outcome === 'regressed') {
      return before === 'passed' && after === 'assertion_failed' ? 'regressed' : 'inconclusive';
    }
    if (outcome === 'target_passed') {
      if (protectedPassed === false) return 'protected_failed';
      return after === 'passed' ? 'target_passed' : 'inconclusive';
    }
    if (outcome === 'target_failed') return 'target_failed';
    if (outcome === 'protected_failed') return 'protected_failed';
    return outcome;
  }

  function outcomeModel(result) {
    const outcome = effectiveOutcome(result);
    const meta = OUTCOME_META[outcome] || OUTCOME_META.inconclusive;
    const protectedPassed = isObject(result) ? result.protected_passed : null;
    let detailKey = meta.detailKey;
    let nextKey = meta.nextKey;
    if (outcome === 'fixed' && protectedPassed !== true) {
      // No protected target was provided: only the single case is covered.
      detailKey =
        'The case failed on HEAD and passes with your local changes. No protected tests were selected.';
      nextKey = 'Only this case is verified. Select protected tests to cover existing behavior.';
    }
    if (outcome === 'sample_only') {
      nextKey = 'Only this sample is verified. Add protected tests to check other behavior.';
    }
    if (
      outcome === 'inconclusive' &&
      /No source file changes relative to HEAD/.test(isObject(result) ? text(result.detail) : '')
    ) {
      // A version with only test changes has no source fix to verify; say so
      // explicitly instead of presenting a generic inconclusive check.
      const titleKey = 'No source fix to verify';
      return {
        outcome,
        titleKey,
        tone: meta.tone,
        detailKey:
          'This version has no source changes relative to HEAD. No fix was verified, and this result does not judge the code as wrong.',
        nextKey: 'Stage or save the source fix, then verify the selected version again.',
        title: translate(titleKey),
      };
    }
    return {
      outcome,
      titleKey: meta.titleKey,
      tone: meta.tone,
      detailKey,
      nextKey,
      title: translate(meta.titleKey),
    };
  }

  // Returns only technical failure detail worth expanding. Successful results
  // and details that merely repeat the localized outcome are omitted; any
  // remaining technical note is rendered inside a collapsed <details> block.
  function technicalResultDetail(result) {
    const raw = isObject(result) ? result : null;
    if (!raw) return '';
    if (SUCCESS_OUTCOMES.includes(effectiveOutcome(raw))) return '';
    let remaining = clean(raw.detail);
    if (!remaining) return '';
    let changed = true;
    while (changed) {
      changed = false;
      for (const sentence of REDUNDANT_RESULT_DETAILS) {
        if (remaining === sentence) return '';
        if (remaining.startsWith(sentence + ' ')) {
          remaining = remaining.slice(sentence.length).trim();
          changed = true;
        }
      }
    }
    return remaining;
  }

  // --- Input validation ----------------------------------------------------

  function hasControl(value) {
    return /[\u0000-\u001f\u007f]/.test(text(value));
  }

  function safeRelativePath(raw) {
    let value = clean(raw).replace(/\\/g, '/');
    if (!value || value.length > MAX_PATH_LENGTH || hasControl(value)) return '';
    if (/^[A-Za-z]:/.test(value)) return '';
    if (value.startsWith('/')) return '';
    while (value.startsWith('./')) value = value.slice(2);
    const parts = value.split('/');
    if (!parts.length) return '';
    for (const part of parts) {
      if (!part || part === '.' || part === '..') return '';
    }
    if (value.endsWith('/')) return '';
    return value;
  }

  function safeModulePath(raw) {
    const path = safeRelativePath(raw);
    if (!path || !path.toLowerCase().endsWith('.cjs')) return '';
    return path;
  }

  function validExportName(raw) {
    const value = clean(raw);
    if (!value || value.length > 128) return false;
    return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(value);
  }

  function safeCargoTarget(raw) {
    const value = clean(raw);
    if (!value || value.length > 260) return '';
    const parts = value.split(':');
    if (parts.length !== 2) return '';
    for (const part of parts) {
      if (!part || part.length > 128) return '';
      if (!/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(part)) return '';
    }
    return value;
  }

  function jsonDepth(value, depth = 0, seen = new Set()) {
    if (depth > MAX_JSON_DEPTH) return MAX_JSON_DEPTH + 1;
    if (value === null || typeof value !== 'object') {
      if (typeof value === 'number' && !Number.isFinite(value)) return MAX_JSON_DEPTH + 1;
      if (typeof value === 'function' || typeof value === 'symbol' || typeof value === 'bigint')
        return MAX_JSON_DEPTH + 1;
      if (typeof value === 'undefined') return MAX_JSON_DEPTH + 1;
      return depth;
    }
    if (seen.has(value)) return MAX_JSON_DEPTH + 1;
    seen.add(value);
    let max = depth;
    for (const item of Array.isArray(value) ? value : Object.values(value)) {
      const next = jsonDepth(item, depth + 1, seen);
      if (next > max) max = next;
      if (max > MAX_JSON_DEPTH) break;
    }
    seen.delete(value);
    return max;
  }

  // Parses user JSON as data. No evaluation, no expression syntax and bounded
  // size and nesting keep the request small and predictable.
  function parseJsonInput(raw, options = {}) {
    const value = text(raw).trim();
    const mustArray = options.mustArray === true;
    if (!value) {
      return {
        ok: false,
        value: undefined,
        errorKey: mustArray ? 'Enter a JSON array of arguments.' : 'Enter an expected JSON value.',
      };
    }
    if (value.length > MAX_JSON_CHARS) {
      return { ok: false, value: undefined, errorKey: 'JSON value is too large.' };
    }
    let parsed;
    try {
      parsed = JSON.parse(value);
    } catch {
      return { ok: false, value: undefined, errorKey: 'Enter valid JSON.' };
    }
    if (mustArray && !Array.isArray(parsed)) {
      return { ok: false, value: undefined, errorKey: 'Arguments must be a JSON array.' };
    }
    if (jsonDepth(parsed) > MAX_JSON_DEPTH) {
      return { ok: false, value: undefined, errorKey: 'JSON nesting is too deep.' };
    }
    let serialized = '';
    try {
      serialized = JSON.stringify(parsed);
    } catch {
      return { ok: false, value: undefined, errorKey: 'Enter valid JSON.' };
    }
    if (serialized.length > MAX_JSON_CHARS) {
      return { ok: false, value: undefined, errorKey: 'JSON value is too large.' };
    }
    return { ok: true, value: parsed, serialized, errorKey: '' };
  }

  function modesForSuite(suite) {
    const value = SUITES.includes(clean(suite)) ? clean(suite) : 'node';
    return value === 'cargo' ? CARGO_MODES.slice() : NODE_MODES.slice();
  }

  function normalizeMode(suite, mode) {
    const allowed = modesForSuite(suite);
    return allowed.includes(clean(mode)) ? clean(mode) : allowed[0];
  }

  function selectionSignature(selection) {
    try {
      return JSON.stringify({
        suite: clean(selection?.suite),
        targets: stringList(selection?.targets),
        regression: selection?.regression || null,
        sample: selection?.sample || null,
      });
    } catch {
      return '';
    }
  }

  // Builds the exact API Selection from the form state and returns readable
  // field errors. Cargo only supports a single targeted package:test.
  function buildSelection(state, info) {
    const snapshot = normalizeSnapshot(info);
    const form = isObject(state) ? state : {};
    const suite = SUITES.includes(clean(form.suite)) ? clean(form.suite) : 'node';
    const mode = normalizeMode(suite, form.mode);
    const errors = {};
    const tests = snapshot.tests;
    const modules = snapshot.modules;
    let targets = [];
    let regression = null;
    let sample = null;

    if (suite === 'cargo') {
      const target = clean(form.cargoTarget);
      if (!target) errors.cargoTarget = 'Enter package:test for one Cargo integration test.';
      else if (!safeCargoTarget(target))
        errors.cargoTarget = 'Use package:test with one integration test name.';
      else targets = [safeCargoTarget(target)];
      return {
        valid: !Object.keys(errors).length,
        errors,
        selection: {
          suite: 'cargo',
          targets,
          regression: null,
          sample: null,
        },
        meta: {
          mode: 'targeted',
          targets,
          regression: null,
          sample: null,
          cargoTarget: targets[0] || '',
        },
      };
    }

    const guardRaw = Array.isArray(form.guards) ? form.guards : [];
    const casePath = mode === 'regression' ? safeRelativePath(form.casePath) : '';
    if (mode === 'regression') {
      if (!casePath) errors.casePath = 'Choose a test file from the preview.';
      else if (!tests.includes(casePath)) errors.casePath = 'Choose a test file from the preview.';
      const caseName = clean(form.caseName);
      if (!caseName) errors.caseName = 'Enter the exact test name.';
      else if (caseName.length > MAX_TEST_NAME || hasControl(caseName))
        errors.caseName = 'Use a test name without control characters.';
      if (casePath && tests.includes(casePath) && caseName && !errors.caseName)
        regression = { path: casePath, name: caseName };
    }

    if (mode === 'sample') {
      const modulePath = safeModulePath(form.module);
      if (!modulePath || !modules.includes(modulePath))
        errors.module = 'Choose a .cjs module from the preview.';
      const exportName = clean(form.exportName);
      if (!validExportName(exportName)) errors.exportName = 'Enter one named function export.';
      const args = parseJsonInput(form.argsText, { mustArray: true });
      if (!args.ok) errors.args = args.errorKey;
      const expected = parseJsonInput(form.expectedText, { mustArray: false });
      if (!expected.ok) errors.expected = expected.errorKey;
      if (!errors.module && !errors.exportName && args.ok && expected.ok)
        sample = {
          module: modulePath,
          export: exportName,
          args: args.value,
          expected: expected.value,
        };
    }

    const guards = [];
    if (guardRaw.length > MAX_GUARDS) errors.guards = 'Select fewer protected test files.';
    for (const raw of guardRaw.slice(0, MAX_GUARDS)) {
      const path = safeRelativePath(raw);
      if (!path || !tests.includes(path)) {
        errors.guards = 'Protected test is not in the preview list.';
        continue;
      }
      if (mode === 'regression' && path === casePath) continue;
      if (!guards.includes(path)) guards.push(path);
    }
    targets = guards;

    return {
      valid: !Object.keys(errors).length,
      errors,
      selection: {
        suite: 'node',
        targets,
        regression,
        sample,
      },
      meta: {
        mode,
        targets: targets.slice(),
        regression: regression ? { path: regression.path, name: regression.name } : null,
        sample: sample ? { module: sample.module, export: sample.export } : null,
        cargoTarget: '',
      },
    };
  }

  // Chooses safe defaults from preview suggestions and the last validated
  // non-sensitive selection for this project. Sample arguments and expected
  // values are never restored.
  function defaultForm(preview, last = null) {
    const info = normalizePreview(preview);
    const remembered = isObject(last) ? last : null;
    const tests = info.tests;
    const modules = info.modules;
    let suite = 'node';
    if (remembered && SUITES.includes(remembered.suite)) suite = remembered.suite;
    if (suite === 'cargo') {
      const target = remembered ? safeCargoTarget(remembered.cargoTarget) : '';
      return {
        suite: 'cargo',
        mode: 'targeted',
        casePath: '',
        caseName: '',
        guards: [],
        module: '',
        exportName: '',
        argsText: '',
        expectedText: '',
        cargoTarget: target,
      };
    }

    let mode = 'regression';
    let casePath = '';
    let caseName = '';
    let guardsFromSuggestion = info.suggested_targets.filter((path) => tests.includes(path));
    if (remembered && NODE_MODES.includes(remembered.mode)) mode = remembered.mode;
    if (
      remembered?.regression?.path &&
      tests.includes(safeRelativePath(remembered.regression.path))
    ) {
      mode = 'regression';
      casePath = safeRelativePath(remembered.regression.path);
      caseName = clean(remembered.regression.name).slice(0, MAX_TEST_NAME);
    } else if (!tests.length && modules.length) {
      mode = 'sample';
    } else if (info.suggested_case) {
      if (tests.includes(info.suggested_case.path)) {
        casePath = info.suggested_case.path;
        caseName = info.suggested_case.name || '';
      }
    } else if (tests.length) {
      const firstSuggested = info.suggested_targets.find((path) => tests.includes(path));
      casePath = firstSuggested || tests[0];
    }
    if (mode === 'regression' && !casePath && tests.length) casePath = tests[0];

    let modulePath = '';
    let exportName = '';
    if (remembered) {
      const rememberedModule = safeModulePath(remembered.module);
      if (rememberedModule && modules.includes(rememberedModule)) {
        modulePath = rememberedModule;
        const rememberedExport = clean(remembered.exportName);
        if (validExportName(rememberedExport)) exportName = rememberedExport;
      }
    }
    if (!modulePath && modules.length) modulePath = modules[0];

    let guards = [];
    if (remembered && Array.isArray(remembered.targets)) {
      guards = stringList(remembered.targets).filter((path) => tests.includes(path));
    } else {
      guards = guardsFromSuggestion;
    }
    if (mode === 'regression' && casePath) guards = guards.filter((path) => path !== casePath);

    if (mode === 'sample' && !modules.length) mode = 'regression';
    if (mode === 'regression' && !tests.length && modules.length) mode = 'sample';

    return {
      suite: 'node',
      mode,
      casePath,
      caseName,
      guards,
      module: modulePath,
      exportName,
      argsText: '',
      expectedText: '',
      cargoTarget: '',
    };
  }

  function suggestionNote(preview) {
    const info = normalizePreview(preview);
    if (!info.tests.length && !info.modules.length && !info.suggested_case)
      return 'No Node tests or .cjs modules were found. Use a Cargo target or add a test.';
    if (info.suggested_case)
      return formatKey('Suggested case: {name} in {path}', {
        name: info.suggested_case.name || '—',
        path: info.suggested_case.path,
      });
    if (info.suggested_targets.length)
      return formatKey('Suggested from changed tests: {paths}', {
        paths: info.suggested_targets.join(', '),
      });
    if (info.tests.length) return 'No confident suggestion. Search or choose a test file.';
    return 'No Node tests were found. Enter an input/output sample or select Cargo.';
  }

  function startBlockReason(preview, source) {
    const info = normalizePreview(preview);
    const selected = normalizeSource(source === undefined ? info.source : source);
    if (!info.preview_id) return 'Preview the changes before starting.';
    if (!info.head)
      return 'No commit found. Commit the project once before verifying local changes.';
    if (info.blocked.length) return 'Resolve the listed blockers before running a local check.';
    if (info.replay && !info.replay.available)
      return 'Replay conditions no longer match this version. Refresh the preview or start a normal check.';
    if (selected === 'index') {
      if (!info.changed.length) return 'No staged changes relative to HEAD.';
      return '';
    }
    const diskChanged =
      info.changed.length > 0 ||
      info.unstaged.length > 0 ||
      info.partial.length > 0 ||
      info.untracked.length > 0;
    const stagedOnly = !diskChanged && info.staged.length > 0;
    if (stagedOnly)
      return 'Only the staged area has changes. This mode verifies disk contents and cannot verify staged-only changes.';
    if (!diskChanged && !info.staged.length) return 'No local changes relative to HEAD.';
    return '';
  }

  function selectionRunCount(selection) {
    const value = isObject(selection) ? selection : {};
    if (clean(value.suite) === 'cargo') return 1;
    const guards = Array.isArray(value.targets) ? value.targets.length : 0;
    return 2 + (guards > 0 ? 1 : 0);
  }

  // Preview text for the sample assertion. Values stay JSON data and are
  // rendered with textContent, never evaluated as source.
  function sampleAssertionText(state) {
    const form = isObject(state) ? state : {};
    const modulePath = safeModulePath(form.module);
    const exportName = clean(form.exportName);
    if (!modulePath || !validExportName(exportName)) return '';
    const args = parseJsonInput(form.argsText, { mustArray: true });
    const expected = parseJsonInput(form.expectedText, { mustArray: false });
    if (!args.ok || !expected.ok) return '';
    const call = "require('./" + modulePath + "')." + exportName + '(...' + args.serialized + ')';
    return 'assert.deepStrictEqual(' + call + ', ' + expected.serialized + ')';
  }

  function metaForSelection(selection, info) {
    const value = isObject(selection) ? selection : {};
    const suite = clean(value.suite) === 'cargo' ? 'cargo' : 'node';
    if (suite === 'cargo') {
      const target = safeCargoTarget(Array.isArray(value.targets) ? value.targets[0] : '');
      return {
        mode: 'targeted',
        suite,
        targets: target ? [target] : [],
        regression: null,
        sample: null,
        cargoTarget: target,
        tests: normalizeSnapshot(info).tests.length,
      };
    }
    const mode = value.sample ? 'sample' : value.regression ? 'regression' : 'targeted';
    const regression = isObject(value.regression)
      ? {
          path: safeRelativePath(value.regression.path),
          name: clean(value.regression.name).replace(/\s+/g, ' ').slice(0, MAX_TEST_NAME),
        }
      : null;
    const sample = isObject(value.sample)
      ? {
          module: safeModulePath(value.sample.module),
          export: validExportName(value.sample.export) ? clean(value.sample.export) : '',
        }
      : null;
    return {
      mode,
      suite,
      targets: stringList(value.targets)
        .map((path) => safeRelativePath(path))
        .filter(Boolean),
      regression: regression && regression.path ? regression : null,
      sample: sample && sample.module ? sample : null,
      cargoTarget: '',
      tests: normalizeSnapshot(info).tests.length,
    };
  }

  // --- Formats and summary -------------------------------------------------

  function formatBytes(bytes) {
    const value = nonNegativeInt(bytes);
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

  function formatDuration(ms) {
    const value = nonNegativeInt(ms) || 0;
    return (value / 1000).toFixed(2) + ' s';
  }

  function shortHash(value, length = 7) {
    const raw = clean(value).toLowerCase();
    if (!/^[a-f0-9]+$/.test(raw)) return '';
    return raw.slice(0, length);
  }

  function safeInline(value, limit = 200) {
    return clean(value)
      .replace(/[\u0000-\u001f\u007f]+/g, ' ')
      .slice(0, limit);
  }

  function pathText(raw) {
    const path = safeRelativePath(raw);
    return path.length <= 240 ? path : '…' + path.slice(-239);
  }

  // Removes absolute path shapes from free-form notes copied into Markdown.
  function summarySafe(value, limit = 300) {
    return safeInline(value, limit)
      .replace(/\b[A-Za-z]:[\\/][^\s,;]*/g, '[path]')
      .replace(/(^|[\s("'`])\/[^\s,;)"'`]+/g, '$1[path]');
  }

  function summaryScope(run, meta) {
    const report = normalizeReport(run);
    const info = isObject(meta) ? meta : null;
    const suite = report.suite === 'cargo' || info?.suite === 'cargo' ? 'cargo' : 'node';
    if (suite === 'cargo') {
      const target = safeCargoTarget(info?.cargoTarget || report.targets[0] || '');
      return formatKey('Cargo target: {target}', { target: target || '—' });
    }
    const guards = (Array.isArray(info?.targets) ? info.targets : report.targets)
      .map((path) => pathText(path))
      .filter(Boolean);
    let main = '';
    if (info?.mode === 'regression' && info.regression?.path) {
      main = formatKey('Existing test: {path} · {name}', {
        path: pathText(info.regression.path),
        name: safeInline(info.regression.name || '', 160) || '—',
      });
    } else if (info?.mode === 'sample' && info.sample?.module) {
      main = formatKey(
        'Input/output sample: {module} · {export} (input and expected value omitted)',
        {
          module: pathText(info.sample.module),
          export: validExportName(info.sample.export) ? info.sample.export : '—',
        },
      );
    } else if (info && info.mode !== 'targeted' && report.targets.length) {
      main = formatKey('Node test target(s): {targets}', {
        targets: report.targets.map((path) => pathText(path)).join(', '),
      });
    } else {
      // Historical reports do not store the current case. Saved targets are
      // protective tests only, so state the gap instead of presenting them as
      // the main verification scope and then repeating them.
      main = translate('Current case details are not stored for this report');
    }
    if (guards.length) {
      main += ' · ' + formatKey('Protected tests: {targets}', { targets: guards.join(', ') });
    } else {
      main += ' · ' + translate('No protected tests selected');
    }
    return main;
  }

  // Minimal Markdown report. Only structured, non-sensitive fields are copied:
  // no absolute paths, source, logs, credentials, sample arguments or values.
  function markdownSummary(run, meta = null) {
    const report = normalizeReport(run);
    const completed = report.status === 'completed';
    const result = report.result;
    const model = completed && result ? outcomeModel(result) : null;
    const lines = [translate('Local change verification')];
    lines.push('- ' + translate('Snapshot') + ': ' + (shortHash(report.fingerprint, 12) || '—'));
    lines.push('- ' + translate('Baseline') + ': ' + (shortHash(report.head, 7) || '—'));
    lines.push(
      '- ' +
        translate('Source') +
        ': ' +
        translate(report.source === 'index' ? 'Staged area (index)' : 'Worktree'),
    );
    lines.push(
      '- ' + translate('Runner') + ': ' + translate(report.suite === 'cargo' ? 'Cargo' : 'Node.js'),
    );
    lines.push('- ' + translate('Scope') + ': ' + summaryScope(report, meta));
    lines.push(
      '- ' +
        translate('Result') +
        ': ' +
        (model ? translate(model.titleKey) : translate(statusKey(report.status))),
    );
    if (completed && result) {
      lines.push('- ' + translate('Before (HEAD)') + ': ' + statusText(result.before));
      lines.push('- ' + translate('After (current)') + ': ' + statusText(result.after));
      lines.push(
        '- ' + translate('Protected tests') + ': ' + protectedText(result.protected_passed),
      );
      if (result.tests > 0) lines.push('- ' + translate('Tests observed') + ': ' + result.tests);
      lines.push('- ' + translate('Duration') + ': ' + formatDuration(result.elapsed_ms));
    }
    if (report.error) lines.push('- ' + translate('Error') + ': ' + summarySafe(report.error, 300));
    if (report.cleanup_error)
      lines.push(
        '- ' + translate('Cleanup warning') + ': ' + summarySafe(report.cleanup_error, 300),
      );
    const match = report.last_commit_match;
    if (match) {
      const commit = shortHash(match.commit, 7) || summarySafe(match.commit, 12) || '—';
      let matchLine = '';
      if (match.status === 'matched')
        matchLine = formatKey(
          'Commit {commit} matches the verified staged version at check time.',
          {
            commit,
          },
        );
      else if (match.status === 'unchanged_head') matchLine = translate('No new commit yet');
      else if (match.status === 'tree_changed')
        matchLine = formatKey(
          'Commit {commit} has different content from the verified staged version.',
          { commit },
        );
      else if (match.status === 'base_changed')
        matchLine = formatKey('Commit {commit} has the same content but a different base.', {
          commit,
        });
      else matchLine = translate('Commit check result is unavailable.');
      lines.push('- ' + translate('Commit check') + ': ' + matchLine);
      lines.push('- ' + translate('The original verification result is unchanged.'));
    }
    lines.push(
      '- ' +
        translate('Unchecked') +
        ': ' +
        translate(
          report.source === 'index'
            ? 'Full test suite was not run; only the staged-area version was verified in temporary copies.'
            : 'Full test suite was not run; the staged area was not verified separately; temporary copies are removed after the run.',
        ),
    );
    return lines.join('\n');
  }

  const exported = {
    SUITES,
    NODE_MODES,
    CARGO_MODES,
    ACTIVE_STATUSES,
    TERMINAL_STATUSES,
    OUTCOMES,
    SOURCES,
    MATCH_STATUSES,
    MAX_JSON_CHARS,
    MAX_JSON_DEPTH,
    translate,
    formatKey,
    text,
    clean,
    isObject,
    stringList,
    normalizeSource,
    normalizeComparison,
    normalizePreviewDiff,
    normalizeReplayCondition,
    normalizeReplayPreview,
    replayDifferenceText,
    replayEvidenceModel,
    comparableCounterpart,
    normalizeCommitMatch,
    matchStatusModel,
    commitMatchEligible,
    normalizeSnapshot,
    normalizePreview,
    normalizeResult,
    normalizeReport,
    isActiveStatus,
    statusKey,
    statusText,
    protectedText,
    effectiveOutcome,
    outcomeModel,
    technicalResultDetail,
    hasControl,
    safeInline,
    safeRelativePath,
    safeModulePath,
    validExportName,
    safeCargoTarget,
    parseJsonInput,
    modesForSuite,
    normalizeMode,
    selectionSignature,
    buildSelection,
    defaultForm,
    suggestionNote,
    startBlockReason,
    selectionRunCount,
    sampleAssertionText,
    metaForSelection,
    formatBytes,
    formatDuration,
    shortHash,
    summaryScope,
    markdownSummary,
  };

  root.LocalChecksModel = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})(typeof globalThis !== 'undefined' ? globalThis : this);
