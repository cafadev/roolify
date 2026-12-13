// The shell's three small behaviours:
// - a project's chevron shows or hides its Apps (the name stays a plain link);
// - the Backups icon is current when the page opened at the backup storage;
// - on a phone the Projects icon opens the project menu instead of leaving.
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
  const mark = () => {
    const b = document.querySelector('[data-backups]');
    if (!b) return;
    const here = location.pathname === '/settings' && location.hash === '#bucket';
    b.classList.toggle('on', here);
    if (here) b.setAttribute('aria-current', 'true'); else b.removeAttribute('aria-current');
  };
  document.addEventListener('DOMContentLoaded', mark);
  window.addEventListener('hashchange', mark);
})();
