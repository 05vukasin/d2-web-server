# The page's content security policy

Issue #64. The page puts server data into the document with `innerHTML` in many places, and one
function, `esc()` (`static/js/text.js`), keeps a runner's name from becoming markup. The content
security policy is the second line of defence: if a name ever slipped past `esc()` as markup, the
browser would still refuse to run it, to load anything for it, or to send what a visitor types
anywhere; and no other site may show this one in a frame. Response headers are not compressed in
HTTP/1.1, so the policy is the smallest one that still does all of that, and its cost is counted.

## The header

Sent with the two full answers of `GET /` (plain and gzip), one line, 210 B on the wire:

```
Content-Security-Policy:default-src 'none';script-src 'sha256-<44 characters>';style-src 'unsafe-inline';img-src data:;connect-src 'self';form-action 'none';frame-ancestors 'none'
```

`src/csp.rs` builds it once per process from the page the executable serves (`page_policy`, kept
in a `OnceLock`); `page_entry` in `src/assets.rs` adds it to the two 200s, which are prepared once
per change of the state, so a request still copies a pointer to finished bytes.

| directive | bytes (with its `;`) | what it allows | why the page needs it |
|---|---|---|---|
| `default-src 'none'` | 19 | nothing, for every fetch directive not named | fonts, frames, `<object>`, media, workers, manifests: the page uses none of them, so an injected `<iframe>`, `<object>` or `<video>` loads nothing |
| `script-src 'sha256-…'` | 65 | exactly one inline script, the one whose SHA-256 is named | the page is one inline script (`build.rs` joins `static/js/`); no file, no inline handler, no `eval` |
| `style-src 'unsafe-inline'` | 26 | the inline `<style>` and `style` attributes, nothing from a URL | below, "Styles" |
| `img-src data:` | 14 | images from `data:` URLs only | the icon `<link rel="icon" href="data:,">` (without it Chromium reports a violation for it, below) |
| `connect-src 'self'` | 19 | `fetch` to this site only | `/s`, `/s/<N>`, `/api/...` |
| `form-action 'none'` | 19 | no form submission by the browser | every form is sent by script (`fetch`, after `preventDefault`), so an injected `<form action="https://elsewhere">` cannot post what a visitor types |
| `frame-ancestors 'none'` | 22 + 2 (CRLF) | no site may frame the page | clickjacking: another site showing the page under its own buttons |

Plus `Content-Security-Policy:` (24 B). Sum: 24 + 184 + 2 = 210 B.

### What the page does, and which directive covers it

Every construct in `static/` that a policy can touch, as of this change:

| what | where | governed by | under this policy |
|---|---|---|---|
| the one inline `<script>` | `static/index.html` | `script-src` | allowed by its hash |
| the state slot `<script id="s0" type="text/plain">` | `static/index.html`, filled by the server | nothing | a *data block* is never run and never checked: "prepare the script element" returns at the type check (step 15) before its CSP check (step 23) [HTML] |
| the inline `<style>` | `static/index.html` (joined `static/css/`) | `style-src` | allowed by `'unsafe-inline'` |
| `style="..."` in markup set with `innerHTML` | `logo.js` (animation delay), `lookup.js` (`--c`), `ticket.js` (colour), `pixel.js` (width) | `style-src` (attributes) | allowed by `'unsafe-inline'` |
| `el.style.cssText = ...` | `form.js` (`frame`), `races.js` (`burst`) | `style-src` per MDN | allowed by `'unsafe-inline'` |
| `el.style.animationDelay`, `el.style.setProperty(...)` | `list.js` | not governed | MDN: "styles properties that are set directly on the element's style property will not be blocked" [MDN style-src] |
| `element.animate(...)` (the shake) | `register.js` | not governed | the Web Animations API is a script call, not a style source |
| inline SVG built with `innerHTML` | many | nothing | no resource is loaded |
| `<canvas>` drawing | `scene.js` | nothing | |
| `fetch('/s')`, `fetch('/api/...')` | `state.js`, `acct.js`, `list.js` | `connect-src` | `'self'` |
| the icon `data:,` | `static/index.html` | `img-src` | `data:` |
| `<a download href="data:text/plain,...">` (the receipt after a registration) | `register.js` | no fetch directive; a download is a navigation | works; checked in a browser, below |
| `<a download href="/api/account/receipt/N">` | `acct.js` | same | works; checked in a browser, below |
| `form` submit events | `register.js`, `lookup.js`, `acct.js` | `form-action` | every handler calls `preventDefault()` first, so no submission reaches the check |
| `.oninput = ...` set from script | `register.js` | not an inline handler | an event handler *property* set by script is script, not markup; only `on...=` *attributes* are inline handlers, and the page has none |

So the page needed no change in `static/` for this policy.

## Facts the policy relies on, with sources

- **A hash names the script's text, and nothing else runs.** "When generating the hash, don't
  include the `<script>` tags and note that capitalization and whitespace matter, including
  leading or trailing whitespace" [MDN script-src]. `page_policy` hashes exactly the bytes between
  `<script>` and `</script>` as the executable serves them; the page is UTF-8, which is the
  encoding the browser hashes in ("source will be converted to UTF-8 before applying any hashing
  algorithms", CSP3 §6.7.3.3).
- **A hash does not allow inline event handlers.** "Hashes apply to inline scripts and styles, but
  not event handlers"; allowing one by hash needs `'unsafe-hashes'` [MDN script-src]. So an
  injected `<img src=x onerror=...>` is refused even though `script-src` has a hash, and the page
  must not use `on...=` attributes (it does not).
- **`eval` is off.** Without `'unsafe-eval'`, `eval()`, `Function()` and string arguments to
  `setTimeout`/`setInterval` are blocked [MDN script-src]. The page uses none of them.
- **A hash or nonce in a list turns `'unsafe-inline'` off.** CSP3 §6.7.3.2, step 2.1: if an
  expression "matches the nonce-source or hash-source grammar, return 'Does Not Allow'" for
  inline behaviour. That is why `style-src` has *no* hash: a hash of the `<style>` element would
  silently forbid every `style` attribute the page builds.
- **`style-src` covers `style` attributes and `cssText`, not style properties.** "Inline style
  attributes are also blocked", and so are styles applied "by setting the `style` attribute
  directly, or by setting `cssText`"; "However, styles properties that are set directly on the
  element's `style` property will not be blocked" [MDN style-src]. CSP3 §4.2 calls the inline check
  "during handling of inline event handlers (like `onclick`) and inline `style` attributes". The
  page sets `style` attributes through `innerHTML` and uses `cssText`, so it needs
  `'unsafe-inline'` for styles; a hash cannot cover attributes whose values change.
- **`frame-ancestors` replaces `X-Frame-Options`.** CSP3 §6.4.2.2: "If a resource is delivered with
  a policy that includes a directive named frame-ancestors and whose disposition is 'enforce',
  then the X-Frame-Options header will be ignored." It does not fall back to `default-src`
  ("A policy that declares `default-src 'none'` still allows the resource to be embedded by
  anyone") and is not honoured in a `<meta>` element [MDN frame-ancestors], so it must be a
  header and must be named.
- **`form-action` and `base-uri` do not fall back to `default-src`.** CSP3 §6.4.1.1 checks only the
  directive itself, and the fallback list of §6.8.3 has no entry for either; §6.3.1.1 step 3 skips a
  policy without `base-uri`. So `form-action 'none'` has to be written out.
- **The 304 needs no policy.** On a 304 the cache "MUST update its header fields with the header
  fields provided in the 304 (Not Modified) response" (RFC 9111 §4.3.4), adding each field of the
  304 to the stored response (§3.2). Fields the 304 does not carry stay as they were stored, so
  the page the browser shows after a 304 is its stored copy with the stored policy. RFC 9110
  §15.4.5 lists the fields a 304 must repeat (Content-Location, Date, ETag, Vary, Cache-Control,
  Expires); a security policy is not among them.

Sources (read on 2026-12-22):
[MDN script-src](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/script-src),
[MDN style-src](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/style-src),
[MDN frame-ancestors](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/frame-ancestors),
[CSP3 editor's draft](https://w3c.github.io/webappsec-csp/),
[HTML, the script element](https://html.spec.whatwg.org/multipage/scripting.html) ("prepare the script element"),
[RFC 9111](https://www.rfc-editor.org/rfc/rfc9111.html), [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html).

## Styles: why `'unsafe-inline'` is enough

With `default-src 'none'` and nothing else allowing a URL, injected CSS cannot load a font, an
image from a server or a stylesheet, so it cannot send anything anywhere (the known CSS data
leaks all need a request, for example a `background: url(...)` per attribute value). What it can
still do is change how the page looks. Covering the `<style>` element by its hash
(`style-src-elem 'sha256-…'`, about 70 B more) would not close that, because an injected `style`
attribute can do the same, and the page needs attributes. So the policy does not try.

## What was left out, and what that leaves open

| left out | bytes saved | what stays open |
|---|---|---|
| `base-uri 'none'` | 17 | an injected `<base href>` could point the page's relative links elsewhere. `fetch` is still held to this site by `connect-src`, so no data goes; the receipt link `/api/account/receipt/N` would open another site's page instead of downloading. Needs an injection first, and then only misleads a click |
| `'self'` in `script-src` | 7 | nothing: no script is loaded by URL since `/qr.js` went (#78) |
| `X-Frame-Options:DENY` | 22 | browsers from before CSP level 2 (about 2015) could frame the page |
| `X-Content-Type-Options:nosniff` on the page and JSON | 32 each | nothing: their types are exact, and browsers do not sniff `text/html` or `application/json` into another type |
| `Referrer-Policy:no-referrer` | 29 | the page links nowhere and no URL holds personal data; the state questions already send no referrer (`referrer: ''`, `state.js`) |
| `Strict-Transport-Security:max-age=31536000` | 44 | set at the tunnel's edge for the public test (docs/PUBLIC-TEST.md), not by the origin |
| `report-uri` / `report-to` | ~20+ | violations are not reported to the server; the harness below catches them in the browser instead |
| `upgrade-insecure-requests`, `require-trusted-types-for 'script'` | 26, 35 | the page names no `http:` URL; Trusted Types would mean rewriting every `innerHTML` (topic front-rendering) |

Not covered by any policy: an injection that is only markup (a fake button or text) still shows.
The policy stops it from running, loading, sending or submitting; `esc()` stays the first line.

## Receipts: `X-Content-Type-Options: nosniff`

Both receipt downloads (`GET /api/mine/receipt/<num>` in `src/router.rs`,
`GET /api/account/receipt/<num>` in `src/account_api.rs`) carry `X-Content-Type-Options: nosniff`
(32 B with its CRLF). They are the only answers made of text a visitor typed (the name), sent as
`text/plain` with `Content-Disposition: attachment`. The header is a belt to those braces: the
browser must take the file as the plain text it is declared to be. They are rare answers, never
on the hot path.

## The byte cost, per response

Measured with `./scripts/dev.sh size` (headers as a client receives them):

| response | before | after | added |
|---|---|---|---|
| `GET /` 200, gzip | 197 B of headers | 407 B | 210 B (about 1 % of the 20,108 B first visit at full state) |
| `GET /` 200, plain | 174 B | 384 B | 210 B |
| `GET /` 304 | 113 B | 113 B | 0 |
| `GET /s`, `GET /s/<N>`, `/api/state`, any JSON | | | 0 |
| receipt downloads | | | 32 B |

The first visit at full state is now 20,318 B, 5,838 B over the first flight of 14,480 B (5,628
before). The executable grew by 3,096 B (`base64`, `src/csp.rs`; `./scripts/dev.sh footprint
check`). Per request nothing changed: the policy is part of the prepared answer, the hot requests
still allocate nothing and make the same 6 system calls (`./scripts/dev.sh check`).

## How it is checked

- `src/crypto.rs`, `base64_known_vectors`: RFC 4648 §10. `src/csp.rs`:
  `policy_hashes_the_inline_script`, `data_blocks_and_external_scripts_are_not_hashed`, and
  `the_page_has_one_hashed_script` (the real page: one hash, of the joined script).
- `test/e2e.py`: "the page allows only its own script" (the script cut from the served body,
  hashed in Python, found in the header), "the page may not be framed", "both page variants carry
  the same policy", "security headers cost nothing on the hot path" (the 304 of `/`, both answers
  of `/api/state`, `/s`), "the receipt is not sniffed" (both receipts).
- `./scripts/dev.sh front sync`, in a real Chromium. The test proxy (`test/front.py`) forwards the
  server's policy and adds only the hashes of the two scripts it injects; the injected script
  (`test/front_sync.js`) listens for `securitypolicyviolation` on `window` in the capture phase and
  sends every violation with the next report; any one fails that step, as does a `GET /` without
  a policy. Phases A and B (the copy of the state, when the page asks) now also run under the
  policy, and phase C walks every view with real clicks: first load with the embedded state, the
  QR view, a registration with a real press of POTVRDI, the receipt download of the done view
  (the file lands in a temporary folder and is read back), the lookup, logging in, a VIP
  registration through the account, the account's QR, receipt (downloaded from the server), edit
  and cancel icons, then in the night theme the QR view, MOJE PRIJAVE, logging out, an empty form's
  error with its shake, and cancelling from the list, and back to the light theme.
- That a violation really fails it: `FRONT_CSP_DROP=TEXT` removes TEXT from the forwarded policy.
  With `FRONT_CSP_DROP="img-src data:;"` the run exits 1 on the three first loads:
  `content security policy violations: img-src refused data () at http://127.0.0.1:<port>/:82`
  (the icon). That is also the measurement that `img-src data:` is needed. With
  `FRONT_CSP_DROP="'unsafe-inline'"` (styles from no source at all) it exits 1 with 20 of 51 steps
  failing: the `<style>` element is refused on each of the three loads (`style-src-elem refused
  inline`), and the `style` attributes the page builds, 53 times in all (`style-src-attr refused
  inline`). Chromium reports the
  two halves of `style-src` under their CSP3 names, which is also why a hash for the element alone
  would not be enough. The unchanged policy passes all 51 steps.
