/* ---------- background scene, sized to the screen in cells ---------- */
const P={
  day:{sky:['#00a8ff','#4cc4ff','#ffd400','#ff8a00'],sun:'#ffffff',far:'#ff7ab8',city:'#1d3fe0',fort:'#102a9e',tree:'#00c16e',bridge:'#121826',
    river:['#00a8ff','#0094e8'],hi:'#ffffff',win:'#1d3fe0',cloud:'#ffffff',star:'#4cc4ff',run:['#ff2e88','#ffffff']},
  night:{sky:['#0b1030','#141b48','#23306a','#3a4a8a'],sun:'#e8eefc',far:'#2a356a',city:'#0f1530',fort:'#0a0f24',tree:'#12402c',bridge:'#05070f',
    river:['#0e1a44','#0a1336'],hi:'#ffd23f',win:'#ffd23f',cloud:'#1c2456',star:'#e8eefc',run:['#ff2e88','#ffffff']}
};
const KEYS=['s0','s1','s2','s3','sun','far','city','fort','tree','bridge','r0','r1','hi','win','cloud','star','run0','run1'];
const toU32=h=>(255<<24|parseInt(h.slice(5,7),16)<<16|parseInt(h.slice(3,5),16)<<8|parseInt(h.slice(1,3),16))>>>0;
const pal=p=>[...p.sky,p.sun,p.far,p.city,p.fort,p.tree,p.bridge,...p.river,p.hi,p.win,p.cloud,p.star,...p.run].map(toU32);
const PAL={day:pal(P.day),night:pal(P.night)};
const I=Object.fromEntries(KEYS.map((k,i)=>[k,i]));
const bg=$('bg'),bx=bg.getContext('2d');
let S=null;
function build(){
  /* H from the canvas, not innerHeight: the canvas is 100lvh high, which on a phone is taller than
     innerHeight while the address bar shows, and object-fit:cover would stretch the cells. */
  const cell=innerWidth<700?7:8,W=Math.ceil(innerWidth/cell),H=Math.ceil(bg.clientHeight/cell),HOR=Math.round(H*.6);
  const r=lcg(7),base=new Uint8Array(W*H),win=new Uint8Array(W*H),stars=[];
  const set=(x,y,v)=>{if(x>=0&&x<W&&y>=0&&y<H)base[y*W+x]=v};
  const bh=HOR/4;
  for(let y=0;y<H;y++)for(let x=0;x<W;x++){
    let b=Math.min(3,y/bh|0);
    if(y%bh>=bh-2&&(x+y)&1)b=Math.min(3,b+1);
    base[y*W+x]=y<HOR+4?b:255;
  }
  for(let i=0;i<W*H/150;i++){const x=r()*W|0,y=r()*HOR*.55|0;stars.push(y*W+x)}
  const sx=Math.round(W*.72),sy=Math.round(HOR*.72),sr=Math.max(4,Math.round(W*.045));
  for(let y=sy-sr;y<=sy+sr;y++)for(let x=sx-sr;x<=sx+sr;x++)if((x-sx)**2+(y-sy)**2<=sr*sr)set(x,y,I.sun);
  for(let x=Math.round(W*.55);x<W;x++){const top=HOR-4-Math.round(3*Math.sin(x/9));for(let y=top;y<HOR+2;y++)set(x,y,I.far)}
  const tx=Math.round(W*.88),th=Math.round(HOR*.42);
  for(let y=HOR-3-th;y<HOR-3;y++){set(tx,y,I.far);set(tx+1,y,I.far)}
  for(let x=tx-2;x<tx+4;x++){set(x,HOR-3-th+5,I.far);set(x,HOR-3-th+6,I.far)}
  for(let y=HOR-8-th;y<HOR-3-th;y++)set(tx,y,I.far);
  const fw=Math.round(W*.27),hmax=Math.max(10,Math.round(HOR*.28));
  for(let x=fw+2;x<W;){
    const w=4+(r()*6|0),h=5+(r()*hmax|0);
    for(let xx=x;xx<Math.min(W,x+w);xx++)for(let y=HOR+2-h;y<HOR+2;y++){
      set(xx,y,I.city);
      if((xx-x)%2==1&&(y-(HOR+2-h))%3==1&&xx<x+w-1&&r()<.55)win[y*W+xx]=1;
    }
    x+=w+(r()<.3?1:0);
  }
  for(let x=0;x<fw;x++){const top=HOR-(x%6<3?10:8);for(let y=top;y<HOR+4;y++)set(x,y,I.fort)}
  for(let cx=3;cx<fw-2;cx+=5+(r()*4|0)){const rr=3+(r()*2|0),cy=HOR-12;
    for(let y=cy-rr;y<=cy+rr;y++)for(let x=cx-rr;x<=cx+rr;x++)if((x-cx)**2+(y-cy)**2<=rr*rr+1&&y<HOR-(x%6<3?10:8))set(x,y,I.tree)}
  for(let x=fw;x<W;x++){set(x,HOR+1,I.bridge);set(x,HOR+2,I.bridge);if(x%3==0)set(x,HOR,I.bridge)}
  for(let px=fw+12;px<W;px+=Math.max(14,Math.round(W/5)))for(let y=HOR+3;y<HOR+12;y++)for(let x=px;x<px+3;x++)set(x,y,I.bridge);
  const clouds=[0,1,2].map(()=>({x:r()*W,y:HOR*.32+r()*HOR*.25,w:8+r()*10,v:.08+r()*.1}));
  const runners=[{v:1,o:0},{v:1.3,o:W*.4},{v:.8,o:W*.7}];
  bg.width=W;bg.height=H;
  const img=bx.createImageData(W,H);
  S={W,H,HOR,fw,sx,base,win,stars,clouds,runners,img,out:new Uint32Array(img.data.buffer)};
  render();
}
const SPR=[['.h.','bbb','.b.','b.b'],['.h.','bbb','.b.','.b.']];
function render(){
  if(!S)return;
  const {W,H,HOR,fw,sx,base,win,stars,clouds,runners,out}=S,night=isNight(),c=night?PAL.night:PAL.day;
  for(let i=0;i<W*H;i++){
    let k=base[i];
    if(k===255){const x=i%W,y=i/W|0;k=((x+y*5+t)%17===0||(Math.abs(x-sx)<5&&(x+y+t)%4===0))?I.hi:(y&1?I.r0:I.r1)}
    else if(night&&win[i])k=I.win;
    out[i]=c[k];
  }
  for(const cl of clouds){
    const cx=((cl.x+t*cl.v)%(W+cl.w*2))-cl.w;
    for(let y=Math.floor(cl.y-3);y<=cl.y+3;y++)for(let x=Math.floor(cx-cl.w);x<=cx+cl.w;x++){
      if(x<0||x>=W||y<0)continue;const i=y*W+x;
      if(base[i]<4&&((x-cx)/cl.w)**2+((y-cl.y)/3)**2<=1)out[i]=c[I.cloud];
    }
  }
  if(night)stars.forEach((i,n)=>{if(base[i]<4&&(n+t>>2)%5)out[i]=c[I.star]});
  runners.forEach((rn,n)=>{
    const rx=Math.floor((t*rn.v+rn.o)%(W-fw+10))+fw-5,f=SPR[(t+n)&1];
    f.forEach((row,dy)=>[...row].forEach((ch,dx)=>{
      if(ch==='.')return;const x=rx+dx,y=HOR-4+dy;
      if(x>=fw&&x<W&&y>=0)out[y*W+x]=c[ch==='h'?I.run1:I.run0];
    }));
  });
  bx.putImageData(S.img,0,0);
}
/* one frame per beat of the clock (clock.js), t is its counter */
beats.push(render);
mq.addEventListener('change',render);
/* test seam: test/front_probe.js sets data-theme to force a theme and a redraw */
const mo=new MutationObserver(render);mo.observe(root,{attributes:true,attributeFilter:['data-theme']});

