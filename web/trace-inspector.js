// Trace inspector rendering for the Activity page: panel states (loading,
// empty, error, no steps), status summary, selected step details and tile
// selection highlighting. This classic script shares scope with trace-view.js.

function traceViewShowPanel(kind, record, error) {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  let title = '';
  let desc = '';
  let retry = false;
  let loader = false;
  let live = false;
  if (kind === 'loading') {
    desc = t('Loading trace…');
    loader = true;
  } else if (kind === 'empty') {
    title = t('No runs');
    desc = t('No runs yet. Start a task to see its execution trace.');
  } else if (kind === 'error') {
    title = t('Could not load trace.');
    desc =
      error && error.status === 404
        ? t('Trace unavailable for this run.')
        : (error && error.message) || t('Could not load trace.');
    retry = true;
  } else if (kind === 'noSteps') {
    const status = String(state.trace?.status || record?.status || '').toLowerCase();
    if (status === 'failed') {
      title = t('Failed');
      desc = (record && record.error) || t('Run failed before any steps were recorded.');
    } else if (status === 'cancelled') {
      title = t('Stopped');
      desc = t('Run stopped before completion.');
    } else if (status === 'completed') {
      title = t('Completed');
      desc = t('No trace steps recorded for this run.');
    } else {
      desc = t('Waiting for the first step…');
      live = status === 'running' || status === 'queued';
    }
  }
  const sig = [state.locale, kind, title, desc, retry, loader, live, state.selectedId].join('~');
  dom.panel.hidden = false;
  if (sig === state.panelSig) return;
  state.panelSig = sig;
  dom.panel.replaceChildren();
  if (loader) traceViewNode('span', 'traceLoader', '', dom.panel);
  else if (live) traceViewNode('span', 'traceLiveDot', '', dom.panel);
  const copy = traceViewNode('div', 'tracePanelCopy', '', dom.panel);
  if (title) traceViewNode('b', '', title, copy);
  traceViewNode('span', '', desc, copy);
  if (retry) {
    const button = traceViewButton('traceRetry', t('Retry'), dom.panel);
    button.dataset.traceFocus = 'retry';
    button.onclick = traceViewOnRetry;
  }
}

function traceViewUpdateStatus() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const rows = traceViewRows();
  let labelKey = '';
  let statusClass = '';
  let metaText = '';
  if (state.selectedId && state.errorId === state.selectedId && state.error) {
    labelKey = 'Unavailable';
    statusClass = 'st-unavailable';
  } else if (!state.selectedId && !rows.length) {
    if (state.statusSig !== 'hidden') {
      state.statusSig = 'hidden';
      dom.status.hidden = true;
      dom.status.replaceChildren();
    }
    return;
  } else if (!state.record) {
    labelKey = 'Loading…';
    statusClass = 'st-loading';
  } else {
    const status = String(state.trace?.status || state.record.status || '').toLowerCase();
    labelKey = TRACE_VIEW_STATUS_KEYS[status] || status;
    statusClass = 'st-' + (TRACE_VIEW_STATUS_KEYS[status] ? status : 'unknown');
    const meta = [traceViewStepsLabel(state.steps.length)];
    if (typeof time === 'function' && Number.isFinite(Number(state.record.updated_at_ms))) {
      meta.push(format('Updated {time}', { time: time(Number(state.record.updated_at_ms)) }));
    }
    metaText = meta.join(' · ');
  }
  const sig = [state.locale, labelKey, statusClass, metaText, state.selectedId].join('~');
  if (sig === state.statusSig) {
    dom.status.hidden = false;
    return;
  }
  state.statusSig = sig;
  dom.status.hidden = false;
  dom.status.replaceChildren();
  const chip = traceViewNode('span', 'traceStatusChip ' + statusClass, '', dom.status);
  traceViewNode('span', 'traceStatusDot ' + statusClass, '', chip);
  traceViewNode('span', '', labelKey ? t(labelKey) : '', chip);
  if (metaText) traceViewNode('span', 'traceStatusMeta', metaText, dom.status);
}

function traceViewUpdateInspector() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const steps = state.steps;
  const step = steps[state.selectedIndex];
  if (!step) return;
  dom.stepCount.textContent = format('Step {current} of {total}', {
    current: state.selectedIndex + 1,
    total: steps.length,
  });
  dom.prevBtn.disabled = state.selectedIndex <= 0;
  dom.nextBtn.disabled = state.selectedIndex >= steps.length - 1;
  const followText = state.followStep ? t('Following latest') : t('Follow latest');
  if (dom.followStepBtn.textContent !== followText) dom.followStepBtn.textContent = followText;
  dom.followStepBtn.setAttribute('aria-pressed', String(state.followStep));
  dom.followStepBtn.classList.toggle('is-chosen', state.followStep);
  if (dom.sessionChip) {
    const chain = Array.isArray(state.chain) ? state.chain : [];
    const sessionId =
      typeof traceViewSessionIdForStep === 'function' ? traceViewSessionIdForStep(step) : '';
    const chainSession =
      chain.find((item) => item.id === sessionId) ||
      chain.find((item) => step.sessionIndex && item.index === step.sessionIndex) ||
      null;
    const sessionIndex = step.sessionIndex || chainSession?.index || 0;
    const sessionLabel = chainSession?.label || step.sessionLabel || '';
    const when = typeof traceViewFormatStepTime === 'function' ? traceViewFormatStepTime(step) : '';
    const parts = [];
    const sessionText =
      typeof traceViewSessionText === 'function'
        ? traceViewSessionText(sessionIndex, chain.length, sessionLabel)
        : [sessionIndex, sessionLabel].filter(Boolean).join(' · ');
    if (sessionText) parts.push(sessionText);
    if (when) parts.push(when);
    if (parts.length) {
      dom.sessionLabel.textContent = t('Handoff chain');
      dom.sessionChip.title = parts.join(' · ');
      dom.sessionValue.textContent = parts.join(' · ');
      dom.sessionChip.hidden = false;
    } else {
      dom.sessionChip.hidden = true;
      dom.sessionValue.textContent = '';
    }
  }
  const lane = state.lanes.find((item) => item.id === step.lane);
  const colors = traceViewLaneColor(state, step.lane);
  dom.agentName.textContent = lane?.name || step.lane || 'Navo';
  dom.agentDot.style.background = colors.color;
  dom.stateChip.className =
    'traceMetaChip traceStateChip kind-' +
    traceViewSafeKind(step.kind) +
    (step.live ? ' is-live' : '') +
    (step.failed ? ' is-failed' : '');
  dom.stateValue.textContent = t(step.title || '');
  dom.timeValue.textContent = traceViewFormatDuration(step.durationMs) || t('Not recorded');
  dom.turnChip.hidden = step.turn == null;
  dom.turnValue.textContent = step.turn == null ? '' : String(step.turn);
  if (step.target) {
    const targetLane = state.lanes.find((item) => item.id === step.target);
    const targetColors = traceViewLaneColor(state, step.target);
    dom.targetDot.style.background = targetColors.color;
    dom.targetText.textContent = format('Hands off to {name}', {
      name: targetLane?.name || step.target,
    });
    dom.targetLine.hidden = false;
  } else {
    dom.targetLine.hidden = true;
    dom.targetText.textContent = '';
  }
  const detailText = step.detail || '';
  const sameStep = state.detailKey === step.key;
  if (!sameStep || detailText !== state.detailText) {
    const keepTop = sameStep
      ? state.justAttached
        ? state.savedDetailScroll
        : dom.detail.scrollTop
      : 0;
    dom.detail.textContent = detailText || t('No details recorded for this step.');
    dom.detail.classList.toggle('is-empty', !detailText);
    dom.detail.scrollTop = sameStep ? keepTop : 0;
    state.savedDetailScroll = dom.detail.scrollTop;
    state.detailKey = step.key;
    state.detailText = detailText;
  }
}

function traceViewApplySelection() {
  const state = runTraceViewState;
  const dom = state.dom;
  if (!dom) return;
  const tiles = dom.canvas.querySelectorAll('.traceTile');
  for (const tile of tiles) {
    const selected = Number(tile.dataset.step) === state.selectedIndex;
    tile.classList.toggle('is-selected', selected);
    tile.setAttribute('aria-pressed', selected ? 'true' : 'false');
    tile.tabIndex = selected ? 0 : -1;
  }
  if (typeof traceViewUpdateSessionActive === 'function') traceViewUpdateSessionActive();
}
