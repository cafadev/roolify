// Right-side drawers. A link with data-drawer opens its page's <main> in
// the drawer; a form inside submits with fetch. A redirect navigates the
// page behind; anything else (a form with errors) renders in the drawer.
// Without JavaScript the link opens the page, as before.
(() => {
  const dlg = document.getElementById('drawer');
  if (!dlg) return;
  const body = dlg.querySelector('.drawer-body');

  async function load(url, init = {}) {
    dlg.classList.add('is-loading');
    try {
      const r = await fetch(url, { ...init, headers: { 'HX-Request': 'true', ...(init.headers || {}) } });
      const to = r.headers.get('HX-Redirect');
      if (to) { location.href = to; return false; }
      if (r.redirected) { location.href = r.url; return false; }
      const doc = new DOMParser().parseFromString(await r.text(), 'text/html');
      const main = doc.querySelector('main#page') || doc.querySelector('main') || doc.body;
      // The drawer submits its forms itself; htmx must not take them over.
      main.querySelectorAll('*').forEach((el) => {
        [...el.attributes].filter((a) => a.name.startsWith('hx-')).forEach((a) => el.removeAttribute(a.name));
      });
      body.replaceChildren(...main.childNodes);
      return true;
    } finally {
      dlg.classList.remove('is-loading');
    }
  }

  function close() {
    dlg.classList.add('is-closing');
    setTimeout(() => { dlg.close(); dlg.classList.remove('is-closing'); body.replaceChildren(); }, 220);
  }

  document.addEventListener('click', async (e) => {
    const a = e.target.closest('a[data-drawer]');
    if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    if (await load(a.href)) {
      dlg.showModal();
      body.querySelector('input:not([type=hidden]), select, textarea')?.focus();
    }
  });
  dlg.addEventListener('submit', (e) => {
    const f = e.target;
    e.preventDefault();
    load(f.action, { method: (f.method || 'post').toUpperCase(), body: new URLSearchParams(new FormData(f)) });
  });
  dlg.addEventListener('click', (e) => {
    if (e.target === dlg || e.target.closest('[data-close]')) close();
  });
  dlg.addEventListener('cancel', (e) => { e.preventDefault(); close(); });
})();
