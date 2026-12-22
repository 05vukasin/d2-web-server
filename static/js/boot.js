let lastW=0;
new ResizeObserver(()=>{if(innerWidth!==lastW){lastW=innerWidth;build();edge();frame()}}).observe(document.body);
drawTop();show();sync();load();
/* The clock runs while the first screen is on screen. The 64 px keep it running until the
   crumbling edge above the list (at most 56 px) has left the screen too: only then does the
   list cover the whole canvas. */
new IntersectionObserver(e=>{inView=e.at(-1).isIntersecting;sync()},{rootMargin:'64px 0px 0px'}).observe(document.querySelector('.top'));
setInterval(()=>{if(!document.hidden)load()},15000);
/* a link to /#moje opens "my registrations"; the fragment never holds personal data */
if(location.hash==='#moje')openMy();
