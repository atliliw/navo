// Selections belong to the current draft. The server resolves IDs again at
// submission and saves an immutable copy of the quoted text with the run.
let references = [];
const recall = el('recall'),
  recallQuery = el('recallQuery'),
  recallList = el('recallList'),
  recallFooter = el('recallFooter'),
  recallStatus = el('recallStatus');
let lookup = 0,
  recallTimer;

function renderReferences() {
  const tray = el('references');
  tray.hidden = !references.length;
  tray.replaceChildren();
  references.forEach((ref, i) => {
    const chip = node('div', '', 'sourceChip', tray);
    const inspect = action(chip, '', () => inspectSources([ref], i), 'sourceTitle');
    inspect.title = ref.title;
    inspect.insertAdjacentHTML('afterbegin', icon(ref.engine, 15));
    node('span', '[' + (i + 1) + '] ' + ref.title, '', inspect);
    const remove = action(chip, '', () => {
      references = references.filter((item) => item.id !== ref.id);
      renderReferences();
      task.focus();
    });
    remove.innerHTML = icon('close', 13);
    remove.title = t('Remove reference');
    remove.setAttribute('aria-label', remove.title);
  });
}

function showSources(turn, parent) {
  const n = turn.references?.length || turn.reference_count;
  if (!n) return;
  const button = action(
    parent,
    '',
    async () => {
      const ticket = epoch;
      try {
        const record = turn.references ? turn : await api('sessions/' + turn.id);
        if (ticket === epoch) inspectSources(record.references);
      } catch (e) {
        warn(e);
      }
    },
    'sourceCount',
  );
  button.textContent = format('Project memory · {n}', { n });
  button.insertAdjacentHTML('afterbegin', icon('memory', 15));
}

function beginRecall(title, searchable = false) {
  ++lookup;
  clearTimeout(recallTimer);
  el('recallTitle').textContent = t(title);
  el('recallProject').textContent = shortName(config.workspace);
  el('recallProject').title = config.workspace;
  el('recallSearch').hidden = !searchable;
  recallStatus.textContent = '';
  recallList.replaceChildren();
  recallFooter.replaceChildren();
  recall.showModal();
}

function sourceCard(ref, expanded = false, number = null) {
  const card = node('section', '', 'memoryCard', recallList);
  const head = node('div', '', 'memoryHead', card);
  const author = node('span', ref.agent, ref.engine, head);
  author.insertAdjacentHTML('afterbegin', icon(ref.engine, 16));
  node('span', time(ref.updated_at_ms), '', head);
  if (ref.truncated) node('span', t('Excerpt'), '', head);
  const details = node('details', '', '', card);
  details.open = expanded;
  const label = node(
    'summary',
    (number === null ? '' : '[' + number + '] ') + ref.title,
    '',
    details,
  );
  label.title = ref.title;
  node('div', ref.text, 'memoryBody', details);
  if (!expanded) node('p', ref.text, 'memoryPreview', card);
  return head;
}

function inspectSources(refs, offset = 0) {
  beginRecall('Project memory');
  refs.forEach((ref, i) => {
    const head = sourceCard(ref, true, i + 1 + offset);
    action(head, 'Open source', () => {
      recall.close();
      openSession(ref.id);
    });
  });
}

function addReference(ref) {
  if (references.some((x) => x.id === ref.id)) return;
  if (references.length >= 3) {
    warn(t('Choose up to three replies'));
    return;
  }
  references = [...references, ref];
  renderReferences();
}

function searchMemory(immediate = false) {
  const ticket = ++lookup;
  const project = config.workspace;
  const query = recallQuery.value.trim();
  clearTimeout(recallTimer);
  recallList.replaceChildren();
  recallStatus.textContent = t('Searching…');
  recallTimer = setTimeout(
    async () => {
      try {
        const rows = await api('memory/search', { project, query });
        if (ticket !== lookup || !recall.open || config.workspace !== project) return;
        recallStatus.textContent = t(
          rows.length
            ? query
              ? 'Matching replies'
              : 'Recent replies'
            : query
              ? 'No matching replies'
              : 'Completed replies in this project will appear here.',
        );
        for (const row of rows) {
          const head = sourceCard(row);
          const attached = references.some((x) => x.id === row.id);
          const btn = action(
            head,
            attached ? 'Attached' : 'Attach',
            () => {
              if (busy) return;
              addReference(row);
              recall.close();
              task.focus();
            },
            'attachReply',
          );
          btn.disabled = attached || references.length >= 3;
        }
      } catch (e) {
        if (ticket === lookup) recallStatus.textContent = t(e.message);
      }
    },
    immediate ? 0 : 220,
  );
}

function handoffButton(turn, parent) {
  if (turn.status !== 'completed') return;
  const button = action(
    parent,
    'Hand off',
    async () => {
      if (busy || !config) return;
      const project = config.workspace;
      beginRecall('Hand off');
      const ticket = lookup;
      recallStatus.textContent = t('Loading…');
      try {
        const [ref] = await api('memory/search', { project, source: turn.id });
        if (ticket !== lookup || !recall.open || config.workspace !== project) return;
        if (!ref) throw Error(t('Reply unavailable in this project'));
        sourceCard(ref, true);
        const targets = enabled().filter(
          (p) => p.engine !== ref.engine || (ref.engine === 'api' && p.id !== ref.profile_id),
        );
        if (!targets.length) {
          recallStatus.textContent = t('Enable another agent to hand off.');
          return;
        }
        const existing = drafts.get('draft:' + project);
        recallStatus.textContent = t(
          existing?.text || existing?.references.length
            ? 'Your existing draft will be kept. Review it before sending.'
            : 'Start a new draft with this reply. Nothing is sent yet.',
        );
        const target = node('select', '', '', recallFooter);
        options(target, targets, targets[0].id);
        target.setAttribute('aria-label', t('Next agent'));
        const start = action(
          recallFooter,
          'Create draft',
          async () => {
            if (busy || config.workspace !== project) return;
            const next = target.value;
            recall.close();
            await openSession('', { folder: project });
            if (selected || config.workspace !== project) return;
            peer.checked = false;
            selectors(next, '', '');
            addReference(ref);
            task.focus();
          },
          'startHandoff',
        );
        if (existing?.references.length >= 3 && !existing.references.some((r) => r.id === ref.id)) {
          start.disabled = true;
          recallStatus.textContent = t('Remove a reference from the new task draft first.');
        }
      } catch (e) {
        if (ticket === lookup) recallStatus.textContent = t(e.message);
      }
    },
    'handoff',
  );
  button.insertAdjacentHTML('afterbegin', icon('arrow', 14));
}

el('memory').onclick = () => {
  if (!config || busy) return;
  beginRecall('Project memory', true);
  recallQuery.placeholder = t('Search questions and replies');
  recallQuery.value = '';
  recallQuery.focus();
  node('span', t('Local search · Only attached replies go to the agent.'), '', recallFooter);
  node('strong', references.length + ' / 3', '', recallFooter);
  searchMemory(true);
};
recallQuery.oninput = () => searchMemory();
el('recallClose').onclick = () => recall.close();
recall.onclose = () => {
  ++lookup;
  clearTimeout(recallTimer);
  recallList.replaceChildren();
};
