// Management views share the existing session polling loop and composer.
let catalog = { revision: 0, profiles: [], workflows: [] },
  page = 'overview',
  fingerprint = '';
let filterId = '';
// Activity page view selection survives polling repaints and is only changed
// by the page-head switch or an explicit openRunTrace call from chat.
let monitorView = 'dashboard';
const manager = el('manager'),
  flow = el('flow'),
  reviewer = el('reviewer');
const pages = {
  overview: ['Overview', 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z'],
  profiles: ['Agents', 'M4 7h16v13H4zM12 3v4M9 12v2m6-2v2M1 12v4m22-4v4'],
  connections: [
    'Connections',
    'M8 3v4M16 3v4M8 17v4M16 17v4M3 8h4M3 16h4M17 8h4M17 16h4M7 7h10v10H7z',
  ],
  delivery: ['Delivery', 'M12 2l9 4v6q-1 6-9 10-8-4-9-10V6zM8 12l3 3 5-6'],
  board: ['Task board', 'M3 4h18v16H3zM9 4v16M15 4v16M5 8h2m4 0h2m4 0h2'],
  workflows: ['Workflows', 'M3 4h6v6H3zM15 14h6v6h-6zM9 7h6q3 0 3 3v4M6 10v4q0 3 3 3h6'],
  monitor: ['Activity', 'M2 12h5l3-9 4 18 3-9h5'],
};
const profile = (id) => catalog.profiles.find((p) => p.id === id);
const usable = (f) => profile(f.lead)?.enabled && (!f.reviewer || profile(f.reviewer)?.enabled);
const enabled = () => catalog.profiles.filter((p) => p.enabled);
const metric = (n) => n.toLocaleString(en ? 'en-US' : 'zh-CN');
const time = (ms) =>
  new Date(ms).toLocaleString(en ? 'en-GB' : 'zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
function action(parent, title, fn, cls = '') {
  const btn = node('button', t(title), cls, parent);
  btn.type = 'button';
  btn.onclick = fn;
  return btn;
}
function options(select, rows, value) {
  select.replaceChildren(...rows.map((r) => new Option(r.name, r.id)));
  if (rows.some((r) => r.id === value)) select.value = value;
}
function selectors(id, review, workflow) {
  const f = catalog.workflows.find((x) => x.id === workflow && usable(x));
  options(
    flow,
    [{ id: '', name: t('Custom team') }, ...catalog.workflows.filter(usable)],
    f?.id || '',
  );
  options(lead, enabled(), f?.lead || id);
  options(
    reviewer,
    enabled().filter((p) => profilesCanPair(profile(lead.value), p)),
    f?.reviewer || review,
  );
  if (f) peer.checked = !!f.reviewer;
  else if (!reviewer.value) peer.checked = false;
  lockSelectors();
  preferences();
}
function lockSelectors() {
  const locked = busy || !!active(current);
  flow.disabled = locked;
  lead.disabled = locked || !!flow.value;
  peer.disabled = locked || !!flow.value || !reviewer.value;
  reviewer.hidden = !peer.checked;
  reviewer.disabled = locked || !!flow.value;
  if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
}
lead.onchange =
  peer.onchange =
  reviewer.onchange =
    () => {
      // Manual team changes apply to this task only. They never overwrite
      // the saved project default team.
      if (typeof noteTeamManual === 'function') noteTeamManual();
      localStorage.setItem('agentHub.lead', lead.value);
      localStorage.setItem('agentHub.peerReview', peer.checked);
      selectors(lead.value, reviewer.value, '');
    };
flow.onchange = () => {
  if (typeof noteTeamManual === 'function') noteTeamManual();
  selectors(lead.value, reviewer.value, flow.value);
};
async function compose(id, workflow) {
  if (!config || busy) return;
  await openSession('');
  if (id || workflow) {
    // Explicit choices apply to this task only. They never overwrite the
    // saved project default team, and openSession keeps any draft text.
    if (typeof noteTeamManual === 'function') noteTeamManual();
    if (workflow) {
      selectors(id || lead.value, reviewer.value, workflow);
    } else {
      // Choosing one agent explicitly means a single agent: clear workflow
      // and peer review for this task.
      peer.checked = false;
      selectors(id, '', '');
    }
  } else {
    selectors(lead.value, reviewer.value, flow.value);
  }
  task.focus();
}
function navigation() {
  const bar = el('sections');
  bar.replaceChildren();
  for (const [key, [title, path]] of Object.entries(pages)) {
    icons[key] = path;
    const btn = action(
      bar,
      title,
      () => {
        if (!config || busy) return;
        filterId = '';
        ++epoch;
        if (page === 'chat') saveDraft();
        page = key;
        selected = '';
        current = null;
        sessionStorage.removeItem('navo.thread');
        restoreDraft();
        document.body.classList.remove('fold');
        el('close').click();
        lastRender = '';
        navigation();
        sidebar();
        paint(true);
        manager.scrollTop = 0;
      },
      page === key ? 'chosen' : '',
    );
    btn.id = 'tab-' + key;
    btn.insertAdjacentHTML('afterbegin', icon(key, 18));
    if (['profiles', 'workflows'].includes(key) && page !== key) btn.classList.add('extraNav');
  }
  const more = action(
    bar,
    bar.classList.contains('expanded') ? 'Less' : 'More',
    () => {
      bar.classList.toggle('expanded');
      navigation();
    },
    'moreNav',
  );
  more.insertAdjacentHTML('afterbegin', icon('dots', 18));
}
function head(parent, title, link, fn) {
  const h = node('div', '', 'grouphead', parent);
  node('h3', t(title), '', h);
  if (link) action(h, link, fn, 'subtle');
  return h;
}
function team(r) {
  return [r.lead_name, r.reviewer_name].filter(Boolean).join(' → ');
}
// One reported token value per run summary: total_tokens wins over legacy
// usage pairs. Missing, omitted and legacy zero totals stay unknown.
function usageSummaryTokensText(r) {
  const missing = Number(r.missing_usage) > 0;
  if (r.total_tokens != null && Number.isFinite(Number(r.total_tokens))) {
    const total = Number(r.total_tokens);
    if (r.legacy || (missing && total === 0)) return t('Usage unknown');
    return format('{n} reported tokens', { n: metric(total) });
  }
  if (r.usage) {
    const total = Number(r.usage[0]) + Number(r.usage[1]);
    if (!Number.isFinite(total)) return '';
    if (r.legacy || (missing && total === 0)) return t('Usage unknown');
    return metric(total) + t(' tokens');
  }
  return '';
}
function row(parent, r, compact = false) {
  const stopKey =
    r.budget && typeof budgetStopReasonKey === 'function'
      ? budgetStopReasonKey(r.budget)
      : r.budget?.stop_reason
        ? stopReasonKey(r.budget.stop_reason)
        : '';
  const b = action(parent, '', () => openSession(r.id), 'taskrow');
  node('i', '', r.status, b);
  const text = node('div', '', 'rowbody', b);
  node('div', runTitle(r), 'oneline', text);
  node(
    'div',
    [
      r.workflow_name,
      r.purpose === 'diagnose' ? t('Diagnosis') : r.purpose === 'repair' ? t('Repair') : '',
      team(r),
      r.last_check &&
        r.phase !== 'blocked' &&
        (r.last_check.original?.replay ? t('Original tests') + ' · ' : '') +
          checkCounts(r.last_check),
      !compact &&
        !r.delivery?.check_only &&
        format(r.turns === 1 ? '{n} turn' : '{n} turns', { n: r.turns }),
      !compact ? usageSummaryTokensText(r) : null,
      !compact && r.prompt_bytes != null && Number.isFinite(Number(r.prompt_bytes))
        ? format('{n} bytes sent', { n: metric(Number(r.prompt_bytes)) })
        : null,
      !compact && Number(r.missing_usage) > 0
        ? format('{n} missing call(s)', { n: Number(r.missing_usage) })
        : null,
      !compact && r.delivery && !r.delivery.check_only && r.isolate === true
        ? t('Isolated worktree')
        : null,
      !compact && r.delivery && !r.delivery.check_only && r.isolate === false
        ? t('Direct project folder')
        : null,
      !compact && stopKey ? t(stopKey) : null,
      !compact && r.budget?.missing_usage ? t('Missing usage') : null,
    ]
      .filter(Boolean)
      .join('  ·  '),
    'meta oneline',
    text,
  );
  node('span', runLabel(r), 'badge ' + r.status, b);
  node('time', time(r.created_at_ms), 'meta', b);
  b.title = r.task;
}
function avatar(parent, p) {
  const a = node('span', '', 'avatar ' + p.engine, parent);
  a.innerHTML = icon(p.engine, 23);
}
function agentMatchesActive(r, p) {
  if (!r.active_agent) return false;
  if (r.active_agent === p.id) return true;
  return p.engine !== 'api' && r.active_agent === p.engine;
}
function stateFor(p) {
  if (
    list.some(
      (r) =>
        r.status === 'running' &&
        (!r.delivery || r.active_agent) &&
        (r.active_agent
          ? agentMatchesActive(r, p) && [r.lead_id, r.reviewer_id].includes(p.id)
          : r.lead_id === p.id),
    )
  )
    return t('Running');
  if (!p.enabled) return t('Disabled');
  if (isApiProfile(p)) {
    const issue = apiProfileIssue(p);
    if (issue)
      return t(
        {
          model_missing: 'Model missing',
          connection_missing: 'Connection missing',
          connection_invalid: 'Connection invalid',
          connection_disabled: 'Connection disabled',
          connection_no_key: 'No key stored',
        }[issue] || 'Connection unavailable',
      );
  } else if (config?.tools?.[p.engine] === false) return t('CLI not found');
  if (list.some((r) => r.status === 'queued' && [r.lead_id, r.reviewer_id].includes(p.id)))
    return t('Queued');
  return t('Idle');
}
function stats(parent, monitor) {
  const totals = node('div', '', 'metrics', parent);
  const measured = list.filter((r) => r.usage),
    sum = (k) => measured.reduce((n, r) => n + r.usage[k], 0);
  const finished = list.filter((r) => r.status === 'completed').length;
  const failed = list.filter((r) => r.status === 'failed').length;
  const items = monitor
    ? [
        ['Input tokens', measured.length ? metric(sum(0)) : '—', 'up'],
        ['Output tokens', measured.length ? metric(sum(1)) : '—', 'down'],
        ['Metered tasks', measured.length + ' / ' + list.length, 'monitor'],
        ['Finished turns', list.reduce((n, r) => n + r.turns, 0), 'refresh'],
      ]
    : [
        ['Enabled agents', enabled().length, 'profiles', 'profiles'],
        ['Running', list.filter((r) => r.status === 'running').length, 'monitor', 'monitor'],
        ['Queued', list.filter((r) => r.status === 'queued').length, 'board', 'board'],
        ['Completed', finished, 'test', 'board'],
      ];
  for (const [name, value, ico, tab] of items) {
    const card = tab
      ? action(totals, '', () => el('tab-' + tab).click(), 'metric')
      : node('div', '', 'metric', totals);
    const line = node('div', t(name), '', card);
    line.insertAdjacentHTML('beforeend', icon(ico, 19));
    node('b', String(value), '', card);
  }
  if (monitor) {
    node('p', t('Only reported input and output tokens are counted.'), 'meta', parent);
    const overview =
      typeof budgetOverview === 'function'
        ? budgetOverview(list)
        : { tasks: 0, missing: 0, stopped: 0 };
    if (overview.tasks)
      node(
        'p',
        format(
          'Execution limits recorded in {tasks} task(s) · {missing} missing usage report(s) · {stopped} stopped by a limit',
          overview,
        ),
        'meta budgetOverview',
        parent,
      );
  }
  if (!monitor && failed)
    action(
      parent,
      t('Failed tasks') + ' · ' + failed + '  ↗',
      () => el('tab-board').click(),
      'attention',
    );
}
function overview() {
  if (config && !list.length) {
    welcome();
    return;
  }
  stats(manager, false);
  const line = action(manager, '', () => el('tab-delivery').click(), 'featured');
  line.innerHTML = icon('test', 20);
  node('b', t('Verified delivery'), '', line);
  node('span', t('Test → Repair → Review → Retest'), '', line);
  node('strong', '↗', '', line);
  const sample = node('details', '', 'exampleDrawer', manager);
  node('summary', t('Try the shipping example'), '', sample);
  sample.ontoggle = () => {
    if (sample.open && sample.childElementCount === 1) shippingExample(sample);
  };
  const grid = node('div', '', 'split', manager);
  const trend = node('div', '', 'box', grid);
  head(trend, 'Task activity', 'Last 7 days', () => el('tab-monitor').click());
  const chart = node('div', '', 'bars', trend);
  const days = Array.from({ length: 7 }, (_, i) => {
    const d = new Date();
    d.setDate(d.getDate() - 6 + i);
    return {
      d,
      n: list.filter((r) => new Date(r.created_at_ms).toDateString() === d.toDateString()).length,
    };
  });
  const max = Math.max(1, ...days.map((x) => x.n));
  for (const { d, n } of days) {
    const col = node('div', '', 'col', chart);
    node('span', String(n), '', col);
    node('div', '', 'bar', col).style.height = (n ? Math.max(4, (100 * n) / max) : 2) + 'px';
    node('div', d.getMonth() + 1 + '/' + d.getDate(), 'meta', col);
  }
  const roster = node('div', '', 'box', grid);
  head(roster, 'Team status', 'Manage ↗', () => el('tab-profiles').click());
  for (const p of catalog.profiles.slice(0, 4)) {
    const b = action(roster, '', () => edit('profiles', p), 'member');
    avatar(b, p);
    const n = node('div', '', 'rowbody', b);
    node('div', p.name, 'oneline', n);
    node(
      'div',
      isApiProfile(p)
        ? apiProfileRoute(p, apiConnections)
        : p.model || (p.name === agent(p.engine) ? t('Default model') : agent(p.engine)),
      'meta oneline',
      n,
    );
    node('span', stateFor(p), 'meta', b);
  }
  const recent = node('div', '', 'box', manager);
  head(recent, 'Recent tasks', 'All tasks ↗', () => el('tab-board').click());
  list.slice(0, 5).forEach((r) => row(recent, r, true));
  if (!list.length) action(recent, 'Start your first task →', () => compose(), 'subtle');
}
function filtered() {
  return filterId ? list.filter((r) => [r.lead_id, r.reviewer_id].includes(filterId)) : list;
}
function board() {
  const grid = node('div', '', 'kanban', manager);
  for (const [name, statuses] of [
    ['Queued', ['queued']],
    ['Running', ['running']],
    ['Completed', ['completed']],
    ['Failed / stopped', ['failed', 'cancelled']],
  ]) {
    const col = node('div', '', 'lane', grid),
      rows = filtered().filter((r) => statuses.includes(r.status));
    const h = head(col, name);
    node('small', String(rows.length), '', h);
    if (!rows.length) node('div', t('No tasks'), 'empty', col);
    for (const r of rows) {
      const card = action(col, '', () => openSession(r.id), 'ticket');
      const top = node('div', '', 'by', card);
      node('i', '', r.status, top);
      node('span', runLabel(r), 'meta', top);
      node('div', runTitle(r), 'clip', card);
      node('div', r.workflow_name || team(r), 'oneline meta', card);
      node('div', time(r.created_at_ms), 'meta', card);
    }
  }
}
function cards(type) {
  const profiles = type === 'profiles';
  const grid = node('div', '', 'deck', manager);
  for (const p of catalog[type]) {
    const card = node('div', '', 'box person', grid);
    const h = node('div', '', 'member', card);
    if (profiles) avatar(h, p);
    else h.innerHTML = icon('workflows', 22);
    node('h3', p.name, 'oneline', h);
    node('span', profiles ? stateFor(p) : usable(p) ? t('Ready') : t('Unavailable'), 'meta', h);
    const route = profiles
      ? isApiProfile(p)
        ? apiProfileRoute(p, apiConnections)
        : agent(p.engine) + ' · ' + (p.model || t('Default model'))
      : [profile(p.lead)?.name, profile(p.reviewer)?.name].filter(Boolean).join(' → ');
    node('div', route, 'route', card);
    if (profiles && isApiProfile(p)) {
      const dest = apiDestination(p, apiConnections);
      node(
        'div',
        dest?.endpoint || t('Connection missing'),
        'meta oneline profileEndpoint',
        card,
      ).title = dest?.endpoint || t('Connection missing');
    }
    node(
      'div',
      (profiles ? p.instructions : p.brief) || t('No additional instructions'),
      'clip meta',
      card,
    );
    if (profiles) {
      const count = list.filter((r) => [r.lead_id, r.reviewer_id].includes(p.id)).length;
      const link = action(
        card,
        format(count === 1 ? '{n} linked task ↗' : '{n} linked tasks ↗', { n: count }),
        () => {
          el('tab-board').click();
          filterId = p.id;
          paint(true);
        },
        'linked',
      );
      link.disabled = !count;
    } else
      node(
        'div',
        p.reviewer ? t('Up to ') + p.rounds + t(' rounds') : t('Single agent'),
        'meta',
        card,
      );
    const buttons = node('div', '', 'actions', card);
    action(buttons, 'Edit', () => edit(type, p));
    const run = action(
      buttons,
      profiles ? 'Use agent' : 'Use workflow ↗',
      () => (profiles ? compose(p.id) : compose(p.lead, p.id)),
      'subtle',
    );
    run.disabled = profiles ? !p.enabled : !usable(p);
  }
  action(grid, profiles ? '+ Register agent' : '+ Create workflow', () => edit(type), 'addcard');
}
function paint(force = false) {
  const chat = page === 'chat';
  manager.hidden = chat;
  el('stage').hidden = !chat;
  if (chat) {
    if (force && !current) el('hero').hidden = false;
    return;
  }
  el('title').textContent = t(pages[page][0]);
  el('transcript').hidden = true;
  const key = JSON.stringify([
    page,
    en,
    config?.workspace,
    catalog.revision,
    apiConnections.map((c) => [
      c.id,
      c.revision,
      c.name,
      c.protocol,
      c.endpoint,
      c.enabled,
      c.has_key,
      c.stream,
    ]),
    list.map((r) => [
      r.id,
      r.status,
      r.active_agent,
      r.turns,
      r.usage,
      r.phase,
      r.attempt,
      r.budget,
      r.isolate,
    ]),
  ]);
  if (!force && fingerprint === key) {
    if (page === 'monitor') {
      // Only the visible Activity view refreshes on a poll, so hidden panels
      // neither redraw nor issue requests and the chosen view stays selected.
      if (monitorView === 'trace') syncRunTrace();
      else if (typeof syncAgentMetrics === 'function') syncAgentMetrics();
    }
    return;
  }
  fingerprint = key;
  manager.replaceChildren();
  const top = node('div', '', 'pagehead', manager);
  const text = node('div', '', '', top);
  node(
    'h2',
    t(
      {
        delivery: 'Verified delivery',
        overview: 'Workspace overview',
        profiles: 'Agents',
        connections: 'Connections',
        workflows: 'Workflows',
        board: 'Task board',
        monitor: 'Activity',
      }[page],
    ),
    '',
    text,
  );
  const desc = {
    delivery: 'Local tests, isolated tasks, patch review and apply records.',
    overview: 'Local workspace · ',
    profiles: 'Configure models, roles and instructions.',
    connections: 'Model API endpoints, protocols and keys for custom API agents.',
    workflows: 'Save reusable teams and instructions.',
    board: 'Open a task to inspect progress or follow up.',
    monitor: 'Inspect the run trace and reported usage.',
  };
  node(
    'p',
    t(desc[page]) + (page === 'overview' ? config?.workspace.split(/[\\/]/).pop() || '' : ''),
    '',
    text,
  );
  if (page === 'monitor') monitorViewSwitch(top);
  const add = ['profiles', 'workflows'].includes(page);
  action(
    top,
    page === 'connections'
      ? 'New connection'
      : add
        ? page === 'profiles'
          ? '+ Register agent'
          : '+ New workflow'
        : '+ New task',
    () => (page === 'connections' ? openConnectionDialog() : add ? edit(page) : compose()),
    'primary',
  ).disabled = !config;
  if (page === 'connections') connectionsPage();
  else if (page === 'overview') overview();
  else if (page === 'delivery') deliveryPage(top);
  else if (page === 'board') {
    const filter = node('select', '', 'filter', manager);
    filter.setAttribute('aria-label', t('Filter by agent'));
    options(filter, [{ id: '', name: t('All agents') }, ...catalog.profiles], filterId);
    filter.onchange = () => {
      filterId = filter.value;
      paint(true);
    };
    board();
  } else if (page === 'monitor') {
    // Render only the active Activity view; the switch below shows just its
    // section, and the other view mounts lazily when chosen.
    if (monitorView === 'trace') renderRunTrace(manager);
    else if (typeof renderAgentMetrics === 'function') renderAgentMetrics(manager);
    stats(manager, true);
    if (typeof renderUsagePanel === 'function') usageBoard();
    const box = node('div', '', 'box', manager);
    head(box, 'Runs');
    list.forEach((r) => row(box, r));
    if (!list.length) node('div', t('No runs'), 'empty', box);
    monitorApplyView();
  } else cards(page);
}

// Compact two-button view switch shown in the Activity page header.
function monitorViewSwitch(parent) {
  const group = node('div', '', 'monitorSwitch', parent);
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', t('Activity'));
  for (const [view, label] of [
    ['dashboard', 'Agent dashboard'],
    ['trace', 'Execution trace'],
  ]) {
    const button = action(group, label, () => setMonitorView(view));
    button.type = 'button';
    button.dataset.monitorView = view;
  }
}

// Show only the selected Activity section and keep the switch state in sync.
function monitorApplyView() {
  if (page !== 'monitor') return;
  const trace = manager.querySelector(':scope > #runTrace');
  for (const child of Array.from(manager.children)) {
    if (child.classList.contains('pagehead')) continue;
    if (child === trace) child.hidden = monitorView !== 'trace';
    else child.hidden = monitorView !== 'dashboard';
  }
  for (const button of manager.querySelectorAll('.monitorSwitch [data-monitor-view]')) {
    const chosen = button.dataset.monitorView === monitorView;
    button.classList.toggle('chosen', chosen);
    button.setAttribute('aria-pressed', String(chosen));
  }
}

// Switch the Activity view and render the newly selected section once.
// Called by the page-head buttons and by openRunTrace when coming from chat.
function setMonitorView(view) {
  const next = view === 'trace' ? 'trace' : 'dashboard';
  const changed = next !== monitorView;
  monitorView = next;
  if (typeof page === 'undefined' || page !== 'monitor') return;
  monitorApplyView();
  if (next === 'trace') {
    renderRunTrace(manager);
  } else if (typeof renderAgentMetrics === 'function') {
    renderAgentMetrics(manager);
  }
  monitorApplyView();
  if (changed) manager.scrollTop = 0;
}

// Prompt bytes, reported tokens and missing usage are shown separately.
// Each panel loads its own detail lazily so the page never blocks on history.
function usageBoard() {
  const box = node('div', '', 'box usageBoard', manager);
  head(box, 'Usage by task');
  node(
    'p',
    t(
      'Prompt bytes, reported tokens and missing usage are reported separately. Totals are deduplicated across handoffs.',
    ),
    'meta',
    box,
  );
  if (!list.length) {
    node('div', t('No runs'), 'empty', box);
    return;
  }
  for (const r of list.slice(0, 20)) {
    const item = node('details', '', 'usageRun', box);
    const summary = node('summary', '', item);
    node('span', runTitle(r), 'usageRunTitle', summary);
    const quick = [
      r.prompt_bytes != null && Number.isFinite(Number(r.prompt_bytes))
        ? format('{n} bytes sent', { n: metric(Number(r.prompt_bytes)) })
        : '',
      usageSummaryTokensText(r),
      Number(r.missing_usage) > 0
        ? format('{n} missing call(s)', { n: Number(r.missing_usage) })
        : '',
    ]
      .filter(Boolean)
      .join('  ·  ');
    node('span', quick || t('Load usage for details'), 'meta', summary);
    item.ontoggle = () => {
      if (!item.open || item.querySelector('.usageSlot')) return;
      const slot = node('div', '', 'usageSlot', item);
      renderUsagePanel(r.id, slot);
    };
  }
}
