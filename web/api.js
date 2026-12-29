// Custom API agent helpers shared by the browser UI and Node tests. API
// profiles use engine "api", reference a connection by id and never fall back
// to a local CLI agent.
const API_ISSUE_TEXTS = {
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
const API_FILES_TEXTS = {
  api_read_only_verified:
    'This API agent is read-only. Enable candidate edits in Agents to use it for verified tasks.',
  api_files_none: 'Choose at least one file for the API agent to edit.',
  api_files_preview: 'Preview the exact file text before sending.',
};
const API_PROTOCOL_LABELS = {
  openai_chat: 'OpenAI Chat Completions',
  openai_responses: 'OpenAI Responses',
  anthropic_messages: 'Anthropic Messages',
};
const API_AUTH_LABELS = {
  bearer: 'Bearer token',
  api_key: 'x-api-key',
  none: 'No authentication (loopback only)',
};

function isApiProfile(profile) {
  return !!profile && profile.engine === 'api';
}

function profileEngineName(engine) {
  if (engine === 'claude') return 'Claude Code';
  if (engine === 'codex') return 'Codex';
  if (engine === 'api') return 'Custom API';
  return typeof engine === 'string' ? engine : '';
}

function apiIssueConnections(connections) {
  if (Array.isArray(connections)) return connections;
  return typeof apiConnections !== 'undefined' && Array.isArray(apiConnections)
    ? apiConnections
    : [];
}

// Return a stable issue code for an API profile, or an empty string.
function apiProfileIssue(profile, connections) {
  if (!profile) return 'missing';
  if (profile.enabled === false) return 'disabled';
  if (!isApiProfile(profile)) return '';
  if (typeof profile.model !== 'string' || !profile.model.trim()) return 'model_missing';
  if (typeof profile.connection_id !== 'string' || !profile.connection_id) {
    return 'connection_missing';
  }
  const list = apiIssueConnections(connections);
  const connection = list.find((item) => item && item.id === profile.connection_id);
  if (!connection) return 'connection_missing';
  if (connection.enabled === false) return 'connection_disabled';
  let endpoint = typeof connection.endpoint === 'string' ? connection.endpoint : '';
  if (!endpoint && typeof connectionEndpoint === 'function') {
    const resolved = connectionEndpoint(connection.base_url, connection.protocol);
    if (resolved.errorKey) return 'connection_invalid';
    endpoint = resolved.endpoint;
  }
  if (!endpoint) return 'connection_invalid';
  if (connection.auth_mode !== 'none' && !connection.has_key) return 'connection_no_key';
  return '';
}

function apiProfileIssueMessage(code) {
  return API_ISSUE_TEXTS[code] || '';
}

function apiModelValidation(model) {
  const text = typeof model === 'string' ? model.trim() : '';
  if (!text) return 'Enter a model ID.';
  if (text.length > 100) return 'Model ID is too long.';
  if (/[\u0000-\u001f\u007f]/.test(text)) return 'Model ID contains control characters.';
  return '';
}

function apiFilesIssueMessage(code) {
  return API_FILES_TEXTS[code] || '';
}

// Resolved destination for an API profile, using the pinned connection catalog.
function apiDestination(profile, connections) {
  if (!isApiProfile(profile)) return null;
  const list = apiIssueConnections(connections);
  const connection = list.find((item) => item && item.id === profile.connection_id) || null;
  let endpoint = connection?.endpoint || '';
  if (!endpoint && connection && typeof connectionEndpoint === 'function') {
    endpoint = connectionEndpoint(connection.base_url, connection.protocol).endpoint || '';
  }
  return {
    connection,
    connectionId: profile.connection_id || '',
    name: connection?.name || '',
    endpoint,
    model: typeof profile.model === 'string' ? profile.model : '',
    protocol: connection?.protocol || '',
    authMode: connection?.auth_mode || '',
    revision: Number.isFinite(Number(connection?.revision)) ? Number(connection.revision) : null,
    allowEdits: profile.allow_edits === true,
  };
}

function profileProviderKey(profile) {
  if (!profile) return '';
  if (isApiProfile(profile)) return 'api:' + (profile.connection_id || '');
  return profile.engine || '';
}

// Two distinct API profiles may share one connection; CLI profiles keep the
// existing cross-engine pairing. A profile may never review itself.
function profilesCanPair(lead, reviewer) {
  if (!lead || !reviewer) return true;
  if (lead.id && reviewer.id && lead.id === reviewer.id) return false;
  if (isApiProfile(lead) || isApiProfile(reviewer)) return true;
  return lead.engine !== reviewer.engine;
}

function sameModelReview(lead, reviewer, connections) {
  if (!lead || !reviewer || lead.id === reviewer.id) return false;
  if (!isApiProfile(lead) || !isApiProfile(reviewer)) return false;
  const a = apiDestination(lead, connections);
  const b = apiDestination(reviewer, connections);
  if (!a || !b || !a.model.trim() || a.model.trim() !== b.model.trim()) return false;
  if (a.connectionId && a.connectionId === b.connectionId) return true;
  return !!a.endpoint && a.endpoint === b.endpoint;
}

// Pin the revision of every connection used by API profiles in this request.
function connectionRevisionsFor(profiles, connections) {
  const list = apiIssueConnections(connections);
  const map = {};
  for (const profile of Array.isArray(profiles) ? profiles : []) {
    if (!isApiProfile(profile) || !profile.connection_id) continue;
    const connection = list.find((item) => item && item.id === profile.connection_id);
    const revision = Number(connection?.revision);
    if (connection && Number.isFinite(revision) && revision >= 0) {
      map[profile.connection_id] = revision;
    }
  }
  return map;
}

function apiFilesPayload(files) {
  return (Array.isArray(files) ? files : [])
    .filter(
      (file) =>
        file && typeof file.path === 'string' && file.path && typeof file.sha256 === 'string',
    )
    .map((file) => ({ path: file.path, sha256: file.sha256 }));
}

function apiFilesKey(workspace, paths) {
  const clean = [
    ...new Set(
      (Array.isArray(paths) ? paths : []).filter((path) => typeof path === 'string' && path),
    ),
  ]
    .sort()
    .join('\n');
  return String(workspace || '') + '\u0000' + clean;
}

// Decide whether a verified task may be sent to an API implementer. Plain
// chat never requires approved files.
function apiFilesIssue(profile, state = {}) {
  if (!isApiProfile(profile)) return '';
  if (profile.allow_edits !== true) return 'api_read_only_verified';
  const paths = Array.isArray(state.paths) ? state.paths : [];
  if (!paths.length) return 'api_files_none';
  const previews = Array.isArray(state.previews) ? state.previews : [];
  if (!previews.length) return 'api_files_preview';
  if (state.previewKey !== apiFilesKey(state.workspace, paths)) return 'api_files_preview';
  return '';
}

// Extra fields for POST /api/sessions. API plain chat omits api_files while
// still pinning connection revisions; verified API editing includes both.
function apiSessionExtras({
  leadProfile = null,
  reviewerProfile = null,
  connections = null,
  suite = '',
  checkOnly = false,
  apiFiles = [],
} = {}) {
  const involved = [leadProfile, reviewerProfile].filter(isApiProfile);
  if (!involved.length) return {};
  const extras = { connection_revisions: connectionRevisionsFor(involved, connections) };
  if (!checkOnly && suite && isApiProfile(leadProfile) && leadProfile.allow_edits === true) {
    const files = apiFilesPayload(apiFiles);
    if (files.length) extras.api_files = files;
  }
  return extras;
}

// Repaired API handoffs approve candidate files through api_paths.
function handoffPreviewBody({ runId, purpose, profileId, references = [], apiPaths = [] }) {
  const body = {
    purpose,
    references: (Array.isArray(references) ? references : []).map((ref) => ({
      id: ref.id,
      part: Number.isFinite(Number(ref.part)) ? Number(ref.part) : 0,
    })),
  };
  if (profileId) body.profile_id = profileId;
  if (purpose === 'repair') {
    const paths = [
      ...new Set(
        (Array.isArray(apiPaths) ? apiPaths : []).filter(
          (path) => typeof path === 'string' && path,
        ),
      ),
    ];
    if (paths.length) body.api_paths = paths;
  }
  return body;
}

function handoffPreviewApiPaths(profile, purpose, apiPaths) {
  if (!isApiProfile(profile) || purpose !== 'repair' || profile.allow_edits !== true) return [];
  return [
    ...new Set(
      (Array.isArray(apiPaths) ? apiPaths : []).filter((path) => typeof path === 'string' && path),
    ),
  ];
}

// Host displayed to the user before an API request that carries conversation
// context. Falls back to an empty string when the endpoint is not a valid URL.
function apiEndpointHost(endpoint) {
  const text = typeof endpoint === 'string' ? endpoint.trim() : '';
  if (!text) return '';
  try {
    return new URL(text).host;
  } catch {
    return '';
  }
}

function apiConsentParticipant(role, profile, connections) {
  const dest = apiDestination(profile, connections);
  const host = apiEndpointHost(dest?.endpoint) || apiEndpointHost(dest?.connection?.base_url) || '';
  return {
    role,
    profileId: profile?.id || '',
    name: profile?.name || profile?.id || 'Custom API',
    connectionId: dest?.connectionId || '',
    endpoint: dest?.endpoint || '',
    host,
    model: typeof dest?.model === 'string' ? dest.model.trim() : '',
  };
}

// Decide whether submitting a session request needs an explicit privacy
// confirmation for an API participant. Context-bearing requests include parent
// conversation history, peer review, or a repair handoff. Plain API chat
// without those features keeps its existing composer notice only.
function apiConsentModel({
  request = {},
  leadProfile = null,
  reviewerProfile = null,
  connections = null,
  handoff = null,
} = {}) {
  const participants = [];
  if (isApiProfile(leadProfile)) {
    participants.push(apiConsentParticipant('lead', leadProfile, connections));
  }
  if (request?.peer_review === true && isApiProfile(reviewerProfile)) {
    participants.push(apiConsentParticipant('reviewer', reviewerProfile, connections));
  }
  const reasons = {
    parentHistory: typeof request?.parent_id === 'string' && request.parent_id.trim() !== '',
    peer: request?.peer_review === true,
    handoff: request?.resume_candidate === true || !!handoff,
  };
  const required =
    participants.length > 0 && (reasons.parentHistory || reasons.peer || reasons.handoff);
  if (!required) return { required: false, reasons, participants: [], entries: [] };
  const entries = [
    {
      key: 'Conversation context and previous responses may be sent to the Custom API provider(s) below.',
      values: {},
    },
    ...participants.map((participant) => ({
      key:
        participant.role === 'reviewer'
          ? 'Reviewer API destination: {name} · {host} · {model}'
          : 'Lead API destination: {name} · {host} · {model}',
      values: {
        name: participant.name,
        host: participant.host || '—',
        model: participant.model || '—',
      },
    })),
    { key: 'Send this request with that context?', values: {} },
  ];
  return { required: true, reasons, participants, entries };
}

function apiProtocolLabel(protocol) {
  return API_PROTOCOL_LABELS[protocol] || protocol || '';
}

function apiAuthLabel(authMode) {
  return API_AUTH_LABELS[authMode] || authMode || '';
}

function apiProfileRoute(profile, connections) {
  const dest = apiDestination(profile, connections);
  const connection =
    dest?.name || (typeof t === 'function' ? t('Connection missing') : 'Connection missing');
  const access = profile?.allow_edits
    ? typeof t === 'function'
      ? t('Can edit approved files')
      : 'Can edit approved files'
    : typeof t === 'function'
      ? t('Read-only')
      : 'Read-only';
  return [connection, dest?.model || '—', access].join(' · ');
}

// Small destination line in the composer so the user sees where an API
// request will go and what the agent may do before pressing Send.
function renderApiNotice() {
  if (typeof document === 'undefined') return;
  const box = el('apiNotice');
  if (!box) return;
  const currentProfile =
    config && lead && typeof profile === 'function' ? profile(lead.value) : null;
  if (!currentProfile || !isApiProfile(currentProfile)) {
    box.hidden = true;
    box.replaceChildren();
    return;
  }
  const list = apiIssueConnections();
  const dest = apiDestination(currentProfile, list);
  box.hidden = false;
  box.replaceChildren();
  const line = node('div', '', 'apiNoticeLine', box);
  node('strong', t('Custom API request'), '', line);
  node(
    'span',
    [dest?.name || t('Connection missing'), dest?.model || t('Model missing'), dest?.endpoint || '']
      .filter(Boolean)
      .join(' · '),
    'meta apiNoticeMeta',
    line,
  );
  node(
    'span',
    t(currentProfile.allow_edits ? 'Can edit approved files' : 'Read-only'),
    'badge apiAccess ' + (currentProfile.allow_edits ? 'edit' : 'read'),
    line,
  );
  const issue = apiProfileIssue(currentProfile, list);
  if (issue) node('div', t(apiProfileIssueMessage(issue)), 'apiNoticeWarn', box);
}

if (typeof module !== 'undefined')
  module.exports = {
    API_ISSUE_TEXTS,
    API_FILES_TEXTS,
    API_PROTOCOL_LABELS,
    API_AUTH_LABELS,
    isApiProfile,
    profileEngineName,
    apiProfileIssue,
    apiProfileIssueMessage,
    apiModelValidation,
    apiFilesIssueMessage,
    apiDestination,
    profileProviderKey,
    profilesCanPair,
    sameModelReview,
    connectionRevisionsFor,
    apiFilesPayload,
    apiFilesKey,
    apiFilesIssue,
    apiSessionExtras,
    apiEndpointHost,
    apiConsentModel,
    handoffPreviewBody,
    handoffPreviewApiPaths,
    apiProtocolLabel,
    apiAuthLabel,
    apiProfileRoute,
  };
