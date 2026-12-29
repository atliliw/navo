// Project the exact buildTraceChain result onto the fields required by the
// trace view, chart and inspector. Session order follows chainRows and step
// order follows the builder without reordering or inventing timestamps.
(function () {
  function text(value) {
    return typeof value === 'string' ? value : value == null ? '' : String(value);
  }

  function numberOf(value) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
  }

  function labelForPurpose(purpose) {
    if (purpose === 'diagnose') return t('Diagnosis');
    if (purpose === 'repair') return t('Repair');
    return t('Original task');
  }

  function traceViewProjectChain(trace, chainRows, records, options) {
    const source = trace && typeof trace === 'object' ? trace : {};
    const rows = Array.isArray(chainRows) ? chainRows : [];
    const recordById = new Map(
      (Array.isArray(records) ? records : [])
        .filter((record) => record && record.id != null)
        .map((record) => [String(record.id), record]),
    );

    // Keep session order exactly as chainRows supplies it.
    const sessions = [];
    const sessionById = new Map();
    for (const row of rows) {
      if (!row || row.id == null) continue;
      const id = String(row.id);
      if (!id || sessionById.has(id)) continue;
      const record = recordById.get(id) || null;
      const purpose = String(row.purpose || record?.purpose || '').toLowerCase();
      const session = {
        id,
        index: sessions.length + 1,
        label: labelForPurpose(purpose),
        status: String(row.status || record?.status || '').toLowerCase(),
        parentId: String(row.parent_id || record?.parent_id || '').trim(),
        purpose,
        leaf: false,
      };
      sessions.push(session);
      sessionById.set(id, session);
    }
    const hasChild = new Set(
      sessions.map((session) => session.parentId).filter((id) => id && sessionById.has(id)),
    );
    const activeLeafId = String(options?.activeLeafId || '');
    for (const session of sessions) {
      session.leaf = !hasChild.has(session.id) || session.id === activeLeafId;
    }

    const lanes = (Array.isArray(source.lanes) ? source.lanes : [])
      .filter((lane) => lane && lane.id != null)
      .map((lane) => ({ id: String(lane.id), name: String(lane.name || lane.id) }));

    const counts = new Map();
    const steps = [];
    const rawSteps = Array.isArray(source.steps) ? source.steps : [];
    for (const item of rawSteps) {
      if (!item || typeof item !== 'object') continue;
      const lane = text(item.lane).trim() || 'navo';
      const kind = text(item.kind).trim() || 'turn';
      const title = text(item.title);
      const sessionId = text(item.sessionId).trim();
      const session = sessionById.get(sessionId) || null;
      let sessionIndex = 0;
      if (session) sessionIndex = session.index;
      else {
        const rawIndex = numberOf(item.sessionIndex);
        if (rawIndex && rawIndex >= 1) sessionIndex = Math.floor(rawIndex);
      }
      const sessionLabel = session
        ? session.label
        : traceViewLocalizeSessionLabel(item.sessionLabel);
      const turn = numberOf(item.turn);
      const rawTarget = text(item.target).trim();
      // Builder handoffs use a message step with a localized handoff title.
      const handoff = traceViewIsHandoffTitle(title) || kind === 'handoff';
      const sessionStart = kind === 'session' || (kind === 'start' && sessions.length > 1);
      // Stable key scoped to the session and its acting lane.
      const baseKey = JSON.stringify([sessionId || 'chain', lane, kind, title, turn]);
      const occurrence = counts.get(baseKey) || 0;
      counts.set(baseKey, occurrence + 1);
      steps.push({
        lane,
        kind,
        title,
        detail: item.detail == null ? '' : String(item.detail),
        durationMs: numberOf(item.durationMs),
        turn,
        live: item.live === true,
        failed: item.failed === true,
        target: rawTarget || null,
        targetSessionId: null,
        index: steps.length,
        key: baseKey + ':' + occurrence,
        sessionId,
        sessionIndex,
        sessionLabel,
        sessionStart,
        handoff,
        parentSessionId: session ? session.parentId : '',
        branchId: '',
        fromKey: '',
        toKey: '',
        // The builder contract carries no step timestamps.
        timeMs: null,
        timeText: '',
      });
    }

    const leafSession =
      sessions.find((session) => activeLeafId && session.id === activeLeafId && session.leaf) ||
      sessions.find((session) => session.leaf) ||
      sessions[sessions.length - 1] ||
      null;
    const status = String(
      source.status ||
        leafSession?.status ||
        options?.record?.status ||
        options?.summary?.status ||
        '',
    ).toLowerCase();
    return { lanes, steps, status, chain: sessions, leafStatus: status };
  }

  if (typeof globalThis !== 'undefined') globalThis.traceViewProjectChain = traceViewProjectChain;
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = { traceViewProjectChain };
  }
})();
