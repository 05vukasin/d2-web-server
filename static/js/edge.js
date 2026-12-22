/* ---------- crumbling diagonal edge above the list ---------- */
function edge(){
  const el=$('edge'),cell=innerWidth<700?7:8,cols=Math.ceil(innerWidth/cell)+1,rows=7,r=lcg(11);
  let walk=0,d='';const cr=(x,y,h)=>`M${x} ${y}h1v${h}h-1z`;
  for(let c=0;c<cols;c++){
    walk=(walk+(r()-.5)*1.8)*.86;
    let b=Math.max(0,Math.min(rows-1,Math.round((1-c/(cols-1))*(rows-3)+1.5+walk-(r()<.07?1:0))));
    const hole=r()<.13?b+1+(r()*2|0):-1;
    if(hole>b&&hole<rows){d+=cr(c,b,hole-b);if(hole+1<rows)d+=cr(c,hole+1,rows-hole-1)}else d+=cr(c,b,rows-b);
    if(r()<.24){const y=b-2-(r()*2|0);if(y>=0)d+=cr(c,y,1)}
  }
  el.innerHTML=`<svg viewBox="0 0 ${cols} ${rows}" width="${cols*cell}" height="${rows*cell}" shape-rendering="crispEdges" aria-hidden="true"><path d="${d}"/></svg>`;
}
