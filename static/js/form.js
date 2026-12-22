/* ---------- popup form ---------- */
const dlg=$('dlg'),form=$('form'),done=$('done'),qrv=$('qrv'),pick=$('pick'),sizes=$('sizes'),err=$('err');
let race=-1,size='';
const go=$('go'),submit=$('submit');
const mineList=()=>people.filter(p=>p.mine);
/* the button is rebuilt only when its label changes */
let goLabel='';
function setGo(){const m=mineList().length>0,l=m?'MOJ QR':'PRIJAVA';if(l===goLabel)return;goLabel=l;go.innerHTML=pixelButton(l,m?'#ffd400':'#ff2e88',5);go.setAttribute('aria-label',m?'Moj QR kod':'Prijava')}
setGo();
submit.innerHTML=pixelButton('POTVRDI','#ffd400',9);
sizes.innerHTML=['S','M','L','XL'].map(s=>`<button type="button" class="chip px" aria-pressed="false">${s}</button>`).join('');
function drawPick(){pick.innerHTML=coins(race);pick.classList.toggle('has',race>=0)}
pick.addEventListener('click',e=>{const t=e.target.closest('.tok');if(!t)return;race=+t.dataset.i;drawPick();burst(pick.children[race],races[race].c)});
sizes.addEventListener('click',e=>{const b=e.target.closest('.chip');if(!b)return;size=b.textContent;
  sizes.querySelectorAll('.chip').forEach(c=>c.setAttribute('aria-pressed',String(c===b)))});
function frame(){
  if(!dlg.open)return;
  const cell=innerWidth<700?5:6,wc=Math.floor(dlg.offsetWidth/cell),hc=Math.floor(dlg.offsetHeight/cell);
  const s=shape(wc,hc,23+hc,(x,y)=>!((x<2||x>=wc-2)&&(y<2||y>=hc-2))&&!((x<1||x>=wc-1)&&(y<3||y>=hc-3)));
  const el=$('shape');el.style.cssText=`left:${-s.m*cell}px;top:${-s.m*cell}px`;
  el.innerHTML=svgShape(s,{fill:'var(--card)',line:'var(--ink)',shadow:'var(--pink)',deb:'var(--pink)',size:`width="${s.W*cell}" height="${s.H*cell}"`});
}
new ResizeObserver(frame).observe(dlg);
function views(v){form.hidden=v!=='form';done.hidden=v!=='done';qrv.hidden=v!=='qr';my.hidden=v!=='my';auth.hidden=v!=='acct'}
/* Logged in: the server takes name, JMBG and e-mail from the account, so only race and shirt are asked. */
function openForm(){
  race=sel;drawPick();err.textContent='';views('form');
  for(const id of['l-name','l-jmbg','l-mail'])$(id).hidden=!!acct;
  $('who').hidden=!acct;if(acct)$('who').textContent='PRIJAVLJEN: '+acct.name.toUpperCase();
}
