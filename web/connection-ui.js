// Connection management UI: shared connection form, create/edit/test dialog
// and the Connections page. Secret inputs live only in the dialog DOM and are
// cleared on close; the connection catalog stores public fields only.
let connectionFormSeq = 0;
let connectionDialogState = null;

const CONNECTION_STAGE_KEYS = {
  network: 'Network',
  auth: 'Authentication',
  model: 'Model response',
  capabilities: 'Available features',
};
const CONNECTION_STATE_KEYS = {
  ok: 'OK',
  fail: 'Failed',
  unknown: 'Not checked',
  skipped: 'Not required',
};

function connectionProfiles() {
  return typeof catalog !== 'undefined' && Array.isArray(catalog.profiles) ? catalog.profiles : [];
}

function connectionModelsFor(connectionId) {
  return connectionModels(connectionId, connectionProfiles());
}

// Saved connections use {id, revision}; new or edited drafts send flat
// connection fields like /api/connections/test without a model ID.
function connectionSavedModelsKey(connection) {
  return 'saved:' + connection.id + ':' + connection.revision;
}

function connectionCredentialsEdited(existing, draft) {
  if (!existing) return true;
  const current = draft && typeof draft === 'object' ? draft : {};
  const nextUrl = typeof current.base_url === 'string' ? current.base_url.trim() : '';
  const savedUrl = typeof existing.base_url === 'string' ? existing.base_url.trim() : '';
  if (nextUrl !== savedUrl) return true;
  if ((current.protocol || '') !== (existing.protocol || '')) return true;
  if ((current.auth_mode || '') !== (existing.auth_mode || '')) return true;
  if (typeof current.api_key === 'string' && current.api_key.trim() !== '') return true;
  if (current.remove_key === true) return true;
  return false;
}

// Only an unchanged enabled saved connection may load models automatically.
function connectionModelsAutoRequest(existing, draft) {
  if (!existing || typeof existing.id !== 'string' || !existing.id) return null;
  if (existing.enabled === false) return null;
  if (connectionCredentialsEdited(existing, draft)) return null;
  return {
    key: connectionSavedModelsKey(existing),
    body: { id: existing.id, revision: existing.revision },
  };
}

// Explicit Load models request: saved connection fields for an unchanged
// connection, otherwise a validated flat draft. A connection name is optional
// for model listing, matching the server contract.
function connectionModelsLoadRequest(draft, existing) {
  if (existing && existing.id && !connectionCredentialsEdited(existing, draft)) {
    return {
      ok: true,
      body: { id: existing.id, revision: existing.revision },
      key: connectionSavedModelsKey(existing),
    };
  }
  const candidate = draft && typeof draft === 'object' ? draft : {};
  const name = typeof candidate.name === 'string' ? candidate.name.trim() : '';
  const validation = connectionDraftValidation(
    { ...candidate, name: name || 'Model lookup' },
    existing,
  );
  const errors = { ...validation.errors };
  delete errors.name;
  const errorKey = Object.values(errors)[0] || '';
  if (errorKey) return { ok: false, errorKey };
  return { ok: true, body: connectionSavePayload(candidate, existing) };
}

function renderConnectionTestResult(parent, model) {
  if (!parent) return;
  parent.replaceChildren();
  const box = node('div', '', 'connectionTestResult ' + (model.ok ? 'ok' : 'fail'), parent);
  box.setAttribute('role', 'status');
  const head = node('div', '', 'grouphead', box);
  node('strong', t(model.ok ? 'Connection test passed' : 'Connection test failed'), '', head);
  if (model.ok && model.elapsed_ms !== null)
    node('span', format('{ms} ms', { ms: model.elapsed_ms }), 'meta', head);
  const stages = node('div', '', 'connectionTestStages', box);
  for (const id of ['network', 'auth', 'model', 'capabilities']) {
    const state = model.stages[id] || 'unknown';
    const line = node('div', '', 'connectionTestStage ' + state, stages);
    const dot = node('span', '', 'testDot', line);
    dot.setAttribute('aria-hidden', 'true');
    node('strong', t(CONNECTION_STAGE_KEYS[id]), '', line);
    node('span', t(CONNECTION_STATE_KEYS[state] || CONNECTION_STATE_KEYS.unknown), 'meta', line);
  }
  if (model.ok) {
    node('div', t('Capabilities'), 'connectionTestSubhead', box);
    const list = node('div', '', 'connectionTestFeatures', box);
    for (const key of model.features) node('span', t(key), 'featureChip', list);
  } else {
    if (model.error) node('div', model.error, 'connectionTestError', box);
    if (model.guidanceKey) node('div', t(model.guidanceKey), 'connectionTestGuidance', box);
  }
  if (model.endpoint)
    node(
      'div',
      format('Endpoint: {endpoint}', { endpoint: model.endpoint }),
      'meta connectionTestEndpoint',
      box,
    );
}

function buildConnectionForm(parent, options = {}) {
  const existing = options.existing || null;
  const seq = ++connectionFormSeq;
  const wrap = node('div', '', 'connectionForm' + (options.inline ? ' inline' : ''), parent);
  let authManual = false;
  let testing = false;
  let testSeq = 0;
  let attempted = false;
  let urlTouched = false;
  let currentErrors = {};
  let credentialsTouched = false;
  let modelPicker = null;
  let modelInput = options.modelInput || null;
  let nameAuto = ![existing?.name, options.name].some((value) => String(value || '').trim());

  const field = (title, tag = 'input', cls = '', fieldParent = wrap) => {
    const label = node('div', '', 'connectionField ' + cls, fieldParent);
    node('span', t(title), '', label);
    const input = node(tag, '', '', label);
    input.setAttribute('aria-label', t(title));
    const error = node('small', '', 'fieldError', label);
    error.setAttribute('role', 'alert');
    return { label, input, error };
  };

  // New connections start with a prominent provider preset selector. Existing
  // connections keep their saved values without a preset shortcut.
  let provider = null;
  if (!existing) {
    const providerField = field('Provider', 'select', 'connectionProvider');
    provider = providerField.input;
    fillConnectionOptions(
      provider,
      connectionPresetOptions().map((row) => ({
        id: row.id,
        name: t(row.name),
        disabled: row.disabled,
      })),
    );
    provider.value = '';
  }

  const nameField = field('Connection name');
  const name = nameField.input;
  name.type = 'text';
  name.maxLength = 80;
  name.autocomplete = 'off';
  name.value = existing?.name || options.name || '';
  name.required = true;

  const urlField = field('Base URL');
  const baseUrl = urlField.input;
  baseUrl.type = 'text';
  baseUrl.maxLength = 400;
  baseUrl.spellcheck = false;
  baseUrl.autocomplete = 'off';
  baseUrl.placeholder = 'https://gateway.example/team/v1';
  baseUrl.value = existing?.base_url || '';
  node(
    'small',
    t(
      'Enter the API base address. Path prefixes are preserved; /v1 is added when the URL has no path.',
    ),
    'fieldHint',
    urlField.label,
  );

  const endpointBox = node('div', '', 'endpointPreview', wrap);
  node('span', t('Final request URL'), 'endpointLabel', endpointBox);
  const endpointCode = node('code', '', '', endpointBox);
  const endpointError = node('small', '', 'fieldError', endpointBox);
  endpointError.setAttribute('role', 'alert');
  endpointError.id = 'connectionEndpointError' + seq;

  const detailsRow = node('div', '', 'connectionFieldRow', wrap);
  const protocolField = field('Protocol', 'select', '', detailsRow);
  const protocol = protocolField.input;
  const protocolOptions = Object.entries(CONNECTION_PROTOCOLS).map(([id, item]) => ({
    id,
    name: t(item.label),
  }));
  if (!existing) {
    protocolOptions.unshift({
      id: '',
      name: t('Choose a connection protocol.'),
      disabled: true,
    });
  }
  fillConnectionOptions(protocol, protocolOptions);
  if (existing) {
    protocol.value = existing.protocol || options.protocol || 'openai_chat';
    if (!CONNECTION_PROTOCOLS[protocol.value]) protocol.value = 'openai_chat';
  } else {
    protocol.value =
      options.protocol && CONNECTION_PROTOCOLS[options.protocol] ? options.protocol : '';
  }

  const authField = field('Authentication', 'select', '', detailsRow);
  const auth = authField.input;
  const authOptions = Object.entries(CONNECTION_AUTH_MODES).map(([id, item]) => ({
    id,
    name: t(item.label),
  }));
  if (!existing) {
    authOptions.unshift({
      id: '',
      name: t('Choose an authentication mode.'),
      disabled: true,
    });
  }
  fillConnectionOptions(auth, authOptions);
  if (existing) {
    auth.value =
      existing.auth_mode || options.authMode || CONNECTION_PROTOCOLS[protocol.value].defaultAuth;
  } else {
    auth.value =
      options.authMode ||
      (options.protocol ? CONNECTION_PROTOCOLS[protocol.value]?.defaultAuth || '' : '');
  }

  const keyField = field('API key');
  const key = keyField.input;
  key.type = 'password';
  key.autocomplete = 'off';
  key.spellcheck = false;
  key.maxLength = 4096;
  const keyStatus = node('div', '', 'keyStatus', keyField.label);
  const removeWrap = node('label', '', 'connectionCheck keyRemove', keyField.label);
  const removeKey = node('input', '', '', removeWrap);
  removeKey.type = 'checkbox';
  node('span', t('Remove stored key'), '', removeWrap);
  node(
    'small',
    t('Keys are stored encrypted on this device, never shown again and never written to chats.'),
    'fieldHint',
    keyField.label,
  );
  const rebindHint = node('div', '', 'connectionHint', keyField.label);
  rebindHint.hidden = true;

  // Model lookup sits next to the credentials and above the test button so it
  // is visible on first registration and does not hide under the test result.
  if (options.showModel !== false) {
    const modelField = node('div', '', 'connectionField modelPickerField', wrap);
    keyField.label.after(modelField);
    node('span', t('Test model ID'), '', modelField);
    modelPicker = createModelPicker(modelField, {
      id: 'connectionModelList' + seq,
      ariaLabel: t('Test model ID'),
      value: options.model || '',
      getAutoSource: () => {
        if (credentialsTouched) return null;
        return connectionModelsAutoRequest(existing, draft());
      },
      getLoadSource: () => connectionModelsLoadRequest(draft(), existing),
      getFallback: () => (existing?.id ? connectionModelsFor(existing.id) : []),
      onChange: () => {
        showErrors({});
        invalidateTest();
        refresh();
      },
    });
    modelInput = modelPicker.input;
    modelInput.maxLength = 100;
    modelInput.autocomplete = 'off';
    modelInput.spellcheck = false;
    modelInput.placeholder = 'Model ID supported by this endpoint';
    modelInput.value = options.model || '';
    node(
      'small',
      t(
        'Type any model ID your provider supports. One connection can serve several agents, models and roles.',
      ),
      'fieldHint',
      modelField,
    );
  }

  const optionRow = node('div', '', 'connectionChecks', wrap);
  const enabledLabel = node('label', '', 'connectionCheck', optionRow);
  const enabled = node('input', '', '', enabledLabel);
  enabled.type = 'checkbox';
  enabled.checked = existing?.enabled ?? true;
  node('span', t('Enable connection'), '', enabledLabel);
  const streamLabel = node('label', '', 'connectionCheck', optionRow);
  const stream = node('input', '', '', streamLabel);
  stream.type = 'checkbox';
  stream.checked = existing?.stream ?? true;
  node('span', t('Stream responses when supported'), '', streamLabel);

  const testRow = node('div', '', 'connectionTestRow', wrap);
  const testNote = node(
    'div',
    t(
      'The test sends one short fixed message. It does not read project files. Your provider may charge for this request.',
    ),
    'testNote',
    testRow,
  );
  const testButton = action(testRow, 'Test connection', () => runTest(), 'subtle testButton');
  testButton.type = 'button';
  const testResult = node('div', '', 'connectionTestResultSlot', wrap);

  function draft() {
    return {
      id: existing?.id,
      revision: existing?.revision,
      name: name.value,
      base_url: baseUrl.value,
      protocol: protocol.value,
      auth_mode: auth.value,
      api_key: key.value,
      remove_key: removeKey.checked,
      enabled: enabled.checked,
      stream: stream.checked,
    };
  }

  function showErrors(errors = {}) {
    currentErrors = errors || {};
    for (const [nameKey, entry] of [
      ['name', nameField],
      ['protocol', protocolField],
      ['base_url', urlField],
      ['auth_mode', authField],
      ['api_key', keyField],
    ]) {
      const message = currentErrors[nameKey] || '';
      entry.error.textContent = message ? t(message) : '';
      entry.input.setAttribute('aria-invalid', message ? 'true' : 'false');
    }
    if (currentErrors.model) {
      testNote.textContent = t(currentErrors.model);
      testNote.classList.add('error');
    } else {
      testNote.classList.remove('error');
      testNote.textContent = t(
        'The test sends one short fixed message. It does not read project files. Your provider may charge for this request.',
      );
    }
  }

  // Invalidate any displayed or in-flight test when the connection settings
  // change. The request already sent by the user is ignored when it returns;
  // nothing is sent automatically.
  function invalidateTest() {
    testSeq += 1;
    testing = false;
    testResult.replaceChildren();
  }

  function refresh() {
    const current = draft();
    const resolved = connectionEndpoint(current.base_url, current.protocol);
    const hasUrl = current.base_url.trim() !== '';
    const missingProtocol = !CONNECTION_PROTOCOLS[current.protocol];
    // Show live URL errors only after the user interacts with the field and
    // before validation. Once validation runs, field errors carry them.
    const endpointProblem =
      !attempted && urlTouched && hasUrl && !missingProtocol && resolved.errorKey
        ? resolved.errorKey
        : '';
    endpointCode.textContent =
      resolved.endpoint || t('Enter a base URL to see the request address.');
    endpointError.textContent = endpointProblem ? t(endpointProblem) : '';
    endpointError.hidden = !endpointProblem;
    endpointBox.classList.toggle('invalid', !!endpointProblem);
    const urlInvalid = !!currentErrors.base_url || !!endpointProblem || (attempted && !hasUrl);
    baseUrl.setAttribute('aria-invalid', urlInvalid ? 'true' : 'false');

    const noAuth = current.auth_mode === 'none';
    key.disabled = noAuth;
    removeKey.disabled = noAuth || !existing?.has_key;
    keyStatus.hidden = !existing;
    keyStatus.textContent = existing ? t(existing.has_key ? 'Key stored' : 'No key stored') : '';
    keyStatus.className = 'keyStatus ' + (existing?.has_key ? 'stored' : 'empty');
    removeWrap.hidden = !existing?.has_key || noAuth;

    const rebind = connectionRebindRequired(existing, current);
    rebindHint.hidden = !rebind || noAuth;
    rebindHint.textContent = rebind
      ? t('Changing the address or protocol requires a new API key. The old key will not be sent.')
      : '';
    key.placeholder = noAuth
      ? t('No authentication selected')
      : rebind
        ? t('Re-enter the API key for the new address or protocol')
        : existing?.has_key
          ? t('Leave blank to keep the stored key')
          : t('Enter API key');
    if (existing && !existing.has_key && !noAuth && !removeKey.checked) key.required = true;
    else key.required = false;
    testButton.disabled = testing || !resolved.endpoint;
    testButton.setAttribute('aria-busy', testing ? 'true' : 'false');
  }

  // Invalidate displayed model suggestions and require an explicit reload
  // whenever credentials, protocol or the address change.
  function modelSourceChanged() {
    credentialsTouched = true;
    if (modelPicker) modelPicker.sourceChanged();
    if (typeof options.onCredentialChange === 'function') options.onCredentialChange();
  }

  if (provider) {
    provider.onchange = () => {
      const preset = connectionPresetDraft(draft(), provider.value, { nameAuto });
      name.value = preset.name;
      baseUrl.value = preset.base_url;
      protocol.value = preset.protocol;
      auth.value = preset.auth_mode;
      // Never carry a typed or stored key into a different provider.
      key.value = '';
      removeKey.checked = false;
      authManual = false;
      nameAuto = nameAuto || name.value.trim() === '';
      attempted = false;
      urlTouched = false;
      showErrors({});
      modelSourceChanged();
      invalidateTest();
      refresh();
    };
  }
  protocol.onchange = () => {
    if (!authManual && CONNECTION_PROTOCOLS[protocol.value]) {
      auth.value = CONNECTION_PROTOCOLS[protocol.value].defaultAuth;
    }
    attempted = false;
    showErrors({});
    modelSourceChanged();
    invalidateTest();
    refresh();
  };
  auth.onchange = () => {
    authManual = true;
    if (auth.value === 'none') removeKey.checked = false;
    attempted = false;
    showErrors({});
    modelSourceChanged();
    invalidateTest();
    refresh();
  };
  for (const input of [name, baseUrl, key, removeKey, enabled, stream]) {
    input.addEventListener('input', () => {
      if (input === name) nameAuto = name.value.trim() === '';
      if (input === key || input === baseUrl) {
        attempted = false;
        showErrors({});
        modelSourceChanged();
      }
      invalidateTest();
      refresh();
    });
    input.addEventListener('change', () => {
      if (input === removeKey || input === enabled || input === stream) {
        if (input === removeKey) modelSourceChanged();
        invalidateTest();
        refresh();
      }
    });
  }
  baseUrl.addEventListener('blur', () => {
    urlTouched = true;
    refresh();
  });

  async function runTest() {
    if (testing) return;
    const current = draft();
    const result = connectionDraftValidation(current, existing);
    const model = modelInput
      ? modelInput.value
      : typeof options.getModel === 'function'
        ? options.getModel()
        : '';
    const modelError = connectionModelValidation(model);
    attempted = true;
    showErrors({ ...result.errors, model: modelError });
    refresh();
    if (!result.valid || modelError) return;
    const endpoint = result.endpoint;
    const trimmedModel = String(model).trim();
    if (
      !confirm(
        format(
          'Send a fixed test message to {endpoint} using {model}? It does not read project files. Your provider may charge for this request.',
          { endpoint, model: trimmedModel },
        ),
      )
    )
      return;
    const runId = ++testSeq;
    testing = true;
    refresh();
    testResult.replaceChildren(node('div', t('Testing connection…'), 'meta', testResult));
    try {
      const response = await api(
        'connections/test',
        connectionTestPayload(current, existing, trimmedModel),
      );
      if (runId !== testSeq) return;
      renderConnectionTestResult(
        testResult,
        connectionTestModel(response, null, {
          endpoint,
          stream: current.stream,
        }),
      );
    } catch (error) {
      if (runId !== testSeq) return;
      renderConnectionTestResult(
        testResult,
        connectionTestModel(null, error, { endpoint, stream: current.stream }),
      );
    } finally {
      if (runId === testSeq) {
        testing = false;
        refresh();
      }
    }
  }

  function validate() {
    const result = connectionDraftValidation(draft(), existing);
    attempted = true;
    showErrors(result.errors);
    refresh();
    return result;
  }

  function clearSecret() {
    key.value = '';
    removeKey.checked = false;
    invalidateTest();
  }

  refresh();
  // Opening an unchanged enabled saved connection loads its models once.
  if (modelPicker) modelPicker.autoSync();

  return {
    element: wrap,
    inputs: {
      provider,
      name,
      protocol,
      baseUrl,
      auth,
      key,
      removeKey,
      enabled,
      stream,
      model: modelInput,
    },
    testButton,
    testResult,
    draft,
    validate,
    refresh,
    showErrors,
    clearSecret,
    modelPicker,
    // Place a caller-owned model field directly under the API key field.
    attachModelSlot(element) {
      if (!element) return;
      if (element.parentNode !== wrap || element.previousElementSibling !== keyField.label) {
        keyField.label.after(element);
      }
    },
    destroy() {
      if (modelPicker) modelPicker.destroy();
    },
    focus() {
      (existing ? name : provider || baseUrl).focus();
      if (options.focusTest && modelInput) modelInput.focus();
    },
  };
}

function fillConnectionOptions(select, rows) {
  select.replaceChildren(
    ...rows.map((row) => {
      const option = new Option(row.name, row.id);
      option.disabled = row.disabled === true;
      return option;
    }),
  );
}

function replaceConnection(saved) {
  if (!saved || typeof saved.id !== 'string') return;
  const at = apiConnections.findIndex((row) => row.id === saved.id);
  if (at >= 0) apiConnections = apiConnections.map((row) => (row.id === saved.id ? saved : row));
  else apiConnections = [...apiConnections, saved];
}

function refreshConnectionViews() {
  if (typeof navigation === 'function') navigation();
  if (typeof paint === 'function') paint(true);
  if (typeof selectors === 'function' && el('lead')) {
    selectors(lead.value, reviewer.value, flow.value);
  }
  if (typeof preferences === 'function') preferences();
  if (typeof renderPlan === 'function') renderPlan();
  if (typeof renderApiNotice === 'function') renderApiNotice();
}

function openConnectionDialog(existing = null, options = {}) {
  const dialog = el('connectionDialog');
  const body = el('connectionBody');
  if (!dialog || !body) return;
  const title = el('connectionTitle');
  if (title) {
    title.textContent = t(existing ? 'Edit connection' : 'New connection');
  }
  if (connectionDialogState?.formState?.destroy) connectionDialogState.formState.destroy();
  connectionDialogState = null;
  body.replaceChildren();
  const intro = node(
    'div',
    t(
      existing
        ? 'Update the endpoint, protocol, credentials or defaults. A changed address or protocol needs a new key.'
        : 'Connect one model API endpoint, then reuse it for multiple agents, roles and models.',
    ),
    'connectionDialogIntro',
    body,
  );
  intro.setAttribute('role', 'note');
  const form = node('form', '', 'connectionDialogForm', body);
  form.noValidate = true;
  const formState = buildConnectionForm(form, {
    existing,
    showModel: true,
    // New connections never inherit or hardcode a model ID.
    model: options.model || (existing?.id ? connectionModelsFor(existing.id)[0] : '') || '',
    focusTest: options.focusTest,
  });
  const errorBox = node('div', '', 'error connectionDialogError', form);
  errorBox.setAttribute('role', 'alert');
  const actions = node('div', '', 'connectionDialogActions', form);
  const cancel = action(actions, 'Cancel', () => dialog.close(), 'subtle');
  cancel.type = 'button';
  const saveButton = action(
    actions,
    existing ? 'Save connection' : 'Create connection',
    () => save(),
    'primary',
  );
  saveButton.type = 'submit';
  saveButton.id = 'connectionSave';

  async function save() {
    if (saveButton.disabled) return;
    errorBox.textContent = '';
    const valid = formState.validate();
    if (!valid.valid) {
      if (valid.errorKey) errorBox.textContent = t(valid.errorKey);
      return;
    }
    const payload = connectionSavePayload(formState.draft(), existing);
    saveButton.disabled = true;
    try {
      const saved = await api('connections', payload);
      formState.clearSecret();
      formState.destroy();
      replaceConnection(saved);
      connectionDialogState = null;
      dialog.close();
      refreshConnectionViews();
      if (typeof options.onSaved === 'function') options.onSaved(saved);
      warn(t('Connection saved'));
    } catch (error) {
      saveButton.disabled = false;
      errorBox.textContent = error.message || t('Could not save connection.');
      if (error.status === 409) {
        try {
          await fetchConnections();
          refreshConnectionViews();
        } catch {
          // Keep the dialog open with the server error visible.
        }
      }
    }
  }
  form.onsubmit = (event) => {
    event.preventDefault();
    save();
  };
  connectionDialogState = { formState, existing };
  if (!dialog.open) dialog.showModal();
  formState.focus();
}

function connectionStatusKey(connection) {
  if (!connection.enabled) return 'Disabled';
  if (connection.auth_mode !== 'none' && !connection.has_key) return 'No key stored';
  return 'Ready';
}

function connectionAffectedProjects(connection) {
  return connectionAffected(connection, connectionProfiles(), cachedConnectionPolicies());
}

function connectionCard(parent, connection) {
  const affected = connectionAffectedProjects(connection);
  const card = node('article', '', 'box connectionCard', parent);
  const top = node('div', '', 'connectionCardTop', card);
  const titleWrap = node('div', '', '', top);
  node('h3', connection.name, 'oneline', titleWrap);
  node(
    'div',
    connectionProtocolLabel(connection.protocol) +
      ' · ' +
      connectionAuthLabel(connection.auth_mode),
    'route',
    titleWrap,
  );
  const ready = connection.enabled && (connection.has_key || connection.auth_mode === 'none');
  const status = node(
    'span',
    t(connectionStatusKey(connection)),
    'badge connectionBadge ' + (connection.enabled ? (ready ? 'ready' : 'warn') : 'off'),
    top,
  );
  status.title = t(connectionStatusKey(connection));
  const endpoint = node(
    'code',
    connection.endpoint || connection.base_url,
    'connectionEndpoint',
    card,
  );
  endpoint.title = connection.endpoint || connection.base_url;

  const facts = node('div', '', 'connectionFacts', card);
  const rows = [
    ['Protocol', t(connectionProtocolLabel(connection.protocol))],
    ['Authentication', t(connectionAuthLabel(connection.auth_mode))],
    ['API key', t(connection.has_key ? 'Key stored' : 'No key stored')],
    ['Streaming', t(connection.stream ? 'Streaming' : 'Non-streaming')],
    [
      'Agents using this connection',
      affected.agents.length ? format('{n} agent(s)', { n: affected.agents.length }) : t('None'),
    ],
  ];
  for (const [caption, value] of rows) {
    const line = node('div', '', 'connectionFact', facts);
    node('span', t(caption), 'meta', line);
    node('strong', value, '', line);
  }
  if (affected.agents.length) {
    const names = node('div', '', 'connectionAffected', card);
    node('strong', t('Affected agents'), '', names);
    node(
      'span',
      affected.agents.map((profile) => profile.name + ' · ' + (profile.model || '—')).join(' · '),
      'meta',
      names,
    );
  }
  if (affected.projects.length) {
    const projects = node('div', '', 'connectionAffected', card);
    node('strong', t('Project defaults referencing these agents'), '', projects);
    node('span', affected.projects.join(' · '), 'meta', projects);
  }
  node(
    'div',
    t(
      connection.auth_mode === 'none'
        ? 'No credentials are sent to this loopback endpoint.'
        : 'The API key stays encrypted on this device and is only sent to this endpoint.',
    ),
    'meta connectionNote',
    card,
  );
  // Only suggest creating an agent while this connection has no agents yet.
  if (!affected.agents.length)
    node(
      'div',
      t('Create an agent with a model ID to use this connection in chat.'),
      'meta connectionNote',
      card,
    );
  const actions = node('div', '', 'actions connectionActions', card);
  // Preselect this connection when opening the new-agent registration flow.
  if (ready)
    action(
      actions,
      'Create agent',
      () => edit('profiles', null, { initialConnectionId: connection.id }),
      'primary',
    );
  action(actions, 'Test', () => openConnectionDialog(connection, { focusTest: true }), 'subtle');
  action(actions, 'Edit', () => openConnectionDialog(connection), 'subtle');
  const toggle = action(
    actions,
    connection.enabled ? 'Disable' : 'Enable',
    () => toggleConnection(connection),
    'subtle',
  );
  toggle.disabled = !connection.id;
  const remove = action(actions, 'Delete', () => deleteConnection(connection), 'danger');
  remove.disabled = affected.agents.length > 0;
  remove.title = affected.agents.length
    ? t('Move or delete the agents using this connection first.')
    : t('Delete this connection. Agents and saved project defaults are not switched.');
}

async function toggleConnection(connection) {
  try {
    const payload = {
      id: connection.id,
      revision: connection.revision,
      name: connection.name,
      base_url: connection.base_url,
      protocol: connection.protocol,
      auth_mode: connection.auth_mode,
      enabled: !connection.enabled,
      stream: connection.stream,
    };
    const saved = await api('connections', payload);
    replaceConnection(saved);
    refreshConnectionViews();
    warn(t(saved.enabled ? 'Connection enabled' : 'Connection disabled'));
  } catch (error) {
    if (error.status === 409) {
      try {
        await fetchConnections();
        refreshConnectionViews();
      } catch {
        // Keep the original error visible.
      }
    }
    warn(error);
  }
}

async function deleteConnection(connection) {
  const affected = connectionAffectedProjects(connection);
  if (affected.agents.length) {
    warn(t('Move or delete the agents using this connection first.'));
    return;
  }
  const lines = [
    format('Delete connection "{name}"?', { name: connection.name }),
    affected.projects.length
      ? format('Saved project defaults that referenced its agents: {projects}', {
          projects: affected.projects.join(', '),
        })
      : t('No saved project defaults reference its agents.'),
    t('Agents and saved project defaults are not switched to another provider.'),
  ];
  if (!confirm(lines.join('\n'))) return;
  try {
    await api('connections/delete', { id: connection.id, revision: connection.revision });
    apiConnections = apiConnections.filter((row) => row.id !== connection.id);
    refreshConnectionViews();
    warn(t('Connection deleted'));
  } catch (error) {
    if (error.status === 409) {
      try {
        await fetchConnections();
        refreshConnectionViews();
      } catch {
        // Keep the original error visible.
      }
    }
    warn(error);
  }
}

function connectionsPage() {
  const wrap = node('div', '', 'connectionsPage', manager);
  const intro = node('section', '', 'box connectionIntro', wrap);
  const introText = node('div', '', '', intro);
  node('h3', t('Model API connections'), '', introText);
  node(
    'p',
    t(
      'Configure OpenAI-compatible or Anthropic-compatible endpoints once, then reuse them for multiple agents, models and roles. No CLI is required.',
    ),
    '',
    introText,
  );
  node(
    'div',
    t(
      'The final request URL is shown before testing or saving. Test requests send one short fixed message and never read project files.',
    ),
    'meta',
    intro,
  );
  if (!apiConnections.length) {
    const empty = node('div', '', 'box connectionEmpty', wrap);
    node('h3', t('No model API connections yet'), '', empty);
    node(
      'p',
      t(
        'Create a connection to use a company gateway, your own model service or a local model with custom API agents.',
      ),
      '',
      empty,
    );
    action(empty, '+ New connection', () => openConnectionDialog(), 'primary');
    return;
  }
  const grid = node('div', '', 'deck connectionDeck', wrap);
  for (const connection of apiConnections) connectionCard(grid, connection);
}

if (typeof document !== 'undefined') {
  const close = el('connectionClose');
  if (close) close.onclick = () => el('connectionDialog').close();
  const dialog = el('connectionDialog');
  if (dialog)
    dialog.addEventListener('close', () => {
      if (connectionDialogState?.formState?.destroy) connectionDialogState.formState.destroy();
      const body = el('connectionBody');
      if (body) body.replaceChildren();
      connectionDialogState = null;
    });
}

if (typeof module !== 'undefined')
  module.exports = {
    connectionSavedModelsKey,
    connectionCredentialsEdited,
    connectionModelsAutoRequest,
    connectionModelsLoadRequest,
  };
