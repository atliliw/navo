// Profiles and workflows share one versioned registry. Edit a copy so a
// failed or conflicting save leaves the current composer configuration intact.
function edit(type, existing) {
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
  action(heading, '×', () => dialog.close());
  function field(title, tag, value) {
    const wrap = node('label', t(title), '', form),
      input = node(tag, '', '', wrap);
    input.value = value ?? '';
    return input;
  }
  const name = field('Name', 'input', existing?.name);
  name.required = true;
  name.maxLength = 40;
  let engine, model, instructions, on, primary, secondary, brief, rounds;
  if (isAgent) {
    engine = field('Engine', 'select');
    options(
      engine,
      ['claude', 'codex'].map((id) => ({ id, name: agent(id) })),
      existing?.engine,
    );
    engine.disabled = builtin;
    model = field('Model ID (optional)', 'input', existing?.model);
    model.maxLength = 100;
    instructions = field('Role and instructions', 'textarea', existing?.instructions);
    instructions.placeholder = t('Describe responsibilities and checks.');
    instructions.maxLength = 4000;
    on = field('Enabled', 'input');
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
    const update = (id) =>
      options(
        secondary,
        [
          { id: '', name: t('No review') },
          ...catalog.profiles.filter(
            (p) => p.engine !== profile(primary.value)?.engine && (p.enabled || p.id === id),
          ),
        ],
        id,
      );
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
  const err = node('div', '', 'error', form);
  const actions = node('div', '', 'actions', form);
  async function save(value) {
    const next = structuredClone(catalog);
    const items = next[type],
      pos = items.findIndex((p) => p.id === id);
    if (!value) items.splice(pos, 1);
    else if (pos < 0) items.push(value);
    else items[pos] = value;
    try {
      if (!value && isAgent && next.workflows.some((f) => [f.lead, f.reviewer].includes(id)))
        throw Error(t('Remove workflow references first.'));
      if (
        value &&
        items.some((p) => p.id !== id && p.name.toLowerCase() === value.name.toLowerCase())
      )
        throw Error(t('Duplicate name'));
      if (!next.profiles.some((p) => p.enabled)) throw Error(t('Keep one agent enabled'));
      if (
        isAgent &&
        next.workflows.some(
          (f) =>
            f.reviewer &&
            items.find((p) => p.id === f.lead)?.engine ===
              items.find((p) => p.id === f.reviewer)?.engine,
        )
      )
        throw Error(t('A workflow would use the same engine twice'));
      submit.disabled = true;
      catalog = await api('registry', next);
      dialog.close();
      selectors(lead.value, reviewer.value, flow.value);
      paint(true);
      warn(t('Settings saved'));
    } catch (e) {
      err.textContent = e.message;
      submit.disabled = false;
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
  form.onsubmit = (e) => {
    e.preventDefault();
    const base = { name: name.value.trim(), id };
    if (!base.name) {
      name.focus();
      return;
    }
    save(
      isAgent
        ? {
            ...base,
            engine: engine.value,
            model: model.value.trim(),
            instructions: instructions.value.trim(),
            enabled: on.checked,
          }
        : {
            ...base,
            lead: primary.value,
            reviewer: secondary.value || null,
            rounds: Number(rounds.value),
            brief: brief.value.trim(),
          },
    );
  };
  dialog.showModal();
  name.focus();
}
