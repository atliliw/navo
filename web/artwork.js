// Static new-task heading: keep the muted project name in sync with the
// active workspace path that activateProject() writes to #path.
function artwork() {
  const hero = el('hero'),
    project = el('heroProject'),
    path = el('path');
  if (!hero || !project || !path) return;
  const syncProject = () => {
    const currentPath = path.textContent || '';
    // shortName resolves the real folder path the same way as the picker.
    const name =
      currentPath && typeof shortName === 'function' ? shortName(currentPath) : currentPath;
    // Write only when a value changes; the observer watches #path, not the hero.
    if (project.textContent !== name) project.textContent = name;
    if (project.title !== currentPath) project.title = currentPath;
    if (project.hidden !== !name) project.hidden = !name;
  };
  syncProject();
  // Observe #path only; updating the hero span cannot retrigger this observer.
  if (typeof MutationObserver === 'function')
    new MutationObserver(syncProject).observe(path, {
      childList: true,
      characterData: true,
      subtree: true,
    });
}
