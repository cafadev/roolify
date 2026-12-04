// Light or dark: the rail's switch flips <html data-theme> and remembers it.
(() => {
  const root = document.documentElement;
  document.addEventListener('click', (e) => {
    if (!e.target.closest('[data-theme-toggle]')) return;
    const next = root.dataset.theme === 'light' ? 'dark' : 'light';
    root.dataset.theme = next;
    try { localStorage.setItem('theme', next); } catch (err) {}
  });
})();
