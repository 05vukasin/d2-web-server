/* The server sends the finished QR matrix: 21 rows of 6 hex digits, 21 bits each, left module
   (bit 20) first. The page only paints a cell for every 1 bit, with the same runs helper as the
   rest of the pixel art, inside a white quiet zone of 4 modules (the standard requires it).
   The colours are literal on purpose, not var(--ink)/var(--card): those swap in the night theme,
   and a QR code must stay dark on light for scanners. */
function showQR(p){
  views('qr','QR kod za prijavu '+p.num+'.');const mine=mineList(),r=races[p.r],n=21,z=4,q=p.qr||'',set=[];
  for(let y=0;y<n;y++){const row=parseInt(q.substr(y*6,6),16);for(let x=0;x<n;x++)set.push(row>>(n-1-x)&1)}
  const svg=q.length===n*6?`<svg class="qr" viewBox="0 0 ${n+2*z} ${n+2*z}" shape-rendering="crispEdges" role="img" aria-label="QR kod za prijavu ${p.num}"><rect width="${n+2*z}" height="${n+2*z}" fill="#fff"/><path d="${runs(set,n,n,z,z)}" fill="#121826"/></svg>`:'<p class="err">QR trenutno ne može da se prikaže.</p>';
  qrv.innerHTML=`${mine.length>1?`<div class="sizes">${mine.map(m=>`<button type="button" class="chip px" data-num="${m.num}" aria-pressed="${m===p}">${m.num}</button>`).join('')}</div>`:''}${svg}
    <p><b style="color:${r.c}">${p.num}</b> · ${esc(p.n).toUpperCase()}</p><p>${r.km} KM · ${r.day} · MAJICA ${p.size}</p>
    <p class="small">REF ${p.ref}</p>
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
  if(!dlg.open)dlg.showModal();frame();sync();
});
$('close').addEventListener('click',()=>dlg.close());
/* the popup can be opened from the keyboard while the first screen is scrolled away (clock.js) */
dlg.addEventListener('close',sync);

