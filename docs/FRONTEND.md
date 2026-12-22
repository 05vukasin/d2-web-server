# Front end: modules joined at build time

The browser receives one HTML document (`GET /`), but its source is split into small files so that
several people can work on it without editing the same lines. `build.rs` joins them before
compilation; `src/assets.rs` embeds the result. `./.bin/server --page` prints the joined document.

## Include lines

`static/index.html` is a skeleton: all the markup, plus include lines inside `<style>` and the
script block. An include line is a line whose trimmed text is exactly

```
<!--include PATH-->
```

where `PATH` is relative to `static/`. The build replaces the whole line, including its newline,
by the lines of that file, after the rule below. Every other line goes through the same rule. The output is written to
`$OUT_DIR/page.html`, inside the cargo target directory, so git never sees it. The page has one
slot for the current state, `<script id="s0" type="text/plain"></script>` right after the charset
declaration, which must occur exactly once (the build fails otherwise). The server fills it with the
state each time the state changes (docs/PAGE.md). Next to `page.html`, `build.rs` writes
`page_tail.deflate`: everything after the slot's opening tag compressed with `gzip -9 -n`, as raw
deflate data, which the server joins behind the state to make the gzip page for browsers that
accept it; without the `gzip` tool, or with `PAGE_GZIP=off`, that file is empty and only the plain
page is served.

Every module ends with a newline. Keep files in LF, not CRLF: the joined page is compared byte for
byte (`./.bin/server --page | sha256sum`).

## What the build removes

`build.rs` applies one rule to the skeleton and to every included file, so a comment or an indent
in the sources costs nothing on the wire:

1. A comment line is dropped. A comment starts on a line whose trimmed text begins with the opener
   and ends on the line that holds the closer. Opener and closer are `<!--` and `-->` in the
   skeleton, `/*` and `*/` in `.css` and `.js`. In `.js` a line whose trimmed text begins with
   `//` is dropped as well. Include lines are recognised first and are never comments.
2. Leading and trailing white space of every remaining line is removed.
3. Empty lines are dropped.
4. Every remaining line ends with one newline. Lines are never joined, so a JavaScript statement
   ends exactly where it ended in the source.

The rule never looks inside a line, so custom properties, `calc()`, inline SVG strings, regular
expressions and template literals keep their meaning. The build fails, naming the file and line,
when text follows the closer of a comment (for example `/* note */ run();`), because that text
would be dropped with the line, and when a comment is never closed.

Conventions this imposes on the sources:

- A comment stands on its own line or lines. No code after a comment on the same line.
- Inside a template literal that spans several lines, leading and trailing white space of each
  line is not kept. Use such literals only for markup, where it does not matter.
- No line of a string, template literal or regular expression may begin with `/*`, `//` or `<!--`.

`test/e2e.py` checks that the served page has no comment line, no empty line and no line that
starts or ends with white space.

## Styles (`static/css/`), in order

| File | First line | Contents |
|---|---|---|
| `base.css` | `:root{` | custom properties, theme, body, `#bg`, `.gut`, `svg` |
| `top.css` | the banner comment "first screen" | `.top`, `#logo`, coins (`.tok`), `#info`, `.pbtn` |
| `dialog.css` | the banner comment "popup" | `dialog`, `.shape`, `.view`, `.x`, `.pick`, `.sizes`, `.px`, `.chip`, `.field`, `.err`, `#done`, `#qrv`, `.qr`, `#me`, `.ttl`, `#found`, `.tk`, `.st`, `.who`, `.dash` |
| `list.css` | the banner comment "list panel" | `.panel` to `.note`, `.spark` |
| `motion.css` | the line that defines the keyframes named `bob` | all keyframes, the rule that pauses `.top` while the clock is stopped, the reduced-motion rule, `[hidden]` |

## Scripts (`static/js/`), in order

| File | First line | Top-level names it holds |
|---|---|---|
| `core.js` | `const $=id=>...` | `$`, `lcg`, `root`, `mq`, `isNight` |
| `pixel.js` | banner "5x7 pixel font" | `G`, `cells`, `textCells`, `runs`, `shape`, `svgShape`, `pixelButton` |
| `clock.js` | banner "one clock" | `BEAT`, `beats`, `t`, `timer`, `inView`, `calm`, `still`, `beat`, `sync` (which also calls `wake`, state.js) and its listeners |
| `logo.js` | banner "logo" | `word`, `logo`, `lit`, `spark` and its beat function |
| `races.js` | banner "races as coins" | `races`, `disc`, `COIN`, `makeCoin`, `drawRing`, `free`, `vfree`, `sum`, `closed`, `coins`, `twinkle` (a beat function), `tokens`, `info`, `sel`, `days`, `drawTop`, `burst`, the click handler on the coins |
| `state.js` | banner "participants" | `people`, `ver`, `cfg`, `fin`, `entries`, `skew`, `mineHere`, `held`, `lone`, `cut`, `got`, `hasMine`, `apply`, `ask`, `stale`, `redraw`, `own`, `put`, `post`, and when to ask: `BASE`, `CAP`, `FRESH`, `wait`, `poll`, `due`, `asked`, `later`, `plan`, `wake`, `here` |
| `text.js` | the comment that starts `/* "2027-04-17T09:00" ->` | `DAYS`, `when`, `ERR`, `OFFLINE`, `errText`, `norm`, `esc` |
| `list.js` | `const list=$('people'),q=$('q');` | `list`, `q`, `fresh`, `rows`, `none`, `show`, `qt` and the search box's listener, `X`, `drop`, the cancel click handler |
| `form.js` | banner "popup form" | `dlg`, `form`, `done`, `qrv`, `pick`, `sizes`, `err`, `race`, `size`, `go`, `submit`, `mineList`, `setGo`, `drawPick`, `framed`, `frame`, `say`, `NAMES`, `views`, `openForm` |
| `ticket.js` | the comment that starts `/* The server sends the finished QR matrix` | `showQR`, click handlers of `#qrv`, `#go`, `#close` |
| `register.js` | the comment that starts `/* JMBG: DDMMGGGRRBBBK` | `jmbg`, `mark`, `why`, `fail`, `FIELD`, `shake`, the submit handler |
| `lookup.js` | banner "my registrations" | `MAIL`, `my`, `found`, `mErr`, `me`, `ST`, `openMy`, `ticketRow`, click handler of `#me`, submit handler of `#my` |
| `acct.js` | banner "account" | `flag`, `acct`, `acctRegs`, `mode`, `relog`, `auth`, `aErr`, `sw`, `aGo`, `fetchAcct`, `gone`, `drawMy`, `openAcct`, `logout`, click handler of the `data-a` chips, submit handler of `#acct` |
| `scene.js` | banner "background scene" | `P`, `KEYS`, `toU32`, `pal`, `PAL`, `I`, `bg`, `bx`, `S`, `build`, `SPR`, `render` (a beat function), its theme listeners |
| `edge.js` | banner "crumbling diagonal edge" | `edge` |
| `boot.js` | `let lastW=0;` | `lastW`, the ResizeObserver on body, the four start-up calls, the IntersectionObserver on `.top` that starts and stops the clock, the listeners that call `wake` (`online`, `pageshow`) and `here` (`pointerdown`, `keydown`), opening `#moje` |

`ticket.js` is named so on purpose: `static/qr.js` was the third-party QR library, served on its own
until #78 deleted it.

## Scope rules

- The skeleton keeps the lines `<script>`, `{`, the include lines, `}`, `</script>`. All modules
  therefore form ONE block with ONE lexical scope; nothing leaks to `window`.
- Top-level statements run in include order. Function declarations are hoisted, so a function may
  be called from an earlier file. A top-level `const` or `let` from a later file may be used only
  inside functions that run later (for example `ask` in `state.js` uses `dlg` from `form.js`, and
  `show` uses `X`; both first run from `boot.js`).
- `boot.js` is last and is the only place that starts things.

## How to add a module

1. Create the file in `static/css/` or `static/js/`, ending with a newline.
2. Add one include line to `static/index.html` in the place where it must run (for a script:
   after everything its top-level statements use, and before `boot.js`).
3. `./scripts/dev.sh build`, then `./.bin/server --page` to see the joined document.

## Size

The page's transfer size is checked like a unit test. `./scripts/dev.sh size`, which is also the
last step of `./scripts/dev.sh check`, runs `test/size.py`: it starts the server twice on a free
port with a temporary data folder, once with no registrations and once with every place taken,
and reads `GET /` over a raw socket with a browser's `Accept-Encoding` and without one, so header
bytes count exactly as a client receives them. It also checks that the gzip body decodes to the
plain body. Output today:

```
binary                                                       712016
GET /           gzip   empty  headers  197  body  17776  total  17973   budget  18997  ok
GET /           plain  empty  headers  174  body  47849  total  48023   budget  49900  ok
GET /           gzip   full   headers  197  body  18705  total  18902   budget  18997  ok
GET /           plain  full   headers  174  body  49664  total  49838   budget  49900  ok
GET /s                 full   headers   81  body   1879  total   1960
first visit, full state: 1 requests, 19820 bytes
first flight (10 x 1448 = 14480): page exceeded by 5340
```

The line that matters is 14,480 B: ten segments of 1,448 B (RFC 6928's initial congestion window;
1,448 B is the payload of an Ethernet segment with the TCP timestamp option). That is what a server
may send on a fresh connection before the first acknowledgement comes back, so a page under it
arrives one round trip after the handshake. The page carries the current state inside it (#71,
docs/PAGE.md), so it is measured empty and full, and the ceilings are set from the full page.
`GET /s` is printed for comparison: a first visit no longer needs it (one request), unless the
state could not be embedded.

Where the ceilings live, and the rules:

- The gzip page: `page_head_bytes` + `page_body_bytes` in `docs/budgets.tsv`. That is the same
  table `./scripts/dev.sh counters --check docs/budgets.tsv` reads in CI (docs/COUNTERS.md), so
  there is one number, checked by two commands: `size` on every local `check`, `counters` in CI.
  `page_body_bytes` is the measured body rounded up to the next multiple of 100; the head is set
  by the server's code, not by the page, and is kept exact.
- The plain page (for clients without gzip, such as curl): `PLAIN_BUDGET` at the top of
  `test/size.py`, also rounded up to the next 100. `counters` does not measure it.
- A pull request that makes the page smaller lowers the ceiling in the same pull request. One that
  must raise a ceiling states in its description how many bytes it added and why.
- While the gzip page is under 14,480 B, its ceiling may not be raised above 14,480 B: `size`
  fails and names the highest allowed `page_body_bytes`. If a later change cannot stay under, the
  ceiling may follow it, and the last line says `exceeded by N` instead of `fits`.

When `size` fails it prints which response is over, by how many bytes, and which number to change.
Before raising a number, look for the bytes: `./.bin/server --page | gzip -9 | wc -c` after each
module you touched, and the build rules above (comments and indentation already cost nothing).

Ceilings for the executable and for memory are not checked here: they belong to the footprint
topic (#47, docs/FOOTPRINT.md) and to `binary_bytes` in `docs/budgets.tsv`. `size` prints the
executable's size only for reference.
