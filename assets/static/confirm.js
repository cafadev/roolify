// The panel's own confirm box for hx-confirm, in place of window.confirm:
// it names the action on its button and leaves Cancel focused.
(() => {
  const dlg = document.getElementById('confirm');
  if (!dlg) return;
  const question = dlg.querySelector('.confirm-q');
  const ok = dlg.querySelector('button[value="ok"]');
  document.addEventListener('htmx:confirm', (e) => {
    const { ctx, issueRequest, dropRequest } = e.detail || {};
    if (!ctx?.confirm || !issueRequest) return;
    e.preventDefault();
    const src = ctx.sourceElement;
    const submit = src?.matches?.('form') ? src.querySelector('[type="submit"]') : src;
    question.textContent = ctx.confirm;
    ok.textContent = submit?.textContent.trim() || 'Confirm';
    dlg.returnValue = '';
    dlg.addEventListener('close', () => (dlg.returnValue === 'ok' ? issueRequest() : dropRequest()), { once: true });
    dlg.showModal();
  });
})();
