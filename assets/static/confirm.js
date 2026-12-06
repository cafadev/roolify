// The panel's own confirm box, in place of window.confirm: it names the
// action on its button and leaves Cancel focused. htmx's hx-confirm uses
// it, and so does the drawer (roolifyConfirm) for the forms it submits.
(() => {
  const dlg = document.getElementById('confirm');
  if (!dlg) return;
  const question = dlg.querySelector('.confirm-q');
  const ok = dlg.querySelector('button[value="ok"]');
  const ask = (text, label) => new Promise((resolve) => {
    question.textContent = text;
    ok.textContent = label || 'Confirm';
    dlg.returnValue = '';
    dlg.addEventListener('close', () => resolve(dlg.returnValue === 'ok'), { once: true });
    dlg.showModal();
  });
  window.roolifyConfirm = ask;
  document.addEventListener('htmx:confirm', (e) => {
    const { ctx, issueRequest, dropRequest } = e.detail || {};
    if (!ctx?.confirm || !issueRequest) return;
    e.preventDefault();
    const src = ctx.sourceElement;
    const submit = src?.matches?.('form') ? src.querySelector('[type="submit"]') : src;
    ask(ctx.confirm, submit?.textContent.trim()).then((yes) => (yes ? issueRequest() : dropRequest()));
  });
})();
