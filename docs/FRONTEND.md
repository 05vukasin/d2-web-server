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
`$OUT_DIR/page.html`, inside the cargo target directory, so git never sees it. Next to it `build.rs` writes
`page.html.gz` (`gzip -9 -n`), which the server sends to browsers that accept gzip; without the
`gzip` tool, or with `PAGE_GZIP=off`, that file is empty and only the plain page is served.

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
| `dialog.css` | the banner comment "popup" | `dialog`, `.shape`, `.view`, `.x`, `.pick`, `.sizes`, `.px`, `.chip`, `.field`, `.err`, `#done`, `#qrv`, `.qr`, `#me`, `.ttl`, `#found`, `.tk`, `.st` |
| `list.css` | the banner comment "list panel" | `.panel` to `.note`, `.spark` |
| `motion.css` | the line that defines the keyframes named `bob` | all keyframes, the reduced-motion rule, `[hidden]` |

## Scripts (`static/js/`), in order

| File | First line | Top-level names it holds |
|---|---|---|
| `core.js` | `const $=id=>...` | `$`, `lcg`, `root`, `mq`, `isNight`, `still` |
| `pixel.js` | banner "5x7 pixel font" | `G`, `cells`, `rect`, `textCells`, `runs`, `shape`, `svgShape`, `pixelButton` |
| `logo.js` | banner "logo" | `word`, `logo`, `lit`, the sparkle timer |
| `races.js` | banner "races as coins" | `races`, `coin`, `free`, `closed`, `coins`, `tokens`, `info`, `sel`, `days`, `drawTop`, `burst`, the click handler on the coins |
| `state.js` | banner "participants" | `people`, `lastState`, `skew`, `hasMine`, `load`, `post` |
| `text.js` | the comment that starts `/* "2027-04-17T09:00" ->` | `DAYS`, `when`, `ERR`, `errText`, `norm`, `esc` |
| `list.js` | `const list=$('people'),q=$('q');` | `list`, `q`, `fresh`, `show`, `X`, the cancel click handler |
| `form.js` | banner "popup form" | `dlg`, `form`, `done`, `qrv`, `pick`, `sizes`, `err`, `race`, `size`, `go`, `submit`, `mineList`, `setGo`, `drawPick`, `frame`, `views`, `openForm` |
| `ticket.js` | the comment that starts `/* The server sends the finished QR matrix` | `showQR`, click handlers of `#qrv`, `#go`, `#close` |
| `register.js` | the comment that starts `/* JMBG: DDMMGGGRRBBBK` | `jmbg`, `age`, `mark`, `shake`, the submit handler |
| `lookup.js` | banner "my registrations" | `MAIL`, `my`, `found`, `mErr`, `me`, `ST`, `openMy`, `ticketRow`, click handler of `#me`, submit handler of `#my` |
| `scene.js` | banner "background scene" | `P`, `KEYS`, `toU32`, `pal`, `PAL`, `I`, `bg`, `bx`, `S`, `t`, `build`, `SPR`, `render`, `tick`, `sync` and its listeners |
| `edge.js` | banner "crumbling diagonal edge" | `edge` |
| `boot.js` | `let lastW=0;` | `lastW`, the ResizeObserver on body, the four start-up calls, the 15 second timer, opening `#moje` |

`ticket.js` is named so on purpose: `static/qr.js` was the third-party QR library, served on its own
until #78 deleted it.

## Scope rules

- The skeleton keeps the lines `<script>`, `{`, the include lines, `}`, `</script>`. All modules
  therefore form ONE block with ONE lexical scope; nothing leaks to `window`.
- Top-level statements run in include order. Function declarations are hoisted, so a function may
  be called from an earlier file. A top-level `const` or `let` from a later file may be used only
  inside functions that run later (for example `load` in `state.js` uses `dlg` from `form.js`, and
  `show` uses `X`; both first run from `boot.js`).
- `boot.js` is last and is the only place that starts things.

## How to add a module

1. Create the file in `static/css/` or `static/js/`, ending with a newline.
2. Add one include line to `static/index.html` in the place where it must run (for a script:
   after everything its top-level statements use, and before `boot.js`).
3. `./scripts/dev.sh build`, then `./.bin/server --page` to see the joined document.
