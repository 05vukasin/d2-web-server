// Simulated visitors for the public test (docs/PUBLIC-TEST.md, part 2). Started only by
// deploy/online-test/run.sh, which checks the address and the profile first.
//
// Read-only: no POST, ever. A third-party machine must not change the public state, and form
// data does not belong in a cloud service. No host name is written here: BASE_URL comes from run.sh.
//
// A visitor does what the page does (static/js/state.js, docs/STATE-PROTOCOL.md "When the page
// asks"): one GET / (the state is embedded in it, docs/PAGE.md), then GET /s/<version> after
// 7.5 to 22.5 s, and after every "nothing new" (204) twice as long, up to 300 s.
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter } from 'k6/metrics';

const BASE = __ENV.BASE_URL;
const PROFILE = __ENV.PROFILE || 'smoke';
const PEAK = Number(__ENV.PEAK_RATE || 20);      // arrivals per second at the top; run.sh derives it from the uplink
const VISIT_S = 120;                             // how long one visitor keeps the tab open
const HEADERS = { 'Accept-Encoding': 'gzip, deflate, br, zstd' };  // what a browser sends

// Who answered a failure: our server's rate limit (its body is {"error":"rate_limited"}), or
// something on the way (Cloudflare or the tunnel). docs/PUBLIC-TEST.md, "Which link gave out".
const ourLimit = new Counter('d2_rate_limited');
const pathError = new Counter('d2_path_error');

const profiles = {
  // 10 visitors for 2 minutes, about 0.3 requests per second. The only profile for a quick tunnel.
  smoke: { visitors: { executor: 'constant-vus', vus: 10, duration: '2m', exec: 'visitor' } },
  // Up to 100 visitors with the tab open, about 3 requests per second at the top: a busy
  // registration day. Needs the named tunnel on the owner's own domain.
  visitors: { visitors: { executor: 'ramping-vus', startVUs: 0, exec: 'visitor', stages: [
    { duration: '1m', target: 100 }, { duration: '3m', target: 100 }, { duration: '30s', target: 0 }] } },
  // New visitors arriving at a fixed rate, each loading the page once, in steps of a quarter, a
  // half and all of PEAK, each held 30 s: the step where latency climbs or errors begin names the
  // limit. Needs the named tunnel; PEAK is at most 100 and keeps the uplink half free.
  arrivals: { arrivals: { executor: 'ramping-arrival-rate', startRate: 0, timeUnit: '1s', exec: 'firstVisit',
    preAllocatedVUs: Math.min(100, PEAK), maxVUs: 100, stages: [
      { duration: '30s', target: Math.ceil(PEAK / 4) }, { duration: '30s', target: Math.ceil(PEAK / 4) },
      { duration: '30s', target: Math.ceil(PEAK / 2) }, { duration: '30s', target: Math.ceil(PEAK / 2) },
      { duration: '30s', target: PEAK }, { duration: '30s', target: PEAK }, { duration: '10s', target: 0 }] } },
};
if (!BASE || !profiles[PROFILE]) throw new Error('start this through deploy/online-test/run.sh');
for (const s of Object.values(profiles[PROFILE])) { s.gracefulStop = '5s'; if (s.executor === 'ramping-vus') s.gracefulRampDown = '5s'; }

export const options = {
  scenarios: profiles[PROFILE],
  // More than 5 % failed requests stop the test by itself (in the cloud within about 60 s).
  thresholds: { http_req_failed: [{ threshold: 'rate<0.05', abortOnFail: true, delayAbortEval: '20s' }] },
  // Frankfurt is the closest load zone to Belgrade; only `cloud run` reads this.
  cloud: { name: `d2 ${PROFILE}`, distribution: { fra: { loadZone: 'amazon:de:frankfurt', percent: 100 } } },
};

function get(path, name) {
  const r = http.get(`${BASE}${path}`, { headers: HEADERS, tags: { name } });
  if (r.status === 429 && String(r.body).includes('rate_limited')) ourLimit.add(1);
  else if (r.status === 0 || r.status >= 400) pathError.add(1);
  return r;
}

// The version a message is at: its first line is "1", one flag digit, then the version.
function versionOf(text) { const m = /^1\d(\d+)\n/.exec(text || ''); return m ? Number(m[1]) : -1; }

// Load the page and return the version of the state embedded in it, or ask GET /s as the page
// does when the slot is empty.
function openPage() {
  const r = get('/', 'page');
  check(r, { 'page is 200': (x) => x.status === 200 });
  const m = /id="s0"[^>]*>(1\d\d+\n)/.exec(String(r.body || ''));
  if (m) return versionOf(m[1]);
  const s = get('/s', 'state');
  return s.status === 200 ? versionOf(String(s.body)) : -1;
}

export function firstVisit() { openPage(); }

export function visitor() {
  let ver = openPage(), wait = 15, spent = 0;
  for (;;) {
    const pause = wait * (0.5 + Math.random());
    if (ver < 0 || spent + pause > VISIT_S) break;
    sleep(pause); spent += pause;
    const r = get(`/s/${ver}`, 'poll');
    check(r, { 'poll is 200 or 204': (x) => x.status === 200 || x.status === 204 });
    if (r.status === 200) { ver = Math.max(ver, versionOf(String(r.body))); wait = 15; } else wait = Math.min(wait * 2, 300);
  }
  if (VISIT_S > spent) sleep(VISIT_S - spent);   // the tab stays open to the end of the visit
}
