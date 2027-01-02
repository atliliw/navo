// Staged-area scope, source comparison and commit-match UI for local checks.
//
// Keeps the 0.8.0 scope concepts out of the main local-checks controller:
// source capability checks (including fail-safe legacy servers), file diffs
// between worktree and staged area, delivery gaps, and the explicit
// match-commit action for saved staged-area reports. It only renders text
// nodes and never executes project code or calls the API itself.
(function (root) {
  'use strict';

  const model =
    root.LocalChecksModel ||
    (typeof require === 'function' ? require('./local-checks-model.js') : null);
  if (!model) return;

  const t = (key) => model.translate(key);
  const format = (key, values = {}) => model.formatKey(key, values);
  const MAX_LISTED_PATHS = 120;
  const MAX_GAP_PATHS = 6;
  const SOURCES = ['worktree', 'index'];

  function make(tag, cls, value, parent, doc) {
    const item = doc.createElement(tag);
    if (cls) item.className = cls;
    if (value !== undefined && value !== null && value !== '') item.textContent = String(value);
    if (parent) parent.append(item);
    return item;
  }

  function summarizePaths(paths) {
    const shown = paths.slice(0, MAX_GAP_PATHS);
    const suffix = paths.length > shown.length ? ' …' : '';
    return shown.join(', ') + suffix;
  }

  // Test paths are only used for advisory gap hints, never for inclusion or
  // exclusion decisions. The backend remains authoritative for the tree.
  function isTestPath(raw) {
    const path = model.safeRelativePath(raw);
    if (!path) return false;
    if (/(^|\/)(tests?|__tests__)\//i.test(path)) return true;
    return /\.(test|spec)\.[^/]+$/i.test(path);
  }

  // Verifies that the response describes the requested source. An old server
  // ignores the source field and answers with a worktree snapshot; requesting
  // the staged area must never silently run against that downgraded snapshot.
  function previewCapability(raw, requestedSource) {
    const requested = model.normalizeSource(requestedSource);
    const rawSource =
      raw && typeof raw.source === 'string' ? model.clean(raw.source).toLowerCase() : '';
    if (!rawSource) {
      return {
        supported: requested === 'worktree',
        legacy: true,
        source: requested,
        reasonKey:
          requested === 'index'
            ? 'The running Navo service does not support staged-area verification. No check was started.'
            : '',
      };
    }
    if (!SOURCES.includes(rawSource) || rawSource !== requested) {
      return {
        supported: false,
        legacy: false,
        source: requested,
        reasonKey: 'The service returned a different version than requested. No check was started.',
      };
    }
    return { supported: true, legacy: false, source: requested, reasonKey: '' };
  }

  // Advisory delivery gaps derived only from the selected preview and the
  // comparison. They are hints about what a normal commit would include; the
  // outcome dictionary is never upgraded because of them.
  function gapItems(preview, options = {}) {
    const source = model.normalizeSource(options.source || preview?.source);
    const comparison =
      preview && preview.comparison && preview.comparison.available ? preview.comparison : null;
    const changed = Array.isArray(preview?.changed) ? preview.changed : [];
    const tests = Array.isArray(preview?.tests) ? preview.tests : [];
    const items = [];
    if (source === 'index') {
      const nonTest = changed.filter((path) => !isTestPath(path));
      if (changed.length && !nonTest.length) {
        items.push({
          tone: 'warn',
          key: 'Only test files are staged. No implementation fix is included in the staged area.',
          values: {},
        });
      }
      if (comparison && comparison.worktree_only.length) {
        const missing = comparison.worktree_only.filter((path) => !isTestPath(path));
        if (missing.length) {
          items.push({
            tone: 'warn',
            key: 'The staged area is missing implementation changes that are still only in the worktree: {paths}',
            values: { paths: summarizePaths(missing) },
          });
        }
      }
      if (comparison) {
        const unstagedTests = comparison.worktree_only
          .concat(comparison.different)
          .filter((path) => isTestPath(path));
        if (unstagedTests.length) {
          items.push({
            tone: 'warn',
            key: 'This test change is not staged and will not be delivered by the commit: {paths}',
            values: { paths: summarizePaths(unstagedTests) },
          });
        }
      }
      const carried = options.carriedCase;
      if (
        carried &&
        carried.path &&
        !tests.includes(carried.path) &&
        !changed.includes(carried.path)
      ) {
        items.push({
          tone: 'warn',
          key: 'This test is not in the staged version and will not be delivered by the commit: {path}',
          values: { path: carried.path },
        });
      }
      // Test paths such as Rust `tests/*.rs` are not part of the Node test list,
      // so do not claim that no regression test will be delivered when the
      // staged version already contains test files of another kind.
      const changedTestPaths = changed.filter((path) => isTestPath(path));
      const looksRust = changed.some(
        (path) => /\.rs$/i.test(path) || /(^|\/)Cargo\.toml$/i.test(path),
      );
      if (changed.length && !tests.length && !changedTestPaths.length && !looksRust) {
        items.push({
          tone: 'info',
          key: 'No Node test files are in the staged version. No regression test will be delivered.',
          values: {},
        });
      }
    } else if (comparison) {
      // Worktree-only changes are not staged at all: an ordinary commit will
      // silently omit them unless the user stages the changes first.
      if (comparison.worktree_only.length) {
        items.push({
          tone: 'warn',
          key: 'These worktree changes are not staged and will not be included in an ordinary git commit: {paths}',
          values: { paths: summarizePaths(comparison.worktree_only) },
        });
      }
      if (comparison.index_only.length || comparison.different.length) {
        items.push({
          tone: 'warn',
          key: 'The staged area differs from the worktree version you are verifying. A normal commit uses the staged version.',
          values: {},
        });
      }
    } else {
      const unstaged = (Array.isArray(preview?.unstaged) ? preview.unstaged : []).concat(
        Array.isArray(preview?.untracked) ? preview.untracked : [],
      );
      if (unstaged.length) {
        items.push({
          tone: 'warn',
          key: 'Some worktree changes are not staged and will not be included in an ordinary git commit.',
          values: {},
        });
      }
    }
    return items;
  }

  // Compact segmented source switch. The active style is emphasized when the
  // two sources differ so the user sees which version is about to be verified.
  function renderSourceSwitch(doc, parent, options = {}) {
    const current = model.normalizeSource(options.source);
    const previews = options.previews || {};
    const comparison = options.comparison;
    const wrap = make('div', 'localChecksSource', '', parent, doc);
    wrap.setAttribute('role', 'group');
    wrap.setAttribute('aria-label', t('Source'));
    wrap.dataset.source = current;
    for (const id of SOURCES) {
      const active = id === current;
      const btn = make(
        'button',
        'localChecksSourceOption' + (active ? ' is-active' : ''),
        '',
        wrap,
        doc,
      );
      btn.type = 'button';
      btn.dataset.source = id;
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      make(
        'span',
        'localChecksSourceLabel',
        t(id === 'index' ? 'Staged area (index)' : 'Worktree'),
        btn,
        doc,
      );
      const cached = previews[id];
      if (cached && Array.isArray(cached.changed)) {
        make('span', 'localChecksSourceCount', String(cached.changed.length), btn, doc);
      }
      btn.onclick = () => {
        if (typeof options.onChange === 'function') options.onChange(id);
      };
    }
    if (comparison && comparison.available && !comparison.identical)
      wrap.classList.add('localChecksSourceDiff');
    return wrap;
  }

  function diffSideLabel(side) {
    if (side === 'head') return t('Baseline');
    if (side === 'index') return t('Staged area (index)');
    return t('Worktree');
  }

  function renderDiffEntry(doc, parent, entry) {
    const box = make('div', 'localChecksDiff', '', parent, doc);
    if (!entry) return box;
    if (entry.loading) {
      make('div', 'localChecksDiffNote', t('Loading diff…'), box, doc);
      return box;
    }
    if (entry.error) {
      const error = make('div', 'localChecksDiffNote localChecksDiffError', entry.error, box, doc);
      error.setAttribute('role', 'alert');
      return box;
    }
    const result = entry.result;
    if (!result) return box;
    make(
      'div',
      'localChecksDiffHead',
      diffSideLabel(result.left) + ' → ' + diffSideLabel(result.right),
      box,
      doc,
    );
    if (result.unavailable) {
      make(
        'div',
        'localChecksDiffNote',
        t('Diff unavailable') + ': ' + result.unavailable,
        box,
        doc,
      );
      return box;
    }
    if (result.binary) {
      make('div', 'localChecksDiffNote', t('Binary file; no text diff.'), box, doc);
      return box;
    }
    if (result.lines.length) {
      const lines = make('div', 'localChecksDiffLines', '', box, doc);
      for (const line of result.lines) {
        const marker = line.kind === 'add' ? '+' : line.kind === 'remove' ? '-' : ' ';
        make(
          'div',
          'localChecksDiffLine localChecksDiff-' + line.kind,
          marker + ' ' + line.text,
          lines,
          doc,
        );
      }
    }
    if (result.truncated)
      make('div', 'localChecksDiffNote', t('Diff shortened to the first 200 lines.'), box, doc);
    return box;
  }

  function renderComparison(doc, parent, preview, options = {}) {
    const comparison = preview && preview.comparison;
    if (!comparison) return null;
    if (!comparison.available) {
      if (!comparison.unavailable) return null;
      const box = make(
        'div',
        'localChecksCompare localChecksCompareUnavailable',
        format('Comparison unavailable: {reason}', { reason: comparison.unavailable }),
        parent,
        doc,
      );
      return box;
    }
    const box = make('div', 'localChecksCompare', '', parent, doc);
    box.dataset.identical = comparison.identical ? 'true' : 'false';
    if (comparison.identical) {
      make(
        'div',
        'localChecksCompareIdentical',
        t('Worktree and staged area have identical contents.'),
        box,
        doc,
      );
      return box;
    }
    const details = make('details', 'localChecksCompareDetails', '', box, doc);
    details.open = options.open === true;
    details.ontoggle = () => {
      if (typeof options.onToggle === 'function') options.onToggle(!!details.open);
    };
    const total =
      comparison.worktree_only.length + comparison.index_only.length + comparison.different.length;
    if (!total) {
      // A non-identical comparison without any listed path is incomplete;
      // never render it as "0 differences".
      make('div', 'localChecksCompareNote', t('Comparison data is incomplete.'), box, doc);
      return box;
    }
    make(
      'summary',
      'localChecksCompareSummary',
      t('Compare worktree and staged area') + ' (' + total + ')',
      details,
      doc,
    );
    make(
      'div',
      'localChecksCompareNote',
      t('An ordinary git commit includes only the staged area.'),
      details,
      doc,
    );
    const diffs = options.diffs || {};
    const onDiff = typeof options.onDiff === 'function' ? options.onDiff : null;
    const groups = [
      ['worktree_only', 'Only in worktree (not staged)', comparison.worktree_only],
      ['index_only', 'Only in staged area', comparison.index_only],
      ['different', 'Same file, different versions', comparison.different],
    ];
    for (const [id, label, paths] of groups) {
      if (!paths.length) continue;
      const group = make('div', 'localChecksCompareGroup', '', details, doc);
      group.dataset.group = id;
      make('strong', '', t(label) + ' · ' + paths.length, group, doc);
      for (const path of paths.slice(0, MAX_LISTED_PATHS)) {
        const row = make('div', 'localChecksCompareRow', '', group, doc);
        make('code', 'localChecksComparePath', path, row, doc);
        const key = id + ':' + path;
        if (onDiff) {
          const entry = diffs[key];
          const toggle = make(
            'button',
            'subtle localChecksDiffButton',
            t(entry && !entry.loading ? 'Hide diff' : 'View diff'),
            row,
            doc,
          );
          toggle.type = 'button';
          toggle.onclick = () => onDiff(id, path);
        }
        if (diffs[key]) renderDiffEntry(doc, row, diffs[key]);
      }
      if (paths.length > MAX_LISTED_PATHS)
        make(
          'div',
          'localChecksCompareMore',
          format('{n} more path(s) not shown', { n: paths.length - MAX_LISTED_PATHS }),
          group,
          doc,
        );
    }
    return box;
  }

  function renderGaps(doc, parent, items) {
    if (!items || !items.length) return null;
    const box = make('div', 'localChecksGaps', '', parent, doc);
    for (const item of items) {
      const tone = item.tone === 'info' ? 'info' : 'warn';
      const row = make(
        'div',
        'localChecksGap ' + tone,
        format(item.key, item.values || {}),
        box,
        doc,
      );
      row.dataset.tone = tone;
    }
    return box;
  }

  // Explicit commit check block for saved staged-area reports. It is rendered
  // independently from the verification outcome and never changes its tone.
  function renderMatch(doc, parent, options = {}) {
    const report = options.report;
    if (!report || !report.id) return null;
    if (model.normalizeSource(report.source) !== 'index') return null;
    // Cancelled, failed or active reports have no verified result to match;
    // never offer a commit check button that the backend must reject.
    if (String(report.status || '').toLowerCase() !== 'completed') return null;
    if (!report.result || typeof report.result !== 'object') return null;
    const entry = options.entry || {
      loading: false,
      error: '',
      result: report.last_commit_match || null,
    };
    const box = make('div', 'localChecksMatch', '', parent, doc);
    box.dataset.runId = report.id;
    if (!model.commitMatchEligible(report)) {
      if (!report.verified_tree) {
        make(
          'div',
          'localChecksMatchNote',
          t('This report has no verified tree and cannot be checked against a commit.'),
          box,
          doc,
        );
      }
      return box;
    }
    const head = make('div', 'localChecksMatchHead', '', box, doc);
    make('strong', '', t('Commit check'), head, doc);
    const btn = make(
      'button',
      'subtle localChecksMatchCommit',
      t(entry.loading ? 'Checking…' : 'Check latest commit'),
      head,
      doc,
    );
    btn.type = 'button';
    btn.disabled = !!entry.loading;
    btn.onclick = () => {
      if (typeof options.onCheck === 'function') options.onCheck(report.id);
    };
    make(
      'div',
      'localChecksMatchNote',
      t('Reads local Git metadata only. Does not run tests or call a model.'),
      box,
      doc,
    );
    if (entry.error) {
      const errorBox = make(
        'div',
        'localChecksMatchError',
        t('Could not check the latest commit.') + ' ' + entry.error,
        box,
        doc,
      );
      errorBox.setAttribute('role', 'alert');
    }
    const result = entry.result;
    if (!result) return box;
    const meta = model.matchStatusModel(result.status);
    const card = make('div', 'localChecksMatchResult tone-' + meta.tone, '', box, doc);
    card.dataset.status = result.status;
    make('strong', 'localChecksMatchTitle', t(meta.titleKey), card, doc);
    const commit = model.shortHash(result.commit, 7) || model.safeInline(result.commit, 12) || '—';
    const base = model.shortHash(result.base, 7) || model.safeInline(result.base, 12) || '—';
    make(
      'div',
      'localChecksMatchMeta',
      format('Commit {commit} / Base {base}', { commit, base }),
      card,
      doc,
    );
    make('p', 'localChecksMatchDetail', t(meta.detailKey), card, doc);
    if (result.changed_paths && result.changed_paths.length) {
      const details = make('details', 'localChecksMatchPaths', '', card, doc);
      details.open = false;
      make(
        'summary',
        '',
        format('Different paths ({n})', { n: result.changed_paths.length }),
        details,
        doc,
      );
      for (const path of result.changed_paths.slice(0, MAX_LISTED_PATHS))
        make('code', 'localChecksMatchPath', path, details, doc);
      if (result.changed_paths.length > MAX_LISTED_PATHS)
        make(
          'div',
          'localChecksCompareMore',
          format('{n} more path(s) not shown', {
            n: result.changed_paths.length - MAX_LISTED_PATHS,
          }),
          details,
          doc,
        );
    }
    make(
      'div',
      'localChecksMatchNote',
      t('The original verification result is unchanged.'),
      card,
      doc,
    );
    if (result.status === 'matched')
      make(
        'div',
        'localChecksMatchNote',
        t('Matching the commit does not prove CI or other machines will pass.'),
        card,
        doc,
      );
    return box;
  }

  const exported = {
    MAX_LISTED_PATHS,
    SOURCES,
    isTestPath,
    previewCapability,
    gapItems,
    renderSourceSwitch,
    renderComparison,
    renderDiffEntry,
    renderGaps,
    renderMatch,
  };

  root.LocalChecksScope = exported;
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
})(typeof globalThis !== 'undefined' ? globalThis : this);
