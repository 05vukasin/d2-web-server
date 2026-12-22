/* ---------- participants ---------- */
let people=[];
/* The page's copy of the public state, in the terms of the line format (docs/STATE-PROTOCOL.md):
   ver is the version it holds (-1: none yet), cfg one [capacity,start,offset,vip] per race, entries
   the runners by start number in the server's order, fin: the state will not change any more.
   After the first answer the page only asks "anything new since ver?" (GET /s/<ver>): a 204 with
   no body, or just the lines that changed. */
let ver=-1,cfg=[],fin=false;
const entries=new Map();
/* Seconds the server's clock is moved by (FAKE_NOW, testing only); 0 on the real clock. */
let skew=0;
/* Does this device hold registrations of its own (a cookie for /api/mine)? Only when it has made
   one here: localStorage says '1', or this tab registered (kept in memory too, for browsers that
   block storage). A device that never registered never asks /api/mine, so a first visit is one
   request (#71). */
let mineHere=false;
const hasMine={
  get(){if(mineHere)return true;try{return localStorage.getItem('mine')==='1'}catch{return false}},
  set(v){mineHere=v;try{localStorage.setItem('mine',v?'1':'0')}catch{}}
};
/* Applies one message to the copy. Returns true if it reset the copy or touched a runner, false
   for "nothing new" (an empty body, or a header alone), null for a format this page does not know.
   test/page_decoder.js runs this very function over every case of test/state_vectors.txt. */
function apply(t){
  if(!t)return false;
  if(t[0]!=='1')return null;
  const L=t.split('\n'),f=+t[1];let i=1,hit=f&1;
  /* RESET: forget the copy; the config line follows. A token that starts with a letter is not a
     race: t<seconds> is the test clock, any other is skipped. Fields of a race beyond the fourth
     are ignored. */
  if(hit){
    entries.clear();cfg=[];skew=0;
    for(const w of L[i++].split(' '))if(w[0]==='t')skew=+w.slice(1);else if(/^\d/.test(w))cfg.push(w.split(',').map(Number));
  }
  /* The last element of the split is the empty string after the final line feed. */
  for(;i<L.length-1;i++){
    /* "-NNN" removes; "NNN" + code + name puts. Map.set keeps the place of a number it already
       holds and adds a new one at the end, which is exactly the server's order. */
    const l=L[i],d=+(l[0]==='-'),n=+l.slice(d,d+3);
    if(d)entries.delete(n);else entries.set(n,{num:n,r:l[3]&3,v:l[3]>>2&1,n:l.slice(4)});
    hit=1;
  }
  ver=+L[0].slice(2);fin=(f&2)>0;
  return hit>0;
}
/* Asks for what changed and redraws if something did. Own registrations are fetched only if this
   device has some (hasMine), and only after a change. `again`: right after the
   visitor's own action (register, cancel, log in or out). Then the question goes past the browser's
   cache, which may hold a 5 s old "nothing new", and the page redraws and refetches its own
   registrations even if nothing public changed. Every answer plans the next question (plan).
   No Referer: the server never reads it, and it is the one request header the page can drop. */
async function ask(again){
  if(fin)return;
  /* The next question is planned before this one is sent (CAP; the answer replaces it), so a
     request that never returns cannot stop the page from asking. */
  asked=Date.now();later(CAP);
  try{
    const v=ver,e=$('s0'),get=u=>fetch(u,{referrer:'',cache:again?'no-cache':'default'}).then(r=>{if(!r.ok)throw r;return r.text()});
    /* The first answer is the state embedded in the page (#71, docs/PAGE.md) when the slot has
       text, else GET /s. */
    const t=v<0?e&&e.textContent||await get('/s'):await get('/s/'+v);
    /* Two questions can be under way at once (the timer and a registration). An answer of changes
       fits only the version it was asked from: if the other one moved the copy meanwhile, drop it. */
    const ch=ver===v?apply(t):false;
    if(ch===null){info.textContent='OSVEŽI STRANICU';fin=true;return later()}
    if(!ch&&!again)return plan();
    const own=hasMine.get()?await fetch('/api/mine').then(r=>r.json()):[];
    hasMine.set(own.length>0);
    await fetchAcct();
    /* Owned through the cookie or through the account; the cookie wins, because only that one
       can be cancelled from the list (acct marks the others). */
    const m=new Map(acctRegs.map(x=>[x.num,{...x,acct:1}]));own.forEach(x=>m.set(x.num,x));
    /* the day as Belgrade sees it: the start moved by the offset, read as if it were UTC */
    races.forEach((r,i)=>{const c=cfg[i];Object.assign(r,{taken:0,cap:c[0],vcap:c[3]||0,vtaken:0,start:new Date(c[1]*1e3),day:when(new Date((c[1]+c[2]*60)*1e3).toISOString().slice(0,16))})});
    /* taken counts the regular places of a race, vtaken its VIP places (code bit 2) */
    people=[...entries.values()].map(p=>{races[p.r][p.v?'vtaken':'taken']++;const x=m.get(p.num);return x?{...p,mine:true,acct:x.acct,fee:x.fee,size:x.shirt,ref:x.ref,qr:x.qr}:p});
    drawTop();show();setGo();drawMy();if(dlg.open&&!form.hidden)drawPick();
    plan(1);
  }catch{info.textContent='NEMA VEZE SA SERVEROM';plan()}
}
/* ---------- when to ask (docs/STATE-PROTOCOL.md, "When the page asks") ---------- */
/* BASE: the wait after a change, the 15 s the page always waited before #40. Every answer with
   nothing new (or an error) doubles it, up to CAP. FRESH: a question younger than this is fresh
   enough for a visitor who just came back. */
const BASE=15e3,CAP=3e5,FRESH=5e3;
/* wait: the current wait before the jitter; poll: the one pending timer; due: when it fires;
   asked: when the last question was sent (all times Date.now) */
let wait=BASE,poll=0,due=0,asked=0;
/* The only place that sets the timer: the old one is always cleared first, and nothing is
   planned for a hidden tab or after fin. */
function later(ms){clearTimeout(poll);due=Date.now()+ms;poll=fin||document.hidden?0:setTimeout(ask,ms)}
/* After an answer: BASE if it changed something (ch), otherwise twice the wait, at most CAP; CAP
   at once while no open race has a free place. The jitter, 0.5 to 1.5 times the wait, keeps a
   crowd of pages from asking in the same second. */
function plan(ch){
  wait=ch?BASE:Math.min(wait*2,CAP);
  if(ver>=0&&!races.some(r=>free(r)>0&&!closed(r)))wait=CAP;
  later(wait*(.5+Math.random()));
}
/* The visitor is back: the tab became visible, the popup opened or closed, the first screen came
   or went (all three through sync in clock.js), the page came back from the back-forward cache
   or the device came online (boot.js). The back-off starts again from BASE, and the page asks
   now unless its last question is younger than FRESH. A hidden tab only drops its timer. */
function wake(){
  if(document.hidden)return later();
  wait=BASE;
  Date.now()-asked>FRESH?ask():plan(1);
}
/* A touch or a key: somebody is here, but that alone never sends a question, so typing a name
   does not ask once per letter. The back-off starts again from BASE, and a timer further away
   than a new jittered BASE is brought forward to it. A touch only ever brings the timer
   forward, never pushes it back. */
function here(){
  wait=BASE;
  const ms=BASE*(.5+Math.random());
  if(poll&&due-Date.now()>ms)later(ms);
}
const post=(url,data)=>fetch(url,{method:'POST',body:new URLSearchParams(data)});
