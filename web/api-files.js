// Approved project files for verified API sessions. The user chooses files,
// previews the exact payload through /api/api-files, and the server pins each
// file hash when the session is submitted. Changing the selection requires a
// fresh preview so stale content can never be sent silently.
let apiFilesState = {
  workspace: '',
  paths: [],
  previews: [],
  previewKey: '',
  loadingFiles: false,
  filesLoaded: false,
  files: [],
  filesError: '',
  previewLoading: false,
  error: '',
  notice: '',
  filesTicket: 0,
  previewTicket: 0,
  scrollTop: 0,
};

function apiByteLength(text) {
  const value = typeof text === 'string' ? text : '';
  if (typeof TextEncoder !== 'undefined') return new TextEncoder().encode(value).length;
  if (typeof Buffer !== 'undefined') return Buffer.byteLength(value, 'utf8');
  return unescape(encodeURIComponent(value)).length;
}

// The backend rejects credential-style paths when approving files. Mirror that
// check here so the selector never offers a file the server refuses.
const API_FILES_CREDENTIAL_NAMES = new Set([
  '.npmrc',
  '.netrc',
  '.pypirc',
  '.git-credentials',
  'credentials',
  'credentials.json',
]);
const API_FILES_SSH_KEY_NAMES = new Set(['id_rsa', 'id_dsa', 'id_ecdsa', 'id_ed25519']);
const API_FILES_CREDENTIAL_EXTENSIONS = new Set(['pem', 'key', 'p12', 'pfx', 'jks', 'keystore']);
const API_FILES_CREDENTIAL_DIRS = new Set(['.ssh', '.aws', '.gnupg']);

function apiFilesCredentialPath(path) {
  if (typeof path !== 'string' || !path) return false;
  const parts = path.split('/').filter(Boolean);
  if (!parts.length) return false;
  const name = parts[parts.length - 1].toLowerCase();
  if (API_FILES_CREDENTIAL_NAMES.has(name) || API_FILES_SSH_KEY_NAMES.has(name)) return true;
  if (name === '.env' || name.startsWith('.env.')) return true;
  const dot = name.lastIndexOf('.');
  if (dot >= 0 && API_FILES_CREDENTIAL_EXTENSIONS.has(name.slice(dot + 1))) return true;
  return parts.some((part) => API_FILES_CREDENTIAL_DIRS.has(part));
}

function apiFilesCurrentProfile() {
  if (typeof config === 'undefined' || !config) return null;
  if (typeof lead === 'undefined' || !lead) return null;
  return typeof profile === 'function' ? profile(lead.value) : null;
}

// Parallel coding shares approved files across CLI and API participants, so
// the selector is active even when the lead is a local CLI agent.
function apiFilesParallelCodingActive() {
  return typeof isParallelCodingActive === 'function' && isParallelCodingActive();
}

function apiFilesActive() {
  if (typeof config === 'undefined' || !config) return false;
  if (typeof el !== 'function') return false;
  if (apiFilesParallelCodingActive()) return true;
  const suite = el('suite')?.value || '';
  return !!suite && isApiProfile(apiFilesCurrentProfile());
}

function apiFilesIssueCode() {
  if (!apiFilesActive()) return '';
  if (apiFilesParallelCodingActive()) {
    const paths = Array.isArray(apiFilesState.paths) ? apiFilesState.paths : [];
    if (!paths.length) return 'api_files_none';
    const previews = Array.isArray(apiFilesState.previews) ? apiFilesState.previews : [];
    if (
      !previews.length ||
      apiFilesState.previewKey !== apiFilesKey(apiFilesState.workspace, paths)
    )
      return 'api_files_preview';
    return '';
  }
  return apiFilesIssue(apiFilesCurrentProfile(), apiFilesState);
}

function apiFilesIssueText() {
  const code = apiFilesIssueCode();
  return code ? t(apiFilesIssueMessage(code)) : '';
}

function apiFilesDraft() {
  return {
    workspace: apiFilesState.workspace,
    paths: apiFilesState.paths.slice(),
    previews: apiFilesState.previews.map((file) => ({ ...file })),
    previewKey: apiFilesState.previewKey,
  };
}

function resetApiFiles(
  workspace = typeof config !== 'undefined' && config ? config.workspace : '',
) {
  apiFilesState = {
    ...apiFilesState,
    workspace,
    paths: [],
    previews: [],
    previewKey: '',
    loadingFiles: false,
    filesLoaded: false,
    files: [],
    filesError: '',
    previewLoading: false,
    error: '',
    notice: '',
    filesTicket: apiFilesState.filesTicket + 1,
    previewTicket: apiFilesState.previewTicket + 1,
    scrollTop: 0,
  };
}

function restoreApiFiles(draft) {
  const workspace = typeof config !== 'undefined' && config ? config.workspace : '';
  const paths =
    draft && draft.workspace === workspace && Array.isArray(draft.paths)
      ? draft.paths.filter(
          (path) => typeof path === 'string' && path && !apiFilesCredentialPath(path),
        )
      : [];
  const previews =
    paths.length && Array.isArray(draft?.previews)
      ? draft.previews
          .filter(
            (file) =>
              file &&
              typeof file.path === 'string' &&
              typeof file.sha256 === 'string' &&
              typeof file.content === 'string',
          )
          .map((file) => ({ ...file }))
      : [];
  const unique = [...new Set(paths)];
  const expectedKey = apiFilesKey(workspace, unique);
  const previewKey = previews.length && draft?.previewKey === expectedKey ? expectedKey : '';
  apiFilesState = {
    ...apiFilesState,
    workspace,
    paths: unique,
    previews: previewKey ? previews : [],
    previewKey,
    error: '',
    notice: '',
    scrollTop: 0,
  };
}

function invalidateApiPreview(noticeKey = '') {
  apiFilesState.previews = [];
  apiFilesState.previewKey = '';
  apiFilesState.error = '';
  apiFilesState.notice = noticeKey;
  apiFilesState.previewTicket += 1;
  apiFilesState.previewLoading = false;
}

function apiFilesPayloadCurrent() {
  if (apiFilesParallelCodingActive()) {
    const paths = Array.isArray(apiFilesState.paths) ? apiFilesState.paths : [];
    const previews = Array.isArray(apiFilesState.previews) ? apiFilesState.previews : [];
    if (!paths.length || !previews.length) return [];
    if (apiFilesState.previewKey !== apiFilesKey(apiFilesState.workspace, paths)) return [];
    return apiFilesPayload(previews);
  }
  const current = apiFilesCurrentProfile();
  if (apiFilesIssue(current, apiFilesState)) return [];
  return apiFilesPayload(apiFilesState.previews);
}

function apiFilesSendConfirmation() {
  const previews = apiFilesState.previews;
  const bytes = previews.reduce((sum, file) => sum + apiByteLength(file.content), 0);
  if (apiFilesParallelCodingActive()) {
    return format(
      'Send this task and {n} approved file(s) ({bytes} bytes) to the parallel team? Workers edit approved files in separate isolated worktrees and the lead merges the results. Project files stay unchanged until verification passes and you apply the patch.',
      {
        n: previews.length,
        bytes: bytes.toLocaleString(document.documentElement.lang),
      },
    );
  }
  const current = apiFilesCurrentProfile();
  const dest = apiDestination(current, typeof apiConnections !== 'undefined' ? apiConnections : []);
  return format(
    'Send this task and {n} approved file(s) ({bytes} bytes) to {endpoint} using {model}? The agent can only propose candidate edits; project files stay unchanged until you apply them.',
    {
      n: previews.length,
      bytes: bytes.toLocaleString(document.documentElement.lang),
      endpoint: dest?.endpoint || t('Connection missing'),
      model: dest?.model || t('Model missing'),
    },
  );
}

function apiFilesChanged() {
  if (typeof renderPlan === 'function') renderPlan();
  else renderApiFilesPanel();
}

async function loadApiFilesList(force = false) {
  const workspace = apiFilesState.workspace;
  if (!workspace || apiFilesState.loadingFiles || (!force && apiFilesState.filesLoaded)) return;
  const ticket = ++apiFilesState.filesTicket;
  apiFilesState.loadingFiles = true;
  apiFilesState.filesError = '';
  apiFilesChanged();
  try {
    const rows = await api('sessions/current/files?project=' + encodeURIComponent(workspace));
    if (ticket !== apiFilesState.filesTicket || workspace !== apiFilesState.workspace) return;
    apiFilesState.files = (Array.isArray(rows) ? rows : []).filter(
      (row) => row && typeof row.path === 'string' && !apiFilesCredentialPath(row.path),
    );
    apiFilesState.filesLoaded = true;
    apiFilesState.loadingFiles = false;
    // Keep only paths that still exist after a refresh.
    const existing = new Set(apiFilesState.files.map((row) => row.path));
    const kept = apiFilesState.paths.filter((path) => existing.has(path));
    if (kept.length !== apiFilesState.paths.length) {
      apiFilesState.paths = kept;
      invalidateApiPreview();
    }
  } catch (error) {
    if (ticket !== apiFilesState.filesTicket || workspace !== apiFilesState.workspace) return;
    apiFilesState.loadingFiles = false;
    apiFilesState.filesError = error.message || t('Could not load project files.');
  }
  apiFilesChanged();
}

function toggleApiFilePath(path, selected) {
  const set = new Set(apiFilesState.paths);
  if (selected) set.add(path);
  else set.delete(path);
  apiFilesState.paths = [...set];
  invalidateApiPreview();
  apiFilesState.notice = '';
  apiFilesChanged();
}

async function previewApiFiles() {
  if (apiFilesState.previewLoading) return;
  const workspace = apiFilesState.workspace;
  const paths = apiFilesState.paths.slice();
  if (!paths.length) {
    apiFilesState.error = t(apiFilesIssueMessage('api_files_none'));
    apiFilesChanged();
    return;
  }
  const ticket = ++apiFilesState.previewTicket;
  apiFilesState.previewLoading = true;
  apiFilesState.error = '';
  apiFilesState.notice = '';
  apiFilesChanged();
  try {
    const data = await api('api-files', { project: workspace, paths });
    if (ticket !== apiFilesState.previewTicket || workspace !== apiFilesState.workspace) return;
    const files = (Array.isArray(data?.files) ? data.files : []).filter(
      (file) =>
        file &&
        typeof file.path === 'string' &&
        typeof file.sha256 === 'string' &&
        typeof file.content === 'string',
    );
    if (files.length !== paths.length)
      throw Error(t('The selected files changed. Preview the payload again.'));
    apiFilesState.previews = files;
    apiFilesState.previewKey = apiFilesKey(workspace, paths);
    apiFilesState.previewLoading = false;
  } catch (error) {
    if (ticket !== apiFilesState.previewTicket || workspace !== apiFilesState.workspace) return;
    apiFilesState.previews = [];
    apiFilesState.previewKey = '';
    apiFilesState.previewLoading = false;
    apiFilesState.error = error.message || t('Could not preview the selected files.');
  }
  apiFilesChanged();
}

function renderApiFilesPanel() {
  const box = typeof el === 'function' ? el('apiFiles') : null;
  if (!box) return;
  if (typeof config !== 'undefined' && config && apiFilesState.workspace !== config.workspace) {
    const workspace = config.workspace || '';
    apiFilesState = {
      ...apiFilesState,
      workspace,
      paths: [],
      previews: [],
      previewKey: '',
      filesLoaded: false,
      files: [],
      filesError: '',
      error: '',
      notice: '',
      filesTicket: apiFilesState.filesTicket + 1,
      previewTicket: apiFilesState.previewTicket + 1,
      scrollTop: 0,
    };
  }
  if (!apiFilesActive()) {
    box.hidden = true;
    box.replaceChildren();
    return;
  }
  box.hidden = false;
  const bodyProfile = apiFilesCurrentProfile();
  if (!config || (!bodyProfile && !apiFilesParallelCodingActive())) return;
  const coding = apiFilesParallelCodingActive();
  const listScroll = box.querySelector('.apiFileList')?.scrollTop;
  if (typeof listScroll === 'number') apiFilesState.scrollTop = listScroll;
  box.replaceChildren();
  const head = node('div', '', 'apiFilesHead', box);
  const title = node('div', '', '', head);
  let titleLabel = t('Files the API agent may edit');
  let noteLabel = t(
    'Only checked files are sent with the task. Keep secrets and protected test files unchecked. The API agent proposes candidate patches; project files stay unchanged until you apply them.',
  );
  if (coding) {
    titleLabel = t('Files the parallel team may edit');
    noteLabel = t(
      'Checked files are shared with every participant. Only these files may be changed in each isolated worktree; the lead merges changes before verification. Project files stay unchanged until you apply the patch.',
    );
  }
  node('strong', titleLabel, '', title);
  node('div', noteLabel, 'meta apiFilesNote', title);
  if (!coding && bodyProfile.allow_edits !== true) {
    const warning = node('div', '', 'apiFilesBlocked', box);
    warning.setAttribute('role', 'alert');
    node('strong', t('Read-only API agent'), '', warning);
    node('div', t(apiFilesIssueMessage('api_read_only_verified')), '', warning);
    return;
  }
  node(
    'span',
    format('{n} selected', { n: apiFilesState.paths.length }),
    'badge apiFileCount',
    head,
  );
  if (!apiFilesState.filesLoaded && !apiFilesState.loadingFiles) {
    loadApiFilesList();
  }
  if (apiFilesState.loadingFiles) {
    node('div', t('Loading project files…'), 'meta apiFilesStatus', box);
    return;
  }
  if (apiFilesState.filesError) {
    const errorRow = node('div', '', 'apiFilesError', box);
    errorRow.setAttribute('role', 'alert');
    node('span', apiFilesState.filesError, '', errorRow);
    action(errorRow, 'Retry', () => loadApiFilesList(true), 'subtle');
    return;
  }
  if (!apiFilesState.files.length) {
    node('div', t('No project files found.'), 'meta apiFilesStatus', box);
    return;
  }
  const selected = new Set(apiFilesState.paths);
  const list = node('div', '', 'apiFileList', box);
  list.setAttribute('role', 'group');
  list.setAttribute('aria-label', titleLabel);
  for (const file of apiFilesState.files) {
    if (apiFilesCredentialPath(file.path)) continue;
    const row = node('label', '', 'apiFileRow' + (selected.has(file.path) ? ' chosen' : ''), list);
    const check = node('input', '', '', row);
    check.type = 'checkbox';
    check.checked = selected.has(file.path);
    check.value = file.path;
    check.onchange = () => toggleApiFilePath(file.path, check.checked);
    const pathText = node('span', file.path, 'apiFilePath', row);
    pathText.title = file.path;
    const size = Number(file.size);
    node(
      'small',
      Number.isFinite(size) && size >= 0
        ? size < 1024
          ? size + ' B'
          : (size / 1024).toFixed(1) + ' KB'
        : '',
      'apiFileSize',
      row,
    );
  }
  requestAnimationFrame(() => {
    const currentList = box.querySelector('.apiFileList');
    if (currentList) currentList.scrollTop = apiFilesState.scrollTop;
  });

  const actions = node('div', '', 'apiFilesActions', box);
  const previewButton = action(
    actions,
    apiFilesState.previewLoading ? 'Preparing preview…' : 'Preview payload',
    () => previewApiFiles(),
    'subtle apiPreviewButton',
  );
  previewButton.disabled = apiFilesState.previewLoading || !apiFilesState.paths.length;
  if (!apiFilesState.paths.length) previewButton.title = t(API_FILES_TEXTS.api_files_none);
  node(
    'span',
    t('Preview shows the exact file text before anything is sent to the model.'),
    'meta apiPreviewNote',
    actions,
  );
  if (apiFilesState.notice) node('div', t(apiFilesState.notice), 'apiFilesNotice', box);
  if (apiFilesState.error) {
    const error = node('div', apiFilesState.error, 'apiFilesError', box);
    error.setAttribute('role', 'alert');
  }
  if (apiFilesState.previews.length) {
    const totalBytes = apiFilesState.previews.reduce(
      (sum, file) => sum + apiByteLength(file.content),
      0,
    );
    const section = node('section', '', 'apiFilesPreview', box);
    const previewHead = node('div', '', 'apiFilesPreviewHead', section);
    node(
      'strong',
      format('Approved files: {n} · {bytes} bytes', {
        n: apiFilesState.previews.length,
        bytes: totalBytes.toLocaleString(document.documentElement.lang),
      }),
      '',
      previewHead,
    );
    node(
      'span',
      t('File hashes are pinned when the task is sent. Changes require a new preview.'),
      'meta',
      previewHead,
    );
    for (const file of apiFilesState.previews) {
      const details = node('details', '', 'apiFilePreview', section);
      details.open = true;
      const summary = node('summary', '', '', details);
      node('span', file.path, 'apiFilePath', summary);
      const bytes = apiByteLength(file.content);
      node(
        'span',
        format('{bytes} bytes · SHA-256 {sha}', {
          bytes,
          sha: file.sha256.slice(0, 12),
        }),
        'meta apiFileHash',
        summary,
      );
      const pre = node('pre', '', 'apiFileContent', details);
      pre.textContent = file.content;
      pre.tabIndex = 0;
      pre.setAttribute('aria-label', format('Approved text for {path}', { path: file.path }));
    }
  }
}

if (typeof module !== 'undefined')
  module.exports = {
    apiByteLength,
    apiFilesCredentialPath,
    apiFilesDraft,
  };
