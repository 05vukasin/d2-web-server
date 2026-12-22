/* ---------- my registrations, looked up by JMBG and e-mail ---------- */
/* The same check of an e-mail address as in the registration form. */
const MAIL=/^[^\s@]+@[^\s@]+\.[^\s@]{2,}$/;
const my=$('my'),found=$('found'),mErr=$('m-err'),me=$('me');
/* status codes from the server -> text of the tag; the code is also the tag's class */
const ST={open:'U OBRADI',locked:'ZAKLJUČANA',finished:'ZAVRŠENA'};
function openMy(){
  views('my');mErr.textContent='';found.innerHTML='';if(!dlg.open)dlg.showModal();sync();
  /* the server forgot the session while the popup was closed (static/js/acct.js) */
  if(relog){openAcct(false,relog);relog=''}
}
/* One registration, two lines. Everything that came from the server goes through esc or a number.
   The server names the race by its km ("21", "10" or "42") and the status by one of the three
   codes of ST (src/model.rs), so both are always found. */
function ticketRow(x,more=''){
  const r=races.find(r=>r.km===x.race);
  const tag=`<span class="st ${x.status}">${ST[x.status]}</span>`;
  return `<div class="tk" style="--c:${r.c}"><p><i></i><b>${+x.num}</b>${r.km} KM · MAJICA ${esc(x.shirt)}${x.vip?' · VIP':''}</p><p>${[r.day,tag].filter(Boolean).join(' · ')}</p>${more}</div>`;
}
me.addEventListener('click',()=>{burst(me,'#ff2e88');openMy()});
my.addEventListener('submit',async e=>{
  e.preventDefault();
  const j=$('m-jmbg').value.trim(),mail=$('m-mail').value.trim();
  mark('l-mjmbg',!jmbg(j));mark('l-mmail',!MAIL.test(mail));
  found.innerHTML='';
  const bad=my.querySelector('.bad input');
  if(bad)return fail(mErr,why(bad),bad);
  let res,d;
  try{res=await post('/api/lookup',{jmbg:j,email:mail});d=await res.json()}
  catch{return fail(mErr,OFFLINE+'.')}
  say(mErr,res.ok?'':errText(d.error));
  if(res.ok)found.innerHTML=d.length?d.map(x=>ticketRow(x)).join(''):'<p class="none">Nema prijava za ove podatke.</p>';
});
