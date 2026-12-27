const runners = {
  node: 'node --test --test-reporter=tap',
  python: 'python -m unittest discover -v',
  cargo: 'cargo test --workspace --color never',
};
const phaseName = (p) =>
  t(
    {
      snapshot: 'Checking original tests',
      replay: 'Replaying original tests',
      replayed: 'Original tests checked',
      implement: 'Implement',
      test: 'Testing',
      repair: 'Repair',
      review: 'Review',
      revision: 'Changes requested',
      retest: 'Retesting',
      tested: 'Test finished',
      blocked: 'Blocked',
    }[p] || 'Preparing',
  );
function runLabel(r) {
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
  if (r.status === 'completed') return t('Verified');
  if (r.status === 'failed') return t('Not verified');
  return phaseName(phase);
}
function checkNotice() {
  const suite = el('suite').value;
  el('budget').hidden = el('checkNotice').hidden = !suite;
  if (!suite) return;
  el('checkNotice').textContent =
    runners[suite] +
    ' · ' +
    t('Trusted projects only. Changed test files trigger a separate run with the originals.');
}
el('suite').onchange = checkNotice;

function latestReport(r) {
  return r.events?.findLast((e) => e.type === 'delivery' && e.report)?.report;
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

function repairDraft(r, next = null) {
  if (busy || active(current)) return;
  if (task.value.trim() || references.length) return warn(t('Finish or clear your draft first.'));
  if (current?.id !== r.id || config.workspace !== r.workspace) return;
  if (next) {
    if (!profile(next)?.enabled || config.tools?.[profile(next).engine] === false)
      return warn(t('Previous configuration unavailable. Check the team before sending.'));
    peer.checked = false;
    selectors(next, '', '');
  }
  restoreVerification(r);
  references = next ? [] : r.references || [];
  renderReferences();
  task.value = latestReport(r)?.original?.replay
    ? t(
        'The current tests passed, but the original tests did not. Compare the two results, fix the implementation and preserve the original assertions. Verify both suites.',
      )
    : t('Fix the failed tests above. Preserve the original assertions and verify the fix.');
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
  if (r.delivery.check_only) {
    node('div', runners[r.delivery.suite] + ' · ' + t('Local tests only'), 'meta', box);
  } else
    node(
      'div',
      [
        r.delivery.suite.toUpperCase(),
        t('Repairs ') + Math.max(0, (last?.attempt || 1) - 1) + ' / ' + r.delivery.repairs,
        t('Checks passed ') + n + ' / ' + reports.length,
        r.peer_review ? t('Peer review') : t('Solo'),
      ].join('   ·   '),
      'meta',
      box,
    );
  const report = latestReport(r);
  renderComparison(r, reports, box);
  if (!active(r)) keepOriginals(r, box);
  if (r.status === 'failed') {
    // A failed assertion alone cannot explain a denied edit or a blocked
    // review. Keep the agent's account separate from independent evidence.
    const note = r.events.findLast((e) => e.type === 'turn_finished' && e.final_text);
    if (note) {
      const details = node('details', '', 'agentNote', box);
      const author = [r.assignment?.lead, r.assignment?.reviewer].find(
        (p) => p?.engine === note.agent,
      );
      node('summary', (author?.name || agent(note.agent)) + ' · ' + t('Agent notes'), '', details);
      node('div', note.final_text, 'content', details);
    }
  }
  if (readOnly) return;
  const actions = node('div', '', 'reportActions', box);
  if (
    r.status === 'failed' &&
    last?.phase !== 'blocked' &&
    report &&
    !report.passed &&
    report.exit_code !== null
  ) {
    action(actions, 'Prepare fix', () => repairDraft(r), 'repairAction');
    // Stay in this conversation so the new engine inherits the same
    // original tests. A click creates an editable draft, never a model call.
    const previous = r.assignment?.lead?.engine || profile(lead.value)?.engine;
    const next = enabled().find((p) => p.engine !== previous && config.tools?.[p.engine] !== false);
    if (next) {
      const button = action(actions, '', () => repairDraft(r, next.id));
      button.textContent = format('Hand off to {name}', { name: next.name });
      button.title = t('Create a draft with failure evidence in this chat. Nothing is sent yet.');
    }
  }
  if (!active(r) && report) {
    action(actions, 'Run tests again', () => submitRun(r.delivery.suite, r.id)).title =
      runners[r.delivery.suite];
  }
  if (report) action(actions, 'View test report', () => openReport(r));
  if (!active(r) && report) {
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
        submitRun(suite.value);
    },
    'subtle',
  );
  function update() {
    command.textContent = runners[suite.value];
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
  const runner = localRunner();
  savedOriginals();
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
