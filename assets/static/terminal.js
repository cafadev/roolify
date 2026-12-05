// The Terminal tab: xterm.js on a WebSocket to a shell in the component's
// container. Keys go out as bytes, a new size as {"cols","rows"} text; the
// shell's output comes back as bytes. Leaving the page closes the socket,
// which ends the shell.
(() => {
  const el = document.getElementById('term');
  if (!el || !window.Terminal || !window.FitAddon) return;
  const css = getComputedStyle(document.documentElement);
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: css.getPropertyValue('--f-mono').trim() || 'monospace',
    fontSize: 13,
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(el);
  fit.fit();

  const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const q = new URLSearchParams({ cols: term.cols, rows: term.rows });
  // The authenticity token rides as a subprotocol, out of the URL and so out of logs.
  const ws = new WebSocket(`${scheme}//${location.host}${el.dataset.ws}?${q}`, ['roolify.terminal', el.dataset.token]);
  ws.binaryType = 'arraybuffer';
  const open = () => ws.readyState === WebSocket.OPEN;
  let opened = false;
  const keys = new TextEncoder();

  ws.onopen = () => { opened = true; term.focus(); };
  ws.onmessage = (e) => term.write(new Uint8Array(e.data));
  ws.onclose = () => term.write(opened
    ? '\r\n[Disconnected]\r\n'
    : 'The terminal could not connect: the component may have stopped, or too many terminals are open. Reload to try again.\r\n');
  term.onData((d) => { if (open()) ws.send(keys.encode(d)); });
  term.onResize(({ cols, rows }) => { if (open()) ws.send(JSON.stringify({ cols, rows })); });
  new ResizeObserver(() => fit.fit()).observe(el);

  // Leaving the page ends the shell. A navigation can keep the page alive in
  // the back/forward cache with its socket open, so close it explicitly; and
  // close it when the terminal leaves the page without a navigation (an
  // htmx swap). The server also pings and ends a session nobody answers.
  const close = () => { if (ws.readyState <= WebSocket.OPEN) ws.close(1000, 'left'); };
  addEventListener('pagehide', close);
  addEventListener('beforeunload', close);
  new MutationObserver((_, watch) => {
    if (!el.isConnected) { close(); term.dispose(); watch.disconnect(); }
  }).observe(document.body, { childList: true, subtree: true });
})();
