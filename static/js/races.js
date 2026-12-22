/* ---------- races as coins; the ring shows every place, lit = free ---------- */
/* After the regular places the ring has the race's VIP places (vcap), yellow while free. */
const races=[
  {km:'21',name:'Polumaraton',c:'#ff2e88'},
  {km:'10',name:'Trka na 10 km',c:'#00c16e'},
  {km:'42',name:'Maraton',c:'#00a8ff'}
].map(r=>({...r,day:'',start:new Date(2027,3,17),taken:0,cap:0,vtaken:0,vcap:0}));
/* The picture of a coin never changes, only its ring. Each layer of cells is one path, computed
   once and shared by all six coins; the pad keeps the overlap the single rectangles had. */
const disc=f=>{const m=new Uint8Array(1024);for(let y=0;y<32;y++)for(let x=0;x<32;x++)m[y*32+x]=f(Math.hypot(x+.5-16,y+.5-16),x,y);return runs(m,32,32,0,0,.02)};
const COIN={both:disc(d=>d<=11.3),edge:disc(d=>d>10&&d<=11.3),body:disc(d=>d<=10),shine:disc((d,x,y)=>d>7.6&&d<=9.4&&x<15&&y<13)};
/* A coin is built once: 13 elements. The ring is five paths: taken places, free places, free
   places dim at this beat, and the same two for the VIP places. Updates only set attributes,
   so a button under a finger or with keyboard focus is never replaced. */
function makeCoin(r,i){
  const b=document.createElement('button');b.className='tok';b.type='button';b.dataset.i=i;
  b.innerHTML=`<svg viewBox="0 0 32 32" shape-rendering="crispEdges" aria-hidden="true">
    <path d="${COIN.both}" fill="var(--shade)" transform="translate(1 1)"/><path d="${COIN.edge}" fill="#121826"/>
    <path d="${COIN.body}" fill="${r.c}"/><path d="${COIN.shine}" fill="#fff" opacity=".45"/>
    <path d="${cellPath(textCells(r.km,10,12),32,32)}" fill="#121826"/>
    <g class="ring"><path fill="var(--shade)"/><path fill="#fff"/><path fill="#fff" opacity=".3"/><path fill="#ffd400"/><path fill="#ffd400" opacity=".3"/></g></svg>`;
  return {b,r,ring:[...b.querySelector('g').children]};
}
/* One square per place. A free dot is dim for 3 of every 14 beats, one beat after its
   neighbour: a dim spot that travels around the ring. With reduced motion every free dot is lit.
   A path is written only when it changed, so a full ring or a stopped clock costs nothing. */
function drawRing(c){
  const {cap,taken,vcap,vtaken}=c.r,n=cap+vcap,d=['','','','',''],tw=!still();
  for(let i=0;i<n;i++){
    const v=i>=cap,a=i/n*Math.PI*2-Math.PI/2,f=v?i-cap>=vtaken:i>=taken;
    d[f?(v?3:1)+(tw&&(i+t)%14<3):0]+=`M${(16+14*Math.cos(a)-.6).toFixed(2)} ${(16+14*Math.sin(a)-.6).toFixed(2)}h1.2v1.2h-1.2z`;
  }
  c.ring.forEach((p,k)=>{if(p.getAttribute('d')!==d[k])p.setAttribute('d',d[k])});
}
const free=r=>r.cap-r.taken,vfree=r=>r.vcap-r.vtaken,sum=f=>races.reduce((s,r)=>s+f(r),0);
const closed=r=>days(r.start)<=0;
/* Draws a row of coins into el (#tokens or #pick). The row's coins are made the first time it is
   drawn and kept in el.cs. cur: the pressed coin; ok(r,i): may this coin be pressed? Each row has
   its own rule (form.js). */
function coins(el,cur,ok){
  if(!el.cs){el.cs=races.map(makeCoin);el.append(...el.cs.map(c=>c.b))}
  el.cs.forEach((c,i)=>{
    const r=c.r;c.b.setAttribute('aria-pressed',i===cur);c.b.disabled=!ok(r,i);
    c.b.setAttribute('aria-label',closed(r)?r.name+', prijave zatvorene':`${r.name}, ${free(r)} slobodnih mesta, ${vfree(r)} VIP`);drawRing(c);
  });
}
/* the twinkle runs on the clock; the popup's coins only while its form is shown */
const twinkle=()=>{tokens.cs.forEach(drawRing);if(dlg.open&&!form.hidden)pick.cs?.forEach(drawRing)};
beats.push(twinkle);
calm.addEventListener('change',twinkle);
const tokens=$('tokens'),info=$('info');
let sel=-1;
function days(d){return Math.max(0,Math.ceil((d-48*3600e3-(Date.now()+skew*1e3))/864e5))}
/* #info is a status line that a screen reader reads out when it changes: written only when the
   text is new, so a refresh that changes nothing says nothing. */
function drawTop(){
  coins(tokens,sel,()=>1);tokens.classList.toggle('sel',sel>=0);
  const r=races[sel],s=r?`${r.km} KM · ${r.day} · ${free(r)} SLOBODNO · ${vfree(r)} VIP · ${closed(r)?'PRIJAVE ZATVORENE':`PRIJAVE JOŠ ${days(r.start)} D`}`:`3 TRKE · ${sum(free)} SLOBODNIH MESTA · ${sum(vfree)} VIP`;
  if(info.textContent!==s)info.textContent=s;
}
function burst(el,color){
  if(still())return;
  const b=el.getBoundingClientRect(),cx=b.left+b.width/2,cy=b.top+b.height/2,host=el.closest('dialog')||document.body;
  for(let i=0;i<12;i++){
    const s=document.createElement('i'),a=Math.random()*Math.PI*2,d=40+Math.random()*50;
    s.className='spark';s.style.cssText=`left:${cx}px;top:${cy}px;background:${i%3?color:'#fff'};--x:${Math.cos(a)*d|0}px;--y:${Math.sin(a)*d|0}px`;
    host.append(s);s.addEventListener('animationend',()=>s.remove());
  }
}
tokens.addEventListener('click',e=>{
  const t=e.target.closest('.tok');if(!t)return;
  const i=+t.dataset.i;sel=sel===i?-1:i;
  drawTop();if(sel>=0)burst(tokens.children[sel],races[sel].c);show();
});

