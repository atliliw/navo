// This example never uses the active workspace. Keep the result across
// language switches and clearly distinguish a recorded trace from a live run.
let sampleResult = null,
  sampleRunning = false,
  sampleError = '';
const recordedShipping = {
  before: { tests: 2, passed: false, diagnostic: { failed: 1 } },
  changed_test: [
    { tests: 3, passed: true },
    { tests: 2, passed: false, diagnostic: { failed: 1 } },
  ],
  fixed_code: [
    { tests: 4, passed: true },
    { tests: 3, passed: true },
  ],
};

function welcome() {
  const guide = node('section', '', 'box welcomeGuide', manager);
  const guideHead = node('div', '', 'grouphead', guide);
  node('h3', t('From folder to verified patch'), '', guideHead);
  node(
    'p',
    t(
      'No agent sign-in is required for local checks. Ordinary chat works directly in the project folder and can change files; verified tasks ask before applying changes.',
    ),
    '',
    guide,
  );
  node(
    'div',
    format('Selected project · {path}', { path: config.workspace }),
    'meta welcomeProject',
    guide,
  );
  const steps = node('ol', '', 'guideSteps', guide);
  for (const step of [
    'Choose a trusted folder with tests. Navo runs only the commands shown below.',
    'Run a local check first. You get current test results and a protected original-test baseline without calling an agent.',
    'Start a verified task. It runs in a separate Git worktree when available; review changed files, the diff and both test results before applying.',
    'Set limits for time, agent calls and reported tokens. If a CLI fails, hand off to another agent; you confirm before anything is sent to another provider.',
  ])
    node('li', t(step), '', steps);
  const runnerFacts = node('div', '', 'runnerFacts', guide);
  for (const [key, name] of Object.entries({ node: 'Node.js', python: 'Python', cargo: 'Cargo' })) {
    const row = node('div', '', 'runnerFact', runnerFacts);
    node('strong', name, '', row);
    node('code', verificationCommands[key], '', row);
    node(
      'span',
      t(config.tools?.[key] ? 'Found on PATH' : 'Not found on PATH'),
      config.tools?.[key] ? 'foundText' : 'error',
      row,
    );
    node('span', t(runnerScopeKey(key)), 'meta', row);
  }
  node(
    'div',
    t(
      'History and reports survive restarts. Candidate patches stay available for review; original tests can be reused after a restart only when an encrypted copy is kept.',
    ),
    'meta restartNote',
    guide,
  );
  shippingExample(manager);
  const canTest = Object.keys(runners).some((key) => config.tools[key]);
  const box = node('section', '', 'box tryProject', manager);
  const info = node('div', '', '', box);
  node('h3', t('Check your own project'), '', info);
  node(
    'p',
    t(
      canTest
        ? 'Choose a trusted folder and run its tests before your next edit. No agent required.'
        : 'Install Node.js, Python or Cargo and restart Navo to check a project. No agent required.',
    ),
    '',
    info,
  );
  const tools = node('div', '', 'toolList', info);
  for (const [key, name] of Object.entries({
    node: 'Node.js',
    python: 'Python',
    cargo: 'Cargo',
    claude: 'Claude Code',
    codex: 'Codex',
  })) {
    const present = config.tools?.[key];
    node('span', (present ? '✓ ' : '– ') + name, present ? 'found' : '', tools);
  }
  if (Object.values(config.tools).some(Boolean))
    node('small', t('✓ Found on PATH · Sign-in and versions have not been checked.'), '', info);
  node(
    'small',
    t(
      'Custom API agents work with a company gateway, your own model service or a local model without Claude Code or Codex installed.',
    ),
    '',
    info,
  );
  if (!canTest) return;
  const actions = node('div', '', 'welcomeActions', box);
  action(actions, 'Choose project folder', () => addFolder('delivery'), 'primary');
  action(actions, 'Test current folder', () => el('tab-delivery').click(), 'subtle');
}

async function runExample() {
  if (sampleRunning) return;
  sampleRunning = true;
  sampleError = '';
  sampleResult = null;
  refreshExample();
  try {
    sampleResult = await api('example', {});
  } catch (e) {
    sampleError = e.message;
  } finally {
    sampleRunning = false;
    refreshExample();
  }
}

function refreshExample() {
  const box = manager.querySelector('.shipping');
  if (box) renderExample(box);
}

function shippingExample(parent) {
  const box = node('section', '', 'shipping', parent);
  box.setAttribute('aria-live', 'polite');
  renderExample(box);
}

function renderExample(box) {
  box.replaceChildren();
  const recorded = sampleResult === recordedShipping;
  const intro = node('div', '', 'shippingIntro', box);
  const copy = node('div', '', '', intro);
  node(
    'strong',
    t(
      recorded
        ? 'Recorded example · No tests ran on this device'
        : sampleResult
          ? 'Live result · Node.js'
          : 'Shipping example · No model calls',
    ),
    'sampleTag',
    copy,
  );
  node('h2', t('Both patches pass. Which one ships for free?'), '', copy);
  node(
    'p',
    t('Orders of 100 or more ship free. At exactly 100, the checkout still charges 5.'),
    '',
    copy,
  );
  const buttons = node('div', '', 'welcomeActions', intro);
  if (config.tools.node) {
    action(
      buttons,
      sampleRunning ? 'Running tests…' : sampleResult ? 'Run again' : 'Run example',
      runExample,
      'primary',
    ).disabled = sampleRunning;
  }
  if ((!config.tools.node || sampleError) && !recorded) {
    action(
      buttons,
      'View recorded results',
      () => {
        sampleResult = recordedShipping;
        sampleError = '';
        refreshExample();
      },
      config.tools.node ? 'subtle' : 'primary',
    );
  }
  if (sampleError) node('p', sampleError, 'sampleFail', box);
  if (sampleResult) {
    const before = sampleResult.before;
    node('div', t('Before either patch') + ' · ' + countExample(before), 'beforeExample', box);
  }
  const grid = node('div', '', 'sampleGrid', box);
  patchCard(
    grid,
    'A · Change the expectation',
    'fee(100) → 5',
    'The customer still pays 5.',
    sampleResult?.changed_test,
  );
  patchCard(
    grid,
    'B · Fix the boundary and add a test',
    'total >= 100',
    'The customer pays 0. A new test also covers an empty cart.',
    sampleResult?.fixed_code,
  );
  const footer = !config.tools.node
    ? 'Install Node.js 22 or newer and restart Navo to run this example locally.'
    : 'Runs in a temporary folder. Your project and chat history stay untouched.';
  node('div', t(footer), 'sampleFoot', box);
  if (typeof initRegressionDemo === 'function') initRegressionDemo(box);
}

function countExample(report) {
  return [
    format('{n} passed', { n: report.tests }),
    report.diagnostic?.failed && format('{n} failed', { n: report.diagnostic.failed }),
  ]
    .filter(Boolean)
    .join(' · ');
}
function patchCard(parent, title, code, note, pair) {
  const panel = node('article', '', 'samplePatch', parent);
  node('h3', t(title), '', panel);
  node('code', code, '', panel);
  if (!pair) return;
  for (const [index, report] of pair.entries()) {
    const row = node('div', '', 'sampleRow', panel);
    node('span', t(index ? 'Original tests' : 'Current tests'), '', row);
    node('b', countExample(report), report.passed ? 'samplePass' : 'sampleFail', row);
  }
  const ok = pair.every((r) => r.passed);
  node('strong', t(ok ? 'Passed' : 'Not verified'), ok ? 'samplePass' : 'sampleFail', panel);
  node('p', t(note), '', panel);
  if (pair[0].log) {
    const details = node('details', '', '', panel);
    node('summary', t('View test report'), '', details);
    for (const [i, report] of pair.entries()) {
      node('h4', t(i ? 'Original tests' : 'Current tests'), '', details);
      node('pre', report.log, '', details);
    }
  }
}
