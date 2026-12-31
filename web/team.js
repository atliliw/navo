// Chat composer team builder. The original #lead, #reviewer, #peer and #flow
// controls stay authoritative; this layer only makes their state discoverable
// and keeps the visible team summary in sync with existing handlers.
(function () {
  'use strict';

  let syncing = false;

  function teamElements() {
    return {
      builder: el('teamBuilder'),
      lead: el('lead'),
      reviewer: el('reviewer'),
      peer: el('peer'),
      flow: el('flow'),
      single: el('teamModeSingle'),
      team: el('teamModeTeam'),
      parallel: el('teamModeParallel'),
      parallelCoding: el('teamModeParallelCoding'),
      leadRole: el('leadRole'),
      reviewerRole: el('reviewerRole'),
      relation: el('teamRelation'),
      leadIcon: el('leadIcon'),
      reviewerIcon: el('reviewerIcon'),
      leadMeta: el('leadMeta'),
      reviewerMeta: el('reviewerMeta'),
      leadIssue: el('leadIssue'),
      reviewerIssue: el('reviewerIssue'),
      workflowNote: el('teamWorkflowNote'),
      summary: el('teamSummary'),
    };
  }

  function resolveProfile(id) {
    return id && typeof profile === 'function' ? profile(id) || null : null;
  }

  function engineName(engine) {
    return typeof agent === 'function' ? agent(engine) : '';
  }

  function modelName(person) {
    const model = String(person?.model || '').trim();
    if (model) return model;
    return t(person?.engine === 'api' ? 'Model missing' : 'Default model');
  }

  function optionLabel(person) {
    const parts = [person.name];
    const engine = engineName(person.engine);
    if (engine && person.name.trim().toLowerCase() !== engine.toLowerCase()) parts.push(engine);
    // Keep CLI default-model labels concise; custom models still identify their
    // model and API profiles still flag a missing model ID.
    const model = String(person?.model || '').trim();
    if (model) parts.push(model);
    else if (person.engine === 'api') parts.push(t('Model missing'));
    return parts.join(' · ');
  }

  function roleMeta(person) {
    if (!person) return '';
    const engine = engineName(person.engine);
    return [engine, modelName(person)].filter(Boolean).join(' · ');
  }

  function roleIssue(person) {
    if (!person) return '';
    if (!person.enabled) return t('Enable matching agents first');
    if (typeof isApiProfile === 'function' && isApiProfile(person)) {
      const code = typeof apiProfileIssue === 'function' ? apiProfileIssue(person) : '';
      return code && typeof apiProfileIssueMessage === 'function'
        ? t(apiProfileIssueMessage(code))
        : '';
    }
    const tools = typeof config !== 'undefined' && config ? config.tools || {} : {};
    if (tools[person.engine] === false) {
      return format(
        '{name} CLI not found. Install it on PATH and restart Navo, or choose a custom API agent.',
        { name: engineName(person.engine) },
      );
    }
    return '';
  }

  function decorateOptions(select) {
    if (!select) return;
    for (const option of Array.from(select.options)) {
      const person = resolveProfile(option.value);
      if (!person) continue;
      const text = optionLabel(person);
      if (option.textContent !== text) option.textContent = text;
    }
  }

  function renderRoleIcon(node, person, fallback) {
    if (!node) return;
    const engine = person?.engine && icons[person.engine] ? person.engine : fallback;
    node.className = person?.engine && icons[person.engine] ? person.engine : '';
    node.innerHTML = typeof icon === 'function' ? icon(engine, 16) : '';
  }

  function renderRole(nodes, role, person) {
    const isLead = role === 'lead';
    const iconNode = isLead ? nodes.leadIcon : nodes.reviewerIcon;
    const metaNode = isLead ? nodes.leadMeta : nodes.reviewerMeta;
    const issueNode = isLead ? nodes.leadIssue : nodes.reviewerIssue;
    const card = isLead ? nodes.leadRole : nodes.reviewerRole;
    renderRoleIcon(iconNode, person, isLead ? 'claude' : 'api');
    if (metaNode) {
      const ready = typeof config !== 'undefined' && !!config;
      const text = !ready
        ? ''
        : roleMeta(person) ||
          t(isLead ? 'No enabled agent selected' : 'No compatible reviewer available');
      metaNode.textContent = text;
      metaNode.title = text;
      // The picker already shows engine and model; keep the status line only
      // when it explains a missing or unavailable role.
      metaNode.hidden = !!(ready && person && roleMeta(person));
    }
    const issue = roleIssue(person);
    if (issueNode) {
      issueNode.hidden = !issue;
      issueNode.textContent = issue;
    }
    if (card) card.classList.toggle('has-issue', !!issue);
  }

  function workflowFor(id) {
    if (!id || typeof catalog === 'undefined') return null;
    return (catalog.workflows || []).find((workflow) => workflow.id === id) || null;
  }

  function summaryState(nodes, team, workflow, workflowActive, leadPerson, reviewerPerson) {
    if (typeof config === 'undefined' || !config) return { text: '', tone: 'normal' };
    const leadName =
      leadPerson?.name || (nodes.lead.value ? engineName(nodes.lead.value) : '') || t('Lead');
    const reviewerName =
      reviewerPerson?.name ||
      (nodes.reviewer?.value ? engineName(nodes.reviewer.value) : '') ||
      t('Reviewer');
    const issue = typeof teamIssue === 'function' ? teamIssue() : '';
    if (issue) return { text: issue, tone: 'error' };
    const parallel = typeof isParallelTeamActive === 'function' && isParallelTeamActive();
    if (parallel) {
      return {
        text:
          typeof parallelTeamSummary === 'function' ? parallelTeamSummary() : t('Parallel team'),
        tone: typeof parallelTeamTone === 'function' ? parallelTeamTone() : 'normal',
      };
    }
    if (workflowActive && workflow) {
      const text = team
        ? format('Workflow {name}: {lead} runs first, then {reviewer} reviews in sequence.', {
            name: workflow.name,
            lead: leadName,
            reviewer: reviewerName,
          })
        : format('Workflow {name} runs {lead} as a single agent.', {
            name: workflow.name,
            lead: leadName,
          });
      return { text, tone: 'normal' };
    }
    if (team) {
      const sameModel =
        typeof sameModelReview === 'function' &&
        typeof apiConnections !== 'undefined' &&
        sameModelReview(leadPerson, reviewerPerson, apiConnections);
      const text = format(
        'Sequential review: {lead} runs first, then {reviewer} reviews the result.',
        { lead: leadName, reviewer: reviewerName },
      );
      return {
        text: sameModel
          ? text + ' ' + t('Same connection and model: not an independent model check.')
          : text,
        tone: sameModel ? 'warn' : 'normal',
      };
    }
    return {
      text: format('Single agent: {lead} works alone.', { lead: leadName }),
      tone: 'normal',
    };
  }

  function renderMode(nodes, team, locked, workflowActive, parallel, coding) {
    const singleDisabled = locked || workflowActive;
    const teamDisabled =
      locked || workflowActive || !nodes.reviewer?.value || (nodes.peer.disabled && !team);
    const parallelDisabled = locked || workflowActive;
    if (nodes.single) {
      nodes.single.setAttribute('aria-pressed', String(!team && !parallel));
      nodes.single.disabled = singleDisabled;
    }
    if (nodes.team) {
      nodes.team.setAttribute('aria-pressed', String(team && !parallel));
      nodes.team.disabled = teamDisabled;
      const needsReviewer = teamDisabled && !locked && !workflowActive;
      nodes.team.title = needsReviewer
        ? t('No compatible reviewer is available for this lead agent.')
        : '';
      nodes.team.setAttribute('aria-label', t('Agent team'));
    }
    if (nodes.parallel) {
      nodes.parallel.setAttribute('aria-pressed', String(parallel && !coding));
      nodes.parallel.disabled = parallelDisabled;
      nodes.parallel.setAttribute('aria-label', t('Parallel team'));
      nodes.parallel.title = workflowActive ? t('Choose Custom team to use a parallel team.') : '';
    }
    if (nodes.parallelCoding) {
      nodes.parallelCoding.setAttribute('aria-pressed', String(parallel && coding));
      nodes.parallelCoding.disabled = parallelDisabled;
      nodes.parallelCoding.setAttribute('aria-label', t('Parallel coding'));
      nodes.parallelCoding.title = workflowActive
        ? t('Choose Custom team to use a parallel team.')
        : t('Workers edit approved files in isolated worktrees; the lead merges results.');
    }
    if (nodes.single) nodes.single.setAttribute('aria-label', t('Single agent'));
  }

  function renderWorkflowNote(nodes, workflowId, workflow) {
    if (!nodes.workflowNote) return;
    if (!workflowId) {
      nodes.workflowNote.hidden = true;
      nodes.workflowNote.textContent = '';
      return;
    }
    const name =
      workflow?.name || nodes.flow?.selectedOptions?.[0]?.textContent?.trim() || workflowId;
    nodes.workflowNote.hidden = false;
    nodes.workflowNote.textContent = format('Workflow: {name}', { name });
  }

  function renderTeam(nodes) {
    const locked = !!nodes.flow?.disabled;
    const workflowId = nodes.flow?.value || '';
    const workflow = workflowFor(workflowId);
    const parallelKnown = typeof isParallelTeamActive === 'function';
    // A workflow or sequential team choice supersedes the parallel mode;
    // clear the parallel flag so incompatible modes can never be dispatched.
    if (workflowId && parallelKnown && isParallelTeamActive()) {
      if (typeof deactivateParallelTeam === 'function') deactivateParallelTeam();
    }
    let parallel = !workflowId && parallelKnown && isParallelTeamActive();
    let team = !!nodes.peer.checked;
    if (parallel && team) {
      if (typeof deactivateParallelTeam === 'function') deactivateParallelTeam();
      parallel = false;
    }
    const coding =
      parallel && typeof isParallelCodingActive === 'function' && isParallelCodingActive();
    nodes.builder.classList.toggle('is-team', team);
    nodes.builder.classList.toggle('is-single', !team && !parallel);
    nodes.builder.classList.toggle('is-parallel', parallel);
    nodes.builder.classList.toggle('is-parallel-coding', coding);
    nodes.builder.classList.toggle('is-locked', locked);
    const reviewerVisible = team && !nodes.reviewer.hidden;
    if (nodes.reviewerRole) nodes.reviewerRole.hidden = !reviewerVisible;
    if (nodes.relation) nodes.relation.hidden = !reviewerVisible;
    renderMode(nodes, team, locked, !!workflowId, parallel, coding);
    renderWorkflowNote(nodes, workflowId, workflow);
    decorateOptions(nodes.lead);
    decorateOptions(nodes.reviewer);
    const leadPerson = resolveProfile(nodes.lead.value);
    const reviewerPerson = resolveProfile(nodes.reviewer?.value);
    renderRole(nodes, 'lead', leadPerson);
    renderRole(nodes, 'reviewer', reviewerPerson);
    const summary = summaryState(nodes, team, workflow, !!workflowId, leadPerson, reviewerPerson);
    if (nodes.summary) {
      nodes.summary.textContent = summary.text;
      nodes.summary.title = summary.text;
      nodes.summary.classList.toggle('is-warn', summary.tone === 'warn');
      nodes.summary.classList.toggle('is-error', summary.tone === 'error');
    }
  }

  function syncTeamBuilder() {
    if (syncing) return;
    const nodes = teamElements();
    if (!nodes.builder || !nodes.lead || !nodes.reviewer || !nodes.peer) return;
    syncing = true;
    try {
      renderTeam(nodes);
      if (typeof syncParallelTeam === 'function') syncParallelTeam();
    } finally {
      syncing = false;
    }
  }

  function chooseTeamMode(team) {
    const nodes = teamElements();
    if (!nodes.peer || !nodes.builder) return;
    if (nodes.peer.disabled || nodes.flow?.disabled || nodes.flow?.value) return;
    if (team && !nodes.reviewer?.value) return;
    const parallelActive = typeof isParallelTeamActive === 'function' && isParallelTeamActive();
    if (parallelActive && typeof deactivateParallelTeam === 'function') deactivateParallelTeam();
    if (nodes.peer.checked === team) {
      if (parallelActive) {
        if (typeof noteTeamManual === 'function') noteTeamManual();
        if (typeof preferences === 'function') preferences();
        else syncTeamBuilder();
      }
      return;
    }
    nodes.peer.checked = team;
    // Trigger the existing change handler so validation, storage and drafts
    // continue to follow the original #peer checkbox.
    nodes.peer.dispatchEvent(new Event('change', { bubbles: true }));
    syncTeamBuilder();
  }

  function bindControls(nodes) {
    if (nodes.single && !nodes.single.dataset.teamBound) {
      nodes.single.dataset.teamBound = 'true';
      nodes.single.addEventListener('click', () => chooseTeamMode(false));
    }
    if (nodes.team && !nodes.team.dataset.teamBound) {
      nodes.team.dataset.teamBound = 'true';
      nodes.team.addEventListener('click', () => chooseTeamMode(true));
    }
    for (const control of [nodes.peer, nodes.lead, nodes.reviewer, nodes.flow]) {
      if (control && !control.dataset.teamBound) {
        control.dataset.teamBound = 'true';
        control.addEventListener('change', syncTeamBuilder);
      }
    }
  }

  function initTeamBuilder() {
    const nodes = teamElements();
    if (!nodes.builder || !nodes.lead || !nodes.reviewer || !nodes.peer) return;
    bindControls(nodes);
    syncTeamBuilder();
  }

  // app.js and manager.js call this explicitly after preferences and selector
  // locking change, so the builder never patches or observes their functions.
  globalThis.syncTeamBuilder = syncTeamBuilder;
  if (typeof module !== 'undefined') module.exports = { syncTeamBuilder };

  if (typeof document === 'undefined') return;
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initTeamBuilder, { once: true });
  } else {
    queueMicrotask(initTeamBuilder);
  }
})();
