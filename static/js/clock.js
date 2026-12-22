/* ---------- one clock: everything that moves in steps moves on the same beat ---------- */
/* The scene and the logo sparkle change a few times a second, so the page is woken 8 times a
   second, not once per display frame. The timer exists only while somebody can see the result:
   the tab is visible, the visitor has not asked the system for less motion, and the first screen
   is on screen or the popup is open. While it is stopped the CSS animations of the first screen
   are paused as well, and everything resumes where it stopped. */
const BEAT=125;
/* beats: functions called on every beat; t: the beat counter they draw from */
const beats=[];
let t=0,timer=0,inView=true;
/* followed live: changing the system setting needs no reload */
const calm=matchMedia('(prefers-reduced-motion: reduce)'),still=()=>calm.matches;
function beat(){t++;for(const f of beats)f()}
/* Reads dlg (form.js), so it is first called from boot.js, never earlier. */
function sync(){
  const run=!still()&&!document.hidden&&(inView||dlg.open);
  if(run&&!timer)timer=setInterval(beat,BEAT);
  if(!run&&timer){clearInterval(timer);timer=0}
  root.classList.toggle('paused',!run);
  /* The same moments decide when the page asks for the state (state.js): one visibility signal. */
  wake();
}
document.addEventListener('visibilitychange',sync);
calm.addEventListener('change',sync);
