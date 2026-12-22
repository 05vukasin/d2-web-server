/* ---------- logo ---------- */
const word='MARATON',logo=$('logo');
logo.setAttribute('viewBox',`0 0 ${word.length*6} 8`);
logo.setAttribute('shape-rendering','crispEdges');
logo.innerHTML=[...word].map((ch,i)=>{const cs=cells(ch,i*6,0);
  return `<g style="animation-delay:${(-i*.17).toFixed(2)}s">${cs.map(([x,y])=>rect([x+1,y+1],'var(--shade)')).join('')}${cs.map(c=>rect(c,'#fff')).join('')}</g>`}).join('');
const lit=[...logo.querySelectorAll('rect[fill="#fff"]')];
if(!still)setInterval(()=>{const r=lit[Math.random()*lit.length|0];r.classList.add('f');setTimeout(()=>r.classList.remove('f'),260)},450);

