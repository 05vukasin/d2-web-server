let lastW=0;
new ResizeObserver(()=>{if(innerWidth!==lastW){lastW=innerWidth;build();edge();frame()}}).observe(document.body);
/* ask before sync: sync wakes the questions (wake), which must then find this one under way */
drawTop();show();ask();sync();
/* The clock runs while the first screen is on screen. The 64 px keep it running until the
   crumbling edge above the list (at most 56 px) has left the screen too: only then does the
   list cover the whole canvas. */
new IntersectionObserver(e=>{inView=e.at(-1).isIntersecting;sync()},{rootMargin:'64px 0px 0px'}).observe(document.querySelector('.top'));
/* The questions plan themselves (plan, state.js). These events tell them the visitor is here. */
for(const e of['online','pageshow'])addEventListener(e,wake);
for(const e of['pointerdown','keydown'])addEventListener(e,here);
/* a link to /#moje opens "my registrations"; the fragment never holds personal data */
if(location.hash==='#moje')openMy();
