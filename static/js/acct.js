/* ---------- account: log in, sign up, "my registrations" when logged in ---------- */
/* The session cookie is HttpOnly, so the script can never see it. The page therefore remembers
   only "this device logged in as X" (localStorage.acct, the user name and nothing else) and asks
   the server who it is (fetchAcct). A device without the flag never calls /api/account/. */
const flag={
  get(){try{return localStorage.getItem('acct')}catch{return null}},
  set(v){try{v?localStorage.setItem('acct',v):localStorage.removeItem('acct')}catch{}}
};
/* acct: {username,name} while logged in; acctRegs: the account's registrations, with QR */
let acct=null,acctRegs=[],mode=false,relog='';
const auth=$('acct'),aErr=$('a-err'),sw=$('a-sw'),aGo=$('a-go');
/* the same yellow button as the registration form's, as its own element */
aGo.innerHTML=submit.innerHTML;
/* Called by ask() at load, and when a runner under the account's name appears that it does not
   list (a registration made elsewhere). Logging in and the account's own actions bring what
   they change in their answers. A 401 means the server no longer knows the session (logged out
   elsewhere, expired, or the server restarted). */
async function fetchAcct(){
  if(!flag.get())return;
  const r=await fetch('/api/account/me');
  if(r.status===401)gone(ERR.no_session);
  else if(r.ok)({account:acct,registrations:acctRegs}=await r.json());
}
/* Forget the login on this device. With a message, show the log-in view now if the popup is
   open, otherwise the next time "my registrations" opens (openMy). */
function gone(msg){
  flag.set('');acct=null;acctRegs=[];drawMy();
  if(msg){if(dlg.open)openAcct(false,msg);else relog=msg}
}
/* Small 7x7 icons for a registration's actions, drawn from cells like the rest of the page:
   a QR code, an arrow into a tray (the receipt), a pencil (change), an arrow leaving a door (log
   out). Cancel uses the list's cross X. */
const ico=s=>`<svg viewBox="0 0 7 7" shape-rendering="crispEdges" aria-hidden="true"><path fill="currentColor" d="${cellPath([...s].flatMap((v,i)=>v==='X'?[[i%7,i/7|0]]:[]),7,7)}"/></svg>`;
const ICON={q:ico('XXX.XXXX.X.X.XXXX.XXX.......XXX.X.XX.X..X.XXX.X.X'),t:ico('...X......X....X.X.X...XXX..X..X..XX.....XXXXXXXX'),e:ico('.....XX....X.X...X.X...X.X...X.X...X.X....XX.....'),o:ico('XXXX...X......X...X..X.XXXXXX...X..X......XXXX...')};
/* each action is a 44 px button (.cx, as in the list) with its name in aria-label and title */
const act=(a,l,i)=>`<button class="cx" type="button" data-a="${a}" aria-label="${l}" title="${l}">${i}</button>`;
/* The label of #me and the view #my, for a guest and for a logged-in visitor. Under each of the
   account's registrations: QR, the receipt, and while it is open change and cancel (icons). */
function drawMy(){
  const u=acct&&acct.username.toUpperCase();
  me.textContent=(acct?u+' · ':'')+'MOJE PRIJAVE';
  $('m-l').hidden=!!acct;
  $('m-a').innerHTML=acct?`<p class="who">${esc(u+' · '+acct.name.toUpperCase())}${act('o','Odjava',ICON.o)}</p>
    ${acctRegs.map(x=>ticketRow(x,`<p data-num="${x.num}">${act('q','QR kod',ICON.q)}<a class="cx" href="/api/account/receipt/${x.num}" download="potvrda-${x.num}.txt" aria-label="Preuzmi potvrdu" title="Preuzmi potvrdu">${ICON.t}</a>${x.status==='open'?act('e','Izmeni',ICON.e)+act('c','Otkaži',X):''}</p>`)).join('')||'<p class="none">Još nemaš prijava.</p>'}
    <div class="center"><button class="chip px" type="button" data-a="f">NOVA PRIJAVA</button></div>`:'';
}
/* n=false: log in; n=true: new account */
function openAcct(n,msg=''){
  mode=n;views('acct');
  $('a-t').textContent=n?'NOVI NALOG':'ULAZ';
  sw.textContent=n?'ULAZ':'NOVI NALOG';sw.dataset.a=n?'l':'n';
  $('a-n').hidden=!n;
  $('a-p').autocomplete=n?'new-password':'current-password';
  aErr.textContent=msg;$('a-u').focus();frame();
}
async function logout(){
  await post('/api/account/logout').catch(()=>0);
  /* nothing public changed: only the marks of the account's registrations go */
  gone();own();
}
/* every chip with data-a inside the popup */
dlg.addEventListener('click',e=>{
  const b=e.target.closest('[data-a]'),a=b?.dataset.a,n=+e.target.closest('[data-num]')?.dataset.num,p=people.find(p=>p.num===n);
  if(a==='l'||a==='n')openAcct(a==='n');
  if(a==='b')openMy();
  if(a==='o')logout();
  if(a==='f'){openForm();frame()}
  /* the registration by its number now: after an edit it may have a new one (ask) */
  if(a==='q')showQR(p);
  if(a==='e'){openForm(acctRegs.find(x=>x.num===n));frame()}
  if(a==='c')drop(b,p,X);
});
auth.addEventListener('submit',async e=>{
  e.preventDefault();
  const u=$('a-u').value.trim().toLowerCase(),pw=$('a-p').value,name=$('a-name').value.trim(),j=$('a-j').value.trim(),mail=$('a-m').value.trim();
  /* emptied after every submit, success or not */
  $('a-p').value='';
  /* in log-in mode the hidden sign-up fields are never marked */
  mark('l-u',!/^[a-z0-9_]{3,20}$/.test(u));mark('l-p',pw.length<8);
  mark('l-an',mode&&name.split(/\s+/).length<2);mark('l-aj',mode&&!jmbg(j));mark('l-am',mode&&!MAIL.test(mail));
  const bad=auth.querySelector('.bad input');
  let res,d,msg=bad&&why(bad);
  if(!msg){
    try{
      res=await post('/api/account/'+(mode?'register':'login'),mode?{username:u,password:pw,name,jmbg:j,email:mail}:{username:u,password:pw});
      d=await res.json();msg=res.ok?'':errText(d.error);
    }catch{msg='Nema veze sa serverom.'}
  }
  if(msg){fail(aErr,msg,bad,aGo);frame();return}
  aErr.textContent='';
  /* The answer holds the account's registrations, as GET /api/account/me would; a sign-up also
     the version it made (nothing public). */
  flag.set(d.account.username);acct=d.account;acctRegs=d.registrations;auth.reset();
  await own(d.v);openMy();
});
