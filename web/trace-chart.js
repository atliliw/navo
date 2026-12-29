// Trace chart rendering for the Activity page: rebuilds the swimlane chart,
// creates step tiles, draws connector links, reveals the selected tile and
// restores focus. This classic script shares scope with trace-view.js.

const TRACE_VIEW_PREVIEW_KINDS = ['turn', 'message', 'check', 'handoff', 'session'];
const TRACE_VIEW_PREVIEW_TOOL_MARK = '›';
// A standalone leading UUID identifies a protocol envelope, not useful preview content.
const TRACE_VIEW_PREVIEW_UUID =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?=[\s:–—-]|$)[\s:–—-]*/i;
const TRACE_VIEW_PREVIEW_FINAL = /^FINAL:\s*/i;

function traceViewPreviewLines(detail) {
  let text = String(detail || '').trim();
  // Strip envelope markers from the compact tile preview only; the inspector
  // still shows the complete raw detail below the chart.
  let changed = true;
  while (changed) {
    changed = false;
    const withoutUuid = text.replace(TRACE_VIEW_PREVIEW_UUID, '').trimStart();
    if (withoutUuid !== text) {
      text = withoutUuid;
      changed = true;
    }
    const withoutFinal = text.replace(TRACE_VIEW_PREVIEW_FINAL, '').trimStart();
    if (withoutFinal !== text) {
      text = withoutFinal;
      changed = true;
    }
  }
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function traceViewPreviewLine(value) {
  return String(value || '')
    .replace(/\s+/g, ' ')
    .trim();
}

// Extract a short summary from JSON patch payloads for the compact tile only.
function traceViewTurnSummary(detail) {
  const raw = String(detail || '').trim();
  if (!raw.startsWith('{')) return '';
  try {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && typeof parsed.summary === 'string') {
      const summary = traceViewPreviewLine(parsed.summary);
      if (summary) return summary;
    }
  } catch {
    // Not a JSON patch object; fall through to the original text.
  }
  return '';
}

function traceViewStepPreview(step) {
  const kind = traceViewSafeKind(step.kind);
  if (!TRACE_VIEW_PREVIEW_KINDS.includes(kind)) return '';
  // Message tiles show the recipient so handoffs read at a glance.
  if (kind === 'message' && step.target) {
    const lane = runTraceViewState.lanes.find((item) => item.id === step.target);
    return traceViewPreviewLine('→ ' + (lane?.name || step.target));
  }
  // Session boundary tiles show the transition detail (for example parent → child).
  if (kind === 'handoff' || step.handoff) {
    const lines = traceViewPreviewLines(step.detail);
    if (lines.length) return traceViewPreviewLine(lines[0]);
    if (step.targetSessionId) {
      const target = runTraceViewState.chain.find((item) => item.id === step.targetSessionId);
      if (target) return traceViewPreviewLine('→ ' + target.label);
    }
    return '';
  }
  if (kind === 'turn') {
    const summary = traceViewTurnSummary(step.detail);
    if (summary) return summary;
  }
  const lines = traceViewPreviewLines(step.detail);
  if (!lines.length) return '';
  if (kind === 'turn' && step.live) {
    // Prefer the newest tool line, otherwise fall back to the latest output.
    for (let index = lines.length - 1; index >= 0; index -= 1) {
      if (lines[index].startsWith(TRACE_VIEW_PREVIEW_TOOL_MARK)) {
        return traceViewPreviewLine(lines[index]);
      }
    }
    return traceViewPreviewLine(lines[lines.length - 1]);
  }
  return traceViewPreviewLine(lines[0]);
}

function traceViewUpdateTilePreviews() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom || dom.chartWrap.hidden) return;
  for (const tile of dom.canvas.querySelectorAll('.traceTile')) {
    const step = state.steps[Number(tile.dataset.step)];
    const preview = tile.querySelector('.traceTilePreview');
    if (!step || !preview) continue;
    const text = traceViewStepPreview(step);
    if (preview.textContent !== text) preview.textContent = text;
  }
}

function traceViewRebuildChart() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const scroll = dom.scroll;
  const canvas = dom.canvas;
  if (state.pendingScrollReset) {
    state.pendingScrollReset = false;
    state.savedScrollLeft = 0;
  }
  canvas.replaceChildren();
  const total = state.steps.length;
  const svg = traceViewSvg(
    'svg',
    { class: 'traceLinks', 'aria-hidden': 'true', preserveAspectRatio: 'none' },
    canvas,
  );
  const defs = traceViewSvg('defs', {}, svg);
  for (const [id, color] of [
    ['traceArrow', '#4c5e80'],
    ['traceArrowHandoff', '#d3a15f'],
    ['traceArrowFailed', '#e07a8a'],
  ]) {
    const marker = traceViewSvg(
      'marker',
      {
        id,
        viewBox: '0 0 8 8',
        refX: '7.5',
        refY: '4',
        markerWidth: '7',
        markerHeight: '7',
        markerUnits: 'userSpaceOnUse',
        orient: 'auto-start-reverse',
      },
      defs,
    );
    traceViewSvg('path', { d: 'M0.5 1L7.5 4L0.5 7Z', fill: color }, marker);
  }

  const headRow = traceViewNode('div', 'traceHeadRow', '', canvas);
  traceViewNode('div', 'traceCorner', t('Sequence'), headRow);
  const headTrack = traceViewNode('div', 'traceHeadTrack', '', headRow);
  headTrack.style.gridTemplateColumns = 'repeat(' + total + ', var(--trace-tile))';
  state.steps.forEach((step) => {
    const column = traceViewNode(
      'span',
      'traceCol' + (step.sessionStart || step.handoff ? ' is-session-start' : ''),
      String(step.index + 1).padStart(2, '0'),
      headTrack,
    );
    const session =
      step.sessionStart && step.sessionIndex && typeof traceViewSessionText === 'function'
        ? ' · ' + traceViewSessionText(step.sessionIndex, state.chain.length, step.sessionLabel)
        : '';
    column.title = t(step.title || '') + session;
  });

  for (const lane of state.lanes) {
    const laneSteps = state.steps.filter((step) => step.lane === lane.id);
    const colors = traceViewLaneColor(state, lane.id);
    const laneName = lane.name || lane.id || 'Navo';
    const row = traceViewNode('div', 'traceRow', '', canvas);
    row.style.setProperty('--lane-accent', colors.color);
    row.style.setProperty('--lane-glow', colors.glow);
    const label = traceViewNode('div', 'traceLaneLabel', '', row);
    traceViewNode('span', 'traceLaneAccent', '', label);
    const copy = traceViewNode('div', 'traceLaneCopy', '', label);
    const name = traceViewNode('span', 'traceLaneName', laneName, copy);
    name.title = laneName;
    traceViewNode('span', 'traceLaneCount', traceViewStepsLabel(laneSteps.length), copy);
    const track = traceViewNode('div', 'traceTrack', '', row);
    track.style.gridTemplateColumns = 'repeat(' + total + ', var(--trace-tile))';
    for (const step of laneSteps) track.append(traceViewBuildTile(step, laneName));
  }
  scroll.scrollLeft = state.savedScrollLeft;
  traceViewDrawLinks();
}

function traceViewBuildTile(step, laneName) {
  const state = runTraceViewState;
  const kind = traceViewSafeKind(step.kind);
  const sessionStart = step.sessionStart === true;
  const handoff = step.handoff === true || kind === 'handoff';
  let tileClass = 'traceTile kind-' + kind;
  if (step.live) tileClass += ' is-live';
  if (step.failed) tileClass += ' is-failed';
  if (sessionStart) tileClass += ' is-session-start';
  if (handoff) tileClass += ' is-handoff-node';
  const tile = traceViewButton(tileClass, '');
  tile.dataset.step = String(step.index);
  if (step.sessionId) tile.dataset.session = step.sessionId;
  tile.dataset.traceFocus = 'step:' + step.key;
  tile.style.gridColumn = String(step.index + 1);
  const top = traceViewNode('span', 'traceTileTop', '', tile);
  if (sessionStart && step.sessionIndex) {
    traceViewNode('span', 'traceTileSession', 'S' + step.sessionIndex, top);
  }
  if (step.turn != null) {
    traceViewNode('span', 'traceTileTurn', 'T' + step.turn, top);
  } else if (handoff) {
    traceViewNode('span', 'traceTileHandoff', '→', top);
  } else if (!(sessionStart && step.sessionIndex)) {
    traceViewNode('span', 'traceKindDot', '', top);
  }
  if (step.live) {
    const meta = traceViewNode('span', 'traceTileMeta is-live', '', top);
    traceViewNode('span', 'traceLiveDot', '', meta);
    traceViewNode('span', '', t('Live'), meta);
  } else if (step.failed) {
    // Skip the meta label when the action title already reads "Failed".
    const failedLabel = step.title === 'Failed' ? '' : t('Failed');
    traceViewNode('span', 'traceTileMeta is-failed', failedLabel, top);
  } else {
    const duration = traceViewFormatDuration(step.durationMs);
    if (duration) traceViewNode('span', 'traceTileMeta', duration, top);
    else traceViewNode('span', 'traceTileMeta', '', top);
  }
  traceViewNode('span', 'traceTileAction', t(step.title || ''), tile);
  if (TRACE_VIEW_PREVIEW_KINDS.includes(kind)) {
    traceViewNode('span', 'traceTilePreview', traceViewStepPreview(step), tile);
  }
  const parts = [laneName || step.lane, t(step.title || '')];
  if (step.turn != null) parts.push(format('Turn {n}', { n: step.turn }));
  if (step.live) parts.push(t('Live'));
  else if (step.failed && step.title !== 'Failed') parts.push(t('Failed'));
  else {
    const duration = traceViewFormatDuration(step.durationMs);
    if (duration) parts.push(duration);
  }
  if (step.sessionIndex) {
    const session = state.chain.find((item) => item.id === step.sessionId);
    const sessionLabel = session?.label || step.sessionLabel || '';
    const sessionText =
      typeof traceViewSessionText === 'function'
        ? traceViewSessionText(step.sessionIndex, state.chain.length, sessionLabel)
        : [step.sessionIndex, sessionLabel].filter(Boolean).join(' · ');
    if (sessionText) parts.push(sessionText);
  }
  const when = typeof traceViewFormatStepTime === 'function' ? traceViewFormatStepTime(step) : '';
  if (when) parts.push(when);
  if (step.target) {
    const target = state.lanes.find((lane) => lane.id === step.target);
    parts.push(format('Hands off to {name}', { name: target?.name || step.target }));
  }
  const text = parts.filter(Boolean).join(', ');
  tile.setAttribute('aria-label', text);
  tile.title = parts.filter(Boolean).join(' · ');
  tile.setAttribute('aria-pressed', 'false');
  tile.tabIndex = -1;
  tile.onclick = () => traceViewOnTileClick(step.index);
  tile.onkeydown = (event) => traceViewTileKey(event, step);
  return tile;
}

function traceViewDrawLinks() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom || dom.chartWrap.hidden) return;
  const canvas = dom.canvas;
  if (!canvas.isConnected) return;
  const svg = canvas.querySelector('.traceLinks');
  if (!svg) return;
  svg.querySelector('.traceLinkGroup')?.remove();
  const group = traceViewSvg('g', { class: 'traceLinkGroup' }, svg);
  const canvasRect = canvas.getBoundingClientRect();
  const width = Math.max(canvas.scrollWidth, canvas.clientWidth, 1);
  const height = Math.max(canvas.scrollHeight, canvas.clientHeight, 1);
  svg.setAttribute('viewBox', '0 0 ' + width + ' ' + height);
  const positions = new Map();
  for (const tile of canvas.querySelectorAll('.traceTile')) {
    const rect = tile.getBoundingClientRect();
    positions.set(Number(tile.dataset.step), {
      x: rect.left - canvasRect.left,
      y: rect.top - canvasRect.top,
      w: rect.width,
      h: rect.height,
    });
  }
  const num = (value) => value.toFixed(1);
  // Vertical dashes mark the first column of each later session in a chain.
  const seenSessions = new Set();
  for (const step of state.steps) {
    const sessionKey = step.sessionId || step.sessionIndex;
    if (!sessionKey || seenSessions.has(sessionKey)) continue;
    seenSessions.add(sessionKey);
    if (!(step.sessionIndex > 1)) continue;
    const position = positions.get(step.index);
    if (!position) continue;
    const x = num(position.x - 9);
    traceViewSvg(
      'line',
      {
        x1: x,
        y1: '0',
        x2: x,
        y2: String(height),
        class: 'traceSessionBoundary',
      },
      group,
    );
  }
  for (let index = 0; index < state.steps.length - 1; index += 1) {
    const from = positions.get(index);
    const to = positions.get(index + 1);
    if (!from || !to) continue;
    const source = state.steps[index];
    const target = state.steps[index + 1];
    if (!traceViewLinkAllowed(state, source, target)) continue;
    const sx = from.x + from.w;
    const sy = from.y + from.h / 2;
    const ex = to.x;
    const ey = to.y + to.h / 2;
    const mx = (sx + ex) / 2;
    const handoff =
      source.lane !== target.lane ||
      !!source.target ||
      source.handoff === true ||
      target.handoff === true ||
      (!!source.sessionId && !!target.sessionId && source.sessionId !== target.sessionId);
    const failed = !!source.failed || !!target.failed;
    const d = [
      'M',
      num(sx),
      num(sy),
      'C',
      num(mx),
      num(sy),
      num(mx),
      num(ey),
      num(ex),
      num(ey),
    ].join(' ');
    traceViewSvg(
      'path',
      {
        d,
        class: 'traceLink' + (handoff ? ' is-handoff' : '') + (failed ? ' is-failed' : ''),
        'marker-end':
          'url(#' +
          (failed ? 'traceArrowFailed' : handoff ? 'traceArrowHandoff' : 'traceArrow') +
          ')',
      },
      group,
    );
  }
}

// Only connect adjacent steps that belong to the same session/branch or that
// cross an explicit parent-to-child handoff boundary.
function traceViewLinkAllowed(state, source, target) {
  if (!source || !target) return false;
  if (source.toKey && source.toKey === target.key) return true;
  if (target.fromKey && target.fromKey === source.key) return true;
  const fromSession = source.sessionId || '';
  const toSession = target.sessionId || '';
  const fromHandoff = source.handoff === true || source.kind === 'handoff';
  const toHandoff = target.handoff === true || target.kind === 'handoff';
  if (fromHandoff) {
    if (!toSession || fromSession === toSession) return true;
    return !!target.parentSessionId && target.parentSessionId === fromSession;
  }
  if (toHandoff) {
    if (!fromSession) return true;
    if (target.parentSessionId) return fromSession === target.parentSessionId;
    if (!toSession) return true;
    return fromSession === toSession;
  }
  const fromBranch = source.branchId || '';
  const toBranch = target.branchId || '';
  if (fromBranch && toBranch && fromBranch !== toBranch) return false;
  if (!fromSession || !toSession || fromSession === toSession) return true;
  const targetMeta = state.chain.find((session) => session.id === toSession);
  const parentId = target.parentSessionId || targetMeta?.parentId || '';
  if (parentId && parentId === fromSession) {
    return target.sessionStart || target.kind === 'start' || target.kind === 'session';
  }
  return false;
}

function traceViewRevealSelected() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom || dom.chartWrap.hidden) return;
  const tile = traceViewTileForIndex(state.selectedIndex);
  if (!tile) return;
  const lane = dom.canvas.querySelector('.traceLaneLabel');
  const laneWidth = lane ? lane.getBoundingClientRect().width : 0;
  const scrollRect = dom.scroll.getBoundingClientRect();
  const tileRect = tile.getBoundingClientRect();
  const leftBound = scrollRect.left + laneWidth + 10;
  const rightBound = scrollRect.right - 10;
  if (tileRect.left < leftBound) dom.scroll.scrollLeft -= leftBound - tileRect.left;
  else if (tileRect.right > rightBound) dom.scroll.scrollLeft += tileRect.right - rightBound;
}

function traceViewRestoreFocus() {
  const state = runTraceViewState;
  const root = state.root;
  if (!root || !root.isConnected || !state.focusKey) return;
  const active = document.activeElement;
  if (active && active !== document.body && active !== document.documentElement) return;
  let target = null;
  for (const item of root.querySelectorAll('[data-trace-focus]')) {
    if (item.dataset.traceFocus === state.focusKey) {
      target = item;
      break;
    }
  }
  if (!target && state.focusKey.startsWith('step:')) {
    target = traceViewTileForIndex(state.selectedIndex);
  }
  if (target && !target.disabled && target.isConnected) target.focus({ preventScroll: true });
}
