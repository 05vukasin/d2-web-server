/* ---------- races as coins; the ring shows every place, lit = free ---------- */
/* After the regular places the ring has the race's VIP places (vcap), yellow while free. */
const races=[
  {km:'21',name:'Polumaraton',c:'#ff2e88'},
  {km:'10',name:'Trka na 10 km',c:'#00c16e'},
  {km:'42',name:'Maraton',c:'#00a8ff'}
].map(r=>({...r,day:'',start:new Date(2027,3,17),taken:0,cap:0,vtaken:0,vcap:0}));
function coin(r){
  let body='',edge='',shine='';
  for(let y=0;y<32;y++)for(let x=0;x<32;x++){
    const d=Math.hypot(x+.5-16,y+.5-16);
    if(d<=10)body+=rect([x,y]);else if(d<=11.3)edge+=rect([x,y]);
    if(d>7.6&&d<=9.4&&x<15&&y<13)shine+=rect([x,y]);
  }
  const digits=textCells(r.km,10,12).map(c=>rect(c)).join('');
  let ring='';const n=r.cap+r.vcap;
  for(let i=0;i<n;i++){
    const v=i>=r.cap,a=i/n*Math.PI*2-Math.PI/2,x=16+14*Math.cos(a)-.6,y=16+14*Math.sin(a)-.6,free=v?i-r.cap>=r.vtaken:i>=r.taken;
    ring+=`<rect x="${x.toFixed(2)}" y="${y.toFixed(2)}" width="1.2" height="1.2" fill="${free?v?'#ffd400':'#fff':'var(--shade)'}"${free?` class="free" style="animation-delay:${(-i*.13).toFixed(2)}s"`:''}/>`;
  }
  return `<svg viewBox="0 0 32 32" shape-rendering="crispEdges" aria-hidden="true">
    <g fill="var(--shade)" transform="translate(1 1)">${body}${edge}</g>
    <g fill="#121826">${edge}</g><g fill="${r.c}">${body}</g><g fill="#fff" opacity=".45">${shine}</g>
    <g fill="#121826">${digits}</g><g class="ring">${ring}</g></svg>`;
}
const free=r=>r.cap-r.taken,vfree=r=>r.vcap-r.vtaken,sum=f=>races.reduce((s,r)=>s+f(r),0);
const closed=r=>days(r.start)<=0;
/* ok(r,i): may this coin be pressed? Each row of coins has its own rule (form.js). */
const coins=(cur,ok)=>races.map((r,i)=>`<button class="tok" type="button" data-i="${i}" aria-pressed="${i===cur}" ${ok(r,i)?'':'disabled'} aria-label="${r.name}, ${free(r)} slobodnih mesta, ${vfree(r)} VIP">${coin(r)}</button>`).join('');
const tokens=$('tokens'),info=$('info');
let sel=-1;
function days(d){return Math.max(0,Math.ceil((d-48*3600e3-(Date.now()+skew*1e3))/864e5))}
function drawTop(){
  tokens.innerHTML=coins(sel,()=>1);tokens.classList.toggle('sel',sel>=0);
  if(sel<0){info.textContent=`3 TRKE · ${sum(free)} SLOBODNIH MESTA · ${sum(vfree)} VIP`;return}
  const r=races[sel];
  info.textContent=`${r.km} KM · ${r.day} · ${free(r)} SLOBODNO · ${vfree(r)} VIP · ${closed(r)?'PRIJAVE ZATVORENE':`PRIJAVE JOŠ ${days(r.start)} D`}`;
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

