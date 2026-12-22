/* ---------- races as coins; the ring shows every place, lit = free ---------- */
const races=[
  {km:'21',name:'Polumaraton',c:'#ff2e88'},
  {km:'10',name:'Trka na 10 km',c:'#00c16e'},
  {km:'42',name:'Maraton',c:'#00a8ff'}
].map(r=>({...r,day:'',start:new Date(2027,3,17),taken:0,cap:0}));
function coin(r){
  let body='',edge='',shine='';
  for(let y=0;y<32;y++)for(let x=0;x<32;x++){
    const d=Math.hypot(x+.5-16,y+.5-16);
    if(d<=10)body+=rect([x,y]);else if(d<=11.3)edge+=rect([x,y]);
    if(d>7.6&&d<=9.4&&x<15&&y<13)shine+=rect([x,y]);
  }
  const digits=textCells(r.km,10,12).map(c=>rect(c)).join('');
  let ring='';
  for(let i=0;i<r.cap;i++){
    const a=i/r.cap*Math.PI*2-Math.PI/2,x=16+14*Math.cos(a)-.6,y=16+14*Math.sin(a)-.6,free=i>=r.taken;
    ring+=`<rect x="${x.toFixed(2)}" y="${y.toFixed(2)}" width="1.2" height="1.2" fill="${free?'#fff':'var(--shade)'}"${free?` class="free" style="animation-delay:${(-i*.13).toFixed(2)}s"`:''}/>`;
  }
  return `<svg viewBox="0 0 32 32" shape-rendering="crispEdges" aria-hidden="true">
    <g fill="var(--shade)" transform="translate(1 1)">${body}${edge}</g>
    <g fill="#121826">${edge}</g><g fill="${r.c}">${body}</g><g fill="#fff" opacity=".45">${shine}</g>
    <g fill="#121826">${digits}</g><g class="ring">${ring}</g></svg>`;
}
const free=r=>r.cap-r.taken;
const closed=r=>days(r.start)<=0;
const coins=(cur)=>races.map((r,i)=>`<button class="tok" type="button" data-i="${i}" aria-pressed="${i===cur}" ${free(r)&&!closed(r)?'':'disabled'} aria-label="${r.name}, ${free(r)} slobodnih mesta">${coin(r)}</button>`).join('');
const tokens=$('tokens'),info=$('info');
let sel=-1;
function days(d){return Math.max(0,Math.ceil((d-48*3600e3-(Date.now()+skew*1e3))/864e5))}
function drawTop(){
  tokens.innerHTML=coins(sel).replaceAll(' disabled','');tokens.classList.toggle('sel',sel>=0);
  if(sel<0){info.textContent=`3 TRKE · ${races.reduce((s,r)=>s+free(r),0)} SLOBODNIH MESTA`;return}
  const r=races[sel];
  info.textContent=`${r.km} KM · ${r.day} · ${free(r)} SLOBODNO · ${closed(r)?'PRIJAVE ZATVORENE':`PRIJAVE JOŠ ${days(r.start)} D`}`;
}
function burst(el,color){
  if(still)return;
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

