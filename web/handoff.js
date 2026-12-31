// Handoff preview and confirmation. A preview never starts a model call.
// It shows the exact prompt text, the recipient, remaining budget, omitted
// items and warnings; changing recipient or optional references requires a
// fresh preview and fresh confirmation. Confirmation submits the preview ID
// with an idempotency key so repeated clicks or restarts cannot double charge.
let handoffState = null;
let handoffRequestTicket = 0;

// UTF-8 byte length of the exact prompt text, without relying on browser APIs
// in Node tests.
function utf8Bytes(text) {
  const value = typeof text === 'string' ? text : '';
  if (typeof TextEncoder !== 'undefined') return new TextEncoder().encode(value).length;
  if (typeof Buffer !== 'undefined') return Buffer.byteLength(value, 'utf8');
  return unescape(encodeURIComponent(value)).length;
}

function hbNonNegative(value) {
  const n = Number(value);
  return Number.isFinite(n) && n >= 0 ? n : 0;
}

function hbPositiveOrNull(value) {
  if (value === null || value === undefined || value === '') return null;
  const n = Number(value);
  return Number.isFinite(n) && n > 0 ? n : null;
}

// Browser helpers. Real desktop diagnosis is available for Claude Code and
// custom API agents (Navo only sends inline text); mock mode keeps its
// bundled mock roles for both CLI engines.
function handoffMockMode() {
  return typeof config !== 'undefined' && !!config && config.mock === true;
}

function handoffCanDiagnose(profile, tools = {}, options = {}) {
  if (!profile || typeof profile !== 'object') return false;
  if (profile.enabled === false) return false;
  if (profile.engine !== 'api' && profile.engine && tools && tools[profile.engine] === false)
    return false;
  if (options.mock === true) return true;
  return profile.engine === 'claude' || profile.engine === 'api';
}

function handoffClaudeCandidate(profiles = [], tools = {}, run = null) {
  const list = Array.isArray(profiles) ? profiles : [];
  const candidates = list.filter(
    (p) =>
      p &&
      p.id &&
      p.enabled !== false &&
      (p.engine === 'claude' || p.engine === 'api') &&
      (p.engine === 'api' || tools?.[p.engine] !== false),
  );
  const implementerId = run?.implementer_id || run?.assignment?.lead?.id || run?.lead_id || '';
  return (
    candidates.find((p) => p.id !== implementerId) ||
    candidates.find((p) => p.id === implementerId) ||
    candidates[0] ||
    null
  );
}

// Common backend omissions, blocked explanations and preview warnings. The
// UI translates these segments into the active language; the exact prompt
// text is never modified.
const handoffBackendRules = [
  {
    re: /Read-only diagnosis is unavailable for this configuration: /g,
    key: 'Read-only diagnosis is unavailable for this configuration: ',
  },
  {
    re: /Read-only diagnosis is unavailable for Codex: its CLI cannot be proven tool-free/g,
    key: 'Read-only diagnosis is unavailable for Codex: its CLI cannot be proven tool-free',
  },
  {
    re: /Read-only diagnosis is unavailable: the configured program is not the standard Claude Code 'claude' command/g,
    key: "Read-only diagnosis is unavailable: the configured program is not the standard Claude Code 'claude' command",
  },
  {
    re: /Read-only diagnosis is unavailable: /g,
    key: 'Read-only diagnosis is unavailable: ',
  },
  {
    re: /Claude Code CLI is unavailable for read-only diagnosis/g,
    key: 'Claude Code CLI is unavailable for read-only diagnosis',
  },
  {
    re: /Claude Code CLI version check timed out; read-only diagnosis is disabled/g,
    key: 'Claude Code CLI version check timed out; read-only diagnosis is disabled',
  },
  {
    re: /Claude Code CLI version check failed; read-only diagnosis is disabled/g,
    key: 'Claude Code CLI version check failed; read-only diagnosis is disabled',
  },
  {
    re: /Cannot verify the Claude Code CLI version; read-only diagnosis is disabled/g,
    key: 'Cannot verify the Claude Code CLI version; read-only diagnosis is disabled',
  },
  {
    re: /Claude Code CLI (\d+)\.(\d+)\.(\d+) is older than the supported (\d+)\.(\d+)\.(\d+) for read-only diagnosis/g,
    key: 'Claude Code CLI {current} is older than the supported {required} for read-only diagnosis',
    values: (m) => ({
      current: `${m[1]}.${m[2]}.${m[3]}`,
      required: `${m[4]}.${m[5]}.${m[6]}`,
    }),
  },
  {
    re: /Configured Claude Code model is missing a value/g,
    key: 'Configured Claude Code model is missing a value',
  },
  {
    re: /Configured Claude Code model name is invalid for read-only diagnosis/g,
    key: 'Configured Claude Code model name is invalid for read-only diagnosis',
  },
  {
    re: /Multiple different Claude Code models are configured for read-only diagnosis/g,
    key: 'Multiple different Claude Code models are configured for read-only diagnosis',
  },
  {
    re: /Cannot check the Claude Code CLI version for read-only diagnosis/g,
    key: 'Cannot check the Claude Code CLI version for read-only diagnosis',
  },
  {
    re: /Required handoff evidence exceeds the preview size limit\. Reduce the task or remove references and generate a new preview\./g,
    key: 'Required handoff evidence exceeds the preview size limit. Reduce the task or remove references and generate a new preview.',
  },
  {
    re: /Agent call limit reached: (\d+) of (\d+) call\(s\)\./g,
    key: 'Agent call limit reached: {calls} of {max} call(s).',
    values: (m) => ({ calls: m[1], max: m[2] }),
  },
  {
    re: /Reported token limit reached: (\d+) of (\d+) tokens\./g,
    key: 'Reported token limit reached: {reported} of {max} tokens.',
    values: (m) => ({ reported: m[1], max: m[2] }),
  },
  {
    re: /Cannot verify the remaining token budget because prior usage was not reported\./g,
    key: 'Cannot verify the remaining token budget because prior usage was not reported.',
  },
  {
    re: /Execution time limit reached: maximum of (\d+) second\(s\)\./g,
    key: 'Execution time limit reached: maximum of {max} second(s).',
    values: (m) => ({ max: m[1] }),
  },
  {
    re: /Execution budget is exhausted: ([^\s]+)/g,
    key: 'Execution budget is exhausted: {reason}',
    values: (m) => ({ reason: m[1] }),
  },
  {
    re: /Raw test runner logs are excluded; only structured failure diagnostics are included\./g,
    key: 'Raw test runner logs are excluded; only structured failure diagnostics are included.',
  },
  {
    re: /Original test replay result is missing from the recorded evidence\./g,
    key: 'Original test replay result is missing from the recorded evidence.',
  },
  {
    re: /Diff excerpt for (.+?) was truncated\./g,
    key: 'Diff excerpt for {path} was truncated.',
    values: (m) => ({ path: m[1] }),
  },
  {
    re: /Diff excerpts for (\d+) changed file\(s\) were omitted to bound the preview\./g,
    key: 'Diff excerpts for {n} changed file(s) were omitted to bound the preview.',
    values: (m) => ({ n: m[1] }),
  },
  {
    re: /The stored candidate diff preview was already truncated by the patch limit\./g,
    key: 'The stored candidate diff preview was already truncated by the patch limit.',
  },
  {
    re: /Files outside the candidate patch and credential or generated paths are excluded\./g,
    key: 'Files outside the candidate patch and credential or generated paths are excluded.',
  },
  {
    re: /Repeated attempt summaries were deduplicated\./g,
    key: 'Repeated attempt summaries were deduplicated.',
  },
  {
    re: /Long attempt or chat text was omitted from the preview\./g,
    key: 'Long attempt or chat text was omitted from the preview.',
  },
  {
    re: /Raw test log output in attempt summaries was omitted\./g,
    key: 'Raw test log output in attempt summaries was omitted.',
  },
  {
    re: /Earlier attempt summaries were omitted from the preview\./g,
    key: 'Earlier attempt summaries were omitted from the preview.',
  },
  {
    re: /Diagnosis output was truncated in the preview\./g,
    key: 'Diagnosis output was truncated in the preview.',
  },
  {
    re: /(\d+) selected project reference\(s\) were shortened to fit the preview limit\./g,
    key: '{n} selected project reference(s) were shortened to fit the preview limit.',
    values: (m) => ({ n: m[1] }),
  },
  {
    re: /Unrelated conversation history is excluded from this handoff prompt\./g,
    key: 'Unrelated conversation history is excluded from this handoff prompt.',
  },
  {
    re: /No live filesystem or tool access is provided to the diagnostician\./g,
    key: 'No live filesystem or tool access is provided to the diagnostician.',
  },
  {
    re: /Absolute workspace paths were removed from the handoff prompt\./g,
    key: 'Absolute workspace paths were removed from the handoff prompt.',
  },
  {
    re: /Likely credentials were redacted from the handoff prompt\./g,
    key: 'Likely credentials were redacted from the handoff prompt.',
  },
  {
    re: /Prompt was truncated to the preview size limit; the handoff is blocked until the evidence fits\./g,
    key: 'Prompt was truncated to the preview size limit; the handoff is blocked until the evidence fits.',
  },
  {
    re: /This handoff will call (.+?); one turn may still exceed the remaining token budget\./g,
    key: 'This handoff will call {name}; one turn may still exceed the remaining token budget.',
    values: (m) => ({ name: m[1] }),
  },
  {
    re: /Some prior usage was not reported; token totals are incomplete\./g,
    key: 'Some prior usage was not reported; token totals are incomplete.',
  },
  {
    re: /A previous (.+?) phase reported (\d+) tokens, above the remaining (\d+) tokens\./g,
    key: 'A previous {phase} phase reported {reported} tokens, above the remaining {remaining} tokens.',
    values: (m) => ({ phase: m[1], reported: m[2], remaining: m[3] }),
  },
  {
    re: /The previous run stopped because the same failure repeated without changes\./g,
    key: 'The previous run stopped because the same failure repeated without changes.',
  },
];

function backendTextSegments(text) {
  const value = typeof text === 'string' ? text : '';
  if (!value) return [];
  const matches = [];
  for (const rule of handoffBackendRules) {
    rule.re.lastIndex = 0;
    let match;
    while ((match = rule.re.exec(value))) {
      const start = match.index;
      const end = start + match[0].length;
      if (!matches.some((other) => start < other.end && end > other.start)) {
        matches.push({
          start,
          end,
          key: rule.key,
          values: typeof rule.values === 'function' ? rule.values(match) : {},
        });
      }
      if (match[0].length === 0) rule.re.lastIndex += 1;
    }
  }
  matches.sort((a, b) => a.start - b.start);
  const segments = [];
  let cursor = 0;
  for (const match of matches) {
    if (match.start > cursor) segments.push({ text: value.slice(cursor, match.start) });
    segments.push({ key: match.key, values: match.values });
    cursor = match.end;
  }
  if (cursor < value.length) segments.push({ text: value.slice(cursor) });
  return segments;
}

function handoffBackendText(text) {
  const value = typeof text === 'string' ? text : '';
  if (!value || typeof format !== 'function') return value;
  return backendTextSegments(value)
    .map((segment) =>
      segment.text !== undefined ? segment.text : format(segment.key, segment.values || {}),
    )
    .join('');
}

// Normalize the budget report returned with a preview. The server may return
// a full budget report or a handoff-style remaining object; both are accepted
// and never treated as a cost estimate.
function previewBudgetModel(budget) {
  if (!budget || typeof budget !== 'object') return null;
  const rawLimits = budget.limits && typeof budget.limits === 'object' ? budget.limits : {};
  const limits = {
    max_seconds: hbPositiveOrNull(rawLimits.max_seconds),
    max_agent_calls: hbPositiveOrNull(rawLimits.max_agent_calls),
    max_reported_tokens: hbPositiveOrNull(rawLimits.max_reported_tokens),
  };
  const rawRemaining =
    budget.remaining && typeof budget.remaining === 'object' ? budget.remaining : null;
  const elapsed_ms = hbNonNegative(budget.elapsed_ms);
  const calls = hbNonNegative(budget.calls);
  const reported_tokens = hbNonNegative(budget.reported_tokens);
  const missingRaw =
    typeof budget.missing_usage === 'number'
      ? budget.missing_usage
      : budget.missing_usage === true
        ? 1
        : 0;
  const missingUsage = Math.max(
    hbNonNegative(missingRaw),
    rawRemaining ? hbNonNegative(rawRemaining.missing_usage) : 0,
  );
  const hasRemaining =
    !!rawRemaining &&
    ['seconds_ms', 'calls', 'tokens'].some(
      (key) => rawRemaining[key] !== undefined && rawRemaining[key] !== null,
    );
  const hasLimits =
    limits.max_seconds !== null ||
    limits.max_agent_calls !== null ||
    limits.max_reported_tokens !== null ||
    hasRemaining ||
    budget.hasLimits === true;
  const tokensKnown =
    rawRemaining && typeof rawRemaining.tokensKnown === 'boolean'
      ? rawRemaining.tokensKnown
      : limits.max_reported_tokens !== null && missingUsage > 0
        ? false
        : true;
  const remaining = {
    seconds_ms:
      rawRemaining && rawRemaining.seconds_ms !== undefined && rawRemaining.seconds_ms !== null
        ? hbNonNegative(rawRemaining.seconds_ms)
        : limits.max_seconds === null
          ? null
          : Math.max(0, limits.max_seconds * 1000 - elapsed_ms),
    calls:
      rawRemaining && rawRemaining.calls !== undefined && rawRemaining.calls !== null
        ? hbNonNegative(rawRemaining.calls)
        : limits.max_agent_calls === null
          ? null
          : Math.max(0, limits.max_agent_calls - calls),
    tokens:
      rawRemaining && rawRemaining.tokens !== undefined && rawRemaining.tokens !== null
        ? hbNonNegative(rawRemaining.tokens)
        : limits.max_reported_tokens === null
          ? null
          : tokensKnown
            ? Math.max(0, limits.max_reported_tokens - reported_tokens)
            : null,
    tokensKnown,
  };
  return {
    limits,
    hasLimits,
    remaining,
    missingUsage,
    elapsed_ms,
    calls,
    reported_tokens,
  };
}

function previewBudgetEntries(budget) {
  const model = previewBudgetModel(budget);
  if (!model) return [{ key: 'No execution limits were set on the previous run.', values: {} }];
  if (!model.hasLimits)
    return [{ key: 'No execution limits were set on the previous run.', values: {} }];
  const entries = [];
  const remaining = model.remaining;
  if (remaining.seconds_ms !== null && remaining.seconds_ms !== undefined)
    entries.push({
      key: 'Time left: {seconds} s',
      values: { seconds: Math.floor(Math.max(0, remaining.seconds_ms) / 1000) },
    });
  if (remaining.calls !== null && remaining.calls !== undefined)
    entries.push({ key: 'Agent calls left: {n}', values: { n: remaining.calls } });
  if (remaining.tokens !== null && remaining.tokens !== undefined)
    entries.push({ key: 'Reported tokens left: {n}', values: { n: remaining.tokens } });
  else if (remaining.tokensKnown === false)
    entries.push({ key: 'Reported tokens left: unknown (usage missing)', values: {} });
  if (model.missingUsage > 0)
    entries.push({ key: 'Some usage was not reported on the previous run.', values: {} });
  return entries;
}

// Used budget so far, shown before sending alongside the prepared byte count.
function previewBudgetUsed(budget) {
  if (!budget || typeof budget !== 'object') return null;
  if (
    budget.elapsed_ms === undefined &&
    budget.calls === undefined &&
    budget.reported_tokens === undefined
  )
    return null;
  const model = previewBudgetModel(budget);
  if (!model || !model.hasLimits) return null;
  return {
    key: 'Used so far: {calls} call(s) · {tokens} reported tokens · {seconds} s',
    values: {
      calls: model.calls,
      tokens: model.reported_tokens,
      seconds: (model.elapsed_ms / 1000).toFixed(1),
    },
  };
}

// A client-side risk reminder in addition to the server warning. The server
// remains authoritative for blocking a call that is already exhausted.
function handoffRiskWarning(preview, usage = null) {
  const budget = preview?.budget ? previewBudgetModel(preview.budget) : null;
  if (budget && budget.hasLimits) {
    const remaining = budget.remaining;
    if (budget.limits.max_agent_calls !== null && remaining.calls !== null && remaining.calls <= 0)
      return 'The agent call limit is reached. Further agent calls are blocked.';
    if (
      budget.limits.max_seconds !== null &&
      remaining.seconds_ms !== null &&
      remaining.seconds_ms <= 0
    )
      return 'The time limit is reached. Further agent calls are blocked.';
    if (remaining.tokensKnown === false && budget.missingUsage > 0)
      return 'Usage is missing on this task, so the remaining token budget cannot be confirmed.';
    if (
      budget.limits.max_reported_tokens !== null &&
      remaining.tokens !== null &&
      remaining.tokens <= 0
    )
      return 'The reported token limit is reached. Further agent calls are blocked.';
  }
  if (usage && Array.isArray(usage.calls) && budget && budget.remaining.tokens !== null) {
    const phase = preview?.purpose === 'repair' ? 'repair' : 'diagnose';
    const spent = usage.calls
      .filter(
        (call) =>
          call &&
          call.profile_id === preview?.profile_id &&
          call.phase === phase &&
          !call.missing_usage,
      )
      .reduce(
        (sum, call) => sum + hbNonNegative(call.input_tokens) + hbNonNegative(call.output_tokens),
        0,
      );
    if (spent > budget.remaining.tokens)
      return 'Earlier calls for this agent and phase used more reported tokens than remain in the budget. This call may exceed the limit.';
  }
  return '';
}

function previewModel(data, now = Date.now()) {
  if (!data || typeof data !== 'object') return null;
  const prompt = typeof data.prompt === 'string' ? data.prompt : '';
  const hasBytes =
    data.prompt_bytes !== null && data.prompt_bytes !== undefined && data.prompt_bytes !== '';
  const rawBytes = Number(data.prompt_bytes);
  const prompt_bytes =
    hasBytes && Number.isFinite(rawBytes) && rawBytes >= 0 ? rawBytes : utf8Bytes(prompt);
  const expiresRaw = Number(data.expires_at_ms);
  const hasExpiry =
    data.expires_at_ms !== undefined && data.expires_at_ms !== null && Number.isFinite(expiresRaw);
  const expires_at_ms = hasExpiry ? expiresRaw : 0;
  const expired = hasExpiry && expires_at_ms <= now;
  const blocked = typeof data.blocked === 'string' ? data.blocked : '';
  const warning = typeof data.warning === 'string' ? data.warning : '';
  const omissions = Array.isArray(data.omissions)
    ? data.omissions.filter((item) => typeof item === 'string')
    : [];
  const preview_id = typeof data.preview_id === 'string' ? data.preview_id : '';
  const profile_id = typeof data.profile_id === 'string' ? data.profile_id : '';
  const recipient =
    typeof data.recipient === 'string' && data.recipient ? data.recipient : profile_id;
  const revisionRaw = Number(data.connection_revision);
  return {
    preview_id,
    expires_at_ms,
    remainingMs: hasExpiry ? Math.max(0, expires_at_ms - now) : null,
    profile_id,
    recipient,
    purpose: data.purpose === 'repair' ? 'repair' : 'diagnose',
    // Legacy broad repairs require one-shot explicit consent at confirm time.
    full_suite_confirmation_required: data.full_suite_confirmation_required === true,
    verification_scope:
      typeof data.verification_scope === 'string' ? data.verification_scope : '',
    prompt,
    prompt_bytes,
    omissions,
    budget: data.budget && typeof data.budget === 'object' ? data.budget : null,
    warning,
    blocked,
    expired,
    endpoint: typeof data.endpoint === 'string' ? data.endpoint : '',
    model: typeof data.model === 'string' ? data.model : '',
    protocol: typeof data.protocol === 'string' ? data.protocol : '',
    connection_revision:
      data.connection_revision !== undefined &&
      data.connection_revision !== null &&
      Number.isFinite(revisionRaw)
        ? revisionRaw
        : null,
    canConfirm: !!preview_id && !blocked && !expired,
  };
}

// Only a repair preview that explicitly requires full-suite consent can carry
// `full_suite_confirmed`. Diagnosis previews and blocked previews never widen.
function handoffFullSuiteRequired(preview) {
  return (
    !!preview &&
    preview.purpose === 'repair' &&
    preview.full_suite_confirmation_required === true &&
    !preview.blocked
  );
}

function handoffPayload(previewId, idempotencyKey, fullSuiteConfirmed = false) {
  const payload = { preview_id: previewId, idempotency_key: idempotencyKey };
  if (fullSuiteConfirmed === true) payload.full_suite_confirmed = true;
  return payload;
}

function handoffConfirmLabel(preview) {
  return {
    key: 'I reviewed this exact prompt and confirm sending to {name}.',
    values: { name: preview?.recipient || '' },
  };
}

// Browser UI.
function handoffPurposeText(purpose) {
  const label = typeof purposeLabel === 'function' ? purposeLabel(purpose) : '';
  return label ? t(label) : t('Handoff');
}

function handoffProfileName(id) {
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const profile = profiles.find((item) => item.id === id);
  return profile?.name || id || t('recipient');
}

function recipientOptions(currentId, purpose = 'diagnose') {
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = typeof config !== 'undefined' ? config.tools || {} : {};
  const mock = handoffMockMode();
  const rows = profiles
    .filter((profile) => profile.enabled !== false || profile.id === currentId)
    .map((profile) => {
      let name = profile.name + (profile.enabled === false ? ' · ' + t('Disabled') : '');
      if (
        purpose === 'diagnose' &&
        !mock &&
        profile.engine !== 'claude' &&
        profile.engine !== 'api'
      )
        name += ' · ' + t('Read-only diagnosis unavailable');
      return { id: profile.id, name };
    });
  if (currentId && !rows.some((row) => row.id === currentId))
    rows.push({ id: currentId, name: currentId });
  return rows;
}

function handoffSelectedProfile(s) {
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  return profiles.find((item) => item && item.id === s?.profileId) || null;
}

// API repair handoffs send approved candidate file text, so the user must
// choose candidate files before a preview can be generated.
function handoffApiFilesNeeded(profile, purpose) {
  return (
    typeof isApiProfile === 'function' &&
    isApiProfile(profile) &&
    purpose === 'repair' &&
    profile.allow_edits === true
  );
}

function selectHandoffRecipient(profileId) {
  const s = handoffState;
  if (!s || s.busy || s.loading || !profileId || s.profileId === profileId) return;
  s.profileId = profileId;
  s.confirmed = false;
  s.fullSuiteConfirmed = false;
  s.idemKey = '';
  startHandoffForTarget(s);
}

function startHandoffForTarget(s) {
  const selected = handoffSelectedProfile(s);
  if (handoffApiFilesNeeded(selected, s.purpose)) {
    if (!s.candidateFiles && !s.changesLoading) {
      loadHandoffCandidateFiles(s);
      return;
    }
    if (!s.apiPaths.length && Array.isArray(s.candidateFiles)) {
      s.apiPaths = s.candidateFiles.filter((file) => !file.test).map((file) => file.path);
    }
  }
  loadHandoffPreview();
}

async function loadHandoffCandidateFiles(s) {
  if (!s || s.changesLoading) return;
  const ticket = ++s.changeTicket;
  s.changesLoading = true;
  s.changesError = '';
  s.loading = true;
  s.error = '';
  s.data = null;
  s.confirmed = false;
  s.fullSuiteConfirmed = false;
  s.idemKey = '';
  if (handoffState === s) renderHandoffDialog();
  try {
    const data = await api('sessions/' + encodeURIComponent(s.run.id) + '/changes');
    if (handoffState !== s || ticket !== s.changeTicket) return;
    s.candidateFiles = (Array.isArray(data?.files) ? data.files : [])
      .filter((file) => file && typeof file.path === 'string')
      .map((file) => ({
        path: file.path,
        status: typeof file.status === 'string' ? file.status : '',
        test: file.test === true,
      }));
    s.changesLoading = false;
    const ready = s.candidateFiles.filter((file) => !file.test).map((file) => file.path);
    s.apiPaths = s.apiPaths.filter((path) => ready.includes(path));
    if (!s.apiPaths.length) s.apiPaths = ready.slice();
    s.loading = false;
    loadHandoffPreview();
  } catch (error) {
    if (handoffState !== s || ticket !== s.changeTicket) return;
    s.changesLoading = false;
    s.loading = false;
    s.changesError = error.message || t('Could not load candidate files.');
    s.error = s.changesError;
    renderHandoffDialog();
  }
}

function renderHandoffApiFiles(parent, s, selectedProfile) {
  if (!handoffApiFilesNeeded(selectedProfile, s.purpose)) return;
  const box = node('section', '', 'handoffApiFiles', parent);
  node('h4', t('Approved repair files'), '', box);
  node(
    'div',
    t(
      'Choose the candidate files the API agent may edit. Only approved file text is sent. Test files cannot be approved.',
    ),
    'meta handoffApiFilesNote',
    box,
  );
  if (s.changesLoading) {
    node('div', t('Loading candidate files…'), 'meta', box);
    return;
  }
  if (s.changesError) {
    const errorBox = node('div', '', 'error handoffError', box);
    errorBox.setAttribute('role', 'alert');
    node('span', s.changesError, '', errorBox);
    action(
      errorBox,
      'Retry',
      () => {
        if (s.busy) return;
        loadHandoffCandidateFiles(s);
      },
      'subtle',
    );
    return;
  }
  const files = Array.isArray(s.candidateFiles) ? s.candidateFiles : [];
  if (!files.length) {
    node('div', t('No candidate files are available for this repair.'), 'meta', box);
    return;
  }
  const selected = new Set(s.apiPaths);
  const list = node('div', '', 'handoffApiFileList', box);
  list.setAttribute('role', 'group');
  list.setAttribute('aria-label', t('Approved repair files'));
  let selectable = 0;
  for (const file of files) {
    const row = node('label', '', 'handoffApiFileRow' + (file.test ? ' testFile' : ''), list);
    const check = node('input', '', '', row);
    check.type = 'checkbox';
    check.checked = !file.test && selected.has(file.path);
    check.disabled = file.test || s.busy || s.loading || s.changesLoading;
    if (!file.test) selectable += 1;
    check.onchange = () => {
      const set = new Set(s.apiPaths);
      if (check.checked) set.add(file.path);
      else set.delete(file.path);
      s.apiPaths = [...set];
      s.confirmed = false;
      s.fullSuiteConfirmed = false;
      s.idemKey = '';
      loadHandoffPreview();
    };
    node('span', file.path, 'handoffApiFilePath', row);
    if (file.test) node('span', t('Test file'), 'testMark', row);
  }
  if (!selectable)
    node('div', t('No candidate source files are available to approve.'), 'meta', box);
  node(
    'div',
    format('{n} approved file(s)', { n: s.apiPaths.length }),
    'meta handoffApiFileCount',
    box,
  );
}

function renderHandoffDestination(parent, s, selectedProfile, preview) {
  if (!selectedProfile) return;
  const api = typeof isApiProfile === 'function' && isApiProfile(selectedProfile);
  if (!api && !preview?.endpoint) return;
  const dest = api
    ? apiDestination(selectedProfile, typeof apiConnections !== 'undefined' ? apiConnections : [])
    : null;
  const endpoint = preview?.endpoint || dest?.endpoint || '';
  const model = preview?.model || selectedProfile.model || '';
  const protocol = preview?.protocol || dest?.protocol || '';
  const revision =
    preview?.connection_revision !== null && preview?.connection_revision !== undefined
      ? preview.connection_revision
      : dest?.revision;
  const box = node('section', '', 'handoffDestination', parent);
  node('h4', t('Outbound request'), '', box);
  const rows = [
    ['Target address', endpoint || '—'],
    ['Model', model || '—'],
    ['Protocol', protocol ? t(apiProtocolLabel(protocol)) : '—'],
    ['Connection revision', revision !== null && revision !== undefined ? String(revision) : '—'],
    [
      'Permissions',
      handoffApiFilesNeeded(selectedProfile, s.purpose)
        ? t('Approved candidate files only')
        : s.purpose === 'diagnose'
          ? t('Read-only diagnosis')
          : t('Read-only'),
    ],
  ];
  for (const [caption, value] of rows) {
    const line = node('div', '', 'handoffDestinationRow', box);
    node('span', t(caption), 'meta', line);
    node('strong', value, '', line);
  }
}

function handoffFactsBlock(parent, s, preview) {
  const facts = node('div', '', 'handoffFacts', parent);
  const profiles = typeof catalog !== 'undefined' ? catalog.profiles || [] : [];
  const tools = typeof config !== 'undefined' ? config.tools || {} : {};
  const mock = handoffMockMode();
  const selectedProfile = profiles.find((p) => p && p.id === s.profileId) || null;
  const diagnoseUnsupported =
    s.purpose === 'diagnose' &&
    !mock &&
    !!selectedProfile &&
    selectedProfile.engine !== 'claude' &&
    selectedProfile.engine !== 'api';
  const claudeChoice =
    s.purpose === 'diagnose' && !mock ? handoffClaudeCandidate(profiles, tools, s.run) : null;
  const recField = node('label', '', 'handoffField', facts);
  node('span', t('Recipient'), '', recField);
  const recSelect = node('select', '', '', recField);
  recSelect.id = 'handoffRecipient';
  recSelect.disabled = s.busy || s.loading;
  options(recSelect, recipientOptions(s.profileId, s.purpose), s.profileId);
  recSelect.onchange = () => selectHandoffRecipient(recSelect.value);
  const recipientName = preview?.recipient || handoffProfileName(s.profileId);
  node(
    'span',
    format('If you confirm, Navo will call {name}.', { name: recipientName }),
    'meta',
    facts,
  );
  if (preview)
    node(
      'span',
      format('Prepared text: {n} bytes', {
        n: Number(preview.prompt_bytes).toLocaleString(document.documentElement.lang),
      }),
      'meta',
      facts,
    );
  if (diagnoseUnsupported) {
    const notice = node('div', '', 'handoffWarning handoffDiagnoseUnavailable', facts);
    node(
      'div',
      t(
        'Read-only diagnosis is unavailable for this agent in desktop mode. Choose a Claude Code or custom API agent.',
      ),
      '',
      notice,
    );
    if (claudeChoice) {
      const use = action(notice, '', () => selectHandoffRecipient(claudeChoice.id), 'subtle');
      use.textContent = format('Use {name} for diagnosis', { name: claudeChoice.name });
      use.disabled = s.busy || s.loading;
    }
  }
  return {
    recipientName,
    selectedProfile,
    diagnoseUnsupported,
    claudeChoice,
    blockedReadOnly:
      s.purpose === 'diagnose' &&
      !mock &&
      typeof preview?.blocked === 'string' &&
      preview.blocked.includes('Read-only diagnosis is unavailable'),
  };
}

function updateHandoffExpiry() {
  const s = handoffState;
  if (!s) return;
  if (!s.data) return;
  const preview = previewModel(s.data, Date.now());
  if (!preview) return;
  const expiry = el('handoffExpiry');
  if (expiry) {
    if (preview.blocked) {
      expiry.textContent = '';
      expiry.className = 'handoffExpiry';
    } else if (preview.expired) {
      expiry.textContent = t('Preview expired. Refresh to review current data before confirming.');
      expiry.className = 'handoffExpiry expired';
    } else {
      const seconds = Math.max(0, Math.ceil((preview.expires_at_ms - Date.now()) / 1000));
      expiry.textContent = format('Preview expires in {seconds} s', { seconds });
      expiry.className = 'handoffExpiry';
    }
  }
  const check = el('handoffConfirmCheck');
  const send = el('handoffSend');
  const can = preview.canConfirm && !s.busy && !s.loading;
  if (check) {
    check.disabled = !can;
    if (!can && check.checked && preview.expired) {
      check.checked = false;
      s.confirmed = false;
    }
  }
  const suiteCheck = el('handoffFullSuiteCheck');
  const needsFullSuite = handoffFullSuiteRequired(preview);
  if (suiteCheck) {
    suiteCheck.disabled = !can;
    if (!can && suiteCheck.checked && preview.expired) {
      suiteCheck.checked = false;
      s.fullSuiteConfirmed = false;
    }
  }
  if (send)
    send.disabled = !s.confirmed || !can || (needsFullSuite && !s.fullSuiteConfirmed);
}

function renderHandoffDialog() {
  const body = el('handoffBody');
  if (!body || !handoffState) return;
  const s = handoffState;
  el('handoffTitle').textContent = t('Handoff preview');
  const badge = el('handoffPurpose');
  if (badge) {
    badge.textContent = handoffPurposeText(s.purpose);
    badge.className = 'badge handoffBadge ' + s.purpose;
  }
  body.replaceChildren();
  const top = node('div', '', 'handoffTop', body);
  node('div', s.run?.task || '', 'reportTask', top);
  const meta = node('div', '', 'meta handoffMeta', top);
  node('span', s.run?.workspace || config?.workspace || '', '', meta);
  node('span', handoffPurposeText(s.purpose), '', meta);
  const selectedProfile = handoffSelectedProfile(s);
  const needsApiFiles = handoffApiFilesNeeded(selectedProfile, s.purpose);

  if (s.loading && !s.data) {
    node('p', t('Preparing handoff preview…'), 'meta', body);
    const actions = node('div', '', 'handoffActions', body);
    action(actions, 'Cancel', closeHandoffDialog, 'subtle');
    return;
  }
  if (s.error && !s.data) {
    const errorBox = node('div', s.error, 'error handoffError', body);
    errorBox.setAttribute('role', 'alert');
    handoffFactsBlock(body, s, null);
    if (needsApiFiles) {
      renderHandoffDestination(body, s, selectedProfile, null);
      renderHandoffApiFiles(body, s, selectedProfile);
    }
    const actions = node('div', '', 'handoffActions', body);
    action(
      actions,
      'Retry',
      () => {
        if (needsApiFiles && s.changesError) loadHandoffCandidateFiles(s);
        else loadHandoffPreview();
      },
      'primary',
    );
    action(actions, 'Cancel', closeHandoffDialog, 'subtle');
    return;
  }
  const preview = previewModel(s.data, Date.now());
  if (!preview) {
    if (needsApiFiles) {
      handoffFactsBlock(body, s, null);
      renderHandoffDestination(body, s, selectedProfile, null);
      renderHandoffApiFiles(body, s, selectedProfile);
      const actions = node('div', '', 'handoffActions', body);
      action(actions, 'Cancel', closeHandoffDialog, 'subtle');
      const refresh = action(actions, 'Refresh preview', () => loadHandoffPreview(), 'subtle');
      refresh.disabled = s.busy || s.loading || !s.apiPaths.length;
      return;
    }
    handoffFactsBlock(body, s, null);
    node('div', t('The handoff preview could not be loaded.'), 'error handoffError', body);
    const actions = node('div', '', 'handoffActions', body);
    action(actions, 'Refresh preview', () => loadHandoffPreview(), 'primary');
    action(actions, 'Cancel', closeHandoffDialog, 'subtle');
    return;
  }
  if (s.error) {
    const errorBox = node('div', s.error, 'error handoffError', body);
    errorBox.setAttribute('role', 'alert');
  }

  const factsInfo = handoffFactsBlock(body, s, preview);
  const { recipientName, claudeChoice, diagnoseUnsupported, blockedReadOnly } = factsInfo;
  renderHandoffDestination(body, s, selectedProfile, preview);
  renderHandoffApiFiles(body, s, selectedProfile);

  if (preview.blocked) {
    const blocked = node('div', '', 'handoffBlocked', body);
    node('strong', t('Handoff blocked'), '', blocked);
    node('div', handoffBackendText(preview.blocked), '', blocked);
    if (
      blockedReadOnly &&
      claudeChoice &&
      !diagnoseUnsupported &&
      (!selectedProfile ||
        (selectedProfile.engine !== 'claude' && selectedProfile.engine !== 'api'))
    ) {
      const use = action(blocked, '', () => selectHandoffRecipient(claudeChoice.id), 'primary');
      use.textContent = format('Use {name} for diagnosis', { name: claudeChoice.name });
      use.disabled = s.busy || s.loading;
    }
    node('div', t('No model call is made while the preview is blocked.'), 'meta', blocked);
  }
  if (preview.warning) node('div', handoffBackendText(preview.warning), 'handoffWarning', body);
  const localRisk = handoffRiskWarning(preview, s.usage);
  if (localRisk && localRisk !== preview.warning) node('div', t(localRisk), 'handoffWarning', body);

  const promptBox = node('section', '', 'handoffPromptBox', body);
  const promptHead = node('div', '', 'grouphead', promptBox);
  node('h4', t('Text Navo will send'), '', promptHead);
  node(
    'span',
    format('{n} bytes', {
      n: Number(preview.prompt_bytes).toLocaleString(document.documentElement.lang),
    }),
    'badge handoffBytes',
    promptHead,
  );
  const pre = node('pre', preview.prompt, 'handoffPrompt', promptBox);
  pre.tabIndex = 0;
  pre.setAttribute('aria-label', t('Exact text to send'));
  node(
    'div',
    format(
      s.purpose === 'diagnose'
        ? 'This is the exact text sent to {name}. In diagnosis, the agent has no tools and no file access; it only receives this inline text. The project and candidate are never shared.'
        : 'This is the exact text sent to {name}. The agent continues in the same candidate with the preserved original tests and remaining budget.',
      { name: recipientName },
    ),
    'meta handoffAccessNote',
    promptBox,
  );
  if (handoffApiFilesNeeded(selectedProfile, s.purpose)) {
    node(
      'div',
      t(
        'Only the approved candidate files selected above are included with this repair. The API agent has no terminal access; its patch is validated before writing to the candidate.',
      ),
      'meta handoffAccessNote',
      promptBox,
    );
  }

  const budgetBox = node('section', '', 'handoffBudgetBox', body);
  node('h4', t('Remaining budget'), '', budgetBox);
  const used = previewBudgetUsed(preview.budget);
  if (used) node('div', format(used.key, used.values), 'meta handoffBudgetUsed', budgetBox);
  const entries = previewBudgetEntries(preview.budget);
  for (const entry of entries)
    node(
      'div',
      format(entry.key, entry.values),
      entry.key === 'Some usage was not reported on the previous run.' ? 'handoffBudgetWarn' : '',
      budgetBox,
    );
  node(
    'div',
    t('This call may still exceed the limit in a single turn.'),
    'meta handoffBudgetNote',
    budgetBox,
  );

  const refBox = node('section', '', 'handoffRefs', body);
  node('h4', t('Optional references'), '', refBox);
  if (!s.references.length) node('div', t('No optional references attached.'), 'meta', refBox);
  s.references.forEach((ref, index) => {
    const chip = node('div', '', 'handoffRefChip', refBox);
    node('span', ref.title || ref.id, '', chip);
    const remove = action(chip, '', () => {
      if (s.busy || s.loading) return;
      s.references = s.references.filter((_, i) => i !== index);
      s.confirmed = false;
      s.fullSuiteConfirmed = false;
      s.idemKey = '';
      loadHandoffPreview();
    });
    remove.innerHTML = icon('close', 13);
    remove.title = t('Remove reference');
    remove.setAttribute('aria-label', remove.title);
    remove.disabled = s.busy || s.loading;
  });

  if (preview.omissions.length) {
    const omitted = node('section', '', 'handoffOmissions', body);
    node('h4', t('Omitted from this preview'), '', omitted);
    const list = node('ul', '', '', omitted);
    for (const item of preview.omissions) node('li', handoffBackendText(item), '', list);
  }

  const expiry = node('div', '', 'handoffExpiry', body);
  expiry.id = 'handoffExpiry';
  expiry.setAttribute('role', 'status');

  const confirmBox = node('div', '', 'handoffConfirm', body);
  const checkLabel = node('label', '', 'handoffCheck', confirmBox);
  const check = node('input', '', '', checkLabel);
  check.type = 'checkbox';
  check.id = 'handoffConfirmCheck';
  check.checked = !!s.confirmed;
  check.disabled = !preview.canConfirm || s.busy || s.loading;
  check.onchange = () => {
    s.confirmed = check.checked;
    updateHandoffExpiry();
  };
  const confirm = handoffConfirmLabel({ recipient: recipientName });
  node('span', format(confirm.key, confirm.values), '', checkLabel);

  // Legacy broad repair handoffs need a separate, explicit full-suite consent
  // before the backend accepts confirmation. Diagnosis and blocked previews
  // never render or send this consent.
  if (handoffFullSuiteRequired(preview)) {
    const suiteLabel = node('label', '', 'handoffCheck handoffFullSuiteCheck', confirmBox);
    const suiteCheck = node('input', '', '', suiteLabel);
    suiteCheck.type = 'checkbox';
    suiteCheck.id = 'handoffFullSuiteCheck';
    suiteCheck.checked = !!s.fullSuiteConfirmed;
    suiteCheck.disabled = !preview.canConfirm || s.busy || s.loading;
    suiteCheck.onchange = () => {
      s.fullSuiteConfirmed = suiteCheck.checked;
      updateHandoffExpiry();
    };
    node(
      'span',
      t(
        'Confirm that this repair handoff will run the full test suite, including the preserved original tests.'
      ),
      '',
      suiteLabel,
    );
  }

  const actions = node('div', '', 'handoffActions', body);
  const cancel = action(actions, 'Cancel', closeHandoffDialog, 'subtle');
  cancel.disabled = s.busy;
  const refresh = action(
    actions,
    'Refresh preview',
    () => {
      if (s.busy || s.loading) return;
      refreshHandoffUsage(s);
      loadHandoffPreview();
    },
    'subtle',
  );
  refresh.id = 'handoffRefresh';
  refresh.disabled = s.busy || s.loading;
  const send = action(actions, '', () => submitHandoff(), 'primary handoffSend');
  send.id = 'handoffSend';
  send.textContent = s.busy ? t('Sending…') : format('Send to {name}', { name: recipientName });
  send.disabled =
    !s.confirmed ||
    !preview.canConfirm ||
    s.busy ||
    s.loading ||
    (handoffFullSuiteRequired(preview) && !s.fullSuiteConfirmed);
  if (preview.blocked) send.title = handoffBackendText(preview.blocked);
  else if (preview.expired) send.title = t('Preview expired. Refresh before confirming.');
  updateHandoffExpiry();
}

function refreshHandoffUsage(s) {
  api('sessions/' + encodeURIComponent(s.run.id) + '/usage')
    .then((data) => {
      if (handoffState !== s || !data) return;
      s.usage = typeof usageModel === 'function' ? usageModel(data) : null;
      if (s.data && !s.loading && !s.busy) renderHandoffDialog();
    })
    .catch(() => {});
}

async function loadHandoffPreview() {
  const s = handoffState;
  if (!s || s.busy) return;
  const selected = handoffSelectedProfile(s);
  const needsApiFiles = handoffApiFilesNeeded(selected, s.purpose);
  const ticket = ++handoffRequestTicket;
  s.loading = true;
  s.error = '';
  s.data = null;
  s.confirmed = false;
  s.fullSuiteConfirmed = false;
  s.idemKey = '';
  if (needsApiFiles && !s.apiPaths.length) {
    s.loading = false;
    renderHandoffDialog();
    return;
  }
  renderHandoffDialog();
  try {
    const body =
      typeof handoffPreviewBody === 'function'
        ? handoffPreviewBody({
            runId: s.run.id,
            purpose: s.purpose,
            profileId: s.profileId,
            references: s.references,
            apiPaths: needsApiFiles ? s.apiPaths : [],
          })
        : {
            purpose: s.purpose,
            references: s.references.map((ref) => ({
              id: ref.id,
              part: Number.isFinite(Number(ref.part)) ? Number(ref.part) : 0,
            })),
            ...(s.profileId ? { profile_id: s.profileId } : {}),
          };
    const data = await api('sessions/' + encodeURIComponent(s.run.id) + '/handoff-preview', body);
    if (handoffState !== s || ticket !== handoffRequestTicket) return;
    s.data = data && typeof data === 'object' ? data : null;
    s.loading = false;
    s.error = '';
    if (!s.profileId && s.data?.profile_id) s.profileId = s.data.profile_id;
    renderHandoffDialog();
  } catch (error) {
    if (handoffState !== s || ticket !== handoffRequestTicket) return;
    s.loading = false;
    s.data = null;
    s.error = error.message || String(error);
    renderHandoffDialog();
  }
}

function closeHandoffDialog() {
  if (handoffState?.timer) clearInterval(handoffState.timer);
  handoffState = null;
  handoffRequestTicket += 1;
  const dialog = el('handoffDialog');
  if (dialog?.open) dialog.close();
}

function handoffIdempotencyKey() {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function')
    return crypto.randomUUID();
  return 'k-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2);
}

function openHandoffPreview(run, purpose = 'diagnose', profileId = null) {
  if (!run?.id) return;
  if (typeof busy !== 'undefined' && busy) return;
  if (typeof active === 'function' && active(run)) {
    warn(t('Wait for the current run to finish before handing off.'));
    return;
  }
  const dialog = el('handoffDialog');
  if (!dialog) return;
  if (handoffState?.timer) clearInterval(handoffState.timer);
  handoffRequestTicket += 1;
  const references = Array.isArray(run.references)
    ? run.references
        .filter((ref) => ref && typeof ref.id === 'string')
        .map((ref) => ({
          id: ref.id,
          part: Number.isFinite(Number(ref.part)) ? Number(ref.part) : 0,
          title: typeof ref.title === 'string' ? ref.title : ref.id,
        }))
    : [];
  let target = profileId;
  if (!target) {
    if (purpose === 'repair' && typeof returnTargetFor === 'function')
      target = returnTargetFor(run)?.id || '';
    else if (typeof diagnoseTargetFor === 'function') target = diagnoseTargetFor(run)?.id || '';
  }
  if (!target) {
    warn(t('No available agent for this handoff. Choose a team in project settings.'));
    return;
  }
  const s = {
    run,
    purpose: purpose === 'repair' ? 'repair' : 'diagnose',
    profileId: target,
    references,
    data: null,
    loading: true,
    busy: false,
    error: '',
    confirmed: false,
    fullSuiteConfirmed: false,
    idemKey: '',
    usage: null,
    timer: null,
    candidateFiles: null,
    changesLoading: false,
    changesError: '',
    changeTicket: 0,
    apiPaths: [],
  };
  handoffState = s;
  if (!dialog.open) dialog.showModal();
  s.timer = setInterval(updateHandoffExpiry, 1000);
  renderHandoffDialog();
  refreshHandoffUsage(s);
  startHandoffForTarget(s);
}

async function submitHandoff() {
  const s = handoffState;
  if (!s || s.busy || s.loading || !s.data) return;
  const preview = previewModel(s.data, Date.now());
  if (!s.confirmed || !preview?.canConfirm) {
    if (preview?.expired) warn(t('Preview expired. Refresh before confirming.'));
    return;
  }
  const needsFullSuite = handoffFullSuiteRequired(preview);
  const fullSuiteConfirmed =
    needsFullSuite && preview.purpose === 'repair' && !preview.blocked && s.fullSuiteConfirmed === true;
  if (needsFullSuite && !fullSuiteConfirmed) {
    warn(
      t(
        'Confirm that this repair handoff will run the full test suite, including the preserved original tests.'
      ),
    );
    return;
  }
  if (!s.idemKey) s.idemKey = handoffIdempotencyKey();
  s.busy = true;
  renderHandoffDialog();
  try {
    const record = await api(
      'sessions/' + encodeURIComponent(s.run.id) + '/handoffs',
      handoffPayload(preview.preview_id, s.idemKey, fullSuiteConfirmed),
    );
    if (handoffState !== s) return;
    closeHandoffDialog();
    warn(t('Handoff started'));
    if (!record?.id) {
      try {
        indexSessions(await api('sessions'));
      } catch (error) {
        // Keep the current view; the next poll refreshes the list.
      }
      return;
    }
    try {
      indexSessions(await api('sessions'));
    } catch (error) {
      // Fall back to adding the returned record to the current index.
    }
    if (!threadIndex.byTurn.has(record.id)) indexSessions([record, ...allSessions]);
    await openSession(record.id, { record });
  } catch (error) {
    if (handoffState !== s) return;
    s.busy = false;
    const status = Number(error.status);
    if (status >= 400 && status < 500 && ![401, 403, 429].includes(status)) {
      warn(t('The candidate or session changed. Review the refreshed preview before confirming.'));
      await loadHandoffPreview();
      return;
    }
    s.error = error.message || String(error);
    renderHandoffDialog();
  }
}

if (typeof document !== 'undefined') {
  const close = el('handoffClose');
  if (close) close.onclick = () => closeHandoffDialog();
  const dialog = el('handoffDialog');
  if (dialog)
    dialog.addEventListener('close', () => {
      if (handoffState?.timer) clearInterval(handoffState.timer);
      handoffState = null;
      handoffRequestTicket += 1;
    });
}

if (typeof module !== 'undefined')
  module.exports = {
    utf8Bytes,
    handoffCanDiagnose,
    handoffClaudeCandidate,
    backendTextSegments,
    handoffBackendText,
    previewBudgetModel,
    previewBudgetEntries,
    previewBudgetUsed,
    handoffRiskWarning,
    previewModel,
    handoffFullSuiteRequired,
    handoffPayload,
    handoffConfirmLabel,
  };
