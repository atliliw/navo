// Build multi-session handoff chains for the trace view. Summaries define the
// explicit lineage; full records supply the ordered events when available.
(function () {
  const SYSTEM_LANE = 'navo';
  const SYSTEM_NAME = 'Navo';
  const HANDOFF_TITLES = {
    diagnose: 'Diagnosis handoff',
    repair: 'Repair handoff',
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
  // have no global t(), so every label falls back to its English text.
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

  function fallbackName(id) {
    if (id === 'claude') return 'Claude Code';
    if (id === 'codex') return 'Codex';
    if (id === 'api') return 'Custom API';
    if (id === SYSTEM_LANE) return SYSTEM_NAME;
    return id;
  }

  let cachedBuildRunTrace = null;

  // Classic browser scripts load trace-data.js first; Node tests require it
  // lazily so this module also works when imported on its own.
  function runTraceBuilder() {
    if (typeof buildRunTrace === 'function') return buildRunTrace;
    if (!cachedBuildRunTrace && typeof require === 'function') {
      cachedBuildRunTrace = require('./trace-data.js').buildRunTrace;
    }
    return cachedBuildRunTrace;
  }

  function rowId(row) {
    return row && typeof row === 'object' ? detailOf(row.id) : '';
  }

  function purposeOf(row) {
    return row && typeof row === 'object' ? detailOf(row.purpose).toLowerCase() : '';
  }

  function isHandoffRow(row) {
    const purpose = purposeOf(row);
    return purpose === 'diagnose' || purpose === 'repair';
  }

  function parentIdOf(row) {
    return row && typeof row === 'object' ? detailOf(row.parent_id) : '';
  }

  function workspaceOf(row) {
    return row && typeof row === 'object' ? text(row.workspace) : '';
  }

  function candidateOf(row) {
    return row && typeof row === 'object' ? detailOf(row.candidate_id) : '';
  }

  function chainContextMatches(a, b) {
    if (workspaceOf(a) !== workspaceOf(b)) return false;
    const candidate = candidateOf(a);
    return Boolean(candidate) && candidate === candidateOf(b);
  }

  function rowTime(row, key) {
    const value = row && typeof row === 'object' ? row[key] : null;
    return typeof value === 'number' && Number.isFinite(value) ? value : 0;
  }

  function newestFirst(a, b) {
    const createdDiff = rowTime(b.row, 'created_at_ms') - rowTime(a.row, 'created_at_ms');
    if (createdDiff !== 0) return createdDiff;
    const updatedDiff = rowTime(b.row, 'updated_at_ms') - rowTime(a.row, 'updated_at_ms');
    if (updatedDiff !== 0) return updatedDiff;
    // Session lists arrive newest first, so earlier entries win missing timestamps.
    return a.index - b.index;
  }

  function traceChainRows(rows, selectedId) {
    const wanted = detailOf(selectedId);
    if (!wanted) return [];
    const list = Array.isArray(rows) ? rows.filter((row) => row && typeof row === 'object') : [];
    const selected = list.find((row) => rowId(row) === wanted);
    if (!selected) return [];
    if (!candidateOf(selected)) return [selected];

    const pool = [];
    const poolById = new Map();
    list.forEach((row, index) => {
      const id = rowId(row);
      if (!id || poolById.has(id)) return;
      if (workspaceOf(row) !== workspaceOf(selected)) return;
      if (candidateOf(row) !== candidateOf(selected)) return;
      const entry = { row, index };
      pool.push(entry);
      poolById.set(id, entry);
    });
    const selectedEntry = poolById.get(rowId(selected));
    if (!selectedEntry) return [selected];

    // Walk direct explicit parents upward, then stop at the candidate owner.
    const up = [];
    const seen = new Set();
    let cursor = selectedEntry.row;
    while (cursor) {
      const id = rowId(cursor);
      if (!id || seen.has(id)) break;
      seen.add(id);
      up.push(cursor);
      if (!isHandoffRow(cursor)) break;
      const parentId = parentIdOf(cursor);
      if (!parentId) break;
      const parentEntry = poolById.get(parentId);
      if (!parentEntry || seen.has(parentId)) break;
      if (!chainContextMatches(parentEntry.row, cursor)) break;
      cursor = parentEntry.row;
    }
    up.reverse();
    const chain = [...up];
    const chainIds = new Set(chain.map(rowId));

    // Keep the selected path pinned, then follow the newest handoff child.
    let leaf = selectedEntry;
    while (leaf) {
      const children = pool
        .filter((entry) => {
          const child = entry.row;
          const id = rowId(child);
          return (
            id &&
            !chainIds.has(id) &&
            isHandoffRow(child) &&
            parentIdOf(child) === rowId(leaf.row) &&
            chainContextMatches(leaf.row, child)
          );
        })
        .sort(newestFirst);
      const next = children[0];
      if (!next) break;
      chainIds.add(rowId(next.row));
      chain.push(next.row);
      leaf = next;
    }
    return chain;
  }

  function profileRuntimeId(profile) {
    if (!profile || typeof profile !== 'object') return '';
    const engine = detailOf(profile.engine);
    const id = detailOf(profile.id);
    if (engine === 'api') return id || engine;
    return engine || id;
  }

  function collectProfiles(record, row) {
    const profiles = [];
    const seen = new Set();

    function add(profile) {
      if (!profile) return;
      const id = detailOf(profile.id);
      const runtime = detailOf(profile.runtime);
      const key = id || runtime;
      if (!key || seen.has(key)) return;
      seen.add(key);
      profiles.push({
        id: key,
        runtime: runtime || key,
        name: detailOf(profile.name),
        role: detailOf(profile.role),
      });
    }

    const assignment =
      record && record.assignment && typeof record.assignment === 'object'
        ? record.assignment
        : null;
    if (assignment) {
      if (assignment.lead && typeof assignment.lead === 'object') {
        add({
          id: assignment.lead.id,
          runtime: profileRuntimeId(assignment.lead),
          name: assignment.lead.name,
          role: 'lead',
        });
      }
      if (assignment.reviewer && typeof assignment.reviewer === 'object') {
        add({
          id: assignment.reviewer.id,
          runtime: profileRuntimeId(assignment.reviewer),
          name: assignment.reviewer.name,
          role: 'reviewer',
        });
      }
    }

    const leadId = detailOf(row && row.lead_id);
    const leadEngine = detailOf(row && row.lead_engine);
    if (leadId || leadEngine) {
      const id = leadId || leadEngine;
      const runtime = leadEngine ? (leadEngine === 'api' ? id : leadEngine) : id;
      add({ id, runtime, name: row && row.lead_name, role: 'lead' });
    }

    const reviewerId = detailOf(row && row.reviewer_id);
    if (reviewerId) {
      add({
        id: reviewerId,
        runtime: reviewerId,
        name: row && row.reviewer_name,
        role: 'reviewer',
      });
    }

    if (!profiles.length) {
      const legacyLead = detailOf(record && record.lead_agent);
      if (legacyLead) {
        add({
          id: legacyLead,
          runtime: legacyLead,
          name: row && row.lead_name,
          role: 'lead',
        });
      }
    }
    return profiles;
  }

  function matchProfile(profiles, traceId) {
    return (
      profiles.find((profile) => profile.id === traceId) ||
      profiles.find((profile) => profile.runtime === traceId) ||
      null
    );
  }

  function createLaneRegistry() {
    const list = [];
    const byId = new Map();

    function add(rawId, rawName) {
      const id = detailOf(rawId);
      if (!id) return '';
      const name = detailOf(rawName);
      let lane = byId.get(id);
      if (!lane) {
        lane = { id, name: name || fallbackName(id) };
        byId.set(id, lane);
        list.push(lane);
      } else if (name && lane.name === fallbackName(id)) {
        lane.name = name;
      }
      return id;
    }

    return {
      list,
      add,
      name: (id) => (byId.get(id) || { name: fallbackName(id) }).name,
    };
  }

  function sessionLabelFor(row, record) {
    const purpose = purposeOf(row) || purposeOf(record);
    if (purpose === 'diagnose') return translate('Diagnosis', 'Diagnosis');
    if (purpose === 'repair') return translate('Repair', 'Repair');
    return translate('Original task', 'Original task');
  }

  function makeChainStep(base, meta) {
    const source = base && typeof base === 'object' ? base : {};
    return {
      lane: detailOf(source.lane) || SYSTEM_LANE,
      kind: detailOf(source.kind) || 'turn',
      title: text(source.title),
      detail: detailOf(source.detail),
      durationMs: numberOf(source.durationMs),
      turn: numberOf(source.turn),
      live: source.live === true,
      failed: source.failed === true,
      target: detailOf(source.target) || null,
      sessionId: text(meta.sessionId),
      sessionIndex: meta.sessionIndex,
      sessionLabel: text(meta.sessionLabel),
    };
  }

  function resolveLeadLane(session, lanes) {
    const record = session.record;
    const row = session.row;
    const assignmentLead =
      record && record.assignment && typeof record.assignment === 'object'
        ? record.assignment.lead
        : null;
    if (assignmentLead && typeof assignmentLead === 'object') {
      const runtime = profileRuntimeId(assignmentLead);
      const id = detailOf(assignmentLead.id) || runtime;
      if (id) {
        lanes.add(id, detailOf(assignmentLead.name) || session.laneNames.get(runtime) || '');
        return session.laneMap.get(id) || id;
      }
    }

    const lead = session.profiles.find((profile) => profile.role === 'lead');
    if (lead) {
      const id = lead.id || lead.runtime;
      lanes.add(id, lead.name || session.laneNames.get(lead.runtime) || '');
      return session.laneMap.get(lead.runtime) || session.laneMap.get(id) || id;
    }

    const turn = session.trace.steps.find(
      (step) => step && step.kind === 'turn' && step.lane && step.lane !== SYSTEM_LANE,
    );
    if (turn) {
      const raw = detailOf(turn.lane);
      const mapped = session.laneMap.get(raw) || raw;
      lanes.add(mapped, session.laneNames.get(raw) || '');
      return mapped;
    }

    const firstLane = session.trace.lanes.find(
      (lane) => lane && lane.id != null && detailOf(lane.id) !== SYSTEM_LANE,
    );
    if (firstLane) {
      const raw = detailOf(firstLane.id);
      const mapped = session.laneMap.get(raw) || raw;
      lanes.add(mapped, detailOf(firstLane.name));
      return mapped;
    }

    const legacy = detailOf(record && record.lead_agent) || detailOf(record && record.lead_engine);
    if (legacy) {
      const mapped = session.laneMap.get(legacy) || legacy;
      lanes.add(mapped, detailOf(row && row.lead_name));
      return mapped;
    }
    return SYSTEM_LANE;
  }

  function isExplicitEdge(parentRow, childRow) {
    if (!isHandoffRow(childRow)) return false;
    const parentId = parentIdOf(childRow);
    if (!parentId || parentId !== rowId(parentRow)) return false;
    return chainContextMatches(parentRow, childRow);
  }

  function failureReasonOf(session) {
    const record = session.record || {};
    const row = session.row || {};
    const direct = detailOf(record.error) || detailOf(row.error);
    if (direct) return direct;
    const events = Array.isArray(record.events) ? record.events : [];
    for (let index = events.length - 1; index >= 0; index -= 1) {
      const event = events[index];
      if (!event || event.type !== 'delivery') continue;
      if (!event.report || typeof event.report !== 'object' || event.report.passed !== false) {
        continue;
      }
      const problem = detailOf(event.report.problem);
      if (problem) return problem;
    }
    return '';
  }

  function diagnosisOutputOf(session) {
    const record = session.record || {};
    const row = session.row || {};
    return detailOf(record.output) || detailOf(row.output);
  }

  function handoffReason(previous, childPurpose) {
    const previousPurpose = purposeOf(previous.row) || purposeOf(previous.record);
    if (childPurpose === 'repair' && previousPurpose === 'diagnose') {
      return diagnosisOutputOf(previous) || failureReasonOf(previous);
    }
    return failureReasonOf(previous);
  }

  function missingParentStep(parentId, lanes, meta) {
    const detail = parentId
      ? formatLabel('Parent session {id} is unavailable; no handoff edge is shown.', {
          id: parentId,
        })
      : translate('Parent session is unavailable; no handoff edge is shown.');
    return makeChainStep(
      {
        lane: lanes.add(SYSTEM_LANE, SYSTEM_NAME),
        kind: 'check',
        title: translate('Missing parent session', 'Missing parent session'),
        detail,
        target: null,
      },
      meta,
    );
  }

  function handoffStep(previous, next, lanes, meta) {
    const purpose = purposeOf(next.row) || purposeOf(next.record);
    const titleKey = HANDOFF_TITLES[purpose] || HANDOFF_TITLES.diagnose;
    const sourceLane = previous.leadLane || SYSTEM_LANE;
    const targetLane = next.leadLane || SYSTEM_LANE;
    const sourceName = lanes.name(sourceLane);
    const targetName = lanes.name(targetLane);
    const lines = [formatLabel('{source} → {target}', { source: sourceName, target: targetName })];
    const reason = handoffReason(previous, purpose);
    if (reason) lines.push(reason);
    return makeChainStep(
      {
        lane: lanes.add(sourceLane, sourceName),
        kind: 'message',
        title: translate(titleKey, titleKey),
        detail: lines.join('\n'),
        target: lanes.add(targetLane, targetName),
      },
      meta,
    );
  }

  function buildTraceChain(records, rows) {
    const recordList = Array.isArray(records) ? records : [];
    const rowList = Array.isArray(rows) ? rows : [];
    const count = Math.max(recordList.length, rowList.length);
    const sessions = [];

    for (let index = 0; index < count; index += 1) {
      const rawRecord = recordList[index];
      const rawRow = rowList[index];
      const record = rawRecord && typeof rawRecord === 'object' ? rawRecord : null;
      const row =
        rawRow && typeof rawRow === 'object'
          ? rawRow
          : record && typeof record === 'object'
            ? record
            : null;
      if (!row && !record) continue;
      const summary = row || {};
      sessions.push({
        row: summary,
        record,
        index: sessions.length,
        sessionId: detailOf(summary.id) || detailOf(record && record.id),
        sessionLabel: sessionLabelFor(summary, record),
      });
    }

    const builder = runTraceBuilder();
    const lanes = createLaneRegistry();
    lanes.add(SYSTEM_LANE, SYSTEM_NAME);

    for (const session of sessions) {
      const rawTrace =
        typeof builder === 'function'
          ? builder(session.record, session.row)
          : { lanes: [], steps: [], status: '' };
      session.trace = {
        lanes: Array.isArray(rawTrace && rawTrace.lanes) ? rawTrace.lanes : [],
        steps: Array.isArray(rawTrace && rawTrace.steps) ? rawTrace.steps : [],
        status: detailOf(rawTrace && rawTrace.status),
      };
      session.profiles = collectProfiles(session.record, session.row);
      session.laneNames = new Map();
      for (const lane of session.trace.lanes) {
        if (!lane || lane.id == null) continue;
        const traceId = detailOf(lane.id);
        if (traceId) session.laneNames.set(traceId, detailOf(lane.name));
      }
      session.laneMap = new Map();
      for (const lane of session.trace.lanes) {
        if (!lane || lane.id == null) continue;
        const traceId = detailOf(lane.id);
        if (!traceId) continue;
        if (traceId === SYSTEM_LANE) {
          session.laneMap.set(traceId, SYSTEM_LANE);
          lanes.add(SYSTEM_LANE, detailOf(lane.name) || SYSTEM_NAME);
          continue;
        }
        const profile = matchProfile(session.profiles, traceId);
        const canonical = profile ? profile.id || profile.runtime || traceId : traceId;
        const name =
          (profile && profile.name) || session.laneNames.get(traceId) || fallbackName(canonical);
        session.laneMap.set(traceId, canonical);
        lanes.add(canonical, name);
      }
      session.leadLane = resolveLeadLane(session, lanes);
      const meta = {
        sessionId: session.sessionId,
        sessionIndex: session.index + 1,
        sessionLabel: session.sessionLabel,
      };
      session.steps = session.trace.steps.map((step) => {
        const source = step && typeof step === 'object' ? step : {};
        const rawLane = detailOf(source.lane) || SYSTEM_LANE;
        const lane = session.laneMap.get(rawLane) || rawLane;
        lanes.add(lane, session.laneNames.get(rawLane) || '');
        let target = detailOf(source.target);
        if (target) {
          const mapped = session.laneMap.get(target) || target;
          lanes.add(mapped, session.laneNames.get(target) || '');
          target = mapped;
        }
        return makeChainStep({ ...source, lane, target }, meta);
      });
    }

    function hasParentRow(childRow, parentId) {
      if (!parentId) return false;
      return sessions.some(
        (candidate) =>
          rowId(candidate.row) === parentId && chainContextMatches(candidate.row, childRow),
      );
    }

    const steps = [];
    let status = '';
    for (const session of sessions) {
      const row = session.row;
      const meta = {
        sessionId: session.sessionId,
        sessionIndex: session.index + 1,
        sessionLabel: session.sessionLabel,
      };
      if (session.index === 0) {
        if (isHandoffRow(row)) {
          const parentId = parentIdOf(row);
          if (!parentId || !hasParentRow(row, parentId)) {
            steps.push(missingParentStep(parentId, lanes, meta));
          }
        }
      } else {
        const previous = sessions[session.index - 1];
        if (isExplicitEdge(previous.row, row)) {
          steps.push(handoffStep(previous, session, lanes, meta));
        } else if (isHandoffRow(row)) {
          const parentId = parentIdOf(row);
          if (!parentId || !hasParentRow(row, parentId)) {
            steps.push(missingParentStep(parentId, lanes, meta));
          }
        }
      }
      steps.push(...session.steps);
      if (session.trace.status) status = session.trace.status;
      else if (detailOf(row.status)) status = detailOf(row.status);
      else if (detailOf(session.record && session.record.status)) {
        status = detailOf(session.record.status);
      }
    }

    return {
      lanes: lanes.list.map((lane) => ({ id: lane.id, name: lane.name })),
      steps,
      status,
    };
  }

  // Classic browser scripts expose only the globals; Node tests require them.
  if (typeof globalThis !== 'undefined') {
    globalThis.traceChainRows = traceChainRows;
    globalThis.buildTraceChain = buildTraceChain;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = { traceChainRows, buildTraceChain };
  }
})();
