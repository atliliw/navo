// Project-level team defaults. A policy names an implementer, a diagnostician
// and the repair target for one project. It never starts a model call by
// itself: users confirm every handoff, and unsupported targets are blocked by
// the server before any call is made.
const policyCache = new Map();
const policyWarned = new Set();
let policyTouched = false;
let policyBlocked = false;

// Pure helpers shared by the UI and Node tests.
function policyMockMode(options = {}) {
  if (typeof options?.mock === 'boolean') return options.mock;
  return typeof config !== 'undefined' && !!config && config.mock === true;
}

// Read-only diagnosis can be enforced tool-free for Claude Code and for
// custom API agents (Navo only sends the inline handoff text). Codex stays
// unavailable outside mock mode.
function profileSupportsDiagnosis(profile, options = {}) {
  if (!profile) return false;
  if (profile.engine === 'api' || profile.engine === 'claude') return true;
  if (profile.engine === 'codex') return options.mock === true;
  return false;
}

function policyProfileIssue(id, profiles = [], tools = {}, options = {}) {
  if (!id || typeof id !== 'string') return 'missing';
  const profile = (Array.isArray(profiles) ? profiles : []).find((p) => p && p.id === id);
  if (!profile) return 'missing';
  if (profile.enabled === false) return 'disabled';
  if (profile.engine === 'api') {
    if (typeof apiProfileIssue === 'function') {
      const code = apiProfileIssue(profile, options.connections);
      if (code && code !== 'disabled' && code !== 'missing') return code;
    } else if (!profile.model || !profile.connection_id) {
      return 'model_missing';
    }
    return '';
  }
  if (profile.engine && tools && tools[profile.engine] === false) return 'cli_missing';
  return '';
}

function diagnoseProfileIssue(id, profiles = [], tools = {}, options = {}) {
  const issue = policyProfileIssue(id, profiles, tools, options);
  if (issue) return issue;
  const profile = (Array.isArray(profiles) ? profiles : []).find((p) => p && p.id === id);
  if (!policyMockMode(options) && !profileSupportsDiagnosis(profile, options)) {
    return 'read_only_unavailable';
  }
  return '';
}

function policyIssueText(issue) {
  const messages = {
    disabled: 'The selected agent is disabled. Choose another agent or enable it in Agents.',
    missing: 'The selected agent no longer exists. Choose another agent.',
    cli_missing:
      'The selected agent CLI was not found on PATH. Install it or choose another agent.',
    read_only_unavailable:
      'Read-only diagnosis is unavailable for this agent in desktop mode. Choose a Claude Code or custom API agent.',
    model_missing:
      'The selected API agent has no model ID. Choose another agent or edit it in Agents.',
    connection_missing:
      'The selected API agent has no usable connection. Choose another agent or configure it in Connections.',
    connection_invalid:
      'The selected API connection has an invalid address. Edit the connection in Connections.',
    connection_disabled:
      'The selected API connection is disabled. Enable it in Connections or choose another agent.',
    connection_no_key:
      'The selected API connection has no stored API key. Add a key in Connections or choose another agent.',
  };
  return messages[issue] || '';
}

// Pick an enabled profile that supports real desktop read-only diagnosis:
// Claude Code or a custom API agent. The same profile may diagnose when no
// other suitable profile exists.
function claudeDiagnoseCandidate(profiles = [], tools = {}, avoidId = '', options = {}) {
  const list = Array.isArray(profiles) ? profiles : [];
  const candidates = list.filter(
    (p) =>
      p &&
      p.id &&
      p.enabled !== false &&
      profileSupportsDiagnosis(p, { mock: options.mock === true }) &&
      (p.engine === 'api' || tools?.[p.engine] !== false),
  );
  return (
    candidates.find((p) => p.id !== avoidId) || candidates.find((p) => p.id === avoidId) || null
  );
}

function policyModel(policy, profiles = [], tools = {}, options = {}) {
  if (!policy || typeof policy !== 'object') return null;
  const list = Array.isArray(profiles) ? profiles : [];
  const find = (id) => list.find((p) => p && p.id === id) || null;
  const implementerId = typeof policy.implementer_id === 'string' ? policy.implementer_id : '';
  const diagnosticianId =
    typeof policy.diagnostician_id === 'string' ? policy.diagnostician_id : '';
  const repairTarget =
    typeof policy.repair_target === 'string' && policy.repair_target
      ? policy.repair_target
      : 'original';
  const implementerProfile = find(implementerId);
  const diagnosticianProfile = find(diagnosticianId);
  const issues = [];
  const addIssue = (role, id, check = policyProfileIssue) => {
    const issue = check(id, list, tools, options);
    if (issue) issues.push({ role, id, issue });
  };
  addIssue('implementer', implementerId);
  addIssue('diagnostician', diagnosticianId, diagnoseProfileIssue);
  if (repairTarget !== 'original') addIssue('repair_target', repairTarget);
  const revision = Number(policy.revision);
  const version = Number(policy.version);
  return {
    version: Number.isFinite(version) ? version : 1,
    revision: Number.isFinite(revision) && revision >= 0 ? revision : 0,
    implementer: {
      id: implementerId,
      name: implementerProfile?.name || implementerId,
      engine: implementerProfile?.engine || '',
      issue: policyProfileIssue(implementerId, list, tools, options),
    },
    diagnostician: {
      id: diagnosticianId,
      name: diagnosticianProfile?.name || diagnosticianId,
      engine: diagnosticianProfile?.engine || '',
      issue: diagnoseProfileIssue(diagnosticianId, list, tools, options),
    },
    repairTarget,
    repairTargetName:
      repairTarget === 'original' ? 'original' : find(repairTarget)?.name || repairTarget,
    suggestOnFailure: policy.suggest_on_failure === true,
    issues,
  };
}

function policySavePayload(policy, fields = {}) {
  const revision = Number(policy?.revision);
  return {
    version: 1,
    revision: Number.isFinite(revision) && revision >= 0 ? revision : 0,
    implementer_id: typeof fields.implementer_id === 'string' ? fields.implementer_id : '',
    diagnostician_id: typeof fields.diagnostician_id === 'string' ? fields.diagnostician_id : '',
    repair_target:
      typeof fields.repair_target === 'string' && fields.repair_target
        ? fields.repair_target
        : 'original',
    suggest_on_failure: fields.suggest_on_failure === true,
  };
}

// Selection order: explicit choice for this task, explicitly selected
// workflow, project default, then the current global default. Unavailable
// candidates are skipped and reported through the composer/bar instead of
// being silently replaced.
function selectLeadFromPolicy({
  manualId = '',
  workflow = null,
  policy = null,
  profiles = [],
  tools = {},
  fallbackId = '',
  connections = null,
} = {}) {
  const options = connections ? { connections } : {};
  const available = (id) => !!id && !policyProfileIssue(id, profiles, tools, options);
  const workflowLead = workflow && typeof workflow === 'object' ? workflow.lead : '';
  if (manualId && available(manualId)) return { id: manualId, source: 'manual' };
  if (workflowLead && available(workflowLead)) return { id: workflowLead, source: 'workflow' };
  const implementer = policy && typeof policy === 'object' ? policy.implementer_id : '';
  if (implementer && available(implementer)) return { id: implementer, source: 'policy' };
  if (fallbackId && available(fallbackId)) return { id: fallbackId, source: 'global' };
  return { id: fallbackId || manualId || implementer || '', source: 'fallback' };
}

function repairTargetId(session, policy = null, profiles = [], tools = {}, options = {}) {
  const configured = policy && typeof policy.repair_target === 'string' ? policy.repair_target : '';
  const explicit = configured && configured !== 'original' ? configured : '';
  const original =
    (session && (session.implementer_id || session.assignment?.lead?.id || session.lead_id)) || '';
  const id = explicit || original;
  if (!id) return { id: '', issue: 'missing', source: 'none' };
  return {
    id,
    issue: policyProfileIssue(id, profiles, tools, options),
    source: explicit ? 'policy' : 'original',
  };
}

// The saved policy decides the diagnostician when present. Without a policy,
// real desktop mode suggests an enabled Claude Code profile (the same profile
// as the implementer when needed); mock mode keeps its previous choices. The
// preview and explicit confirmation still gate any model call.
function diagnoseTarget(policy, run, profiles = [], tools = {}, options = {}) {
  const list = Array.isArray(profiles) ? profiles : [];
  const mock = policyMockMode(options);
  const implementerId = run?.implementer_id || run?.assignment?.lead?.id || run?.lead_id || '';
  const implementer = list.find((p) => p && p.id === implementerId) || null;
  if (policy && policy.diagnostician_id) {
    const id = policy.diagnostician_id;
    const profile = list.find((p) => p && p.id === id) || null;
    const baseIssue = policyProfileIssue(id, list, tools, options);
    const diagnoseIssue = diagnoseProfileIssue(id, list, tools, { ...options, mock });
    return {
      id,
      name: profile?.name || id,
      // Disabled, missing or CLI-missing roles block the action. A real-mode
      // Codex target stays selectable so the preview can explain the limit and
      // offer an explicit switch to Claude instead of silently replacing it.
      issue: baseIssue,
      diagnoseIssue,
      readOnlyUnavailable: diagnoseIssue === 'read_only_unavailable',
      fromPolicy: true,
      suggest: policy.suggest_on_failure === true,
    };
  }
  const available = list.filter(
    (p) => p && p.enabled !== false && policyProfileIssue(p.id, list, tools, options) === '',
  );
  if (!mock) {
    const candidates = list.filter(
      (p) => p && p.enabled !== false && profileSupportsDiagnosis(p, { mock: false }),
    );
    const fallback =
      candidates.find((p) => p.id !== implementerId) ||
      candidates.find((p) => p.id === implementerId);
    return fallback
      ? {
          id: fallback.id,
          name: fallback.name,
          issue: '',
          fromPolicy: false,
          suggest: false,
        }
      : null;
  }
  const fallback =
    available.find(
      (p) => p.id !== implementerId && (!implementer || p.engine !== implementer.engine),
    ) || available.find((p) => p.id !== implementerId);
  return fallback
    ? {
        id: fallback.id,
        name: fallback.name,
        issue: '',
        fromPolicy: false,
        suggest: false,
      }
    : null;
}

function policyDefaultFields(profilesList = null, toolsMap = null, options = {}) {
  const profiles = profilesList || (typeof catalog !== 'undefined' ? catalog.profiles || [] : []);
  const tools = toolsMap || (typeof config !== 'undefined' ? config.tools || {} : {});
  const mock = policyMockMode(options);
  const available = profiles.filter(
    (p) => p && p.enabled !== false && policyProfileIssue(p.id, profiles, tools, options) === '',
  );
  const list = available.length ? available : profiles;
  const first = list[0];
  if (!mock) {
    const candidates = list.filter((p) => p && profileSupportsDiagnosis(p, { mock: false }));
    const diagnose =
      candidates.find((p) => p.id !== first?.id) ||
      candidates.find((p) => p.id === first?.id) ||
      candidates[0];
    return {
      implementer_id: first?.id || '',
      diagnostician_id: diagnose?.id || '',
      repair_target: 'original',
      suggest_on_failure: true,
    };
  }
  const second =
    list.find((p) => p && p.id !== first?.id && p.engine !== first?.engine) ||
    list.find((p) => p && p.id !== first?.id) ||
    first;
  return {
    implementer_id: first?.id || '',
    diagnostician_id: second?.id || '',
    repair_target: 'original',
    suggest_on_failure: true,
  };
}

// Browser state and API access.
function policyBrowserOptions() {
  return {
    mock: policyMockMode(),
    connections: typeof apiConnections !== 'undefined' ? apiConnections : [],
  };
}

function policyForWorkspace(workspace) {
  const project = workspace || (typeof config !== 'undefined' && config ? config.workspace : '');
  const record = policyCache.get(project);
  return record?.status === 'ready' ? record.data : null;
}

async function ensureProjectPolicy(project, force = false) {
  if (!project) return null;
  const existing = policyCache.get(project);
  if (!force && existing?.status === 'ready') {
    renderPolicyBar();
    return existing.data;
  }
  if (!force && existing?.status === 'loading' && existing.promise) return existing.promise;
  const record = {
    status: 'loading',
    data: existing?.data ?? null,
    error: '',
    promise: null,
  };
  policyCache.set(project, record);
  record.promise = api('project-policy?project=' + encodeURIComponent(project))
    .then((data) => {
      const clean = data && typeof data === 'object' ? data : null;
      if (policyCache.get(project) === record)
        policyCache.set(project, {
          status: 'ready',
          data: clean,
          error: '',
          promise: null,
        });
      refreshPolicyViews();
      return clean;
    })
    .catch((error) => {
      if (policyCache.get(project) === record) {
        if (error.status === 404)
          policyCache.set(project, {
            status: 'ready',
            data: null,
            error: '',
            promise: null,
          });
        else
          policyCache.set(project, {
            status: 'error',
            data: null,
            error: error.message || String(error),
            promise: null,
          });
      }
      renderPolicyBar();
      return null;
    });
  renderPolicyBar();
  return record.promise;
}

function notePolicySession(next) {
  const explicit = !!next?.assignment || (typeof selected !== 'undefined' && !!selected);
  policyBlocked = explicit;
  policyTouched = explicit;
}

function noteTeamManual() {
  policyTouched = true;
}

function refreshPolicyViews() {
  renderPolicyBar();
  applyProjectPolicyDefault();
  if (typeof render === 'function' && typeof page !== 'undefined' && page === 'chat') {
    if (typeof lastRender !== 'undefined') lastRender = '';
    render();
  }
}

function applyProjectPolicyDefault(force = false) {
  if (typeof config === 'undefined' || !config) return;
  if (!force && (policyTouched || policyBlocked)) return;
  if (typeof selected !== 'undefined' && selected) return;
  if (typeof page !== 'undefined' && page !== 'chat') return;
  const record = policyCache.get(config.workspace);
  if (!record || record.status !== 'ready' || !record.data) return;
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = config.tools || {};
  const model = policyModel(record.data, profiles, tools, policyBrowserOptions());
  if (!model?.implementer?.id) return;
  if (model.implementer.issue) {
    const key = config.workspace + ':' + model.implementer.id;
    if (!policyWarned.has(key)) {
      policyWarned.add(key);
      warn(t('Project default agent is unavailable. Choose a team for this task.'));
    }
    return;
  }
  if (typeof selectors !== 'function' || !el('lead')) return;
  if (el('flow')?.value) return;
  if (el('lead').value === model.implementer.id) return;
  selectors(model.implementer.id, el('reviewer')?.value || '', '');
}

function renderPolicyBar() {
  const bar = el('policyBar');
  if (!bar) return;
  const visible =
    typeof config !== 'undefined' &&
    !!config &&
    typeof page !== 'undefined' &&
    page === 'chat' &&
    typeof current !== 'undefined' &&
    !current &&
    !!config.workspace;
  if (!visible) {
    bar.hidden = true;
    bar.replaceChildren();
    return;
  }
  const project = config.workspace;
  const record = policyCache.get(project);
  // Keep ordinary chat unchanged when the project has no saved policy.
  if (!record || record.status !== 'ready' || !record.data) {
    bar.hidden = true;
    bar.replaceChildren();
    return;
  }
  bar.hidden = false;
  bar.replaceChildren();
  const line = node('div', '', 'policyLine', bar);
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = config.tools || {};
  const model = policyModel(record.data, profiles, tools, policyBrowserOptions());
  if (!model) {
    bar.hidden = true;
    return;
  }
  if (model.issues.length) {
    node('span', t('Project default team needs attention'), 'policyText warn', line);
    action(line, 'Fix team', () => openPolicyDialog(), 'policyAction subtle');
    return;
  }
  const parts = [];
  if (model.implementer.name)
    parts.push(format('{name} implements', { name: model.implementer.name }));
  if (model.diagnostician.name)
    parts.push(format('failure can ask {name} to diagnose', { name: model.diagnostician.name }));
  const button = action(line, '', () => openPolicyDialog(), 'policyBarButton');
  button.textContent = parts.join(' · ') || t('Project default team');
  button.setAttribute('aria-label', t('Edit project default team'));
  button.title = t('Project default team. Click to edit. Manual changes affect only this task.');
}

function buildPolicyFields(parent, initial = {}, prefix = 'policy') {
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = typeof config !== 'undefined' ? config.tools || {} : {};
  const mock = policyMockMode();
  const options = policyBrowserOptions();
  const issueShortKeys = {
    disabled: 'Disabled',
    cli_missing: 'CLI not found',
    read_only_unavailable: 'Read-only diagnosis unavailable',
    model_missing: 'Model missing',
    connection_missing: 'Connection missing',
    connection_invalid: 'Connection invalid',
    connection_disabled: 'Connection disabled',
    connection_no_key: 'No key stored',
  };
  const labelFor = (profile, role = 'implementer') => {
    const issue =
      role === 'diagnostician'
        ? diagnoseProfileIssue(profile.id, profiles, tools, options)
        : policyProfileIssue(profile.id, profiles, tools, options);
    const suffix = issue ? issueShortKeys[issue] || policyIssueText(issue) : '';
    return profile.name + (suffix ? ' · ' + t(suffix) : '');
  };
  const selectField = (title, id) => {
    const label = node('label', t(title), '', parent);
    const select = node('select', '', '', label);
    select.id = prefix + id;
    return select;
  };
  const implementer = selectField('Implementer', 'Implementer');
  options(
    implementer,
    profiles.map((p) => ({ id: p.id, name: labelFor(p, 'implementer') })),
    initial.implementer_id || '',
  );
  const diagnostician = selectField('Diagnostician', 'Diagnostician');
  options(
    diagnostician,
    profiles.map((p) => ({ id: p.id, name: labelFor(p, 'diagnostician') })),
    initial.diagnostician_id || '',
  );
  const diagnoseHint = node('div', '', 'policyNote policyDiagnoseHint', parent);
  const refreshDiagnoseHint = () => {
    diagnoseHint.replaceChildren();
    const issue = diagnoseProfileIssue(diagnostician.value, profiles, tools, options);
    if (!issue) {
      diagnoseHint.hidden = true;
      return;
    }
    diagnoseHint.hidden = false;
    node('div', t(policyIssueText(issue)), '', diagnoseHint);
    if (issue === 'read_only_unavailable') {
      const claude = claudeDiagnoseCandidate(profiles, tools, implementer.value, options);
      if (claude) {
        const use = action(
          diagnoseHint,
          '',
          () => {
            diagnostician.value = claude.id;
            refreshDiagnoseHint();
          },
          'subtle',
        );
        use.textContent = format('Use {name} for diagnosis', { name: claude.name });
      }
    }
  };
  implementer.onchange = refreshDiagnoseHint;
  diagnostician.onchange = refreshDiagnoseHint;
  refreshDiagnoseHint();
  const repair = selectField('Repair target', 'RepairTarget');
  options(
    repair,
    [
      { id: 'original', name: t('Original implementer') },
      ...profiles.map((p) => ({ id: p.id, name: labelFor(p, 'repair_target') })),
    ],
    initial.repair_target || 'original',
  );
  const checkLabel = node('label', '', 'policyCheck', parent);
  const check = node('input', '', '', checkLabel);
  check.type = 'checkbox';
  check.id = prefix + 'Suggest';
  check.checked = initial.suggest_on_failure !== false;
  node('span', t('Suggest diagnosis after a failed verification'), '', checkLabel);
  // Optional example only. It fills the fields without saving or calling a
  // model, and only appears when both example agents can diagnose.
  const implementerProfile = profiles.find(
    (p) => p.engine === 'claude' && p.enabled !== false && tools[p.engine] !== false,
  );
  const diagnosticianProfile = profiles.find(
    (p) =>
      p.engine === 'codex' &&
      p.enabled !== false &&
      tools[p.engine] !== false &&
      diagnoseProfileIssue(p.id, profiles, tools, options) === '',
  );
  if (implementerProfile && diagnosticianProfile) {
    const exampleRow = node('div', '', 'policyExample', parent);
    const example = action(
      exampleRow,
      '',
      () => {
        implementer.value = implementerProfile.id;
        diagnostician.value = diagnosticianProfile.id;
        repair.value = 'original';
        check.checked = true;
        refreshDiagnoseHint();
      },
      'subtle',
    );
    example.textContent = format('Example: {implementer} implements · {diagnostician} diagnoses', {
      implementer: implementerProfile.name,
      diagnostician: diagnosticianProfile.name,
    });
    example.title = t('Optional example only. Review the fields and save to use it.');
  }
  node(
    'div',
    t(
      'Diagnosis has no tools or file access and only receives the inline handoff text. Claude Code and custom API agents support read-only diagnosis; Codex diagnosis is unavailable on the desktop.',
    ),
    'policyNote',
    parent,
  );
  return {
    implementer,
    diagnostician,
    repairTarget: repair,
    suggest: check,
    read: () => ({
      implementer_id: implementer.value,
      diagnostician_id: diagnostician.value,
      repair_target: repair.value || 'original',
      suggest_on_failure: check.checked,
    }),
  };
}

async function savePolicyFromFields(project, policy, values, errEl) {
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = typeof config !== 'undefined' ? config.tools || {} : {};
  const options = policyBrowserOptions();
  let issue = '';
  if (!values.implementer_id || !values.diagnostician_id) issue = 'choose';
  else
    issue =
      policyProfileIssue(values.implementer_id, profiles, tools, options) ||
      diagnoseProfileIssue(values.diagnostician_id, profiles, tools, options) ||
      (values.repair_target && values.repair_target !== 'original'
        ? policyProfileIssue(values.repair_target, profiles, tools, options)
        : '');
  if (issue === 'choose') {
    errEl.textContent = t('Choose an implementer and a diagnostician.');
    return null;
  }
  if (issue) {
    errEl.textContent = t(policyIssueText(issue));
    return null;
  }
  const payload = policySavePayload(policy, values);
  const saved = await api('project-policy?project=' + encodeURIComponent(project), payload, 'PUT');
  const clean =
    saved && typeof saved === 'object'
      ? { ...payload, revision: payload.revision + 1, ...saved }
      : { ...payload, revision: payload.revision + 1 };
  policyCache.set(project, {
    status: 'ready',
    data: clean,
    error: '',
    promise: null,
  });
  return clean;
}

async function openPolicyDialog() {
  const dialog = el('policyDialog'),
    form = el('policyForm');
  if (!dialog || !form || !config?.workspace) return;
  const project = config.workspace;
  form.replaceChildren();
  el('policyTitle').textContent = t('Project default team');
  node('p', format('Project · {path}', { path: project }), 'meta policyProject', form);
  node('div', t('Loading project default team…'), 'meta', form);
  if (!dialog.open) dialog.showModal();
  await ensureProjectPolicy(project, true);
  if (!dialog.open) return;
  const record = policyCache.get(project);
  form.replaceChildren();
  el('policyTitle').textContent = t('Project default team');
  node('p', format('Project · {path}', { path: project }), 'meta policyProject', form);
  if (record?.status === 'error') {
    node('div', t('Project default team could not be loaded.'), 'error', form);
    const retryRow = node('div', '', 'policyActions', form);
    action(retryRow, 'Retry', () => openPolicyDialog(), 'subtle');
    action(retryRow, 'Cancel', () => dialog.close(), 'subtle');
    return;
  }
  const policy = record?.data || null;
  const fields = buildPolicyFields(
    form,
    policy || policyDefaultFields(null, null, policyBrowserOptions()),
    'policy',
  );
  node(
    'div',
    t(
      'Saved for this project. It is used when you do not pick a team or workflow for a task. Manual changes affect only that task.',
    ),
    'policyNote',
    form,
  );
  node(
    'div',
    t(
      'Saving a default never starts a model call. You still confirm every handoff before it is sent.',
    ),
    'policyNote',
    form,
  );
  const err = node('div', '', 'error policyError', form);
  err.setAttribute('role', 'alert');
  const actions = node('div', '', 'policyActions', form);
  action(actions, 'Cancel', () => dialog.close(), 'subtle');
  const save = action(
    actions,
    'Save project default',
    async () => {
      if (save.disabled) return;
      err.textContent = '';
      save.disabled = true;
      try {
        const saved = await savePolicyFromFields(project, policy, fields.read(), err);
        if (!saved) {
          save.disabled = false;
          return;
        }
        dialog.close();
        policyWarned.delete(project);
        refreshPolicyViews();
        if (typeof preferences === 'function') preferences();
        warn(t('Project default saved'));
      } catch (error) {
        save.disabled = false;
        if (error.status === 409 || error.status === 412) {
          warn(
            t(
              'Project default was changed elsewhere. Review the latest version before saving again.',
            ),
          );
          await openPolicyDialog();
          return;
        }
        err.textContent = error.message || t('Could not save project default.');
      }
    },
    'primary',
  );
  save.type = 'button';
}

async function mountWorkflowPolicyEditor(container, defaultsFn) {
  if (!container || !config?.workspace) return;
  const project = config.workspace;
  container.replaceChildren();
  node('summary', t('Project default team'), '', container);
  const body = node('div', '', 'workflowPolicyBody', container);
  node('div', t('Loading project default team…'), 'meta', body);
  await ensureProjectPolicy(project, true);
  if (!el('editor')?.open) return;
  const record = policyCache.get(project);
  body.replaceChildren();
  if (record?.status === 'error') {
    node('div', t('Project default team could not be loaded.'), 'error', body);
    action(body, 'Retry', () => mountWorkflowPolicyEditor(container, defaultsFn), 'subtle');
    return;
  }
  const policy = record?.data || null;
  const defaults = typeof defaultsFn === 'function' ? defaultsFn() : defaultsFn || {};
  const initial = {
    implementer_id: defaults.implementer_id || policy?.implementer_id || '',
    diagnostician_id: defaults.diagnostician_id || policy?.diagnostician_id || '',
    repair_target: defaults.repair_target || policy?.repair_target || 'original',
    suggest_on_failure:
      policy && typeof policy.suggest_on_failure === 'boolean'
        ? policy.suggest_on_failure
        : defaults.suggest_on_failure !== undefined
          ? defaults.suggest_on_failure
          : true,
  };
  const fields = buildPolicyFields(body, initial, 'wfPolicy');
  node(
    'div',
    t(
      'Saves implementer, diagnostician and repair target for this project. Workflow fields are not changed.',
    ),
    'policyNote',
    body,
  );
  const err = node('div', '', 'error policyError', body);
  err.setAttribute('role', 'alert');
  const actions = node('div', '', 'policyActions', body);
  const save = action(
    actions,
    'Save as project default',
    async () => {
      if (save.disabled) return;
      err.textContent = '';
      save.disabled = true;
      try {
        const saved = await savePolicyFromFields(project, policy, fields.read(), err);
        if (!saved) {
          save.disabled = false;
          return;
        }
        policyWarned.delete(project);
        refreshPolicyViews();
        warn(t('Saved as project default.'));
      } catch (error) {
        save.disabled = false;
        if (error.status === 409 || error.status === 412) {
          warn(
            t(
              'Project default was changed elsewhere. Review the latest version before saving again.',
            ),
          );
          await mountWorkflowPolicyEditor(container, defaultsFn);
          return;
        }
        err.textContent = error.message || t('Could not save project default.');
      }
    },
    'primary',
  );
  save.type = 'button';
}

function diagnoseTargetFor(run) {
  const tools = typeof config !== 'undefined' && config ? config.tools || {} : {};
  const workspace =
    run?.workspace || (typeof config !== 'undefined' && config ? config.workspace : '');
  const policy = policyForWorkspace(workspace);
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  return diagnoseTarget(policy, run, profiles, tools, policyBrowserOptions());
}

function returnTargetFor(run) {
  const tools = typeof config !== 'undefined' && config ? config.tools || {} : {};
  const workspace =
    run?.workspace || (typeof config !== 'undefined' && config ? config.workspace : '');
  const policy = policyForWorkspace(workspace);
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const target = repairTargetId(run, policy, profiles, tools, policyBrowserOptions());
  if (!target.id) return null;
  const profile = profiles.find((p) => p.id === target.id);
  return {
    id: target.id,
    name: profile?.name || target.id,
    issue: target.issue,
    source: target.source,
  };
}

if (typeof document !== 'undefined') {
  const closePolicy = el('policyClose');
  if (closePolicy) closePolicy.onclick = () => el('policyDialog').close();
  const dialog = el('policyDialog');
  if (dialog)
    dialog.addEventListener('close', () => {
      const form = el('policyForm');
      if (form) form.replaceChildren();
    });
  const form = el('policyForm');
  if (form) form.onsubmit = (event) => event.preventDefault();
}

if (typeof module !== 'undefined')
  module.exports = {
    policyMockMode,
    policyProfileIssue,
    diagnoseProfileIssue,
    policyIssueText,
    claudeDiagnoseCandidate,
    policyModel,
    policySavePayload,
    selectLeadFromPolicy,
    repairTargetId,
    diagnoseTarget,
    policyDefaultFields,
    policyForWorkspace,
    diagnoseTargetFor,
    returnTargetFor,
  };
