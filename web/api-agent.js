// Custom API section of the agent editor. It chooses an existing connection
// or creates one inline the first time, supports manual model selection and
// configures the read-only default / candidate-edit permission.
const API_AGENT_NEW_CONNECTION = '__new_connection__';
let apiAgentSeq = 0;

function buildApiAgentSection(parent, options = {}) {
  const existing = options.existing || null;
  const seq = ++apiAgentSeq;
  const wrap = node('div', '', 'apiAgentSection', parent);

  const connectionField = node('div', '', 'apiAgentField', wrap);
  node('span', t('Connection'), '', connectionField);
  const connectionSelect = node('select', '', '', connectionField);
  connectionSelect.id = 'apiAgentConnection' + seq;
  connectionSelect.setAttribute('aria-label', t('Connection'));
  const connectionError = node('small', '', 'fieldError', connectionField);
  connectionError.setAttribute('role', 'alert');

  const summary = node('div', '', 'apiConnectionSummary', wrap);
  const summaryActions = node('div', '', 'apiConnectionActions', wrap);

  const inlineWrap = node('div', '', 'apiInlineConnection', wrap);
  inlineWrap.hidden = true;
  let inlineForm = null;

  const modelField = node('div', '', 'apiAgentField', wrap);
  node('span', t('Model ID'), '', modelField);
  const modelInput = node('input', '', '', modelField);
  modelInput.type = 'text';
  modelInput.maxLength = 100;
  modelInput.autocomplete = 'off';
  modelInput.spellcheck = false;
  modelInput.placeholder = 'Model ID supported by this endpoint';
  modelInput.setAttribute('aria-label', t('Model ID'));
  modelInput.value = existing?.model || options.model || '';
  const modelList = node('datalist', '', '', modelField);
  modelList.id = 'apiAgentModels' + seq;
  modelInput.setAttribute('list', modelList.id);
  const modelError = node('small', '', 'fieldError', modelField);
  modelError.setAttribute('role', 'alert');
  node(
    'small',
    t(
      'Type any model ID your provider supports. One connection can serve several agents, models and roles.',
    ),
    'fieldHint',
    modelField,
  );

  const permissionBox = node('div', '', 'apiAgentField apiPermissionField', wrap);
  const permissionLabel = node('label', '', 'apiPermissionCheck', permissionBox);
  const allowEdits = node('input', '', '', permissionLabel);
  allowEdits.type = 'checkbox';
  allowEdits.checked = existing?.allow_edits === true;
  node('span', t('Generate candidate edits'), '', permissionLabel);
  node(
    'div',
    t(
      'Read-only by default. When enabled, verified tasks receive only the files you approve and produce validated candidate patches. The agent never gets terminal or arbitrary file access.',
    ),
    'meta apiPermissionNote',
    permissionBox,
  );
  const accessBadge = node(
    'span',
    t(allowEdits.checked ? 'Can edit approved files' : 'Read-only'),
    'badge apiAccess ' + (allowEdits.checked ? 'edit' : 'read'),
    permissionBox,
  );
  allowEdits.onchange = () => {
    accessBadge.textContent = t(allowEdits.checked ? 'Can edit approved files' : 'Read-only');
    accessBadge.className = 'badge apiAccess ' + (allowEdits.checked ? 'edit' : 'read');
  };

  function connectionRows() {
    const list = typeof apiConnections !== 'undefined' ? apiConnections : [];
    const rows = list.map((connection) => ({
      id: connection.id,
      name:
        connection.name +
        (connection.enabled === false ? ' · ' + t('Disabled') : '') +
        (connection.auth_mode !== 'none' && !connection.has_key ? ' · ' + t('No key stored') : ''),
    }));
    if (existing?.connection_id && !rows.some((row) => row.id === existing.connection_id)) {
      rows.unshift({
        id: existing.connection_id,
        name: existing.connection_id + ' · ' + t('Connection missing'),
      });
    }
    rows.push({ id: API_AGENT_NEW_CONNECTION, name: t('New connection…') });
    return rows;
  }

  function selectedId() {
    return connectionSelect.value;
  }

  function ensureInlineForm() {
    if (!inlineForm) {
      inlineForm = buildConnectionForm(inlineWrap, {
        inline: true,
        showModel: false,
        getModel: () => modelInput.value,
      });
    }
    inlineForm.refresh();
    return inlineForm;
  }

  function refreshModelList() {
    const id = selectedId();
    const rows =
      id && id !== API_AGENT_NEW_CONNECTION && typeof connectionModels === 'function'
        ? connectionModels(id, options.profiles || [])
        : [];
    modelList.replaceChildren(
      ...rows.map((value) => {
        const opt = document.createElement('option');
        opt.value = value;
        return opt;
      }),
    );
  }

  function refreshSummary() {
    summary.replaceChildren();
    summaryActions.replaceChildren();
    const id = selectedId();
    if (!id || id === API_AGENT_NEW_CONNECTION) {
      summary.hidden = true;
      summaryActions.hidden = true;
      inlineWrap.hidden = false;
      ensureInlineForm();
      refreshModelList();
      return;
    }
    inlineWrap.hidden = true;
    summary.hidden = false;
    summaryActions.hidden = false;
    const connection = typeof connectionById === 'function' ? connectionById(id) : null;
    if (!connection) {
      const missing = node('div', '', 'apiConnectionMissing', summary);
      node('strong', t('Connection missing'), '', missing);
      node(
        'div',
        t('Choose another connection or create a new one for this API agent.'),
        'meta',
        missing,
      );
      refreshModelList();
      return;
    }
    const endpoint =
      connection.endpoint ||
      (typeof connectionEndpoint === 'function'
        ? connectionEndpoint(connection.base_url, connection.protocol).endpoint
        : '') ||
      connection.base_url;
    const status = !connection.enabled
      ? ['Disabled', 'warn']
      : connection.auth_mode !== 'none' && !connection.has_key
        ? ['No key stored', 'warn']
        : ['Ready', 'ready'];
    const top = node('div', '', 'apiConnectionTop', summary);
    node('strong', connection.name, 'oneline', top);
    node('span', t(status[0]), 'badge connectionBadge ' + status[1], top);
    node('code', endpoint, 'apiConnectionEndpoint', summary);
    node(
      'div',
      [
        t(connectionProtocolLabel(connection.protocol)),
        t(connectionAuthLabel(connection.auth_mode)),
        t(connection.has_key ? 'Key stored' : 'No key stored'),
        t(connection.stream ? 'Streaming' : 'Non-streaming'),
      ].join(' · '),
      'meta',
      summary,
    );
    if (!connection.enabled)
      node(
        'div',
        t('This connection is disabled. Enable it in Connections or choose another one.'),
        'apiConnectionWarn',
        summary,
      );
    const test = action(
      summaryActions,
      'Test connection',
      () =>
        openConnectionDialog(connection, {
          focusTest: true,
          model: modelInput.value,
          onSaved: handleConnectionSaved,
        }),
      'subtle',
    );
    test.type = 'button';
    const edit = action(
      summaryActions,
      'Edit connection',
      () =>
        openConnectionDialog(connection, {
          model: modelInput.value,
          onSaved: handleConnectionSaved,
        }),
      'subtle',
    );
    edit.type = 'button';
    refreshModelList();
  }

  function handleConnectionSaved(saved) {
    replaceConnection(saved);
    refresh(true);
  }

  function refresh(keepValue = true) {
    const rows = connectionRows();
    const previous = keepValue ? connectionSelect.value : '';
    connectionSelect.replaceChildren(...rows.map((row) => new Option(row.name, row.id)));
    const ids = new Set(rows.map((row) => row.id));
    const list = typeof apiConnections !== 'undefined' ? apiConnections : [];
    let next = previous;
    if (!next || !ids.has(next)) {
      next =
        existing && ids.has(existing.connection_id)
          ? existing.connection_id
          : list.length
            ? list.find((connection) => connection.enabled !== false)?.id || list[0].id
            : API_AGENT_NEW_CONNECTION;
    }
    connectionSelect.value = next;
    refreshSummary();
  }

  connectionSelect.onchange = () => {
    connectionError.textContent = '';
    refreshSummary();
  };

  modelInput.addEventListener('input', () => {
    modelError.textContent = '';
    if (inlineForm) inlineForm.refresh();
  });

  function validate() {
    const errors = {};
    const modelProblem = apiModelValidation(modelInput.value);
    modelError.textContent = modelProblem ? t(modelProblem) : '';
    modelInput.setAttribute('aria-invalid', modelProblem ? 'true' : 'false');
    if (modelProblem) errors.model = modelProblem;
    const id = selectedId();
    let connectionProblem = '';
    if (!id) connectionProblem = 'Choose a connection for this API agent.';
    else if (id === API_AGENT_NEW_CONNECTION) {
      const result = ensureInlineForm().validate();
      if (!result.valid) connectionProblem = result.errorKey;
    } else if (typeof connectionById === 'function' && !connectionById(id)) {
      connectionProblem = 'Choose a connection for this API agent.';
    }
    connectionError.textContent = connectionProblem ? t(connectionProblem) : '';
    connectionSelect.setAttribute('aria-invalid', connectionProblem ? 'true' : 'false');
    if (connectionProblem) errors.connection_id = connectionProblem;
    const errorKey = Object.values(errors)[0] || '';
    return { valid: !errorKey, errorKey, errors };
  }

  async function prepare() {
    const result = validate();
    if (!result.valid) {
      const error = Error(t(result.errorKey));
      error.fieldErrors = result.errors;
      throw error;
    }
    const id = selectedId();
    if (id !== API_AGENT_NEW_CONNECTION) return id;
    const form = ensureInlineForm();
    const payload = connectionSavePayload(form.draft(), null);
    const saved = await api('connections', payload);
    form.clearSecret();
    replaceConnection(saved);
    connectionSelect.replaceChildren(
      ...connectionRows().map((row) => new Option(row.name, row.id)),
    );
    connectionSelect.value = saved.id;
    refreshSummary();
    return saved.id;
  }

  function read() {
    return {
      model: modelInput.value.trim(),
      connection_id: selectedId() === API_AGENT_NEW_CONNECTION ? '' : selectedId(),
      allow_edits: allowEdits.checked,
    };
  }

  refresh(false);

  return {
    element: wrap,
    modelInput,
    allowEdits,
    connectionSelect,
    validate,
    prepare,
    read,
    refresh,
    focus() {
      if (!selectedId() || selectedId() === API_AGENT_NEW_CONNECTION) ensureInlineForm().focus();
      else modelInput.focus();
    },
  };
}
