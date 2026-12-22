const $=id=>document.getElementById(id);
const lcg=s=>()=>{s=(s*1103515245+12345)&0x7fffffff;return s/0x7fffffff};
const root=document.documentElement,mq=matchMedia('(prefers-color-scheme: dark)');
const isNight=()=>root.dataset.theme==='dark'||(root.dataset.theme!=='light'&&mq.matches);
const still=matchMedia('(prefers-reduced-motion: reduce)').matches;

