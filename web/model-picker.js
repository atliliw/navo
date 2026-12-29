// Searchable model ID picker shared by the API agent editor and the
// connection dialog. Pure helpers are exported for Node tests; the DOM
// component is created only in the browser. Callers provide the request
// sources so saved connections can auto-load while new or edited drafts wait
// for an explicit Load models action.
const MODEL_PICKER_ERROR_MESSAGES = {
  auth: 'Model list authentication failed. Check the API key and permissions.',
  notFound: 'The endpoint does not provide a model list. Type a model ID manually.',
  rate: 'The provider is rate limiting requests. Try again later.',
  timeout: 'The provider did not respond in time. Try again later.',
  stale: 'The connection changed elsewhere. Reload it and try again.',
  invalid: 'Check the connection details, then try again.',
  upstream: 'Could not load models from the provider. Type a model ID manually or try again.',
};
const MODEL_PICKER_MAX_VISIBLE = 200;
let modelPickerSeq = 0;

// Return trimmed, unique model IDs in a stable code-point order.
function normalizeModelIds(values) {
  const source = Array.isArray(values) ? values : [];
  const seen = new Set();
  const result = [];
  for (const value of source) {
    const text = typeof value === 'string' ? value.trim() : '';
    if (!text || seen.has(text)) continue;
    seen.add(text);
    result.push(text);
  }
  return result.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

// Filter model IDs by a case-insensitive substring while keeping the order.
function filterModelIds(values, query) {
  const list = Array.isArray(values) ? values : [];
  const needle = typeof query === 'string' ? query.trim().toLowerCase() : '';
  if (!needle) return list.slice();
  return list.filter((value) => String(value).toLowerCase().includes(needle));
}

// Map an endpoint failure to a useful message plus optional sanitized detail.
function modelPickerErrorInfo(error) {
  const status = Number(error && error.status);
  const detail = error && typeof error.message === 'string' ? error.message.trim() : '';
  let messageKey = MODEL_PICKER_ERROR_MESSAGES.upstream;
  if (status === 401 || status === 403) messageKey = MODEL_PICKER_ERROR_MESSAGES.auth;
  else if (status === 404) messageKey = MODEL_PICKER_ERROR_MESSAGES.notFound;
  else if (status === 429) messageKey = MODEL_PICKER_ERROR_MESSAGES.rate;
  else if (status === 504 || status === 408) messageKey = MODEL_PICKER_ERROR_MESSAGES.timeout;
  else if (status === 409) messageKey = MODEL_PICKER_ERROR_MESSAGES.stale;
  else if (status === 400) messageKey = MODEL_PICKER_ERROR_MESSAGES.invalid;
  else if (status === 502) messageKey = MODEL_PICKER_ERROR_MESSAGES.upstream;
  return { messageKey, detail: detail && detail !== messageKey ? detail : '' };
}

// Request model IDs from the desktop server. Errors keep their HTTP status so
// the picker can show auth, rate-limit, timeout and stale-connection hints.
async function fetchConnectionModels(body) {
  if (typeof api !== 'function') throw Error('Model listing is unavailable.');
  const data = await api('connections/models', body);
  return normalizeModelIds(data && data.models);
}

function createModelPicker(parent, options = {}) {
  modelPickerSeq += 1;
  const idBase = options.id || 'modelPicker' + modelPickerSeq;
  const wrap = node('div', '', 'modelPicker', parent);
  const control = node('div', '', 'modelPickerControl', wrap);
  const input = node('input', '', 'modelPickerInput', control);
  input.id = idBase + '-input';
  input.type = 'text';
  input.autocomplete = 'off';
  input.spellcheck = false;
  input.setAttribute('role', 'combobox');
  input.setAttribute('aria-autocomplete', 'list');
  input.setAttribute('aria-expanded', 'false');
  input.setAttribute('aria-label', options.ariaLabel || t('Model ID'));
  if (typeof options.value === 'string') input.value = options.value;

  const toggle = node('button', '', 'modelPickerToggle', control);
  toggle.type = 'button';
  toggle.setAttribute('aria-haspopup', 'listbox');
  toggle.setAttribute('aria-expanded', 'false');
  const chevron = node('span', '▾', 'modelPickerChevron', toggle);
  chevron.setAttribute('aria-hidden', 'true');

  const loadButton = node('button', t('Load models'), 'subtle modelPickerLoad', control);
  loadButton.type = 'button';

  const menu = node('div', '', 'modelPickerMenu', wrap);
  menu.id = idBase + '-menu';
  menu.setAttribute('role', 'listbox');
  menu.hidden = true;
  input.setAttribute('aria-controls', menu.id);
  toggle.setAttribute('aria-controls', menu.id);

  const statusBox = node('div', '', 'modelPickerStatus', menu);
  const results = node('div', '', 'modelPickerResults', menu);
  const fallbackHost = options.fallbackContainer || null;
  if (fallbackHost) menu.append(fallbackHost);
  // Built-in fallback rows are used when the caller has no own container.
  const builtinFallback = fallbackHost ? null : node('div', '', 'modelPickerFallback', menu);

  let open = false;
  let state = 'idle';
  let models = [];
  let errorInfo = null;
  let activeIndex = -1;
  let query = '';
  let renderedOptions = [];
  let seq = 0;
  let destroyed = false;
  let loadedOnce = false;
  let lastAutoKey = '';

  function fallbackList() {
    const raw = typeof options.getFallback === 'function' ? options.getFallback() : [];
    return normalizeModelIds(raw);
  }

  function closeMenu() {
    if (!open) return;
    open = false;
    activeIndex = -1;
    render();
  }

  // Opening shows the full fetched list so the current selection stays visible.
  // Filtering starts only after the user types a query.
  function openMenu() {
    if (destroyed || open) return;
    open = true;
    query = '';
    activeIndex = -1;
    render();
  }

  function syncActive() {
    if (activeIndex < 0 || activeIndex >= renderedOptions.length) {
      input.removeAttribute('aria-activedescendant');
    } else {
      input.setAttribute('aria-activedescendant', renderedOptions[activeIndex].id);
    }
    for (let index = 0; index < renderedOptions.length; index += 1) {
      const entry = renderedOptions[index];
      entry.node.classList.toggle('active', index === activeIndex);
      entry.node.setAttribute(
        'aria-selected',
        entry.value === input.value.trim() ? 'true' : 'false',
      );
    }
    const active = activeIndex >= 0 ? renderedOptions[activeIndex] : null;
    if (active && active.node && typeof active.node.scrollIntoView === 'function') {
      active.node.scrollIntoView({ block: 'nearest' });
    }
  }

  function addOption(value, container) {
    const index = renderedOptions.length;
    const selected = value === input.value.trim();
    const row = node('div', '', 'modelPickerOption' + (selected ? ' selected' : ''), container);
    row.id = menu.id + '-opt-' + index;
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', selected ? 'true' : 'false');
    node('span', value, 'modelPickerOptionValue', row);
    // Keep focus in the text input while clicking a suggestion.
    row.onmousedown = (event) => {
      if (event && typeof event.preventDefault === 'function') event.preventDefault();
    };
    row.onclick = () => chooseModel(value);
    renderedOptions.push({ id: row.id, value, node: row });
  }

  function renderFallback(rows) {
    if (fallbackHost) {
      if (typeof options.renderFallback === 'function') options.renderFallback(rows);
      fallbackHost.hidden = rows.length === 0;
      return;
    }
    if (!builtinFallback) return;
    builtinFallback.replaceChildren();
    if (!rows.length) return;
    node(
      'div',
      t('Known models on this connection'),
      'fieldHint modelPickerFallbackLabel',
      builtinFallback,
    );
    for (const value of rows) addOption(value, builtinFallback);
  }

  function render() {
    const expanded = open && !destroyed;
    input.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    const toggleLabel = t(expanded ? 'Hide models' : 'Show models');
    toggle.setAttribute('aria-label', toggleLabel);
    toggle.title = toggleLabel;
    toggle.classList.toggle('open', expanded);
    menu.hidden = !expanded;
    wrap.classList.toggle('busy', state === 'loading');
    loadButton.disabled = state === 'loading';
    loadButton.setAttribute('aria-busy', state === 'loading' ? 'true' : 'false');
    const loadLabel = t(loadedOnce ? 'Refresh models' : 'Load models');
    loadButton.textContent = t(loadedOnce ? 'Refresh' : 'Load models');
    loadButton.setAttribute('aria-label', loadLabel);
    loadButton.title = loadLabel;
    statusBox.replaceChildren();
    results.replaceChildren();
    if (builtinFallback) builtinFallback.replaceChildren();
    renderedOptions = [];
    activeIndex = -1;

    const fetched = state === 'ready' ? models : [];
    const filtered = filterModelIds(fetched, query).slice(0, MODEL_PICKER_MAX_VISIBLE);
    if (state === 'loading') {
      const line = node('div', t('Loading models…'), 'modelPickerMessage loading', statusBox);
      line.setAttribute('role', 'status');
    } else if (state === 'error' && errorInfo) {
      const box = node('div', '', 'modelPickerMessage error', statusBox);
      box.setAttribute('role', 'alert');
      node('div', t(errorInfo.messageKey), '', box);
    } else if (state === 'ready' && fetched.length === 0) {
      node(
        'div',
        t('No models are available. Type a model ID manually.'),
        'modelPickerMessage empty',
        statusBox,
      );
    } else if (state === 'ready' && fetched.length > 0 && filtered.length === 0) {
      node(
        'div',
        t('No models match your search. Type a model ID manually.'),
        'modelPickerMessage empty',
        statusBox,
      );
    } else if (state === 'idle') {
      const fallback = filterModelIds(fallbackList(), query);
      if (!fallback.length) {
        node(
          'div',
          t('Load models to see available IDs, or type a model ID manually.'),
          'modelPickerMessage hint',
          statusBox,
        );
      }
    }

    for (const value of filtered) addOption(value, results);
    const fallback = filterModelIds(fallbackList(), query);
    const showFallback = filtered.length === 0 && state !== 'loading' && fallback.length > 0;
    renderFallback(showFallback ? fallback : []);
    syncActive();
  }

  function chooseModel(value) {
    input.value = value;
    query = '';
    open = false;
    activeIndex = -1;
    if (typeof options.onChange === 'function') options.onChange(value, 'select');
    render();
    if (typeof input.focus === 'function') input.focus();
  }

  function setError(messageKey) {
    state = 'error';
    errorInfo = { messageKey, detail: '' };
    loadedOnce = false;
    query = '';
    open = true;
    render();
  }

  async function fetchSource(source) {
    const runId = (seq += 1);
    state = 'loading';
    models = [];
    errorInfo = null;
    activeIndex = -1;
    if (source.key) lastAutoKey = source.key;
    if (!source.auto) {
      open = true;
      query = '';
    }
    render();
    try {
      const raw =
        typeof options.fetchModels === 'function'
          ? await options.fetchModels(source.body)
          : await fetchConnectionModels(source.body);
      if (destroyed || runId !== seq) return;
      if (typeof wrap.isConnected === 'boolean' && !wrap.isConnected) return;
      models = normalizeModelIds(raw);
      state = 'ready';
      loadedOnce = true;
      errorInfo = null;
    } catch (error) {
      if (destroyed || runId !== seq) return;
      if (typeof wrap.isConnected === 'boolean' && !wrap.isConnected) return;
      models = [];
      state = 'error';
      errorInfo = modelPickerErrorInfo(error);
      loadedOnce = false;
    }
    render();
  }

  function load() {
    if (destroyed || state === 'loading') return;
    const source = typeof options.getLoadSource === 'function' ? options.getLoadSource() : null;
    if (!source || source.ok === false || source.errorKey || !source.body) {
      setError((source && source.errorKey) || MODEL_PICKER_ERROR_MESSAGES.upstream);
      return;
    }
    fetchSource({ body: source.body, key: source.key || '', auto: false });
  }

  // Fetch only when the caller exposes an unchanged enabled saved connection.
  // The source key dedupes repeated polling calls for the same revision.
  function autoSync() {
    if (destroyed) return;
    const source = typeof options.getAutoSource === 'function' ? options.getAutoSource() : null;
    if (!source || !source.body) {
      // Discard results that came from a saved connection that no longer
      // allows automatic lookup, but keep explicitly loaded draft results.
      if (lastAutoKey) invalidate();
      return;
    }
    const key = source.key || 'saved';
    if (lastAutoKey === key) return;
    fetchSource({ body: source.body, key, auto: true });
  }

  function invalidate() {
    if (destroyed) return;
    seq += 1;
    state = 'idle';
    models = [];
    errorInfo = null;
    activeIndex = -1;
    loadedOnce = false;
    lastAutoKey = '';
    query = '';
    open = false;
    render();
  }

  // Called when the connection, URL, protocol, auth mode or key changes.
  // Stale results are discarded and only saved connections may fetch again.
  function sourceChanged() {
    if (destroyed) return;
    invalidate();
    autoSync();
  }

  function closeAfterSelect() {
    open = false;
    activeIndex = -1;
    render();
  }

  function destroy() {
    if (destroyed) return;
    destroyed = true;
    seq += 1;
    open = false;
    if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
      document.removeEventListener('mousedown', onDocumentMouseDown);
    }
  }

  function onDocumentMouseDown(event) {
    if (!open) return;
    if (wrap && typeof wrap.contains === 'function' && wrap.contains(event.target)) return;
    closeMenu();
  }

  function onKeyDown(event) {
    if (!event || typeof event.key !== 'string') return;
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      if (!open) {
        openMenu();
        return;
      }
      if (!renderedOptions.length) return;
      activeIndex = (activeIndex + 1) % renderedOptions.length;
      syncActive();
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      if (!open) {
        openMenu();
        return;
      }
      if (!renderedOptions.length) return;
      activeIndex = activeIndex <= 0 ? renderedOptions.length - 1 : activeIndex - 1;
      syncActive();
    } else if (event.key === 'Enter') {
      // Enter confirms a highlighted suggestion or keeps the typed model ID.
      event.preventDefault();
      if (!open) return;
      if (activeIndex >= 0 && renderedOptions[activeIndex]) {
        chooseModel(renderedOptions[activeIndex].value);
      } else {
        closeMenu();
      }
    } else if (event.key === 'Escape') {
      if (!open) return;
      event.preventDefault();
      event.stopPropagation();
      closeMenu();
    } else if (event.key === 'Tab') {
      closeMenu();
    }
  }

  input.addEventListener('input', () => {
    query = input.value;
    activeIndex = -1;
    if (!open && (state !== 'idle' || filterModelIds(fallbackList(), input.value).length > 0)) {
      open = true;
    }
    render();
    if (typeof options.onChange === 'function') options.onChange(input.value, 'input');
  });
  input.addEventListener('keydown', onKeyDown);
  input.addEventListener('click', () => {
    if (!open && (state !== 'idle' || filterModelIds(fallbackList(), input.value).length > 0)) {
      openMenu();
    }
  });
  toggle.onmousedown = (event) => {
    if (event && typeof event.preventDefault === 'function') event.preventDefault();
  };
  toggle.onclick = () => {
    if (destroyed) return;
    if (typeof input.focus === 'function') input.focus();
    if (open) closeMenu();
    else openMenu();
  };
  loadButton.onmousedown = (event) => {
    if (event && typeof event.preventDefault === 'function') event.preventDefault();
  };
  loadButton.onclick = () => load();
  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    document.addEventListener('mousedown', onDocumentMouseDown);
  }
  render();

  return {
    element: wrap,
    input,
    toggle,
    loadButton,
    menu,
    autoSync,
    sourceChanged,
    invalidate,
    load,
    closeMenu,
    openMenu,
    closeAfterSelect,
    render,
    destroy,
    getState() {
      return {
        open,
        state,
        models: models.slice(),
        error: errorInfo ? { ...errorInfo } : null,
        loadedOnce,
      };
    },
  };
}

if (typeof module !== 'undefined')
  module.exports = {
    MODEL_PICKER_ERROR_MESSAGES,
    normalizeModelIds,
    filterModelIds,
    modelPickerErrorInfo,
    fetchConnectionModels,
  };
