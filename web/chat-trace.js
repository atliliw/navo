// Compact live execution inspector rendered in the chat rail. The timeline is
// one connected vertical list of derived steps; derivation reuses
// trace-data/trace-chain so no events, timings or edges are invented. DOM
// mounting and lazy chain loading only run in the browser.
(function () {
  const SYSTEM_LANE = 'navo';
  const VISIBLE_STEPS = 6;
  const STATE_KEYS = {
    active: 'Running',
    waiting: 'Waiting',
    completed: 'Completed',
    failed: 'Failed',
    stopped: 'Stopped',
  };
  const STATUS_KEYS = {
    queued: 'Queued',
    running: 'Running',
    completed: 'Completed',
    failed: 'Failed',
    cancelled: 'Stopped',
  };
  const ROLE_KEYS = { lead: 'Lead agent', reviewer: 'Reviewer' };
  const HANDOFF_KEYS = ['Diagnosis handoff', 'Repair handoff'];
  const PLAN_STATUS_KEYS = {
    planning: 'Planning assignments',
    awaiting_review: 'Plan awaiting review',
    starting: 'Starting approved plan',
    running: 'Running approved plan',
    approved: 'Plan approved',
    expired: 'Plan expired',
    invalidated: 'Plan invalidated',
    cancelled: 'Plan cancelled',
    failed: 'Plan failed',
  };
  const PLAN_DETAIL_KEYS = {
    planning: 'The lead is drafting assignments.',
    awaiting_review: 'Workers start only after you approve this plan.',
    starting: 'Starting the approved assignments.',
    running: 'Running the approved assignments.',
    approved: 'The plan was approved.',
    expired: 'The plan expired before approval.',
    invalidated: 'The plan was invalidated.',
    cancelled: 'The plan was cancelled.',
    failed: 'Planning did not produce an approvable plan.',
  };
  const TONE_COUNT = 6;

  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function detailOf(value) {
    return text(value).trim();
  }

  function lower(value) {
    return detailOf(value).toLowerCase();
  }

  function numberOf(value) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
  }

  function firstNumber(...values) {
    for (const value of values) {
      const number = numberOf(value);
      if (number !== null) return number;
    }
    return null;
  }

  function translate(key, fallback) {
    const english = fallback === undefined ? key : fallback;
    if (typeof t !== 'function') return english;
    try {
      const value = t(key);
      return typeof value === 'string' && value && value !== key ? value : english;
    } catch {
      return english;
    }
  }

  function formatLabel(key, values, fallback) {
    const template = translate(key, fallback);
    return template.replace(/\{(\w+)\}/g, (match, name) =>
      Object.hasOwn(values, name) ? String(values[name]) : match,
    );
  }

  function fallbackName(id) {
    if (id === 'claude') return 'Claude Code';
    if (id === 'codex') return 'Codex';
    if (id === 'api') return 'Custom API';
    if (id === SYSTEM_LANE) return 'Navo';
    return id;
  }

  function profileRuntimeId(profile) {
    if (!profile || typeof profile !== 'object') return '';
    const engine = detailOf(profile.engine);
    const id = detailOf(profile.id);
    if (engine === 'api') return id || engine;
    return engine || id;
  }

  function formatDuration(ms) {
    const value = numberOf(ms);
    if (value === null) return '';
    const safe = Math.max(0, value);
    if (safe < 1000) return Math.round(safe) + ' ms';
    if (safe < 60000) {
      const seconds = safe / 1000;
      return (seconds < 10 ? seconds.toFixed(1) : String(Math.round(seconds))) + ' s';
    }
    const minutes = Math.floor(safe / 60000);
    const seconds = Math.round((safe % 60000) / 1000);
    if (minutes < 60) return minutes + 'm ' + seconds + 's';
    return Math.floor(minutes / 60) + 'h ' + (minutes % 60) + 'm';
  }

  function previewText(value, max = 150, lastLine = false) {
    const raw = detailOf(value);
    if (!raw) return '';
    let source = raw;
    if (lastLine) {
      const lines = raw
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter(Boolean);
      if (lines.length) source = lines[lines.length - 1];
    }
    const flat = source.replace(/\s+/g, ' ').trim();
    if (!flat) return '';
    return flat.length > max ? flat.slice(0, max - 1) + '…' : flat;
  }

  function handoffBody(detail) {
    const lines = detailOf(detail).split(/\r?\n/);
    if (lines.length > 1 && lines[0].includes('→')) return lines.slice(1).join('\n').trim();
    return detailOf(detail);
  }

  function handoffTitles() {
    return [...HANDOFF_KEYS.map((key) => translate(key, key)), ...HANDOFF_KEYS];
  }

  function isHandoffTitle(title) {
    const clean = detailOf(title);
    return !!clean && handoffTitles().includes(clean);
  }

  function relayTitle() {
    return translate('Relay', 'Relay');
  }

  function chainRowsFor(record, rows) {
    const list = Array.isArray(rows) ? rows.filter((row) => row && typeof row === 'object') : [];
    const id = detailOf(record && record.id);
    if (!id) return [];
    let resolver =
      typeof traceChainRows === 'function'
        ? traceChainRows
        : typeof globalThis !== 'undefined' && typeof globalThis.traceChainRows === 'function'
          ? globalThis.traceChainRows
          : null;
    if (!resolver && typeof require === 'function') {
      try {
        resolver = require('./trace-chain.js').traceChainRows;
      } catch {
        resolver = null;
      }
    }
    const chain = resolver ? resolver(list, id) : [];
    if (Array.isArray(chain) && chain.length) return chain;
    const selected = list.find((row) => detailOf(row.id) === id);
    return [selected || record].filter(Boolean);
  }

  function recordMapOf(records) {
    const map = new Map();
    if (records instanceof Map) {
      for (const [key, value] of records) {
        if (value && typeof value === 'object') map.set(String(key), value);
      }
      return map;
    }
    if (Array.isArray(records)) {
      for (const value of records) {
        if (value && typeof value === 'object' && value.id != null) {
          map.set(String(value.id), value);
        }
      }
      return map;
    }
    if (records && typeof records === 'object') {
      for (const [key, value] of Object.entries(records)) {
        if (value && typeof value === 'object') map.set(String(key), value);
      }
    }
    return map;
  }

  function normalizeTrace(raw) {
    const source = raw && typeof raw === 'object' ? raw : {};
    const lanes = (Array.isArray(source.lanes) ? source.lanes : [])
      .filter((lane) => lane && lane.id != null)
      .map((lane) => ({
        id: detailOf(lane.id),
        name: detailOf(lane.name) || fallbackName(detailOf(lane.id)),
      }))
      .filter((lane) => lane.id);
    const steps = (Array.isArray(source.steps) ? source.steps : [])
      .filter((step) => step && typeof step === 'object')
      .map((step) => ({
        lane: detailOf(step.lane) || SYSTEM_LANE,
        kind: detailOf(step.kind) || 'turn',
        title: text(step.title),
        detail: detailOf(step.detail),
        durationMs: numberOf(step.durationMs),
        turn: numberOf(step.turn),
        live: step.live === true,
        failed: step.failed === true,
        target: detailOf(step.target) || null,
        sessionId: detailOf(step.sessionId),
        sessionIndex: numberOf(step.sessionIndex),
        sessionLabel: detailOf(step.sessionLabel),
      }));
    return { lanes, steps, status: detailOf(source.status) };
  }

  function buildTraceSafe(orderedRecords, chainRows) {
    let builder =
      typeof buildTraceChain === 'function'
        ? buildTraceChain
        : typeof globalThis !== 'undefined' && typeof globalThis.buildTraceChain === 'function'
          ? globalThis.buildTraceChain
          : null;
    if (!builder && typeof require === 'function') {
      try {
        builder = require('./trace-chain.js').buildTraceChain;
      } catch {
        builder = null;
      }
    }
    if (!builder) return { lanes: [], steps: [], status: '' };
    try {
      return normalizeTrace(builder(orderedRecords, chainRows));
    } catch {
      return { lanes: [], steps: [], status: '' };
    }
  }

  function eventsOf(record) {
    return record && Array.isArray(record.events) ? record.events : [];
  }

  function sessionLabelFor(purpose) {
    if (purpose === 'diagnose') return translate('Diagnosis', 'Diagnosis');
    if (purpose === 'repair') return translate('Repair', 'Repair');
    return translate('Original task', 'Original task');
  }

  function statusLabelFor(status) {
    const key = STATUS_KEYS[status];
    return key ? translate(key, key) : detailOf(status);
  }

  function stateLabelFor(state) {
    const key = STATE_KEYS[state] || STATE_KEYS.waiting;
    return translate(key, key);
  }

  function planStatusOf(value) {
    const status = lower(value);
    return Object.hasOwn(PLAN_STATUS_KEYS, status) ? status : '';
  }

  function planStatusLabelFor(status) {
    const key = PLAN_STATUS_KEYS[planStatusOf(status)];
    return key ? translate(key, key) : detailOf(status);
  }

  function planDetailFor(status, reason) {
    const key = PLAN_DETAIL_KEYS[planStatusOf(status)];
    const base = key ? translate(key, key) : '';
    const extra = detailOf(reason);
    if (base && extra) return base + ' · ' + extra;
    return base || extra;
  }

  // Plan statuses are shown as Navo timeline steps. Explicit plan events win;
  // the current record.plan_status fills in a synthetic status step after a
  // refresh when only the latest state survived.
  function planStepsFor(record, sessionId) {
    if (!record || typeof record !== 'object') return [];
    const steps = [];
    const seen = [];
    const push = (status, reason) => {
      if (!status) return;
      if (seen.length && seen[seen.length - 1] === status) {
        if (reason && steps.length) steps[steps.length - 1].detail = planDetailFor(status, reason);
        return;
      }
      seen.push(status);
      steps.push({
        lane: SYSTEM_LANE,
        kind: 'plan',
        title: planStatusLabelFor(status),
        detail: planDetailFor(status, reason),
        durationMs: null,
        turn: null,
        live: false,
        failed: status === 'expired' || status === 'invalidated' || status === 'failed',
        target: null,
        sessionId: detailOf(sessionId),
        sessionIndex: null,
        sessionLabel: '',
        planStatus: status,
      });
    };
    for (const event of eventsOf(record)) {
      if (!event || typeof event !== 'object') continue;
      const type = lower(event.type);
      if (type === 'plan' || type === 'plan_review' || type === 'plan_status') {
        push(planStatusOf(event.status || event.state || event.phase), detailOf(event.reason));
        continue;
      }
      if (type === 'parallel') {
        const phase = lower(event.phase);
        if (phase === 'plan_review' || phase === 'review_plan' || phase === 'approval') {
          push(planStatusOf(event.status || event.state), detailOf(event.reason));
        }
      }
    }
    const history = Array.isArray(record.plan_history)
      ? record.plan_history
      : Array.isArray(record.plan_events)
        ? record.plan_events
        : [];
    for (const entry of history) {
      if (!entry || typeof entry !== 'object') continue;
      push(planStatusOf(entry.status || entry.state || entry.phase), detailOf(entry.reason));
    }
    const current = planStatusOf(record.plan_status || record.plan_review?.status || record.plan?.status);
    if (current)
      push(
        current,
        detailOf(record.plan_reason || record.plan_review?.reason || record.plan?.reason),
      );
    return steps;
  }

  function roleLabelFor(role) {
    const key = ROLE_KEYS[role];
    return key ? translate(key, key) : '';
  }

  function matchProfileLane(profile, laneIds) {
    if (!profile || typeof profile !== 'object') return '';
    const ids = [profile.id, profileRuntimeId(profile), profile.engine]
      .map(detailOf)
      .filter(Boolean);
    for (const id of ids) {
      if (laneIds.has(id)) return id;
    }
    return '';
  }

  function reviewerProfileOf(session) {
    const record = session.record || {};
    const assignment =
      record.assignment && typeof record.assignment === 'object' ? record.assignment : null;
    if (assignment && assignment.reviewer && typeof assignment.reviewer === 'object') {
      return assignment.reviewer;
    }
    const row = session.row || {};
    return row.reviewer_id || record.reviewer_id
      ? {
          id: row.reviewer_id || record.reviewer_id,
          name: row.reviewer_name || record.reviewer_name,
          engine: row.reviewer_id || record.reviewer_id,
        }
      : null;
  }

  function agentMatchesReviewer(agent, reviewer, laneId, session) {
    const raw = detailOf(agent);
    if (!raw) return false;
    const ids = new Set([detailOf(laneId)]);
    if (reviewer) {
      for (const value of [reviewer.id, reviewer.engine, profileRuntimeId(reviewer)]) {
        const id = detailOf(value);
        if (id) ids.add(id);
      }
    }
    const row = session.row || {};
    const record = session.record || {};
    for (const value of [row.reviewer_id, record.reviewer_id]) {
      const id = detailOf(value);
      if (id) ids.add(id);
    }
    return ids.has(raw);
  }

  function sessionRoles(session, laneIds) {
    const record = session.record || {};
    const row = session.row || {};
    const roles = { lead: '', reviewer: '' };
    const assignment =
      record.assignment && typeof record.assignment === 'object' ? record.assignment : null;
    if (assignment) {
      roles.lead = matchProfileLane(assignment.lead, laneIds);
      roles.reviewer = matchProfileLane(assignment.reviewer, laneIds);
    }
    if (!roles.lead) {
      const candidates = [
        row.lead_id,
        row.lead_engine,
        record.lead_id,
        record.lead_engine,
        record.lead_agent,
      ]
        .map(detailOf)
        .filter(Boolean);
      roles.lead = candidates.find((id) => laneIds.has(id)) || '';
    }
    if (!roles.reviewer) {
      const candidates = [row.reviewer_id, record.reviewer_id].map(detailOf).filter(Boolean);
      roles.reviewer = candidates.find((id) => laneIds.has(id)) || '';
    }
    return roles;
  }

  function addLaneName(laneNames, laneOrder, id, name) {
    const clean = detailOf(id);
    if (!clean) return;
    if (!laneNames.has(clean)) {
      laneOrder.push(clean);
      laneNames.set(clean, detailOf(name) || fallbackName(clean));
    } else if (detailOf(name) && laneNames.get(clean) === fallbackName(clean)) {
      laneNames.set(clean, detailOf(name));
    }
  }

  function stepPreview(step) {
    const detail = detailOf(step.detail);
    if (!detail) return '';
    if (step.kind === 'message') {
      const body = isHandoffTitle(step.title) ? handoffBody(detail) : detail;
      return previewText(body);
    }
    if (step.live || step.failed) return previewText(detail, 160, true);
    const lines = detail
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    if (step.kind === 'check' && lines.length > 1) {
      return previewText(lines.slice(0, 2).join(' · '), 170);
    }
    return previewText(lines[0] || detail);
  }

  function stripFinalPrefix(value) {
    return detailOf(value).replace(/^\s*(?:FINAL|WAIT)\s*:\s*/i, '');
  }

  // One short action phrase for the timeline row. Full details stay available
  // behind the expandable step, so verbose previews and raw FINAL prefixes are
  // never shown by default.
  function stepBrief(step, live) {
    const title = detailOf(step.title);
    if (step.kind === 'message' || step.kind === 'start' || step.kind === 'queue') return title;
    if (step.kind === 'end' || step.kind === 'error' || step.kind === 'plan') return title;
    const raw = detailOf(step.detail);
    if (!raw) return title;
    const lines = raw
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    let source = raw;
    if (step.kind === 'turn') {
      source = live || step.failed ? lines[lines.length - 1] || raw : lines[0] || raw;
    } else if (step.kind === 'check') {
      source = lines.length > 1 && /^Attempt\s+\d+/i.test(lines[0]) ? lines[1] : lines[0];
    }
    const flat = stripFinalPrefix(source).replace(/\s+/g, ' ').trim();
    if (!flat) return title;
    return flat.length > 72 ? flat.slice(0, 71) + '…' : flat;
  }

  function deriveSteps(trace, sessions, laneNames, roleByLane, systemActive) {
    const multi = sessions.length > 1;
    const sessionById = new Map(sessions.map((session) => [session.id, session]));
    let previousSession = null;
    return trace.steps.map((step, index) => {
      const laneId = detailOf(step.lane) || SYSTEM_LANE;
      const targetId = detailOf(step.target);
      const sessionId = detailOf(step.sessionId);
      const session = sessionById.get(sessionId) || null;
      const isFirstOfSession = !!sessionId && sessionId !== previousSession;
      if (sessionId) previousSession = sessionId;
      const isLast = index === trace.steps.length - 1;
      const live =
        step.live === true ||
        (isLast && systemActive && step.kind === 'check' && laneId === SYSTEM_LANE);
      const brief = stepBrief({ ...step, live }, live);
      return {
        key: (sessionId || 'chain') + ':' + index + ':' + step.kind,
        index,
        lane: laneId,
        laneName: laneNames.get(laneId) || fallbackName(laneId),
        kind: step.kind,
        title: detailOf(step.title),
        detail: detailOf(step.detail),
        preview: stepPreview({ ...step, live }),
        brief,
        target: targetId || null,
        targetName: targetId ? laneNames.get(targetId) || fallbackName(targetId) : '',
        durationMs: step.durationMs,
        duration: formatDuration(step.durationMs),
        live,
        failed: step.failed === true,
        sessionId,
        sessionIndex: session?.index || numberOf(step.sessionIndex) || 1,
        sessionLabel:
          session?.label ||
          detailOf(step.sessionLabel) ||
          translate('Original task', 'Original task'),
        sessionStatus: session?.status || '',
        sessionStart: multi && isFirstOfSession,
      };
    });
  }

  function reviewEdgeOrder(trace, sessionId, reviewerLane, sessionIndex) {
    const steps = trace.steps;
    let reviewerTurn = -1;
    for (let index = steps.length - 1; index >= 0; index -= 1) {
      const step = steps[index];
      if (step.sessionId === sessionId && step.kind === 'turn' && step.lane === reviewerLane) {
        reviewerTurn = index;
        break;
      }
    }
    if (reviewerTurn >= 0) {
      for (let index = reviewerTurn - 1; index >= 0; index -= 1) {
        if (steps[index].sessionId === sessionId && steps[index].kind === 'check') return index;
      }
      return reviewerTurn;
    }
    for (let index = steps.length - 1; index >= 0; index -= 1) {
      if (steps[index].sessionId === sessionId && steps[index].kind === 'check') return index;
    }
    return steps.length + sessionIndex;
  }

  function deriveEdges(trace, sessions, laneNames, sessionById) {
    const edges = [];
    const edgeByKey = new Map();
    const relay = relayTitle();
    const reviewLabel = translate('Review', 'Review');

    function addEdge(data, order) {
      const key = [data.sessionId, data.kind, data.from, data.to].join('|');
      if (edgeByKey.has(key)) {
        const existing = edges[edgeByKey.get(key)];
        existing.count += 1;
        if (data.detail) existing.detail = data.detail;
        if (data.detail) existing.preview = previewText(data.detail, 190);
        existing.order = Math.max(existing.order, order);
        return existing;
      }
      const edge = {
        kind: data.kind,
        from: data.from,
        to: data.to,
        fromName: laneNames.get(data.from) || fallbackName(data.from),
        toName: laneNames.get(data.to) || fallbackName(data.to),
        label: data.label,
        detail: detailOf(data.detail),
        preview: previewText(data.detail, 190),
        sessionId: detailOf(data.sessionId),
        sessionLabel: detailOf(data.sessionLabel),
        count: 1,
        order,
        active: false,
      };
      edgeByKey.set(key, edges.length);
      edges.push(edge);
      return edge;
    }

    trace.steps.forEach((step, index) => {
      if (step.kind !== 'message') return;
      const from = detailOf(step.lane);
      const to = detailOf(step.target);
      if (!from || !to) return;
      const sessionId = detailOf(step.sessionId);
      const session = sessionById.get(sessionId) || null;
      const title = detailOf(step.title);
      const handoff = isHandoffTitle(title);
      let kind = handoff ? 'handoff' : title === relay || title === 'Relay' ? 'relay' : 'message';
      let label =
        title || (handoff ? translate('Handoff', 'Handoff') : translate('Message', 'Message'));
      if (!handoff && session?.roles?.reviewer) {
        const lead = session.roles.lead;
        const reviewer = session.roles.reviewer;
        if ((from === lead && to === reviewer) || (from === reviewer && to === lead)) {
          kind = 'review';
          label = reviewLabel;
        }
      }
      addEdge(
        {
          kind,
          from,
          to,
          label,
          detail: handoff ? handoffBody(step.detail) : step.detail,
          sessionId,
          sessionLabel: session?.label || step.sessionLabel,
        },
        index,
      );
    });

    const pairKeys = new Set(
      edges.map((edge) => [edge.sessionId, edge.kind, edge.from, edge.to].join('|')),
    );
    for (const session of sessions) {
      const record = session.record;
      if (!record || !session.roles?.lead || !session.roles?.reviewer) continue;
      const lead = session.roles.lead;
      const reviewer = session.roles.reviewer;
      const reviewerProfile = reviewerProfileOf(session);
      const events = eventsOf(record);
      let reviewerStarted = false;
      let reviewerTurn = null;
      let reviewerOutput = '';
      let sawReview = false;
      let sawRevision = false;
      for (const event of events) {
        if (!event || typeof event !== 'object') continue;
        if (event.type === 'delivery') {
          const phase = lower(event.phase);
          if (phase === 'review') sawReview = true;
          if (phase === 'revision') sawRevision = true;
        }
        if (event.type === 'turn_started' || event.type === 'turn_finished') {
          if (agentMatchesReviewer(event.agent, reviewerProfile, reviewer, session)) {
            reviewerStarted = true;
            if (event.type === 'turn_finished') {
              reviewerTurn = event;
              reviewerOutput =
                detailOf(event.final_text) || detailOf(event.raw_output) || reviewerOutput;
            } else if (!reviewerTurn) {
              reviewerTurn = event;
            }
          }
        }
      }
      if (!sawReview && !sawRevision && !reviewerStarted) continue;
      const forward = [session.id, 'review', lead, reviewer].join('|');
      if (!pairKeys.has(forward)) {
        const order = reviewEdgeOrder(trace, session.id, reviewer, session.index);
        addEdge(
          {
            kind: 'review',
            from: lead,
            to: reviewer,
            label: reviewLabel,
            detail: reviewerOutput,
            sessionId: session.id,
            sessionLabel: session.label,
          },
          order,
        );
        pairKeys.add(forward);
      }
      if (sawRevision) {
        const reverse = [session.id, 'review', reviewer, lead].join('|');
        if (!pairKeys.has(reverse)) {
          addEdge(
            {
              kind: 'review',
              from: reviewer,
              to: lead,
              label: reviewLabel,
              detail: reviewerOutput,
              sessionId: session.id,
              sessionLabel: session.label,
            },
            reviewEdgeOrder(trace, session.id, reviewer, session.index) + 0.5,
          );
          pairKeys.add(reverse);
        }
      }
    }
    return edges.sort((left, right) => left.order - right.order);
  }

  function laneStateFor(laneId, laneSteps, assignedSessions, sessionById, fallbackStatus) {
    const latestAssigned = assignedSessions.length
      ? assignedSessions[assignedSessions.length - 1]
      : null;
    const turnSteps = laneSteps.filter((step) => step.kind === 'turn');
    const lastTurn = turnSteps.length ? turnSteps[turnSteps.length - 1] : null;
    const lastQueue = [...laneSteps].reverse().find((step) => step.kind === 'queue') || null;
    const stepSession = lastTurn?.sessionId ? sessionById.get(lastTurn.sessionId) : null;
    const session = latestAssigned || stepSession || null;
    const status = session?.status || fallbackStatus || '';
    const relevantTurn =
      lastTurn && (!session || !lastTurn.sessionId || lastTurn.sessionId === session.id)
        ? lastTurn
        : null;
    const waitingTitle = translate('Waiting', 'Waiting');
    const stoppedTitle = translate('Stopped', 'Stopped');
    const isStoppedStep = (step) =>
      !!step && (step.title === stoppedTitle || step.title === 'Stopped');
    const isWaitingStep = (step) =>
      !!step && (step.title === waitingTitle || step.title === 'Waiting');

    if (status === 'queued') {
      return {
        state: 'waiting',
        step: lastQueue || relevantTurn || lastTurn,
        waitingStep: isWaitingStep(relevantTurn) ? relevantTurn : null,
      };
    }
    if (status === 'running') {
      if (relevantTurn?.live) return { state: 'active', step: relevantTurn, live: true };
      return {
        state: 'waiting',
        step: relevantTurn || lastQueue,
        waitingStep: isWaitingStep(relevantTurn) ? relevantTurn : null,
      };
    }
    if (status === 'failed') {
      if (lastTurn?.failed) return { state: 'failed', step: lastTurn };
      if (isStoppedStep(lastTurn)) return { state: 'stopped', step: lastTurn };
      if (lastTurn) return { state: 'completed', step: lastTurn };
      return { state: 'stopped', step: null };
    }
    if (status === 'cancelled') {
      if (isStoppedStep(lastTurn) || lastTurn?.failed) return { state: 'stopped', step: lastTurn };
      if (lastTurn) return { state: 'completed', step: lastTurn };
      return { state: 'stopped', step: null };
    }
    if (status === 'completed') {
      if (lastTurn?.failed) return { state: 'failed', step: lastTurn };
      return { state: 'completed', step: lastTurn };
    }
    if (lastTurn?.live) return { state: 'active', step: lastTurn };
    if (lastTurn?.failed) return { state: 'failed', step: lastTurn };
    if (lastTurn) return { state: 'completed', step: lastTurn };
    if (lastQueue) return { state: 'waiting', step: lastQueue };
    return { state: 'waiting', step: null };
  }

  function doingFor(state, step, errorText) {
    if (state === 'active') {
      return previewText(step?.detail, 155, true) || translate('Working', 'Working');
    }
    if (state === 'failed') {
      return (
        previewText(step?.detail, 175, true) ||
        previewText(errorText, 175, true) ||
        translate('Failed', 'Failed')
      );
    }
    const preview = previewText(step?.detail, 145);
    if (preview) return preview;
    const key = STATE_KEYS[state] || 'Waiting';
    return translate(key, key);
  }

  function sumDurations(steps) {
    let total = 0;
    for (const step of steps) {
      if (step.durationMs !== null) total += step.durationMs;
    }
    return total;
  }

  function systemCheckActive(session) {
    if (!session || session.status !== 'running') return false;
    const events = eventsOf(session.record);
    const last = events.length ? events[events.length - 1] : null;
    return !!last && last.type === 'delivery' && !last.report;
  }

  function deriveAgents(trace, sessions, laneNames, laneOrder, roleByLane, sessionById, status) {
    const human = [];
    const stepsByLane = new Map();
    for (const step of trace.steps) {
      if (!stepsByLane.has(step.lane)) stepsByLane.set(step.lane, []);
      stepsByLane.get(step.lane).push(step);
    }
    for (const laneId of laneOrder) {
      if (laneId === SYSTEM_LANE) continue;
      const laneSteps = stepsByLane.get(laneId) || [];
      const assignedSessions = sessions.filter(
        (session) => session.roles?.lead === laneId || session.roles?.reviewer === laneId,
      );
      const role = roleByLane.get(laneId) || '';
      const hasActivity = laneSteps.length > 0;
      const activeAssigned = assignedSessions.some(
        (session) => session.status === 'running' || session.status === 'queued',
      );
      if (
        !hasActivity &&
        !(role === 'lead' && assignedSessions.length) &&
        !(activeAssigned && assignedSessions.length)
      ) {
        continue;
      }
      const { state, step } = laneStateFor(
        laneId,
        laneSteps,
        assignedSessions,
        sessionById,
        status,
      );
      const turnSteps = laneSteps.filter((item) => item.kind === 'turn');
      const duration = sumDurations(turnSteps);
      const stepSession = step?.sessionId ? sessionById.get(step.sessionId) : null;
      const errorSession = stepSession || assignedSessions[assignedSessions.length - 1] || null;
      const errorText = detailOf(errorSession?.record?.error) || detailOf(errorSession?.row?.error);
      human.push({
        id: laneId,
        name: laneNames.get(laneId) || fallbackName(laneId),
        role,
        roleLabel: roleLabelFor(role),
        state,
        stateLabel: stateLabelFor(state),
        doing: doingFor(state, step, errorText),
        turns: turnSteps.length,
        durationMs: duration > 0 ? duration : null,
        system: false,
      });
    }

    const systemSteps = stepsByLane.get(SYSTEM_LANE) || [];
    const systemActive = systemCheckActive(sessionById.get(sessions[sessions.length - 1]?.id));
    const systemNeeded =
      human.length === 0 ||
      systemActive ||
      systemSteps.some(
        (step) =>
          step.kind === 'plan' || step.kind === 'check' || step.kind === 'error' || step.failed,
      );
    if (!systemNeeded) return { agents: human, systemActive };

    const latestSession = sessions[sessions.length - 1] || null;
    let systemState = 'waiting';
    if (status === 'queued') systemState = 'waiting';
    else if (status === 'running') systemState = systemActive ? 'active' : 'waiting';
    else if (status === 'failed') systemState = 'failed';
    else if (status === 'cancelled') systemState = 'stopped';
    else if (status === 'completed') {
      systemState = systemSteps.some((step) => step.failed) ? 'failed' : 'completed';
    } else if (systemSteps.length) {
      const last = systemSteps[systemSteps.length - 1];
      systemState = last.failed ? 'failed' : last.live ? 'active' : 'completed';
    }
    const lastSystem = systemSteps.length ? systemSteps[systemSteps.length - 1] : null;
    const systemDuration = sumDurations(systemSteps.filter((step) => step.kind === 'check'));
    const doing =
      systemState === 'active' || systemState === 'failed'
        ? previewText(lastSystem?.detail, 160, true) ||
          (systemState === 'active'
            ? detailOf(lastSystem?.title) || translate('Working', 'Working')
            : translate('Failed', 'Failed'))
        : previewText(lastSystem?.detail, 145) ||
          (systemState === 'completed'
            ? translate('Completed', 'Completed')
            : translate('Waiting', 'Waiting'));
    human.push({
      id: SYSTEM_LANE,
      name: laneNames.get(SYSTEM_LANE) || 'Navo',
      role: 'system',
      roleLabel: '',
      state: systemState,
      stateLabel: stateLabelFor(systemState),
      doing,
      turns: 0,
      durationMs: systemDuration > 0 ? systemDuration : null,
      system: true,
    });
    return { agents: human, systemActive };
  }

  function collectErrors(sessions, trace) {
    const errors = [];
    const seen = new Set();
    function add(value) {
      const clean = detailOf(value);
      if (!clean || seen.has(clean)) return;
      for (const existing of seen) {
        if (existing.includes(clean) || clean.includes(existing)) return;
      }
      seen.add(clean);
      errors.push({ text: clean, preview: previewText(clean, 220) });
    }
    const ordered = [...sessions].sort(
      (left, right) => Number(right.focused) - Number(left.focused) || right.index - left.index,
    );
    for (const session of ordered) {
      const record = session.record || {};
      const row = session.row || {};
      add(record.error);
      add(row.error);
      const events = eventsOf(record);
      let latestReport = null;
      for (let index = events.length - 1; index >= 0; index -= 1) {
        const event = events[index];
        if (event && event.type === 'delivery' && event.report) {
          latestReport = event.report;
          break;
        }
      }
      const unresolved = session.status === 'failed' || session.status === 'running';
      if (latestReport && latestReport.passed === false && unresolved) {
        add(latestReport.problem);
        const diagnostic = latestReport.diagnostic;
        if (diagnostic && typeof diagnostic === 'object') {
          const parts = [diagnostic.case, diagnostic.location, diagnostic.detail]
            .map(detailOf)
            .filter(Boolean);
          if (parts.length) add(parts.join(' · '));
        }
      }
      if (session.status === 'failed') {
        const failed = trace.steps.filter(
          (step) => step.sessionId === session.id && step.failed && step.detail,
        );
        if (failed.length) add(failed[failed.length - 1].detail);
      }
    }
    return errors;
  }

  function elapsedForSession(session, trace, now) {
    if (!session) return { startedAtMs: null, elapsedMs: null, ticking: false };
    const record = session.record || {};
    const row = session.row || {};
    const start = firstNumber(record.created_at_ms, row.created_at_ms);
    const end = firstNumber(record.updated_at_ms, row.updated_at_ms);
    const active = session.status === 'running' || session.status === 'queued';
    const sessionSteps = trace.steps.filter((step) => !session.id || step.sessionId === session.id);
    const fallback = sumDurations(sessionSteps);
    if (active) {
      if (start !== null) {
        return { startedAtMs: start, elapsedMs: Math.max(0, now - start), ticking: true };
      }
      if (fallback > 0) return { startedAtMs: null, elapsedMs: fallback, ticking: false };
      return { startedAtMs: null, elapsedMs: null, ticking: false };
    }
    if (start !== null && end !== null && end >= start) {
      return { startedAtMs: start, elapsedMs: end - start, ticking: false };
    }
    if (fallback > 0) return { startedAtMs: start, elapsedMs: fallback, ticking: false };
    return { startedAtMs: start, elapsedMs: null, ticking: false };
  }

  function emptyTrace() {
    return {
      id: '',
      status: '',
      statusLabel: '',
      active: false,
      startedAtMs: null,
      elapsedMs: null,
      elapsed: '',
      ticking: false,
      focusId: '',
      sessions: [],
      agents: [],
      edges: [],
      steps: [],
      errors: [],
      loadError: '',
      planStatus: '',
      planStatusLabel: '',
      planReason: '',
    };
  }

  function buildChatTrace(options = {}) {
    const record = options.record && typeof options.record === 'object' ? options.record : null;
    const focusId = detailOf(options.focusId) || detailOf(record && record.id);
    const now = numberOf(options.now) ?? Date.now();
    const records = recordMapOf(options.records);
    if (record && record.id != null) records.set(String(record.id), record);
    let chainRows;
    if (Array.isArray(options.chainRows) && options.chainRows.length) {
      chainRows = options.chainRows.filter((row) => row && typeof row === 'object');
    } else {
      chainRows = chainRowsFor(record, options.rows);
    }
    if (!chainRows.length && record) chainRows = [record];
    if (!chainRows.length) return { ...emptyTrace(), loadError: detailOf(options.loadError) };

    const orderedRecords = chainRows.map((row) => {
      const id = detailOf(row.id);
      if (id && record && id === detailOf(record.id)) return record;
      return records.get(id) || null;
    });
    const trace = buildTraceSafe(orderedRecords, chainRows);
    const sessions = chainRows.map((row, index) => {
      const rec = orderedRecords[index] || null;
      const id = detailOf(row.id) || detailOf(rec && rec.id);
      const status = lower((rec && rec.status) || row.status);
      const purpose = lower(row.purpose || (rec && rec.purpose));
      return {
        id,
        index: index + 1,
        status,
        purpose,
        label: sessionLabelFor(purpose),
        focused: id === focusId,
        record: rec,
        row,
        roles: { lead: '', reviewer: '' },
      };
    });
    const sessionById = new Map(sessions.map((session) => [session.id, session]));

    const laneNames = new Map();
    const laneOrder = [];
    for (const session of sessions) {
      const rec = session.record || {};
      const assignment =
        rec.assignment && typeof rec.assignment === 'object' ? rec.assignment : null;
      for (const profile of [assignment?.lead, assignment?.reviewer].filter(Boolean)) {
        for (const key of [profile.id, profileRuntimeId(profile), profile.engine]) {
          const id = detailOf(key);
          if (id && id !== SYSTEM_LANE && !laneNames.has(id)) {
            addLaneName(laneNames, laneOrder, id, profile.name);
          }
        }
      }
    }
    for (const lane of trace.lanes) addLaneName(laneNames, laneOrder, lane.id, lane.name);
    for (const step of trace.steps) {
      addLaneName(laneNames, laneOrder, step.lane, '');
      if (step.target) addLaneName(laneNames, laneOrder, step.target, '');
    }
    if (!laneNames.has(SYSTEM_LANE)) addLaneName(laneNames, laneOrder, SYSTEM_LANE, 'Navo');
    const laneIds = new Set(laneNames.keys());

    for (const session of sessions) session.roles = sessionRoles(session, laneIds);
    const roleByLane = new Map();
    for (const session of sessions) {
      if (!session.focused) continue;
      const { lead, reviewer } = session.roles;
      if (lead) roleByLane.set(lead, 'lead');
      if (reviewer) roleByLane.set(reviewer, 'reviewer');
    }
    for (const session of sessions) {
      const { lead, reviewer } = session.roles;
      if (lead && !roleByLane.has(lead)) roleByLane.set(lead, 'lead');
      if (reviewer && !roleByLane.has(reviewer)) roleByLane.set(reviewer, 'reviewer');
    }

    const leafSession = sessions[sessions.length - 1] || null;
    const focusedSession = sessions.find((session) => session.focused) || null;
    const status = lower(leafSession?.status || record?.status || trace.status);
    const active = status === 'running' || status === 'queued';
    const elapsed = elapsedForSession(leafSession, trace, now);
    const systemActive = systemCheckActive(leafSession);
    const planRecord = leafSession?.record || record || {};
    const planRow = leafSession?.row || {};
    const planSource = {
      ...planRecord,
      plan_status:
        planRecord.plan_status ||
        planRecord.plan_review?.status ||
        planRecord.plan?.status ||
        planRow.plan_status ||
        record?.plan_status ||
        '',
      plan_reason:
        planRecord.plan_reason ||
        planRecord.plan_review?.reason ||
        planRecord.plan?.reason ||
        planRow.plan_reason ||
        record?.plan_reason ||
        '',
    };
    const planSteps = planStepsFor(planSource, leafSession?.id || detailOf(record?.id));
    if (planSteps.length) trace.steps = [...planSteps, ...trace.steps];
    let planStatus = planStatusOf(planSource.plan_status);
    if (!planStatus && planSteps.length) planStatus = planSteps[planSteps.length - 1].planStatus;
    const planReason = detailOf(planSource.plan_reason);
    const steps = deriveSteps(trace, sessions, laneNames, roleByLane, systemActive);
    const edges = deriveEdges(trace, sessions, laneNames, sessionById);
    const { agents } = deriveAgents(
      trace,
      sessions,
      laneNames,
      laneOrder,
      roleByLane,
      sessionById,
      status,
    );
    const stateByLane = new Map(agents.map((agent) => [agent.id, agent.state]));
    const activeTargets = new Set();
    if (active) {
      for (let index = edges.length - 1; index >= 0; index -= 1) {
        const edge = edges[index];
        if (stateByLane.get(edge.to) === 'active' && !activeTargets.has(edge.to)) {
          edge.active = true;
          activeTargets.add(edge.to);
        }
      }
    }
    return {
      id: focusId || leafSession?.id || '',
      status,
      statusLabel: statusLabelFor(status),
      active,
      startedAtMs: elapsed.startedAtMs,
      elapsedMs: elapsed.elapsedMs,
      elapsed: formatDuration(elapsed.elapsedMs),
      ticking: elapsed.ticking,
      focusId,
      sessions: sessions.map((session) => ({
        id: session.id,
        index: session.index,
        label: session.label,
        status: session.status,
        statusLabel: statusLabelFor(session.status),
        focused: session.focused,
      })),
      agents,
      edges,
      steps,
      errors: collectErrors(sessions, trace),
      loadError: detailOf(options.loadError),
      planStatus,
      planStatusLabel: planStatus ? planStatusLabelFor(planStatus) : '',
      planReason,
    };
  }

  const hasDom = typeof document !== 'undefined';
  const state = {
    entries: new Map(),
    pending: new Map(),
    timer: null,
  };
  // State for the always-visible single-row progress strip above #log.
  const stripState = {
    node: null,
    sig: '',
    ticking: false,
    startedAtMs: null,
    elapsedText: '',
  };

  function el(tag, cls, textValue, parent) {
    const item = document.createElement(tag);
    if (cls) item.className = cls;
    if (textValue) item.textContent = textValue;
    if (parent) parent.append(item);
    return item;
  }

  function initialOf(name) {
    const chars = Array.from(detailOf(name));
    return chars.length ? chars[0].toUpperCase() : '?';
  }

  function markSvg() {
    const ns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(ns, 'svg');
    for (const [name, value] of Object.entries({
      viewBox: '0 0 24 24',
      width: '16',
      height: '16',
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': '1.7',
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
      'aria-hidden': 'true',
    })) {
      svg.setAttribute(name, value);
    }
    const nodes = [
      ['circle', { cx: '6', cy: '6', r: '2.1' }],
      ['circle', { cx: '18', cy: '12', r: '2.1' }],
      ['circle', { cx: '7', cy: '18', r: '2.1' }],
      ['path', { d: 'M8 7.1 16 11M16 13 9 17' }],
    ];
    for (const [tag, attrs] of nodes) {
      const shape = document.createElementNS(ns, tag);
      for (const [name, value] of Object.entries(attrs)) shape.setAttribute(name, value);
      svg.append(shape);
    }
    return svg;
  }

  function rowsFromPage() {
    try {
      if (typeof allSessions !== 'undefined' && Array.isArray(allSessions)) return allSessions;
    } catch {
      // The page list is unavailable in isolated or test environments.
    }
    return [];
  }

  function workspaceOf(record) {
    const own = detailOf(record && record.workspace);
    if (own) return own;
    try {
      if (typeof config !== 'undefined' && config && typeof config.workspace === 'string') {
        return config.workspace;
      }
    } catch {
      // Fall back to an empty workspace when page configuration is absent.
    }
    return '';
  }

  function entryKey(workspace, id) {
    return String(workspace || '') + '\u0000' + String(id || '');
  }

  function buildAgentCard(agent, index, parent) {
    const card = el('div', 'chatTraceAgent', '', parent);
    card.dataset.state = agent.state;
    card.dataset.tone = String(index % TONE_COUNT);
    if (agent.role) card.dataset.role = agent.role;
    card.setAttribute('role', 'listitem');
    const top = el('div', 'chatTraceAgentTop', '', card);
    const avatar = el('span', 'chatTraceAvatar', initialOf(agent.name), top);
    avatar.setAttribute('aria-hidden', 'true');
    const identity = el('div', 'chatTraceAgentId', '', top);
    const name = el('strong', 'chatTraceAgentName', agent.name, identity);
    name.title = agent.name;
    if (agent.roleLabel) el('span', 'chatTraceRole', agent.roleLabel, identity);
    const stateBadge = el('span', 'chatTraceState', '', top);
    stateBadge.dataset.state = agent.state;
    el('i', 'chatTraceStateDot', '', stateBadge);
    stateBadge.append(document.createTextNode(agent.stateLabel));
    if (agent.doing) {
      const doing = el('div', 'chatTraceDoing', agent.doing, card);
      doing.title = agent.doing;
    }
    const meta = [];
    if (agent.turns > 0)
      meta.push(formatLabel(agent.turns === 1 ? '{n} turn' : '{n} turns', { n: agent.turns }));
    if (agent.durationMs !== null) meta.push(formatDuration(agent.durationMs));
    if (meta.length) el('div', 'chatTraceAgentMeta', meta.join(' · '), card);
  }

  function buildEdge(edge, toneById, parent) {
    const row = el('div', 'chatTraceEdge', '', parent);
    row.dataset.kind = edge.kind;
    row.dataset.active = edge.active ? 'true' : 'false';
    row.setAttribute('role', 'listitem');
    const main = el('div', 'chatTraceEdgeMain', '', row);
    const fromTone = toneById.has(edge.from) ? toneById.get(edge.from) : 0;
    const toTone = toneById.has(edge.to) ? toneById.get(edge.to) : 0;
    const from = el('span', 'chatTraceEndpoint', '', main);
    from.dataset.tone = String(fromTone);
    el('i', 'chatTraceEndpointDot', '', from);
    from.append(document.createTextNode(edge.fromName));
    const middle = el('span', 'chatTraceEdgeMid', '', main);
    el('i', 'chatTraceEdgeLine', '', middle);
    el('span', 'chatTraceEdgeLabel', edge.label, middle);
    const head = el('span', 'chatTraceEdgeHead', '→', middle);
    head.setAttribute('aria-hidden', 'true');
    const to = el('span', 'chatTraceEndpoint', '', main);
    to.dataset.tone = String(toTone);
    el('i', 'chatTraceEndpointDot', '', to);
    to.append(document.createTextNode(edge.toName));
    if (edge.count > 1) el('span', 'chatTraceEdgeCount', '×' + edge.count, main);
    main.setAttribute(
      'aria-label',
      edge.fromName + ' → ' + edge.toName + (edge.label ? ' · ' + edge.label : ''),
    );
    if (edge.preview) {
      const detail = el('div', 'chatTraceEdgeDetail', edge.preview, row);
      detail.title = edge.detail || edge.preview;
    }
  }

  function buildSessionMarker(step, parent) {
    const marker = el('li', 'chatTraceSessionMarker', '', parent);
    marker.dataset.status = step.sessionStatus || '';
    el('i', 'chatTraceSessionDot', '', marker);
    marker.append(document.createTextNode(step.sessionLabel));
  }

  function buildStep(step, toneById, parent) {
    const item = el('li', 'chatTraceStep', '', parent);
    item.dataset.kind = step.kind;
    if (step.live) item.dataset.live = 'true';
    if (step.failed) item.dataset.failed = 'true';
    if (step.lane === SYSTEM_LANE) item.dataset.tone = 'system';
    else item.dataset.tone = String(toneById.has(step.lane) ? toneById.get(step.lane) : 0);
    const expandable = !!step.detail;
    const container = el(
      expandable ? 'details' : 'div',
      'chatTraceStepDetails',
      '',
      item,
    );
    if (expandable) container.dataset.chatTraceDetails = step.key;
    const row = el(expandable ? 'summary' : 'div', 'chatTraceStepRow', '', container);
    const rail = el('span', 'chatTraceStepRail', '', row);
    rail.setAttribute('aria-hidden', 'true');
    el('i', 'chatTraceStepDot', '', rail);
    const main = el('span', 'chatTraceStepMain', '', row);
    const directed = step.kind === 'message' && step.targetName;
    const who = directed ? step.laneName + ' → ' + step.targetName : step.laneName;
    const whoNode = el('span', 'chatTraceStepWho', who, main);
    whoNode.title = who;
    const brief = step.brief || step.title || '';
    const briefNode = el('span', 'chatTraceStepBrief', brief, main);
    briefNode.title = brief;
    if (step.duration) el('span', 'chatTraceStepDur', step.duration, main);
    if (expandable) {
      const body = el('div', 'chatTraceStepBody', '', container);
      if (step.title && step.title !== step.brief) {
        el('div', 'chatTraceStepMeta', step.title, body);
      }
      const detail = el('div', 'chatTraceStepDetail', step.detail, body);
      detail.title = step.detail;
    }
  }

  function buildTimeline(derived, toneById, parent) {
    if (!derived.steps.length) return;
    const multi = derived.sessions.length > 1;
    const list = el('ol', 'chatTraceTimeline', '', parent);
    derived.steps.forEach((step, index) => {
      if (multi && (step.sessionStart || index === 0)) buildSessionMarker(step, list);
      buildStep(step, toneById, list);
    });
  }

  function buildPanel(entry, derived, fragment) {
    const head = el('header', 'chatTraceHead', '', fragment);
    const sub = el('div', 'chatTraceSub', '', head);
    const statusChip = el('span', 'chatTraceStatusChip', '', sub);
    statusChip.dataset.status = derived.status || '';
    el('i', 'chatTraceStatusDot', '', statusChip);
    statusChip.append(document.createTextNode(derived.statusLabel || derived.status || ''));
    if (derived.planStatus) {
      const planChip = el(
        'span',
        'chatTracePlanStatus',
        derived.planStatusLabel || planStatusLabelFor(derived.planStatus),
        sub,
      );
      planChip.dataset.planStatus = derived.planStatus;
    }
    if (derived.active) {
      const live = el('span', 'chatTraceLive', '', sub);
      el('i', 'chatTraceLiveDot', '', live);
      live.append(document.createTextNode(translate('Live', 'Live')));
    }
    if (derived.elapsed) {
      const elapsed = el('span', 'chatTraceElapsed', derived.elapsed, sub);
      elapsed.dataset.chatTraceElapsed = 'true';
    }

    if (derived.sessions.length > 1) {
      const trail = el('div', 'chatTraceSessions', '', fragment);
      derived.sessions.forEach((session, index) => {
        if (index > 0) {
          const arrow = el('span', 'chatTraceSessionArrow', '→', trail);
          arrow.setAttribute('aria-hidden', 'true');
        }
        const chip = el('span', 'chatTraceSessionChip', '', trail);
        chip.dataset.status = session.status || '';
        if (session.focused) chip.dataset.focused = 'true';
        el('i', 'chatTraceSessionDot', '', chip);
        chip.append(document.createTextNode(session.label));
        chip.title = session.label + ' · ' + session.statusLabel;
      });
    }

    if (derived.errors.length) {
      const box = el('div', 'chatTraceErrors', '', fragment);
      box.setAttribute('role', 'alert');
      for (const error of derived.errors) {
        const line = el('div', 'chatTraceErrorLine', '', box);
        const icon = el('span', 'chatTraceErrorIcon', '!', line);
        icon.setAttribute('aria-hidden', 'true');
        const message = el('span', 'chatTraceErrorText', error.preview || error.text, line);
        message.title = error.text;
      }
    }

    if (derived.steps.length) {
      const toneById = new Map(
        derived.agents.map((agent, index) => [agent.id, index % TONE_COUNT]),
      );
      const timeline = el('div', 'chatTraceTimelineWrap', '', fragment);
      buildTimeline(derived, toneById, timeline);
    }
    if (derived.loadError) {
      const notice = el('div', 'chatTraceNotice', derived.loadError, fragment);
      notice.title = derived.loadError;
    }
  }

  function updateElapsedElements(entry, now) {
    if (!hasDom || !entry?.node?.isConnected) return;
    const nodes = entry.node.querySelectorAll('[data-chat-trace-elapsed]');
    if (!nodes.length) return;
    let value = entry.elapsedText || '';
    if (entry.ticking && entry.startedAtMs !== null) {
      value = formatDuration(Math.max(0, now - entry.startedAtMs));
    }
    if (!value) return;
    const label = translate('Elapsed time', 'Elapsed time') + ': ' + value;
    for (const node of nodes) {
      if (node.textContent !== value) node.textContent = value;
      if (node.getAttribute('aria-label') !== label) node.setAttribute('aria-label', label);
      if (node.title !== label) node.title = label;
    }
  }

  function pruneEntries() {
    for (const [key, entry] of [...state.entries]) {
      if (!entry || !entry.node || !entry.node.isConnected) state.entries.delete(key);
    }
  }

  function ensureTimer() {
    if (!hasDom) return;
    let anyTicking = false;
    const now = Date.now();
    if (stripTicking()) {
      anyTicking = true;
      updateStripElapsed(now);
    }
    for (const [key, entry] of [...state.entries]) {
      if (!entry || !entry.node || !entry.node.isConnected) {
        state.entries.delete(key);
        continue;
      }
      if (entry.ticking && entry.startedAtMs !== null) {
        anyTicking = true;
        updateElapsedElements(entry, now);
      }
    }
    if (anyTicking && !state.timer) {
      state.timer = setInterval(() => {
        let stillTicking = false;
        const current = Date.now();
        if (stripTicking()) {
          stillTicking = true;
          updateStripElapsed(current);
        }
        for (const [key, entry] of [...state.entries]) {
          if (!entry || !entry.node || !entry.node.isConnected) {
            state.entries.delete(key);
            continue;
          }
          if (entry.ticking && entry.startedAtMs !== null) {
            stillTicking = true;
            updateElapsedElements(entry, current);
          }
        }
        if (!stillTicking) {
          clearInterval(state.timer);
          state.timer = null;
        }
      }, 1000);
    } else if (!anyTicking && state.timer) {
      clearInterval(state.timer);
      state.timer = null;
    }
  }

  function withPreservedScroll(node, mutate) {
    if (!hasDom || !node || !node.isConnected) {
      mutate();
      return;
    }
    let scroller = null;
    try {
      // The inspector lives outside #log, so never borrow the chat scroller.
      scroller = node.closest('#log');
    } catch {
      scroller = null;
    }
    if (!scroller) {
      mutate();
      return;
    }
    const wasBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
    mutate();
    if (wasBottom) scroller.scrollTop = scroller.scrollHeight;
  }

  function paintEntry(entry, options = {}) {
    if (!hasDom || !entry || !entry.node) return;
    const now = numberOf(options.now) ?? Date.now();
    const derived = buildChatTrace({
      record: entry.record,
      chainRows: entry.chainRows,
      records: entry.records,
      focusId: entry.id,
      now,
      loadError: entry.loadError,
    });
    entry.ticking = derived.ticking;
    entry.startedAtMs = derived.startedAtMs;
    entry.elapsedText = derived.elapsed || '';
    const sig = JSON.stringify([
      derived.status,
      derived.active,
      derived.statusLabel,
      derived.focusId,
      derived.ticking ? 'tick' : derived.elapsedMs,
      derived.sessions,
      derived.agents,
      derived.edges,
      derived.steps,
      derived.errors,
      derived.loadError,
      derived.planStatus,
      derived.planStatusLabel,
      derived.planReason,
      translate('Execution', 'Execution'),
      translate('Show {n} earlier steps', 'Show {n} earlier steps'),
    ]);
    if (sig === entry.sig) {
      updateElapsedElements(entry, now);
      ensureTimer();
      return;
    }
    const openDetails = new Map();
    entry.node.querySelectorAll('details[data-chat-trace-details]').forEach((details) => {
      openDetails.set(details.dataset.chatTraceDetails, details.open);
    });
    const wasPainted = entry.painted === true;
    entry.painted = true;
    entry.sig = sig;
    const fragment = document.createDocumentFragment();
    buildPanel(entry, derived, fragment);
    const apply = () => {
      entry.node.replaceChildren(fragment);
      entry.node.setAttribute('aria-label', translate('Run trace', 'Run trace'));
      entry.node.dataset.status = derived.status || '';
      entry.node.dataset.chatTraceActive = derived.active ? 'true' : 'false';
      entry.node.querySelectorAll('details[data-chat-trace-details]').forEach((details) => {
        const key = details.dataset.chatTraceDetails;
        if (openDetails.has(key)) details.open = openDetails.get(key);
      });
      updateElapsedElements(entry, Date.now());
    };
    if (wasPainted && options.adjustScroll !== false) withPreservedScroll(entry.node, apply);
    else apply();
    ensureTimer();
  }

  function fetchMissing(entry, missing) {
    const fetcher = typeof traceLoaderFetchMissing === 'function' ? traceLoaderFetchMissing : null;
    if (!fetcher || !missing.length) return;
    const ids = missing
      .map((row) => detailOf(row.id))
      .filter(Boolean)
      .sort();
    if (!ids.length) return;
    const key = String(entry.workspace || '') + '\u0000' + ids.join(',');
    if (state.pending.has(key)) return;
    const promise = Promise.resolve()
      .then(() => fetcher(entry.workspace, missing))
      .then((result) => {
        state.pending.delete(key);
        const fetched = result && result.records instanceof Map ? result.records : new Map();
        const failure = result && result.failed;
        const message = failure
          ? detailOf(failure.error && failure.error.message) ||
            translate('Could not load trace.', 'Could not load trace.')
          : '';
        for (const item of [...state.entries.values()]) {
          if (!item || !item.node || !item.node.isConnected) continue;
          if (item.workspace !== entry.workspace) continue;
          let changed = false;
          const hadError = !!item.loadError;
          for (const [id, rec] of fetched) {
            if (!rec) continue;
            const sid = String(id);
            if (!item.chainRows.some((row) => detailOf(row.id) === sid)) continue;
            if (sid === item.id && item.record) continue;
            if (item.records.get(sid) !== rec) changed = true;
            item.records.set(sid, rec);
          }
          if (failure) item.loadError = message;
          else if (changed || item.loadError) item.loadError = '';
          if (changed || failure || hadError) paintEntry(item, { adjustScroll: true });
        }
      })
      .catch((error) => {
        state.pending.delete(key);
        const message =
          detailOf(error && error.message) ||
          translate('Could not load trace.', 'Could not load trace.');
        for (const item of [...state.entries.values()]) {
          if (!item || !item.node || !item.node.isConnected) continue;
          if (item.workspace !== entry.workspace) continue;
          item.loadError = message;
          paintEntry(item, { adjustScroll: true });
        }
      });
    state.pending.set(key, promise);
  }

  function refreshEntry(entry) {
    if (!hasDom || !entry || !entry.node || !entry.node.isConnected) return;
    const workspace = workspaceOf(entry.record) || entry.workspace;
    entry.workspace = workspace;
    const rows = rowsFromPage();
    const previous = new Map(entry.records || []);
    let chainRows = [];
    let records = new Map();
    let missing = [];
    const planner = typeof traceLoaderPlan === 'function' ? traceLoaderPlan : null;
    if (planner) {
      const cachePut = typeof traceLoaderCachePut === 'function' ? traceLoaderCachePut : null;
      const selectedRow = rows.find((row) => row && detailOf(row.id) === entry.id) || entry.record;
      if (cachePut && selectedRow) {
        try {
          cachePut(workspace, selectedRow, entry.record);
        } catch {
          // Cache failures must never hide the inline trace.
        }
      }
      let plan = null;
      try {
        plan = planner({ workspace, rows, focusId: entry.id });
      } catch {
        plan = null;
      }
      if (plan) {
        chainRows = Array.isArray(plan.chainRows) ? plan.chainRows.filter(Boolean) : [];
        if (plan.records instanceof Map) {
          for (const [id, rec] of plan.records) {
            if (rec) records.set(String(id), rec);
          }
        }
        missing = Array.isArray(plan.missing)
          ? plan.missing.filter((row) => row && detailOf(row.id) !== entry.id)
          : [];
        if (plan.ready && entry.loadError && !missing.length) entry.loadError = '';
      }
    }
    if (!chainRows.length) chainRows = chainRowsFor(entry.record, rows);
    for (const [id, rec] of previous) {
      if (rec && !records.has(id)) records.set(id, rec);
    }
    if (entry.record && entry.id) records.set(entry.id, entry.record);
    entry.chainRows = chainRows;
    entry.records = records;
    paintEntry(entry, { adjustScroll: entry.painted === true });
    if (missing.length) fetchMissing(entry, missing);
  }

  function chatTraceMount(record, parent, options = {}) {
    if (!hasDom || !record || !parent) return null;
    pruneEntries();
    const workspace = workspaceOf(record);
    const id = detailOf(record.id);
    const key = entryKey(workspace, id);
    const section = el('section', 'chatTrace', '', parent);
    section.dataset.chatTrace = id;
    section.setAttribute('aria-label', translate('Run trace', 'Run trace'));
    const entry = {
      key,
      node: section,
      workspace,
      id,
      record,
      chainRows: [],
      records: new Map(),
      sig: '',
      painted: false,
      ticking: false,
      startedAtMs: null,
      elapsedText: '',
      loadError: '',
    };
    if (options.records) {
      for (const [rid, rec] of recordMapOf(options.records)) entry.records.set(rid, rec);
    }
    if (options.loadError) entry.loadError = detailOf(options.loadError);
    state.entries.set(key, entry);
    refreshEntry(entry);
    return section;
  }

  function chatTraceSync(record) {
    if (!hasDom || !record) return;
    pruneEntries();
    const workspace = workspaceOf(record);
    const id = detailOf(record.id);
    const entry = state.entries.get(entryKey(workspace, id));
    if (!entry || !entry.node || !entry.node.isConnected) return;
    entry.record = record;
    refreshEntry(entry);
  }

  function stripAgents(agents) {
    const list = (Array.isArray(agents) ? agents : []).filter(
      (agent) => agent && typeof agent === 'object',
    );
    const human = list.filter((agent) => !agent.system);
    return human.length ? human : list;
  }

  function ensureStripNode() {
    const stage = document.getElementById('stage');
    if (!stage) return null;
    const nodes = [...document.querySelectorAll('[data-chat-trace-strip]')];
    let node = nodes[0] || null;
    for (const extra of nodes.slice(1)) extra.remove();
    if (!node) {
      node = el('div', 'chatTraceStrip', '');
      node.dataset.chatTraceStrip = '';
      node.hidden = true;
      node.setAttribute('role', 'group');
      node.setAttribute('aria-label', translate('Execution', 'Execution'));
    }
    const logNode = document.getElementById('log');
    const anchor = logNode && logNode.parentNode === stage ? logNode : null;
    if (node.parentNode !== stage || (anchor && node.nextSibling !== anchor)) {
      stage.insertBefore(node, anchor || stage.firstChild);
    }
    stripState.node = node;
    return node;
  }

  function hideLiveStrip() {
    if (!hasDom) return;
    const nodes = [...document.querySelectorAll('[data-chat-trace-strip]')];
    const node = nodes[0] || stripState.node;
    for (const extra of nodes.slice(1)) extra.remove();
    if (!node) return;
    node.hidden = true;
    node.dataset.status = '';
    node.dataset.chatTraceActive = 'false';
    if (node.childNodes.length) node.replaceChildren();
    stripState.node = node;
    stripState.sig = '';
    stripState.ticking = false;
    stripState.startedAtMs = null;
    stripState.elapsedText = '';
  }

  function stripTicking() {
    return (
      hasDom &&
      !!stripState.node &&
      stripState.node.isConnected &&
      !stripState.node.hidden &&
      stripState.ticking &&
      stripState.startedAtMs !== null
    );
  }

  function updateStripElapsed(now) {
    if (!hasDom || !stripState.node || !stripState.node.isConnected) return;
    const node = stripState.node.querySelector('[data-chat-trace-strip-elapsed]');
    if (!node) return;
    let value = stripState.elapsedText || '';
    if (stripState.ticking && stripState.startedAtMs !== null) {
      value = formatDuration(Math.max(0, now - stripState.startedAtMs));
    }
    if (!value) return;
    if (node.textContent !== value) node.textContent = value;
    const label = translate('Elapsed time', 'Elapsed time') + ': ' + value;
    if (node.title !== label) node.title = label;
    if (node.getAttribute('aria-label') !== label) node.setAttribute('aria-label', label);
  }

  function buildStripContent(node, derived, agents) {
    const inner = el('div', 'chatTraceStripInner', '');
    const flow = el('div', 'chatTraceStripFlow', '', inner);
    flow.setAttribute('role', 'list');
    agents.forEach((agent, index) => {
      if (index > 0) {
        const arrow = el('span', 'chatTraceStripArrow', '→', flow);
        arrow.setAttribute('aria-hidden', 'true');
      }
      const state = agent.state || 'waiting';
      const chip = el('span', 'chatTraceStripAgent', '', flow);
      chip.dataset.state = state;
      chip.setAttribute('role', 'listitem');
      const dot = el('i', 'chatTraceStripDot', '', chip);
      dot.setAttribute('aria-hidden', 'true');
      const name = el('span', 'chatTraceStripName', agent.name || '?', chip);
      name.title = agent.name || '';
      el('span', 'chatTraceStripState', text(agent.stateLabel) || stateLabelFor(state), chip);
    });
    if (derived.elapsed) {
      const elapsed = el('span', 'chatTraceStripElapsed', derived.elapsed, inner);
      elapsed.dataset.chatTraceStripElapsed = 'true';
    }
    node.replaceChildren(inner);
  }

  // Keep one compact progress strip directly above the scrollable log while
  // the selected run is active (queued or running). It reuses derived.agents
  // so names, states and elapsed time match the detailed topology below.
  function chatTraceStripSync(record) {
    if (!hasDom) return;
    if (!record || typeof record !== 'object') {
      hideLiveStrip();
      return;
    }
    const now = Date.now();
    const derived = buildChatTrace({ record, rows: rowsFromPage(), now });
    if (!derived.active) {
      hideLiveStrip();
      return;
    }
    const agents = stripAgents(derived.agents);
    if (!agents.length) {
      hideLiveStrip();
      return;
    }
    const node = ensureStripNode();
    if (!node) return;
    node.hidden = false;
    node.dataset.status = derived.status || '';
    node.dataset.chatTraceActive = 'true';
    node.setAttribute('aria-label', translate('Execution', 'Execution'));
    const sig = JSON.stringify([
      derived.status,
      derived.elapsed ? 1 : 0,
      agents.map((agent) => [
        agent.id,
        agent.name,
        agent.state,
        agent.stateLabel,
        agent.system === true,
      ]),
    ]);
    stripState.ticking = derived.ticking;
    stripState.startedAtMs = derived.startedAtMs;
    stripState.elapsedText = derived.elapsed || '';
    if (sig !== stripState.sig || !node.firstChild) {
      stripState.sig = sig;
      buildStripContent(node, derived, agents);
    }
    updateStripElapsed(now);
    ensureTimer();
  }

  if (typeof globalThis !== 'undefined') {
    globalThis.buildChatTrace = buildChatTrace;
    globalThis.chatTraceMount = chatTraceMount;
    globalThis.chatTraceSync = chatTraceSync;
    globalThis.chatTraceStripSync = chatTraceStripSync;
    globalThis.chatTraceFormatDuration = formatDuration;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      buildChatTrace,
      chatTraceFormatDuration: formatDuration,
      chatTracePreview: previewText,
      chatTraceSelectRows: chainRowsFor,
      chatTraceMount,
      chatTraceSync,
      chatTraceStripSync,
    };
  }
})();
