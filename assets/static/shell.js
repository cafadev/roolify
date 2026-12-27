// The shell's small behaviours:
// - a project's chevron shows or hides its Apps (the name stays a plain link);
// - on a phone the Apps icon, when current, opens the project list;
// - an htmx swap of the page on the same URL keeps its scroll position,
//   since the page, not the window, is the scroller.
(() => {
  const phone = window.matchMedia('(max-width: 760px)');
  document.addEventListener('click', (e) => {
    const tog = e.target.closest('[data-apps-toggle]');
    if (tog) {
      const open = tog.getAttribute('aria-expanded') !== 'true';
      tog.setAttribute('aria-expanded', String(open));
      document.getElementById(tog.getAttribute('aria-controls')).hidden = !open;
      return;
    }
    const menu = e.target.closest('[data-menu-toggle]');
    if (menu && phone.matches) {
      e.preventDefault();
      const shell = menu.closest('.shell');
      menu.setAttribute('aria-expanded', String(shell.classList.toggle('menu-open')));
    }
  });
  let kept = null;
  document.addEventListener('htmx:before:swap', () => {
    const page = document.getElementById('page');
    kept = page ? { path: location.pathname, top: page.scrollTop } : null;
  });
  document.addEventListener('htmx:after:swap', () => {
    const page = document.getElementById('page');
    if (page && kept && kept.path === location.pathname) page.scrollTop = kept.top;
    kept = null;
  });
})();
