// The page's decoder of the state line format against the shared vectors.
//
//   node test/page_decoder.js
//
// Runs `apply` of static/js/state.js, the module file itself (not a copy), over every case of
// test/state_vectors.txt, the file the Rust encoder (src/wire.rs) and the Python decoder
// (test/e2e.py) are checked against. The module only declares things at its top level, so it can
// be evaluated outside the browser; the functions that need the page are never called here.
// test/e2e.py runs this script when `node` is installed. Prints one line per failure and a
// summary; the exit code is 0 only if every case passes.
'use strict';
const fs = require('fs');
const path = require('path');

const root = path.join(__dirname, '..');
const source = fs.readFileSync(path.join(root, 'static', 'js', 'state.js'), 'utf8');
// A fresh copy of the module for every message. `look` reads its variables; `seed` sets the copy a
// page would hold at version N, so that a list of changes can be applied to it.
function load() {
  return new Function(source + '\nreturn {apply, entries, look: () => ({ver, cfg, skew, fin}),' +
    ' seed: (v, c, s) => { ver = v; cfg = c; skew = s; }};')();
}

// `\n`, `\t` and `\\` in the vectors stand for a line feed, a tab and a backslash.
const unescape = s => s.replace(/\\(.)/g, (_, c) => ({n: '\n', t: '\t', '\\': '\\'})[c]);
// An entry as the page keeps it: {num, r, v, n}.
const entry = (num, code, name) => ({num, r: code & 3, v: code >> 2 & 1, n: name});
const RACES = [[30, 1807945200, 120, 5], [40, 1807977600, 120, 5], [20, 1808028000, 120, 5]];
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

let wrong = 0, cases = 0, messages = 0;
let expected = [], skew = 0, changes = 0, history = [[]];
function fail(line, got) {
  wrong++;
  console.log('FAIL ' + line + '\n  got ' + JSON.stringify(got));
}
function put(e) {
  const at = expected.findIndex(x => x.num === e.num);
  if (at < 0) expected.push(e); else expected[at] = e;
}

for (const line of fs.readFileSync(path.join(root, 'test', 'state_vectors.txt'), 'utf8').split('\n')) {
  const sp = line.indexOf(' '), word = sp < 0 ? line : line.slice(0, sp);
  let rest = sp < 0 ? '' : line.slice(sp + 1);
  if (word === 'skew') {
    skew = +rest;
  } else if (word === 'put' || word === 'edit') {
    if (word === 'edit') {
      const old = +rest.slice(0, rest.indexOf(' '));
      expected = expected.filter(e => e.num !== old);
      rest = rest.slice(rest.indexOf(' ') + 1);
    }
    const [num, code] = rest.split(' ', 2);
    const name = unescape(rest.slice(num.length + code.length + 2)).replace(/[\x00-\x1f]/g, ' ');
    put(entry(+num, +code, name));
  } else if (word === 'remove') {
    expected = expected.filter(e => e.num !== +rest);
  } else if (word === 'since') {
    const n = +rest.slice(0, rest.indexOf(' ')), message = rest.slice(rest.indexOf(' ') + 1);
    messages++;
    // The copy at version N (or a stale one for a version that never was), with its races.
    const page = load();
    for (const e of n < history.length ? history[n] : [entry(999, 0, 'stale')]) page.entries.set(e.num, {...e});
    page.seed(n, RACES, skew);
    const changed = page.apply(message === '(nothing)' ? '' : unescape(message));
    const got = {...page.look(), list: [...page.entries.values()], changed};
    if (message === '(nothing)') {
      if (n !== changes || changed !== false || got.ver !== n) fail(line, got);
      continue;
    }
    const want = {ver: changes, cfg: RACES, skew, fin: false, list: expected};
    if (!same({ver: got.ver, cfg: got.cfg, skew: got.skew, fin: got.fin, list: got.list}, want) || changed !== true) fail(line, got);
  } else if (word === 'full') {
    messages++;
    const page = load();
    page.entries.set(999, entry(999, 0, 'stale'));
    page.seed(7, 'stale', 99);
    const changed = page.apply(unescape(rest));
    const got = {...page.look(), list: [...page.entries.values()]};
    if (!same(got, {ver: changes, cfg: RACES, skew, fin: false, list: expected}) || changed !== true) fail(line, got);
    cases++;
    expected = []; skew = 0; changes = 0; history = [[]];
  }
  if (word === 'put' || word === 'edit' || word === 'remove') {
    changes++;
    history.push(expected.map(e => ({...e})));
  }
}

// Beyond the vectors: what the page does with an answer it cannot read, and with a header alone.
const page = load();
if (page.apply('2' + '1' + '5\n') !== null) fail('a message of format 2 is not refused', page.look());
page.apply('113\n30,1,120,5 40,2,120,5 20,3,120,5 x9 t4\n1010A\n');
if (!same(page.look().cfg, [[30, 1, 120, 5], [40, 2, 120, 5], [20, 3, 120, 5]]) || page.look().skew !== 4) fail('an unknown config token is not skipped', page.look());
if (page.apply('104\n') !== false || page.look().ver !== 4 || page.entries.size !== 1) fail('a header alone is not "nothing new"', page.look());
if (page.apply('125\n') !== false || page.look().fin !== true) fail('FINAL is not read', page.look());

console.log(`${cases} cases, ${messages} messages, ${wrong} failures`);
process.exit(cases === 11 && wrong === 0 ? 0 : 1);
