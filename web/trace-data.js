// Build a lane-based trace from one run record and its monitor summary.
// Every step follows the persisted event order; clock fields are never sorted.
(function () {
  const SYSTEM_LANE = 'navo';
  const SYSTEM_NAME = 'Navo';
  const TITLES = {
    start: 'Task started',
    queued: 'Queued',
    working: 'Working',
    completedTurn: 'Turn completed',
    message: 'Message',
    relay: 'Relay',
    verification: 'Verification',
    baseline: 'Test baseline',
    completed: 'Completed',
    failed: 'Failed',
    cancelled: 'Cancelled',
    waiting: 'Waiting',
    stopped: 'Stopped',
  };

  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function detailOf(value) {
    return text(value).trim();
  }

  function numberOf(value) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
  }

  // Optional translation hook supplied by the UI. Node tests and English runs
  // have no global t(), so every label falls back to its existing English text.
  function translate(key, fallback) {
    const english = fallback === undefined ? key : fallback;
    if (typeof t !== 'function') return english;
    const value = t(key);
    return typeof value === 'string' && value && value !== key ? value : english;
  }

  function formatLabel(key, values, fallback) {
    const template = translate(key, fallback);
    return template.replace(/\{(\w+)\}/g, (match, name) =>
      Object.hasOwn(values, name) ? String(values[name]) : match,
    );
  }

  // Localize step titles at build time so inline chat traces, which render
  // titles directly, and the full trace view show the same current language.
  function stepTitle(key) {
    return translate(key, key);
  }

  // Delivery phases reuse the labels already translated for the review views.
  const PHASE_LABELS = {
    snapshot: 'Checking original tests',
    tested: 'Test finished',
    replay: 'Replaying original tests',
    replayed: 'Original tests checked',
    repair: 'Repair',
    review: 'Review',
  };

  function phaseLabel(phase) {
    if (!phase) return '';
    const key = PHASE_LABELS[phase];
    return key ? translate(key, phase) : phase;
  }

  function fallbackName(id) {
    if (id === 'claude') return 'Claude Code';
    if (id === 'codex') return 'Codex';
    if (id === 'api') return translate('Custom API', 'Custom API');
    if (id === SYSTEM_LANE) return SYSTEM_NAME;
    return id;
  }

  function profileRuntimeId(profile) {
    if (!profile || typeof profile !== 'object') return '';
    const engine = text(profile.engine).trim();
    const id = text(profile.id).trim();
    if (engine === 'api') return id || engine;
    return engine || id;
  }

  function turnKey(turn, lane) {
    return (turn === null ? '' : String(turn)) + '|' + lane;
  }

  function makeStep(lane, kind, title, detail, extra = {}) {
    return {
      lane,
      kind,
      title: stepTitle(title),
      detail: detailOf(detail),
      durationMs: numberOf(extra.durationMs),
      turn: numberOf(extra.turn),
      live: extra.live === true,
      failed: extra.failed === true,
      target: text(extra.target).trim() || null,
    };
  }

  function verificationDetail(event, report) {
    const lines = [];
    const attempt = numberOf(event.attempt);
    const phase = detailOf(event.phase);
    const heading = [];
    if (attempt !== null) heading.push(formatLabel('Attempt {n}', { n: attempt }));
    if (phase) heading.push(phaseLabel(phase));
    if (heading.length) lines.push(heading.join(' · '));
    if (!report) return lines.join('\n');

    const original =
      report.original && typeof report.original === 'object' ? report.original : null;
    const scope =
      original && original.replay === true
        ? translate('Original tests')
        : translate('Current tests');
    const facts = [report.passed === true ? translate('Passed') : translate('Failed')];
    const tests = numberOf(report.tests);
    if (tests !== null) {
      facts.push(formatLabel(tests === 1 ? '{n} test' : '{n} tests', { n: tests }));
    }
    const exit = numberOf(report.exit_code);
    const exitCode = exit === null ? 'n/a' : String(exit);
    facts.push(formatLabel('exit {code}', { code: exitCode }));
    const duration = numberOf(report.duration_ms);
    if (duration !== null) facts.push(duration + ' ms');
    lines.push(scope + ': ' + facts.join(' · '));

    if (original) {
      const fields = [];
      const files = numberOf(original.files);
      const changed = numberOf(original.changed);
      const removed = numberOf(original.removed);
      if (files !== null) fields.push(formatLabel('{n} files', { n: files }));
      if (changed !== null) fields.push(formatLabel('{n} changed', { n: changed }));
      if (removed !== null) fields.push(formatLabel('{n} removed', { n: removed }));
      if (original.replay === true) fields.push(translate('replayed'));
      if (fields.length) {
        lines.push(translate('Original test files') + ': ' + fields.join(' · '));
      }
    }

    const command = detailOf(report.command);
    if (command) lines.push(command);
    const problem = detailOf(report.problem);
    if (problem) lines.push(problem);
    return lines.join('\n');
  }

  function buildRunTrace(record, summary = {}) {
    const run = record && typeof record === 'object' ? record : {};
    const row = summary && typeof summary === 'object' ? summary : {};
    const lanes = [];
    const laneById = new Map();
    const names = new Map();
    const aliases = new Map();
    const engineOwners = new Map();
    const assigned = [];
    const assignedSet = new Set();

    function addLane(rawId, rawName, isAssigned = false) {
      const id = text(rawId).trim();
      if (!id) return '';
      let lane = laneById.get(id);
      if (!lane) {
        lane = { id, name: detailOf(rawName) || fallbackName(id) };
        laneById.set(id, lane);
        lanes.push(lane);
      }
      if (isAssigned && !assignedSet.has(id)) {
        assignedSet.add(id);
        assigned.push(id);
      }
      return id;
    }

    function registerProfile(profile, isAssigned) {
      const runtime = profileRuntimeId(profile);
      if (!runtime) return '';
      const name = detailOf(profile.name);
      const profileId = text(profile.id).trim();
      const engine = text(profile.engine).trim();
      if (profileId && profileId !== runtime) aliases.set(profileId, runtime);
      if (engine) {
        if (!engineOwners.has(engine)) engineOwners.set(engine, []);
        engineOwners.get(engine).push({ id: runtime, name });
      }
      if (name && runtime !== SYSTEM_LANE) names.set(runtime, name);
      if (name && profileId && profileId !== runtime && runtime !== SYSTEM_LANE) {
        names.set(profileId, name);
      }
      const laneId = runtime === SYSTEM_LANE ? SYSTEM_LANE : runtime;
      return addLane(laneId, name, isAssigned);
    }

    // System steps always live on a stable Navo lane.
    addLane(SYSTEM_LANE, SYSTEM_NAME);

    const assignment = run.assignment && typeof run.assignment === 'object' ? run.assignment : null;
    if (assignment) {
      if (assignment.lead) registerProfile(assignment.lead, true);
      if (assignment.reviewer) registerProfile(assignment.reviewer, true);
    } else {
      const leadId =
        text(run.lead_agent).trim() ||
        text(run.lead_engine).trim() ||
        text(row.lead_engine).trim() ||
        text(row.lead_id).trim();
      const leadName = detailOf(run.lead_name) || detailOf(row.lead_name);
      if (leadId && leadId !== SYSTEM_LANE) {
        addLane(leadId, leadName || fallbackName(leadId), true);
        if (leadName) names.set(leadId, leadName);
      }
      const reviewerId = text(run.reviewer_id).trim() || text(row.reviewer_id).trim();
      const reviewerName = detailOf(run.reviewer_name) || detailOf(row.reviewer_name);
      if (reviewerId && reviewerId !== SYSTEM_LANE) {
        addLane(reviewerId, reviewerName || fallbackName(reviewerId), true);
        if (reviewerName) names.set(reviewerId, reviewerName);
      }
    }

    function resolveAgent(rawAgent) {
      const key = text(rawAgent).trim();
      if (!key) return '';
      if (key === SYSTEM_LANE) return SYSTEM_LANE;
      if (aliases.has(key)) return aliases.get(key);
      if (laneById.has(key)) return key;
      const owners = engineOwners.get(key);
      if (owners && owners.length === 1) {
        const owner = owners[0];
        if (owner.id && owner.id !== SYSTEM_LANE) return owner.id;
      }
      return key;
    }

    function agentLane(rawAgent) {
      const id = resolveAgent(rawAgent);
      if (!id) return '';
      if (!laneById.has(id)) {
        const explicit = names.get(id);
        addLane(id, explicit || fallbackName(id));
      }
      return id;
    }

    const summaryAgents = [
      ...(Array.isArray(run.agents) ? run.agents : []),
      ...(Array.isArray(row.agents) ? row.agents : []),
    ];
    for (const rawAgent of summaryAgents) agentLane(rawAgent);

    const taskText = detailOf(run.task) || detailOf(row.task);
    let status = text(run.status).trim() || text(row.status).trim();
    const events = Array.isArray(run.events) ? run.events : [];
    const steps = [];
    const turnStates = new Map();
    const metaByStep = new Map();
    let started = false;
    let sawProgress = false;
    let lastTerminal = null;

    function getTurnState(turn, lane) {
      const key = turnKey(turn, lane);
      return { key, state: turnStates.get(key) };
    }

    for (const rawEvent of events) {
      if (!rawEvent || typeof rawEvent !== 'object') continue;
      const type = text(rawEvent.type).trim();
      if (type === 'turn_started') {
        const lane = agentLane(rawEvent.agent);
        if (!lane) continue;
        sawProgress = true;
        const turn = numberOf(rawEvent.turn);
        const { key, state } = getTurnState(turn, lane);
        if (!state) {
          const step = makeStep(lane, 'turn', TITLES.working, '', { turn });
          steps.push(step);
          const next = { step, finished: false };
          turnStates.set(key, next);
          metaByStep.set(step, next);
        }
      } else if (type === 'turn_finished') {
        const lane = agentLane(rawEvent.agent);
        if (!lane) continue;
        sawProgress = true;
        const turn = numberOf(rawEvent.turn);
        const { key, state } = getTurnState(turn, lane);
        const detail = detailOf(rawEvent.raw_output) || detailOf(rawEvent.final_text);
        const title = rawEvent.wait === true ? TITLES.waiting : TITLES.completedTurn;
        const durationMs = numberOf(rawEvent.duration_ms);
        if (!state) {
          const step = makeStep(lane, 'turn', title, detail, { durationMs, turn });
          steps.push(step);
          const next = { step, finished: true };
          turnStates.set(key, next);
          metaByStep.set(step, next);
        } else {
          state.step.title = stepTitle(title);
          state.step.detail = detail;
          state.step.durationMs = durationMs;
          state.step.live = false;
          state.step.failed = false;
          state.finished = true;
        }
      } else if (type === 'message') {
        const message =
          rawEvent.message && typeof rawEvent.message === 'object' ? rawEvent.message : null;
        if (!message) continue;
        const lane = agentLane(message.from);
        if (!lane) continue;
        sawProgress = true;
        const recipient = text(message.to).trim();
        const target = recipient ? agentLane(recipient) : '';
        const title = rawEvent.auto ? TITLES.relay : TITLES.message;
        steps.push(makeStep(lane, 'message', title, message.text, { target }));
      } else if (type === 'test_baseline') {
        sawProgress = true;
        const fields = [];
        const files = numberOf(rawEvent.files);
        if (files !== null) {
          fields.push(
            formatLabel(files === 1 ? '{n} original test file' : '{n} original test files', {
              n: files,
            }),
          );
        }
        const digest = detailOf(rawEvent.digest);
        if (digest) fields.push('SHA-256 ' + digest);
        steps.push(makeStep(SYSTEM_LANE, 'check', TITLES.baseline, fields.join(' · ')));
      } else if (type === 'delivery') {
        sawProgress = true;
        const report =
          rawEvent.report && typeof rawEvent.report === 'object' ? rawEvent.report : null;
        const detail = verificationDetail(rawEvent, report);
        steps.push(
          makeStep(SYSTEM_LANE, 'check', TITLES.verification, detail, {
            durationMs: report ? report.duration_ms : null,
            failed: report ? report.passed === false : false,
          }),
        );
      } else if (type === 'run_started') {
        if (started) continue;
        started = true;
        steps.push(makeStep(SYSTEM_LANE, 'start', TITLES.start, taskText));
      } else if (type === 'finished' || type === 'failed') {
        sawProgress = true;
        lastTerminal = { type, event: rawEvent, index: steps.length };
      }
    }

    if (!status && lastTerminal) {
      status = lastTerminal.type === 'finished' ? 'completed' : 'failed';
    }
    const isTerminalStatus =
      status === 'completed' || status === 'failed' || status === 'cancelled';
    const eventStatus =
      lastTerminal && lastTerminal.type === 'finished' ? 'completed' : lastTerminal ? 'failed' : '';
    const outputDetail = detailOf(run.output) || detailOf(row.output);
    const errorDetail = detailOf(run.error) || detailOf(row.error);
    let finalStep = null;
    let terminalIndex = lastTerminal ? Math.min(lastTerminal.index, steps.length) : steps.length;

    if (lastTerminal) {
      const useEvent = !status || !isTerminalStatus || status === eventStatus;
      if (useEvent && lastTerminal.type === 'finished') {
        finalStep = makeStep(
          SYSTEM_LANE,
          'end',
          TITLES.completed,
          detailOf(lastTerminal.event.output) || outputDetail,
        );
      } else if (useEvent) {
        finalStep = makeStep(
          SYSTEM_LANE,
          'error',
          TITLES.failed,
          detailOf(lastTerminal.event.error) || errorDetail,
          { failed: true },
        );
      }
    }
    if (!finalStep && isTerminalStatus) {
      if (!lastTerminal) terminalIndex = steps.length;
      if (status === 'completed') {
        finalStep = makeStep(SYSTEM_LANE, 'end', TITLES.completed, outputDetail);
      } else if (status === 'failed') {
        finalStep = makeStep(SYSTEM_LANE, 'error', TITLES.failed, errorDetail, {
          failed: true,
        });
      } else if (status === 'cancelled') {
        finalStep = makeStep(SYSTEM_LANE, 'end', TITLES.cancelled, errorDetail);
      }
    }

    // The terminal state is authoritative for every unfinished agent turn.
    const ended = finalStep !== null;
    const stoppedFailed = finalStep ? finalStep.failed === true : false;
    for (const state of turnStates.values()) {
      if (state.finished) continue;
      if (ended) {
        state.step.title = stepTitle(TITLES.stopped);
        state.step.failed = stoppedFailed;
        state.step.live = false;
      } else {
        state.step.title = stepTitle(TITLES.working);
        state.step.failed = false;
      }
    }

    // Attach the live stream only to the last unfinished turn while it can run.
    const activeTurn = ended
      ? null
      : steps.findLast((step) => {
          const state = metaByStep.get(step);
          return state && !state.finished;
        });
    if (activeTurn) {
      const liveAllowed = status !== 'queued';
      activeTurn.live = liveAllowed;
      if (liveAllowed) {
        const liveText = detailOf(run.live);
        if (liveText) activeTurn.detail = liveText;
      }
    }

    const hasActivity = sawProgress || Boolean(lastTerminal) || Boolean(detailOf(run.live));
    const needsStart =
      !started &&
      (hasActivity || status === 'running' || status === 'completed' || status === 'failed');
    if (needsStart) {
      steps.unshift(makeStep(SYSTEM_LANE, 'start', TITLES.start, taskText));
      terminalIndex += 1;
      if (terminalIndex > steps.length) terminalIndex = steps.length;
    }

    if (finalStep) {
      steps.splice(Math.min(terminalIndex, steps.length), 0, finalStep);
    }

    // A queued run has no agent turns yet, so assigned lanes wait for a slot.
    if (status === 'queued') {
      const queueSteps = [makeStep(SYSTEM_LANE, 'queue', TITLES.queued, '')];
      for (const laneId of assigned) {
        if (laneId === SYSTEM_LANE) continue;
        if (steps.some((step) => step.lane === laneId && step.kind === 'turn')) continue;
        queueSteps.push(makeStep(laneId, 'queue', TITLES.waiting, ''));
      }
      steps.unshift(...queueSteps);
    }

    return {
      lanes: lanes.map((lane) => ({ id: lane.id, name: lane.name })),
      steps,
      status: status || '',
    };
  }

  // Classic browser scripts expose only the global builder; Node tests require it.
  if (typeof globalThis !== 'undefined') globalThis.buildRunTrace = buildRunTrace;
  if (typeof module !== 'undefined' && module.exports) module.exports = { buildRunTrace };
})();
