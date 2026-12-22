# Client cost: what the page costs on the visitor's device

`./scripts/dev.sh front` measures the page in a real browser (headless Chromium) with one command,
so that every front-end change can be judged by numbers and no later change can silently undo an
improvement. The code is `test/front.py` and `test/front_probe.js`.

## How it works

A browser cannot be asked from the command line how many elements a page has. So `test/front.py`
starts the real server on a free port with a temporary data folder, registers 46 runners
(citizens 1-15 of `data/citizens.csv` for 21 km, 16-35 for 10 km, 36-46 for 42 km), and puts a
small proxy in front of it. The proxy forwards every request unchanged, except that it adds two
`<script>` elements to the HTML of `GET /`: the head part of `test/front_probe.js` just before the
page's own script, and the tail part at the very end. The head part wraps `requestAnimationFrame`,
`setTimeout`, `setInterval`, `CanvasRenderingContext2D.prototype.putImageData` and the
`innerHTML` setter so that it can count them; the tail part measures and sends the result back
with `POST /__probe`. For the scenes where the browser owns a registration (`?own=1`,
`?scene=own`, `?scene=qr`), the proxy hands the browser the cookie of registration 46.

Every Chromium start holds the machine-wide lock (`~/.cache/d2-web-server/heavy.lock`), so the
harness never runs two browsers at once and never runs next to a build. It is not part of
`./scripts/dev.sh check`, which stays free of Chromium.

## Commands

```
./scripts/dev.sh front cost [--check] [--json FILE]   one line per key and viewport (about 2 minutes)
./scripts/dev.sh front shots DIR                      65 deterministic screenshots
./scripts/dev.sh front diff DIR_A DIR_B [--max N]     differing pixels per file; status 1 above N (default 0)
./scripts/dev.sh front sync                           the page's copy of the state, and when it asks (about 2 minutes)
```

`sync` opens two pages, one after the other, with `test/front_sync.js` injected instead of the
probe. Page A (390x844, owning registration 46 through its cookie) stays open while the server
changes: a guest
registration, a new account (a change with nothing public), a VIP registration, an edit to another
race, the page's own cancel (two presses on its list button), 35 registrations while the page does
not ask (more than the 32 changes `/s/<N>` can answer as a list, so the page gets the full state), a
restart of the server, a registration after it, and finally an answer in a format the page does not
know (the proxy answers it instead of the server: the page must show `OSVEŽI STRANICU` and never ask
again, whatever happens). After each step the page asks (its own `ask`, called at once) and reports its rows (number, name, VIP mark), the info line and the
coins' labels; the proxy compares them with `GET /api/state` and prints one line per step with the
`/s` answers the page received. The steps wait 5.5 s, longer than the 5 s a browser may keep an
answer (`Cache-Control: max-age=5`), except the page's own cancel, which must get past the cache by
itself. The run also fails if the page asked `/api/state` at all. Under every step of a visitor's own
action (part B), the first load (part B) and the steps of `C: FINAL from the server's clock`, a `weight:` line gives the
requests in the proxy's log, their bytes up as the browser sent them and the server's answers
down (`Proxy.wire`; docs/STATE-PROTOCOL.md, "Measured").

Page B checks when the page asks (docs/STATE-PROTOCOL.md, "When the page asks"), every row of
its state machine, one step per row. It runs on a simulated clock: the head part of
`test/front_sync.js` replaces `Date.now` and every timer of 1 s or more (the page's questions, not
the 8 Hz clock), and moves them only when the harness says so, so an hour passes in a moment and
the waits of real minutes are not needed. It logs every question (`fetch` of `/s...`, with its
cache mode and referrer and the planned wait of the timer that sent it) and every timer planned
for `ask`, and replaces `document.hidden` by a flag, so that the tab can be hidden and shown
(a headless tab is never hidden). The proxy can answer one question with a body of its own
(`fake`): a state in which every race is closed, and FINAL. The steps print the first 8 questions
of a page left alone, in seconds after loading.

`cost` adds one more load at 390x844 on the same simulated clock with `Math.random` fixed at 0.5
(the jitter always 1.0, so the counts are exact): one hour of a visible tab left alone, one hour
hidden, one hour touched every 2 s. Then it weighs one question: the last `GET /s/<N>` the proxy
received, exactly as Chromium sent it, is sent again to the server over a raw socket.

`cost` loads the page at 320x568, 390x844 and 1280x800, three times each, plus once at 390x844
with `?own=1`. Every key that does not end in `_ms` must be identical in the three loads, or the
run fails. For the `_ms` keys it prints the median. The `_ms` keys are indications only: the
laptop is not a phone and other work may run on it (CLAUDE.md, rule 4), so they have no limit.

`--check` compares the 390x844 values (and `overflow_x`, `view_overflow_x` at 320x568) with the
`BUDGET` table at the top of `test/front.py` and exits with status 1 if a number is above its
limit or a key that must be `true` is not. The limits are the values measured below. A pull
request that improves a number lowers its limit in the same change.

`shots` writes `<width>x<height>-<scene>-<theme>.png` for the sizes 320x568, 360x740, 390x844,
430x932, 844x390 and 1280x800; the scenes `page`, `sel` (first coin pressed), `list` (scrolled to
the bottom), `dialog` (popup open), `error` (popup open, submitted empty), `own` (the browser owns
registration 46), `qr` (as `own`, then the button pressed) and `my` (the link `/#moje`, which
opens "my registrations"); the theme `light` everywhere and `dark` as well at 390x844 and 1280x800.
One more file, `390x844-old-light.png`, shows the page as a browser without `light-dark()` sees
it: for `?scene=old` (and for `?old=1`) the proxy replaces every `light-dark(` in the document by
`light-dork(`, which makes both the declarations and the `@supports` test fail as they do in such
a browser. Its colours must come from the fallback block in `static/css/base.css`, so
`front diff` of it against `390x844-page-light.png` must report 0 differing pixels. The fallback
follows only the system setting, not `data-theme`, so this scene exists in the light theme only. Chromium runs with `--force-prefers-reduced-motion`, so
nothing moves and two runs of the same code give the same pixels. `diff` decodes the PNG files
itself (8-bit RGB or RGBA, not interlaced) and prints, per file, the number of differing pixels and
their bounding box.

## Keys

| Key | Meaning | Obtained by |
|---|---|---|
| `page_bytes`, `script_bytes`, `style_bytes`, and each with `_gz` | size of the served document and of the text inside its `<script>` and `<style>` elements | Python, from the body of `GET /` sent without `Accept-Encoding`; `gzip.compress(data, 9)` |
| `sync_ms` | time the page's own script blocks the first paint | `performance.now()` at the end of the document minus the value the head probe took just before the first `<script` |
| `ready_ms` | time until the first frame that shows the state | `performance.now()` in the first animation frame after `#people li:not(.none)` exists |
| `nodes`, `svg_nodes` | elements in the document, and inside `svg` | `document.querySelectorAll('*').length` minus the two injected scripts; `querySelectorAll('svg *').length`; both without the logo's pink sparkle (`#logo .f`), which is in the document half of the time |
| `anims` | animations still running when the page is idle | `document.getAnimations().filter(a => a.playState === 'running').length`, 4 s after ready |
| `raf_s`, `timer_s`, `put_s` | callbacks per second of `requestAnimationFrame`, of `setInterval` plus `setTimeout`, and canvas uploads per second | counted by the wrapped functions over a 4 s idle window, rounded to a whole number |
| `put_s_covered` | canvas uploads per second while the list covers the scene | `scrollTo(0, 1e6)`, wait 1.5 s, count for 2 s, scroll back |
| `scene_ms` | cost of one background frame | set `data-theme` on `<html>` 200 times, alternating `dark` and `light`, with `await null` after each (the page's `MutationObserver` redraws the scene once per change); total time / 200 |
| `inner_load`, `inner_click`, `inner_key`, `inner_dialog` | characters of HTML given to the parser on load, for one tap on the first coin, for one typed letter in the search box, and for opening the popup | the wrapped `innerHTML` setter adds up `String(value).length` (`inner_dialog` includes the 600 ms after the tap) |
| `row_kept` | typing in the search box keeps the rows instead of rebuilding them | mark the first row (`li.__m = 1`), type the first digit of its start number, clear the box; afterwards the first row still has the mark |
| `focus_after_coin` | keyboard focus survives pressing a coin | `tok.focus(); tok.click()`; afterwards `document.activeElement` is a `.tok` inside `#tokens` |
| `nodes_dialog`, `anims_dialog` | the same two counts 600 ms after `go.focus(); go.click()` | as above |
| `focus_in_dialog`, `focus_after_close` | focus is inside `#dlg` after opening, and back on `#go` after `dlg.close()` | `dlg.contains(document.activeElement)`; `document.activeElement.id === 'go'` |
| `overflow_x`, `view_overflow_x` | horizontal overflow of the page, and of the popup's scrolling box while it is open | `documentElement.scrollWidth - innerWidth`; largest `scrollWidth - clientWidth` over visible `.view` |
| `small_targets` | visible controls that are hard to hit | every visible `button, a[href], input` narrower than 44 px or lower than 36 px: the whole page with the popup closed, plus the popup alone while it is open; a count and the `id` or class of each |
| `unnamed` | controls a screen reader cannot name | every visible `button, a[href], input, [role=img]` with no `aria-label`, no text and no `<label>`, scanned the same way; a count and a list |
| `small_targets_own`, `unnamed_own` | the same two scans when the browser owns a registration | one extra load at 390x844 with `?own=1`; the open popup shows the QR code |
| `tab_order`, `tab_dialog`, `tab_dialog_own` | what Tab reaches and what a screen reader calls each stop: the page with the popup closed, the popup on the form, the popup on the QR code (`?own=1`) | every visible, enabled `button, a[href], input, [tabindex]` with `tabIndex >= 0`, in document order (the page has no positive `tabindex`, so that is the Tab order), as `id-or-class=name`; the name is `aria-label`, else the text of the `<label>`, else the text. Printed, not limited |
| `live` | the status and alert lines a screen reader listens to | `id` of every `[role=status], [role=alert], [aria-live]` |
| `search_say` | the search result is read out once, after typing stops | type `a`: `#count` at once and 0.7 s later |
| `dialog_name` | the popup's name and where focus is, 600 ms after `go.focus(); go.click()` | `aria-label` of `#dlg`, `document.activeElement` |
| `err_walk` | where focus goes after a failed submit, what `#err` says, which inputs are `aria-invalid` | submit the empty form, then choose a race, a shirt, submit the same error again, a name, a valid JMBG; each step fails on the client, so nothing reaches the server. A step says `(NOT emptied first)` if `#err` was not emptied before the new text (an alert with unchanged text is not read again) |
| `arm` | the two-step cancel from the keyboard | in the `?own=1` load after the popup closed: focus and press the list's cancel button once; its class, its name and `#count`, then the same 3.2 s later |
| `raf_s_dialog`, `timer_s_dialog` | `raf_s` and `timer_s` while the popup is open | in the `?own=1` load, after the two scans: a 4 s window with the popup open |
| `asks_h_idle`, `asks_h_hidden`, `asks_h_active` | questions (`GET /s/<N>`) the page asks in one hour: visible and left alone from loading, hidden, touched every 2 s | the extra load on the simulated clock; questions the browser answers from its cache count too |
| `wakes_h_hidden` | timer callbacks of the questions during the hidden hour | the same load |
| `ask_req_bytes`, `ask_req_headers`, `ask_resp_bytes` | one question: the request (request line and headers), the names of its headers, the whole answer | the proxy keeps the request as received; Python sends it again to the server and counts what comes back |
| `asks_2min`, `asks_5min` | questions in the first 2 and 5 minutes of the tab left alone | the same load; `asks_h_idle` is counted in three parts (2, 5, 60 minutes) |
| `page_req_bytes`, `page_resp_empty`, `page_resp_46`, `page_resp_full` | the browser's `GET /` of that load, and the server's whole answer to it with no registrations, with the 46 of the harness and with every place taken | `Proxy.wire`: the request as received, sent once more byte for byte (with its `Accept-Encoding`) to this server and to two servers of `scripts/harness.py`, empty and full |
| `old_state_req_bytes`, `old_state_resp_empty`, `old_state_resp_46`, `old_state_resp_full`, `old_poll_req_bytes`, `old_poll_inm`, `old_poll_resp_bytes`, `old_mine_req_bytes`, `old_mine_resp_bytes` | what the page of docs/BASELINE.md asked, sent by the same browser with the same calls: `/api/state`, `/api/state` again (whether it carried `If-None-Match`), `/api/mine` | `legacy` in `test/front_sync.js`, at the end of the same load; today's server answers |

## Baseline

Measured on commit 4130306 (the commit this harness was added to), 46 runners on the list (15, 20
and 11 places taken). This is the output of `./scripts/dev.sh front cost --check`, as a table; the
second run of the command gave identical values for every key that does not end in `_ms`.

| Key | 320x568 | 390x844 | 1280x800 |
|---|---:|---:|---:|
| `page_bytes` | 35208 | 35208 | 35208 |
| `page_bytes_gz` | 13858 | 13858 | 13858 |
| `script_bytes` | 23863 | 23863 | 23863 |
| `script_bytes_gz` | 10119 | 10119 | 10119 |
| `style_bytes` | 8848 | 8848 | 8848 |
| `style_bytes_gz` | 2976 | 2976 | 2976 |
| `sync_ms` | 199.7 | 210.6 | 216 |
| `ready_ms` | 431 | 439 | 433.4 |
| `nodes` | 3371 | 3371 | 3371 |
| `svg_nodes` | 3132 | 3132 | 3132 |
| `anims` | 57 | 57 | 57 |
| `raf_s` | 60 | 60 | 60 |
| `timer_s` | 4 | 4 | 4 |
| `put_s` | 8 | 8 | 8 |
| `put_s_covered` | 8 | 8 | 8 |
| `scene_ms` | 0.116 | 0.153 | 0.214 |
| `inner_load` | 294948 | 294948 | 296565 |
| `inner_click` | 129204 | 129204 | 129204 |
| `inner_key` | 4464 | 4464 | 4464 |
| `inner_dialog` | 141270 | 142760 | 140250 |
| `focus_after_coin` | false | false | false |
| `nodes_dialog` | 5977 | 5977 | 5977 |
| `anims_dialog` | 113 | 113 | 113 |
| `focus_in_dialog` | true | true | true |
| `focus_after_close` | true | true | true |
| `overflow_x` | 0 | 0 | 0 |
| `view_overflow_x` | 0 | 0 | 0 |
| `small_targets` | 0 | 0 | 0 |
| `unnamed` | 0 | 0 | 0 |
| `small_targets_own` | – | 1 (cx) | – |
| `unnamed_own` | – | 0 | – |

### Compared with the numbers computed during planning

Planning could not start a browser and computed its numbers by running the page's drawing
functions under Node against a stub DOM. All of them match within 2 % (3,371 and 5,977 elements,
57 and 113 animations, 294,948, 129,204 and about 142,000 characters of HTML, 60 frame callbacks per
second, 23,863 and 8,848 bytes of script and style), except one:

- `scene_ms` is 0.12 to 0.15 ms at 390x844, not 0.027 ms: the planning figure timed only the
  pixel loop in Node, while the browser number also includes `putImageData`, the upload of the
  canvas, and the restyle that a change of `data-theme` causes. At 1280x800 it is about 0.21 ms.

Two numbers the planning table did not have: the logo's sparkle timer makes `timer_s` 4 (one
`setInterval` every 450 ms plus one `setTimeout` per sparkle), and the canvas is uploaded 8 times
per second even while the list covers the scene (`put_s_covered`).

### Full output

```
320x568   page_bytes         35208
320x568   page_bytes_gz      13858
320x568   script_bytes       23863
320x568   script_bytes_gz    10119
320x568   style_bytes        8848
320x568   style_bytes_gz     2976
320x568   sync_ms            199.7
320x568   ready_ms           431
320x568   nodes              3371
320x568   svg_nodes          3132
320x568   anims              57
320x568   raf_s              60
320x568   timer_s            4
320x568   put_s              8
320x568   put_s_covered      8
320x568   scene_ms           0.116
320x568   inner_load         294948
320x568   inner_click        129204
320x568   inner_key          4464
320x568   inner_dialog       141270
320x568   focus_after_coin   False
320x568   nodes_dialog       5977
320x568   anims_dialog       113
320x568   focus_in_dialog    True
320x568   focus_after_close  True
320x568   overflow_x         0
320x568   view_overflow_x    0
320x568   small_targets      0  
320x568   unnamed            0  
390x844   page_bytes         35208
390x844   page_bytes_gz      13858
390x844   script_bytes       23863
390x844   script_bytes_gz    10119
390x844   style_bytes        8848
390x844   style_bytes_gz     2976
390x844   sync_ms            210.6
390x844   ready_ms           439
390x844   nodes              3371
390x844   svg_nodes          3132
390x844   anims              57
390x844   raf_s              60
390x844   timer_s            4
390x844   put_s              8
390x844   put_s_covered      8
390x844   scene_ms           0.153
390x844   inner_load         294948
390x844   inner_click        129204
390x844   inner_key          4464
390x844   inner_dialog       142760
390x844   focus_after_coin   False
390x844   nodes_dialog       5977
390x844   anims_dialog       113
390x844   focus_in_dialog    True
390x844   focus_after_close  True
390x844   overflow_x         0
390x844   view_overflow_x    0
390x844   small_targets      0  
390x844   unnamed            0  
390x844   small_targets_own  1  cx
390x844   unnamed_own        0  
1280x800  page_bytes         35208
1280x800  page_bytes_gz      13858
1280x800  script_bytes       23863
1280x800  script_bytes_gz    10119
1280x800  style_bytes        8848
1280x800  style_bytes_gz     2976
1280x800  sync_ms            216
1280x800  ready_ms           433.4
1280x800  nodes              3371
1280x800  svg_nodes          3132
1280x800  anims              57
1280x800  raf_s              60
1280x800  timer_s            4
1280x800  put_s              8
1280x800  put_s_covered      8
1280x800  scene_ms           0.214
1280x800  inner_load         296565
1280x800  inner_click        129204
1280x800  inner_key          4464
1280x800  inner_dialog       140250
1280x800  focus_after_coin   False
1280x800  nodes_dialog       5977
1280x800  anims_dialog       113
1280x800  focus_in_dialog    True
1280x800  focus_after_close  True
1280x800  overflow_x         0
1280x800  view_overflow_x    0
1280x800  small_targets      0  
1280x800  unnamed            0  
budget: ok
```

## After the phone fixes (#107)

Measured on top of the merged "my registrations" view (#17), before and after the change; every
other key that does not end in `_ms` is unchanged.

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 35798 | 36625 |
| `page_bytes_gz` | 13691 | 13985 |
| `style_bytes` | 9443 | 10188 |
| `style_bytes_gz` | 3023 | 3274 |
| `small_targets` (all three sizes) | 1 (me) | 0 |
| `small_targets_own` | 2 (cx me) | 0 |
| `overflow_x`, `view_overflow_x` at 320x568 | 0, 0 | 0, 0 |

`front diff` of `390x844-old-light.png` before the change shows the defect (119,169 differing
pixels from `page`: the list has no background); after it, 0.
## Changes since the baseline

### Rows kept in place (#106)

`show()` in `static/js/list.js` keeps one `<li>` per runner and hides, shows, adds or removes rows
instead of rebuilding the list with `innerHTML`. Measured with `./scripts/dev.sh front cost --check`
on top of 310f6b7 (46 runners), the same at all three sizes unless noted:

| Key | Before (main) | After |
|---|---:|---:|
| `inner_key` | 4464 | 0 |
| `inner_click` | 129168 | 127627 |
| `inner_load` (390x844) | 294864 | 292067 |
| `nodes` | 3382 | 3383 (the permanent message row) |
| `script_bytes` | 23423 | 24014 |
| `row_kept` | – | true |

`BUDGET` in `test/front.py` holds the new values. It also takes over the measured values of the
keys that "my registrations" (#17) had already raised above the baseline on main before this
change (`style_bytes`, `nodes_dialog`, `anims`, `anims_dialog`, `small_targets` with `me`), so that
`--check` passes again; those are not changed by this task.
## Changes

Each change that moves a number adds a row here and sets `BUDGET` in `test/front.py` to the values
it measured.

### #103: logo and pixel buttons as paths

The logo, the two pixel buttons and the start number in the confirmation used one SVG `<rect>` per
pixel cell. Now `cellPath` (`static/js/pixel.js`) joins the cells of a picture into one `<path>`
of horizontal strips, padded by 0.02 cell like the old rectangles: the logo is 7 groups of two
paths (21 elements, 22 while the pink sparkle is shown), each button is 7 elements (the `<svg>`,
4 capsule paths, the shine and the letters), and `setGo()` rebuilds the button only when its label
changes. Measured at 390x844 with `./scripts/dev.sh front cost`, before on commit d752457 (which
already holds the merges after the baseline, hence 3,382 and not 3,371 elements):

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 35798 | 36198 |
| `page_bytes_gz` | 13691 | 13852 |
| `script_bytes` | 23423 | 23823 |
| `script_bytes_gz` | 9822 | 9981 |
| `nodes` | 3382 | 2882 |
| `svg_nodes` | 3132 | 2632 |
| `inner_load` | 294864 | 264817 |
| `nodes_dialog` | 5988 | 5487 |

All other keys are unchanged. `BUDGET` also takes the values of the keys that the merges between
the baseline and d752457 moved without updating it. Higher: `style_bytes` 9443, `style_bytes_gz`
3023, `anims` 58, `anims_dialog` 114, `small_targets` 1 (`me`), `small_targets_own` 2 (`cx`,
`me`); d752457 itself fails `--check` on these. Lower: `inner_click` 129168, `inner_dialog` 142716.

The screenshots of d752457 and of this change are identical in every file where the code decides
the pixels. `front diff` still reports differences in two kinds of file, and two runs of the same
code show them too: the `qr` scenes (the QR code holds a code that is random on every run) and,
now and then, a `dialog` or `error` scene (the e-mail field and the error line in light theme, and
the shake of the submit button, which is a script animation that reduced motion does not stop).

### #104: one 8 Hz clock that stops when nothing is visible

`static/js/clock.js` holds one `setInterval` of 125 ms (a beat), a beat counter `t` and a list
`beats` of functions called on every beat. The scene (`render`) and the logo sparkle are beat
functions; `requestAnimationFrame` is used nowhere. The timer exists only while the tab is visible,
reduced motion is off (followed live, no reload) and the first screen is on screen (an
`IntersectionObserver` with 64 px above the viewport, for the crumbling edge) or the popup is open.
While it is stopped, the CSS animations inside `.top` are paused, and they resume where they
stopped; the scene resumes from the same beat, so nothing jumps. The scene's height now comes from
the canvas (`100lvh`) instead of `innerHeight`, so a phone's address bar no longer stretches its
cells.

The harness gained `raf_s_dialog` and `timer_s_dialog`, and `nodes`, `svg_nodes` and
`nodes_dialog` no longer count the logo sparkle: it is in the document half of the time, and before
this change `cost` failed now and then with `nodes_dialog differs between loads` because of it.
Measured with `./scripts/dev.sh front cost` on top of 6b4c33b, before and after, with the same probe:

| Key | 320x568 before | after | 390x844 before | after | 1280x800 before | after |
|---|---:|---:|---:|---:|---:|---:|
| `raf_s` | 60 | 0 | 60 | 0 | 60 | 0 |
| `timer_s` | 4 | 8 | 4 | 8 | 4 | 8 |
| `put_s` | 8 | 8 | 8 | 8 | 8 | 8 |
| `put_s_covered` | 8 | 0 | 8 | 0 | 8 | 8 |
| `raf_s_dialog` | – | – | 60 | 0 | – | – |
| `timer_s_dialog` | – | – | 4 | 8 | – | – |
| `page_bytes` | 45372 | 45829 | 45372 | 45829 | 45372 | 45829 |
| `page_bytes_gz` | 16750 | 16923 | 16750 | 16923 | 16750 | 16923 |
| `script_bytes` | 30167 | 30525 | 30167 | 30525 | 30167 | 30525 |
| `style_bytes` | 10764 | 10863 | 10764 | 10863 | 10764 | 10863 |

Wake-ups per second at rest and with the popup open: 64 before (60 frame callbacks plus 4 timer
callbacks), 8 after. At 1280x800 `put_s_covered` stays 8 because 46 runners do not fill the
screen there: scrolled to the bottom, the first screen is still in view, so the scene is still
visible and still drawn. All other keys are unchanged. `BUDGET` holds the 390x844 values after the
change.

Two rhythms change, both because a 125 ms beat cannot hit the old values:

| What | before | after |
|---|---|---|
| scene step on a 60 Hz screen | 133 ms (the first frame at least 125 ms after the last) | 125 ms |
| scene step on a 120 Hz screen | 125 ms | 125 ms |
| logo sparkle: period / time shown | 450 ms / 260 ms | 500 ms / 250 ms |

`front shots` before and after, `front diff`: 0 differing pixels in 55 of 65 files; the other ten
are the files named in the section on #103 that differ between two runs of the same code (the 8
`qr` scenes, `1280x800-dialog-light`, `844x390-error-light`, all inside the popup).

### #39: the page reads the line format

`static/js/state.js` keeps a copy of the state (`ver`, `cfg`, `entries`) and asks `GET /s` once and
then `GET /s/<ver>` instead of `GET /api/state` (docs/STATE-PROTOCOL.md, "The page's decoder").
Measured with `./scripts/dev.sh front cost` on top of feea10d, before and after, the same at all
three sizes; every other key that does not end in `_ms` is unchanged, `inner_load` included, so the
page draws exactly the same DOM:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 45829 | 46564 |
| `page_bytes_gz` | 16923 | 17283 |
| `script_bytes` | 30525 | 31260 |
| `script_bytes_gz` | 12390 | 12752 |

`front sync` passes every step (a guest, an account, a VIP place, an edit to another race, the
page's own cancel, 35 changes while the page did not ask, a restart, a registration after it).
### #105: the coins built once and updated in place

A coin was one SVG `<rect>` per cell in several layers plus one per place in the ring, and
`drawTop()` and `drawPick()` threw all six coins away and parsed them again with `innerHTML` on
every tap on a coin and on every change of the state. Now (`static/js/races.js`) the picture of a
coin is four paths computed once and shared by all six coins, plus the digits; a coin is 13
elements (the button, the `<svg>`, 5 paths of art, the ring's `<g>` and 5 ring paths: taken,
free, free and dim at this beat, and the same two for the VIP places). `coins(el, cur, ok)` makes a
row's coins the first time it is drawn (the popup's on first opening) and afterwards only sets
`aria-pressed`, `disabled`, `aria-label` and the `d` of the ring paths that changed. The twinkle of
the free dots is a beat function on the clock of #104 instead of one CSS animation per dot: a free
dot is dim for 3 of every 14 beats, one beat after its neighbour.

What a refresh that brings a change costs now: three buttons get three attributes each, and each
ring is computed (one square per place) and its paths written only where the
text changed; no HTML is parsed (`inner_click` 0) and no element is created or destroyed, so the
focused or touched coin stays. On every beat the same ring computation runs for the visible coins,
and in practice two or four `d` attributes per coin change.

Measured with `./scripts/dev.sh front cost` on top of feea10d, before and after; the same at all
three sizes unless noted:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 45829 | 46260 |
| `page_bytes_gz` | 16923 | 17086 |
| `script_bytes` | 30525 | 31005 |
| `script_bytes_gz` | 12390 | 12567 |
| `style_bytes` | 10863 | 10814 |
| `style_bytes_gz` | 3428 | 3414 |
| `nodes` | 2935 | 358 |
| `svg_nodes` | 2652 | 75 |
| `anims` | 73 | 14 |
| `inner_load` (390x844) | 267148 | 26846 |
| `inner_click` | 129302 | 0 |
| `inner_dialog` (390x844) | 144391 | 23739 |
| `focus_after_coin` | false | true |
| `nodes_dialog` | 5556 | 402 |
| `anims_dialog` | 144 | 26 |

All other keys are unchanged. The page is 156 B larger as gzip (16862 to 17018 in
`./scripts/dev.sh size`) and 431 B as plain text: the old drawing was one short generator of
markup, the new one needs the shared paths, the code that builds a coin once, the code that
updates it, and the beat function. `docs/budgets.tsv` and `PLAIN_BUDGET` follow.

`front shots` before and after, `front diff`: 0 differing pixels in 55 of 65 files, every coin
included. The other ten are the files that differ between two runs of the same code (sections on
#103 and #104): the 8 `qr` scenes, and the dialog and error scenes at 1280x800 and 844x390, where
the JMBG and e-mail lines lie 1 px apart (y 452 to 546, below the coins at y 180 to 245).

The motion is the same except for the twinkle's rhythm, which a 125 ms beat cannot hit exactly:

| What | before | after |
|---|---|---|
| a free dot dim | 0.32 s of every 1.80 s | 0.375 s (3 beats) of every 1.75 s (14 beats) |
| delay to the neighbouring dot | 0.13 s | 0.125 s (1 beat) |

The dim spot travels in the same direction at nearly the same speed. With reduced motion every
free dot is lit, as before, also when the setting changes while the page is open. Because the
buttons are no longer rebuilt, their bobbing and a pressed coin's spinning ring no longer restart
from the beginning on each tap and each refresh.

### #40: ask only when it is worth it

The 15 s `setInterval` is replaced by a chain of timers: 15 s after a change, twice as long after
every answer with nothing new, up to 300 s, each wait 0.5 to 1.5 times its value; none for a
hidden tab; at once when the visitor comes back; brought forward to 15 s (never a question by
itself) when the page is touched; and the question sends no
Referer (docs/STATE-PROTOCOL.md, "When the page asks"). Measured with `./scripts/dev.sh front cost`
on top of 1369967, before and after; the new keys were measured on the old page with the same
harness:

| Key | before | after |
|---|---:|---:|
| `asks_h_idle` | 240 | 15 |
| `asks_h_hidden` | 0 | 0 |
| `wakes_h_hidden` | 240 | 0 |
| `asks_h_active` | 240 | 226 |
| `ask_req_bytes` | 491 | 457 |
| `ask_req_headers` | 13 (with `Referer`) | 12 |
| `ask_resp_bytes` | 60 | 60 |
| `page_bytes` | 46995 | 47685 |
| `page_bytes_gz` | 17447 | 17738 |
| `script_bytes` | 31740 | 32430 |
| `script_bytes_gz` | 12927 | 13217 |

All other keys are unchanged. No tab asks more than before: one in constant use a little less,
every other far less. `./scripts/dev.sh size`: the gzip page 17360 to 17648 B (+288), the plain
page 46995 to 47685 B (+690).
`front sync` passes every step of both pages.

### The state inside the page (#71)

The page carries the current state in `<script id="s0" type="text/plain">` (docs/PAGE.md), so the
first load asks nothing but `GET /`, and a device that never registered no longer asks
`/api/mine`. The four size keys grow by the state of the 46 registrations `cost` makes before it
measures, since the slot is counted with the script text, plus the `mineHere` flag in
`static/js/state.js`. Measured with `sizes` of `test/front.py` (the function `cost` uses) on the
same filled server, without a browser; the browser keys were not measured again for this change:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 47685 | 48779 |
| `page_bytes_gz` | 17738 | 18339 |
| `script_bytes` | 32430 | 33480 |
| `script_bytes_gz` | 13217 | 13787 |

`front sync` has one more step: page A is loaded with its slot emptied by the proxy and must fall
back to one `GET /s` (the Referer check moved there); page B is loaded as the server sends it, and
its first load must be the one request `GET /` with no state question.

### The visitor's own changes without follow-up requests (#41)

The answers to registering, cancelling, editing, signing up and logging in carry the version the
change made and the visitor's registrations, and the page updates its copy itself
(docs/STATE-PROTOCOL.md, "The visitor's own changes"). Measured with `sizes` on the same filled
server, without a browser; the browser keys were not measured again for this change:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 48779 | 50114 |
| `page_bytes_gz` | 18339 | 18829 |
| `script_bytes` | 33480 | 34815 |
| `script_bytes_gz` | 13787 | 14283 |

`./scripts/dev.sh size`: the gzip page at full state 18705 to 19232 B of body (+527), the plain
page 49664 to 50999 B (+1335).

`front sync`, page B, has eleven more steps, each counting the requests of one of the visitor's
own actions in the proxy's log (`/__mark`, sent by `test/front_sync.js` just before the action):
a guest's registration and its cancel, an own registration two versions ahead of the copy, a
question that the own registration overtakes in each direction (the proxy holds it before or
after the server answers it, `Proxy.hold`), logging in, a VIP registration through the account,
an edit to another race, a cancel through the account and logging out. Each also compares the
rows marked as the visitor's own, the label of the big button and the numbers under MOJE PRIJAVE
with what the server holds. The logging-in and logging-out steps no longer expect a question.

### #108: the page with a keyboard and a screen reader

Names, order, focus and announcements; nothing a sighted mouse or touch user sees changed, except
that the focus ring of the coins, the pixel buttons and the close button has a dark ring around the
yellow one (it showed badly on the white card and the day sky), and that with reduced motion a
focused field has a solid pink line instead of standing pink dashes. The probe reports the new
keys in "Keys" (`tab_order`, `tab_dialog`, `tab_dialog_own`, `live`, `search_say`, `dialog_name`,
`err_walk`, `arm`); they are printed, not limited.

Measured with `./scripts/dev.sh front cost` before and after, the same at all three sizes unless
noted; every other key is unchanged:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 50179 | 51828 |
| `page_bytes_gz` | 18868 | 19513 |
| `script_bytes` | 34880 | 36201 |
| `script_bytes_gz` | 14321 | 14879 |
| `style_bytes` | 10814 | 11026 |
| `style_bytes_gz` | 3414 | 3472 |
| `nodes` | 359 | 362 |
| `inner_load` (390x844) | 26846 | 28226 |
| `nodes_dialog` | 403 | 406 |

The three nodes are the `<h1>` around the logo and the two status lines `#count` and `#say`;
`inner_load` grew by the name of each row's coloured square (`21 km`, `21 km VIP`), 30 characters
per row. `front shots` before and after, `front diff`: 0 differing pixels in every `page`, `sel`,
`list`, `own` and `old` file (33 of 65). The other 32 are the scenes in which the popup is open and
a control has keyboard focus: `dialog` and `my` differ only in a 64 px square around the close
button (its new ring), `error` in the box from the first coin to the close button (the failed
submit now moves focus to the first coin, with its ring), and `qr` also in the QR code and its
reference, which differ between two runs of the same code (section on #105).

### #109: dead code and repetition taken out

One pass over the whole front end. Removed, each shown unused by a search of `static/` and of the
tests, or unreachable given what the server sends (`src/router.rs`, `src/account_api.rs`,
`src/store.rs`, `src/model.rs`, docs/PROTOCOL.md): `age()` (never called), the codes
`name_mismatch` and `unknown_citizen` of `FIELD` (the server says `not_verified` instead), the rule
`#done .code` (no element has the class), `class="free"` in `svgShape` (no rule styles it), the
fallback `||''` for `size` in `svgShape` (both callers pass it), the fallbacks of `ticketRow` for a
race or a status the server cannot send, and the test for a missing state slot (the build fails
without exactly one). `frame()` is called only by the two `ResizeObserver`s, which run after layout
and before paint, and it returns early when the popup's size in cells and the cell size are
unchanged; the eleven explicit calls after a view change are gone. One constant `OFFLINE` holds the
text for "no answer". Three pairs of identical style rules became one rule each (`#done`/`#qrv`,
the coloured square `li i`/`.tk i`, the pink dashes of a focused or a bad field).

Measured with `./scripts/dev.sh front cost`, the same at all three sizes unless noted; every other
key is unchanged. Before: main as measured in the issue (the sizes) and the `BUDGET` it had (the
two `inner_` keys). The plain and gzip deltas agree with the modules joined by the rule of build.rs
and compressed one by one with `gzip -9`:

| Key | before | after |
|---|---:|---:|
| `page_bytes` | 51798 | 51199 |
| `page_bytes_gz` | 19513 | 19363 |
| `script_bytes` | 36171 | 35841 |
| `script_bytes_gz` | 14882 | 14760 |
| `style_bytes` | 11026 | 10757 |
| `style_bytes_gz` | 3472 | 3443 |
| `inner_load` (390x844) | 28226 | 28187 |
| `inner_dialog` (390x844) | 23739 | 16182 |

`inner_load` lost the 13 characters of `class="free"` in each of the three pixel buttons;
`inner_dialog` draws the popup's frame once instead of twice. `front shots` before and after,
`front diff`: 0 differing pixels in 57 of 65 files; the 8 `qr` files differ only in the box of the
QR code and its reference, which differ between two runs of the same code (section on #105).
`front sync`: every step passes.
