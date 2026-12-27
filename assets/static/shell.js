// The shell's small behaviours:
// - a switcher in the bar opens a menu of projects or Apps;
// - the dashboard's search field filters its project cards;
// - an htmx swap of the page on the same URL keeps its scroll position,
//   since the page, not the window, is the scroller.
(() => {
  // A switcher in the bar opens its menu; a click elsewhere or Escape closes it.
  const shut = (but) => document.querySelectorAll('.evh-dropdown.is-open').forEach((d) => {
    if (d === but) return;
    d.classList.remove('is-open');
    d.querySelector('[data-dropdown]').setAttribute('aria-expanded', 'false');
  });
  document.addEventListener('click', (e) => {
    const b = e.target.closest('[data-dropdown]');
    const d = b && b.closest('.evh-dropdown');
    shut(d);
    if (d) b.setAttribute('aria-expanded', String(d.classList.toggle('is-open')));
  });
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape') shut(); });
  // A [data-filter] field hides the [data-filter-item] cards whose name does
  // not hold what was typed; a refresh of the cards keeps the filter.
  const filter = () => {
    const q = document.querySelector('[data-filter]');
    if (!q) return;
    const v = q.value.trim().toLowerCase();
    document.querySelectorAll('[data-filter-item]').forEach((el) => {
      el.hidden = !el.dataset.filterItem.includes(v);
    });
  };
  document.addEventListener('input', (e) => { if (e.target.matches('[data-filter]')) filter(); });
  document.addEventListener('htmx:after:swap', filter);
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
