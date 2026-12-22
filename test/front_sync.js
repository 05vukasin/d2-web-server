/* Live check of the page's copy of the state, injected by `test/front.py sync` through its proxy;
   never served by the real server. HEAD part: runs before the page's script and keeps the page's
   15 s polling function, so that the TAIL part can make the page ask now. The page's own timer
   keeps running as well. TAIL part: reports what the page shows to /__sync after every step; the
   proxy compares it with GET /api/state, changes the server, and says what the page should do. */
(() => {
  window.__poll = null;
  const si = window.setInterval;
  window.setInterval = (cb, ms, ...a) => { if (ms === 15000) window.__poll = cb; return si.call(window, cb, ms, ...a); };
})();
//---TAIL---
(async () => {
  const wait = ms => new Promise(ok => setTimeout(ok, ms));
  const all = s => [...document.querySelectorAll(s)];
  // What a visitor sees: the rows in order (number, name, VIP mark, hidden), the info line and
  // the labels of the three coins, which hold the free regular and VIP places.
  const seen = () => ({
    rows: all('#people li:not(.none)').map(li => [+li.querySelector('b').textContent,
      li.querySelector('span').textContent, li.classList.contains('v') ? 1 : 0, li.hidden ? 1 : 0]),
    info: document.getElementById('info').textContent,
    coins: all('#tokens .tok').map(b => b.getAttribute('aria-label')),
  });
  await wait(2000);
  for (let step = 0; ; step++) {
    const r = await fetch('/__sync', {method: 'POST', body: JSON.stringify({step, seen: seen()})}).then(r => r.json());
    if (r.done) break;
    if (r.click) {
      // The page's own cancel: two presses on the row's button (list.js arms it on the first).
      const b = document.querySelector(`#people .cx[data-num="${r.click}"]`);
      if (b) { b.click(); b.click(); }
    }
    if (r.poll) window.__poll();
    await wait(r.wait);
    // The page's own 15 s timer may have asked the same URL a moment before this step: the
    // browser then answers the question above from its 5 s cache and the page learns nothing.
    // That is the staleness the protocol allows, not an error, so ask once more after the wait
    // (which is longer than 5 s) before reporting what the page shows.
    if (r.poll) { window.__poll(); await wait(1500); }
  }
})();
