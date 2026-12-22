/* ---------- 5x7 pixel font, only the glyphs we draw ---------- */
const G={
M:'X...XXX.XXX.X.XX...XX...XX...XX...X',A:'.XXX.X...XX...XXXXXXX...XX...XX...X',R:'XXXX.X...XX...XXXXX.X.X..X..X.X...X',
T:'XXXXX..X....X....X....X....X....X..',O:'.XXX.X...XX...XX...XX...XX...X.XXX.',N:'X...XXX..XX.X.XX..XXX...XX...XX...X',
P:'XXXX.X...XX...XXXXX.X....X....X....',I:'.XXX...X....X....X....X....X...XXX.',J:'..XXX...X....X....X..X.X..X.X..XX..',
V:'X...XX...XX...XX...XX...X.X.X...X..',D:'XXXX.X...XX...XX...XX...XX...XXXXX.',
Q:'.XXX.X...XX...XX...XX.X.XX..X..XX.X',' ':'...................................',
0:'.XXX.X...XX..XXX.X.XXX..XX...X.XXX.',1:'..X...XX....X....X....X....X...XXX.',2:'.XXX.X...X....X...X...X...X...XXXXX',
3:'XXXXX...X...X.....X....XX...X.XXX.',4:'...X...XX..X.X.X..X.XXXXX...X....X.',5:'XXXXXX....XXXX.....X....XX...X.XXX.',
6:'..XX..X...X....XXXX.X...XX...X.XXX.',7:'XXXXX....X...X...X...X....X....X...',8:'.XXX.X...XX...X.XXX.X...XX...X.XXX.',
9:'.XXX.X...XX...X.XXXX....X...X..XX..'};
const cells=(ch,ox,oy)=>{const out=[];[...G[ch]].forEach((v,i)=>{if(v==='X')out.push([ox+i%5,oy+(i/5|0)])});return out};
const rect=([x,y],c)=>`<rect x="${x}" y="${y}" width="1.02" height="1.02"${c?` fill="${c}"`:''}/>`;
const textCells=(s,ox,oy)=>[...s].flatMap((ch,i)=>cells(ch,ox+i*6,oy));
const runs=(set,W,H,ox,oy,pad=0)=>{let d='';for(let y=0;y<H;y++){let x=0;while(x<W){if(set[y*W+x]){let s=x;while(x<W&&set[y*W+x])x++;d+=`M${s+ox} ${y+oy}h${x-s+pad}v${1+pad}h${s-x-pad}z`}else x++}}return d};
/* cells -> one path. The pad keeps the small overlap the single rectangles had, so the pixels come out the same. */
const cellPath=(cs,W,H,pad=.02)=>{const m=new Uint8Array(W*H);for(const [x,y] of cs)m[y*W+x]=1;return runs(m,W,H,0,0,pad)};

/* pixel shape: a mask, a few bites out of the border, a stepped outline, loose pixels around */
function shape(wc,hc,seed,inside,erode=.14){
  const r=lcg(seed),m=3,W=wc+2*m,H=hc+2*m,fill=new Uint8Array(W*H),line=new Uint8Array(W*H),deb=new Uint8Array(W*H);
  const at=(x,y)=>(y+m)*W+x+m,ok=(x,y)=>x>=-m&&y>=-m&&x<wc+m&&y<hc+m;
  for(let y=0;y<hc;y++)for(let x=0;x<wc;x++)if(inside(x,y))fill[at(x,y)]=1;
  const N=[[1,0],[-1,0],[0,1],[0,-1]];
  for(const p of [erode,erode*.4]){
    const edge=[];
    for(let y=0;y<hc;y++)for(let x=0;x<wc;x++)if(fill[at(x,y)]&&N.some(([dx,dy])=>!fill[at(x+dx,y+dy)]))edge.push([x,y]);
    edge.forEach(([x,y])=>{if(r()<p)fill[at(x,y)]=0});
  }
  const outl=[];
  for(let y=-1;y<=hc;y++)for(let x=-1;x<=wc;x++)if(!fill[at(x,y)]&&N.some(([dx,dy])=>ok(x+dx,y+dy)&&fill[at(x+dx,y+dy)])){line[at(x,y)]=1;outl.push([x,y])}
  const n=Math.max(5,Math.round((wc+hc)/7));
  for(let i=0;i<n;i++){
    const [x,y]=outl[r()*outl.length|0],dirs=N.filter(([dx,dy])=>ok(x+dx,y+dy)&&!fill[at(x+dx,y+dy)]&&!line[at(x+dx,y+dy)]);
    if(!dirs.length)continue;const [dx,dy]=dirs[r()*dirs.length|0],k=2+(r()*2|0),X=x+dx*k,Y=y+dy*k;
    if(ok(X,Y)&&!fill[at(X,Y)]&&!line[at(X,Y)])deb[at(X,Y)]=1;
  }
  const both=fill.map((v,i)=>v|line[i]);
  return {m,W,H,fill:runs(fill,W,H,-m,-m),line:runs(line,W,H,-m,-m),both:runs(both,W,H,-m,-m),deb:runs(deb,W,H,-m,-m)};
}
const svgShape=(s,o)=>`<svg viewBox="${-s.m} ${-s.m} ${s.W} ${s.H}" shape-rendering="crispEdges" ${o.size||''} aria-hidden="true">
  <path d="${s.both}" fill="${o.shadow}" transform="translate(1 1)"/><path d="${s.line}" fill="${o.line}"/><path d="${s.fill}" fill="${o.fill}"/>${o.inner||''}
  <path d="${s.deb}" fill="${o.deb}" class="free"/></svg>`;

/* capsule button with pixel text */
/* The shine strip is white at 40 % over the button colour. It used to be a group of cells with
   opacity .4, which the browser blends as a layer; one element with opacity .4 is blended directly
   and comes out one step darker in one channel. So the strip is opaque, in the colour the layer
   gave (read from screenshots), and nothing needs blending. */
const SHINE={'#ff2e88':'#ff82b7','#ffd400':'#ffe566'};
function pixelButton(label,fill,seed){
  const tw=label.length*6-1,wc=tw+10,hc=13,rad=6.5;
  const inside=(x,y)=>{const cx=x+.5<rad?rad:x+.5>wc-rad?wc-rad:x+.5;return (x+.5-cx)**2+(y+.5-hc/2)**2<=rad*rad};
  const s=shape(wc,hc,seed,inside,.1);
  const shine=`<rect x="6" y="2" width="${wc-12+.02}" height="1.02" fill="${SHINE[fill]}"/>`;
  const txt=`<path d="${cellPath(textCells(label,Math.round((wc-tw)/2),3),wc,hc)}" fill="#121826"/>`;
  return svgShape(s,{fill,line:'var(--shade)',shadow:'var(--shade)',deb:'var(--yel)',size:`style="width:calc(${s.W}*var(--cell))"`,
    inner:shine+txt});
}

