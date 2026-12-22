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
const hasMine={
  get(){try{return localStorage.getItem('mine')!=='0'}catch{return true}},
  set(v){try{localStorage.setItem('mine',v?'1':'0')}catch{}}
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
   device has some (or we do not know yet), and only after a change. `again`: right after the
   visitor's own action (register, cancel, log in or out). Then the question goes past the browser's
   cache, which may hold a 5 s old "nothing new", and the page redraws and refetches its own
   registrations even if nothing public changed. */
async function ask(again){
  if(fin)return;
  try{
    const v=ver,e=$('s0'),get=u=>fetch(u,again?{cache:'no-cache'}:{}).then(r=>{if(!r.ok)throw r;return r.text()});
    /* The state embedded in the page (#71), when there is one, else GET /s. */
    const t=v<0?e&&e.textContent||await get('/s'):await get('/s/'+v);
    /* Two questions can be under way at once (the timer and a registration). An answer of changes
       fits only the version it was asked from: if the other one moved the copy meanwhile, drop it. */
    const ch=ver===v?apply(t):false;
    if(ch===null){info.textContent='OSVEŽI STRANICU';fin=true;return}
    if(!ch&&!again)return;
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
  }catch{info.textContent='NEMA VEZE SA SERVEROM'}
}
const post=(url,data)=>fetch(url,{method:'POST',body:new URLSearchParams(data)});
