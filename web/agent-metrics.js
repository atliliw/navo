// Per-agent usage dashboard for the Activity page. One lightweight request
// supplies every agent, session summary and task outcome; charts are built
// locally from those summaries without per-agent or per-session fetches.
const AGENT_METRICS_RANGES = [7, 14, 30];
const AGENT_METRICS_METRICS = ['tokens', 'calls', 'turns'];
// Categorical slots are ordered for color-vision separation on the dark
// panel surface; agents keep their slot by stable id rather than rank.
const AGENT_METRICS_COLORS = ['#338ced', '#e76624', '#00a888', '#d28e05', '#e24d8b', '#0aac23'];
const AGENT_METRICS_OTHER_COLOR = '#8fa3c6';
const AGENT_METRICS_OTHER_ID = '__other__';
const AGENT_METRICS_INPUT_COLOR = '#338ced';
const AGENT_METRICS_OUTPUT_COLOR = '#e76624';
const AGENT_METRICS_MAX_SERIES = AGENT_METRICS_COLORS.length;

const agentMetricsState = {
  root: null,
  data: null,
  dataKey: '',
  failedKey: '',
  fetchingKey: '',
  loading: false,
  error: null,
  request: 0,
  range: 14,
  metric: 'tokens',
  tooltip: null,
  openAgents: new Set(),
};

function agentMetricsNumber(value) {
  const number = Number(value);
  return Number.isFinite(number) && number > 0 ? number : 0;
}

function agentMetricsDayKey(ms) {
  const date = new Date(Number(ms) || 0);
  if (Number.isNaN(date.getTime())) return '';
  const month = String(date.getMonth() + 1).padStart(2, '0');
  const day = String(date.getDate()).padStart(2, '0');
  return date.getFullYear() + '-' + month + '-' + day;
}

function agentMetricsSinceMs(days, now = new Date()) {
  const count = Number(days) || 0;
  const start = new Date(now.getTime());
  start.setHours(0, 0, 0, 0);
  start.setDate(start.getDate() - Math.max(0, count - 1));
  return start.getTime();
}

function agentMetricsRequestUrl(days, now = new Date()) {
  return 'agent-metrics?since_ms=' + encodeURIComponent(agentMetricsSinceMs(days, now));
}

function agentMetricsDaySeries(days, now = new Date()) {
  const count = Math.max(1, Math.round(Number(days) || 0));
  const start = new Date(now.getTime());
  start.setHours(0, 0, 0, 0);
  start.setDate(start.getDate() - (count - 1));
  const series = [];
  for (let index = 0; index < count; index += 1) {
    const date = new Date(start.getTime());
    date.setDate(start.getDate() + index);
    series.push({
      key: agentMetricsDayKey(date.getTime()),
      date,
      short: date.getMonth() + 1 + '/' + date.getDate(),
    });
  }
  return series;
}

function agentMetricsNormalize(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const seenAgents = new Set();
  const agents = [];
  for (const item of Array.isArray(source.agents) ? source.agents : []) {
    if (!item || typeof item !== 'object') continue;
    const id = typeof item.id === 'string' ? item.id.trim() : '';
    if (!id || seenAgents.has(id)) continue;
    seenAgents.add(id);
    const seenSessions = new Set();
    const sessions = [];
    for (const row of Array.isArray(item.session_metrics) ? item.session_metrics : []) {
      if (!row || typeof row !== 'object') continue;
      const sessionId = typeof row.id === 'string' ? row.id : '';
      if (!sessionId || seenSessions.has(sessionId)) continue;
      seenSessions.add(sessionId);
      sessions.push({ ...row, id: sessionId });
    }
    sessions.sort((left, right) => {
      const created = Number(right.created_at_ms || 0) - Number(left.created_at_ms || 0);
      if (created !== 0) return created;
      return String(left.id).localeCompare(String(right.id));
    });
    agents.push({
      ...item,
      id,
      name: typeof item.name === 'string' && item.name ? item.name : id,
      engine: typeof item.engine === 'string' && item.engine ? item.engine : '',
      sessions: sessions.length || agentMetricsNumber(item.sessions),
      turns: agentMetricsNumber(item.turns),
      unfinished_turns: agentMetricsNumber(item.unfinished_turns),
      turn_ms: agentMetricsNumber(item.turn_ms),
      avg_turn_ms: item.avg_turn_ms == null ? null : agentMetricsNumber(item.avg_turn_ms),
      calls: agentMetricsNumber(item.calls),
      call_ms: agentMetricsNumber(item.call_ms),
      avg_call_ms: item.avg_call_ms == null ? null : agentMetricsNumber(item.avg_call_ms),
      input_tokens: agentMetricsNumber(item.input_tokens),
      output_tokens: agentMetricsNumber(item.output_tokens),
      missing_calls: agentMetricsNumber(item.missing_calls),
      completed_tasks: agentMetricsNumber(item.completed_tasks),
      failed_tasks: agentMetricsNumber(item.failed_tasks),
      cancelled_tasks: agentMetricsNumber(item.cancelled_tasks),
      finished_tasks: agentMetricsNumber(item.finished_tasks),
      legacy_sessions: agentMetricsNumber(item.legacy_sessions),
      session_metrics: sessions,
    });
  }
  agents.sort((left, right) => left.id.localeCompare(right.id));
  const taskSource = source.tasks && typeof source.tasks === 'object' ? source.tasks : {};
  const completed = agentMetricsNumber(taskSource.completed);
  const failed = agentMetricsNumber(taskSource.failed);
  const cancelled = agentMetricsNumber(taskSource.cancelled);
  const finished = completed + failed + cancelled;
  const coverageSource =
    source.coverage && typeof source.coverage === 'object' ? source.coverage : {};
  return {
    since_ms: agentMetricsNumber(source.since_ms),
    generated_at_ms: agentMetricsNumber(source.generated_at_ms),
    agents,
    tasks: {
      total: agentMetricsNumber(taskSource.total),
      completed,
      failed,
      cancelled,
      running: agentMetricsNumber(taskSource.running),
      queued: agentMetricsNumber(taskSource.queued),
      finished,
      task_success_rate: agentMetricsTaskRate(completed, finished),
    },
    coverage: {
      sessions_total: agentMetricsNumber(coverageSource.sessions_total),
      sessions_included: agentMetricsNumber(coverageSource.sessions_included),
      legacy_sessions: agentMetricsNumber(coverageSource.legacy_sessions),
      calls: agentMetricsNumber(coverageSource.calls),
      missing_calls: agentMetricsNumber(coverageSource.missing_calls),
    },
  };
}

function agentMetricsTaskRate(completed, finished) {
  const done = agentMetricsNumber(finished);
  if (!done) return null;
  return agentMetricsNumber(completed) / done;
}

function agentMetricsPercent(completed, finished) {
  const rate = agentMetricsTaskRate(completed, finished);
  if (rate == null) return null;
  return Math.round(rate * 100) + '%';
}

function agentMetricsColorMap(agents) {
  const sorted = [...agents].sort((left, right) => left.id.localeCompare(right.id));
  const map = new Map();
  sorted.forEach((agent, index) => {
    map.set(
      agent.id,
      index < AGENT_METRICS_MAX_SERIES ? AGENT_METRICS_COLORS[index] : AGENT_METRICS_OTHER_COLOR,
    );
  });
  return map;
}

function agentMetricsMetricValue(session, metric) {
  if (!session || typeof session !== 'object') return 0;
  if (metric === 'calls') return agentMetricsNumber(session.calls);
  if (metric === 'turns') return agentMetricsNumber(session.turns);
  return agentMetricsNumber(session.input_tokens) + agentMetricsNumber(session.output_tokens);
}

function agentMetricsTrendModel(data, days, metric = 'tokens', now = new Date()) {
  const normalized = data && Array.isArray(data.agents) ? data : agentMetricsNormalize(data);
  const selected = AGENT_METRICS_METRICS.includes(metric) ? metric : 'tokens';
  const colors = agentMetricsColorMap(normalized.agents);
  const buckets = agentMetricsDaySeries(days, now);
  const indexByKey = new Map(buckets.map((bucket, index) => [bucket.key, index]));
  const dayValues = buckets.map(() => ({}));
  const dayTotals = buckets.map(() => 0);
  const totals = new Map();
  const foldedIds = new Set();
  normalized.agents.forEach((agent, index) => {
    if (index >= AGENT_METRICS_MAX_SERIES) foldedIds.add(agent.id);
  });
  const seenSessions = new Set();
  for (const agent of normalized.agents) {
    const targetId = foldedIds.has(agent.id) ? AGENT_METRICS_OTHER_ID : agent.id;
    for (const session of Array.isArray(agent.session_metrics) ? agent.session_metrics : []) {
      if (!session || !session.id) continue;
      const uniqueKey = agent.id + '\u0000' + session.id;
      if (seenSessions.has(uniqueKey)) continue;
      seenSessions.add(uniqueKey);
      const dayIndex = indexByKey.get(agentMetricsDayKey(session.created_at_ms));
      if (dayIndex === undefined) continue;
      const value = agentMetricsMetricValue(session, selected);
      if (!value) continue;
      dayValues[dayIndex][targetId] = (dayValues[dayIndex][targetId] || 0) + value;
      dayTotals[dayIndex] += value;
      totals.set(targetId, (totals.get(targetId) || 0) + value);
    }
  }
  const series = [];
  normalized.agents.forEach((agent, index) => {
    if (index >= AGENT_METRICS_MAX_SERIES) return;
    const total = totals.get(agent.id) || 0;
    if (total > 0) {
      series.push({
        id: agent.id,
        name: agent.name,
        color: colors.get(agent.id) || AGENT_METRICS_OTHER_COLOR,
        folded: false,
        total,
      });
    }
  });
  if (totals.get(AGENT_METRICS_OTHER_ID) > 0) {
    series.push({
      id: AGENT_METRICS_OTHER_ID,
      name: 'Other',
      color: AGENT_METRICS_OTHER_COLOR,
      folded: true,
      total: totals.get(AGENT_METRICS_OTHER_ID),
    });
  }
  const modelDays = buckets.map((bucket, index) => ({
    ...bucket,
    values: dayValues[index],
    total: dayTotals[index],
  }));
  const max = Math.max(0, ...dayTotals);
  return {
    metric: selected,
    days: modelDays,
    series,
    totals,
    colors,
    max,
    hasActivity: max > 0,
  };
}

function agentMetricsComparisonModel(data) {
  const normalized = data && Array.isArray(data.agents) ? data : agentMetricsNormalize(data);
  const colors = agentMetricsColorMap(normalized.agents);
  const rows = normalized.agents.map((agent) => {
    const inputTokens = agentMetricsNumber(agent.input_tokens);
    const outputTokens = agentMetricsNumber(agent.output_tokens);
    return {
      id: agent.id,
      name: agent.name,
      engine: agent.engine,
      calls: agentMetricsNumber(agent.calls),
      turns: agentMetricsNumber(agent.turns),
      inputTokens,
      outputTokens,
      total: inputTokens + outputTokens,
      color: colors.get(agent.id) || AGENT_METRICS_OTHER_COLOR,
    };
  });
  rows.sort((left, right) => {
    if (right.total !== left.total) return right.total - left.total;
    if (right.turns !== left.turns) return right.turns - left.turns;
    return left.name.localeCompare(right.name);
  });
  const max = Math.max(0, ...rows.map((row) => row.total));
  return { rows, max, hasActivity: max > 0 };
}

function agentMetricsTotals(agents) {
  const list = Array.isArray(agents) ? agents : [];
  const totals = {
    sessions: 0,
    turns: 0,
    unfinishedTurns: 0,
    turnMs: 0,
    calls: 0,
    callMs: 0,
    inputTokens: 0,
    outputTokens: 0,
    missingCalls: 0,
    completedTasks: 0,
    failedTasks: 0,
    cancelledTasks: 0,
    finishedTasks: 0,
    avgTurnMs: null,
    avgCallMs: null,
  };
  for (const agent of list) {
    totals.sessions += agentMetricsNumber(agent.sessions);
    totals.turns += agentMetricsNumber(agent.turns);
    totals.unfinishedTurns += agentMetricsNumber(agent.unfinished_turns);
    totals.turnMs += agentMetricsNumber(agent.turn_ms);
    totals.calls += agentMetricsNumber(agent.calls);
    totals.callMs += agentMetricsNumber(agent.call_ms);
    totals.inputTokens += agentMetricsNumber(agent.input_tokens);
    totals.outputTokens += agentMetricsNumber(agent.output_tokens);
    totals.missingCalls += agentMetricsNumber(agent.missing_calls);
    totals.completedTasks += agentMetricsNumber(agent.completed_tasks);
    totals.failedTasks += agentMetricsNumber(agent.failed_tasks);
    totals.cancelledTasks += agentMetricsNumber(agent.cancelled_tasks);
    totals.finishedTasks += agentMetricsNumber(agent.finished_tasks);
  }
  totals.avgTurnMs = totals.turns > 0 ? Math.round(totals.turnMs / totals.turns) : null;
  totals.avgCallMs = totals.calls > 0 ? Math.round(totals.callMs / totals.calls) : null;
  return totals;
}

function agentMetricsNiceMax(value) {
  const number = Number(value);
  if (!Number.isFinite(number) || number <= 0) return 1;
  const exponent = Math.floor(Math.log10(number));
  const fraction = number / 10 ** exponent;
  const nice = fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10;
  return nice * 10 ** exponent;
}

function agentMetricsCompact(value) {
  const number = Math.max(0, Number(value) || 0);
  if (number < 1000) return String(Math.round(number));
  if (number < 1_000_000) {
    return (number / 1000).toFixed(number < 10_000 ? 1 : 0).replace(/\.0$/, '') + 'k';
  }
  if (number < 1_000_000_000) {
    return (number / 1_000_000).toFixed(number < 10_000_000 ? 1 : 0).replace(/\.0$/, '') + 'M';
  }
  return (number / 1_000_000_000).toFixed(1).replace(/\.0$/, '') + 'B';
}

function agentMetricsFormatDuration(ms) {
  if (ms == null || ms === '' || !Number.isFinite(Number(ms))) return '—';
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

function agentMetricsNode(tag, cls, text, parent) {
  const item = document.createElement(tag);
  if (cls) item.className = cls;
  if (text != null) item.textContent = String(text);
  if (parent) parent.append(item);
  return item;
}

function agentMetricsDot(color, parent) {
  const dot = agentMetricsNode('i', 'amDot', '', parent);
  dot.style.background = color;
  return dot;
}

// Localize known engine display names (for example "Custom API") while
// leaving profile names and brand names untouched.
function agentMetricsEngineLabel(engine) {
  const name = typeof profileEngineName === 'function' ? profileEngineName(engine) : engine || '';
  if (!name || (engine !== 'api' && name !== 'Custom API')) return name;
  if (typeof t !== 'function') return name;
  try {
    const value = t(name);
    return typeof value === 'string' && value ? value : name;
  } catch {
    return name;
  }
}

function agentMetricsListSignature() {
  const rows = typeof list !== 'undefined' && Array.isArray(list) ? list : [];
  const workspace =
    typeof config !== 'undefined' && config && typeof config.workspace === 'string'
      ? config.workspace
      : '';
  return JSON.stringify([
    workspace,
    rows.map((row) => [
      row.id,
      row.status,
      row.turns,
      row.usage,
      row.budget?.calls,
      row.budget?.reported_tokens,
      row.budget?.missing_usage,
    ]),
  ]);
}

function agentMetricsRequestKey() {
  return agentMetricsListSignature() + '|' + agentMetricsSinceMs(agentMetricsState.range);
}

function agentMetricsEnsureRoot(parent) {
  const pagehead = parent.querySelector('.pagehead');
  let root = parent.querySelector(':scope > .agentMetrics');
  if (!root) {
    root = document.createElement('section');
    root.id = 'agentMetrics';
    root.className = 'agentMetrics';
    root.setAttribute('aria-labelledby', 'agentMetricsTitle');
    if (pagehead) pagehead.after(root);
    else parent.prepend(root);
  }
  agentMetricsState.root = root;
  return root;
}

function agentMetricsEnsureData(force = false) {
  const key = agentMetricsRequestKey();
  if (!force && agentMetricsState.dataKey === key && agentMetricsState.data) return;
  if (!force && agentMetricsState.failedKey === key && agentMetricsState.error) return;
  if (!force && agentMetricsState.fetchingKey === key) return;
  const request = ++agentMetricsState.request;
  agentMetricsState.fetchingKey = key;
  agentMetricsState.failedKey = '';
  agentMetricsState.loading = true;
  agentMetricsState.error = null;
  if (agentMetricsState.dataKey !== key) {
    agentMetricsState.data = null;
    agentMetricsState.dataKey = '';
  }
  agentMetricsPaint();
  api(agentMetricsRequestUrl(agentMetricsState.range))
    .then((raw) => {
      if (request !== agentMetricsState.request) return;
      agentMetricsState.data = agentMetricsNormalize(raw);
      agentMetricsState.dataKey = key;
      agentMetricsState.fetchingKey = '';
      agentMetricsState.loading = false;
      agentMetricsState.error = null;
      agentMetricsPaint();
    })
    .catch((error) => {
      if (request !== agentMetricsState.request) return;
      agentMetricsState.fetchingKey = '';
      agentMetricsState.loading = false;
      agentMetricsState.failedKey = key;
      agentMetricsState.error = error || new Error(t('Could not load agent usage.'));
      agentMetricsPaint();
    });
}

function renderAgentMetrics(parent) {
  if (!parent) return;
  agentMetricsEnsureRoot(parent);
  agentMetricsPaint();
  agentMetricsEnsureData(false);
}

function syncAgentMetrics() {
  if (typeof page !== 'undefined' && page !== 'monitor') return;
  const state = agentMetricsState;
  if (!state.root || !state.root.isConnected) return;
  agentMetricsEnsureData(false);
}

function agentMetricsRenderHeader(root) {
  const state = agentMetricsState;
  const head = agentMetricsNode('header', 'amHead', '', root);
  const heading = agentMetricsNode('div', 'amHeading', '', head);
  const mark = agentMetricsNode('span', 'amMark', '', heading);
  mark.innerHTML = typeof icon === 'function' ? icon('monitor', 18) : '';
  const text = agentMetricsNode('div', '', '', heading);
  const title = agentMetricsNode('h3', '', t('Agent usage'), text);
  title.id = 'agentMetricsTitle';
  agentMetricsNode(
    'p',
    'amSub',
    t('Per-agent reported tokens, calls, turn time and task outcomes from recorded runs.'),
    text,
  );
  const controls = agentMetricsNode('div', 'amControls', '', head);
  const rangeGroup = agentMetricsNode('div', 'amSegmented', '', controls);
  rangeGroup.setAttribute('role', 'group');
  rangeGroup.setAttribute('aria-label', t('Time range'));
  for (const days of AGENT_METRICS_RANGES) {
    const button = agentMetricsNode(
      'button',
      'amSegBtn' + (state.range === days ? ' chosen' : ''),
      format('{n} days', { n: days }),
      rangeGroup,
    );
    button.type = 'button';
    button.setAttribute('aria-pressed', String(state.range === days));
    button.onclick = () => {
      if (state.range === days) return;
      state.range = days;
      state.data = null;
      state.dataKey = '';
      state.error = null;
      state.failedKey = '';
      agentMetricsEnsureData(false);
    };
  }
  const refresh = agentMetricsNode('button', 'amRefresh', t('Refresh'), controls);
  refresh.type = 'button';
  if (typeof icon === 'function') refresh.insertAdjacentHTML('afterbegin', icon('refresh', 15));
  refresh.disabled = state.loading;
  refresh.onclick = () => agentMetricsEnsureData(true);
}

function agentMetricsRenderLoading(root) {
  const box = agentMetricsNode('div', 'amState amLoading', '', root);
  box.setAttribute('role', 'status');
  agentMetricsNode('span', 'amSpinner', '', box);
  agentMetricsNode('span', '', t('Loading agent usage…'), box);
}

function agentMetricsRenderError(root, error) {
  const box = agentMetricsNode('div', 'amState amError', '', root);
  box.setAttribute('role', 'alert');
  agentMetricsNode('strong', '', error?.message || t('Could not load agent usage.'), box);
  const retry = agentMetricsNode('button', 'subtle', t('Try again'), box);
  retry.type = 'button';
  retry.onclick = () => agentMetricsEnsureData(true);
}

function agentMetricsRenderEmpty(root) {
  const box = agentMetricsNode('div', 'amState amEmptyState', '', root);
  agentMetricsNode('strong', '', t('No agent activity in this range'), box);
  agentMetricsNode(
    'p',
    '',
    t('Run a task to see per-agent usage, or choose a longer time range.'),
    box,
  );
}

function agentMetricsRenderNotices(root, data, includeEmpty = false) {
  const notes = [];
  if (data.coverage.missing_calls > 0) {
    notes.push(
      format(
        'Missing data: {n} call(s) did not report usage. Token totals include reported values only.',
        { n: metric(data.coverage.missing_calls) },
      ),
    );
  }
  if (data.coverage.legacy_sessions > 0) {
    notes.push(
      format(
        '{n} legacy session(s) only have combined totals and are excluded from per-agent token totals.',
        { n: metric(data.coverage.legacy_sessions) },
      ),
    );
  }
  if (!notes.length) return;
  if (!includeEmpty && !data.agents.length) return;
  const box = agentMetricsNode('div', 'amNotices', '', root);
  box.setAttribute('role', 'status');
  for (const note of notes) agentMetricsNode('p', 'amNotice', note, box);
}

function agentMetricsKpi(parent, caption, value, detail, warn = false, title = '') {
  const card = agentMetricsNode('div', 'amKpi' + (warn ? ' warn' : ''), '', parent);
  if (title) card.title = title;
  agentMetricsNode('span', 'amKpiLabel', caption, card);
  agentMetricsNode('b', '', value, card);
  agentMetricsNode('span', 'amKpiDetail', detail, card);
}

function agentMetricsRenderKpis(root, data) {
  const totals = agentMetricsTotals(data.agents);
  const tasks = data.tasks;
  const grid = agentMetricsNode('div', 'amKpis', '', root);
  const definition = t(
    'Task completion = completed tasks ÷ completed, failed and stopped tasks where an agent participated. It reflects task outcomes, not individual agent success.',
  );
  const totalTokens = totals.inputTokens + totals.outputTokens;
  agentMetricsKpi(
    grid,
    t('Reported tokens'),
    metric(totalTokens),
    format('Input {n}', { n: metric(totals.inputTokens) }) +
      ' · ' +
      format('Output {n}', { n: metric(totals.outputTokens) }),
  );
  const callDetail =
    totals.calls === 0
      ? t('No calls recorded')
      : totals.missingCalls > 0
        ? format('{n} missing usage', { n: metric(totals.missingCalls) })
        : t('All calls reported usage');
  agentMetricsKpi(
    grid,
    t('Agent calls'),
    metric(totals.calls),
    callDetail,
    totals.missingCalls > 0,
  );
  const turnParts = [];
  if (totals.turns > 0) turnParts.push(format('{n} finished turns', { n: metric(totals.turns) }));
  if (totals.unfinishedTurns > 0)
    turnParts.push(format('{n} unfinished', { n: metric(totals.unfinishedTurns) }));
  agentMetricsKpi(
    grid,
    t('Avg turn time'),
    totals.avgTurnMs == null ? '—' : agentMetricsFormatDuration(totals.avgTurnMs),
    turnParts.join(' · ') || t('No finished turns in this range'),
  );
  const rate = agentMetricsPercent(tasks.completed, tasks.finished);
  agentMetricsKpi(
    grid,
    t('Task completion'),
    rate || '—',
    tasks.finished > 0
      ? format('{completed}/{finished} finished tasks', {
          completed: metric(tasks.completed),
          finished: metric(tasks.finished),
        })
      : t('No finished tasks in this range'),
    false,
    definition,
  );
  agentMetricsNode('p', 'amDefinition', definition, root);
}

function agentMetricsMetricName(metricKey) {
  if (metricKey === 'calls') return t('Calls');
  if (metricKey === 'turns') return t('Turns');
  return t('Reported tokens');
}

function agentMetricsRenderTrend(root, data) {
  const state = agentMetricsState;
  const panel = agentMetricsNode('section', 'amPanel amTrendPanel', '', root);
  const head = agentMetricsNode('div', 'amPanelHead', '', panel);
  const heading = agentMetricsNode('div', '', '', head);
  agentMetricsNode('h4', '', t('Activity trend'), heading);
  agentMetricsNode(
    'p',
    'amPanelSub',
    format('Last {n} days by start date', { n: state.range }),
    heading,
  );
  const metricGroup = agentMetricsNode('div', 'amSegmented amSegSmall', '', head);
  metricGroup.setAttribute('role', 'group');
  metricGroup.setAttribute('aria-label', t('Trend metric'));
  for (const metricKey of AGENT_METRICS_METRICS) {
    const button = agentMetricsNode(
      'button',
      'amSegBtn' + (state.metric === metricKey ? ' chosen' : ''),
      agentMetricsMetricName(metricKey),
      metricGroup,
    );
    button.type = 'button';
    button.setAttribute('aria-pressed', String(state.metric === metricKey));
    button.onclick = () => {
      if (state.metric === metricKey) return;
      state.metric = metricKey;
      agentMetricsPaint();
    };
  }
  const model = agentMetricsTrendModel(data, state.range, state.metric);
  const legend = agentMetricsNode('div', 'amLegend', '', panel);
  for (const series of model.series) {
    const item = agentMetricsNode('span', 'amLegendItem', '', legend);
    agentMetricsDot(series.color, item);
    agentMetricsNode('span', '', series.folded ? t('Other') : series.name, item);
  }
  if (!model.hasActivity) {
    const message =
      state.metric === 'tokens'
        ? t('No reported tokens in this range. Try Calls or Turns.')
        : state.metric === 'calls'
          ? t('No agent calls in this range.')
          : t('No finished turns in this range.');
    agentMetricsNode('p', 'amEmptySmall', message, panel);
    return;
  }
  const niceMax = agentMetricsNiceMax(model.max);
  const chart = agentMetricsNode('div', 'amTrendChart', '', panel);
  const yAxis = agentMetricsNode('div', 'amYAxis', '', chart);
  yAxis.setAttribute('aria-hidden', 'true');
  agentMetricsNode('span', '', agentMetricsCompact(niceMax), yAxis);
  agentMetricsNode('span', '', agentMetricsCompact(niceMax / 2), yAxis);
  agentMetricsNode('span', '', '0', yAxis);
  const plot = agentMetricsNode('div', 'amPlot', '', chart);
  const grid = agentMetricsNode('div', 'amGrid', '', plot);
  grid.setAttribute('aria-hidden', 'true');
  for (let index = 0; index < 3; index += 1) agentMetricsNode('i', '', '', grid);
  const columns = agentMetricsNode('div', 'amCols', '', plot);
  const tooltip = agentMetricsNode('div', 'amTooltip', '', plot);
  tooltip.hidden = true;
  tooltip.setAttribute('role', 'status');
  state.tooltip = tooltip;
  const xAxis = agentMetricsNode('div', 'amXAxis', '', chart);
  xAxis.setAttribute('aria-hidden', 'true');
  const step = state.range <= 7 ? 1 : state.range <= 14 ? 2 : 5;
  model.days.forEach((day, index) => {
    const column = agentMetricsNode('div', 'amDay', '', columns);
    column.dataset.day = day.key;
    if (day.total > 0) {
      column.tabIndex = 0;
      column.setAttribute('role', 'img');
      column.setAttribute(
        'aria-label',
        agentMetricsDayLabel(day) +
          ' · ' +
          agentMetricsMetricName(state.metric) +
          ' ' +
          metric(day.total),
      );
    } else {
      column.tabIndex = -1;
      column.setAttribute('aria-hidden', 'true');
    }
    if (day.total > 0) {
      const stack = agentMetricsNode('div', 'amStack', '', column);
      stack.style.height = Math.max(3, (day.total / niceMax) * 100) + '%';
      for (const series of model.series) {
        const value = day.values[series.id] || 0;
        if (!value) continue;
        const segment = agentMetricsNode('span', 'amSeg', '', stack);
        segment.style.flexGrow = String(value);
        segment.style.background = series.color;
      }
    }
    const showLabel = (model.days.length - 1 - index) % step === 0;
    agentMetricsNode('span', 'amDayLabel', showLabel ? day.short : '', xAxis);
    const show = () => agentMetricsShowTooltip(tooltip, plot, column, day, model, state.metric);
    const hide = () => {
      tooltip.hidden = true;
    };
    column.onpointerenter = show;
    column.onpointerleave = hide;
    column.onfocus = show;
    column.onblur = hide;
  });
  const dataDetails = agentMetricsNode('details', 'amDataTable', '', panel);
  agentMetricsNode('summary', '', t('View trend data table'), dataDetails);
  const scroll = agentMetricsNode('div', 'amTableScroll', '', dataDetails);
  const table = agentMetricsNode('table', '', '', scroll);
  const thead = agentMetricsNode('thead', '', '', table);
  const headRow = agentMetricsNode('tr', '', '', thead);
  agentMetricsNode('th', '', t('Date'), headRow).scope = 'col';
  for (const series of model.series)
    agentMetricsNode('th', '', series.folded ? t('Other') : series.name, headRow).scope = 'col';
  agentMetricsNode('th', '', t('Total'), headRow).scope = 'col';
  const tbody = agentMetricsNode('tbody', '', '', table);
  for (const day of model.days) {
    const row = agentMetricsNode('tr', '', '', tbody);
    agentMetricsNode('th', '', agentMetricsDayLabel(day), row).scope = 'row';
    for (const series of model.series)
      agentMetricsNode('td', '', metric(day.values[series.id] || 0), row);
    agentMetricsNode('td', '', metric(day.total), row);
  }
}

function agentMetricsDayLabel(day) {
  const locale = typeof en !== 'undefined' && en ? 'en-US' : 'zh-CN';
  return day.date.toLocaleDateString(locale, {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
  });
}

function agentMetricsShowTooltip(tooltip, plot, column, day, model, metricKey) {
  if (!tooltip || !plot) return;
  tooltip.replaceChildren();
  agentMetricsNode('strong', '', agentMetricsDayLabel(day), tooltip);
  agentMetricsNode('span', 'amTipMeta', agentMetricsMetricName(metricKey), tooltip);
  if (!day.total) {
    agentMetricsNode('span', 'amTipEmpty', t('No activity'), tooltip);
  } else {
    const rows = model.series
      .filter((series) => (day.values[series.id] || 0) > 0)
      .sort((left, right) => (day.values[right.id] || 0) - (day.values[left.id] || 0));
    for (const series of rows) {
      const row = agentMetricsNode('span', 'amTipRow', '', tooltip);
      agentMetricsDot(series.color, row);
      agentMetricsNode('span', 'amTipName', series.folded ? t('Other') : series.name, row);
      agentMetricsNode('b', '', metric(day.values[series.id] || 0), row);
    }
    const total = agentMetricsNode('span', 'amTipRow amTipTotal', '', tooltip);
    agentMetricsNode('span', 'amTipName', t('Total'), total);
    agentMetricsNode('b', '', metric(day.total), total);
  }
  tooltip.hidden = false;
  const plotRect = plot.getBoundingClientRect();
  const columnRect = column.getBoundingClientRect();
  const width = tooltip.offsetWidth;
  const center = columnRect.left - plotRect.left + columnRect.width / 2;
  const left = Math.max(width / 2 + 4, Math.min(plotRect.width - width / 2 - 4, center));
  tooltip.style.left = left + 'px';
  tooltip.style.top = '8px';
}

function agentMetricsRenderComparison(root, data) {
  const panel = agentMetricsNode('section', 'amPanel amComparePanel', '', root);
  const head = agentMetricsNode('div', 'amPanelHead', '', panel);
  const heading = agentMetricsNode('div', '', '', head);
  agentMetricsNode('h4', '', t('Token mix by agent'), heading);
  agentMetricsNode('p', 'amPanelSub', t('Reported input and output tokens'), heading);
  const legend = agentMetricsNode('div', 'amLegend', '', panel);
  for (const [color, labelText] of [
    [AGENT_METRICS_INPUT_COLOR, t('Input tokens')],
    [AGENT_METRICS_OUTPUT_COLOR, t('Output tokens')],
  ]) {
    const item = agentMetricsNode('span', 'amLegendItem', '', legend);
    agentMetricsDot(color, item);
    agentMetricsNode('span', '', labelText, item);
  }
  const model = agentMetricsComparisonModel(data);
  if (!model.hasActivity) {
    agentMetricsNode('p', 'amEmptySmall', t('No reported tokens in this range.'), panel);
    return;
  }
  const list = agentMetricsNode('div', 'amCompareList', '', panel);
  for (const rowModel of model.rows) {
    const row = agentMetricsNode('div', 'amCompareRow', '', list);
    const name = agentMetricsNode('div', 'amCompareName', '', row);
    agentMetricsDot(rowModel.color, name);
    const nameText = agentMetricsNode('div', 'amCompareNameText', '', name);
    agentMetricsNode('b', '', rowModel.name, nameText);
    const engine = agentMetricsEngineLabel(rowModel.engine);
    if (engine) agentMetricsNode('span', 'amMeta', engine, nameText);
    const track = agentMetricsNode('div', 'amCompareTrack', '', row);
    const width = (rowModel.total / model.max) * 100;
    const bar = agentMetricsNode('div', 'amCompareBar', '', track);
    bar.style.width = Math.max(2, width) + '%';
    bar.title =
      rowModel.name +
      ' · ' +
      format('Input {n}', { n: metric(rowModel.inputTokens) }) +
      ' · ' +
      format('Output {n}', { n: metric(rowModel.outputTokens) });
    if (rowModel.inputTokens > 0) {
      const segment = agentMetricsNode('span', 'amCompareSeg', '', bar);
      segment.style.flexGrow = String(rowModel.inputTokens);
      segment.style.background = AGENT_METRICS_INPUT_COLOR;
    }
    if (rowModel.outputTokens > 0) {
      const segment = agentMetricsNode('span', 'amCompareSeg', '', bar);
      segment.style.flexGrow = String(rowModel.outputTokens);
      segment.style.background = AGENT_METRICS_OUTPUT_COLOR;
    }
    const value = agentMetricsNode('div', 'amCompareValue', '', row);
    agentMetricsNode('b', '', metric(rowModel.total), value);
    agentMetricsNode(
      'span',
      'amMeta',
      format('Input {n}', { n: metric(rowModel.inputTokens) }) +
        ' · ' +
        format('Output {n}', { n: metric(rowModel.outputTokens) }),
      value,
    );
  }
}

function agentMetricsAgentCell(labelText, value, detail = '', warn = false) {
  const cell = agentMetricsNode('span', 'amCell' + (warn ? ' warn' : ''));
  agentMetricsNode('span', 'amCellLabel', labelText, cell);
  agentMetricsNode('b', '', value, cell);
  if (detail) agentMetricsNode('small', '', detail, cell);
  return cell;
}

function agentMetricsRenderAgents(root, data) {
  const state = agentMetricsState;
  const panel = agentMetricsNode('section', 'amPanel amAgentsPanel', '', root);
  const head = agentMetricsNode('div', 'amPanelHead', '', panel);
  const heading = agentMetricsNode('div', '', '', head);
  agentMetricsNode('h4', '', t('Per-agent details'), heading);
  agentMetricsNode(
    'p',
    'amPanelSub',
    format('{n} agent(s) · select a row to inspect sessions', {
      n: metric(data.agents.length),
    }),
    heading,
  );
  const header = agentMetricsNode('div', 'amAgentHeader', '', panel);
  header.setAttribute('aria-hidden', 'true');
  for (const headingText of [
    t('Agent'),
    t('Sessions'),
    t('Finished turns'),
    t('Calls'),
    t('Reported tokens'),
    t('Avg turn'),
    t('Missing'),
    t('Task completion'),
  ])
    agentMetricsNode('span', '', headingText, header);
  agentMetricsNode('span', '', '', header);
  const list = agentMetricsNode('div', 'amAgentList', '', panel);
  const model = agentMetricsComparisonModel(data);
  const ordered = model.rows
    .map((row) => data.agents.find((agent) => agent.id === row.id))
    .filter(Boolean);
  for (const agent of ordered) {
    const details = agentMetricsNode('details', 'amAgentRow', '', list);
    details.open = state.openAgents.has(agent.id);
    details.ontoggle = () => {
      if (details.open) state.openAgents.add(agent.id);
      else state.openAgents.delete(agent.id);
    };
    const summary = agentMetricsNode('summary', 'amAgentHead', '', details);
    const name = agentMetricsNode('span', 'amAgentName', '', summary);
    const color = model.rows.find((row) => row.id === agent.id)?.color || AGENT_METRICS_OTHER_COLOR;
    agentMetricsDot(color, name);
    const nameText = agentMetricsNode('span', 'amAgentNameText', '', name);
    agentMetricsNode('b', '', agent.name, nameText);
    const engine = agentMetricsEngineLabel(agent.engine);
    if (engine) agentMetricsNode('span', 'amMeta', engine, nameText);
    const turnDetail =
      agent.unfinished_turns > 0
        ? format('{n} unfinished', { n: metric(agent.unfinished_turns) })
        : '';
    const tokenTotal = agent.input_tokens + agent.output_tokens;
    summary.append(
      agentMetricsAgentCell(t('Sessions'), metric(agent.sessions)),
      agentMetricsAgentCell(t('Finished turns'), metric(agent.turns), turnDetail),
      agentMetricsAgentCell(t('Calls'), metric(agent.calls)),
      agentMetricsAgentCell(
        t('Reported tokens'),
        metric(tokenTotal),
        format('Input {n}', { n: metric(agent.input_tokens) }) +
          ' · ' +
          format('Output {n}', { n: metric(agent.output_tokens) }),
      ),
      agentMetricsAgentCell(
        t('Avg turn'),
        agent.avg_turn_ms == null ? '—' : agentMetricsFormatDuration(agent.avg_turn_ms),
      ),
      agentMetricsAgentCell(t('Missing'), metric(agent.missing_calls), '', agent.missing_calls > 0),
      agentMetricsAgentCell(
        t('Task completion'),
        agentMetricsPercent(agent.completed_tasks, agent.finished_tasks) || '—',
        agent.finished_tasks > 0
          ? format('{completed}/{finished} finished tasks', {
              completed: metric(agent.completed_tasks),
              finished: metric(agent.finished_tasks),
            })
          : t('No finished tasks'),
      ),
    );
    const chevron = agentMetricsNode('span', 'amChevron', '›', summary);
    chevron.setAttribute('aria-hidden', 'true');
    const body = agentMetricsNode('div', 'amAgentBody', '', details);
    if (!agent.session_metrics.length) {
      agentMetricsNode('p', 'amEmptySmall', t('No sessions in this range.'), body);
      continue;
    }
    const scroll = agentMetricsNode('div', 'amTableScroll', '', body);
    const table = agentMetricsNode('table', 'amSessionTable', '', scroll);
    const thead = agentMetricsNode('thead', '', '', table);
    const headRow = agentMetricsNode('tr', '', '', thead);
    for (const headingText of [
      t('Task'),
      t('Date'),
      t('Status'),
      t('Turns'),
      t('Calls'),
      t('Input'),
      t('Output'),
      t('Missing'),
      t('Avg turn'),
    ])
      agentMetricsNode('th', '', headingText, headRow).scope = 'col';
    const tbody = agentMetricsNode('tbody', '', '', table);
    for (const session of agent.session_metrics) {
      const row = agentMetricsNode('tr', '', '', tbody);
      const taskCell = agentMetricsNode('td', '', '', row);
      const taskText = agentMetricsNode(
        'span',
        'amSessionTask',
        session.task || session.id,
        taskCell,
      );
      taskText.title = session.task || session.id;
      const dateCell = agentMetricsNode(
        'td',
        '',
        typeof time === 'function' ? time(session.created_at_ms) : '',
        row,
      );
      const statusCell = agentMetricsNode('td', '', '', row);
      const status = agentMetricsNode(
        'span',
        'badge ' + (session.status || ''),
        typeof label === 'function' ? label(session.status) : session.status || '',
        statusCell,
      );
      status.title = session.status || '';
      if (session.legacy) {
        const legacy = agentMetricsNode('span', 'amLegacyBadge', t('Legacy totals'), statusCell);
        legacy.title = t(
          'Only combined totals were recorded for this session; it is excluded from per-agent token totals.',
        );
      }
      const turns =
        metric(session.turns) +
        (session.unfinished_turns > 0
          ? ' + ' + format('{n} unfinished', { n: metric(session.unfinished_turns) })
          : '');
      agentMetricsNode('td', '', turns, row);
      agentMetricsNode('td', '', metric(session.calls), row);
      agentMetricsNode('td', '', metric(session.input_tokens), row);
      agentMetricsNode('td', '', metric(session.output_tokens), row);
      agentMetricsNode(
        'td',
        session.missing_calls > 0 ? 'amWarnCell' : '',
        metric(session.missing_calls),
        row,
      );
      agentMetricsNode(
        'td',
        '',
        session.avg_turn_ms == null ? '—' : agentMetricsFormatDuration(session.avg_turn_ms),
        row,
      );
    }
  }
}

function agentMetricsPaint() {
  const state = agentMetricsState;
  const root = state.root;
  if (!root) return;
  state.tooltip = null;
  root.replaceChildren();
  agentMetricsRenderHeader(root);
  const data = state.data;
  if (state.loading && !data) {
    agentMetricsRenderLoading(root);
    return;
  }
  if (state.error && !data) {
    agentMetricsRenderError(root, state.error);
    return;
  }
  if (!data) return;
  if (state.error) {
    const strip = agentMetricsNode('div', 'amInlineError', '', root);
    strip.setAttribute('role', 'alert');
    agentMetricsNode('span', '', state.error.message || t('Could not load agent usage.'), strip);
    const retry = agentMetricsNode('button', 'subtle', t('Try again'), strip);
    retry.type = 'button';
    retry.onclick = () => agentMetricsEnsureData(true);
  }
  if (!data.agents.length) {
    agentMetricsRenderEmpty(root);
    agentMetricsRenderNotices(root, data, true);
    return;
  }
  agentMetricsRenderKpis(root, data);
  agentMetricsRenderNotices(root, data);
  const charts = agentMetricsNode('div', 'amCharts', '', root);
  agentMetricsRenderTrend(charts, data);
  agentMetricsRenderComparison(charts, data);
  agentMetricsRenderAgents(root, data);
  agentMetricsNode(
    'p',
    'amFootNote',
    t(
      'Only reported input and output tokens are counted. Per-agent totals exclude calls inherited from handoff parents and duplicate call IDs.',
    ),
    root,
  );
}

if (typeof module !== 'undefined')
  module.exports = {
    AGENT_METRICS_COLORS,
    AGENT_METRICS_OTHER_COLOR,
    AGENT_METRICS_OTHER_ID,
    agentMetricsSinceMs,
    agentMetricsRequestUrl,
    agentMetricsDayKey,
    agentMetricsDaySeries,
    agentMetricsNormalize,
    agentMetricsTaskRate,
    agentMetricsPercent,
    agentMetricsColorMap,
    agentMetricsMetricValue,
    agentMetricsTrendModel,
    agentMetricsComparisonModel,
    agentMetricsTotals,
    agentMetricsNiceMax,
    agentMetricsCompact,
    agentMetricsFormatDuration,
  };
