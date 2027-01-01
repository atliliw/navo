// Keep one global history for navigation. Dashboard and workspaces use the active project.
Object.assign(icons, {
  dots: 'M5 12h.2m6.8 0h.2m6.8 0h.2',
  pin: 'M14 3l7 7-3 1-4 4v4l-9-9h4l4-4zM10 14l-7 7',
  archive: 'M3 4h18v5H3zM5 9v11h14V9M10 13h4',
  openFolder: 'M3 18V5h7l3 3h7v3M3 19l3-8h16l-3 8z',
  addFolder: 'M2 18V5h8l3 3h9v5M2 18h10m6-5v9m-4-4h8',
  right: 'M9 6l6 6-6 6',
});
let folders = [],
  allSessions = [],
  picking = false;
const moreRows = new Set();
function savedSet(name) {
  try {
    return new Set(JSON.parse(localStorage.getItem('hub.' + name) || '[]'));
  } catch {
    return new Set();
  }
}
const collapsed = savedSet('folded'),
  pinned = savedSet('pins'),
  archived = savedSet('archives'),
  closed = savedSet('groups');
function change(set, key, name) {
  if (set.has(key)) set.delete(key);
  else set.add(key);
  localStorage.setItem('hub.' + name, JSON.stringify([...set]));
  refreshTree();
}
function refreshTree() {
  lastList = '';
  sidebar();
}
function filterProject() {
  list = allSessions.filter((r) => r.workspace === config.workspace);
}
// The task board counts individual runs. Navigation and drafts belong to a chat.
let threadIndex = buildThreadIndex([]);
function indexSessions(rows) {
  threadIndex = buildThreadIndex(rows);
  allSessions = rows;
  filterProject();
}
function conversation(id) {
  return threadIndex.byTurn.get(id) || [];
}
function draftKey() {
  return conversation(selected)[0]?.id || selected || 'draft:' + config.workspace;
}
function shortName(path) {
  const parts = path.split(/[\\/]/).filter(Boolean),
    last = parts.at(-1) || path;
  for (let depth = 1; depth < parts.length; depth++) {
    const suffix = parts.slice(-depth).join('/');
    if (
      !folders.some(
        (p) => p !== path && p.split(/[\\/]/).filter(Boolean).slice(-depth).join('/') === suffix,
      )
    )
      return suffix;
  }
  return parts.join('/') || last;
}
function activateProject(path) {
  config.workspace = path;
  if (folders.includes(path)) localStorage.setItem('hub.folder.' + folders[0], path);
  filterProject();
  const picker = el('project');
  options(
    picker,
    [...new Set([...folders, path])].map((id) => ({
      id,
      name: shortName(id) + (folders.includes(id) ? '' : t(' (removed)')),
    })),
    path,
  );
  picker.title = el('path').title = el('path').textContent = path;
  el('query').placeholder = t('Search projects and chats');
  if (typeof ensureProjectPolicy === 'function') ensureProjectPolicy(path);
}
function expandFolder(path) {
  closed.delete('projects');
  collapsed.delete(path);
  localStorage.setItem('hub.folded', JSON.stringify([...collapsed]));
  localStorage.setItem('hub.groups', JSON.stringify([...closed]));
}
async function chooseProject(path, start = false) {
  if (!config || busy) {
    if (config) el('project').value = config.workspace;
    return;
  }
  expandFolder(path);
  el('query').value = '';
  if (start || page === 'chat') {
    await openSession('', { folder: path });
  } else {
    ++epoch;
    saveDraft();
    activateProject(path);
    restoreDraft();
    filterId = '';
    paint(true);
    refreshTree();
    showFiles();
    if (innerWidth <= 800) document.body.classList.remove('fold');
  }
  refreshTree();
}
el('project').onchange = (e) => chooseProject(e.target.value);
async function addFolder(destination = 'chat') {
  if (!config || busy || picking) return;
  picking = true;
  refreshTree();
  try {
    const path = await api('projects/pick', {
      project: config.workspace,
      locale: document.documentElement.lang,
    });
    if (!path) return;
    folders = await api('projects');
    await chooseProject(path, destination !== 'delivery');
    if (destination === 'delivery' && config.workspace === path) el('tab-delivery').click();
  } catch (e) {
    warn(e);
  } finally {
    picking = false;
    refreshTree();
  }
}
async function forgetFolder(path) {
  if (
    busy ||
    !confirm(
      t('Remove this project from the sidebar? Files and history will be kept.') + '\n' + path,
    )
  )
    return;
  try {
    await api('projects/remove', { project: path });
    folders = await api('projects');
    if (config.workspace === path) await chooseProject(folders[0]);
    else activateProject(config.workspace);
    refreshTree();
  } catch (e) {
    warn(e);
  }
}
function smallButton(parent, ico, title, fn, cls = '') {
  const b = action(parent, '', fn, 'sideIcon ' + cls);
  b.title = t(title);
  b.setAttribute('aria-label', b.title);
  b.innerHTML = icon(ico, 15);
  return b;
}
function section(parent, key, text, query) {
  const line = node('div', '', 'treeHead', parent);
  const show = !!query || !closed.has(key);
  const toggle = action(line, text, () => change(closed, key, 'groups'), 'treeToggle');
  toggle.insertAdjacentHTML('beforeend', icon(show ? 'down' : 'right', 14));
  toggle.setAttribute('aria-expanded', String(show));
  if (key === 'projects') {
    const add = smallButton(line, 'addFolder', 'Add project folder', addFolder);
    add.id = 'addFolder';
    add.disabled = picking || !config;
  }
  return show;
}
function chatRow(parent, r, nested) {
  const pinnedNow = pinned.has(r.root),
    hidden = archived.has(r.root),
    isSelected = r.root === draftKey();
  const wrap = node(
    'div',
    '',
    'chatRow' + (nested ? ' nested' : '') + (isSelected ? ' selected' : ''),
    parent,
  );
  const btn = action(wrap, '', () => openSession(r.id), 'chatTitle');
  if (isSelected) btn.setAttribute('aria-current', 'page');
  if (active(r) || r.status === 'failed') node('i', '', r.status, btn);
  node('span', r.task, '', btn);
  btn.title =
    shortName(r.workspace) + ' · ' + runLabel(r) + '\n' + r.workspace + '\n' + r.originalTask;
  const tools = node('div', '', 'treeTools', wrap);
  if (!hidden)
    smallButton(
      tools,
      'pin',
      pinnedNow ? 'Unpin' : 'Pin',
      () => change(pinned, r.root, 'pins'),
      pinnedNow ? 'pinned' : '',
    );
  if (!active(r))
    smallButton(tools, hidden ? 'refresh' : 'archive', hidden ? 'Restore' : 'Archive', () =>
      change(archived, r.root, 'archives'),
    );
}
function renderRows(parent, rows, key, q, nested = false) {
  const open = q || moreRows.has(key);
  for (const row of rows.slice(0, open ? rows.length : 5)) chatRow(parent, row, nested);
  if (!q && rows.length > 5)
    action(
      parent,
      open ? 'Show less' : 'Show more',
      () => {
        if (open) moreRows.delete(key);
        else moreRows.add(key);
        refreshTree();
      },
      'showMore' + (nested ? ' nested' : ''),
    );
}
function sidebar() {
  const q = el('query').value.trim().toLowerCase();
  const key = JSON.stringify([
    q,
    en,
    selected,
    config?.workspace,
    folders,
    allSessions.map((r) => [r.id, r.parent_id, r.status, r.phase]),
  ]);
  if (key === lastList) return;
  lastList = key;
  const nav = el('sessions'),
    offset = nav.scrollTop;
  nav.replaceChildren();
  const { projects, recent, hidden } = sidebarGroups(
    threadIndex.threads,
    folders,
    q,
    pinned,
    archived,
  );
  if (section(nav, 'projects', picking ? 'Selecting folder…' : 'Projects', q)) {
    for (const [path, rows] of projects) {
      if (q && !rows.length && !path.toLowerCase().includes(q)) continue;
      const open = !!q || !collapsed.has(path);
      const header = node(
        'div',
        '',
        'folderRow' + (path === config?.workspace ? ' current' : ''),
        nav,
      );
      const expand = smallButton(
        header,
        open ? 'down' : 'right',
        open ? 'Collapse' : 'Expand',
        () => change(collapsed, path, 'folded'),
        'caret',
      );
      expand.setAttribute('aria-expanded', String(open));
      const name = action(
        header,
        '',
        () => (path === config.workspace ? change(collapsed, path, 'folded') : chooseProject(path)),
        'folderName',
      );
      name.innerHTML = icon(open ? 'openFolder' : 'folder', 16);
      node('span', shortName(path), '', name);
      name.title = path;
      const tools = node('div', '', 'treeTools', header);
      smallButton(tools, 'plus', 'New task here', () => chooseProject(path, true));
      smallButton(
        tools,
        'test',
        'Verify local changes',
        async () => {
          if (!config || busy) return;
          if (config.workspace !== path) await chooseProject(path);
          if (!config || config.workspace !== path) return;
          const tab = el('tab-delivery');
          if (tab) tab.click();
          if (
            typeof globalThis !== 'undefined' &&
            globalThis.LocalChecks &&
            typeof globalThis.LocalChecks.requestPreview === 'function'
          )
            globalThis.LocalChecks.requestPreview();
        },
        'localChecksShortcut',
      );
      if (path !== folders[0])
        smallButton(tools, 'close', 'Remove project', () => forgetFolder(path));
      if (open) {
        renderRows(nav, rows, path, q, true);
        if (!rows.length && !q)
          action(nav, '+ New task', () => chooseProject(path, true), 'showMore nested');
      }
    }
  }
  if (recent.length && section(nav, 'recent', 'Recents', q)) renderRows(nav, recent, 'recent', q);
  if (q && !recent.length && !hidden.length && ![...projects.values()].some((rows) => rows.length))
    node('div', t('No matching conversations'), 'noRows', nav);
  if (hidden.length && section(nav, 'archive', 'Archived', q))
    renderRows(nav, hidden, 'archive', q);
  nav.scrollTop = offset;
}
