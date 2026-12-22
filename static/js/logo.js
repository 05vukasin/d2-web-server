/* ---------- logo ---------- */
const word='MARATON',logo=$('logo');
logo.setAttribute('viewBox',`0 0 ${word.length*6} 8`);
logo.setAttribute('shape-rendering','crispEdges');
/* Per letter one path for the shadow and one for the face (the face paints over the shadow).
   lit collects every cell as [letter index, [x, y]] for the sparkle. */
const lit=[];
logo.innerHTML=[...word].map((ch,i)=>{const cs=cells(ch,i*6,0),d=cellPath(cs,word.length*6,8);cs.forEach(c=>lit.push([i,c]));
  return `<g style="animation-delay:${(-i*.17).toFixed(2)}s"><path d="${d}" fill="var(--shade)" transform="translate(1 1)"/><path d="${d}" fill="#fff"/></g>`}).join('')+'<rect class="f" width="1.02" height="1.02"/>';
/* The sparkle is one pink cell, parsed with the logo and taken out again. Every 4 beats (500 ms) it
   is put on a random lit cell, inside that letter's group so that it hops with the letter, for
   2 beats (250 ms). */
const spark=logo.lastChild;spark.remove();
beats.push(()=>{
  if(t%4===0){const [i,[x,y]]=lit[Math.random()*lit.length|0];spark.setAttribute('x',x);spark.setAttribute('y',y);logo.children[i].append(spark)}
  else if(t%4===2)spark.remove();
});
