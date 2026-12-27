// Changing folders or closing the drawer invalidates outstanding previews.
let fileEpoch = 0;
async function showFiles() {
  const ticket = ++fileEpoch;
  if (el('drawer').hidden) return;
  const tree = el('tree'),
    base = 'sessions/' + (selected || 'current');
  tree.replaceChildren();
  if (!folders.includes(config.workspace)) {
    node('div', t('Re-add this project first'), 'empty', tree);
    return;
  }
  try {
    const folder = encodeURIComponent(config.workspace);
    const files = await api(base + '/files?project=' + folder);
    if (ticket !== fileEpoch) return;
    if (!files.length) node('div', t('No files yet'), 'empty', tree);
    for (const f of files) {
      const btn = node('button', '', '', tree);
      btn.innerHTML = icon('file');
      node('span', f.path, '', btn);
      btn.title = f.path;
      node('small', f.size < 1024 ? f.size + ' B' : (f.size / 1024).toFixed(1) + ' KB', '', btn);
      btn.onclick = async () => {
        try {
          const data = await api(
            base + '/file?project=' + folder + '&path=' + encodeURIComponent(f.path),
          );
          if (ticket !== fileEpoch) return;
          el('filename').textContent = f.path + (data.truncated ? t(' (truncated)') : '');
          el('source').textContent = data.content;
          $('dialog').showModal();
          el('source').scrollTop = 0;
        } catch (e) {
          if (ticket === fileEpoch) warn(e);
        }
      };
    }
  } catch (e) {
    if (ticket === fileEpoch) warn(e);
  }
}
el('dismiss').onclick = () => $('dialog').close();
el('files').onclick = () => {
  el('drawer').hidden = !el('drawer').hidden;
  showFiles();
};
el('close').onclick = () => {
  el('drawer').hidden = true;
  fileEpoch++;
};
el('refresh').onclick = showFiles;
el('menu').onclick = el('shade').onclick = () => document.body.classList.toggle('fold');
