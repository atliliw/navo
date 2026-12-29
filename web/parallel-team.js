// Parallel team composer modes: ordinary parallel analysis is context-only,
// while parallel coding lets 2-8 workers edit approved files in isolated
// worktrees and lets the lead merge and resolve conflicts for verification.
// Pure helpers are exported for Node tests; DOM wiring runs after the bundle
// has defined the shared workbench helpers.
(function () {
  'use strict';

  const MIN_WORKERS = 2;
  const MAX_WORKERS = 8;
  const API_ISSUE_FALLBACK = {
    disabled: 'This API agent is disabled.',
    model_missing: 'This API agent needs a model ID. Edit the agent and enter one.',
    connection_missing:
      'This API agent needs a connection. Edit the agent or create a connection first.',
    connection_invalid:
      'The connection for this API agent has an invalid address. Edit the connection in Connections.',
    connection_disabled:
      'The connection for this API agent is disabled. Enable it in Connections or choose another agent.',
    connection_no_key:
      'The connection for this API agent has no stored API key. Add a key in Connections.',
  };
  const CONSENT_FALLBACK = {
    header:
      'Parallel team sends your task, references and selected context to the API destinations below. No agent can read or change project files.',
    codingHeader:
      'Parallel coding sends your task, references, selected context and approved files to the API destinations below. Workers edit approved files in separate isolated Git worktrees; the lead merges the results, and project files stay unchanged until you apply the verified patch.',
    lead: 'Lead API destination: {name} · {host} · {model}',
    worker: 'Worker API destination: {name} · {host} · {model}',
    footer: 'Send this request to every API destination above?',
    codingFooter: 'Send this parallel coding request to every API destination above?',
  };
  let parallelActive = false;
  let parallelCoding = false;
  let selectedWorkers = [];
  let uiSyncing = false;

  // --- Pure helpers -------------------------------------------------------

  function engineLabel(engine) {
    if (typeof profileEngineName === 'function') return profileEngineName(engine);
    return { claude: 'Claude Code', codex: 'Codex', api: 'Custom API' }[engine] || engine || '';
  }

  // Chip metadata is user-facing, so localize the custom API engine label.
  function localizedEngineLabel(engine) {
    if (engine === 'api') return typeof t === 'function' ? t('Custom API') : 'Custom API';
    return engineLabel(engine);
  }

  function isEnabledProfile(person) {
    return !!person && typeof person.id === 'string' && !!person.id && person.enabled !== false;
  }

  function parallelWorkerCandidates(profiles, leadId) {
    return (Array.isArray(profiles) ? profiles : []).filter(
      (person) => isEnabledProfile(person) && person.id !== leadId,
    );
  }

  // Keep the worker list unique, distinct from the lead, enabled and in range.
  function parallelNormalizeWorkerIds(ids, leadId, profiles) {
    const list = Array.isArray(profiles) ? profiles : [];
    const byId = new Map(list.filter((person) => person && person.id).map((p) => [p.id, p]));
    const seen = new Set();
    const clean = [];
    for (const raw of Array.isArray(ids) ? ids : []) {
      const id = typeof raw === 'string' ? raw : '';
      if (!id || id === leadId || seen.has(id)) continue;
      if (!isEnabledProfile(byId.get(id))) continue;
      seen.add(id);
      clean.push(id);
      if (clean.length >= MAX_WORKERS) break;
    }
    return clean;
  }

  function fallbackApiProfileIssue(person, connections) {
    if (!person) return 'missing';
    if (person.enabled === false) return 'disabled';
    if (person.engine !== 'api') return '';
    if (typeof person.model !== 'string' || !person.model.trim()) return 'model_missing';
    if (typeof person.connection_id !== 'string' || !person.connection_id)
      return 'connection_missing';
    const list = Array.isArray(connections) ? connections : [];
    const connection = list.find((item) => item && item.id === person.connection_id);
    if (!connection) return 'connection_missing';
    if (connection.enabled === false) return 'connection_disabled';
    let endpoint = typeof connection.endpoint === 'string' ? connection.endpoint : '';
    if (!endpoint && typeof connectionEndpoint === 'function') {
      const resolved = connectionEndpoint(connection.base_url, connection.protocol);
      if (resolved.errorKey) return 'connection_invalid';
      endpoint = resolved.endpoint;
    }
    if (!endpoint && typeof connection.base_url === 'string') endpoint = connection.base_url;
    if (!endpoint) return 'connection_invalid';
    if (connection.auth_mode !== 'none' && !connection.has_key) return 'connection_no_key';
    return '';
  }

  function apiIssueMessage(code) {
    if (typeof apiProfileIssueMessage === 'function') {
      const message = apiProfileIssueMessage(code);
      if (message) return message;
    }
    return API_ISSUE_FALLBACK[code] || '';
  }

  function profileIssueCode(person, tools, connections, profileIssue) {
    if (!person || person.enabled === false) return 'disabled';
    if (person.engine === 'api') {
      const code =
        typeof profileIssue === 'function'
          ? profileIssue(person, connections)
          : typeof apiProfileIssue === 'function'
            ? apiProfileIssue(person, connections)
            : fallbackApiProfileIssue(person, connections);
      return code || '';
    }
    if (tools && tools[person.engine] === false) return 'cli_missing';
    return '';
  }

  function issueFromProfile(code, person, worker) {
    if (code === 'disabled' || code === 'missing')
      return { code: worker ? 'workerUnavailable' : 'disabledLead' };
    if (code === 'cli_missing')
      return { code: 'cliMissing', values: { name: engineLabel(person.engine) } };
    const message = apiIssueMessage(code);
    if (message) return { code: 'apiIssue', message };
    return { code: worker ? 'workerUnavailable' : 'disabledLead' };
  }

  // Parallel coding requires every API participant to allow candidate edits;
  // local CLI profiles do not carry an allow_edits permission flag.
  function codingReadOnly(person) {
    return !!person && person.engine === 'api' && person.allow_edits !== true;
  }

  function parallelTeamIssueModel({
    leadId = '',
    workerIds = [],
    profiles = [],
    tools = {},
    connections = [],
    suite = '',
    workflowId = '',
    peerReview = false,
    coding = false,
    profileIssue,
  } = {}) {
    if (!coding && suite) return { code: 'suite' };
    if (workflowId) return { code: 'workflow' };
    if (peerReview) return { code: 'peer' };
    const list = Array.isArray(profiles) ? profiles : [];
    const lead = list.find((person) => person && person.id === leadId) || null;
    if (!lead || lead.enabled === false) return { code: 'disabledLead' };
    const leadIssue = profileIssueCode(lead, tools, connections, profileIssue);
    if (leadIssue) return issueFromProfile(leadIssue, lead, false);
    if (coding) {
      if (!suite) return { code: 'codingSuite' };
      if (codingReadOnly(lead)) {
        return {
          code: 'apiReadOnly',
          values: { name: lead.name || lead.id || '' },
        };
      }
    }
    const ids = Array.isArray(workerIds) ? workerIds : [];
    if (ids.length < MIN_WORKERS) return { code: 'workersMin', values: { min: MIN_WORKERS } };
    if (ids.length > MAX_WORKERS) return { code: 'workersMax', values: { max: MAX_WORKERS } };
    const seen = new Set();
    for (const id of ids) {
      if (typeof id !== 'string' || !id || id === leadId || seen.has(id))
        return { code: 'workersDistinct' };
      seen.add(id);
      const person = list.find((item) => item && item.id === id) || null;
      if (!isEnabledProfile(person)) return { code: 'workerUnavailable' };
      const issue = profileIssueCode(person, tools, connections, profileIssue);
      if (issue) return issueFromProfile(issue, person, true);
      if (coding && codingReadOnly(person)) {
        return {
          code: 'apiReadOnly',
          values: { name: person.name || person.id || '' },
        };
      }
    }
    return null;
  }

  function consentTemplate(which, coding = false) {
    const key =
      which === 'header' && coding
        ? 'codingHeader'
        : which === 'footer' && coding
          ? 'codingFooter'
          : which;
    if (typeof t !== 'function') return CONSENT_FALLBACK[key] || '';
    if (key === 'header')
      return t(
        'Parallel team sends your task, references and selected context to the API destinations below. No agent can read or change project files.',
      );
    if (key === 'codingHeader')
      return t(
        'Parallel coding sends your task, references, selected context and approved files to the API destinations below. Workers edit approved files in separate isolated Git worktrees; the lead merges the results, and project files stay unchanged until you apply the verified patch.',
      );
    if (key === 'lead') return t('Lead API destination: {name} · {host} · {model}');
    if (key === 'worker') return t('Worker API destination: {name} · {host} · {model}');
    if (key === 'footer') return t('Send this request to every API destination above?');
    if (key === 'codingFooter')
      return t('Send this parallel coding request to every API destination above?');
    return CONSENT_FALLBACK[key] || '';
  }

  function fallbackDestination(person, connections) {
    const list = Array.isArray(connections) ? connections : [];
    const connection = list.find((item) => item && item.id === person.connection_id) || null;
    let endpoint = connection?.endpoint || '';
    if (!endpoint && connection && typeof connectionEndpoint === 'function') {
      endpoint = connectionEndpoint(connection.base_url, connection.protocol).endpoint || '';
    }
    if (!endpoint && connection && typeof connection.base_url === 'string')
      endpoint = connection.base_url;
    const revision = Number(connection?.revision);
    return {
      connection,
      connectionId: person.connection_id || '',
      name: connection?.name || '',
      endpoint,
      model: typeof person.model === 'string' ? person.model : '',
      protocol: connection?.protocol || '',
      authMode: connection?.auth_mode || '',
      revision: Number.isFinite(revision) ? revision : null,
      allowEdits: person.allow_edits === true,
    };
  }

  function destinationFor(person, connections) {
    const fallback = fallbackDestination(person, connections);
    const dest =
      typeof apiDestination === 'function' ? apiDestination(person, connections) : fallback;
    return {
      connection: dest?.connection || fallback.connection,
      connectionId: dest?.connectionId || fallback.connectionId,
      name: dest?.name || fallback.name,
      endpoint: dest?.endpoint || fallback.endpoint,
      model: typeof dest?.model === 'string' ? dest.model : fallback.model,
    };
  }

  function endpointHost(endpoint) {
    if (typeof apiEndpointHost === 'function') return apiEndpointHost(endpoint);
    const text = typeof endpoint === 'string' ? endpoint.trim() : '';
    if (!text) return '';
    try {
      return new URL(text).host;
    } catch {
      return '';
    }
  }

  function consentParticipant(role, person, connections) {
    const dest = destinationFor(person, connections);
    const host = endpointHost(dest.endpoint) || endpointHost(dest.connection?.base_url) || '';
    return {
      role,
      profileId: person.id || '',
      name: person.name || person.id || 'Custom API',
      connectionId: dest.connectionId || '',
      connectionName: dest.name || '',
      endpoint: dest.endpoint || '',
      host,
      model: typeof dest.model === 'string' ? dest.model.trim() : '',
    };
  }

  // Every API participant receives the task and selected context, so the
  // confirmation lists all of them even when the lead is a local CLI agent.
  function parallelTeamConsentModel({
    leadProfile = null,
    workerProfiles = [],
    connections = [],
    coding = false,
  } = {}) {
    const participants = [];
    if (leadProfile && leadProfile.engine === 'api')
      participants.push(consentParticipant('lead', leadProfile, connections));
    for (const person of Array.isArray(workerProfiles) ? workerProfiles : []) {
      if (person && person.engine === 'api')
        participants.push(consentParticipant('worker', person, connections));
    }
    const reasons = { contextOnly: !coding, coding: !!coding };
    if (!participants.length) {
      return {
        required: false,
        participants: [],
        entries: [],
        reasons,
      };
    }
    const entries = [
      { key: consentTemplate('header', coding), values: {} },
      ...participants.map((participant) => ({
        key: consentTemplate(participant.role === 'lead' ? 'lead' : 'worker'),
        values: {
          name: participant.name,
          host: participant.host || '—',
          model: participant.model || '—',
        },
      })),
      { key: consentTemplate('footer', coding), values: {} },
    ];
    return { required: true, participants, entries, reasons };
  }

  // Pin the connection revision of every API profile involved in the request.
  function parallelTeamConnectionRevisions(profiles, connections) {
    const involved = (Array.isArray(profiles) ? profiles : []).filter(
      (person) => person && person.engine === 'api',
    );
    if (!involved.length) return {};
    if (typeof connectionRevisionsFor === 'function')
      return connectionRevisionsFor(involved, connections);
    const list = Array.isArray(connections) ? connections : [];
    const map = {};
    for (const person of involved) {
      if (!person.connection_id) continue;
      const connection = list.find((item) => item && item.id === person.connection_id);
      const revision = Number(connection?.revision);
      if (connection && Number.isFinite(revision) && revision >= 0)
        map[person.connection_id] = revision;
    }
    return map;
  }

  // --- DOM helpers and state ---------------------------------------------

  function currentProfiles() {
    return typeof catalog !== 'undefined' && catalog && Array.isArray(catalog.profiles)
      ? catalog.profiles
      : [];
  }

  function currentConnections() {
    return typeof apiConnections !== 'undefined' && Array.isArray(apiConnections)
      ? apiConnections
      : [];
  }

  function currentTools() {
    return typeof config !== 'undefined' && config && config.tools ? config.tools : {};
  }

  function findProfile(id) {
    return currentProfiles().find((person) => person && person.id === id) || null;
  }

  function leadPerson() {
    const input = el('lead');
    return findProfile(input?.value || '');
  }

  function composerLocked() {
    const flowInput = el('flow');
    if (flowInput && flowInput.disabled) return true;
    if (typeof busy !== 'undefined' && busy) return true;
    return typeof current !== 'undefined' && typeof active === 'function' && !!active(current);
  }

  function issueText(model) {
    if (!model) return '';
    switch (model.code) {
      case 'suite':
        return t('Parallel team is analysis-only. Turn off Verify to use it.');
      case 'codingSuite':
        return t('Select Verify to run parallel coding.');
      case 'apiReadOnly':
        return t(
          'This API agent is read-only. Enable candidate edits in Agents to use it for verified tasks.',
        );
      case 'workflow':
        return t('Parallel team cannot run with a workflow. Choose Custom team or another mode.');
      case 'peer':
        return t(
          'Parallel team runs workers concurrently without a reviewer. Turn off Agent team.',
        );
      case 'disabledLead':
        return t('Enable matching agents first');
      case 'workerUnavailable':
        return t(
          'Some selected workers are unavailable. Choose 2–8 enabled workers different from the lead.',
        );
      case 'workersDistinct':
        return t('Choose 2–8 distinct workers different from the lead.');
      case 'workersMin':
        return format('Select at least {min} workers for a parallel team.', model.values);
      case 'workersMax':
        return format('Select at most {max} workers for a parallel team.', model.values);
      case 'apiIssue':
        return t(model.message);
      case 'cliMissing':
        return format(
          '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
          model.values,
        );
      default:
        return '';
    }
  }

  function currentIssueModel() {
    return parallelTeamIssueModel({
      leadId: el('lead')?.value || '',
      workerIds: selectedWorkers,
      profiles: currentProfiles(),
      tools: currentTools(),
      connections: currentConnections(),
      suite: el('suite')?.value || '',
      workflowId: el('flow')?.value || '',
      peerReview: !!el('peer')?.checked,
      coding: parallelCoding,
    });
  }

  function profileState(person) {
    let issue = profileIssueCode(person, currentTools(), currentConnections());
    if (!issue && parallelCoding && codingReadOnly(person)) issue = 'api_read_only_verified';
    if (issue === 'api_read_only_verified')
      return {
        ok: false,
        reason: t(
          'This API agent is read-only. Enable candidate edits in Agents to use it for verified tasks.',
        ),
      };
    if (!issue) return { ok: true, reason: '' };
    if (issue === 'cli_missing') {
      return {
        ok: false,
        reason: format(
          '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
          { name: engineLabel(person.engine) },
        ),
      };
    }
    if (issue === 'disabled' || issue === 'missing') return { ok: false, reason: t('Disabled') };
    return { ok: false, reason: t(apiIssueMessage(issue)) };
  }

  function pruneWorkers() {
    const leadId = el('lead')?.value || '';
    const next = parallelNormalizeWorkerIds(selectedWorkers, leadId, currentProfiles());
    const changed =
      next.length !== selectedWorkers.length ||
      next.some((id, index) => id !== selectedWorkers[index]);
    if (changed) selectedWorkers = next;
    return changed;
  }

  function chipMeta(person) {
    const name = String(person.name || person.id || '').toLowerCase();
    const engine = localizedEngineLabel(person.engine);
    const model =
      String(person.model || '').trim() ||
      t(person.engine === 'api' ? 'Model missing' : 'Default model');
    return engine && name !== engine.toLowerCase() ? engine + ' · ' + model : model;
  }

  function renderParallelWorkers() {
    const box = el('parallelWorkers');
    if (!box) return;
    box.replaceChildren();
    const leadId = el('lead')?.value || '';
    const candidates = parallelWorkerCandidates(currentProfiles(), leadId);
    const locked = composerLocked();
    if (!candidates.length) {
      node('div', t('No other enabled agents are available.'), 'parallelEmpty', box);
      return;
    }
    for (const person of candidates) {
      const chosen = selectedWorkers.includes(person.id);
      const state = profileState(person);
      const chip = node('button', '', 'parallelChip', box);
      chip.type = 'button';
      chip.dataset.profileId = person.id;
      chip.setAttribute('aria-pressed', String(chosen));
      chip.disabled = locked || (!chosen && (!state.ok || selectedWorkers.length >= MAX_WORKERS));
      if (!state.ok) chip.classList.add('has-issue');
      chip.title = state.ok ? '' : state.reason;
      const iconBox = node('span', '', 'parallelChipIcon', chip);
      if (
        typeof icon === 'function' &&
        typeof icons !== 'undefined' &&
        icons &&
        icons[person.engine]
      ) {
        iconBox.innerHTML = icon(person.engine, 14);
        iconBox.classList.add(person.engine);
      }
      const text = node('span', '', 'parallelChipText', chip);
      node('strong', person.name || person.id, 'parallelChipName', text);
      node('small', chipMeta(person), 'parallelChipMeta', text);
      const mark = node('span', '', 'parallelChipCheck', chip);
      mark.setAttribute('aria-hidden', 'true');
      mark.textContent = chosen ? '✓' : '';
      chip.addEventListener('click', () => toggleParallelWorker(person.id));
    }
  }

  function renderParallelCount() {
    const count = el('parallelCount');
    if (!count) return;
    count.textContent = format('{count} of {max} selected', {
      count: selectedWorkers.length,
      max: MAX_WORKERS,
    });
    count.classList.toggle(
      'is-ready',
      selectedWorkers.length >= MIN_WORKERS && selectedWorkers.length <= MAX_WORKERS,
    );
  }

  function renderParallelIssue() {
    const box = el('parallelIssue');
    if (!box) return;
    const text = issueText(currentIssueModel());
    box.hidden = !text;
    box.textContent = text;
  }

  function renderParallelNotice() {
    const box = el('parallelNotice');
    if (!box) return;
    box.replaceChildren();
    const workers = selectedWorkers.map(findProfile).filter(Boolean);
    const model = parallelTeamConsentModel({
      leadProfile: leadPerson(),
      workerProfiles: workers,
      connections: currentConnections(),
      coding: parallelCoding,
    });
    box.hidden = !model.participants.length;
    if (!model.participants.length) return;
    const head = node('div', '', 'parallelNoticeHead', box);
    node('strong', t('API destinations for this parallel team'), '', head);
    const accessLabel = parallelCoding ? t('Edits approved files') : t('Read-only analysis');
    node('span', accessLabel, 'badge apiAccess ' + (parallelCoding ? 'edit' : 'read'), head);
    for (const participant of model.participants) {
      const row = node('div', '', 'parallelDest ' + participant.role, box);
      row.title = participant.endpoint || '';
      node('span', participant.role === 'lead' ? t('Lead') : t('Worker'), 'parallelDestRole', row);
      const body = node('span', '', 'parallelDestText', row);
      node('strong', participant.name, '', body);
      node(
        'span',
        [participant.connectionName, participant.host || '—', participant.model || '—']
          .filter(Boolean)
          .join(' · '),
        'parallelDestMeta',
        body,
      );
    }
  }

  function syncParallelTeam() {
    if (uiSyncing) return;
    uiSyncing = true;
    try {
      const modeButton = el('teamModeParallel');
      const codingButton = el('teamModeParallelCoding');
      const panel = el('parallelBuilder');
      const peerInput = el('peer');
      const flowInput = el('flow');
      if (!modeButton && !codingButton && !panel) return;
      if (parallelActive) {
        // Workflow and sequential peer review supersede both parallel modes.
        if ((flowInput && flowInput.value) || (peerInput && peerInput.checked)) {
          parallelActive = false;
          parallelCoding = false;
        }
      }
      if (modeButton)
        modeButton.setAttribute('aria-pressed', String(parallelActive && !parallelCoding));
      if (codingButton)
        codingButton.setAttribute('aria-pressed', String(parallelActive && parallelCoding));
      pruneWorkers();
      const composer = el('composer');
      if (composer) {
        composer.classList.toggle('parallel-active', parallelActive);
        composer.classList.toggle('parallel-coding-active', parallelActive && parallelCoding);
      }
      if (panel) panel.hidden = !parallelActive;
      const analysisPipeline = el('parallelPipeline');
      if (analysisPipeline) analysisPipeline.hidden = parallelCoding;
      const codingPipeline = el('parallelCodingPipeline');
      if (codingPipeline) codingPipeline.hidden = !parallelCoding;
      const analysisNote = el('parallelAnalysisNote');
      if (analysisNote) analysisNote.hidden = parallelCoding;
      const codingNote = el('parallelCodingNote');
      if (codingNote) codingNote.hidden = !parallelCoding;
      if (!parallelActive) {
        const issueBox = el('parallelIssue');
        if (issueBox) {
          issueBox.hidden = true;
          issueBox.textContent = '';
        }
        const noticeBox = el('parallelNotice');
        if (noticeBox) noticeBox.replaceChildren();
        return;
      }
      if (parallelCoding) {
        // Parallel coding always uses an isolated worktree and no repairs.
        const repairs = el('repairs');
        if (repairs) repairs.value = '0';
        const isolate = el('isolate');
        if (isolate) isolate.checked = true;
      }
      renderParallelWorkers();
      renderParallelCount();
      renderParallelIssue();
      renderParallelNotice();
    } finally {
      uiSyncing = false;
    }
  }

  function refreshParallelComposer() {
    if (typeof preferences === 'function') preferences();
    syncParallelTeam();
  }

  function toggleParallelWorker(id) {
    if (!parallelActive || composerLocked()) return;
    const person = findProfile(id);
    const leadId = el('lead')?.value || '';
    if (!person || person.enabled === false || person.id === leadId) return;
    if (selectedWorkers.includes(id)) {
      selectedWorkers = selectedWorkers.filter((workerId) => workerId !== id);
    } else {
      if (selectedWorkers.length >= MAX_WORKERS) return;
      selectedWorkers = [...selectedWorkers, id];
    }
    if (typeof noteTeamManual === 'function') noteTeamManual();
    refreshParallelComposer();
  }

  function enterParallelTeam(coding = false) {
    const flowInput = el('flow');
    const peerInput = el('peer');
    const leadInput = el('lead');
    if (!leadInput || !leadInput.value) return false;
    if (flowInput && (flowInput.disabled || flowInput.value)) return false;
    if (peerInput && peerInput.checked) {
      peerInput.checked = false;
      if (typeof Event === 'function')
        peerInput.dispatchEvent(new Event('change', { bubbles: true }));
      else peerInput.dispatchEvent({ type: 'change', bubbles: true });
    }
    parallelActive = true;
    parallelCoding = coding === true;
    if (typeof noteTeamManual === 'function') noteTeamManual();
    return true;
  }

  function chooseParallelTeamMode() {
    const button = el('teamModeParallel');
    if (button && button.disabled) return;
    if (composerLocked()) return;
    if (parallelActive && !parallelCoding) return;
    if (!enterParallelTeam(false)) return;
    refreshParallelComposer();
  }

  function chooseParallelCodingMode() {
    const button = el('teamModeParallelCoding');
    if (button && button.disabled) return;
    if (composerLocked()) return;
    if (parallelActive && parallelCoding) return;
    if (!enterParallelTeam(true)) return;
    refreshParallelComposer();
  }

  // External mode changes call this before their own refresh.
  function deactivateParallelTeam() {
    parallelActive = false;
    parallelCoding = false;
  }

  function resetParallelTeam() {
    parallelActive = false;
    parallelCoding = false;
    selectedWorkers = [];
  }

  function restoreParallelTeamDraft(draft) {
    const leadId = el('lead')?.value || '';
    selectedWorkers = parallelNormalizeWorkerIds(draft?.parallelWorkers, leadId, currentProfiles());
    parallelActive = draft?.parallel === true && !el('flow')?.value;
    parallelCoding = parallelActive && draft?.parallelCoding === true;
    if (parallelActive) {
      const peerInput = el('peer');
      if (peerInput && peerInput.checked) peerInput.checked = false;
    }
    return parallelActive;
  }

  function isParallelTeamActive() {
    return parallelActive;
  }

  function isParallelCodingActive() {
    return parallelActive && parallelCoding;
  }

  function parallelTeamWorkers() {
    return selectedWorkers.slice();
  }

  function parallelTeamIssue() {
    if (!parallelActive) return '';
    return issueText(currentIssueModel());
  }

  function parallelTeamSummary() {
    if (!parallelActive) return '';
    const lead = leadPerson();
    if (parallelCoding) {
      return format(
        'Parallel coding: {lead} splits the task, {count} workers edit approved files in separate worktrees, then {lead} merges and resolves conflicts.',
        { lead: lead?.name || t('Lead'), count: selectedWorkers.length },
      );
    }
    return format(
      'Parallel team: {lead} splits the task, {count} workers run concurrently, then {lead} synthesizes.',
      { lead: lead?.name || t('Lead'), count: selectedWorkers.length },
    );
  }

  function parallelTeamTone() {
    return currentIssueModel() ? 'error' : 'normal';
  }

  function parallelTeamDraftState() {
    return {
      active: parallelActive,
      coding: parallelActive && parallelCoding,
      workers: selectedWorkers.slice(),
    };
  }

  function initParallelTeam() {
    const modeButton = el('teamModeParallel');
    if (modeButton && !modeButton.dataset.parallelBound) {
      modeButton.dataset.parallelBound = 'true';
      modeButton.addEventListener('click', chooseParallelTeamMode);
    }
    const codingButton = el('teamModeParallelCoding');
    if (codingButton && !codingButton.dataset.parallelBound) {
      codingButton.dataset.parallelBound = 'true';
      codingButton.addEventListener('click', chooseParallelCodingMode);
    }
    const suiteInput = el('suite');
    if (suiteInput && !suiteInput.dataset.parallelBound) {
      suiteInput.dataset.parallelBound = 'true';
      suiteInput.addEventListener('change', () => {
        if (!parallelActive) return;
        // Refresh the issue, team summary and hero paragraph in both
        // directions without resetting workers, suite or approved files.
        syncParallelTeam();
        if (typeof syncTeamBuilder === 'function') syncTeamBuilder();
        if (typeof preferences === 'function') preferences();
      });
    }
    syncParallelTeam();
  }

  const exported = {
    MIN_WORKERS,
    MAX_WORKERS,
    parallelWorkerCandidates,
    parallelNormalizeWorkerIds,
    parallelTeamIssueModel,
    parallelTeamConsentModel,
    parallelTeamConnectionRevisions,
    fallbackApiProfileIssue,
    isParallelTeamActive,
    isParallelCodingActive,
    parallelTeamWorkers,
    parallelTeamIssue,
    parallelTeamSummary,
    parallelTeamTone,
    parallelTeamDraftState,
    syncParallelTeam,
    chooseParallelTeamMode,
    chooseParallelCodingMode,
    deactivateParallelTeam,
    resetParallelTeam,
    restoreParallelTeamDraft,
    toggleParallelWorker,
  };

  Object.assign(globalThis, exported);
  globalThis.ParallelTeam = exported;
  if (typeof module !== 'undefined') module.exports = exported;

  if (typeof document === 'undefined') return;
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initParallelTeam, { once: true });
  } else {
    queueMicrotask(initParallelTeam);
  }
})();
