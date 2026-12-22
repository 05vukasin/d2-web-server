/* JMBG: DDMMGGGRRBBBK, K = 11 - weighted sum mod 11 (10 and 11 become 0) */
function jmbg(v){
  if(!/^\d{13}$/.test(v))return null;
  const d=[...v].map(Number),w=[7,6,5,4,3,2,7,6,5,4,3,2];
  let k=11-w.reduce((s,x,i)=>s+x*d[i],0)%11;if(k>9)k=0;
  if(k!==d[12])return null;
  const dd=+v.slice(0,2),mm=+v.slice(2,4),yyy=+v.slice(4,7),y=yyy>=900?1000+yyy:2000+yyy,b=new Date(y,mm-1,dd);
  return b.getMonth()===mm-1&&b.getDate()===dd?b:null;
}
const age=(b,on)=>on.getFullYear()-b.getFullYear()-((on.getMonth()<b.getMonth()||(on.getMonth()===b.getMonth()&&on.getDate()<b.getDate()))?1:0);
/* A bad field: its label turns pink, and its input says so to a screen reader. */
const mark=(id,bad)=>{const l=$(id);l.classList.toggle('bad',bad);l.lastChild.setAttribute('aria-invalid',bad)};
/* What is wrong with a marked input, told by its kind: e-mail, digits (JMBG), password, user name, name. */
const why=i=>i.type==='email'?ERR.bad_email:i.inputMode?ERR.bad_jmbg:i.type==='password'?ERR.bad_password:i.id==='a-u'?ERR.bad_username:'Unesi ime i prezime.';
/* Every failure of a form: the message is read out even when it repeats (say), focus goes to
   what must be fixed (f), and the button b shakes. */
function fail(e,msg,f,b){say(e,msg);f?.focus();if(b)shake(b)}
/* the field a rejection of the server is about */
const FIELD={name_mismatch:'l-name',unknown_citizen:'l-jmbg',bad_jmbg:'l-jmbg',bad_email:'l-mail'};
/* A pasted JMBG often brings a space or a quote. A length limit on the field would cut the last
   digit off instead, so the field has none: keep the digits, at most 13, as the visitor types. */
for(const id of['f-jmbg','m-jmbg','a-j'])$(id).oninput=e=>{const t=e.target,v=t.value.replace(/\D/g,'').slice(0,13);if(v!==t.value)t.value=v};
const shake=b=>still()||b.animate([{transform:'translateX(-6px)'},{transform:'translateX(6px)'},{transform:'none'}],{duration:240,easing:'steps(3)'});
form.addEventListener('submit',async e=>{
  e.preventDefault();
  const name=$('f-name').value.trim(),j=$('f-jmbg').value.trim(),mail=$('f-mail').value.trim(),born=jmbg(j);
  mark('l-name',!acct&&name.split(/\s+/).length<2);mark('l-jmbg',!acct&&!born);mark('l-mail',!acct&&!MAIL.test(mail));
  /* the first failing check, in the order of the form: race, shirt, then the fields */
  const bad=form.querySelector('.bad input'),msg=race<0?ERR.bad_race:!size?'Izaberi majicu.':bad&&why(bad);
  if(msg)return fail(err,msg,race<0?pick.querySelector(':enabled'):!size?sizes.firstChild:bad,submit);
  err.textContent='';
  let res,d;
  /* three requests: change an account registration, a new one on the account, a guest's */
  const rs={race:races[race].km,shirt:size},v=editing?editing.vip:acct&&vip;
  try{res=await post(editing?'/api/account/reg/edit':acct?'/api/account/reg':'/api/register',
    editing?{num:editing.num,...rs}:acct?{...rs,package:vip?'vip':''}:{name,jmbg:j,email:mail,...rs});d=await res.json()}
  catch{return fail(err,'Nema veze sa serverom.',0,submit)}
  if(res.status===401){gone(ERR.no_session);return}
  if(!res.ok){const f=FIELD[d.error];if(f)mark(f,true);return fail(err,v&&d.error==='full'?'Nema više slobodnih VIP mesta.':errText(d.error),f&&$(f).lastChild,submit)}
  /* The answer is everything the page needs: the registration with its QR matrix goes to the
     visitor's own ones, and into the copy of the state at version d.v (own, state.js). An edit
     to another race takes the old number out and puts the new one at the end, as the server's
     list does; an edit of the shirt alone changes nothing public. An edited registration is
     the account's from then on (an old cookie no longer names it after a move). */
  const p=d.registration,r=races[race],old=editing&&editing.num,moved=!editing||p.num!==old;fresh=p.num;
  if(!acct)held.set(p.num,p);
  else if(editing){held.delete(old);acctRegs=moved?[...acctRegs.filter(x=>x.num!==old),p]:acctRegs.map(x=>x.num===old?p:x)}
  else acctRegs.push(p);
  hasMine.set(held.size>0);
  const st=editing?'IZMENJENO':p.fee?'STARTNINA SE PLAĆA':'BEZ STARTNINE',digits=cellPath(textCells(String(p.num),0,0),String(p.num).length*6,8);
  done.innerHTML=`<svg viewBox="0 0 ${String(p.num).length*6} 8" shape-rendering="crispEdges" role="img" aria-label="Startni broj ${p.num}">
    <path d="${digits}" fill="var(--shade)" transform="translate(1 1)"/><path d="${digits}" fill="${r.c}"/></svg>
    <p>${esc(p.name).toUpperCase()}</p><p>${r.km} KM · ${r.day} · MAJICA ${p.shirt}${p.vip?' · VIP':''}</p>
    <p>${st}</p>
    <div class="center"><a class="chip px" id="txt" download="potvrda-${p.num}.txt" href="data:text/plain;charset=utf-8,${encodeURIComponent(d.receipt)}">POTVRDA .TXT</a></div>
    <p class="small">${acct?'Prijava je sačuvana na tvom nalogu. Pronađi je pod MOJE PRIJAVE.':'Ovaj uređaj pamti prijavu: možeš je otkazati iz liste do 48 h pre starta. Kod za otkazivanje sa drugog uređaja je u potvrdi. QR za kasu je na dugmetu MOJ QR.'}</p>`;
  views('done',`Prijava je uspela. Startni broj ${p.num}. ${st}.`);burst(dlg,r.c);
  form.reset();setSize('');
  sel=race;q.value='';await own(d.v,moved&&(()=>{if(old)entries.delete(old);put(p)}));frame();
});

