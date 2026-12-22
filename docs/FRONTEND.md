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
by the bytes of that file. Every other line is copied as it is. The output is written to
`$OUT_DIR/page.html`, inside the cargo target directory, so git never sees it.

Every module ends with a newline. Keep files in LF, not CRLF: the joined page is compared byte for
byte (`./.bin/server --page | sha256sum`).

## Styles (`static/css/`), in order

| File | First line | Contents |
|---|---|---|
| `base.css` | `:root{` | custom properties, theme, body, `#bg`, `.gut`, `svg` |
| `top.css` | the banner comment "first screen" | `.top`, `#logo`, coins (`.tok`), `#info`, `.pbtn` |
| `dialog.css` | the banner comment "popup" | `dialog`, `.shape`, `.view`, `.x`, `.pick`, `.sizes`, `.px`, `.chip`, `.field`, `.err`, `#done`, `#qrv`, `.qr` |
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
| `ticket.js` | the comment that starts `/* QR is drawn from the same cells` | `qrLib`, `loadQR`, `showQR`, click handlers of `#qrv`, `#go`, `#close` |
| `register.js` | the comment that starts `/* JMBG: DDMMGGGRRBBBK` | `jmbg`, `age`, `mark`, `shake`, the submit handler |
| `scene.js` | banner "background scene" | `P`, `KEYS`, `toU32`, `pal`, `PAL`, `I`, `bg`, `bx`, `S`, `t`, `build`, `SPR`, `render`, `tick`, `sync` and its listeners |
| `edge.js` | banner "crumbling diagonal edge" | `edge` |
| `boot.js` | `let lastW=0;` | `lastW`, the ResizeObserver on body, the four start-up calls, the 15 second timer |

`ticket.js` is named so on purpose: `static/qr.js` is the third-party QR library, served on its own.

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
