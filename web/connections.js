// Model API connections. Pure helpers cover URL validation, endpoint
// resolution, credential rules and connection test interpretation; the shared
// browser state holds only public connection fields, never API keys.
const CONNECTION_PROTOCOLS = {
  openai_chat: {
    label: 'OpenAI Chat Completions',
    path: '/chat/completions',
    defaultAuth: 'bearer',
  },
  openai_responses: {
    label: 'OpenAI Responses',
    path: '/responses',
    defaultAuth: 'bearer',
  },
  anthropic_messages: {
    label: 'Anthropic Messages',
    path: '/messages',
    defaultAuth: 'api_key',
  },
};
// Provider presets only fill connection settings. Models are intentionally
// omitted because model IDs must be entered explicitly by the user.
const CONNECTION_PROVIDER_PLACEHOLDER = 'Choose a provider…';
const CONNECTION_PRESETS = {
  openai: {
    label: 'OpenAI',
    name: 'OpenAI',
    base_url: 'https://api.openai.com/v1',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
  },
  anthropic: {
    label: 'Anthropic',
    name: 'Anthropic',
    base_url: 'https://api.anthropic.com/v1',
    protocol: 'anthropic_messages',
    auth_mode: 'api_key',
  },
  deepseek: {
    label: 'DeepSeek',
    name: 'DeepSeek',
    base_url: 'https://api.deepseek.com/v1',
    protocol: 'openai_chat',
    auth_mode: 'bearer',
  },
  ollama_cloud: {
    label: 'Ollama Cloud',
    name: 'Ollama Cloud',
    base_url: 'https://ollama.com/v1',
    protocol: 'anthropic_messages',
    auth_mode: 'bearer',
  },
  ollama_local: {
    label: 'Ollama local',
    name: 'Ollama local',
    base_url: 'http://127.0.0.1:11434/v1',
    protocol: 'openai_chat',
    auth_mode: 'none',
  },
  // Custom endpoints leave URL, protocol and authentication for manual entry.
  custom: {
    label: 'Custom endpoint',
    name: '',
    base_url: '',
    protocol: '',
    auth_mode: '',
    manual: true,
  },
};

function connectionPresetOptions() {
  return [
    { id: '', name: CONNECTION_PROVIDER_PLACEHOLDER, disabled: true },
    ...Object.entries(CONNECTION_PRESETS).map(([id, preset]) => ({
      id,
      name: preset.label,
    })),
  ];
}

// Apply a provider preset to a draft without touching the stored connection.
// Switching providers always clears typed secrets and key-removal intent.
// An automatic name follows the preset; a user-entered name is preserved.
function connectionPresetDraft(current, presetId, options = {}) {
  const source = current && typeof current === 'object' ? current : {};
  const preset = CONNECTION_PRESETS[presetId];
  const currentName = typeof source.name === 'string' ? source.name : '';
  const base = {
    ...source,
    name: currentName,
    base_url: typeof source.base_url === 'string' ? source.base_url : '',
    protocol: typeof source.protocol === 'string' ? source.protocol : '',
    auth_mode: typeof source.auth_mode === 'string' ? source.auth_mode : '',
    api_key: '',
    remove_key: false,
  };
  if (!preset) return base;
  const autoName =
    options.nameAuto === true || (options.nameAuto !== false && currentName.trim() === '');
  return {
    ...base,
    name: autoName ? preset.name : currentName,
    base_url: preset.base_url,
    protocol: preset.protocol,
    auth_mode: preset.auth_mode,
  };
}
const CONNECTION_AUTH_MODES = {
  bearer: { label: 'Bearer token' },
  api_key: { label: 'x-api-key' },
  none: { label: 'No authentication (loopback only)' },
};
const CONNECTION_TEST_GUIDANCE = {
  network: 'Check the base URL, network connection, proxy and TLS certificate, then test again.',
  auth: 'Check the API key and authentication mode. Re-enter the key after changing the address or protocol.',
  model: 'Check that the model ID exists and is enabled for this key at your provider.',
  rate_limit:
    'The provider is rate limiting requests. Wait before testing again. Navo does not retry paid requests automatically.',
  timeout: 'The provider did not respond in time. Check connectivity and try again later.',
  protocol:
    'The endpoint returned an incompatible response. Check that the selected protocol matches the service.',
  unknown: 'The test failed. Check the endpoint and provider details, then try again.',
};

let apiConnections = [];

function setApiConnections(rows) {
  apiConnections = Array.isArray(rows)
    ? rows.filter((row) => row && typeof row === 'object' && typeof row.id === 'string')
    : [];
  return apiConnections;
}

async function fetchConnections() {
  const rows = await api('connections');
  return setApiConnections(rows);
}

function connectionById(id) {
  return apiConnections.find((row) => row.id === id) || null;
}

function connectionName(id) {
  return connectionById(id)?.name || '';
}

function connectionProtocolLabel(protocol) {
  return CONNECTION_PROTOCOLS[protocol]?.label || protocol || '';
}

function connectionAuthLabel(authMode) {
  return CONNECTION_AUTH_MODES[authMode]?.label || authMode || '';
}

function isLoopbackHostname(hostname) {
  const host = String(hostname || '')
    .trim()
    .toLowerCase()
    .replace(/^\[|\]$/g, '');
  return (
    host === 'localhost' ||
    host === '::1' ||
    host === '0:0:0:0:0:0:0:1' ||
    /^127(?:\.\d{1,3}){3}$/.test(host)
  );
}

function parseConnectionUrl(raw) {
  const text = typeof raw === 'string' ? raw.trim() : '';
  if (!text) return { errorKey: 'Enter a base URL.' };
  let url;
  try {
    url = new URL(text);
  } catch {
    return { errorKey: 'Enter a valid HTTP or HTTPS URL.' };
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    return { errorKey: 'Only HTTP and HTTPS addresses are supported.' };
  }
  if (url.username || url.password) {
    return { errorKey: 'Remove the username or password from the URL.' };
  }
  if (url.search) return { errorKey: 'Remove the query string from the URL.' };
  if (url.hash) return { errorKey: 'Remove the fragment from the URL.' };
  const loopback = isLoopbackHostname(url.hostname);
  if (url.protocol === 'http:' && !loopback) {
    return { errorKey: 'Use HTTPS, or HTTP only for a loopback address.' };
  }
  return { url, loopback };
}

// Resolve the final request address. Host-only URLs get /v1; custom path
// prefixes are preserved. A URL that is already a known full endpoint keeps
// its path when the protocol matches and is rejected when another protocol
// owns that endpoint.
function connectionEndpoint(baseUrl, protocol) {
  const def = CONNECTION_PROTOCOLS[protocol];
  if (!def) return { endpoint: '', errorKey: 'Choose a connection protocol.' };
  const parsed = parseConnectionUrl(baseUrl);
  if (parsed.errorKey) return { endpoint: '', errorKey: parsed.errorKey };
  const { url } = parsed;
  let path = url.pathname.replace(/\/+$/, '');
  const lower = path.toLowerCase();
  const matches = [];
  for (const [id, item] of Object.entries(CONNECTION_PROTOCOLS)) {
    for (const suffix of ['/v1' + item.path, item.path]) {
      const clean = suffix.toLowerCase();
      if (lower === clean || lower.endsWith(clean)) {
        matches.push({ id, length: clean.length });
      }
    }
  }
  matches.sort((a, b) => b.length - a.length);
  const matched = matches[0];
  if (matched) {
    if (matched.id !== protocol) {
      return {
        endpoint: '',
        errorKey:
          'This URL is an endpoint for another protocol. Choose the matching protocol or enter a base URL.',
        conflict: matched.id,
      };
    }
    return { endpoint: url.origin + path, errorKey: '' };
  }
  const basePath = lower.endsWith('/v1') ? path : path + '/v1';
  return { endpoint: url.origin + basePath + def.path, errorKey: '' };
}

function connectionEndpointKey(baseUrl, protocol) {
  const result = connectionEndpoint(baseUrl, protocol);
  return result.endpoint || (typeof baseUrl === 'string' ? baseUrl.trim() : '');
}

// Changing the protocol or normalized request address must not reuse a key.
function connectionRebindRequired(existing, draft) {
  if (!existing) return false;
  if (draft.protocol !== existing.protocol) return true;
  const oldEndpoint =
    existing.endpoint || connectionEndpoint(existing.base_url, existing.protocol).endpoint;
  const nextEndpoint = connectionEndpoint(draft.base_url, draft.protocol).endpoint;
  if (oldEndpoint && nextEndpoint && oldEndpoint !== nextEndpoint) return true;
  return false;
}

function connectionDraftValidation(draft, existing = null) {
  const errors = {};
  const name = typeof draft?.name === 'string' ? draft.name.trim() : '';
  if (!name) errors.name = 'Enter a connection name.';
  else if (name.length > 80) errors.name = 'Connection name is too long.';
  if (!CONNECTION_PROTOCOLS[draft?.protocol]) errors.protocol = 'Choose a connection protocol.';
  const parsed = parseConnectionUrl(draft?.base_url);
  if (parsed.errorKey) errors.base_url = parsed.errorKey;
  const resolved = connectionEndpoint(draft?.base_url, draft?.protocol);
  if (!errors.base_url && resolved.errorKey) errors.base_url = resolved.errorKey;
  if (!CONNECTION_AUTH_MODES[draft?.auth_mode]) {
    errors.auth_mode = 'Choose an authentication mode.';
  } else if (draft.auth_mode === 'none' && parsed.url && !parsed.loopback) {
    errors.auth_mode = 'No authentication is only allowed for a loopback address.';
  }
  const rebind = connectionRebindRequired(existing, draft || {});
  const keyTyped = typeof draft?.api_key === 'string' && draft.api_key.trim() !== '';
  if (draft?.auth_mode && draft.auth_mode !== 'none') {
    if (draft.remove_key && keyTyped) {
      errors.api_key = 'Enter a new key or remove the stored key, not both.';
    } else if (rebind && !draft.remove_key && !keyTyped) {
      errors.api_key = 'Re-enter the API key because the address or protocol changed.';
    } else if (!existing && !keyTyped) {
      errors.api_key = 'Enter an API key.';
    } else if (existing && !existing.has_key && !draft.remove_key && !keyTyped) {
      errors.api_key = 'Enter an API key.';
    }
  }
  return {
    valid: Object.keys(errors).length === 0,
    errors,
    errorKey: Object.values(errors)[0] || '',
    endpoint: resolved.endpoint || '',
    rebind,
    loopback: !!parsed.loopback,
  };
}

function connectionSavePayload(draft, existing = null) {
  const payload = {
    name: typeof draft?.name === 'string' ? draft.name.trim() : '',
    base_url: typeof draft?.base_url === 'string' ? draft.base_url.trim() : '',
    protocol: draft?.protocol || '',
    auth_mode: draft?.auth_mode || '',
    enabled: draft?.enabled !== false,
    stream: draft?.stream !== false,
  };
  if (existing?.id) {
    payload.id = existing.id;
    payload.revision = existing.revision;
  }
  if (draft?.auth_mode === 'none') {
    if (existing?.has_key) payload.api_key = '';
  } else if (draft?.remove_key) {
    payload.api_key = '';
  } else if (typeof draft?.api_key === 'string' && draft.api_key.trim() !== '') {
    payload.api_key = draft.api_key;
  }
  return payload;
}

function connectionTestPayload(draft, existing, model) {
  return {
    ...connectionSavePayload(draft, existing),
    model: typeof model === 'string' ? model.trim() : '',
  };
}

function connectionModelValidation(model) {
  const text = typeof model === 'string' ? model.trim() : '';
  if (!text) return 'Enter a model ID to test this connection.';
  if (text.length > 100) return 'Model ID is too long.';
  if (/[\u0000-\u001f\u007f]/.test(text)) return 'Model ID contains control characters.';
  return '';
}

function connectionTestCategory(message, status) {
  const text = String(message || '').toLowerCase();
  const code = Number(status);
  if (code === 401 || code === 403) return 'auth';
  if (code === 429) return 'rate_limit';
  if (code === 408 || code === 504) return 'timeout';
  if (/api key|unauthor|forbidden|auth|invalid key|permission/.test(text)) return 'auth';
  if (/rate.?limit|too many|quota/.test(text)) return 'rate_limit';
  if (/timeout|timed out|time out/.test(text)) return 'timeout';
  if (/protocol|incompatib|invalid json|unexpected (?:response|content)|unsupported/.test(text)) {
    return 'protocol';
  }
  if (/model/.test(text) && /(not found|unknown|missing|404|does not exist|invalid)/.test(text)) {
    return 'model';
  }
  if (code === 404) return 'model';
  if (/dns|connect|refused|unreachable|certificate|tls|network|proxy/.test(text)) return 'network';
  if (code === 400 || code === 422) return 'protocol';
  return 'unknown';
}

function connectionTestFeatureKeys(result, options = {}) {
  const keys = ['Text chat'];
  const stream =
    typeof result?.stream === 'boolean'
      ? result.stream
      : typeof options.stream === 'boolean'
        ? options.stream
        : true;
  keys.push(stream ? 'Streaming' : 'Non-streaming');
  keys.push('Read-only diagnosis');
  keys.push('Approved candidate edits');
  const usageKnown =
    !!result?.usage ||
    result?.usage_reported === true ||
    result?.reports_usage === true ||
    (typeof result?.input_tokens === 'number' && typeof result?.output_tokens === 'number');
  keys.push(usageKnown ? 'Reported usage' : 'Usage reporting unknown');
  return keys;
}

function connectionTestModel(result, error, options = {}) {
  if (error || result?.ok === false) {
    const source = error || result || {};
    const message = source.message || source.error || String(source || '');
    const category =
      source.category && CONNECTION_TEST_GUIDANCE[source.category]
        ? source.category
        : connectionTestCategory(message, source.status);
    const status = Number(source.status);
    const httpReached = Number.isFinite(status) && status > 0;
    const stages = {
      network:
        category === 'network' || category === 'timeout' ? 'fail' : httpReached ? 'ok' : 'unknown',
      auth: 'unknown',
      model: 'unknown',
      capabilities: 'unknown',
    };
    if (category === 'auth') {
      stages.network =
        httpReached || /api key|unauthor|forbidden/.test(message) ? 'ok' : stages.network;
      stages.auth = 'fail';
    } else if (['model', 'rate_limit', 'protocol'].includes(category)) {
      stages.network = 'ok';
      stages.auth = 'ok';
      stages.model = 'fail';
    } else if (category === 'network' || category === 'timeout') {
      stages.network = 'fail';
    } else {
      if (httpReached) stages.network = 'ok';
      stages.model = httpReached ? 'fail' : 'unknown';
    }
    return {
      ok: false,
      endpoint: result?.endpoint || options.endpoint || '',
      elapsed_ms: Number.isFinite(Number(result?.elapsed_ms)) ? Number(result.elapsed_ms) : null,
      category,
      stages,
      features: [],
      guidanceKey: CONNECTION_TEST_GUIDANCE[category],
      error: message,
    };
  }
  const data = result && typeof result === 'object' ? result : {};
  return {
    ok: true,
    endpoint: data.endpoint || options.endpoint || '',
    elapsed_ms: Number.isFinite(Number(data.elapsed_ms)) ? Number(data.elapsed_ms) : null,
    category: '',
    stages: { network: 'ok', auth: 'ok', model: 'ok', capabilities: 'ok' },
    features: connectionTestFeatureKeys(data, options),
    guidanceKey: '',
    error: '',
  };
}

// List the agents that reference a connection and the project defaults that
// point at those agents. Deleting a connection never switches providers.
function connectionAffected(connection, profiles = [], policies = []) {
  const id = connection?.id || '';
  const agents = (Array.isArray(profiles) ? profiles : []).filter(
    (profile) => profile && profile.connection_id === id,
  );
  const ids = new Set(agents.map((profile) => profile.id));
  const projects = [];
  for (const item of Array.isArray(policies) ? policies : []) {
    const policy = item?.policy;
    const project = item?.project || item?.workspace || '';
    if (!policy || !project) continue;
    const refs = [policy.implementer_id, policy.diagnostician_id, policy.repair_target].filter(
      (value) => typeof value === 'string' && value && value !== 'original',
    );
    if (refs.some((value) => ids.has(value))) projects.push(project);
  }
  return { agents, projects: [...new Set(projects)] };
}

function connectionModels(connectionId, profiles = []) {
  const seen = new Set();
  const models = [];
  for (const profile of Array.isArray(profiles) ? profiles : []) {
    if (!profile || profile.connection_id !== connectionId || profile.engine !== 'api') continue;
    const model = typeof profile.model === 'string' ? profile.model.trim() : '';
    if (model && !seen.has(model)) {
      seen.add(model);
      models.push(model);
    }
  }
  return models;
}

function cachedConnectionPolicies() {
  if (typeof policyCache === 'undefined') return [];
  const rows = [];
  for (const [project, record] of policyCache.entries()) {
    if (record?.status === 'ready' && record.data) rows.push({ project, policy: record.data });
  }
  return rows;
}

if (typeof module !== 'undefined')
  module.exports = {
    CONNECTION_PROTOCOLS,
    CONNECTION_AUTH_MODES,
    CONNECTION_TEST_GUIDANCE,
    CONNECTION_PROVIDER_PLACEHOLDER,
    CONNECTION_PRESETS,
    connectionPresetOptions,
    connectionPresetDraft,
    isLoopbackHostname,
    parseConnectionUrl,
    connectionEndpoint,
    connectionEndpointKey,
    connectionRebindRequired,
    connectionDraftValidation,
    connectionSavePayload,
    connectionTestPayload,
    connectionModelValidation,
    connectionTestCategory,
    connectionTestModel,
    connectionTestFeatureKeys,
    connectionAffected,
    connectionModels,
  };
