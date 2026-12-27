// Retaining source files is always an explicit choice. Only an existing
// session ID and the requested action cross the browser API boundary.
function keepOriginals(run, parent) {
  if (!config?.can_keep_originals) return;
  const baseline = run.events.find((e) => e.type === 'test_baseline' && e.files);
  if (!baseline) return;
  const bar = node('div', '', 'originalChoice', parent);
  const label = node('span', '', '', bar);
  const button = action(
    bar,
    '',
    async () => {
      if (button.disabled) return;
      const keep = button.dataset.mode === 'keep';
      if (
        !confirm(
          t(
            keep
              ? 'Save the original test files encrypted for this Windows account? Navo can reuse them after a restart. Remove saved copies in Delivery.'
              : 'Remove this encrypted copy for every check sharing these originals? Current project files and reports will stay intact.',
          ),
        )
      )
        return;
      button.disabled = true;
      try {
        const records = await api('originals', { id: run.id, keep });
        update(records);
        // The expanded report and the chat may show the same original.
        if (el('testReport').open) lastRender = '';
      } catch (err) {
        warn(err);
        button.disabled = false;
      }
    },
    'subtle',
  );
  function update(rows) {
    const kept = rows.some((row) => row.digest === baseline.digest);
    label.textContent = t(kept ? 'Encrypted for this Windows account' : 'Not saved for restart');
    button.textContent = t(kept ? 'Remove saved copy' : 'Keep original tests');
    button.dataset.mode = kept ? 'remove' : 'keep';
    button.disabled = false;
  }
  button.disabled = true;
  api('originals')
    .then(update)
    .catch(() => {
      label.textContent = t('Cannot list saved originals.');
      button.hidden = true;
    });
}

function savedOriginals() {
  if (!config?.can_keep_originals) return;
  const box = node('details', '', 'savedOriginals', manager);
  box.hidden = true;
  const show = (rows) => {
    box.hidden = !rows.length;
    box.replaceChildren();
    node(
      'summary',
      format('Saved originals · {n} of 8 across all projects', { n: rows.length }),
      '',
      box,
    );
    for (const item of rows.sort((a, b) => b.created_at_ms - a.created_at_ms)) {
      const row = node('div', '', 'originalChoice', box);
      const info = node(
        'span',
        [
          shortName(item.workspace),
          time(item.created_at_ms),
          { node: 'Node.js', cargo: 'Cargo', python: 'Python' }[item.suite],
          item.digest.slice(0, 10),
        ].join(' · '),
        '',
        row,
      );
      info.title = item.workspace;
      const remove = action(
        row,
        'Remove saved copy',
        async () => {
          if (
            !confirm(
              t(
                'Remove this encrypted copy for every check sharing these originals? Current project files and reports will stay intact.',
              ),
            )
          )
            return;
          remove.disabled = true;
          try {
            show(await api('originals', { id: item.id, keep: false }));
          } catch (err) {
            warn(err);
            remove.disabled = false;
          }
        },
        'subtle',
      );
    }
  };
  api('originals')
    .then(show)
    .catch(() => {
      box.hidden = false;
      node('summary', t('Cannot list saved originals.'), '', box);
    });
}
