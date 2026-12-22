/* ---------- popup form ---------- */
const dlg=$('dlg'),form=$('form'),done=$('done'),qrv=$('qrv'),pick=$('pick'),sizes=$('sizes'),packs=$('packs'),err=$('err');
/* vip: the package chip, 0 OBIČAN or 1 VIP (logged in only) */
let race=-1,size='',vip=0;
/* editing: the account registration this form changes, or undefined for a new one. fixed: it was
   opened with IZMENI; otherwise choose() may pick or drop it with each race. */
let editing,fixed;
const go=$('go'),submit=$('submit');
const mineList=()=>people.filter(p=>p.mine);
/* the button is rebuilt only when its label changes */
let goLabel='';
function setGo(){const m=mineList().length>0,l=m?'MOJ QR':'PRIJAVA';if(l===goLabel)return;goLabel=l;go.innerHTML=pixelButton(l,m?'#ffd400':'#ff2e88',5);go.setAttribute('aria-label',m?'Moj QR kod':'Prijava')}
setGo();
submit.innerHTML=pixelButton('POTVRDI','#ffd400',9);
const chips=a=>a.map(s=>`<button type="button" class="chip px" aria-pressed="false">${s}</button>`).join('');
sizes.innerHTML=chips(['S','M','L','XL']);packs.innerHTML=chips(['OBIČAN','VIP']);
/* an account registration's race (it names the race by km) as an index into races */
const at=x=>races.findIndex(r=>r.km===x.race);
/* "SUB 17.04.2027" of race i: the day, for the rule "one registration per day" */
const day=i=>races[i]?.day.slice(0,14);
/* The coins the server would accept: for a change, the current race or an open race with a free
   place in the registration's own pool; for a new one, an open race with a regular place, or with
   any place when logged in. */
const usable=(r,i)=>fixed?i===at(editing)||!closed(r)&&(editing.vip?vfree(r):free(r)):!closed(r)&&(free(r)||acct&&vfree(r));
function drawPick(){
  coins(pick,race,usable);pick.classList.toggle('has',race>=0);
  /* a package chip is disabled while the race has no free place in that pool; the choice moves
     to the other one, so a missing choice cannot happen */
  const r=races[race];if(r&&!(vip?vfree(r):free(r)))vip=+!vip;
  packs.hidden=!acct||editing;
  [...packs.children].forEach((c,i)=>{c.disabled=r&&!(i?vfree(r):free(r));c.setAttribute('aria-pressed',i===vip)});
}
pick.addEventListener('click',e=>{const t=e.target.closest('.tok');if(!t)return;choose(+t.dataset.i);burst(pick.children[race],races[race].c)});
function setSize(s){size=s;sizes.querySelectorAll('.chip').forEach(c=>c.setAttribute('aria-pressed',c.textContent===s))}
sizes.addEventListener('click',e=>{const b=e.target.closest('.chip');if(b)setSize(b.textContent)});
packs.addEventListener('click',e=>{const b=e.target.closest('.chip');if(b){vip=+(b===packs.lastChild);drawPick()}});
/* The popup's crumbling frame. It depends only on the popup's size in cells and on the cell size,
   so it is drawn again only when one of them changed. Only the two ResizeObservers call it (below
   and in boot.js, where the cell size changes at 700 px of width while the popup may keep its
   width). A ResizeObserver runs after layout and before paint, so a view that changes the popup's
   size is painted together with its new frame. Closing keeps the drawing (the element is only
   hidden), and a change of theme reaches it through style variables. */
let framed='';
function frame(){
  if(!dlg.open)return;
  const cell=innerWidth<700?5:6,wc=Math.floor(dlg.offsetWidth/cell),hc=Math.floor(dlg.offsetHeight/cell);
  const key=cell+' '+wc+' '+hc;
  if(key===framed)return;
  framed=key;
  const s=shape(wc,hc,23+hc,(x,y)=>!((x<2||x>=wc-2)&&(y<2||y>=hc-2))&&!((x<1||x>=wc-1)&&(y<3||y>=hc-3)));
  const el=$('shape');el.style.cssText=`left:${-s.m*cell}px;top:${-s.m*cell}px`;
  el.innerHTML=svgShape(s,{fill:'var(--card)',line:'var(--ink)',shadow:'var(--pink)',deb:'var(--pink)',size:`width="${s.W*cell}" height="${s.H*cell}"`});
}
new ResizeObserver(frame).observe(dlg);
/* A status line reads text out; emptied first, so that the same sentence is read again. */
const say=(el,text)=>{el.textContent='';requestAnimationFrame(()=>el.textContent=text)};
/* The popup is named after its view. A new view moves focus to the popup itself, because the
   button that was pressed may have been hidden with the old view, and focus on a hidden element
   is lost. text: what #say reads out. */
const NAMES={form:'Prijava na trku',done:'Prijava je uspela',qr:'Moj QR kod',my:'Moje prijave'};
function views(v,text=''){
  form.hidden=v!=='form';done.hidden=v!=='done';qrv.hidden=v!=='qr';my.hidden=v!=='my';auth.hidden=v!=='acct';
  dlg.setAttribute('aria-label',NAMES[v]||(mode?'Novi nalog':'Ulaz'));
  if(dlg.open)dlg.focus();
  say($('say'),text);
}
/* Logged in: the server takes name, JMBG and e-mail from the account, so only race and shirt are
   asked. x: the account registration to change (IZMENI), with its race and shirt chosen. */
function openForm(x){
  editing=x;fixed=!!x;vip=0;err.textContent='';views('form');
  if(x)setSize(x.shirt);
  for(const id of['l-name','l-jmbg','l-mail'])$(id).hidden=!!acct;
  choose(x?at(x):sel);
}
/* One registration per day: when a logged-in visitor picks a race on a day that already holds
   an open registration of theirs, the form becomes the change of that registration, says why on
   the error line, and moves it to the picked race, instead of a new one the server would refuse. */
function choose(i){
  race=i;
  if(acct&&!fixed){editing=acctRegs.find(x=>x.status==='open'&&day(at(x))===day(i));err.textContent=editing?ERR.day_taken:''}
  const w=$('who');w.hidden=!acct;
  if(acct)w.textContent=editing?`IZMENA PRIJAVE ${editing.num}${editing.vip?' · VIP':''}`:'PRIJAVLJEN: '+acct.name.toUpperCase();
  drawPick();
}
