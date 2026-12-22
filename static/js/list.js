const list=$('people'),q=$('q');
let fresh=-1;
function show(){
  const t=norm(q.value.trim());
  const hit=people.filter(p=>(sel<0||p.r===sel)&&(!t||norm(p.n).includes(t)||String(p.num).startsWith(t)));
  list.innerHTML=!people.length?'<li class="none">Još nema prijavljenih.</li>':hit.length?hit.map((p,i)=>`<li class="${p.num===fresh?'new ':''}${p.mine?'mine':''}" style="--c:${races[p.r].c};animation-delay:${Math.min(i,12)*18}ms"><i></i><b>${p.num}</b><span>${esc(p.n)}</span>${p.mine&&days(races[p.r].start)>0?`<button class="cx" type="button" data-num="${p.num}" aria-pressed="false" aria-label="Otkaži prijavu ${p.num}">${X}</button>`:''}</li>`).join(''):'<li class="none">Nema nikog pod tim imenom.</li>';
}
q.addEventListener('input',show);
const X=$('close').innerHTML;
list.addEventListener('click',async e=>{
  const b=e.target.closest('.cx');if(!b)return;
  if(b.getAttribute('aria-pressed')!=='true'){
    b.setAttribute('aria-pressed','true');b.innerHTML='OTKAŽI?';
    setTimeout(()=>{if(b.isConnected){b.setAttribute('aria-pressed','false');b.innerHTML=X}},3000);return;
  }
  const p=people.find(p=>p.num===+b.dataset.num);if(!p)return;
  burst(b,races[p.r].c);
  const res=await post('/api/mine/cancel',{num:p.num}).catch(()=>null);
  if(!res||!res.ok)info.textContent=res?errText((await res.json()).error).toUpperCase():'NEMA VEZE SA SERVEROM';
  load();
});

