/* ---------- participants ---------- */
let people=[];
/* After the first load a client sends just one small request: "anything new?".
   Thanks to the ETag the server answers 304 with no body. Own registrations are fetched
   only if this device has some (or we do not know yet), and only when the state changed. */
let lastState='';
/* Seconds the server's clock is moved by (FAKE_NOW, testing only); 0 on the real clock. */
let skew=0;
const hasMine={
  get(){try{return localStorage.getItem('mine')!=='0'}catch{return true}},
  set(v){try{localStorage.setItem('mine',v?'1':'0')}catch{}}
};
async function load(){
  try{
    const st=await fetch('/api/state').then(r=>r.text());
    if(st===lastState)return;
    const own=hasMine.get()?await fetch('/api/mine').then(r=>r.json()):[];
    hasMine.set(own.length>0);
    await fetchAcct();
    /* Owned through the cookie or through the account; the cookie wins, because only that one
       can be cancelled from the list (acct marks the others). */
    const s=JSON.parse(st),m=new Map(acctRegs.map(x=>[x.num,{...x,acct:1}]));own.forEach(x=>m.set(x.num,x));
    skew=s.skew||0;
    s.races.forEach((t,i)=>Object.assign(races[i],{taken:t.taken,cap:t.capacity,vcap:s.vip,vtaken:0,day:when(t.local),start:new Date(t.start*1000)}));
    /* a fourth element 1: a VIP registration; the page counts each race's taken VIP places here */
    people=s.list.map(([num,n,r,v])=>{if(v)races[r].vtaken++;const x=m.get(num);return x?{num,n,r,v,mine:true,acct:x.acct,fee:x.fee,size:x.shirt,ref:x.ref,qr:x.qr}:{num,n,r,v}});
    lastState=st;
    drawTop();show();setGo();drawMy();if(dlg.open&&!form.hidden)drawPick();
  }catch{info.textContent='NEMA VEZE SA SERVEROM'}
}
const post=(url,data)=>fetch(url,{method:'POST',body:new URLSearchParams(data)});
