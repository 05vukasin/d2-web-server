const list=$('people'),q=$('q');
let fresh=-1;
/* One <li> per runner, kept for as long as the runner is on the list, so that a refresh or a
   keystroke never destroys the row under the visitor's finger, an armed cancel button or the
   keyboard focus. The server never reuses a start number and lists runners in the order they
   registered, so a new runner always belongs at the end and no sorting is needed. */
const rows=new Map();
/* The two messages share one permanent row, hidden while any runner is shown. */
const none=document.createElement('li');none.className='none';list.append(none);
/* Make the list match `people`, the pressed coin and the search box. Rows are reused, never rebuilt.
   A row that goes from hidden (display:none) back to shown restarts its entrance animation by
   itself, so only its delay is set here; rows that stay on screen do not move. */
function show(){
  const t=norm(q.value.trim()),seen=new Set();let made=0,shown=0;
  for(const p of people){
    seen.add(p.num);
    let li=rows.get(p.num);const key=p.n+'|'+p.r;
    if(!li){li=document.createElement('li');rows.set(p.num,li);list.append(li);li.style.animationDelay=Math.min(made++,12)*18+'ms'}
    // Refill first, then decide about the cancel button: refilling removes the button.
    if(li.dataset.k!==key){li.dataset.k=key;li.style.setProperty('--c',races[p.r].c);li.innerHTML=`<i></i><b>${p.num}</b><span>${esc(p.n)}</span>`}
    li.className=(p.num===fresh?'new ':'')+(p.mine?'mine':'')+(p.v?' v':'');
    const can=p.mine&&days(races[p.r].start)>0,btn=li.querySelector('.cx');
    if(can&&!btn)li.insertAdjacentHTML('beforeend',`<button class="cx" type="button" data-num="${p.num}" aria-pressed="false" aria-label="Otkaži prijavu ${p.num}">${X}</button>`);
    else if(!can&&btn)btn.remove();
    const on=(sel<0||p.r===sel)&&(!t||norm(p.n).includes(t)||String(p.num).startsWith(t));
    // Coming back from hidden: animate in turn with the other rows that come back.
    if(on&&li.hidden)li.style.animationDelay=Math.min(shown,12)*18+'ms';
    if(on)shown++;
    li.hidden=!on;
  }
  for(const [num,li] of rows)if(!seen.has(num)){li.remove();rows.delete(num)}
  none.hidden=shown>0;
  none.textContent=people.length?'Nema nikog pod tim imenom.':'Još nema prijavljenih.';
}
q.addEventListener('input',show);
const X=$('close').innerHTML;
/* Cancel p with two presses of b: the first arms it for 3 s, then it shows idle again. Used by
   the list's button and by OTKAŽI in "my registrations" (acct.js). A registration this device
   holds by its cookie goes to /api/mine, one known only through the account to the account. */
async function drop(b,p,idle){
  if(b.getAttribute('aria-pressed')!=='true'){
    b.setAttribute('aria-pressed','true');b.innerHTML='OTKAŽI?';
    setTimeout(()=>{if(b.isConnected){b.setAttribute('aria-pressed','false');b.innerHTML=idle}},3000);return;
  }
  burst(b,races[p.r].c);
  const res=await post(p.acct?'/api/account/reg/cancel':'/api/mine/cancel',{num:p.num}).catch(()=>null);
  /* A refusal (cancelled elsewhere already, too late): the copy may be behind, ask. */
  if(!res||!res.ok){info.textContent=res?errText((await res.json()).error).toUpperCase():'NEMA VEZE SA SERVEROM';return ask(1)}
  /* The answer says the version the cancellation made: the page takes the number out of its
     copy itself (own, state.js). */
  held.delete(p.num);acctRegs=acctRegs.filter(x=>x.num!==p.num);hasMine.set(held.size>0);
  own((await res.json()).v,()=>entries.delete(p.num));
}
list.addEventListener('click',e=>{const b=e.target.closest('.cx'),p=b&&people.find(p=>p.num===+b.dataset.num);if(p)drop(b,p,X)});

