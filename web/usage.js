// Per-call usage panel shared by the chat evidence block and the manager.
// Prompt bytes, reported tokens and missing-usage calls stay separate, and
// the server total is shown without adding handoff summaries again.
function usagePhaseName(phase) {
  if (!phase) return t('Call');
  if (typeof phaseKeys !== 'undefined' && Object.hasOwn(phaseKeys, phase))
    return t(deliveryPhaseKey(phase));
  return phase;
}

// A call without reported usage is marked with the synthetic `missing_usage`
// stop reason even when no token cap blocked later calls. Show that as unknown
// rather than a blocked message; keep actual stop reasons unchanged.
function usageCallStopReasonKey(call) {
  if (!call || typeof call !== 'object') return '';
  const reason = typeof call.stop_reason === 'string' ? call.stop_reason : '';
  if (!reason) return '';
  if (reason === 'missing_usage') return 'Usage unknown';
  return stopReasonKey(reason);
}

function usageProfileName(id) {
  if (!id) return '';
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const profile = profiles.find((item) => item.id === id);
  return profile?.name || id;
}

function renderUsagePanel(runId, parent) {
  if (!parent || !runId) return;
  const box = node('div', '', 'usageReport', parent);
  let request = 0;

  function load() {
    const ticket = ++request;
    box.replaceChildren();
    const head = node('div', '', 'grouphead', box);
    node('b', t('Usage by call'), '', head);
    const refresh = action(head, 'Refresh usage', () => load(), 'subtle');
    refresh.disabled = true;
    node('div', t('Loading usage…'), 'meta', box);
    api('sessions/' + encodeURIComponent(runId) + '/usage')
      .then((data) => {
        if (ticket !== request) return;
        draw(data);
      })
      .catch((error) => {
        if (ticket !== request) return;
        box.replaceChildren();
        const bar = node('div', '', 'grouphead', box);
        node('b', t('Usage by call'), '', bar);
        action(bar, 'Refresh usage', () => load(), 'subtle');
        node(
          'div',
          error.status === 404
            ? t('Usage unavailable for this run.')
            : error.message || t('Could not load usage.'),
          'error usageError',
          box,
        );
      });
  }

  function draw(data) {
    const model = usageModel(data);
    box.replaceChildren();
    const head = node('div', '', 'grouphead', box);
    node('b', t('Usage by call'), '', head);
    action(head, 'Refresh usage', () => load(), 'subtle');
    if (!model) {
      node('div', t('Usage unavailable for this run.'), 'meta', box);
      return;
    }
    const grid = node('div', '', 'usageStats', box);
    const cards = [
      ['Text sent', format('{n} bytes', { n: metric(model.prompt_bytes) }), false],
      ['Reported tokens', metric(model.total_tokens), false],
      ['Agent calls', format('{n} call(s)', { n: model.calls.length }), false],
      [
        'Missing usage',
        model.missing_usage > 0 ? format('{n} call(s)', { n: model.missing_usage }) : t('None'),
        model.missing_usage > 0,
      ],
    ];
    for (const [caption, value, missing] of cards) {
      const card = node('div', '', 'budgetCard' + (missing ? ' missing' : ''), grid);
      node('small', t(caption), '', card);
      node('b', value, '', card);
    }
    if (model.phases.length) {
      const phaseBox = node('div', '', 'usagePhases', box);
      for (const phase of model.phases) {
        const row = node('div', '', 'usagePhase', phaseBox);
        node('b', usagePhaseName(phase.phase), '', row);
        node('span', format('{n} call(s)', { n: phase.calls }), '', row);
        node('span', (phase.elapsed_ms / 1000).toFixed(1) + ' s', '', row);
        node('span', format('{n} reported tokens', { n: metric(phase.reported_tokens) }), '', row);
        if (phase.missing_usage)
          node('span', format('Missing usage: {n}', { n: phase.missing_usage }), 'missing', row);
      }
    }
    if (model.legacy)
      node(
        'div',
        t(
          'Legacy record: only combined totals are available; calls are not listed and totals are not added across handoffs.',
        ),
        'usageNote warn',
        box,
      );
    if (model.missing_usage > 0)
      node(
        'div',
        t('Some agent calls did not report usage; token totals are incomplete.'),
        'usageWarning',
        box,
      );
    if (model.calls.length) {
      const details = node('details', '', 'usageCalls', box);
      details.open = true;
      node('summary', format('Calls · {n}', { n: model.calls.length }), '', details);
      for (const call of model.calls) {
        const row = node('div', '', 'usageCall' + (call.missing_usage ? ' missing' : ''), details);
        const line = node('div', '', 'usageCallHead', row);
        node('b', usagePhaseName(call.phase), '', line);
        const profile = usageProfileName(call.profile_id);
        if (profile) node('span', profile, 'meta', line);
        const destination = [call.model, call.endpoint].filter(Boolean).join(' · ');
        if (destination) node('span', destination, 'meta usageCallDestination', line);
        node('span', (call.elapsed_ms / 1000).toFixed(1) + ' s', 'meta', line);
        const bits = [
          format('Prompt {n} bytes', { n: metric(call.prompt_bytes) }),
          call.missing_usage
            ? t('Tokens unknown')
            : format('Input {n}', { n: metric(call.input_tokens) }),
          call.missing_usage ? '' : format('Output {n}', { n: metric(call.output_tokens) }),
          call.cache_read_tokens
            ? format('Cache read {n}', { n: metric(call.cache_read_tokens) })
            : '',
          call.cache_write_tokens
            ? format('Cache write {n}', { n: metric(call.cache_write_tokens) })
            : '',
          call.stop_reason ? t(usageCallStopReasonKey(call)) : '',
        ].filter(Boolean);
        node('div', bits.join('  ·  '), 'meta usageCallMeta', row);
      }
      node(
        'div',
        t(
          'Reported tokens only. Cache fields depend on each provider and CLI and are listed separately. Totals are deduplicated by call ID across handoffs.',
        ),
        'usageNote',
        box,
      );
      node(
        'div',
        t(
          'Navo records the UTF-8 bytes of the text it sends. Tool activity, hidden system text or provider-side input may not be visible.',
        ),
        'usageNote',
        box,
      );
    } else if (!model.legacy) {
      node('div', t('No calls recorded for this task yet.'), 'meta', box);
    }
  }

  load();
}

if (typeof module !== 'undefined') module.exports = { usageCallStopReasonKey };
