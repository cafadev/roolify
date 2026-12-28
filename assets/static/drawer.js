// Right-side drawers. A link with data-drawer opens its page's <main> in
// the drawer; a form inside submits with fetch. A redirect navigates the
// page behind; anything else (a form with errors) renders in the drawer.
// Without JavaScript the link opens the page, as before.
// data-drawer="page" opens a whole page, such as an App from the project
// map: the drawer is wider, and the page's own tabs load inside it. Logs
// and Terminal need the live page, so those two tabs leave the drawer.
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
      // A form's confirm question stays, and the drawer asks it.
      main.querySelectorAll('*').forEach((el) => {
        const question = el.getAttribute('hx-confirm');
        if (question) el.dataset.confirm = question;
        [...el.attributes].filter((a) => a.name.startsWith('hx-')).forEach((a) => el.removeAttribute(a.name));
      });
      // A form that answers with only its own card, such as the variables
      // editor, replaces that card and leaves the rest of the page.
      const part = main === doc.body && main.children.length === 1 && main.firstElementChild.id;
      const old = part && body.querySelector(`#${CSS.escape(part)}`);
      if (old) old.replaceWith(main.firstElementChild);
      else body.replaceChildren(...main.childNodes);
      return true;
    } finally {
      dlg.classList.remove('is-loading');
    }
  }

  function close() {
    dlg.classList.add('is-closing');
    setTimeout(() => { dlg.close(); dlg.classList.remove('is-closing'); body.replaceChildren(); }, 220);
  }

  let busy = false;
  document.addEventListener('click', async (e) => {
    const a = e.target.closest('a[data-drawer]');
    if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
    e.preventDefault();
    if (busy) return;
    busy = true;
    try {
      const page = a.dataset.drawer === 'page';
      if (await load(a.href)) {
        dlg.classList.toggle('drawer--page', page);
        dlg.showModal();
        // A form starts at its first field; a page starts at the top.
        if (page) dlg.querySelector('[data-close]')?.focus();
        else body.querySelector('input:not([type=hidden]), select, textarea')?.focus();
      }
    } catch {
      location.href = a.href; // no drawer, the page still works
    } finally {
      busy = false;
    }
  });
  // In a page drawer a tab loads in place.
  dlg.addEventListener('click', async (e) => {
    const tab = e.target.closest('.evh-tabs a');
    if (!tab || !dlg.classList.contains('drawer--page')) return;
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
    if (/\/(logs|terminal)$/.test(new URL(tab.href).pathname)) return;
    e.preventDefault();
    if (busy) return;
    busy = true;
    try {
      await load(tab.href);
      body.scrollTop = 0;
    } catch {
      location.href = tab.href;
    } finally {
      busy = false;
    }
  });
  dlg.addEventListener('submit', async (e) => {
    const f = e.target;
    e.preventDefault();
    if (busy) return;
    busy = true;
    try {
      const question = f.dataset.confirm;
      if (question) {
        // Set before the first await: busy.js waits for the answer.
        f.dataset.asking = '1';
        const label = e.submitter?.textContent.trim();
        const yes = window.roolifyConfirm ? await window.roolifyConfirm(question, label) : window.confirm(question);
        delete f.dataset.asking;
        if (!yes) return;
        window.roolifyBusy?.(f, e.submitter);
      }
      // A file goes as multipart, streamed, with the token as a header so
      // the forgery check need not read the body; the rest as a plain form.
      const data = new FormData(f, e.submitter);
      const init = f.enctype === 'multipart/form-data'
        ? { method: 'POST', body: data, headers: { 'X-CSRF-Token': data.get('authenticity_token') } }
        : { method: 'POST', body: new URLSearchParams(data) };
      await load(f.action, init);
      body.querySelector('[aria-invalid="true"]')?.focus();
    } catch {
      f.submit(); // fall back to a plain post
    } finally {
      busy = false;
    }
  });
  // Close only on a click that both starts and ends outside the sheet:
  // a click in its padding, or a selection dragged out of a field, stays.
  const outside = (e) => {
    const r = dlg.getBoundingClientRect();
    return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  };
  let downOutside = false;
  dlg.addEventListener('mousedown', (e) => { downOutside = outside(e); });
  dlg.addEventListener('click', (e) => {
    // A Cancel link closes the drawer; on its own page it goes back.
    if (e.target.closest('[data-close]')) { e.preventDefault(); close(); } else if (downOutside && outside(e)) close();
    downOutside = false;
  });
  dlg.addEventListener('cancel', (e) => { e.preventDefault(); close(); });
})();
