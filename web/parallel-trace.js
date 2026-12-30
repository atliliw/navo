// Parallel (fork/join) runs: derive a plan -> workers -> ordered merges ->
// conflict resolution -> synthesis model from persisted Parallel and Turn
// events, then render the same chart inline in chat and in the Activity
// execution trace. Read-only records that only emit plan/worker/synthesis
// remain supported. All timings come from event at_ms values and the current
// clock for still-running work; nothing is invented.
(function () {
  // Phase order drives the visual sequence after the initial fan-out.
  // Repair lanes run after verification fails and follow synthesis.
  const PHASES = ['plan', 'worker', 'merge', 'conflict', 'synthesis', 'repair'];
  const SIDES = ['queued', 'running', 'completed', 'failed'];
  // Structured repair choice reasons map to readable labels while unknown
  // human-readable reasons stay verbatim.
  const REPAIR_REASON_KEYS = {
    unique_owner: 'Unique file owner',
    unique: 'Unique file owner',
    owner: 'Unique file owner',
    single_owner: 'Unique file owner',
    one_owner: 'Unique file owner',
    cross_module: 'Cross-module change',
    crossmodule: 'Cross-module change',
    ownership_unknown: 'Ownership unclear',
    unknown_ownership: 'Ownership unclear',
    ambiguous: 'Ownership unclear',
    lead_fallback: 'Lead fallback',
    lead: 'Lead fallback',
    main: 'Lead fallback',
    main_agent: 'Lead fallback',
    fallback: 'Lead fallback',
  };
  const TERMINAL = new Set(['completed', 'failed', 'cancelled']);
  const STATUS_KEYS = {
    queued: 'Queued',
    running: 'Running',
    completed: 'Completed',
    failed: 'Failed',
    cancelled: 'Stopped',
  };
  const SVG_NS = 'http://www.w3.org/2000/svg';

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
    if (value == null || value === '') return null;
    const number = Number(value);
    return Number.isFinite(number) ? number : null;
  }

  // Optional translation hook supplied by the UI. Node tests and English runs
  // without t() fall back to the English literal passed to translate().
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

  function statusLabelFor(status) {
    if (status === 'queued') return typeof t === 'function' ? t('Queued') || 'Queued' : 'Queued';
    if (status === 'running')
      return typeof t === 'function' ? t('Running') || 'Running' : 'Running';
    if (status === 'completed')
      return typeof t === 'function' ? t('Completed') || 'Completed' : 'Completed';
    if (status === 'failed') return typeof t === 'function' ? t('Failed') || 'Failed' : 'Failed';
    if (status === 'cancelled')
      return typeof t === 'function' ? t('Stopped') || 'Stopped' : 'Stopped';
    return detailOf(status);
  }

  function stateLabelFor(state) {
    if (state === 'queued') return typeof t === 'function' ? t('Queued') || 'Queued' : 'Queued';
    if (state === 'running') return typeof t === 'function' ? t('Running') || 'Running' : 'Running';
    if (state === 'completed')
      return typeof t === 'function' ? t('Completed') || 'Completed' : 'Completed';
    if (state === 'failed') return typeof t === 'function' ? t('Failed') || 'Failed' : 'Failed';
    if (state === 'cancelled')
      return typeof t === 'function' ? t('Stopped') || 'Stopped' : 'Stopped';
    return typeof t === 'function' ? t('Queued') || 'Queued' : 'Queued';
  }

  function phaseLabelFor(phase) {
    if (phase === 'plan') return typeof t === 'function' ? t('Plan') || 'Plan' : 'Plan';
    if (phase === 'worker') return typeof t === 'function' ? t('Worker') || 'Worker' : 'Worker';
    if (phase === 'merge') return typeof t === 'function' ? t('Merge') || 'Merge' : 'Merge';
    if (phase === 'conflict')
      return typeof t === 'function' ? t('Conflict') || 'Conflict' : 'Conflict';
    if (phase === 'explore') return typeof t === 'function' ? t('Explore') || 'Explore' : 'Explore';
    if (phase === 'repair') return typeof t === 'function' ? t('Repair') || 'Repair' : 'Repair';
    if (phase === 'synthesis')
      return typeof t === 'function' ? t('Synthesis') || 'Synthesis' : 'Synthesis';
    return detailOf(phase);
  }

  function repairReasonLabel(value) {
    const raw = detailOf(value);
    if (!raw) return '';
    const key = lower(raw)
      .replace(/[^a-z0-9]+/g, '_')
      .replace(/^_+|_+$/g, '');
    const label = REPAIR_REASON_KEYS[key];
    if (!label) return raw;
    return translate(label, label);
  }

  function repairRoundOf(raw) {
    for (const key of [
      'round',
      'attempt',
      'repair_round',
      'repairRound',
      'iteration',
      'repair_index',
      'index',
    ]) {
      const number = numberOf(raw[key]);
      if (number !== null && number >= 1) return Math.trunc(number);
    }
    const task = detailOf(raw.task);
    const match = /\b(?:round|attempt)\s*#?\s*(\d+)\b/i.exec(task);
    if (match) {
      const number = Number(match[1]);
      if (Number.isFinite(number) && number >= 1) return number;
    }
    return null;
  }

  function repairReasonOf(raw) {
    for (const key of [
      'reason',
      'choice_reason',
      'selection_reason',
      'repair_reason',
      'ownership_reason',
      'ownership',
      'owner_reason',
      'choice',
      'why',
    ]) {
      const value = detailOf(raw[key]);
      if (value) return value;
    }
    return '';
  }

  function repairFailureOf(raw) {
    for (const key of [
      'failure',
      'failure_text',
      'failure_summary',
      'failure_reason',
      'failed_check',
      'problem',
      'diagnostic',
    ]) {
      const value = detailOf(raw[key]);
      if (value) return value;
    }
    return '';
  }

  function recheckMetaOf(raw) {
    for (const key of [
      'verified',
      'rechecked',
      'retest_passed',
      'verification_passed',
      'retested',
      'passed',
      'recheck',
      'retest',
      'verification',
    ]) {
      if (!Object.hasOwn(raw, key) || raw[key] === undefined || raw[key] === null) continue;
      const value = raw[key];
      if (typeof value === 'boolean') return { verified: value, verification: '' };
      if (typeof value === 'object') {
        const passed = typeof value.passed === 'boolean' ? value.passed : null;
        const summary = detailOf(
          value.summary || value.message || value.text || value.status || value.detail || '',
        );
        if (passed !== null || summary) return { verified: passed, verification: summary };
        continue;
      }
      const text = detailOf(value);
      const norm = text.toLowerCase();
      if (['passed', 'pass', 'ok', 'true', 'success', 'completed', 'green'].includes(norm))
        return { verified: true, verification: '' };
      if (['failed', 'fail', 'false', 'error', 'rejected', 'red'].includes(norm))
        return { verified: false, verification: '' };
      if (text) return { verified: null, verification: text };
    }
    return null;
  }

  function stopReasonLabel(code, budget = null) {
    const raw = detailOf(code);
    if (!raw) return '';
    try {
      if (
        raw === 'missing_usage' &&
        budget &&
        typeof budgetTransportOnlyMissing === 'function' &&
        budgetTransportOnlyMissing(budget)
      ) {
        return translate('Usage unknown', 'Usage unknown');
      }
      if (typeof stopReasonKey === 'function') {
        const key = stopReasonKey(raw, budget);
        const label = translate(key, key);
        if (label && label !== raw) return label;
      }
    } catch {
      // Older bundles may not expose stop reason helpers.
    }
    return raw;
  }

  // Parse a compact exploration progress task. Only action metadata is kept,
  // never file contents, so the rendered history stays code-free.
  function parseExploreTask(task) {
    const raw = detailOf(task);
    if (!raw) return null;
    let match = /^search\s+(\d+)$/i.exec(raw);
    if (match) {
      const count = Number(match[1]);
      return { kind: 'search', task: raw, count, hits: count };
    }
    match = /^finish\s+(\d+)$/i.exec(raw);
    if (match) return { kind: 'finish', task: raw, count: Number(match[1]) };
    match = /^open\s+(.+?)(?::(\d+)-(\d+))?$/i.exec(raw);
    if (match && detailOf(match[1])) {
      return {
        kind: 'open',
        task: raw,
        path: detailOf(match[1]),
        startLine: match[2] === undefined ? null : Number(match[2]),
        endLine: match[3] === undefined ? null : Number(match[3]),
      };
    }
    return { kind: 'action', task: raw };
  }

  function newExploreGroup(key, agent, order) {
    return {
      key,
      id: agent,
      name: '',
      phase: 'explore',
      state: 'running',
      task: '',
      turn: null,
      actions: [],
      counts: { actions: 0, searches: 0, hits: 0, opens: 0, files: 0, finish: null },
      fileSet: new Set(),
      latest: null,
      hasFinish: false,
      order,
      eventCount: 0,
      startedAtMs: null,
      endedAtMs: null,
      effectiveEndMs: null,
      elapsedMs: null,
      elapsed: '',
    };
  }

  function isParallelRecord(record) {
    if (!record || typeof record !== 'object' || !Array.isArray(record.events)) return false;
    return record.events.some(
      (event) => event && typeof event === 'object' && lower(event.type) === 'parallel',
    );
  }

  function profileNames(record) {
    const names = new Map();
    const add = (profile) => {
      if (!profile || typeof profile !== 'object') return;
      const id = detailOf(profile.id);
      const name = detailOf(profile.name);
      if (id && name) names.set(id, name);
    };
    const assignment =
      record && record.assignment && typeof record.assignment === 'object'
        ? record.assignment
        : null;
    if (assignment) {
      add(assignment.lead);
      add(assignment.reviewer);
      for (const key of ['workers', 'parallel', 'participants']) {
        if (Array.isArray(assignment[key])) assignment[key].forEach(add);
      }
    }
    const leadId = detailOf(record && record.lead_id) || detailOf(record && record.lead_agent);
    const leadName = detailOf(record && record.lead_name);
    if (leadId && leadName && !names.has(leadId)) names.set(leadId, leadName);
    return names;
  }

  // Programmatic merge/conflict task texts from the coding prompt helpers.
  const MERGE_TASK_RE = /^merge (.+?) from worker ([^\s()]+) \(([^()]+)\)$/;
  const CONFLICT_TASK_RE = /^resolve conflict in (.+?) from worker ([^\s()]+) \(([^()]+)\)$/;

  // Concise display text for known programmatic merge/conflict tasks. Returns
  // an empty string for unknown tasks so callers keep the raw task unchanged.
  function taskSummaryFor(phase, task, names) {
    if (phase !== 'merge' && phase !== 'conflict') return '';
    const pattern = phase === 'merge' ? MERGE_TASK_RE : CONFLICT_TASK_RE;
    const match = pattern.exec(detailOf(task));
    if (!match) return '';
    const file = detailOf(match[1]);
    const workerId = detailOf(match[2]);
    const label = detailOf(match[3]);
    if (!file || !workerId || !label) return '';
    const workerName = names.get(workerId) || workerId;
    return file + ' · ' + workerName + ' · ' + label;
  }

  function turnFinishes(events) {
    const map = new Map();
    for (const event of events) {
      if (!event || typeof event !== 'object' || lower(event.type) !== 'turn_finished') continue;
      const turn = numberOf(event.turn);
      if (turn === null) continue;
      const output =
        detailOf(event.raw_output) || detailOf(event.final_text) || detailOf(event.output);
      map.set(turn, { output, agent: detailOf(event.agent) });
    }
    return map;
  }

  function clampPercent(value) {
    if (!Number.isFinite(value)) return 0;
    return Math.max(0, Math.min(100, value));
  }

  function computeOverlap(workers, now) {
    const pairs = [];
    const intervals = new Map();
    for (const worker of workers) {
      if (worker.startedAtMs === null || worker.effectiveEndMs === null) continue;
      if (worker.effectiveEndMs <= worker.startedAtMs) continue;
      intervals.set(worker.key, {
        worker,
        start: worker.startedAtMs,
        end: worker.effectiveEndMs,
      });
    }
    const active = [...intervals.values()];
    for (let left = 0; left < active.length; left += 1) {
      for (let right = left + 1; right < active.length; right += 1) {
        const a = active[left];
        const b = active[right];
        const start = Math.max(a.start, b.start);
        const end = Math.min(a.end, b.end);
        if (end <= start) continue;
        const ms = end - start;
        pairs.push({
          a: a.worker.id,
          b: b.worker.id,
          aKey: a.worker.key,
          bKey: b.worker.key,
          startMs: start,
          endMs: end,
          ms,
        });
        for (const worker of [a.worker, b.worker]) {
          worker.overlapCount = (worker.overlapCount || 0) + 1;
          worker.overlapMs = Math.max(worker.overlapMs || 0, ms);
        }
      }
    }
    // Sweep execution intervals from real running starts to real ends so the
    // reported concurrency peak cannot exceed what the timestamps support.
    const edges = [];
    for (const item of active) {
      edges.push({ at: item.start, delta: 1 });
      edges.push({ at: item.end, delta: -1 });
    }
    edges.sort((left, right) => left.at - right.at || left.delta - right.delta);
    let current = 0;
    let maxConcurrent = 0;
    for (const edge of edges) {
      current += edge.delta;
      if (current > maxConcurrent) maxConcurrent = current;
    }
    let spanStart = null;
    let spanEnd = null;
    for (const item of active) {
      if (spanStart === null || item.start < spanStart) spanStart = item.start;
      if (spanEnd === null || item.end > spanEnd) spanEnd = item.end;
    }
    return {
      pairs,
      maxConcurrent,
      overlappingWorkers: workers.filter((worker) => (worker.overlapCount || 0) > 0).length,
      workerSpanMs:
        spanStart !== null && spanEnd !== null ? Math.max(0, spanEnd - spanStart) : null,
      now,
    };
  }

  function buildParallelTrace(options = {}) {
    const record = options.record && typeof options.record === 'object' ? options.record : null;
    if (!isParallelRecord(record)) return null;
    const now = numberOf(options.now) ?? Date.now();
    const events = Array.isArray(record.events) ? record.events : [];
    const finishes = turnFinishes(events);
    const names = profileNames(record);
    const assignment =
      record.assignment && typeof record.assignment === 'object' ? record.assignment : null;
    const leadFallback =
      detailOf(record.lead_id) ||
      detailOf(record.lead_agent) ||
      detailOf(assignment && assignment.lead && assignment.lead.id) ||
      detailOf(assignment && assignment.lead && assignment.lead.engine) ||
      'lead';
    const entries = [];
    const byKey = new Map();
    const explorations = [];
    const exploreByAgent = new Map();
    let earliest = null;
    let latest = null;
    let order = 0;

    for (const raw of events) {
      if (!raw || typeof raw !== 'object' || lower(raw.type) !== 'parallel') continue;
      const phase = lower(raw.phase);
      const state = lower(raw.state);
      if (phase === 'explore') {
        // Exploration progress is grouped per agent as compact actions and never
        // becomes worker/merge lanes or reads turn output snippets.
        if (!SIDES.includes(state)) continue;
        const parsed = parseExploreTask(raw.task);
        if (!parsed) continue;
        const agent = detailOf(raw.agent) || leadFallback;
        const turn = numberOf(raw.turn);
        const key = 'explore|' + agent;
        let group = exploreByAgent.get(key);
        if (!group) {
          group = newExploreGroup(key, agent, order++);
          exploreByAgent.set(key, group);
          explorations.push(group);
        }
        const at = numberOf(raw.at_ms);
        if (at !== null) {
          if (earliest === null || at < earliest) earliest = at;
          if (latest === null || at > latest) latest = at;
          if (group.startedAtMs === null || at < group.startedAtMs) group.startedAtMs = at;
          if (group.endedAtMs === null || at > group.endedAtMs) group.endedAtMs = at;
        }
        const name = detailOf(raw.name);
        if (name) {
          group.name = name;
          if (!names.has(agent)) names.set(agent, name);
        }
        const action = { ...parsed, atMs: at, turn };
        group.actions.push(action);
        group.latest = action;
        group.task = action.task;
        group.eventCount += 1;
        group.counts.actions += 1;
        if (parsed.kind === 'search') {
          group.counts.searches += 1;
          group.counts.hits += parsed.hits || 0;
        } else if (parsed.kind === 'open') {
          group.counts.opens += 1;
          group.fileSet.add(parsed.path);
          group.counts.files = group.fileSet.size;
        } else if (parsed.kind === 'finish') {
          group.counts.finish = parsed.count;
          group.hasFinish = true;
        }
        if (turn !== null && group.turn === null) group.turn = turn;
        continue;
      }
      if (!PHASES.includes(phase) || !SIDES.includes(state)) continue;
      let agent = detailOf(raw.agent);
      if (!agent) {
        if (phase === 'worker') continue;
        agent = leadFallback;
      }
      const turn = numberOf(raw.turn);
      const repairRound = phase === 'repair' ? repairRoundOf(raw) : null;
      // Merge, conflict and repair steps repeat an agent, so the phase step's
      // unique turn is part of the grouping key. Older read-only records keep
      // one entry per phase and agent because their turns stay constant.
      const key =
        phase +
        '|' +
        agent +
        '|' +
        (turn === null ? '' : String(turn)) +
        (phase === 'repair' && turn === null && repairRound !== null ? '|' + repairRound : '');
      let entry = byKey.get(key);
      if (!entry) {
        entry = {
          key,
          id: agent,
          name: '',
          phase,
          state: 'queued',
          task: '',
          taskSummary: '',
          worktree: '',
          file: '',
          files: [],
          turn: null,
          round: null,
          reason: '',
          reasonLabel: '',
          failure: '',
          verified: null,
          verification: '',
          stopReason: '',
          stage: '',
          error: '',
          queuedAtMs: null,
          startedAtMs: null,
          endedAtMs: null,
          order: order++,
          eventCount: 0,
        };
        byKey.set(key, entry);
        entries.push(entry);
      }
      entry.eventCount += 1;
      const at = numberOf(raw.at_ms);
      if (at !== null) {
        if (earliest === null || at < earliest) earliest = at;
        if (latest === null || at > latest) latest = at;
      }
      const name = detailOf(raw.name);
      if (name) entry.name = name;
      const task = detailOf(raw.task);
      if (task) entry.task = task;
      const worktree = detailOf(raw.worktree);
      if (worktree) entry.worktree = worktree;
      const fileList = Array.isArray(raw.files)
        ? raw.files.map(detailOf).filter(Boolean)
        : detailOf(raw.file)
          ? [detailOf(raw.file)]
          : [];
      if (fileList.length) entry.files = fileList;
      const rawFiles = Array.isArray(raw.files)
        ? raw.files.map(detailOf).filter(Boolean).join(', ')
        : '';
      const file = detailOf(raw.file) || rawFiles;
      if (file) entry.file = file;
      if (phase === 'repair') {
        if (repairRound !== null) entry.round = repairRound;
        const reason = repairReasonOf(raw);
        if (reason) {
          entry.reason = reason;
          entry.reasonLabel = repairReasonLabel(reason);
        }
        const failure = repairFailureOf(raw);
        if (failure) entry.failure = failure;
        const stopReason = detailOf(raw.stop_reason ?? raw.stopReason ?? '');
        if (stopReason) entry.stopReason = stopReason;
        const stage = detailOf(raw.stage ?? raw.kind ?? raw.step ?? '');
        if (stage) entry.stage = stage;
        const recheck = recheckMetaOf(raw);
        if (recheck) {
          if (recheck.verified !== null) entry.verified = recheck.verified;
          if (recheck.verification) entry.verification = recheck.verification;
        }
      }
      if (turn !== null && entry.turn === null) entry.turn = turn;
      if (detailOf(raw.error)) entry.error = detailOf(raw.error);
      if (state === 'queued') {
        if (at !== null && entry.queuedAtMs === null) entry.queuedAtMs = at;
        if (entry.state !== 'running' && !TERMINAL.has(entry.state)) entry.state = 'queued';
      } else if (state === 'running') {
        if (at !== null && entry.startedAtMs === null) entry.startedAtMs = at;
        if (!TERMINAL.has(entry.state)) entry.state = 'running';
      } else {
        if (at !== null) entry.endedAtMs = at;
        entry.state = state;
        if (state === 'failed' && detailOf(raw.error)) entry.error = detailOf(raw.error);
      }
    }

    if (!entries.length && !explorations.length) return null;

    let status = lower(record.status);
    if (!Object.hasOwn(STATUS_KEYS, status)) {
      const hasFailed = entries.some((entry) => entry.state === 'failed');
      const hasRunning =
        entries.some((entry) => entry.state === 'running') ||
        explorations.some((group) => !group.hasFinish);
      const hasQueued = entries.some((entry) => entry.state === 'queued');
      const allDone =
        entries.every((entry) => entry.state === 'completed') &&
        explorations.every((group) => group.hasFinish);
      if (hasFailed) status = 'failed';
      else if (hasRunning) status = 'running';
      else if (hasQueued) status = 'queued';
      else if (allDone) status = 'completed';
      else status = '';
    }
    const active = status === 'queued' || status === 'running';
    const recordEndMs = numberOf(record.updated_at_ms);
    const recordTask = detailOf(record.task);

    // Worker event names can supply display names when the assignment omitted them.
    for (const entry of entries) {
      if (entry.phase === 'worker' && entry.name && !names.has(entry.id)) {
        names.set(entry.id, entry.name);
      }
    }

    for (const entry of entries) {
      if (!entry.name) {
        entry.name = names.get(entry.id) || (entry.phase === 'worker' ? entry.id : leadFallback);
      }
      if (!entry.task && entry.phase === 'plan') entry.task = recordTask;
      entry.taskSummary = taskSummaryFor(entry.phase, entry.task, names);
      // Reflect a terminal session status when the persisted event stream was
      // cut short by a failure or cancellation before an entry emitted its end.
      if (status === 'cancelled') {
        if (entry.state !== 'completed' && entry.state !== 'failed') entry.state = 'cancelled';
      } else if (status === 'failed') {
        if (entry.state === 'running') entry.state = 'failed';
        else if (entry.state === 'queued') entry.state = 'cancelled';
      } else if (status === 'completed') {
        if (entry.state === 'running') entry.state = 'completed';
        else if (entry.state === 'queued') entry.state = 'cancelled';
      }
      let end = entry.endedAtMs;
      if (end === null && entry.state === 'running' && active) {
        end = Math.max(now, entry.startedAtMs ?? now);
      } else if (
        end === null &&
        !active &&
        entry.startedAtMs !== null &&
        entry.state !== 'queued'
      ) {
        const fallback =
          recordEndMs !== null && recordEndMs >= entry.startedAtMs ? recordEndMs : latest;
        if (fallback !== null && fallback >= entry.startedAtMs) end = fallback;
      }
      entry.effectiveEndMs = end;
      entry.overlapCount = 0;
      entry.overlapMs = 0;
    }

    // Exploration groups stay independent from workflow lanes so runs remain
    // readable before a plan exists and never invent worker or merge nodes.
    for (const group of explorations) {
      if (!group.name) {
        group.name = names.get(group.id) || (group.id === leadFallback ? leadFallback : group.id);
      }
      if (group.hasFinish) group.state = 'completed';
      else if (status === 'failed') group.state = 'failed';
      else if (status === 'cancelled') group.state = 'cancelled';
      else if (status === 'completed') group.state = 'completed';
      else group.state = 'running';
      let end = group.endedAtMs;
      if (active && group.state === 'running') {
        end = Math.max(now, group.startedAtMs ?? now);
      } else if (
        end === null &&
        !active &&
        group.startedAtMs !== null &&
        group.state !== 'queued'
      ) {
        const fallback =
          recordEndMs !== null && recordEndMs >= group.startedAtMs ? recordEndMs : latest;
        if (fallback !== null && fallback >= group.startedAtMs) end = fallback;
      }
      group.effectiveEndMs = end;
      group.elapsedMs =
        group.startedAtMs !== null && end !== null ? Math.max(0, end - group.startedAtMs) : null;
      group.elapsed = formatDuration(group.elapsedMs);
      group.stateLabel = stateLabelFor(group.state);
      group.phaseLabel = phaseLabelFor(group.phase);
      group.latestTask = group.latest ? group.latest.task : '';
      delete group.fileSet;
    }

    const timelineStart = earliest;
    let timelineEnd = latest;
    if (active && timelineStart !== null) {
      timelineEnd = Math.max(timelineEnd === null ? timelineStart : timelineEnd, now);
    } else if (!active) {
      // A terminal record may close an entry at updated_at_ms without a final
      // parallel event; keep the shared axis wide enough for that real stamp.
      for (const entry of entries) {
        if (entry.effectiveEndMs === null) continue;
        if (timelineEnd === null || entry.effectiveEndMs > timelineEnd) {
          timelineEnd = entry.effectiveEndMs;
        }
      }
      for (const group of explorations) {
        if (group.effectiveEndMs === null) continue;
        if (timelineEnd === null || group.effectiveEndMs > timelineEnd) {
          timelineEnd = group.effectiveEndMs;
        }
      }
    }
    const spanMs =
      timelineStart !== null && timelineEnd !== null
        ? Math.max(0, timelineEnd - timelineStart)
        : null;

    for (const entry of entries) {
      const finish = entry.turn !== null ? finishes.get(entry.turn) : null;
      if (finish && (!finish.agent || finish.agent === entry.id)) {
        entry.detail = finish.output;
      } else if (entry.turn === null && entry.phase === 'worker') {
        // Persisted history always carries turns; keep a narrow agent fallback
        // for older partial records where a worker turn number is missing.
        const matches = [...finishes.entries()].filter(
          ([, item]) => item.agent && item.agent === entry.id,
        );
        entry.detail = matches.length === 1 ? matches[0][1].output : '';
      } else {
        entry.detail = '';
      }
      const startMs = entry.startedAtMs;
      const spanStartMs = entry.startedAtMs ?? entry.queuedAtMs;
      entry.elapsedMs =
        startMs !== null && entry.effectiveEndMs !== null
          ? Math.max(0, entry.effectiveEndMs - startMs)
          : null;
      entry.elapsed = formatDuration(entry.elapsedMs);
      entry.stateLabel = stateLabelFor(entry.state);
      entry.phaseLabel = phaseLabelFor(entry.phase);
      if (
        timelineStart !== null &&
        timelineEnd !== null &&
        timelineEnd > timelineStart &&
        spanStartMs !== null
      ) {
        const span = timelineEnd - timelineStart;
        const spanEnd = entry.effectiveEndMs ?? spanStartMs;
        const left = clampPercent(((spanStartMs - timelineStart) / span) * 100);
        entry.leftPct = left;
        entry.widthPct = clampPercent(
          Math.min(100 - left, ((Math.max(spanStartMs, spanEnd) - spanStartMs) / span) * 100),
        );
      } else {
        entry.leftPct = 0;
        entry.widthPct = 0;
      }
    }

    const byTurnThenOrder = (left, right) =>
      (left.turn === null ? Number.MAX_SAFE_INTEGER : left.turn) -
        (right.turn === null ? Number.MAX_SAFE_INTEGER : right.turn) || left.order - right.order;
    const plans = entries.filter((entry) => entry.phase === 'plan').sort(byTurnThenOrder);
    const workers = entries.filter((entry) => entry.phase === 'worker').sort(byTurnThenOrder);
    const merges = entries.filter((entry) => entry.phase === 'merge').sort(byTurnThenOrder);
    const conflicts = entries.filter((entry) => entry.phase === 'conflict').sort(byTurnThenOrder);
    const syntheses = entries.filter((entry) => entry.phase === 'synthesis').sort(byTurnThenOrder);
    const repairs = entries
      .filter((entry) => entry.phase === 'repair')
      .sort(
        (left, right) =>
          (left.round === null ? Number.MAX_SAFE_INTEGER : left.round) -
            (right.round === null ? Number.MAX_SAFE_INTEGER : right.round) ||
          byTurnThenOrder(left, right),
      );
    const plan = plans[0] || null;
    const synthesis = syntheses[0] || null;
    // Ordered automatic merges follow the worker fan-out, lead conflict
    // resolution runs after the merges, synthesis summarizes the first pass,
    // and bounded repair rounds follow failed verification.
    const ordered = [...plans, ...workers, ...merges, ...conflicts, ...syntheses, ...repairs];
    const overlap = computeOverlap(workers, now);
    const counts = {
      total: ordered.length,
      queued: 0,
      running: 0,
      completed: 0,
      failed: 0,
      cancelled: 0,
    };
    for (const entry of ordered) {
      if (Object.hasOwn(counts, entry.state)) counts[entry.state] += 1;
    }
    const errors = [];
    for (const entry of ordered) {
      if (entry.error) errors.push({ agent: entry.id, name: entry.name, text: entry.error });
    }
    const recordError = detailOf(record.error);
    if (recordError && !errors.some((item) => item.text === recordError)) {
      errors.push({ agent: '', name: '', text: recordError });
    }
    const budgetStop =
      typeof budgetStopReasonKey === 'function' && record.budget
        ? budgetStopReasonKey(record.budget)
        : detailOf(record.budget?.stop_reason);
    const eventStop = [...repairs].reverse().find((entry) => entry.stopReason)?.stopReason || '';
    const stopReason = budgetStop || eventStop;
    return {
      isParallel: true,
      recordId: detailOf(record.id),
      status,
      statusLabel: statusLabelFor(status),
      active,
      ticking: active && timelineStart !== null,
      startedAtMs: timelineStart,
      endedAtMs: active ? null : timelineEnd,
      elapsedMs: spanMs,
      elapsed: formatDuration(spanMs),
      plan,
      workers,
      merges,
      conflicts,
      repairs,
      synthesis,
      stopReason,
      stopReasonLabel: stopReasonLabel(stopReason, record.budget),
      explorations,
      entries: ordered,
      timeline: { startMs: timelineStart, endMs: timelineEnd, spanMs },
      overlap,
      counts,
      errors,
    };
  }

  // ---------------------------------------------------------------------------
  // Rendering helpers. DOM code only runs in a browser; pure derivation above
  // stays available for Node tests through module.exports.
  // ---------------------------------------------------------------------------
  const hasDom = typeof document !== 'undefined';
  const chartStates = new WeakMap();
  const entries = new Map();
  const stripState = {
    node: null,
    sig: '',
    ticking: false,
    startedAtMs: null,
  };

  function el(tag, cls, value, parent) {
    const item = document.createElement(tag);
    if (cls) item.className = cls;
    if (value) item.textContent = value;
    if (parent) parent.append(item);
    return item;
  }

  function svgEl(tag, attrs, parent) {
    const item = document.createElementNS(SVG_NS, tag);
    for (const [name, value] of Object.entries(attrs || {})) item.setAttribute(name, value);
    if (parent) parent.append(item);
    return item;
  }

  function forkIcon(size) {
    const svg = svgEl('svg', {
      viewBox: '0 0 24 24',
      width: String(size || 16),
      height: String(size || 16),
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': '1.8',
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
      'aria-hidden': 'true',
    });
    svgEl('path', { d: 'M3 12h4M7 12l6-6h5M7 12l6 6h5M7 12h11' }, svg);
    svgEl('circle', { cx: '3', cy: '12', r: '1.6', fill: 'currentColor', stroke: 'none' }, svg);
    svgEl('circle', { cx: '19', cy: '6', r: '1.6', fill: 'currentColor', stroke: 'none' }, svg);
    svgEl('circle', { cx: '19', cy: '12', r: '1.6', fill: 'currentColor', stroke: 'none' }, svg);
    svgEl('circle', { cx: '19', cy: '18', r: '1.6', fill: 'currentColor', stroke: 'none' }, svg);
    return svg;
  }

  function workspaceOf(record) {
    const own = detailOf(record && record.workspace);
    if (own) return own;
    try {
      if (typeof config !== 'undefined' && config && typeof config.workspace === 'string') {
        return config.workspace;
      }
    } catch {
      // Page configuration is absent in isolated tests.
    }
    return '';
  }

  function entryKey(workspace, id) {
    return String(workspace || '') + '\u0000' + String(id || '');
  }

  function localeTag() {
    try {
      if (typeof document !== 'undefined' && document.documentElement?.lang) {
        return document.documentElement.lang;
      }
    } catch {
      // Fall back to the language flag below.
    }
    return typeof en !== 'undefined' && en ? 'en-GB' : 'zh-CN';
  }

  function clockText(ms) {
    const value = numberOf(ms);
    if (value === null) return '';
    try {
      return new Date(value).toLocaleTimeString(localeTag(), {
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
        hour12: false,
      });
    } catch {
      return '';
    }
  }

  function staticLabels() {
    return {
      title:
        typeof t === 'function'
          ? t('Parallel execution') || 'Parallel execution'
          : 'Parallel execution',
      live: typeof t === 'function' ? t('Live') || 'Live' : 'Live',
      elapsed: typeof t === 'function' ? t('Elapsed time') || 'Elapsed time' : 'Elapsed time',
      plan: typeof t === 'function' ? t('Plan') || 'Plan' : 'Plan',
      workers: typeof t === 'function' ? t('Workers') || 'Workers' : 'Workers',
      merges: typeof t === 'function' ? t('Merges') || 'Merges' : 'Merges',
      conflicts: typeof t === 'function' ? t('Conflicts') || 'Conflicts' : 'Conflicts',
      repairs: typeof t === 'function' ? t('Repairs') || 'Repairs' : 'Repairs',
      exploration: typeof t === 'function' ? t('Exploration') || 'Exploration' : 'Exploration',
      exploreHistory:
        typeof t === 'function'
          ? t('Exploration history') || 'Exploration history'
          : 'Exploration history',
      synthesis: typeof t === 'function' ? t('Synthesis') || 'Synthesis' : 'Synthesis',
      worktree: typeof t === 'function' ? t('Worktree') || 'Worktree' : 'Worktree',
      time: typeof t === 'function' ? t('Time') || 'Time' : 'Time',
      details: typeof t === 'function' ? t('Details') || 'Details' : 'Details',
      noOutput:
        typeof t === 'function'
          ? t('No output recorded yet.') || 'No output recorded yet.'
          : 'No output recorded yet.',
      noOverlap:
        typeof t === 'function'
          ? t('No worker overlap') || 'No worker overlap'
          : 'No worker overlap',
    };
  }

  function summaryStats(model) {
    const stats = [];
    const count = model.workers.length;
    const exploring = model.explorations ? model.explorations.length : 0;
    if (count || !exploring) {
      stats.push(
        formatLabel(
          count === 1 ? '{n} worker' : '{n} workers',
          { n: count },
          count === 1 ? '{n} worker' : '{n} workers',
        ),
      );
    }
    if (!count && exploring) {
      stats.push(formatLabel('{n} exploring', { n: exploring }, '{n} exploring'));
    }
    if (count > 1) {
      if (model.overlap.overlappingWorkers > 0) {
        const overlapping = model.overlap.overlappingWorkers;
        stats.push(
          formatLabel(
            overlapping === 1 ? '{n} overlapping worker' : '{n} overlapping workers',
            { n: overlapping },
            overlapping === 1 ? '{n} overlapping worker' : '{n} overlapping workers',
          ),
        );
      } else {
        stats.push(translate('No worker overlap', 'No worker overlap'));
      }
      if (model.overlap.maxConcurrent > 1) {
        stats.push(
          formatLabel(
            'Up to {n} concurrent',
            { n: model.overlap.maxConcurrent },
            'Up to {n} concurrent',
          ),
        );
      }
    }
    const mergeCount = model.merges.length;
    if (mergeCount) {
      const key = mergeCount === 1 ? '{n} merge' : '{n} merges';
      stats.push(formatLabel(key, { n: mergeCount }, key));
    }
    const conflictCount = model.conflicts.length;
    if (conflictCount) {
      const key = conflictCount === 1 ? '{n} conflict' : '{n} conflicts';
      stats.push(formatLabel(key, { n: conflictCount }, key));
    }
    const repairCount = model.repairs.length;
    if (repairCount) {
      const key = repairCount === 1 ? '{n} repair' : '{n} repairs';
      stats.push(formatLabel(key, { n: repairCount }, key));
    }
    return stats;
  }

  // Compact label for the status strip. Merge and conflict steps share the
  // lead agent, so prefer the event's file or task to keep steps distinct.
  function stripLabelFor(entry) {
    if (!entry) return '';
    if (entry.phase === 'merge' || entry.phase === 'conflict') {
      // Known programmatic tasks keep all three concise parts; CSS ellipsis clips.
      if (entry.taskSummary) return entry.taskSummary;
      const base = entry.file || entry.task || entry.name || entry.id;
      return base.length > 28 ? base.slice(0, 27) + '…' : base;
    }
    if (entry.phase === 'repair') {
      const round =
        entry.round !== null
          ? ' · ' + formatLabel('Round {n}', { n: entry.round }, 'Round {n}')
          : '';
      return (entry.name || entry.id) + round;
    }
    return entry.name || entry.id;
  }

  // Concise count chips for one agent's exploration progress.
  function exploreCountStats(group) {
    const stats = [];
    const searches = group.counts.searches;
    if (searches) {
      stats.push(
        formatLabel(
          searches === 1 ? '{n} search' : '{n} searches',
          { n: searches },
          searches === 1 ? '{n} search' : '{n} searches',
        ),
      );
    }
    const files = group.counts.files;
    if (files) {
      stats.push(
        formatLabel(
          files === 1 ? '{n} file' : '{n} files',
          { n: files },
          files === 1 ? '{n} file' : '{n} files',
        ),
      );
    }
    const hits = group.counts.hits;
    if (hits) {
      stats.push(
        formatLabel(
          hits === 1 ? '{n} hit' : '{n} hits',
          { n: hits },
          hits === 1 ? '{n} hit' : '{n} hits',
        ),
      );
    }
    return stats;
  }

  function exploreTitle(group, model) {
    const parts = [group.name || group.id, group.phaseLabel || phaseLabelFor('explore')];
    if (group.latestTask) parts.push(group.latestTask);
    for (const item of exploreCountStats(group)) parts.push(item);
    if (group.stateLabel) parts.push(group.stateLabel);
    if (group.elapsed) parts.push(group.elapsed);
    return parts.filter(Boolean).join(' · ');
  }

  function buildExploreSection(model, labels, parent) {
    if (!model.explorations || !model.explorations.length) return;
    const section = el('div', 'parallelExplore', '', parent);
    const head = el('div', 'parallelExploreHead', '', section);
    el('span', 'parallelExploreLabel', labels.exploration, head);
    const list = el('div', 'parallelExploreList', '', section);
    for (const group of model.explorations) list.append(buildExploreItem(group));
  }

  function buildExploreItem(group) {
    const details = el('details', 'parallelExploreItem', '');
    details.dataset.parallelKey = group.key;
    details.dataset.phase = 'explore';
    details.dataset.state = group.state;
    const summary = el('summary', 'parallelExploreRow', '', details);
    summary.title = exploreTitle(group);
    const dot = el('span', 'parallelAgentDot', '', summary);
    dot.dataset.state = group.state;
    dot.setAttribute('aria-hidden', 'true');
    const name = el('strong', 'parallelExploreName', group.name || group.id, summary);
    name.title = group.name || group.id;
    const state = el('span', 'parallelState parallelExploreState', '', summary);
    state.dataset.state = group.state;
    el('i', 'parallelStateDot', '', state);
    state.append(document.createTextNode(group.stateLabel || ''));
    const latest = el('span', 'parallelExploreLatest', group.latestTask || '', summary);
    latest.title = group.latestTask || '';
    const counts = el('span', 'parallelExploreCounts', '', summary);
    for (const item of exploreCountStats(group)) {
      el('span', 'parallelExploreCount', item, counts);
    }
    const history = el('ol', 'parallelExploreHistory', '', details);
    history.setAttribute('aria-label', translate('Exploration history', 'Exploration history'));
    for (const action of group.actions) {
      const row = el('li', 'parallelExploreEntry', '', history);
      const time = clockText(action.atMs);
      if (time) el('span', 'parallelExploreTime', time, row);
      el('span', 'parallelExploreAction', action.task, row);
    }
    return details;
  }

  function laneTitle(entry, model) {
    if (!entry) return '';
    const parts = [entry.name || entry.id, entry.phaseLabel, entry.stateLabel];
    if (entry.phase === 'merge' || entry.phase === 'conflict') {
      if (entry.taskSummary || entry.task) parts.push(entry.taskSummary || entry.task);
    }
    if (entry.phase === 'repair') {
      if (entry.round !== null)
        parts.push(formatLabel('Round {n}', { n: entry.round }, 'Round {n}'));
      if (entry.reasonLabel || entry.reason) parts.push(entry.reasonLabel || entry.reason);
      if (entry.verified === true) parts.push(translate('Recheck passed', 'Recheck passed'));
      else if (entry.verified === false) parts.push(translate('Recheck failed', 'Recheck failed'));
      if (entry.failure) parts.push(translate('Failure', 'Failure') + ': ' + entry.failure);
      if (entry.stopReason)
        parts.push(
          formatLabel(
            'Stop reason: {reason}',
            { reason: stopReasonLabel(entry.stopReason) },
            'Stop reason: {reason}',
          ),
        );
    }
    if (entry.elapsed) parts.push(entry.elapsed);
    const overlapLabel = overlapBadgeText(entry);
    if (overlapLabel) parts.push(overlapLabel);
    return parts.filter(Boolean).join(' · ');
  }

  function overlapBadgeText(entry) {
    if (!entry || entry.phase !== 'worker' || !entry.overlapCount) return '';
    const count = entry.overlapCount;
    const key = count === 1 ? 'Overlaps {n} worker' : 'Overlaps {n} workers';
    const label = formatLabel(key, { n: count }, key);
    return entry.overlapMs ? label + ' · ' + formatDuration(entry.overlapMs) : label;
  }

  function buildLaneRow(entry, parent) {
    const details = el('details', 'parallelLaneDetails', '', parent);
    details.dataset.parallelKey = entry.key;
    details.dataset.phase = entry.phase;
    details.dataset.state = entry.state;
    const summary = el('summary', 'parallelRow', '', details);
    summary.title = laneTitle(entry);
    const rail = el('span', 'parallelRail', '', summary);
    rail.dataset.phase = entry.phase;
    rail.setAttribute('aria-hidden', 'true');
    const meta = el('div', 'parallelLaneMeta', '', summary);
    const top = el('div', 'parallelLaneTop', '', meta);
    const dot = el('span', 'parallelAgentDot', '', top);
    dot.dataset.state = entry.state;
    dot.setAttribute('aria-hidden', 'true');
    const name = el('strong', 'parallelLaneName', entry.name || entry.id, top);
    name.title = entry.name || entry.id;
    el('span', 'parallelPhaseChip', entry.phaseLabel, top).dataset.phase = entry.phase;
    if (entry.worktree) {
      const worktree = el('span', 'parallelWorktree', entry.worktree, top);
      worktree.title = translate('Worktree', 'Worktree') + ': ' + entry.worktree;
    }
    if (entry.file) {
      const file = el('span', 'parallelFile', entry.file, top);
      file.title = entry.file;
    }
    if (entry.phase === 'repair') {
      if (entry.round !== null) {
        const round = el(
          'span',
          'parallelRound',
          formatLabel('Round {n}', { n: entry.round }, 'Round {n}'),
          top,
        );
        round.title = formatLabel('Round {n}', { n: entry.round }, 'Round {n}');
      }
      if (entry.reasonLabel || entry.reason) {
        const reason = el('span', 'parallelReason', entry.reasonLabel || entry.reason, top);
        reason.title = translate('Selection reason', 'Selection reason') + ': ' + entry.reason;
      }
      if (entry.verified === true) {
        const recheck = el('span', 'parallelRecheck', translate('Recheck passed', 'Recheck passed'), top);
        recheck.dataset.verified = 'true';
      } else if (entry.verified === false) {
        const recheck = el(
          'span',
          'parallelRecheck',
          translate('Recheck failed', 'Recheck failed'),
          top,
        );
        recheck.dataset.verified = 'false';
      }
      if (entry.stage) el('span', 'parallelRepairStage', entry.stage, top);
    }
    const state = el('span', 'parallelState', '', top);
    state.dataset.state = entry.state;
    el('i', 'parallelStateDot', '', state);
    state.append(document.createTextNode(entry.stateLabel));
    const info = el('div', 'parallelMetaLine', '', meta);
    if (entry.elapsed) {
      const elapsed = el('span', 'parallelElapsed', entry.elapsed, info);
      elapsed.dataset.parallelElapsed = 'true';
      elapsed.title = translate('Elapsed time', 'Elapsed time') + ': ' + entry.elapsed;
    }
    if (entry.phase === 'worker' && entry.overlapCount > 0) {
      const overlap = el('span', 'parallelOverlap', overlapBadgeText(entry), info);
      overlap.title = overlapBadgeText(entry);
    }
    const taskText = entry.taskSummary || entry.task;
    if (taskText) {
      const task = el('div', 'parallelTask', taskText, meta);
      task.title = taskText;
    }
    const track = el('div', 'parallelTrack', '', summary);
    const bar = el('div', 'parallelBar', '', track);
    bar.dataset.state = entry.state;
    bar.style.left = entry.leftPct.toFixed(2) + '%';
    bar.style.width = entry.widthPct.toFixed(2) + '%';
    bar.title = laneTitle(entry);
    const detail = el('div', 'parallelDetail', '', details);
    if (entry.phase === 'repair') {
      if (entry.failure) {
        const failure = el(
          'div',
          'parallelFailure',
          translate('Failure', 'Failure') + ': ' + entry.failure,
          detail,
        );
        failure.title = entry.failure;
      }
      if (entry.verification) {
        const verification = el('div', 'parallelVerification', entry.verification, detail);
        verification.title = entry.verification;
      }
      if (entry.stopReason) {
        const stop = el(
          'div',
          'parallelStopReason',
          formatLabel(
            'Stop reason: {reason}',
            { reason: stopReasonLabel(entry.stopReason) },
            'Stop reason: {reason}',
          ),
          detail,
        );
        stop.title = entry.stopReason;
      }
    }
    if (entry.error && entry.error !== entry.detail) {
      const error = el('div', 'parallelError', entry.error, detail);
      error.title = entry.error;
    }
    if (entry.detail) {
      el('pre', 'parallelOutput', entry.detail, detail);
    } else {
      const empty = el(
        'pre',
        'parallelOutput is-empty',
        translate('No output recorded yet.', 'No output recorded yet.'),
        detail,
      );
      empty.setAttribute(
        'aria-label',
        translate('No output recorded yet.', 'No output recorded yet.'),
      );
    }
    return details;
  }

  function buildChartHeader(model, labels, parent) {
    const head = el('header', 'parallelHead', '', parent);
    const heading = el('div', 'parallelHeading', '', head);
    const mark = el('span', 'parallelMark', '', heading);
    mark.setAttribute('aria-hidden', 'true');
    mark.append(forkIcon(18));
    const titles = el('div', 'parallelTitleWrap', '', heading);
    const row = el('div', 'parallelTitleRow', '', titles);
    el('strong', 'parallelTitle', labels.title, row);
    if (model.active) {
      const live = el('span', 'parallelLive', '', row);
      el('i', 'parallelLiveDot', '', live);
      live.append(document.createTextNode(labels.live));
    }
    const sub = el('div', 'parallelSub', '', titles);
    const status = el('span', 'parallelStatusChip', '', sub);
    status.dataset.status = model.status || '';
    el('i', 'parallelStatusDot', '', status);
    status.append(document.createTextNode(model.statusLabel || model.status || ''));
    if (model.elapsed) {
      const elapsed = el('span', 'parallelElapsed parallelTotalElapsed', model.elapsed, sub);
      elapsed.dataset.parallelElapsed = 'true';
      elapsed.title = labels.elapsed + ': ' + model.elapsed;
    }
    if (model.stopReason) {
      const stop = el(
        'span',
        'parallelStopReason',
        formatLabel(
          'Stop reason: {reason}',
          { reason: model.stopReasonLabel || model.stopReason },
          'Stop reason: {reason}',
        ),
        sub,
      );
      stop.title = model.stopReason;
    }
    const stats = el('div', 'parallelStats', '', head);
    for (const item of summaryStats(model)) el('span', 'parallelStat', item, stats);
  }

  function buildAxis(model, labels, parent) {
    const start = model.timeline.startMs;
    const end = model.timeline.endMs;
    if (start === null || end === null || model.timeline.spanMs === null) return;
    const axis = el('div', 'parallelAxis', '', parent);
    el('span', 'parallelAxisRail', '', axis).setAttribute('aria-hidden', 'true');
    el('span', 'parallelAxisLabel', labels.time, axis);
    const track = el('div', 'parallelAxisTrack', '', axis);
    const startText = clockText(start);
    const endText = clockText(end);
    if (startText) el('span', 'parallelAxisTick is-start', startText, track);
    if (endText) el('span', 'parallelAxisTick is-end', endText, track);
  }

  function buildChartFragment(model, labels) {
    const fragment = document.createDocumentFragment();
    buildChartHeader(model, labels, fragment);
    buildAxis(model, labels, fragment);
    buildExploreSection(model, labels, fragment);
    const body = el('div', 'parallelChart', '', fragment);
    if (model.plan) buildLaneRow(model.plan, body);
    if (model.workers.length) {
      const workers = el('div', 'parallelWorkersGroup', '', body);
      for (const worker of model.workers) workers.append(buildLaneRow(worker, workers));
    }
    if (model.merges.length) {
      const merges = el('div', 'parallelMergeGroup', '', body);
      merges.dataset.phase = 'merge';
      for (const merge of model.merges) merges.append(buildLaneRow(merge, merges));
    }
    if (model.conflicts.length) {
      const conflicts = el('div', 'parallelConflictGroup', '', body);
      conflicts.dataset.phase = 'conflict';
      for (const conflict of model.conflicts) conflicts.append(buildLaneRow(conflict, conflicts));
    }
    if (model.synthesis) buildLaneRow(model.synthesis, body);
    if (model.repairs.length) {
      const repairs = el('div', 'parallelRepairGroup', '', body);
      repairs.dataset.phase = 'repair';
      for (const repair of model.repairs) repairs.append(buildLaneRow(repair, repairs));
    }
    return fragment;
  }

  function collectOpenKeys(container, state) {
    if (!state) return;
    for (const details of container.querySelectorAll('details[data-parallel-key]')) {
      const key = details.dataset.parallelKey || '';
      if (!key) continue;
      if (details.open) state.openKeys.add(key);
      else state.openKeys.delete(key);
    }
  }

  function applyOpenKeys(container, state) {
    if (!state) return;
    for (const details of container.querySelectorAll('details[data-parallel-key]')) {
      const key = details.dataset.parallelKey || '';
      if (state.openKeys.has(key)) details.open = true;
    }
  }

  function withPreservedScroll(node, mutate) {
    if (!hasDom || !node || !node.isConnected) {
      mutate();
      return;
    }
    let scroller = null;
    try {
      scroller = node.closest('#log') || document.getElementById('log');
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

  function modelSignature(model, labels, now) {
    return JSON.stringify([
      model.recordId,
      model.status,
      model.statusLabel,
      model.active,
      model.ticking,
      model.elapsedMs,
      model.elapsed,
      model.stopReason,
      model.stopReasonLabel,
      model.timeline,
      model.overlap.maxConcurrent,
      model.overlap.overlappingWorkers,
      model.overlap.workerSpanMs,
      labels,
      model.entries.map((entry) => [
        entry.key,
        entry.id,
        entry.name,
        entry.phase,
        entry.phaseLabel,
        entry.state,
        entry.stateLabel,
        entry.task,
        entry.taskSummary,
        entry.worktree,
        entry.file,
        entry.files,
        entry.turn,
        entry.round,
        entry.reason,
        entry.reasonLabel,
        entry.failure,
        entry.verified,
        entry.verification,
        entry.stopReason,
        entry.stage,
        entry.detail,
        entry.error,
        entry.startedAtMs,
        entry.endedAtMs,
        entry.queuedAtMs,
        entry.elapsedMs,
        entry.elapsed,
        entry.leftPct,
        entry.widthPct,
        entry.overlapCount,
        entry.overlapMs,
      ]),
      (model.explorations || []).map((group) => [
        group.key,
        group.id,
        group.name,
        group.state,
        group.stateLabel,
        group.turn,
        group.latestTask,
        group.startedAtMs,
        group.endedAtMs,
        group.elapsedMs,
        group.elapsed,
        group.counts.actions,
        group.counts.searches,
        group.counts.hits,
        group.counts.opens,
        group.counts.files,
        group.counts.finish,
        group.actions.map((action) => [
          action.task,
          action.kind,
          action.atMs,
          action.turn,
          action.path || '',
          action.startLine,
          action.endLine,
          action.count,
        ]),
      ]),
      model.ticking ? Math.floor(now / 1000) : 0,
    ]);
  }

  function paintChart(section, record, options = {}) {
    if (!hasDom || !section || !record) return null;
    const now = numberOf(options.now) ?? Date.now();
    const model = buildParallelTrace({ record, now });
    if (!model) return null;
    const variant = options.variant || section.dataset.parallelVariant || 'chat';
    const labels = staticLabels();
    const sig = modelSignature(model, labels, now);
    let state = chartStates.get(section);
    if (!state) {
      state = { recordId: model.recordId, sig: '', openKeys: new Set() };
      chartStates.set(section, state);
    }
    if (state.recordId !== model.recordId) {
      state.recordId = model.recordId;
      state.sig = '';
      state.openKeys = new Set();
    }
    if (state.sig === sig && section.querySelector('.parallelHead')) return model;
    collectOpenKeys(section, state);
    state.sig = sig;
    // Restore open details by re-applying keys after the rebuilt DOM exists.
    const fragment = buildChartFragment(model, labels);
    const applyKeys = () => {
      section.replaceChildren(fragment);
      applyOpenKeys(section, state);
      section.dataset.parallelTrace = model.recordId;
      section.dataset.parallelVariant = variant;
      section.dataset.status = model.status || '';
      section.dataset.parallelActive = model.active ? 'true' : 'false';
      section.setAttribute('aria-label', labels.title);
    };
    if (variant === 'chat' && options.adjustScroll !== false && section.isConnected) {
      withPreservedScroll(section, applyKeys);
    } else {
      applyKeys();
    }
    return model;
  }

  function pruneEntries() {
    for (const [key, entry] of [...entries]) {
      if (!entry || !entry.node || !entry.node.isConnected) entries.delete(key);
    }
  }

  function parallelTraceMount(record, parent, options = {}) {
    if (!hasDom || !record || !parent || !isParallelRecord(record)) return null;
    pruneEntries();
    const section = el('section', 'parallelTrace', '', parent);
    const workspace = workspaceOf(record);
    const id = detailOf(record.id);
    section.dataset.parallelTrace = id;
    section.dataset.parallelVariant = options.variant || 'chat';
    section.setAttribute('aria-label', translate('Parallel execution', 'Parallel execution'));
    const model = paintChart(section, record, { ...options, variant: options.variant || 'chat' });
    if (!model) {
      section.remove();
      return null;
    }
    entries.set(entryKey(workspace, id), {
      node: section,
      workspace,
      id,
      record,
    });
    return section;
  }

  function parallelTraceSync(record, options = {}) {
    if (!hasDom || !record || !isParallelRecord(record)) return null;
    pruneEntries();
    const entry = entries.get(entryKey(workspaceOf(record), detailOf(record.id)));
    if (!entry || !entry.node || !entry.node.isConnected) return null;
    entry.record = record;
    return paintChart(entry.node, record, {
      ...options,
      variant: 'chat',
      adjustScroll: options.adjustScroll !== false,
    });
  }

  // Monitor mode: reuse the chart inside the selected execution trace canvas
  // and replace any sequential trace content for parallel runs.
  function parallelTraceRender(container, record, options = {}) {
    if (!hasDom || !container) return null;
    const existing = container.querySelector(':scope > .parallelTrace');
    if (!record || !isParallelRecord(record)) {
      if (existing) existing.remove();
      return null;
    }
    let section = existing;
    if (!section) {
      container.replaceChildren();
      section = el('section', 'parallelTrace parallelTraceMonitor', '', container);
      section.dataset.parallelVariant = 'monitor';
    }
    section.setAttribute('aria-label', translate('Parallel execution', 'Parallel execution'));
    const model = paintChart(section, record, {
      ...options,
      variant: 'monitor',
      adjustScroll: false,
    });
    if (!model) section.remove();
    return model;
  }

  function hideStrip() {
    if (!hasDom) return;
    const nodes = [...document.querySelectorAll('[data-parallel-trace-strip]')];
    const node = nodes[0] || stripState.node;
    for (const extra of nodes.slice(1)) extra.remove();
    if (!node) return;
    node.hidden = true;
    node.dataset.status = '';
    node.dataset.parallelActive = 'false';
    if (node.childNodes.length) node.replaceChildren();
    stripState.node = node;
    stripState.sig = '';
    stripState.ticking = false;
    stripState.startedAtMs = null;
  }

  function ensureStripNode() {
    const stage = document.getElementById('stage');
    if (!stage) return null;
    const nodes = [...document.querySelectorAll('[data-parallel-trace-strip]')];
    let node = nodes[0] || null;
    for (const extra of nodes.slice(1)) extra.remove();
    if (!node) {
      node = el('div', 'parallelStrip', '');
      node.dataset.parallelTraceStrip = '';
      node.hidden = true;
      node.setAttribute('role', 'group');
      node.setAttribute('aria-label', translate('Parallel execution', 'Parallel execution'));
    }
    const logNode = document.getElementById('log');
    const anchor = logNode && logNode.parentNode === stage ? logNode : null;
    if (node.parentNode !== stage || (anchor && node.nextSibling !== anchor)) {
      stage.insertBefore(node, anchor || stage.firstChild);
    }
    stripState.node = node;
    return node;
  }

  function buildStripContent(node, model, labels) {
    const inner = el('div', 'parallelStripInner', '');
    const mark = el('span', 'parallelStripMark', '', inner);
    mark.setAttribute('aria-hidden', 'true');
    mark.append(forkIcon(14));
    const flow = el('div', 'parallelStripFlow', '', inner);
    flow.setAttribute('role', 'list');
    const chipFor = (entry, parent) => {
      const chip = el('span', 'parallelStripChip', '', parent);
      chip.dataset.state = entry.state;
      chip.dataset.phase = entry.phase;
      chip.title = laneTitle(entry, model);
      el('i', 'parallelStripDot', '', chip).setAttribute('aria-hidden', 'true');
      el('span', 'parallelStripName', stripLabelFor(entry), chip);
      el('span', 'parallelStripState', entry.stateLabel, chip);
      return chip;
    };
    const appendChip = (entry) => {
      const chip = chipFor(entry, flow);
      chip.setAttribute('role', 'listitem');
    };
    const appendGroup = (items, phase, label, cls) => {
      const group = el('span', 'parallelStripGroup ' + cls, '', flow);
      group.dataset.phase = phase;
      group.setAttribute('role', 'listitem');
      group.setAttribute('aria-label', label + ' · ' + items.length);
      for (const item of items) {
        const holder = el('span', 'parallelStripGroupItem', '', group);
        chipFor(item, holder);
      }
    };
    const appendSep = (value) => {
      const sep = el('span', 'parallelStripSep', '', flow);
      sep.setAttribute('aria-hidden', 'true');
      if (value) sep.textContent = value;
      else sep.append(forkIcon(12));
    };
    const tail = model.merges.length > 0 || model.conflicts.length > 0;
    const explorations = model.explorations || [];
    if (explorations.length) {
      const group = el('span', 'parallelStripGroup parallelStripExplore', '', flow);
      group.dataset.phase = 'explore';
      group.setAttribute('role', 'listitem');
      group.setAttribute('aria-label', labels.exploration + ' · ' + explorations.length);
      for (const item of explorations) {
        const holder = el('span', 'parallelStripGroupItem', '', group);
        const chip = el('span', 'parallelStripChip parallelStripExploreChip', '', holder);
        chip.dataset.state = item.state;
        chip.dataset.phase = 'explore';
        chip.title = exploreTitle(item);
        el('i', 'parallelStripDot', '', chip).setAttribute('aria-hidden', 'true');
        el('span', 'parallelStripName', item.name || item.id, chip);
        el('span', 'parallelStripAction', item.latestTask || '', chip);
        el('span', 'parallelStripState', item.stateLabel || '', chip);
      }
    }
    if (explorations.length && (model.plan || model.workers.length)) appendSep('');
    if (model.plan) {
      appendChip(model.plan);
      if (model.workers.length) appendSep('');
    }
    if (model.workers.length) {
      appendGroup(model.workers, 'workers', labels.workers, 'parallelStripWorkers');
    }
    if (model.workers.length && tail) appendSep('⋈');
    if (model.merges.length) {
      appendGroup(model.merges, 'merge', labels.merges, 'parallelStripMerges');
    }
    if (model.merges.length && model.conflicts.length) appendSep('→');
    if (model.conflicts.length) {
      appendGroup(model.conflicts, 'conflict', labels.conflicts, 'parallelStripConflicts');
    }
    if ((tail || model.workers.length) && model.synthesis) appendSep('⋈');
    if (model.synthesis) appendChip(model.synthesis);
    if (model.repairs.length) {
      if (model.synthesis || tail || model.workers.length || explorations.length) appendSep('↻');
      appendGroup(model.repairs, 'repair', labels.repairs, 'parallelStripRepairs');
    }
    if (model.elapsed) {
      const elapsed = el('span', 'parallelStripElapsed', model.elapsed, inner);
      elapsed.dataset.parallelStripElapsed = '';
      elapsed.title = labels.elapsed + ': ' + model.elapsed;
    }
    node.replaceChildren(inner);
  }

  // Compact status strip above the scrollable log for active parallel runs.
  // It reads the same model as the inline chart and never issues requests.
  function parallelTraceStripSync(record, options = {}) {
    if (!hasDom) return;
    if (!record || !isParallelRecord(record)) {
      hideStrip();
      return;
    }
    const now = numberOf(options.now) ?? Date.now();
    const model = buildParallelTrace({ record, now });
    if (!model || !model.active || (!model.entries.length && !model.explorations.length)) {
      hideStrip();
      return;
    }
    const node = ensureStripNode();
    if (!node) return;
    node.hidden = false;
    node.dataset.status = model.status || '';
    node.dataset.parallelActive = 'true';
    const labels = staticLabels();
    node.setAttribute('aria-label', labels.title);
    const sig = modelSignature(model, labels, now);
    stripState.ticking = model.ticking;
    stripState.startedAtMs = model.startedAtMs;
    if (sig !== stripState.sig || !node.firstChild) {
      stripState.sig = sig;
      buildStripContent(node, model, labels);
    }
  }

  // Delivery reports reuse the same repair derivation from stored events.
  function parallelRepairEntries(record) {
    if (!record || typeof record !== 'object') return [];
    const source = Array.isArray(record.events) ? record : null;
    if (!source) return [];
    const model = buildParallelTrace({ record: source, now: Date.now() });
    return model ? model.repairs : [];
  }

  if (typeof globalThis !== 'undefined') {
    globalThis.parallelTraceIsParallel = isParallelRecord;
    globalThis.buildParallelTrace = buildParallelTrace;
    globalThis.parallelTraceRepairEntries = parallelRepairEntries;
    globalThis.parallelTraceMount = parallelTraceMount;
    globalThis.parallelTraceSync = parallelTraceSync;
    globalThis.parallelTraceRender = parallelTraceRender;
    globalThis.parallelTraceStripSync = parallelTraceStripSync;
    globalThis.parallelTraceFormatDuration = formatDuration;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      buildParallelTrace,
      parallelTraceIsParallel: isParallelRecord,
      parallelTraceRepairEntries: parallelRepairEntries,
      parallelTraceFormatDuration: formatDuration,
      parallelTraceMount,
      parallelTraceSync,
      parallelTraceRender,
      parallelTraceStripSync,
    };
  }
})();
