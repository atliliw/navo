// P1-01 no-model shipping regression demo.
// The browser calls POST /api/regression-demo only after a user click. The
// backend builds a disposable Git fixture and runs the shared regression
// engine. The static fallback below is always labelled as recorded and never
// pretends that tests ran on this device.
const regressionDemoRecorded = {
  kind: 'recorded',
  model_calls: 0,
  candidates: [
    {
      id: 'green_at_101',
      code: 'exports.fee = total => total >= 101 ? 0 : 5;',
      test_source: `const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');

test('orders at 101 ship free', () => {
  assert.equal(fee(101), 0);
});
`,
      verification: {
        spec: {
          scope: 'targeted',
          targets: ['shipping.test.cjs', 'shipping.regression.test.cjs'],
          regression: {
            case_id: 'shipping-100-free',
            worker_id: 'regression-worker',
            expected: 'At 100 the shipping fee is 0 (orders of 100 or more ship free).',
            path: 'shipping.regression.test.cjs',
            name: 'orders at 101 ship free',
            new_file: true,
          },
          reason: 'Check whether the new test for the shipping fee reproduces the 100 boundary bug.',
        },
        outcome: 'not_reproduced',
        before: 'passed',
        after: 'passed',
        detail:
          'The new test passed on the old code as well, so it does not prove the fee at 100 is fixed.',
        elapsed_ms: 0,
        test_digest: 'recorded',
        protected_passed: true,
      },
    },
    {
      id: 'fixed_at_100',
      code: 'exports.fee = total => total >= 100 ? 0 : 5;',
      test_source: `const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');

test('orders at 100 ship free', () => {
  assert.equal(fee(100), 0);
});
`,
      verification: {
        spec: {
          scope: 'targeted',
          targets: ['shipping.test.cjs', 'shipping.regression.test.cjs'],
          regression: {
            case_id: 'shipping-100-free',
            worker_id: 'regression-worker',
            expected: 'At 100 the shipping fee is 0 (orders of 100 or more ship free).',
            path: 'shipping.regression.test.cjs',
            name: 'orders at 100 ship free',
            new_file: true,
          },
          reason: 'Check whether the new test for the shipping fee reproduces the 100 boundary bug.',
        },
        outcome: 'fixed',
        before: 'assertion_failed',
        after: 'passed',
        detail:
          'The new test failed on the old code with an assertion error and passed on the candidate.',
        elapsed_ms: 0,
        test_digest: 'recorded',
        protected_passed: true,
      },
    },
  ],
};

// State survives example rerenders and language switches so a completed result
// is not silently replaced by an unlabeled empty panel.
let regressionDemoState = {
  result: null,
  recorded: false,
  running: false,
  error: '',
};

const regressionDemoMeta = {
  green_at_101: {
    title: 'A · Suite is green, but the test only checks 101',
    note: 'This candidate changes the boundary to 101 and adds a test that only checks 101.',
  },
  fixed_at_100: {
    title: 'B · Real fix at the 100 boundary',
    note: 'This candidate changes the boundary to 100 and adds a test for the fee at 100.',
  },
};

const regressionDemoOutcomeKeys = {
  fixed: 'Reproduced and fixed',
  not_reproduced: 'Not reproduced',
  still_failing: 'Still failing',
  regressed: 'Regressed',
  inconclusive: 'Inconclusive',
  target_passed: 'Target passed',
  target_failed: 'Target failed',
};

const regressionDemoStateKeys = {
  passed: 'Passed',
  assertion_failed: 'Assertion failed',
  unknown: 'Unknown',
  not_run: 'Not run',
};

function regressionDemoOutcomeKey(outcome) {
  return regressionDemoOutcomeKeys[outcome] || 'Inconclusive';
}

function regressionDemoOutcomeClass(outcome) {
  if (outcome === 'fixed' || outcome === 'target_passed') return 'is-pass';
  if (outcome === 'still_failing' || outcome === 'regressed' || outcome === 'target_failed')
    return 'is-fail';
  return 'is-warn';
}

function regressionDemoStateKey(state) {
  return regressionDemoStateKeys[state] || 'Unknown';
}

function regressionDemoStateClass(state) {
  if (state === 'passed') return 'is-pass';
  if (state === 'assertion_failed') return 'is-fail';
  return 'is-warn';
}

function regressionDemoNodeAvailable() {
  return !(
    typeof config === 'object' &&
    config &&
    config.tools &&
    config.tools.node === false
  );
}

// Mount inside the existing shipping example. Can receive the `.shipping` box,
// a parent containing it, or nothing (the visible overview example is used).
function initRegressionDemo(parent) {
  const host =
    parent ||
    (typeof manager !== 'undefined' && manager ? manager.querySelector('.shipping') : null);
  if (!host) return null;
  const target =
    host.classList && host.classList.contains('shipping')
      ? host
      : host.querySelector('.shipping');
  if (!target) return null;
  Array.from(target.children)
    .filter((child) => child.classList && child.classList.contains('regressionDemo'))
    .forEach((old) => old.remove());
  const section = node('section', '', 'regressionDemo', target);
  regressionDemoRender(section);
  return section;
}

async function regressionDemoRun() {
  if (regressionDemoState.running) return;
  if (!regressionDemoNodeAvailable()) {
    regressionDemoState.recorded = true;
    regressionDemoState.result = null;
    regressionDemoState.error = '';
    regressionDemoRefresh();
    return;
  }
  regressionDemoState.running = true;
  regressionDemoState.recorded = false;
  regressionDemoState.result = null;
  regressionDemoState.error = '';
  regressionDemoRefresh();
  try {
    regressionDemoState.result = await api('regression-demo', {});
  } catch (error) {
    regressionDemoState.error = error.message || 'Could not run the regression demo.';
    // Missing Node is the documented fallback case: after this user click,
    // show the clearly labelled recorded results instead of a dead end.
    if (error.data && error.data.code === 'node_unavailable')
      regressionDemoState.recorded = true;
  } finally {
    regressionDemoState.running = false;
    regressionDemoRefresh();
  }
}

function regressionDemoShowRecorded() {
  regressionDemoState.recorded = true;
  regressionDemoState.result = null;
  regressionDemoState.running = false;
  regressionDemoRefresh();
}

function regressionDemoRefresh() {
  document.querySelectorAll('.regressionDemo').forEach((section) => {
    regressionDemoRender(section);
  });
}

function regressionDemoRender(section) {
  section.replaceChildren();
  section.setAttribute('aria-label', t('Does the new regression test catch the bug?'));
  const state = regressionDemoState;
  const nodeAvailable = regressionDemoNodeAvailable();
  const recorded = state.recorded;
  const source = recorded ? regressionDemoRecorded : state.result;

  const head = node('div', '', 'regressionDemoHead', section);
  const copy = node('div', '', 'regressionDemoIntro', head);
  const tagKey = recorded
    ? 'Recorded regression demo · No tests ran on this device'
    : source
      ? 'Live regression demo · Node.js · No model calls'
      : 'Regression demo · No model calls';
  node('strong', t(tagKey), 'regressionDemoTag', copy);
  node('h3', t('Does the new regression test catch the bug?'), '', copy);
  node(
    'p',
    t(
      'Both candidates pass the existing tests. Navo runs the same new regression test against the old code and each candidate. A test only proves a fix when it fails before and passes after.',
    ),
    '',
    copy,
  );
  node(
    'p',
    t(
      'Requirement: at exactly 100 the fee is 0. The existing tests only check 99 and 101, so the old code still passes them.',
    ),
    'regressionDemoPremise',
    copy,
  );

  const actions = node('div', '', 'regressionDemoActions', head);
  if (nodeAvailable && !recorded) {
    const key = state.running
      ? 'Running both candidates…'
      : source
        ? 'Run again'
        : 'Run regression demo';
    const button = action(actions, key, regressionDemoRun, 'primary');
    button.disabled = state.running;
  } else if (!nodeAvailable && !recorded) {
    action(actions, 'View recorded demo', regressionDemoShowRecorded, 'primary');
  } else if (recorded && nodeAvailable) {
    action(actions, 'Run live check', regressionDemoRun, 'subtle');
  }
  if (!recorded && state.error && nodeAvailable) {
    action(actions, 'View recorded demo', regressionDemoShowRecorded, 'subtle');
  }

  if (state.error) {
    const error = node('p', state.error, 'regressionDemoError', section);
    error.setAttribute('role', 'alert');
  }
  if (!nodeAvailable && !recorded) {
    node(
      'p',
      t(
        'Node.js was not found on PATH. View the recorded results, or run the demo where Node.js 22 or newer is installed.',
      ),
      'regressionDemoNotice',
      section,
    );
  }
  if (!source) return;

  node(
    'p',
    t(
      recorded
        ? 'Recorded from a previous local run. No tests ran on this device; the source and results are shown for illustration.'
        : 'Only the listed test files ran in a disposable Git repository. No model calls, no full project suite. The temporary repository was removed.',
    ),
    recorded ? 'regressionDemoRecordedNote' : 'regressionDemoNotice',
    section,
  );
  const grid = node('div', '', 'regressionDemoGrid', section);
  const candidates = Array.isArray(source.candidates) ? source.candidates : [];
  for (const candidate of candidates)
    regressionDemoBuildCard(grid, candidate, recorded);
  node(
    'p',
    t('Runs in a disposable Git repository. Your project and chat history stay untouched.'),
    'regressionDemoFoot',
    section,
  );
}

function regressionDemoBuildCard(parent, candidate, recorded) {
  const verification = candidate.verification || {};
  const meta = regressionDemoMeta[candidate.id] || {
    title: 'Regression candidate',
    note: '',
  };
  const card = node('article', '', 'regressionDemoCard', parent);
  card.dataset.outcome = verification.outcome || 'inconclusive';
  const head = node('div', '', 'regressionDemoCardHead', card);
  node('h4', t(meta.title), '', head);
  node(
    'span',
    t(regressionDemoOutcomeKey(verification.outcome)),
    'regressionDemoVerdict ' + regressionDemoOutcomeClass(verification.outcome),
    head,
  );
  node('code', candidate.code || '', 'regressionDemoCode', card);
  const rows = node('div', '', 'regressionDemoRows', card);
  const checked =
    verification.after === 'passed' && verification.protected_passed === true;
  regressionDemoRow(
    rows,
    'Checked tests',
    checked ? 'Passed' : 'Not verified',
    checked ? 'is-pass' : 'is-fail',
  );
  regressionDemoRow(
    rows,
    'Old code · before',
    regressionDemoStateKey(verification.before),
    regressionDemoStateClass(verification.before),
  );
  regressionDemoRow(
    rows,
    'Candidate · after',
    regressionDemoStateKey(verification.after),
    regressionDemoStateClass(verification.after),
  );
  regressionDemoRow(
    rows,
    'Protected original tests',
    verification.protected_passed === true ? 'Passed' : 'Did not pass',
    verification.protected_passed === true ? 'is-pass' : 'is-fail',
  );
  if (meta.note) node('p', t(meta.note), 'regressionDemoNote', card);
  if (verification.detail)
    node('p', verification.detail, 'regressionDemoDetail', card);

  const details = node('details', '', 'regressionDemoDetails', card);
  node('summary', t('View test source and scope'), '', details);
  const spec = verification.spec || {};
  const regression = spec.regression || {};
  const facts = node('dl', '', 'regressionDemoFacts', details);
  regressionDemoFact(facts, 'Test file', regression.path || '—');
  regressionDemoFact(facts, 'Case name', regression.name || '—');
  regressionDemoFact(facts, 'Expected', regression.expected || '—');
  regressionDemoFact(facts, 'Worker', regression.worker_id || '—');
  regressionDemoFact(
    facts,
    'Targets',
    Array.isArray(spec.targets) && spec.targets.length ? spec.targets.join(', ') : '—',
  );
  regressionDemoFact(facts, 'Outcome', verification.outcome || '—');
  regressionDemoFact(
    facts,
    'Duration',
    recorded
      ? t('Recorded')
      : typeof verification.elapsed_ms === 'number'
        ? format('{ms} ms', { ms: verification.elapsed_ms })
        : '—',
  );
  regressionDemoFact(facts, 'Test digest', verification.test_digest || '—');
  node('h5', t('Regression test source'), '', details);
  node('pre', candidate.test_source || '', '', details);
  node('h5', t('Candidate code'), '', details);
  node('pre', candidate.code || '', '', details);
}

function regressionDemoRow(parent, labelKey, valueKey, cls) {
  const row = node('div', '', 'regressionDemoRow', parent);
  node('span', t(labelKey), '', row);
  node('b', t(valueKey), cls, row);
}

function regressionDemoFact(parent, labelKey, value) {
  const row = node('div', '', 'regressionDemoFact', parent);
  node('dt', t(labelKey), '', row);
  node('dd', String(value), '', row);
}
