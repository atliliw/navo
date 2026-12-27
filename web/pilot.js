// Trial-only UI. Starting is explicit. Derive metrics on demand from the
// existing local history. Only this allowlisted object can leave the page.
const trialKey = 'navo.pilot.v1';
const trialAnswers = ['independent', 'assisted', 'blocked'];
const trialIssues = ['none', 'setup', 'project', 'runner', 'report', 'other'];

function trialSummary(start, rows, now) {
  const day = 86400000;
  const checks = rows
    .filter(
      (r) =>
        r.delivery?.check_only &&
        r.created_at_ms >= start.at &&
        r.updated_at_ms >= r.created_at_ms &&
        r.updated_at_ms <= now &&
        ['completed', 'failed'].includes(r.status) &&
        r.phase !== 'blocked' &&
        (r.last_check?.tests > 0 || r.last_check?.diagnostic?.failed > 0),
    )
    .sort((a, b) => a.updated_at_ms - b.updated_at_ms);
  const first = checks[0]?.updated_at_ms;
  const repeated =
    first !== undefined &&
    checks.some((row) => row.created_at_ms >= first + day && row.updated_at_ms <= first + 7 * day);
  return {
    format: 'navo-pilot-1',
    participant: start.id,
    first_seconds: first === undefined ? null : Math.ceil((first - start.at) / 1000),
    outcome: trialAnswers.includes(start.outcome) ? start.outcome : null,
    issue: trialIssues.includes(start.issue) ? start.issue : null,
    return_check:
      first === undefined
        ? 'no_result'
        : repeated
          ? 'returned'
          : now >= first + 7 * day
            ? 'not_returned'
            : 'pending',
  };
}

function showTrial() {
  const dialog = el('pilotDialog');
  const body = el('pilotBody');
  body.replaceChildren();
  const session = JSON.parse(localStorage.getItem(trialKey) || 'null');
  const para = (text) => node('p', t(text), '', body);
  if (!session) {
    node('h3', t('Can you check your project without help?'), '', body);
    para(
      'Use a trusted project with an existing test suite. Get a local test result without calling an agent. The built-in example does not count.',
    );
    para(
      'Starting saves a random ID and start time in this browser. Navo uses local check history to calculate time to first result and a repeat check within seven days. Nothing is uploaded.',
    );
    action(
      body,
      'Start trial',
      () => {
        localStorage.setItem(trialKey, JSON.stringify({ id: crypto.randomUUID(), at: Date.now() }));
        dialog.close();
        warn(t('Trial started. Reopen Trial feedback to review your result.'));
      },
      'primary',
    );
  } else {
    const stats = trialSummary(session, allSessions, Date.now());
    const facts = node('div', '', 'trialFacts', body);
    for (const [caption, value] of [
      [
        'First local result',
        stats.first_seconds === null
          ? t('No result yet')
          : format('{n} seconds', { n: stats.first_seconds }),
      ],
      [
        'Repeat check in 24–168 hours',
        t(
          {
            no_result: 'No result yet',
            returned: 'Recorded',
            pending: 'Still observing',
            not_returned: 'No repeat check',
          }[stats.return_check],
        ),
      ],
    ]) {
      const card = node('div', '', '', facts);
      node('small', t(caption), '', card);
      node('b', value, '', card);
    }
    para(
      'Include only your own trusted project. A reported test failure counts. Missing runners, empty suites and examples do not.',
    );
    const answer = (caption, key, ids, labels) => {
      const field = node('label', t(caption), '', body);
      const select = node('select', '', '', field);
      options(
        select,
        [
          { id: '', name: t('Choose an answer') },
          ...ids.map((id, i) => ({ id, name: t(labels[i]) })),
        ],
        session[key],
      );
      select.onchange = () => {
        session[key] = select.value;
        localStorage.setItem(trialKey, JSON.stringify(session));
        preview();
      };
    };
    answer('Did you get your own test result?', 'outcome', trialAnswers, [
      'Yes, on my own',
      'Yes, with help',
      'I could not finish',
    ]);
    answer('What slowed you down most?', 'issue', trialIssues, [
      'Nothing',
      'Installation or setup',
      'Finding my project',
      'Running the right tests',
      'Understanding the result',
      'Something else',
    ]);
    para(
      'The file contains only a random ID, time to first result, repeat status, your two answers and the format version. Share it manually if you choose.',
    );
    const details = node('details', '', '', body);
    node('summary', t('Preview feedback file'), '', details);
    const json = node('pre', '', '', details);
    const hint = node('p', '', '', body);
    const buttons = node('div', '', 'trialActions', body);
    const download = action(
      buttons,
      'Save feedback file',
      () => {
        const link = document.createElement('a');
        const url = URL.createObjectURL(new Blob([json.textContent], { type: 'application/json' }));
        link.href = url;
        link.download = 'navo-trial-' + stats.participant.slice(0, 8) + '.json';
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 3000);
      },
      'primary',
    );
    action(
      buttons,
      'Clear trial data',
      () => {
        if (
          !confirm(
            t('Clear this trial ID, timer and answers? Your project and test history stay intact.'),
          )
        )
          return;
        localStorage.removeItem(trialKey);
        dialog.close();
      },
      'subtle',
    );
    function preview() {
      const data = trialSummary(session, allSessions, Date.now());
      json.textContent = JSON.stringify(data, null, 2);
      hint.textContent =
        data.outcome && data.outcome !== 'blocked' && data.first_seconds === null
          ? t('No local result recorded. Run a project check or select “I could not finish”.')
          : '';
      download.disabled =
        !data.outcome || !data.issue || (data.first_seconds === null && data.outcome !== 'blocked');
    }
    preview();
  }
  dialog.showModal();
}

if (typeof module !== 'undefined') module.exports = { trialSummary, trialAnswers, trialIssues };
