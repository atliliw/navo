// Render an ordered conversation. Only the latest turn has a full event
// stream, while earlier turns use lightweight summaries and transcript links.
let liveParent = null;

// Resolve the parallel trace module at call time so classic script order and
// Node-style test loaders both work regardless of registration timing.
function chatParallelApi(name) {
  const root = typeof globalThis !== 'undefined' ? globalThis : null;
  return root && typeof root[name] === 'function' ? root[name] : null;
}

function chatIsParallelRecord(r) {
  const check = chatParallelApi('parallelTraceIsParallel');
  if (!check || !r) return false;
  try {
    return check(r) === true;
  } catch {
    return false;
  }
}

// Pending manual recoveries for active project-coding runs. The host retries
// transient errors twice, waits 90 seconds and then exposes each failed agent
// with its original profile and approved team members that may take over.
// Submissions stay keyed by session and recovery so duplicate clicks cannot
// POST twice, while epoch and current checks ignore late stale responses.
const recoverySubmissions = new Map();

function pendingRecoveries(record) {
  const rows = Array.isArray(record?.pending_recoveries) ? record.pending_recoveries : [];
  return rows.filter(
    (item) => item && typeof item === 'object' && typeof item.id === 'string' && item.id,
  );
}

function recoveryOptions(recovery) {
  const rows = Array.isArray(recovery?.options) ? recovery.options : [];
  return rows
    .filter((option) => option && typeof option.id === 'string' && option.id)
    .map((option) => ({
      id: option.id,
      name: typeof option.name === 'string' && option.name.trim() ? option.name.trim() : option.id,
    }));
}

function recoveryKey(sessionId, recoveryId) {
  return String(sessionId) + '\u0000' + String(recoveryId);
}

function recoveryStatus(sessionId, recoveryId) {
  return recoverySubmissions.get(recoveryKey(sessionId, recoveryId)) || '';
}

function recoveryStateSignature() {
  return [...recoverySubmissions.entries()]
    .map(([key, status]) => key + '=' + status)
    .join('|');
}

function recoveryOriginalId(recovery) {
  return typeof recovery?.agent_id === 'string' ? recovery.agent_id.trim() : '';
}

function recoveryProfileName(profileId, recovery, record) {
  const id = typeof profileId === 'string' ? profileId : '';
  if (!id) return '';
  const option = recoveryOptions(recovery).find((item) => item.id === id);
  if (option) return option.name;
  const people = [record?.assignment?.lead, record?.assignment?.reviewer].filter(Boolean);
  const found = people.find((person) => person && person.id === id);
  if (found?.name) return found.name;
  if (typeof catalog !== 'undefined' && Array.isArray(catalog?.profiles)) {
    const listed = catalog.profiles.find((person) => person && person.id === id);
    if (listed?.name) return listed.name;
  }
  return typeof agent === 'function' ? agent(id) : id;
}

function recoveryRestartRecoverable(record) {
  return record?.restart_recoverable === true;
}

function recoverySessionCurrent(sessionId) {
  if (typeof current !== 'undefined' && current?.id === sessionId) return true;
  // A historical turn in the open conversation can still own a recovery.
  if (typeof selected !== 'undefined' && selected && typeof conversation === 'function') {
    try {
      const turns = conversation(selected);
      return Array.isArray(turns) && turns.some((turn) => turn && turn.id === sessionId);
    } catch {
      return false;
    }
  }
  return false;
}

function recoveryTicketCurrent(sessionId, ticket) {
  if (typeof current !== 'undefined' && !recoverySessionCurrent(sessionId)) return false;
  if (typeof epoch === 'number' && epoch !== ticket) return false;
  return true;
}

function recoveredSessionId(result) {
  return result &&
    typeof result === 'object' &&
    typeof result.session_id === 'string' &&
    result.session_id.trim()
    ? result.session_id.trim()
    : '';
}

function recoveryMessage(record, originalName) {
  const key = recoveryRestartRecoverable(record)
    ? 'Navo restarted while {name} was running. The paused request can resume in a new task: retry the original agent or choose an approved team member.'
    : '{name} stopped after transient errors. Navo retried twice and waits 90 seconds before another attempt. Retry the original agent or choose an approved team member.';
  return typeof format === 'function'
    ? format(key, { name: originalName })
    : key.replace('{name}', originalName);
}

function setRecoveryControlState(controls, sessionId, recoveryId) {
  const locked = recoveryStatus(sessionId, recoveryId) !== '';
  for (const control of Array.isArray(controls) ? controls : []) {
    if (control) control.disabled = locked;
  }
}

async function recoverSession(record, recovery, profileId, controls = []) {
  const sessionId = typeof record?.id === 'string' ? record.id : '';
  const recoveryId = typeof recovery?.id === 'string' ? recovery.id : '';
  const target = typeof profileId === 'string' ? profileId.trim() : '';
  if (!sessionId || !recoveryId || !target) return false;
  if (typeof current !== 'undefined' && !recoverySessionCurrent(sessionId)) return false;
  const key = recoveryKey(sessionId, recoveryId);
  if (recoverySubmissions.has(key)) return false;
  const ticket = typeof epoch === 'number' ? epoch : null;
  recoverySubmissions.set(key, 'pending');
  setRecoveryControlState(controls, sessionId, recoveryId);
  try {
    const result = await api('sessions/' + encodeURIComponent(sessionId) + '/recover', {
      recovery_id: recoveryId,
      profile_id: target,
    });
    recoverySubmissions.set(key, 'done');
    if (recoveryTicketCurrent(sessionId, ticket)) {
      setRecoveryControlState(controls, sessionId, recoveryId);
      if (typeof warn === 'function')
        warn(typeof t === 'function' ? t('Recovery started.') : 'Recovery started.');
      if (typeof render === 'function') render();
      // A resumed child is a separate session. Navigation advances the epoch
      // and aborts older polls, while the keyed submission stays done so a
      // late duplicate click cannot post the same recovery again.
      const nextId = recoveredSessionId(result);
      if (nextId && nextId !== sessionId && typeof openSession === 'function') {
        try {
          await openSession(nextId);
        } catch (error) {
          if (typeof warn === 'function') warn(error);
        }
      }
    }
    return true;
  } catch (e) {
    recoverySubmissions.delete(key);
    if (recoveryTicketCurrent(sessionId, ticket)) {
      setRecoveryControlState(controls, sessionId, recoveryId);
      if (typeof warn === 'function') warn(e);
      if (typeof render === 'function') render();
    }
    return false;
  }
}

function renderRecoveries(record, parent) {
  const rows = pendingRecoveries(record);
  if (!rows.length || !parent || typeof node !== 'function') return null;
  const box = node('div', '', 'recoveries', parent);
  box.setAttribute('role', 'group');
  if (typeof t === 'function') node('div', t('Recovery needed'), 'recoveryTitle', box);
  for (const recovery of rows) {
    const options = recoveryOptions(recovery);
    const originalId = recoveryOriginalId(recovery);
    const originalName =
      recoveryProfileName(originalId, recovery, record) || originalId || '\u2014';
    const card = node('div', '', 'recovery', box);
    card.dataset.recoveryId = recovery.id;
    card.dataset.agentId = originalId;
    if (recoveryRestartRecoverable(record)) card.dataset.restart = 'true';
    node('div', recoveryMessage(record, originalName), 'recoveryText', card);
    const controls = [];
    if (originalId) {
      const retry = node(
        'button',
        typeof t === 'function' ? t('Retry with original agent') : 'Retry with original agent',
        'recoveryRetry',
        card,
      );
      retry.type = 'button';
      retry.title = originalName;
      retry.onclick = () => recoverSession(record, recovery, originalId, controls);
      controls.push(retry);
    }
    if (options.length) {
      const picker = node('label', '', 'recoveryPicker', card);
      node(
        'span',
        typeof t === 'function' ? t('Approved team member') : 'Approved team member',
        'recoveryPickerLabel',
        picker,
      );
      const select = node('select', '', 'recoveryProfile', picker);
      select.setAttribute(
        'aria-label',
        typeof t === 'function' ? t('Approved team member') : 'Approved team member',
      );
      for (const option of options) {
        const item = node('option', option.name, '', select);
        item.value = option.id;
      }
      select.value = options[0].id;
      select.onchange = () => {
        const target =
          typeof select.value === 'string' && select.value ? select.value : options[0].id;
        recoverSession(record, recovery, target, controls);
      };
      const submit = node(
        'button',
        typeof t === 'function'
          ? t('Recover with selected member')
          : 'Recover with selected member',
        'recoverySubmit',
        picker,
      );
      submit.type = 'button';
      submit.onclick = () => {
        const target =
          typeof select.value === 'string' && select.value ? select.value : options[0].id;
        recoverSession(record, recovery, target, controls);
      };
      controls.push(select, submit);
    }
    setRecoveryControlState(controls, record.id, recovery.id);
  }
  return box;
}

function renderLive(parent, text) {
  const parts = text.split(/(^› [^\n]*)/gm);
  let tools = [];
  function flush() {
    if (!tools.length) return;
    const group = node('details', '', 'activity', parent);
    node(
      'summary',
      format('Tool activity ({count})', { count: tools.length }) + ' · ' + tools.at(-1),
      '',
      group,
    );
    for (const line of tools) node('div', line, 'command', group);
    tools = [];
  }
  for (const part of parts) {
    if (part.startsWith('› ')) tools.push(part.slice(2));
    else if (part.trim()) {
      flush();
      node('div', part.trim(), 'content', parent);
    }
  }
  flush();
}
const STEER_STATUS_LABELS = {
  sending: 'Sending',
  accepted: 'Accepted',
  delivered: 'Delivered',
  rejected: 'Rejected',
  unknown: 'Unknown',
};
function steerStatusText(status, data) {
  if (status === 'sending') return t('Sending to Navo…');
  if (status === 'accepted') return t('Accepted by Navo · waiting for runner confirmation');
  if (status === 'delivered') return t('Delivered to the running turn');
  if (status === 'rejected')
    return data && data.error ? 'Rejected · ' + data.error : t('Rejected by the Codex runner');
  if (status === 'unknown') return t('Delivery unknown · the runner did not confirm');
  return t('Unknown');
}

function syncSteerNotice(r, running) {
  const notice = el('steerNotice');
  if (!notice) return;
  if (!running) {
    notice.hidden = true;
    return;
  }
  const state =
    typeof steerNoticeState !== 'undefined' && steerNoticeState?.id === r.id
      ? steerNoticeState
      : null;
  const events = Array.isArray(r.events) ? r.events : [];
  // While a new steer is sending, ignore steer events that existed before the
  // request so an older outcome cannot replace the sending state.
  const baseline = state?.status === 'sending' ? state.baseline : null;
  let latest = null;
  for (let index = events.length - 1; index >= 0; index--) {
    const event = events[index];
    if (!event || event.type !== 'steer') continue;
    if (baseline !== null && baseline !== undefined && index < baseline) break;
    latest = event;
    break;
  }
  const eventConfirmed = latest && latest.status !== 'accepted';
  const stateConfirmed =
    state && state.status !== 'accepted' && state.status !== 'sending';
  if (latest && (eventConfirmed || !stateConfirmed)) {
    notice.hidden = false;
    notice.className = 'steerNotice ' + latest.status;
    notice.textContent = steerStatusText(latest.status, { error: latest.error });
    return;
  }
  if (state) {
    notice.hidden = false;
    notice.className = 'steerNotice ' + state.status;
    notice.textContent = steerStatusText(state.status, state.data);
    return;
  }
  notice.hidden = true;
}

function updateComposer(r, turns) {
  const running = active(r),
    steerable = running && r?.steerable === true,
    follow = r && r.workspace === config?.workspace;
  $('main').classList.toggle('active', !!r);
  if (el('hero').hidden !== !!r) el('hero').hidden = !!r;
  el('templates').hidden = !!r;
  log.hidden = !r;
  el('title').textContent = r ? runTitle(turns[0] || r) : t('New task');
  el('stop').hidden = !running;
  el('stop').disabled = busy;
  el('stop').title = t('Stop task');
  el('stop').setAttribute('aria-label', el('stop').title);
  el('send').title = running
    ? steerable
      ? t('Steer this run')
      : t('This run cannot accept mid-turn instructions')
    : t('Send');
  el('send').setAttribute('aria-label', el('send').title);
  const planProblem = typeof planIssue === 'function' ? planIssue() : '';
  el('send').disabled = busy || !config || !!teamIssue() || !!planProblem;
  task.readOnly = busy;
  el('suite').disabled = el('repairs').disabled = !!running || busy;
  checkNotice();
  lockSelectors();
  task.placeholder = running
    ? steerable
      ? t('Add instructions to this running turn…')
      : t('Wait for this run to finish or stop it')
    : follow
      ? t('Continue this conversation…')
      : t('Describe a task, paste code or an error…');
  el('hint').textContent = running
    ? steerable
      ? t('Enter to steer · Shift + Enter for a new line')
      : t('Follow-ups are available after this run finishes')
    : follow
      ? t('Recent context included · Enter to send')
      : t('Enter to send   ·   Shift + Enter for a new line');
  syncSteerNotice(r, running);
  el('transcript').hidden = !r?.transcript_path;
  if (r?.transcript_path) el('transcript').href = '/api/sessions/' + r.id + '/transcript';
}

function renderSteerEvents(r, parent) {
  const entries = [];
  for (const event of r.events || []) {
    if (!event || event.type !== 'steer') continue;
    const last = entries.at(-1);
    if (last && last.text === event.text) last.events.push(event);
    else entries.push({ text: event.text, events: [event] });
  }
  if (!entries.length) return;
  const group = node('div', '', 'steerEvents', parent);
  for (const entry of entries) {
    const row = node('div', '', 'steerEvent', group);
    node('div', entry.text, 'steerText', row);
    const statuses = node('div', '', 'steerStatuses', row);
    for (const event of entry.events) {
      const label = t(STEER_STATUS_LABELS[event.status] || 'Unknown');
      node(
        'div',
        label + (event.error ? ' · ' + event.error : ''),
        'steerStatus ' + event.status,
        statuses,
      );
    }
  }
}

function renderHistoryTurn(turn) {
  const row = node('section', '', 'historyTurn', article);
  row.dataset.turn = turn.id;
  node('div', turn.task, 'question content', row);
  showSources(turn, row);
  renderRecoveries(turn, row);
  const leadProfile = turn.assignment?.lead || null;
  const engine = leadProfile?.engine || turn.lead_engine || turn.lead_agent || turn.lead_id;
  const name = turn.lead_name || leadProfile?.name || agent(engine);
  const head = node(
    'div',
    name +
      (turn.status === 'completed' && !turn.delivery && !turn.purpose
        ? ''
        : ' · ' + runLabel(turn)),
    'by ' + engine,
    row,
  );
  if (Object.hasOwn(icons, engine)) head.insertAdjacentHTML('afterbegin', icon(engine, 21));
  if (turn.status === 'completed' || (turn.delivery && turn.status === 'failed')) {
    const transcript = node('a', t('Transcript'), 'turnLink', head);
    transcript.href = '/api/sessions/' + turn.id + '/transcript';
    transcript.target = '_blank';
    transcript.rel = 'noopener';
  }
  if (turn.output && !turn.delivery?.check_only) handoffButton(turn, head);
  if (turn.output)
    node('button', t('Copy'), '', head).onclick = () =>
      navigator.clipboard.writeText(turn.output).catch(warn);
  if (turn.last_check) {
    renderCheck(turn.last_check, row);
    action(row, 'View test report', () => openReport(turn), 'reportLink');
  }
  if (turn.output && !turn.delivery?.check_only) node('div', turn.output, 'content', row);
  else if (liveParent?.id === turn.id && liveParent.live) renderLive(row, liveParent.live);
  else if (turn.error && (!turn.last_check || turn.last_check.passed))
    node('div', t(turn.error), 'content error', row);
}

function renderAssignment(details, r) {
  const a = r.assignment;
  node(
    'div',
    [
      a.workflow?.name,
      a.lead.name + (a.lead.model ? ' / ' + a.lead.model : ''),
      a.reviewer ? '→ ' + a.reviewer.name : '',
      r.usage
        ? ' · ' +
          (r.usage[0] + r.usage[1]).toLocaleString(document.documentElement.lang) +
          t(' tokens')
        : '',
    ]
      .filter(Boolean)
      .join('  '),
    'meta',
    details,
  );
  const d = node('details', '', 'audit', details);
  node('summary', t('Run configuration'), '', d);
  for (const p of [a.lead, a.reviewer].filter(Boolean)) {
    const dest = isApiProfile(p)
      ? apiDestination(p, typeof apiConnections !== 'undefined' ? apiConnections : [])
      : null;
    const summary = isApiProfile(p)
      ? [
          p.name,
          t(p.allow_edits ? 'Can edit approved files' : 'Read-only'),
          p.model || t('Model missing'),
          dest?.endpoint || t('Connection missing'),
        ].join(' · ')
      : p.name + ' · ' + agent(p.engine) + ' · ' + (p.model || t('Default model'));
    node('div', summary + '\n' + p.instructions, 'content', d);
  }
  if (a.workflow)
    node(
      'div',
      a.workflow.name + ' · ' + a.workflow.rounds + t(' round limit') + '\n' + a.workflow.brief,
      'content',
      d,
    );
}

function renderRunDetails(r, assigned) {
  const details = node('details', '', 'runDetails', article);
  const finished = r.events.filter((e) => e.type === 'turn_finished');
  const duration = finished.reduce((ms, e) => ms + e.duration_ms, 0);
  const title = [t('Run details')];
  if (finished.length)
    title.push(
      format(finished.length === 1 ? '{n} turn' : '{n} turns', { n: finished.length }),
      (duration / 1000).toFixed(1) + ' s',
    );
  node('summary', title.join(' · '), '', details);
  const trace = node('button', t('Run trace'), 'reportLink traceRunButton', article);
  trace.type = 'button';
  trace.onclick = () => openRunTrace(r.id);
  article.insertBefore(trace, details);
  if (r.assignment) renderAssignment(details, r);
  let runningAgent = null;
  for (const e of r.events) {
    if (e.type === 'delivery') milestone(e, details);
    if (e.type === 'turn_started') runningAgent = e.agent;
    if (e.type === 'turn_finished' || e.type === 'message') {
      const d = node('details', '', '', details);
      const m = e.message;
      const caption = m
        ? assigned(m.from) + ' → ' + assigned(m.to) + (e.auto ? t(' · Relay') : '')
        : '#' +
          e.turn +
          '  ' +
          assigned(e.agent) +
          ' · ' +
          (e.duration_ms / 1000).toFixed(1) +
          ' s';
      node('summary', caption, '', d);
      node('div', m ? m.text : e.raw_output, 'content', d);
      if (!m) runningAgent = null;
    }
  }
  return runningAgent;
}

function renderLatestTurn(r) {
  const running = active(r);
  const parallel = chatIsParallelRecord(r);
  const assigned = (key) => {
    const people = [r.assignment?.lead, r.assignment?.reviewer].filter(Boolean);
    const found = people.find((p) => p.id === key || p.engine === key);
    if (found) return found.name;
    const listed =
      typeof profile === 'function' && typeof catalog !== 'undefined'
        ? catalog.profiles.find((p) => p.id === key)
        : null;
    return listed?.name || agent(key);
  };
  const roleProfile =
    typeof profile === 'function' && typeof catalog !== 'undefined'
      ? catalog.profiles.find((p) => p.id === r.lead_id || p.id === r.lead_agent) ||
        [r.assignment?.lead, r.assignment?.reviewer].find(
          (p) => p && (p.id === r.lead_agent || p.engine === r.lead_agent),
        ) ||
        null
      : null;
  const roleIcon = roleProfile?.engine || (Object.hasOwn(icons, r.lead_agent) ? r.lead_agent : '');
  node('div', r.task, 'question content', article);
  showSources(r, article);
  renderSteerEvents(r, article);
  renderRecoveries(r, article);
  // Parallel runs use a fork/join chart with their own expandable outputs;
  // sequential runs keep the existing compact topology and timeline.
  let runningAgent = null;
  if (chatIsParallelRecord(r)) {
    const mountParallel = chatParallelApi('parallelTraceMount');
    if (mountParallel) {
      try {
        mountParallel(r, article, { liveParent });
      } catch (error) {
        warn(error);
      }
    }
    // Parallel runs skip renderRunDetails, so keep the monitor drill-down
    // entry point available alongside the fork/join chart.
    if (!article.querySelector(':scope > .traceRunButton')) {
      const trace = node('button', t('Run trace'), 'reportLink traceRunButton', article);
      trace.type = 'button';
      trace.onclick = () => openRunTrace(r.id);
    }
  } else {
    // The compact topology and timeline stay visible for every turn, including
    // single-agent runs, while the existing Run trace button remains below it.
    if (typeof chatTraceMount === 'function') {
      try {
        chatTraceMount(r, article, { liveParent });
      } catch (error) {
        warn(error);
      }
    }
    runningAgent = renderRunDetails(r, assigned);
  }
  if (r.delivery || r.purpose) evidence(r, article);
  const local = r.delivery?.check_only;
  const failedCheck = r.status === 'failed' && latestReport(r)?.passed === false;
  if (local || failedCheck) {
    if (r.error && (!failedCheck || (!local && !r.error.startsWith('Acceptance failed after '))))
      node('div', t(r.error), 'content error', article);
    if (running && r.live) renderLive(article, r.live);
    return;
  }
  // Active parallel runs rely on the fork/join chart and strip for per-agent
  // state. Rendering the shared lead byline below them would misleadingly show
  // the lead as running while workers execute, so keep it for terminal runs.
  if (!parallel || !running) {
    const role = r.delivery && running && !runningAgent ? 'navo' : runningAgent || r.lead_agent;
    const by = node(
      'div',
      (r.delivery && running && !runningAgent ? 'Navo' : assigned(role)) +
        (r.status === 'completed' && !r.delivery && !r.purpose ? '' : ' · ' + runLabel(r)),
      'by ' + (roleIcon || role),
      article,
    );
    const iconKey =
      role === 'navo'
        ? 'navo'
        : Object.hasOwn(icons, role)
          ? role
          : roleProfile?.engine || roleIcon;
    if (iconKey && Object.hasOwn(icons, iconKey))
      by.insertAdjacentHTML('afterbegin', icon(iconKey, 21));
    if (running) node('i', '', r.status, by);
    if (r.output) handoffButton(r, by);
    if (r.output)
      node('button', t('Copy'), '', by).onclick = () =>
        navigator.clipboard
          .writeText(r.output)
          .then(() => warn(t('Copied')))
          .catch(warn);
  }
  if (running && r.live) renderLive(article, r.live);
  else
    node(
      'div',
      r.error ? t(r.error) : r.output || (r.status === 'queued' ? t('Waiting for workspace…') : ''),
      'content ' + (r.error ? 'error' : ''),
      article,
    );
  if (['failed', 'cancelled'].includes(r.status))
    node('button', t('Edit and retry'), '', article).onclick = () => {
      if (task.value.trim() || references.length)
        return warn(t('Finish or clear your draft first.'));
      task.value = r.task;
      if (r.delivery) restoreVerification(r);
      if (r.references?.length && !references.length) {
        references = r.references;
        renderReferences();
      }
      task.focus();
    };
}

function render() {
  const r = current,
    turns = conversation(selected),
    history = turns.slice(0, -1);
  // Keep the compact progress strip above the log in sync on every poll,
  // including when the article itself is left untouched below. Parallel runs
  // own a compact fork/join strip; the sequential strip must not linger.
  const parallel = chatIsParallelRecord(r);
  const syncParallelStrip = chatParallelApi('parallelTraceStripSync');
  if (parallel) {
    if (typeof chatTraceStripSync === 'function') {
      try {
        chatTraceStripSync(null);
      } catch (error) {
        warn(error);
      }
    }
    if (syncParallelStrip) {
      try {
        syncParallelStrip(r);
      } catch (error) {
        warn(error);
      }
    }
  } else {
    if (syncParallelStrip) {
      try {
        syncParallelStrip(null);
      } catch (error) {
        warn(error);
      }
    }
    if (typeof chatTraceStripSync === 'function') {
      try {
        chatTraceStripSync(r);
      } catch (error) {
        warn(error);
      }
    }
  }
  // Live output can change between two events. Avoid rebuilding the article
  // on every poll, but keep the running parent visible above queued follow-ups.
  const key = JSON.stringify([
    !!config,
    r?.id,
    r?.status,
    r?.events.length,
    r?.live,
    r?.budget,
    r?.isolate,
    r?.purpose,
    r?.candidate_id,
    r?.implementer_id,
    r?.restart_recoverable,
    r?.pending_recoveries,
    recoveryStateSignature(),
    busy,
    history.map((x) => [x.id, x.status, x.updated_at_ms]),
    liveParent?.live,
  ]);
  if (lastRender === key) {
    // The existing poll already calls render() on every tick. Let the compact
    // trace react to chain updates in place without rebuilding the article or
    // taking over the reader's scroll position.
    if (parallel) {
      const syncParallel = chatParallelApi('parallelTraceSync');
      if (syncParallel) {
        try {
          syncParallel(r);
        } catch (error) {
          warn(error);
        }
      }
    } else if (typeof chatTraceSync === 'function') {
      try {
        chatTraceSync(r);
      } catch (error) {
        warn(error);
      }
    }
    return;
  }
  lastRender = key;
  updateComposer(r, turns);
  if (!r) return;

  // Keep the reader's scroll position and expanded details across stream updates.
  const bottom =
    log.scrollHeight - log.scrollTop - log.clientHeight < 80 || article.dataset.id !== r.id;
  const expanded = [...article.querySelectorAll('details')].map((d) => d.open);
  if (article.dataset.id !== r.id) expanded.length = 0;
  article.dataset.id = r.id;
  article.replaceChildren();
  for (const prior of history) renderHistoryTurn(prior);
  renderLatestTurn(r);
  article.querySelectorAll('details').forEach((d, i) => {
    if (expanded[i] !== undefined) d.open = expanded[i];
  });
  if (bottom) log.scrollTop = log.scrollHeight;
}

// Keep pure recovery helpers usable from focused Node tests without loading
// the whole browser workbench.
if (typeof module !== 'undefined' && module.exports) {
  module.exports = {
    pendingRecoveries,
    recoveryOptions,
    recoveryOriginalId,
    recoveryProfileName,
    recoveryRestartRecoverable,
    recoveryMessage,
    recoveredSessionId,
    recoveryStatus,
    recoverSession,
    renderRecoveries,
  };
}
