/* QR is drawn from the same cells as everything else; the encoder loads only when first needed */
let qrLib=null;
const loadQR=()=>qrLib||(qrLib=new Promise((ok,no)=>{const s=document.createElement('script');
  s.src='/qr.js';s.onload=()=>ok(window.qrcode);s.onerror=()=>{qrLib=null;no()};document.head.append(s)}));
async function showQR(p){
  views('qr');const mine=mineList(),r=races[p.r];
  qrv.innerHTML='<p class="small">Učitavam QR…</p>';
  let svg;
  try{
    const q=(await loadQR())(0,'M');q.addData(`MARATON2027;BR=${p.num};TRKA=${r.km};REF=${p.ref}`);q.make();
    const n=q.getModuleCount(),z=4;let d='';
    for(let y=0;y<n;y++)for(let x=0;x<n;x++)if(q.isDark(y,x))d+=`M${x+z} ${y+z}h1v1h-1z`;
    svg=`<svg class="qr" viewBox="0 0 ${n+2*z} ${n+2*z}" shape-rendering="crispEdges" role="img" aria-label="QR kod za prijavu ${p.num}"><rect width="${n+2*z}" height="${n+2*z}" fill="#fff"/><path d="${d}" fill="#121826"/></svg>`;
  }catch{svg='<p class="err">QR trenutno ne može da se učita.</p>'}
  if(qrv.hidden)return;
  qrv.innerHTML=`${mine.length>1?`<div class="sizes">${mine.map(m=>`<button type="button" class="chip px" data-num="${m.num}" aria-pressed="${m===p}">${m.num}</button>`).join('')}</div>`:''}${svg}
    <p><b style="color:${r.c}">${p.num}</b> · ${esc(p.n).toUpperCase()}</p><p>${r.km} KM · ${r.day} · MAJICA ${p.size}</p>
    <p class="small">${p.fee?'Pokaži kod na kasi i plati startninu.':'Bez startnine. Kod pokaži pri preuzimanju startnog paketa.'}</p>
    <div class="center"><button type="button" class="chip px" id="again">NOVA PRIJAVA</button></div>`;
  frame();
}
qrv.addEventListener('click',e=>{
  const c=e.target.closest('[data-num]');if(c){showQR(people.find(p=>p.num===+c.dataset.num));return}
  if(e.target.closest('#again')){openForm();frame()}
});
go.addEventListener('click',()=>{
  const m=mineList();burst(go,m.length?'#ffd400':'#ff2e88');
  if(m.length)showQR(m.at(-1));else openForm();
  if(!dlg.open)dlg.showModal();frame();
});
$('close').addEventListener('click',()=>dlg.close());

