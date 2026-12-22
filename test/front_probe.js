/* Client-cost probe, injected by test/front.py through its proxy; never served by the real server.
   HEAD part: runs just before the page's own <script> and wraps the browser functions it counts.
   TAIL part (after the TAIL line): runs after the page's script, measures and POSTs to /__probe.
   The page's script is one block, so the probe can use only the DOM, the wrapped functions and
   the data-theme seam (a MutationObserver in static/js/scene.js redraws the scene on change). */
(() => {
  const f = window.__f = {t0: performance.now(), raf: 0, timer: 0, put: 0, inner: 0,
    raf0: requestAnimationFrame.bind(window), timeout0: setTimeout.bind(window)};
  // Each wrapper counts the callback when it runs and returns the original id, so that
  // cancelAnimationFrame, clearTimeout and clearInterval keep working.
  const counted = (fn, key) => typeof fn === 'function' ? (...a) => { f[key]++; return fn(...a); } : fn;
  const raf = window.requestAnimationFrame, st = window.setTimeout, si = window.setInterval;
  window.requestAnimationFrame = cb => raf.call(window, counted(cb, 'raf'));
  window.setTimeout = (cb, ...a) => st.call(window, counted(cb, 'timer'), ...a);
  window.setInterval = (cb, ...a) => si.call(window, counted(cb, 'timer'), ...a);
  const put = CanvasRenderingContext2D.prototype.putImageData;
  CanvasRenderingContext2D.prototype.putImageData = function (...a) { f.put++; return put.apply(this, a); };
  const d = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML');
  Object.defineProperty(Element.prototype, 'innerHTML', {...d, set(v) { f.inner += String(v).length; d.set.call(this, v); }});
  // Screenshots force a theme before the page draws anything.
  const theme = new URLSearchParams(location.search).get('theme');
  if (theme) document.documentElement.dataset.theme = theme;
})();
//---TAIL---
(async () => {
  const f = window.__f, syncMs = performance.now() - f.t0;
  const args = new URLSearchParams(location.search), scene = args.get('scene');
  const $ = id => document.getElementById(id);
  const wait = ms => new Promise(ok => f.timeout0(ok, ms));
  const frame = () => new Promise(ok => f.raf0(ok));
  const sel = s => document.querySelector(s);
  // Ready: the first animation frame in which the list shows the loaded state.
  // Polled with timers too, because a headless page may not produce frames before first paint.
  const ready = async () => {
    for (let i = 0; i < 400 && !sel('#people li:not(.none)'); i++) await wait(25);
    await frame();
    return performance.now();
  };

  if (scene) {
    // Screenshot scenes: only what a visitor could do, then nothing; Chromium takes the picture.
    await ready();
    if (scene === 'sel') sel('#tokens .tok').click();
    if (scene === 'list') scrollTo(0, 1e6);
    if (scene === 'dialog' || scene === 'error' || scene === 'qr') $('go').click();
    if (scene === 'error') $('submit').click();
    return;
  }

  const visible = el => {
    const r = el.getBoundingClientRect();
    return el.getClientRects().length > 0 && r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
  };
  const name = el => el.id || el.getAttribute('class') || el.tagName.toLowerCase();
  // Scans `scope` (the whole document with the popup closed, the popup alone when it is open).
  const smallTargets = scope => [...scope.querySelectorAll('button, a[href], input')]
    .filter(el => visible(el) && (el.getBoundingClientRect().width < 44 || el.getBoundingClientRect().height < 36)).map(name);
  const unnamed = scope => [...scope.querySelectorAll('button, a[href], input, [role=img]')]
    .filter(el => visible(el) && !el.getAttribute('aria-label') && !el.getAttribute('aria-labelledby')
      && !el.textContent.trim() && !(el.labels && el.labels.length)).map(name);
  // What a keyboard and a screen reader meet: every control Tab reaches in `scope`, in document
  // order (the page has no positive tabindex, so that is the Tab order), with the name a screen
  // reader announces (aria-label, else its <label>, else its text); the live regions; who has focus.
  const said = el => el.getAttribute('aria-label') || (el.labels && el.labels[0] ? el.labels[0].textContent : el.textContent).trim();
  const tabOrder = scope => [...scope.querySelectorAll('button, a[href], input, [tabindex]')]
    .filter(el => visible(el) && !el.disabled && el.tabIndex >= 0).map(el => name(el) + '=' + said(el)).join(' | ');
  const live = () => [...document.querySelectorAll('[role=status], [role=alert], [aria-live]')].map(el => el.id).join(' ');
  const focused = () => document.activeElement ? name(document.activeElement) : 'none';
  const anims = () => document.getAnimations().filter(a => a.playState === 'running').length;
  // Minus the two injected scripts and the logo's pink sparkle, which is shown half of the time.
  const nodes = () => document.querySelectorAll('*').length - 2 - document.querySelectorAll('#logo .f').length;
  const go = $('go'), dlg = $('dlg');
  const openDialog = async () => {
    go.focus(); go.click(); await wait(600);
    // The QR view first shows a loading line; give the encoder time to arrive.
    for (let i = 0; i < 40 && $('qrv').textContent.includes('Učitavam'); i++) await wait(50);
  };
  const res = {sync_ms: syncMs};
  res.ready_ms = await ready();
  res.inner_load = f.inner;

  if (args.get('own') === '1') {
    // Only the two scans, for the browser that owns registration 46.
    const st = smallTargets(document), un = unnamed(document);
    await openDialog();
    res.small_targets_own = st.concat(smallTargets(dlg));
    res.unnamed_own = un.concat(unnamed(dlg));
    res.tab_dialog_own = tabOrder(dlg);
    // Wake-ups while the popup is open: the same 4 s count as the idle window.
    f.raf = f.timer = 0;
    await wait(4000);
    res.raf_s_dialog = f.raf / 4; res.timer_s_dialog = f.timer / 4;
    dlg.close();
    // The two-step cancel from the keyboard: the first press arms the row's button, its name says
    // what the second press does and the list's status line says it once; after 3 s it is idle.
    await wait(50);
    const cx = sel('#people .cx');
    cx.focus(); cx.click(); await wait(100);
    res.arm = `${focused()} armed=${cx.classList.contains('armed')} name=${said(cx)} | count=${$('count').textContent}`;
    await wait(3200);
    res.arm += ` | after 3 s: armed=${cx.classList.contains('armed')} name=${said(cx)}`;
    await fetch('/__probe', {method: 'POST', body: JSON.stringify(res)});
    return;
  }

  // Idle window: 4 s after ready, counting callbacks and uploads.
  f.raf = f.timer = f.put = 0;
  await wait(4000);
  res.raf_s = f.raf / 4; res.timer_s = f.timer / 4; res.put_s = f.put / 4;
  res.nodes = nodes();
  res.svg_nodes = document.querySelectorAll('svg *').length - document.querySelectorAll('#logo .f').length;
  res.anims = anims();

  scrollTo(0, 1e6); await wait(1500);
  f.put = 0; await wait(2000);
  res.put_s_covered = f.put / 2;
  scrollTo(0, 0); await wait(200);

  // One theme change = one scene redraw (MutationObserver); `await null` lets it run.
  const root = document.documentElement, t = performance.now();
  for (let i = 0; i < 200; i++) { root.dataset.theme = i & 1 ? 'light' : 'dark'; await null; }
  res.scene_ms = (performance.now() - t) / 200;
  delete root.dataset.theme;
  await wait(200);

  const closedSmall = smallTargets(document), closedUnnamed = unnamed(document);
  res.tab_order = tabOrder(document);
  res.live = live();
  res.overflow_x = root.scrollWidth - innerWidth;

  let tok = sel('#tokens .tok');
  f.inner = 0; tok.focus(); tok.click();
  res.inner_click = f.inner;
  res.focus_after_coin = !!(document.activeElement && document.activeElement.matches('#tokens .tok'));
  sel('#tokens .tok').click();  // press it again: back to no race selected
  await wait(1000);             // let the sparks of both presses finish

  const q = $('q');
  f.inner = 0; q.value = 'a'; q.dispatchEvent(new Event('input'));
  res.inner_key = f.inner;
  q.value = ''; q.dispatchEvent(new Event('input'));
  // The first row survives a letter that still matches it (its start number's first digit)
  // and the clearing of the box: rows are kept, not rebuilt.
  const first = sel('#people li:not(.none)');
  first.__m = 1;
  q.value = first.querySelector('b').textContent[0]; q.dispatchEvent(new Event('input'));
  q.value = ''; q.dispatchEvent(new Event('input'));
  res.row_kept = sel('#people li:not(.none)').__m === 1;
  // A search is read out once, half a second after the last keystroke.
  q.value = 'a'; q.dispatchEvent(new Event('input'));
  const early = $('count').textContent;
  await wait(700);
  res.search_say = `at once: "${early}", after 0.7 s: "${$('count').textContent}"`;
  q.value = ''; q.dispatchEvent(new Event('input'));
  await wait(700);

  f.inner = 0; await openDialog();
  res.inner_dialog = f.inner;
  res.focus_in_dialog = dlg.contains(document.activeElement);
  res.nodes_dialog = nodes();
  res.anims_dialog = anims();
  res.view_overflow_x = Math.max(0, ...[...document.querySelectorAll('.view')].filter(visible).map(v => v.scrollWidth - v.clientWidth));
  res.small_targets = closedSmall.concat(smallTargets(dlg));
  res.unnamed = closedUnnamed.concat(unnamed(dlg));
  res.dialog_name = `${dlg.getAttribute('aria-label')}, focus on ${focused()}`;
  res.tab_dialog = tabOrder(dlg);
  // Submitting the empty form, then fixing one thing at a time: where focus goes, what the alert
  // says, which inputs are aria-invalid. Each step fails on the client, so nothing is sent.
  const step = async () => {
    $('submit').click();
    const emptied = $('err').textContent === '';
    await wait(100);
    return `${focused()}: ${$('err').textContent}${emptied ? '' : ' (NOT emptied first)'} [${[...dlg.querySelectorAll('[aria-invalid=true]')].map(e => e.id).join(',')}]`;
  };
  const walk = [await step()];
  sel('#pick .tok:enabled').click(); walk.push(await step());
  sel('#sizes .chip').click(); walk.push(await step());
  walk.push(await step());  // the same error again: still read out, because #err is emptied first
  $('f-name').value = 'Pera Perić'; walk.push(await step());
  $('f-jmbg').value = '0101990710008'; walk.push(await step());
  res.err_walk = walk.join(' / ');
  dlg.close();
  await wait(50);
  res.focus_after_close = !!document.activeElement && document.activeElement.id === 'go';

  await fetch('/__probe', {method: 'POST', body: JSON.stringify(res)});
})();
