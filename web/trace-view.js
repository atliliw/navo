// Interactive swimlane trace shown on the Activity page. This module owns
// presentation and lazy loading only; trace-data.js builds the sequence from
// session events. User content is always written through textContent.
const TRACE_VIEW_STATUS_KEYS = {
  queued: 'Queued',
  running: 'Running',
  completed: 'Completed',
  failed: 'Failed',
  cancelled: 'Stopped',
};
const TRACE_VIEW_LANE_COLORS = ['#7db4ff', '#f0b36b', '#b293ff', '#58d3c0', '#ff8fa8', '#8bd07c'];
const TRACE_VIEW_SVG_NS = 'http://www.w3.org/2000/svg';
const runTraceViewState = {
  root: null,
  dom: null,
  docBound: false,
  observer: null,
  selectedId: '',
  loadedForId: '',
  followTask: true,
  followStep: true,
  seq: 0,
  pending: null,
  loading: false,
  error: '',
  errorId: '',
  record: null,
  traceRecord: null,
  traceRecords: [],
  summarySig: '',
  trace: null,
  status: '',
  lanes: [],
  steps: [],
  chain: [],
  chainRows: [],
  activeLeafId: '',
  chainRecordMap: new Map(),
  leafStatus: '',
  selectedSessionId: '',
  sessionsSig: '',
  laneColors: new Map(),
  workspace: '',
  chartSig: '',
  chartDirty: false,
  selectedIndex: -1,
  selectedKey: '',
  selectedLane: '',
  selectedTurn: null,
  pendingReveal: true,
  pendingScrollReset: true,
  justAttached: false,
  savedScrollLeft: 0,
  savedDetailScroll: 0,
  focusKey: '',
  locale: '',
  optionsSig: '',
  statusSig: '',
  panelSig: '',
  noticeSig: '',
  detailKey: '',
  detailText: '',
  forceFetch: false,
};

function traceViewRows() {
  return typeof list !== 'undefined' && Array.isArray(list) ? list : [];
}

function traceViewWorkspace() {
  return typeof config !== 'undefined' && config && typeof config.workspace === 'string'
    ? config.workspace
    : '';
}

// Resolve the parallel trace module at call time; the script is registered
// alongside the other classic trace scripts and may load after this file.
function traceViewParallelApi(name) {
  const root = typeof globalThis !== 'undefined' ? globalThis : null;
  return root && typeof root[name] === 'function' ? root[name] : null;
}

function traceViewIsParallelRecord(record) {
  const check = traceViewParallelApi('parallelTraceIsParallel');
  if (!check || !record) return false;
  try {
    return check(record) === true;
  } catch {
    return false;
  }
}

function traceViewChainSummaryRows(rows) {
  return (Array.isArray(rows) ? rows : []).map((row) => [
    row.id,
    row.status,
    row.updated_at_ms,
    row.parent_id,
    row.purpose,
    row.candidate_id,
    row.task,
    row.created_at_ms,
    row.lead_name,
    row.reviewer_name,
    row.workflow_name,
    row.turns,
    row.active_agent,
    row.output,
    row.error,
  ]);
}

function traceViewShortTask(value) {
  const text = String(value || '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!text) return '';
  return text.length > 42 ? text.slice(0, 41) + '…' : text;
}

function traceViewLocale() {
  return typeof en !== 'undefined' && en ? 'en' : 'zh-CN';
}

function traceViewNode(tag, cls, text, parent) {
  const item = document.createElement(tag);
  item.textContent = text || '';
  if (cls) item.className = cls;
  if (parent) parent.append(item);
  return item;
}

function traceViewButton(cls, text, parent) {
  const button = traceViewNode('button', cls, text, parent);
  button.type = 'button';
  return button;
}

function traceViewSvg(tag, attrs, parent) {
  const item = document.createElementNS(TRACE_VIEW_SVG_NS, tag);
  for (const [name, value] of Object.entries(attrs || {})) item.setAttribute(name, value);
  if (parent) parent.append(item);
  return item;
}

function traceViewHexAlpha(hex, alpha) {
  const value = String(hex || '').replace('#', '');
  if (!/^[0-9a-f]{6}$/i.test(value)) return 'rgba(125, 180, 255, ' + alpha + ')';
  const n = parseInt(value, 16);
  return (
    'rgba(' + ((n >> 16) & 255) + ', ' + ((n >> 8) & 255) + ', ' + (n & 255) + ', ' + alpha + ')'
  );
}

function traceViewLaneColor(state, id) {
  return (
    state.laneColors.get(id) || {
      color: '#8fa3c6',
      soft: 'rgba(143, 163, 198, 0.14)',
      glow: 'rgba(143, 163, 198, 0.32)',
    }
  );
}

function traceViewBuildLaneColors(lanes) {
  const map = new Map();
  lanes.forEach((lane, index) => {
    const color = TRACE_VIEW_LANE_COLORS[index % TRACE_VIEW_LANE_COLORS.length];
    map.set(lane.id, {
      color,
      soft: traceViewHexAlpha(color, 0.14),
      glow: traceViewHexAlpha(color, 0.36),
    });
  });
  return map;
}

function traceViewFormatDuration(ms) {
  if (ms == null || ms === '' || !Number.isFinite(Number(ms))) return '';
  const value = Math.max(0, Number(ms));
  if (value < 1000) return Math.round(value) + ' ms';
  if (value < 60000) {
    const seconds = value / 1000;
    return (seconds < 10 ? seconds.toFixed(1) : String(Math.round(seconds))) + ' s';
  }
  const minutes = Math.floor(value / 60000);
  const seconds = Math.round((value % 60000) / 1000);
  if (minutes < 60) return minutes + 'm ' + seconds + 's';
  return Math.floor(minutes / 60) + 'h ' + (minutes % 60) + 'm';
}

function traceViewTaskTitle(row) {
  if (!row) return '';
  let title = '';
  if (typeof runTitle === 'function' && row.task) {
    try {
      title = runTitle(row);
    } catch {
      title = row.task;
    }
  } else {
    title = row.task || '';
  }
  title = String(title || row.id || '')
    .replace(/\s+/g, ' ')
    .trim();
  return title || String(row.id || '');
}

function traceViewTaskOptionLabel(row) {
  let title = traceViewTaskTitle(row);
  // Cap long titles so runs stay distinguishable in the selector.
  if (title.length > 64) title = title.slice(0, 63) + '…';
  const hasPurposeLabel = row && row.lead_name && (row.candidate_id || row.purpose);
  if (hasPurposeLabel) {
    const purpose = String(row.purpose || '').toLowerCase();
    const prefix =
      purpose === 'diagnose'
        ? t('Diagnosis')
        : purpose === 'repair'
          ? t('Repair')
          : t('Original task');
    title = prefix + ' · ' + row.lead_name + ' · ' + title;
  }
  const stamp =
    typeof time === 'function' && row && Number.isFinite(Number(row.created_at_ms))
      ? time(Number(row.created_at_ms))
      : '';
  return stamp ? title + ' · ' + stamp : title;
}

function traceViewLatestRow(rows) {
  return rows.find((row) => row.status === 'running' || row.status === 'queued') || rows[0] || null;
}

function traceViewStepsLabel(count) {
  return format(count === 1 ? '{n} step' : '{n} steps', { n: count });
}

function traceViewSafeKind(kind) {
  return [
    'start',
    'turn',
    'message',
    'check',
    'end',
    'error',
    'queue',
    'handoff',
    'session',
  ].includes(kind)
    ? kind
    : 'turn';
}

function traceViewNumber(value) {
  if (value == null || value === '') return null;
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

function traceViewLocalizeSessionLabel(value) {
  const label = String(value || '').trim();
  if (!label) return '';
  if (label === 'Original task' || label === 'Diagnosis' || label === 'Repair') return t(label);
  return label;
}

function traceViewIsHandoffTitle(value) {
  const title = String(value || '').trim();
  if (!title) return false;
  if (/^(diagnosis|repair)\s+handoff$/i.test(title)) return true;
  if (/^missing parent session$/i.test(title)) return true;
  const keys = ['Diagnosis handoff', 'Repair handoff', 'Missing parent session'];
  return keys.some((key) => t(key) === title);
}

function traceViewSessionText(index, total, label) {
  const parts = [];
  if (index) {
    const count = Math.max(Number(total) || 0, Number(index) || 0);
    parts.push(format('Session {n} of {total}', { n: index, total: count }));
  }
  if (label) parts.push(label);
  return parts.join(' · ');
}

function traceViewFormatStepTime(step) {
  if (!step) return '';
  if (step.timeText) return step.timeText;
  if (step.timeMs == null || !Number.isFinite(Number(step.timeMs))) return '';
  if (typeof time === 'function') {
    try {
      return time(Number(step.timeMs));
    } catch {
      // Fall through to the browser formatter below.
    }
  }
  try {
    return new Date(Number(step.timeMs)).toLocaleString(
      typeof en !== 'undefined' && !en ? 'zh-CN' : 'en-GB',
      { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false },
    );
  } catch {
    return '';
  }
}

function traceViewSwitchTask(id) {
  const state = runTraceViewState;
  state.seq += 1;
  state.pending = null;
  state.selectedId = id || '';
  state.loadedForId = '';
  state.record = null;
  state.traceRecord = null;
  state.traceRecords = [];
  state.summarySig = '';
  state.trace = null;
  state.status = '';
  state.lanes = [];
  state.steps = [];
  state.chain = [];
  state.chainRows = [];
  state.activeLeafId = '';
  state.chainRecordMap = new Map();
  state.leafStatus = '';
  state.selectedSessionId = '';
  state.sessionsSig = '';
  state.laneColors = new Map();
  state.chartSig = '';
  state.chartDirty = false;
  state.error = '';
  state.errorId = '';
  state.forceFetch = false;
  state.loading = !!id;
  state.followStep = true;
  state.selectedIndex = -1;
  state.selectedKey = '';
  state.selectedLane = '';
  state.selectedTurn = null;
  state.pendingReveal = true;
  state.pendingScrollReset = true;
  state.savedScrollLeft = 0;
  state.savedDetailScroll = 0;
  state.detailKey = '';
  state.detailText = '';
  state.panelSig = '';
  state.statusSig = '';
  state.noticeSig = '';
  state.optionsSig = '';
  if (!state.focusKey.startsWith('task-')) state.focusKey = '';
}

function traceViewInitRoot() {
  const state = runTraceViewState;
  if (state.root) return;
  const root = traceViewNode('section', 'box traceBox');
  root.id = 'runTrace';
  root.setAttribute('aria-labelledby', 'traceTitle');
  root.addEventListener('focusin', (event) => {
    const target =
      event.target && event.target.closest ? event.target.closest('[data-trace-focus]') : null;
    if (target) state.focusKey = target.dataset.traceFocus || '';
  });

  const head = traceViewNode('div', 'traceHead', '', root);
  const heading = traceViewNode('div', 'traceHeading', '', head);
  const mark = traceViewNode('span', 'traceMark', '', heading);
  const markSvg = traceViewSvg(
    'svg',
    { viewBox: '0 0 24 24', width: '18', height: '18', 'aria-hidden': 'true' },
    mark,
  );
  traceViewSvg(
    'path',
    {
      d: 'M3 12h4l2.5-7 4 14 2.5-7H21',
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': '1.8',
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
    },
    markSvg,
  );
  const titles = traceViewNode('div', '', '', heading);
  const title = traceViewNode('h3', '', '', titles);
  title.id = 'traceTitle';
  const sub = traceViewNode('p', 'traceSub', '', titles);
  const status = traceViewNode('div', 'traceStatus', '', head);
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');

  const bar = traceViewNode('div', 'traceBar', '', root);
  const taskWrap = traceViewNode('label', 'traceTask', '', bar);
  const taskLabel = traceViewNode('span', 'traceBarLabel', '', taskWrap);
  const select = traceViewNode('select', 'traceSelect', '', taskWrap);
  select.dataset.traceFocus = 'task-select';
  select.onchange = traceViewOnSelectChange;
  const seg = traceViewNode('div', 'traceSeg', '', bar);
  seg.setAttribute('role', 'group');
  const followTaskBtn = traceViewButton('traceSegBtn', '', seg);
  followTaskBtn.dataset.traceFocus = 'task-follow';
  followTaskBtn.onclick = traceViewOnFollowTask;
  const pinTaskBtn = traceViewButton('traceSegBtn', '', seg);
  pinTaskBtn.dataset.traceFocus = 'task-pin';
  pinTaskBtn.onclick = traceViewOnPinTask;

  const sessions = traceViewNode('nav', 'traceSessions', '', root);
  sessions.hidden = true;

  const notice = traceViewNode('div', 'traceNotice', '', root);
  notice.hidden = true;
  notice.setAttribute('role', 'status');
  const panel = traceViewNode('div', 'tracePanel', '', root);
  panel.hidden = true;

  const chartWrap = traceViewNode('div', 'traceChartWrap', '', root);
  chartWrap.hidden = true;
  const scroll = traceViewNode('div', 'traceScroll', '', chartWrap);
  scroll.tabIndex = 0;
  scroll.dataset.traceFocus = 'scroll';
  scroll.setAttribute('role', 'region');
  const canvas = traceViewNode('div', 'traceCanvas', '', scroll);
  scroll.addEventListener(
    'scroll',
    () => {
      state.savedScrollLeft = scroll.scrollLeft;
    },
    { passive: true },
  );

  const inspector = traceViewNode('section', 'traceInspector', '', root);
  inspector.hidden = true;
  const inspectBar = traceViewNode('div', 'traceInspectBar', '', inspector);
  const inspectNav = traceViewNode('div', 'traceInspectNav', '', inspectBar);
  const prevBtn = traceViewButton('traceNavBtn', '←', inspectNav);
  prevBtn.dataset.traceFocus = 'inspect-prev';
  prevBtn.onclick = () => traceViewStepBy(-1);
  const stepCount = traceViewNode('span', 'traceStepCount', '', inspectNav);
  const nextBtn = traceViewButton('traceNavBtn', '→', inspectNav);
  nextBtn.dataset.traceFocus = 'inspect-next';
  nextBtn.onclick = () => traceViewStepBy(1);
  const followStepBtn = traceViewButton('traceFollowStep', '', inspectBar);
  followStepBtn.dataset.traceFocus = 'inspect-follow';
  followStepBtn.onclick = traceViewOnFollowStep;

  const meta = traceViewNode('div', 'traceInspectMeta', '', inspector);
  const sessionChip = traceViewNode('span', 'traceMetaChip traceSessionMeta', '', meta);
  const sessionLabel = traceViewNode('span', 'traceMetaLabel', '', sessionChip);
  const sessionValue = traceViewNode('span', 'traceMetaValue', '', sessionChip);
  sessionChip.hidden = true;
  const agentChip = traceViewNode('span', 'traceMetaChip', '', meta);
  const agentLabel = traceViewNode('span', 'traceMetaLabel', '', agentChip);
  const agentDot = traceViewNode('span', 'traceAgentDot', '', agentChip);
  const agentName = traceViewNode('span', 'traceMetaValue', '', agentChip);
  const stateChip = traceViewNode('span', 'traceMetaChip traceStateChip', '', meta);
  const stateLabel = traceViewNode('span', 'traceMetaLabel', '', stateChip);
  const stateValue = traceViewNode('span', 'traceMetaValue', '', stateChip);
  const timeChip = traceViewNode('span', 'traceMetaChip', '', meta);
  const timeLabel = traceViewNode('span', 'traceMetaLabel', '', timeChip);
  const timeValue = traceViewNode('span', 'traceMetaValue', '', timeChip);
  const turnChip = traceViewNode('span', 'traceMetaChip', '', meta);
  const turnLabel = traceViewNode('span', 'traceMetaLabel', '', turnChip);
  const turnValue = traceViewNode('span', 'traceMetaValue', '', turnChip);
  const targetLine = traceViewNode('div', 'traceTargetLine', '', inspector);
  targetLine.hidden = true;
  const targetDot = traceViewNode('span', 'traceAgentDot', '', targetLine);
  const targetText = traceViewNode('span', '', '', targetLine);
  const detail = traceViewNode('pre', 'traceDetail', '', inspector);
  detail.tabIndex = 0;
  detail.dataset.traceFocus = 'detail';
  detail.addEventListener(
    'scroll',
    () => {
      state.savedDetailScroll = detail.scrollTop;
    },
    { passive: true },
  );

  state.root = root;
  state.dom = {
    root,
    mark,
    title,
    sub,
    status,
    taskLabel,
    select,
    seg,
    followTaskBtn,
    pinTaskBtn,
    sessions,
    notice,
    panel,
    chartWrap,
    scroll,
    canvas,
    inspector,
    prevBtn,
    nextBtn,
    stepCount,
    followStepBtn,
    sessionChip,
    sessionLabel,
    sessionValue,
    agentChip,
    agentLabel,
    agentDot,
    agentName,
    stateChip,
    stateLabel,
    stateValue,
    timeChip,
    timeLabel,
    timeValue,
    turnChip,
    turnLabel,
    turnValue,
    targetLine,
    targetDot,
    targetText,
    detail,
  };

  if (typeof ResizeObserver === 'function') {
    state.observer = new ResizeObserver(() => traceViewDrawLinks());
    state.observer.observe(canvas);
  } else if (typeof window !== 'undefined') {
    window.addEventListener('resize', traceViewDrawLinks);
  }
}

function traceViewBindDocument() {
  const state = runTraceViewState;
  if (state.docBound || typeof document === 'undefined') return;
  state.docBound = true;
  document.addEventListener('focusin', (event) => {
    const root = state.root;
    if (!root || !event.target) return;
    if (event.target === document.body || event.target === document.documentElement) return;
    if (!root.contains(event.target)) state.focusKey = '';
  });
  document.addEventListener(
    'pointerdown',
    (event) => {
      const root = state.root;
      if (!root || !event.target) return;
      if (!root.contains(event.target)) {
        state.focusKey = '';
        return;
      }
      if (!event.target.closest || !event.target.closest('button, select, [tabindex]')) {
        state.focusKey = '';
      }
    },
    true,
  );
}

function traceViewUpdateStatic() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const locale = traceViewLocale();
  if (state.locale === locale) return;
  state.locale = locale;
  dom.title.textContent = t('Run trace');
  dom.sub.textContent = t('Trace the sequence of agent turns, messages, handoffs and checks.');
  dom.taskLabel.textContent = t('Task');
  dom.select.setAttribute('aria-label', t('Run trace task'));
  dom.seg.setAttribute('aria-label', t('Trace mode'));
  dom.scroll.setAttribute('aria-label', t('Execution sequence'));
  dom.inspector.setAttribute('aria-label', t('Step details'));
  dom.prevBtn.setAttribute('aria-label', t('Previous step'));
  dom.prevBtn.title = t('Previous step');
  dom.nextBtn.setAttribute('aria-label', t('Next step'));
  dom.nextBtn.title = t('Next step');
  dom.sessions.setAttribute('aria-label', t('Handoff chain'));
  dom.sessionLabel.textContent = t('Handoff chain');
  dom.agentLabel.textContent = t('Agent');
  dom.stateLabel.textContent = t('State');
  dom.timeLabel.textContent = t('Time');
  dom.turnLabel.textContent = t('Turn');
  dom.detail.setAttribute('aria-label', t('Step details'));
  // Rebuild the derived trace so translated titles and details follow the locale.
  state.trace = null;
  state.traceRecord = null;
  state.summarySig = '';
  state.optionsSig = '';
  state.statusSig = '';
  state.panelSig = '';
  state.noticeSig = '';
  state.sessionsSig = '';
  if (!state.detailText) state.detailKey = '';
  state.chartSig = '';
  state.chartDirty = state.steps.length > 0;
  traceViewUpdateControls(traceViewRows());
  if (state.steps.length && !dom.inspector.hidden) traceViewUpdateInspector();
}

function traceViewUpdateControls(rows) {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const hasRows = rows.length > 0;
  const followText = state.followTask ? t('Following latest') : t('Follow latest');
  if (dom.followTaskBtn.textContent !== followText) dom.followTaskBtn.textContent = followText;
  dom.followTaskBtn.setAttribute('aria-pressed', String(state.followTask));
  dom.followTaskBtn.classList.toggle('is-chosen', state.followTask);
  dom.followTaskBtn.disabled = !hasRows;
  dom.followTaskBtn.title = t('Follow the most recent run automatically.');
  const pinText = state.followTask ? t('Pin task') : t('Pinned');
  if (dom.pinTaskBtn.textContent !== pinText) dom.pinTaskBtn.textContent = pinText;
  dom.pinTaskBtn.setAttribute('aria-pressed', String(!state.followTask));
  dom.pinTaskBtn.classList.toggle('is-chosen', !state.followTask);
  dom.pinTaskBtn.disabled = !state.selectedId && !hasRows;
  dom.pinTaskBtn.title = t('Keep the selected run instead of following new runs.');
  dom.select.disabled = !hasRows && !state.selectedId;
  traceViewUpdateOptions(rows);
}

function traceViewUpdateOptions(rows) {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const selectedId = state.selectedId;
  const optionRows = [];
  const seen = new Set();
  if (selectedId) {
    const record = state.record && state.record.id === selectedId ? state.record : null;
    optionRows.push(rows.find((row) => row.id === selectedId) || record || { id: selectedId });
    seen.add(selectedId);
  }
  for (const row of rows) {
    if (!row || !row.id || seen.has(row.id)) continue;
    seen.add(row.id);
    optionRows.push(row);
  }
  const sig = [
    state.locale,
    selectedId,
    optionRows.map((row) => row.id + '\u0001' + traceViewTaskOptionLabel(row)).join('\u0002'),
  ].join('\u0003');
  if (sig === state.optionsSig) {
    if (selectedId && dom.select.value !== selectedId) dom.select.value = selectedId;
    return;
  }
  state.optionsSig = sig;
  dom.select.replaceChildren();
  if (!optionRows.length) {
    const option = new Option(t('No runs'), '');
    option.disabled = true;
    option.selected = true;
    dom.select.append(option);
    return;
  }
  for (const row of optionRows) {
    dom.select.append(new Option(traceViewTaskOptionLabel(row), String(row.id)));
  }
  if (selectedId) dom.select.value = selectedId;
}

function traceViewSyncFromList() {
  const state = runTraceViewState;
  const rows = traceViewRows();
  const workspace = traceViewWorkspace();
  if (state.workspace !== workspace) {
    const switchedProject = state.workspace !== '';
    state.workspace = workspace;
    if (typeof traceLoaderSyncWorkspace === 'function') traceLoaderSyncWorkspace(workspace);
    // Never keep a selected run or derived chart from another workspace.
    if (switchedProject) state.selectedId = '';
  }
  if (state.loadedForId && state.loadedForId !== state.selectedId) {
    traceViewSwitchTask(state.selectedId);
  }
  let nextId = state.selectedId;
  if (state.followTask) {
    const latest = traceViewLatestRow(rows);
    nextId = latest ? latest.id : '';
  } else if (!nextId && rows.length) {
    nextId = rows[0].id;
  } else if (nextId && rows.length && !rows.some((row) => row.id === nextId)) {
    // A pinned run removed from this workspace falls back to a visible run.
    nextId = rows[0].id;
  }
  if (nextId !== state.selectedId) traceViewSwitchTask(nextId);
  traceViewUpdateControls(rows);
}

function traceViewClosestIndex(items, index) {
  let best = items[0];
  let distance = Math.abs(best.i - index);
  for (const item of items) {
    const nextDistance = Math.abs(item.i - index);
    if (nextDistance < distance) {
      best = item;
      distance = nextDistance;
    }
  }
  return best.i;
}

function traceViewResolveIndex(key, lane, turn, index) {
  const steps = runTraceViewState.steps;
  if (!steps.length) return -1;
  if (key) {
    const exact = steps.findIndex((step) => step.key === key);
    if (exact !== -1) return exact;
  }
  if (lane) {
    const sameLane = steps
      .map((step, position) => ({ step, i: position }))
      .filter((item) => item.step.lane === lane);
    if (sameLane.length) {
      if (turn != null) {
        const sameTurn = sameLane.filter((item) => item.step.turn === turn);
        if (sameTurn.length) return traceViewClosestIndex(sameTurn, index);
      }
      return traceViewClosestIndex(sameLane, index);
    }
  }
  if (index < 0) return steps.length - 1;
  return Math.max(0, Math.min(index, steps.length - 1));
}

function traceViewPlanChain(force = false) {
  const state = runTraceViewState;
  const workspace = traceViewWorkspace();
  const rows = traceViewRows();
  return traceLoaderPlan({ workspace, rows, focusId: state.selectedId, force: !!force });
}

function traceViewApplyChainPlan(plan) {
  const state = runTraceViewState;
  const workspace = plan.workspace || traceViewWorkspace();
  const next = new Map();
  for (const [id, record] of plan.records || []) {
    if (!record) continue;
    if (workspace && record.workspace && record.workspace !== workspace) continue;
    next.set(String(id), record);
  }
  const chainRows = Array.isArray(plan.chainRows) ? plan.chainRows : [];
  const previousIds = state.chainRows.map((row) => String(row.id));
  const nextIds = chainRows.map((row) => String(row.id));
  let changed =
    previousIds.length !== nextIds.length ||
    previousIds.some((id, index) => id !== nextIds[index]) ||
    next.size !== state.chainRecordMap.size;
  if (!changed) {
    for (const [id, record] of next) {
      if (state.chainRecordMap.get(id) !== record) {
        changed = true;
        break;
      }
    }
  }
  state.chainRows = chainRows;
  state.activeLeafId = plan.activeLeafId || '';
  state.chainRecordMap = next;
  return changed;
}

function traceViewClearDerived() {
  const state = runTraceViewState;
  state.trace = null;
  state.traceRecord = null;
  state.traceRecords = [];
  state.summarySig = '';
  state.status = '';
  state.lanes = [];
  state.steps = [];
  state.chain = [];
  state.leafStatus = '';
  state.selectedSessionId = '';
  state.laneColors = new Map();
  state.chartSig = '';
  state.chartDirty = false;
  state.sessionsSig = '';
}

function traceViewPrepareData() {
  const state = runTraceViewState;
  if (!state.selectedId) {
    state.record = null;
    traceViewClearDerived();
    return;
  }
  const plan = traceViewPlanChain(false);
  traceViewApplyChainPlan(plan);
  const rows = traceViewRows();
  const chainRows = state.chainRows;
  const recordMap = state.chainRecordMap;
  const selectedRecord = recordMap.get(state.selectedId) || null;
  if (!selectedRecord || !chainRows.length) {
    state.record = null;
    traceViewClearDerived();
    return;
  }
  const recordList = [];
  for (const row of chainRows) {
    const record = recordMap.get(String(row.id));
    if (!record) {
      state.record = null;
      traceViewClearDerived();
      return;
    }
    recordList.push(record);
  }
  state.record = selectedRecord;
  const summary =
    rows.find((row) => row.id === selectedRecord.id || row.id === state.selectedId) || {};
  const summarySig = JSON.stringify([state.workspace, traceViewChainSummaryRows(chainRows)]);
  const sameRecords =
    state.traceRecords &&
    state.traceRecords.length === recordList.length &&
    recordList.every((record, index) => record === state.traceRecords[index]);
  if (
    state.trace &&
    state.traceRecord === selectedRecord &&
    state.summarySig === summarySig &&
    sameRecords
  ) {
    return;
  }
  state.traceRecord = selectedRecord;
  state.traceRecords = recordList.slice();
  state.summarySig = summarySig;
  const trace = buildTraceChain(recordList, chainRows);
  const normalized = traceViewProjectChain(trace, chainRows, recordList, {
    activeLeafId: state.activeLeafId,
    record: selectedRecord,
    summary,
  });
  const prev = {
    key: state.selectedKey,
    lane: state.selectedLane,
    turn: state.selectedTurn,
    index: state.selectedIndex,
  };
  state.trace = normalized;
  state.status = normalized.status;
  state.leafStatus = normalized.leafStatus;
  state.lanes = normalized.lanes;
  state.steps = normalized.steps;
  state.chain = normalized.chain;
  state.laneColors = traceViewBuildLaneColors(normalized.lanes);
  let nextIndex = -1;
  if (state.steps.length) {
    nextIndex = state.followStep
      ? state.steps.length - 1
      : traceViewResolveIndex(prev.key, prev.lane, prev.turn, prev.index);
  }
  const step = nextIndex >= 0 ? state.steps[nextIndex] : null;
  if (nextIndex !== prev.index || state.pendingReveal) state.pendingReveal = true;
  state.selectedIndex = nextIndex;
  state.selectedKey = step ? step.key : '';
  state.selectedLane = step ? step.lane : '';
  state.selectedTurn = step ? step.turn : null;
  state.selectedSessionId = step ? step.sessionId || '' : '';
  // Tiles only render a compact preview derived from step.detail, and previews
  // refresh in place, so keep detail out of the chart signature to avoid
  // rebuilding the chart on text-only updates; the inspector still refreshes.
  const chartSteps = normalized.steps.map((step) => ({
    lane: step.lane,
    kind: step.kind,
    title: step.title,
    durationMs: step.durationMs,
    turn: step.turn,
    live: step.live,
    failed: step.failed,
    target: step.target,
    index: step.index,
    key: step.key,
    sessionId: step.sessionId,
    sessionIndex: step.sessionIndex,
    sessionStart: step.sessionStart,
    handoff: step.handoff,
  }));
  const chartSessions = normalized.chain.map((session) => [
    session.id,
    session.index,
    session.label,
    session.status,
    session.leaf,
    session.purpose,
  ]);
  const chartSig = JSON.stringify([
    state.locale,
    state.selectedId,
    state.workspace,
    normalized.lanes,
    chartSessions,
    chartSteps,
  ]);
  if (chartSig !== state.chartSig) {
    state.chartSig = chartSig;
    state.chartDirty = true;
  }
}

function traceViewSessionIdForStep(step) {
  if (!step) return '';
  if (step.sessionId) return String(step.sessionId);
  const state = runTraceViewState;
  if (step.sessionIndex) {
    const found = state.chain.find((session) => session.index === step.sessionIndex);
    if (found) return found.id;
  }
  return '';
}

function traceViewUpdateSessionActive() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  for (const chip of dom.sessions.querySelectorAll('.traceSessionChip')) {
    const active = !!state.selectedSessionId && chip.dataset.session === state.selectedSessionId;
    chip.classList.toggle('is-active', active);
    if (active) chip.setAttribute('aria-current', 'step');
    else chip.removeAttribute('aria-current');
  }
}

function traceViewRenderSessionNav() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const sessions = Array.isArray(state.chain) ? state.chain : [];
  const sig = JSON.stringify([
    state.locale,
    sessions.map((session) => [
      session.id,
      session.index,
      session.label,
      session.status,
      session.leaf,
      session.purpose,
    ]),
  ]);
  if (sig !== state.sessionsSig) {
    state.sessionsSig = sig;
    dom.sessions.replaceChildren();
    sessions.forEach((session, position) => {
      if (position > 0) {
        const arrow = traceViewNode('span', 'traceSessionArrow', '→', dom.sessions);
        arrow.setAttribute('aria-hidden', 'true');
      }
      const statusKey = TRACE_VIEW_STATUS_KEYS[session.status] || session.status;
      const chip = traceViewButton('traceSessionChip', '', dom.sessions);
      chip.dataset.session = session.id;
      chip.dataset.traceFocus = 'session:' + session.id;
      if (session.leaf) chip.classList.add('is-leaf');
      if (session.status) chip.classList.add('st-' + session.status);
      chip.onclick = () => traceViewJumpToSession(session.id);
      const dot = traceViewNode(
        'span',
        'traceSessionDot' + (session.status ? ' st-' + session.status : ''),
        '',
        chip,
      );
      dot.setAttribute('aria-hidden', 'true');
      traceViewNode('span', 'traceSessionIndex', String(session.index), chip);
      traceViewNode('span', 'traceSessionLabel', session.label, chip);
      if (session.leaf) {
        const leaf = traceViewNode('span', 'traceSessionLeaf', '', chip);
        leaf.setAttribute('aria-hidden', 'true');
      }
      const parts = [traceViewSessionText(session.index, sessions.length, session.label)];
      if (statusKey) parts.push(t(statusKey));
      const label = parts.filter(Boolean).join(' · ');
      chip.setAttribute('aria-label', label);
      chip.title = label;
    });
  }
  dom.sessions.hidden = sessions.length === 0;
  traceViewUpdateSessionActive();
}

function traceViewJumpToSession(sessionId) {
  const state = runTraceViewState;
  if (!sessionId || !state.steps.length) return;
  // Prefer the first real turn so diagnosis/repair jumps land on their output.
  let index = state.steps.findIndex((step) => step.sessionId === sessionId && step.kind === 'turn');
  if (index === -1) {
    index = state.steps.findIndex(
      (step) =>
        step.sessionId === sessionId &&
        (step.sessionStart || step.kind === 'start' || step.kind === 'session'),
    );
  }
  if (index === -1) {
    index = state.steps.findIndex((step) => step.sessionId === sessionId && !step.handoff);
  }
  if (index === -1) index = state.steps.findIndex((step) => step.sessionId === sessionId);
  if (index === -1) return;
  traceViewSelectIndex(index, { follow: false, focusTile: false, reveal: true });
}

function traceViewTileForIndex(index) {
  const state = runTraceViewState;
  if (!state.dom || index < 0) return null;
  return state.dom.canvas.querySelector('.traceTile[data-step="' + index + '"]');
}

function traceViewSelectIndex(index, options) {
  const state = runTraceViewState;
  const step = state.steps[index];
  if (!step) return;
  state.followStep = !!options.follow;
  state.selectedIndex = index;
  state.selectedKey = step.key;
  state.selectedLane = step.lane;
  state.selectedTurn = step.turn;
  state.selectedSessionId = traceViewSessionIdForStep(step);
  traceViewUpdateSessionActive();
  traceViewApplySelection();
  traceViewUpdateInspector();
  if (options.reveal) {
    state.pendingReveal = false;
    traceViewRevealSelected();
    if (state.dom) state.savedScrollLeft = state.dom.scroll.scrollLeft;
  }
  if (options.focusTile) {
    const tile = traceViewTileForIndex(index);
    if (tile) tile.focus({ preventScroll: true });
  }
}

function traceViewStepBy(delta) {
  const state = runTraceViewState;
  if (!state.steps.length) return;
  const next = Math.max(0, Math.min(state.steps.length - 1, state.selectedIndex + delta));
  traceViewSelectIndex(next, { follow: false, focusTile: false, reveal: true });
}

function traceViewOnFollowStep() {
  const state = runTraceViewState;
  if (!state.steps.length) return;
  traceViewSelectIndex(state.steps.length - 1, {
    follow: true,
    focusTile: false,
    reveal: true,
  });
}

function traceViewOnTileClick(index) {
  traceViewSelectIndex(index, { follow: false, focusTile: false, reveal: true });
}

function traceViewTileKey(event, step) {
  const state = runTraceViewState;
  let next = null;
  if (event.key === 'ArrowRight') next = step.index + 1;
  else if (event.key === 'ArrowLeft') next = step.index - 1;
  else if (event.key === 'Home') next = 0;
  else if (event.key === 'End') next = state.steps.length - 1;
  else if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
    const laneSteps = state.steps.filter((item) => item.lane === step.lane);
    const position = laneSteps.findIndex((item) => item.index === step.index);
    const target = laneSteps[position + (event.key === 'ArrowDown' ? 1 : -1)];
    if (target) next = target.index;
  }
  if (next == null || next < 0 || next >= state.steps.length || next === step.index) return;
  event.preventDefault();
  traceViewSelectIndex(next, { follow: false, focusTile: true, reveal: true });
}

function traceViewOnRetry() {
  const state = runTraceViewState;
  if (!state.selectedId) return;
  state.error = '';
  state.errorId = '';
  state.forceFetch = true;
  state.pending = null;
  state.seq += 1;
  state.loading = true;
  state.panelSig = '';
  state.statusSig = '';
  traceViewRender();
  traceViewEnsureFetch();
}

function traceViewOnSelectChange() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const id = dom.select.value;
  state.followTask = false;
  if (id !== state.selectedId) traceViewSwitchTask(id);
  traceViewUpdateControls(traceViewRows());
  traceViewRender();
  traceViewEnsureFetch();
  traceViewRestoreFocus();
}

function traceViewOnFollowTask() {
  const state = runTraceViewState;
  const rows = traceViewRows();
  state.followTask = true;
  const latest = traceViewLatestRow(rows);
  const id = latest ? latest.id : '';
  if (id !== state.selectedId) traceViewSwitchTask(id);
  traceViewUpdateControls(rows);
  traceViewRender();
  traceViewEnsureFetch();
  traceViewRestoreFocus();
}

function traceViewOnPinTask() {
  const state = runTraceViewState;
  const rows = traceViewRows();
  state.followTask = false;
  if (!state.selectedId && rows.length) traceViewSwitchTask(rows[0].id);
  traceViewUpdateControls(rows);
  traceViewRender();
  traceViewEnsureFetch();
  traceViewRestoreFocus();
}

function traceViewRender() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom || !state.root) return;
  traceViewPrepareData();
  traceViewUpdateControls(traceViewRows());
  const record = state.record;
  const steps = state.steps;
  const rows = traceViewRows();
  const hasSelected = !!state.selectedId;
  const isError = hasSelected && state.errorId === state.selectedId && !!state.error;
  const parallel = !!record && traceViewIsParallelRecord(record);
  let mode = 'chart';
  if (isError) mode = 'error';
  else if (!record) mode = hasSelected ? 'loading' : 'empty';
  else if (parallel) mode = 'parallel';
  else if (!steps.length) mode = 'noSteps';
  const chartVisible = mode === 'chart' || mode === 'parallel';
  const wasChartVisible = !dom.chartWrap.hidden;
  dom.panel.hidden = chartVisible;
  dom.chartWrap.hidden = !chartVisible;
  dom.inspector.hidden = mode !== 'chart';
  dom.notice.hidden = true;
  if (mode === 'parallel') {
    dom.sessions.hidden = true;
    state.noticeSig = '';
    dom.notice.textContent = '';
    // The sequential canvas is replaced by the fork/join chart; force a full
    // rebuild when a sequential run is selected again.
    state.chartDirty = true;
    if (state.pendingReveal) state.pendingReveal = false;
    let failure = '';
    const renderParallel = traceViewParallelApi('parallelTraceRender');
    if (!renderParallel) {
      failure = t('Could not render parallel trace.');
    } else {
      try {
        if (!renderParallel(dom.canvas, record, { now: Date.now() })) {
          failure = t('Could not render parallel trace.');
        }
      } catch (error) {
        failure = (error && error.message) || t('Could not render parallel trace.');
      }
    }
    if (failure) {
      dom.notice.hidden = false;
      dom.notice.className = 'traceNotice st-failed';
      dom.notice.textContent = failure;
    }
    traceViewUpdateStatus();
    traceViewRestoreFocus();
    state.justAttached = false;
    return;
  }
  if (chartVisible) {
    traceViewRenderSessionNav();
    const status = String(state.trace?.status || record.status || '').toLowerCase();
    let note = '';
    if (status === 'completed') note = t('Run completed. Select a step to review what happened.');
    else if (status === 'failed') {
      note = record.error
        ? t('Run failed. Select the failed step to inspect the error.')
        : t('Run failed. Review the steps below for details.');
    } else if (status === 'cancelled') note = t('Run stopped before completion.');
    if (note) {
      dom.notice.hidden = false;
      const noticeClass = 'traceNotice st-' + status;
      if (dom.notice.className !== noticeClass) dom.notice.className = noticeClass;
      const noticeSig = state.locale + '~' + note + '~' + status;
      if (state.noticeSig !== noticeSig) {
        dom.notice.textContent = note;
        state.noticeSig = noticeSig;
      }
    } else {
      state.noticeSig = '';
      dom.notice.textContent = '';
    }
    if (!state.justAttached && wasChartVisible) {
      state.savedScrollLeft = dom.scroll.scrollLeft;
    }
    const rebuilt = state.chartDirty || !dom.canvas.querySelector('.traceRow');
    if (rebuilt) {
      traceViewRebuildChart();
      state.chartDirty = false;
    }
    traceViewUpdateTilePreviews();
    traceViewApplySelection();
    traceViewUpdateInspector();
    if (state.pendingReveal) {
      state.pendingReveal = false;
      traceViewRevealSelected();
      state.savedScrollLeft = dom.scroll.scrollLeft;
    } else if (state.justAttached || rebuilt || !wasChartVisible) {
      dom.scroll.scrollLeft = state.savedScrollLeft;
    }
    if (state.justAttached || !wasChartVisible) dom.detail.scrollTop = state.savedDetailScroll;
  } else {
    state.noticeSig = '';
    dom.sessions.hidden = true;
    traceViewShowPanel(mode, record, state.error);
    state.chartDirty = false;
  }
  traceViewUpdateStatus();
  traceViewRestoreFocus();
  state.justAttached = false;
}

function traceViewEnsureFetch() {
  const state = runTraceViewState;
  const id = state.selectedId;
  if (!id) return;
  if (state.errorId === id && state.error) return;
  const workspace = traceViewWorkspace();
  const plan = traceViewPlanChain(state.forceFetch);
  const seq = state.seq;
  if (!plan.missing.length) {
    state.forceFetch = false;
    state.loading = false;
    if (plan.ready) state.loadedForId = id;
    return;
  }
  state.forceFetch = false;
  if (state.pending && state.pending.id === id && state.pending.seq === seq) return;
  state.pending = { id, seq };
  state.loading = true;
  if (typeof traceLoaderFetchMissing !== 'function') {
    state.pending = null;
    state.loading = false;
    return;
  }
  traceLoaderFetchMissing(workspace, plan.missing)
    .then(({ failed }) => {
      if (state.pending && state.pending.id === id && state.pending.seq === seq) {
        state.pending = null;
      }
      if (seq !== state.seq || state.selectedId !== id || traceViewWorkspace() !== workspace) {
        return;
      }
      if (failed) throw failed.error;
      state.loading = false;
      state.error = '';
      state.errorId = '';
      state.loadedForId = id;
      traceViewRender();
    })
    .catch((error) => {
      if (state.pending && state.pending.id === id && state.pending.seq === seq) {
        state.pending = null;
      }
      if (seq !== state.seq || state.selectedId !== id || traceViewWorkspace() !== workspace) {
        return;
      }
      state.loading = false;
      state.error = error || new Error(t('Could not load trace.'));
      state.errorId = id;
      state.panelSig = '';
      traceViewRender();
    });
}

function renderRunTrace(parent) {
  if (!parent) return;
  const state = runTraceViewState;
  traceViewInitRoot();
  const root = state.root;
  const moved = root.parentNode !== parent;
  const pagehead = parent.querySelector('.pagehead');
  const anchor = pagehead ? pagehead.nextElementSibling : parent.firstElementChild;
  if (moved || anchor !== root) {
    if (pagehead) pagehead.after(root);
    else parent.append(root);
  }
  if (moved) state.justAttached = true;
  traceViewBindDocument();
  traceViewUpdateStatic();
  traceViewSyncFromList();
  traceViewRender();
  traceViewEnsureFetch();
}

function syncRunTrace() {
  const state = runTraceViewState;
  if (!state.root || !state.root.isConnected) return;
  if (typeof page !== 'undefined' && page !== 'monitor') return;
  traceViewSyncFromList();
  traceViewRender();
  traceViewEnsureFetch();
}

function openRunTrace(id) {
  if (!id) return;
  const state = runTraceViewState;
  state.followTask = false;
  traceViewSwitchTask(id);
  // Explicitly select the trace view before opening Activity so the dashboard
  // default cannot hide the requested run, then reset the page scroll.
  if (typeof setMonitorView === 'function') setMonitorView('trace');
  const tab = typeof el === 'function' ? el('tab-monitor') : null;
  if (tab) tab.click();
  if (typeof manager !== 'undefined' && manager) manager.scrollTop = 0;
}
