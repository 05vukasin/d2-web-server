/* Live check of the page's questions, injected by `test/front.py` (`sync`, and the extra load of
   `cost` that counts questions per hour) through its proxy; never served by the real server.

   HEAD part: runs before the page's own script. It keeps a log of every question the page asks
   (each fetch of /s or /s/<N>), of every timer the page plans for `ask` (state.js) and of which of
   them are still pending, and it lets the TAIL part hide and show the tab (document.hidden is
   replaced by a flag; a real headless tab is never hidden).
   With `#sim` in the address the page runs on a simulated clock: Date.now and every timer of 1 s
   or more (the page's questions; not the 8 Hz clock, not the waits of this script) are moved by
   the TAIL part, so an hour passes in a moment, and nothing else changes. With `#sim,half`
   Math.random returns 0.5 as well, so the jitter is always 1.0 and the counts are exact.

   It also records every content security policy violation the browser reports (the
   `securitypolicyviolation` event, caught on window in the capture phase, so whatever element or
   document it is fired at): each report carries those since the last one, and any one fails.

   TAIL part: after every step it reports what the page shows and the log to /__sync; the proxy
   checks them, changes the server, and answers with the next actions (`do`). */
(() => {
  const real = {st: setTimeout.bind(window), ct: clearTimeout.bind(window), si: setInterval.bind(window),
    ci: clearInterval.bind(window), fetch: fetch.bind(window)};
  const sim = location.hash.startsWith('#sim');
  // asks: the questions; plans: [time, ms] of every timer planned for ask; pend: those still
  // pending (id -> {ms, at}); fired: virtual timer callbacks run; by: the planned ms of the
  // virtual timer whose callback is running (null for a question asked by anything else).
  const s = window.__s = {real, sim, now: 0, asks: [], plans: [], pend: new Map(), timers: new Map(),
    seq: 0, busy: 0, fired: 0, by: null, poll: null, hidden: false, csp: [], faults: []};
  addEventListener('securitypolicyviolation', e => s.csp.push(`${e.effectiveDirective} refused ${e.blockedURI || '?'}` +
    ` (${(e.sample || '').slice(0, 60)}) at ${e.sourceFile || '?'}:${e.lineNumber}`), true);
  const now = () => sim ? s.now : Math.round(performance.now());
  Object.defineProperty(document, 'hidden', {get: () => s.hidden, configurable: true});
  Object.defineProperty(document, 'visibilityState', {get: () => s.hidden ? 'hidden' : 'visible', configurable: true});
  window.fetch = (u, o = {}) => {
    const url = String(u);
    if (url.startsWith('/__')) return real.fetch(u, o);
    // busy counts the page's requests until their body has been read and a moment more, so
    // that the TAIL part can wait until the page has finished with an answer.
    const q = url.startsWith('/s') ? {t: now(), url, by: s.by, cache: o.cache || 'default',
      referrer: 'referrer' in o ? o.referrer : null} : null;
    if (q) s.asks.push(q);
    s.busy++;
    const p = real.fetch(u, o);
    p.then(r => r.clone().text().then(b => { if (q) { q.status = r.status; q.body = b; } }))
      .catch(() => { if (q) q.status = 0; })
      .finally(() => real.st(() => s.busy--, 5));
    return p;
  };
  const isAsk = cb => typeof cb === 'function' && cb.name === 'ask';
  window.setTimeout = (cb, ms = 0, ...a) => {
    let id;
    if (sim && ms >= 1000) {
      id = 1e6 + ++s.seq;
      s.timers.set(id, {at: s.now + ms, cb, a, ms});
    } else {
      id = real.st((...x) => { s.pend.delete(id); cb(...x); }, ms, ...a);
    }
    if (isAsk(cb)) { s.poll = cb; s.plans.push([now(), ms]); s.pend.set(id, {ms, at: now() + ms}); }
    return id;
  };
  window.clearTimeout = id => { s.pend.delete(id); if (!s.timers.delete(id)) real.ct(id); };
  window.setInterval = (cb, ms = 0, ...a) => {
    if (!(sim && ms >= 1000)) return real.si(cb, ms, ...a);
    const id = 1e6 + ++s.seq;
    s.timers.set(id, {at: s.now + ms, cb, a, ms, every: ms});
    return id;
  };
  window.clearInterval = id => { if (!s.timers.delete(id)) real.ci(id); };
  if (sim) {
    const t0 = Date.now();
    Date.now = () => t0 + s.now;
    if (location.hash.includes('half')) Math.random = () => 0.5;
  }
})();
//---TAIL---
(async () => {
  const s = window.__s, wait = ms => new Promise(ok => s.real.st(ok, ms));
  const all = sel => [...document.querySelectorAll(sel)];
  // What a visitor sees: the rows in order (number, name, VIP mark, hidden), the info line and
  // the labels of the three coins, which hold the free regular and VIP places.
  const seen = () => ({
    rows: all('#people li:not(.none)').map(li => [+li.querySelector('b').textContent,
      li.querySelector('span').textContent, li.classList.contains('v') ? 1 : 0, li.hidden ? 1 : 0]),
    info: document.getElementById('info').textContent,
    coins: all('#tokens .tok').map(b => b.getAttribute('aria-label')),
  });
  // The visitor's own registrations as the page shows them: the rows marked as theirs, the label
  // of the big button (PRIJAVA or MOJ QR) and the numbers under MOJE PRIJAVE when logged in.
  const own = () => ({
    mine: all('#people li.mine b').map(b => +b.textContent),
    go: document.getElementById('go').getAttribute('aria-label'),
    acct: all('#m-a p[data-num]').map(p => +p.dataset.num),
  });
  // Which view of the popup is shown ("" when it is closed), and what the views of test/front.py
  // (`views`) look at in it.
  const view = () => { const d = el('dlg'); return d.open ? all('#dlg .view').filter(v => !v.hidden).map(v => v.id).join(',') : ''; };
  const details = () => ({
    qr: !!document.querySelector('#qrv svg.qr'), txt: el('txt') && el('txt').getAttribute('href'),
    found: all('#found .tk').length, who: (document.querySelector('#m-a .who') || {}).textContent || '',
    done: el('done').textContent, err: el('err').textContent, theme: document.documentElement.dataset.theme || '',
  });
  // Waits until the page has read every answer it asked for (and what it does after one).
  const quiet = async () => { do await wait(5); while (s.busy); };
  // Moves the simulated clock by ms, running the due timers in order. With `asks`, stops as soon
  // as that many more questions have been asked.
  const advance = async (ms, asks) => {
    const end = s.now + ms, start = s.asks.length;
    for (;;) {
      let next = null;
      for (const [id, x] of s.timers) if (x.at <= end && (!next || x.at < next[1].at)) next = [id, x];
      if (!next) break;
      const [id, x] = next;
      s.now = x.at;
      if (x.every) x.at += x.every; else s.timers.delete(id);
      s.pend.delete(id);
      s.fired++;
      s.by = x.ms;
      try { x.cb(...x.a); } finally { s.by = null; }
      if (s.busy) await quiet();
      if (asks && s.asks.length - start >= asks) return;
    }
    s.now = end;
  };
  const touch = () => document.body.dispatchEvent(new PointerEvent('pointerdown', {bubbles: true}));
  const field = (id, v) => { document.getElementById(id).value = v; };
  const el = id => document.getElementById(id);
  // Picks race i (its coin in the form), the shirt and, with vip, the VIP package, and sends the
  // form the way the visitor's press of POTVRDI does.
  const send = (i, shirt, vip) => {
    el('pick').querySelector(`.tok[data-i="${i}"]`).click();
    [...el('sizes').children].find(c => c.textContent === shirt).click();
    if (vip) el('packs').lastChild.click();
    el('form').dispatchEvent(new Event('submit', {cancelable: true}));
  };
  const tap = sel => { const b = document.querySelector(sel); if (!b) throw new Error('nothing matches ' + sel); b.click(); return b; };
  const act = {
    // Real clicks on the page's own elements, by selector: once, twice (the two-press cancels),
    // or the child of `sel` whose text is `text`; a field's value; a forced theme (the data-theme
    // seam of static/js/scene.js and base.css).
    tap: sel => { tap(sel); },
    tap2: sel => { tap(sel).click(); },
    tapText: (sel, text) => { const c = [...document.querySelector(sel).children].find(c => c.textContent === text); c.click(); },
    fill: (id, v) => field(id, v),
    theme: t => { document.documentElement.dataset.theme = t; },
    poll: () => s.poll && s.poll(),
    sleep: ms => wait(ms),
    // The page's own cancel: two presses on the row's button (list.js arms it on the first).
    click: num => { const b = document.querySelector(`#people .cx[data-num="${num}"]`); if (b) { b.click(); b.click(); } },
    advance: ms => advance(ms),
    until: n => advance(1e10, n),
    hide: () => { s.hidden = true; document.dispatchEvent(new Event('visibilitychange')); },
    show: () => { s.hidden = false; document.dispatchEvent(new Event('visibilitychange')); },
    touch,
    key: () => document.body.dispatchEvent(new KeyboardEvent('keydown', {bubbles: true, key: 'a'})),
    // A visitor who touches the page every `every` ms for `total` ms of the simulated clock.
    touches: async (every, total) => {
      for (let t = 0; t < total; t += every) { touch(); if (s.busy) await quiet(); await advance(every); }
    },
    online: () => window.dispatchEvent(new Event('online')),
    pageshow: () => window.dispatchEvent(new PageTransitionEvent('pageshow', {persisted: true})),
    go: () => document.getElementById('go').click(),
    close: () => document.getElementById('dlg').close(),
    // Log in through the page's own form (acct.js), and log out with its button.
    login: (u, p) => { field('a-u', u); field('a-p', p); document.getElementById('acct').dispatchEvent(new Event('submit', {cancelable: true})); },
    logout: () => document.querySelector('#dlg [data-a="o"]').click(),
    // What the page of docs/BASELINE.md asked, with the same calls: the state, the state again
    // (the browser revalidates it with If-None-Match), and the device's own registrations. Sent
    // past the wrapper, so they are not counted as questions; the proxy weighs them (`cost`).
    // Each waits a second after the last, so that the browser has finished storing the answer
    // before the same URL is asked again (the old page waited 15 s).
    legacy: async () => {
      for (const u of ['/api/state', '/api/state', '/api/mine']) { await s.real.fetch(u).then(r => r.text()); await wait(1000); }
    },
    // The requests of the next action are the proxy's log from here (front.py, Proxy.mark).
    mark: () => s.real.fetch('/__mark', {method: 'POST'}),
    // A new registration through the page's form: PRIJAVA (or NOVA PRIJAVA under MOJ QR), then
    // the fields of a guest (name, JMBG, e-mail; none when logged in), race i and the shirt.
    form: (i, shirt, vip, name, jmbg, mail) => {
      el('go').click();
      if (el('form').hidden) el('again').click();
      if (name) { field('f-name', name); field('f-jmbg', jmbg); field('f-mail', mail); }
      send(i, shirt, vip);
    },
    // A change of an account's registration: MOJE PRIJAVE, its pencil, then race i and the shirt.
    edit: (num, i, shirt) => {
      el('me').click();
      document.querySelector(`#m-a p[data-num="${num}"] [data-a="e"]`).click();
      send(i, shirt, false);
    },
    // Cancelling with two presses: the first row of this device's own (cookie) or, with num, the
    // account's registration num under MOJE PRIJAVE.
    cancel: num => {
      if (num) el('me').click();
      const b = num ? document.querySelector(`#m-a p[data-num="${num}"] [data-a="c"]`) : document.querySelector('#people li.mine .cx');
      b.click(); b.click();
    },
    // A question by the timer and, while it is under way, the actions given: the visitor's own
    // action overtakes a question asked before it (the proxy holds that one, Proxy.hold).
    during: async (...inner) => {
      if (s.poll) s.poll();
      await wait(150);
      for (const [name, ...args] of inner) await act[name](...args);
    },
  };
  await wait(2000);
  for (let step = 0; ; step++) {
    if (s.busy) await quiet();
    const pend = [...s.pend.values()].map(x => x.ms);
    // A violation event is a task queued after the violation: give it a moment to arrive.
    await wait(50);
    const report = {step, seen: seen(), own: own(), now: s.now, asks: s.asks.splice(0), plans: s.plans.splice(0), pend, fired: s.fired,
      view: view(), v: details(), csp: s.csp.splice(0), faults: s.faults.splice(0)};
    const r = await fetch('/__sync', {method: 'POST', body: JSON.stringify(report)}).then(r => r.json());
    if (r.done) break;
    for (const [name, ...args] of r.do) {
      // An action that cannot run (a button that is not there) is reported, not left to stall.
      try { await act[name](...args); } catch (e) { s.faults.push(`${name} ${JSON.stringify(args)}: ${e.message}`); }
      if (s.busy) await quiet();
    }
  }
})();
