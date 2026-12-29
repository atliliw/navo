// Profiles and workflows share one versioned registry. Edit a copy so a
// failed or conflicting save leaves the current composer configuration intact.
// Agents can be local CLI profiles or custom API profiles bound to a
// connection; connection fields and keys live in their own section.
function edit(type, existing, editorOptions = {}) {
  const dialog = el('editor'),
    form = el('editForm'),
    isAgent = type === 'profiles';
  const id = existing?.id || crypto.randomUUID(),
    builtin = ['claude', 'codex'].includes(id);
  form.replaceChildren();
  const heading = head(
    form,
    existing
      ? isAgent
        ? 'Edit agent'
        : 'Edit workflow'
      : isAgent
        ? 'Register agent'
        : 'New workflow',
  );
  heading.classList.add('editorHeader');
  const close = action(heading, '', () => dialog.close(), 'editorClose');
  close.innerHTML = icon('close', 24);
  close.title = t('Close');
  close.setAttribute('aria-label', t('Close'));
  function field(title, tag, value) {
    const wrap = node('label', t(title), '', form),
      input = node(tag, '', '', wrap);
    input.value = value ?? '';
    return input;
  }
  const name = field('Name', 'input', existing?.name);
  name.required = true;
  name.maxLength = 40;
  let apiState = null;
  let cliModel = null;
  let engine = '';
  let engineSelect = null;
  let engineSection = null;
  let instructions, on, primary, secondary, brief, rounds;
  let saveAndUse = null;

  if (isAgent) {
    const initialEngine = existing?.engine || 'api';
    const engineField = node('label', t('Agent type'), '', form);
    engineSelect = node('select', '', '', engineField);
    options(
      engineSelect,
      [
        { id: 'api', name: t('Custom API') },
        { id: 'claude', name: agent('claude') },
        { id: 'codex', name: agent('codex') },
      ],
      initialEngine,
    );
    engineSelect.disabled = builtin;
    if (builtin) engineSelect.title = t('Built-in CLI agents keep their engine.');

    function buildEngineSection() {
      engineSection?.remove();
      engineSection = node('div', '', 'agentEngineSection', form);
      // Insert directly after the agent type field so the model/connection
      // controls stay close to the choice that determines them.
      engineField.after(engineSection);
      engine = engineSelect.value;
      apiState = null;
      cliModel = null;
      if (engine === 'api') {
        apiState = buildApiAgentSection(engineSection, {
          existing: existing?.engine === 'api' ? existing : null,
          profiles: catalog.profiles,
          // Only new agents may start with a preselected connection.
          initialConnectionId: existing ? '' : editorOptions.initialConnectionId,
        });
      } else {
        const modelField = node('label', t('Model ID (optional)'), '', engineSection);
        cliModel = node('input', '', '', modelField);
        cliModel.maxLength = 100;
        cliModel.value = existing?.engine === engine ? existing.model || '' : '';
        cliModel.placeholder = t('Leave blank to use the CLI default.');
      }
    }
    buildEngineSection();
    engineSelect.onchange = buildEngineSection;
    instructions = node('textarea', '', '', node('label', t('Role and instructions'), '', form));
    instructions.value = existing?.instructions || '';
    instructions.placeholder = t('Describe responsibilities and checks.');
    instructions.maxLength = 4000;
    on = node('input', '', '', node('label', t('Enabled'), '', form));
    on.type = 'checkbox';
    on.checked = existing?.enabled ?? true;
  } else {
    primary = field('Lead agent', 'select');
    options(
      primary,
      catalog.profiles.filter((p) => p.enabled || p.id === existing?.lead),
      existing?.lead,
    );
    primary.required = true;
    secondary = field('Reviewer', 'select');
    const update = (id) => {
      options(
        secondary,
        [
          { id: '', name: t('No review') },
          ...catalog.profiles.filter(
            (p) => profilesCanPair(profile(primary.value), p) && (p.enabled || p.id === id),
          ),
        ],
        id,
      );
    };
    update(existing?.reviewer);
    primary.onchange = () => update('');
    rounds = field('Maximum review rounds (2–12)', 'input', existing?.rounds || 4);
    rounds.type = 'number';
    rounds.min = 2;
    rounds.max = 12;
    rounds.required = true;
    brief = field('Shared instructions', 'textarea', existing?.brief);
    brief.maxLength = 4000;
    brief.placeholder = t('Describe the steps and acceptance criteria.');
  }
  // A workflow can be saved as the project default team. This is a separate
  // explicit action: saving the workflow itself does not change the policy.
  if (!isAgent && typeof mountWorkflowPolicyEditor === 'function') {
    const policySection = node('details', '', 'workflowPolicy', form);
    mountWorkflowPolicyEditor(policySection, () => ({
      implementer_id: primary.value,
      diagnostician_id: secondary.value || '',
      repair_target: 'original',
      suggest_on_failure: true,
    }));
  }
  const err = node('div', '', 'error', form);
  err.setAttribute('role', 'alert');
  const actions = node('div', '', 'actions', form);

  function teamPairIssue(items) {
    for (const workflow of items.workflows) {
      if (!workflow.reviewer) continue;
      const lead = items.profiles.find((p) => p.id === workflow.lead);
      const reviewer = items.profiles.find((p) => p.id === workflow.reviewer);
      if (!lead || !reviewer) continue;
      if (lead.id === reviewer.id) {
        return 'A workflow cannot use the same agent twice.';
      }
      if (!profilesCanPair(lead, reviewer)) {
        return 'A workflow would use the same engine twice';
      }
    }
    return '';
  }

  function nextRegistry(value) {
    const next = structuredClone(catalog),
      items = next[type],
      pos = items.findIndex((p) => p.id === id);
    if (!value) items.splice(pos, 1);
    else if (pos < 0) items.push(value);
    else items[pos] = value;
    return { next, items };
  }

  function checkRegistry(value, next, items) {
    if (!value && isAgent && next.workflows.some((f) => [f.lead, f.reviewer].includes(id)))
      throw Error(t('Remove workflow references first.'));
    if (
      value &&
      items.some((p) => p.id !== id && p.name.toLowerCase() === value.name.toLowerCase())
    )
      throw Error(t('Duplicate name'));
    if (!next.profiles.some((p) => p.enabled)) throw Error(t('Keep one agent enabled'));
    if (isAgent) {
      const issue = teamPairIssue(next);
      if (issue) throw Error(t(issue));
    }
  }

  async function save(value, prepare, useAfterSave = false) {
    // Only a new, enabled agent can be opened in the composer right away.
    const useSavedRole = useAfterSave && isAgent && !existing && !!value && value.enabled === true;
    try {
      setSaving(true);
      let { next, items } = nextRegistry(value);
      checkRegistry(value, next, items);
      if (prepare) {
        await prepare();
        ({ next, items } = nextRegistry(value));
        checkRegistry(value, next, items);
      }
      const saved = await api('registry', next);
      catalog = saved;
      dialog.close();
      refreshConnectionViews();
      selectors(lead.value, reviewer.value, flow.value);
      paint(true);
      warn(t('Settings saved'));
      if (useSavedRole) await compose(id).catch((error) => warn(error));
    } catch (e) {
      err.textContent = e.message;
      setSaving(false);
    }
  }

  if (existing && !builtin)
    action(
      actions,
      'Delete',
      () => {
        if (confirm(t('Delete configuration? History will be kept.'))) save(null);
      },
      'danger',
    );

  const submit = node('button', t('Save'), 'primary', actions);
  submit.type = 'submit';
  if (isAgent && !existing) {
    saveAndUse = node('button', t('Save and use'), '', actions);
    saveAndUse.type = 'button';
    saveAndUse.onclick = () => submitForm(true);
    on.onchange = () => setSaving(submit.disabled);
    setSaving(false);
  }

  function setSaving(saving) {
    submit.disabled = saving;
    if (saveAndUse) {
      const available = on.checked && !existing;
      saveAndUse.hidden = !available;
      saveAndUse.disabled = saving || !available;
    }
  }

  function submitForm(useAfterSave = false) {
    if (submit.disabled) return;
    if (useAfterSave && (!isAgent || existing || !on.checked)) return;
    err.textContent = '';
    const base = { name: name.value.trim(), id };
    if (!base.name) {
      name.focus();
      err.textContent = t('Enter a name.');
      return;
    }
    if (isAgent) {
      const nextEngine = engineSelect.value;
      if (nextEngine === 'api') {
        if (!apiState) return;
        const check = apiState.validate();
        if (!check.valid) {
          err.textContent = t(check.errorKey);
          return;
        }
        const read = apiState.read();
        const value = {
          ...base,
          engine: 'api',
          model: read.model,
          instructions: instructions.value.trim(),
          enabled: on.checked,
          connection_id: read.connection_id,
          allow_edits: read.allow_edits,
        };
        // An inline new connection is created first; the returned id is
        // written into the same value before the registry is saved.
        save(
          value,
          async () => {
            value.connection_id = await apiState.prepare();
          },
          useAfterSave,
        );
        return;
      }
      save(
        {
          ...base,
          engine: nextEngine,
          model: (cliModel?.value || '').trim(),
          instructions: instructions.value.trim(),
          enabled: on.checked,
          connection_id: '',
          allow_edits: false,
        },
        undefined,
        useAfterSave,
      );
    } else {
      save({
        ...base,
        lead: primary.value,
        reviewer: secondary.value || null,
        rounds: Number(rounds.value),
        brief: brief.value.trim(),
      });
    }
  }
  form.onsubmit = (e) => {
    e.preventDefault();
    submitForm(false);
  };
  dialog.showModal();
  name.focus();
}
