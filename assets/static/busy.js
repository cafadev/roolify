// Feedback the instant an action is sent. Its button is disabled, shows a
// ring and says what is happening ("Deploying…"); its form cannot go twice.
// A plain form is marked on submit; an htmx one once its request leaves
// (after the confirm box), and freed when the request ends. Going back to
// a page restores its buttons. An element with data-live keeps the page
// fresh while a long job runs; data-reconnect waits for a restarting panel.
(() => {
  const VERBS = {
    add: 'Adding', back: 'Backing up', check: 'Checking', clone: 'Cloning', create: 'Creating',
    delete: 'Deleting', deploy: 'Deploying', dismiss: 'Dismissing', install: 'Installing',
    join: 'Joining', move: 'Moving', new: 'Making', remove: 'Removing', replace: 'Replacing',
    reset: 'Resetting', restore: 'Restoring', reveal: 'Revealing', revoke: 'Revoking',
    roll: 'Rolling back', run: 'Running', save: 'Saving', search: 'Searching', send: 'Sending',
    set: 'Setting up', sign: 'Signing', test: 'Testing', turn: 'Turning', update: 'Updating',
    verify: 'Verifying', cancel: 'Cancelling',
  };
  const label = (b) => {
    if (b.dataset.busy) return b.dataset.busy;
    const words = b.textContent.trim().split(/\s+/);
    const verb = VERBS[words[0].toLowerCase()];
    if (!verb) return 'Working…';
    // "Back up now" and "Roll back" carry their second word in the verb.
    const rest = verb.includes(' ') ? words.slice(2) : words.slice(1);
    return `${verb}${rest.length ? ` ${rest.join(' ')}` : ''}…`;
  };

  function busy(form, btn) {
    const b = btn || form.querySelector('button[type="submit"], button:not([type])');
    form.dataset.busy = '1';
    if (!b || b.getAttribute('aria-busy') === 'true') return;
    b.setAttribute('aria-busy', 'true');
    b.classList.add('is-loading');
    // A button with an icon keeps it; only plain text is swapped.
    if (!b.firstElementChild) {
      b.dataset.label = b.textContent;
      b.textContent = label(b);
    }
    // After the browser has read the form, or the button's value is lost.
    setTimeout(() => { b.disabled = true; });
  }

  function idle(root) {
    root.querySelectorAll('[aria-busy="true"]').forEach((b) => {
      if (b.dataset.label !== undefined) b.textContent = b.dataset.label;
      b.removeAttribute('aria-busy');
      b.classList.remove('is-loading');
      b.disabled = false;
    });
    if (root.dataset) delete root.dataset.busy;
    root.querySelectorAll('form[data-busy]').forEach((f) => delete f.dataset.busy);
  }

  document.addEventListener('submit', (e) => {
    const f = e.target;
    if (f.method === 'dialog' || f.matches('[hx-post], [hx-get], [hx-delete]')) return;
    if (f.dataset.busy) { e.preventDefault(); return; }
    busy(f, e.submitter);
  });
  document.addEventListener('htmx:before:request', (e) => {
    const el = e.target;
    if (el instanceof HTMLFormElement) busy(el);
    else if (el instanceof HTMLButtonElement) busy(el.form || el.parentElement, el);
  });
  document.addEventListener('htmx:finally:request', (e) => {
    const el = e.target;
    if (el instanceof Element) idle(el.form || el);
  });
  window.addEventListener('pageshow', () => idle(document));

  // While a long job runs, swap in a fresh copy of the page every few
  // seconds, unless a drawer is open or a field is being typed in.
  setInterval(async () => {
    if (!document.querySelector('[data-live]') || document.hidden) return;
    if (document.querySelector('dialog[open]') || document.activeElement?.matches('input, textarea, select')) return;
    try {
      const r = await fetch(location.href, { headers: { 'X-Live': '1' } });
      if (!r.ok || r.redirected) return;
      const doc = new DOMParser().parseFromString(await r.text(), 'text/html');
      const next = doc.querySelector('main#page');
      const here = document.querySelector('main#page');
      if (next && here) here.replaceChildren(...next.childNodes);
    } catch { /* the next tick tries again */ }
  }, 4000);

  // A restarting panel: wait until it stops answering, then until it
  // answers again, and open the page fresh.
  const back = document.querySelector('[data-reconnect]');
  if (back) {
    let down = false;
    const started = Date.now();
    const tick = async () => {
      let up = false;
      try { up = (await fetch('/_ping', { cache: 'no-store' })).ok; } catch { up = false; }
      if (!up) down = true;
      if (up && (down || Date.now() - started > 20000)) { location.href = back.dataset.reconnect; return; }
      setTimeout(tick, 1500);
    };
    setTimeout(tick, 1500);
  }
})();
