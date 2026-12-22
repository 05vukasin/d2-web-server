let lastW=0;
new ResizeObserver(()=>{if(innerWidth!==lastW){lastW=innerWidth;build();edge();frame()}}).observe(document.body);
drawTop();show();sync();load();
setInterval(()=>{if(!document.hidden)load()},15000);
/* a link to /#moje opens "my registrations"; the fragment never holds personal data */
if(location.hash==='#moje')openMy();
