try{
window.__rbAdblockActive=true;
var rbEmpty=0,rbFavDone='',rbThemeName='light',rbYtCount=0,rbJsErr=0,rbJsErrLast=0,rbPageLast='';
function rbYtStrip(){try{rbYtCount++;window.ipc.postMessage('ytstrip\t'+rbYtCount);}catch(e){}}
window.rbSetTheme=function(n){rbThemeName=n;var ov=document.getElementById('rb-error');if(ov){ov.style.background=(n==='dark')?'#171410':'#fffdf8';ov.style.color=(n==='dark')?'#f2ead9':'#201a15';}};
function rbFavExtract(){try{
if(!(location.href.indexOf('http')===0))return;
var links=document.querySelectorAll('link[rel~="icon"],link[rel="apple-touch-icon"],link[rel="apple-touch-icon-precomposed"]');
for(var i=0;i<links.length;i++){var h=links[i].href||'';if(h.indexOf('data:image/')===0&&h.length<700000){window.ipc.postMessage('fav\t'+h);return;}}
var urls=[];
for(var j=0;j<links.length;j++){var u=links[j].href||'';if(u&&u.indexOf('http')===0&&urls.indexOf(u)<0)urls.push(u);}
var def=location.origin+'/favicon.ico';if(urls.indexOf(def)<0)urls.push(def);
window.ipc.postMessage('favcandidates\t'+JSON.stringify(urls.slice(0,4)));
}catch(e){}}
setInterval(function(){try{
var loc=location.href||'';var ttl=document.title||'';var pk=loc+'\n'+ttl;
if(pk!==rbPageLast){rbPageLast=pk;window.ipc.postMessage('page\t'+JSON.stringify({u:loc,t:ttl}));}
rbCosmeticRequest();if(document.readyState==='complete'&&loc!==rbCosInitFor){rbCosInitFor=loc;rbCosmeticSweep();}
if(document.readyState==='complete'&&loc!==rbFavDone){rbFavDone=loc;window.__rbNoFav=false;rbFavExtract();}
var ov=document.getElementById('rb-error');
if(loc.indexOf('http')===0&&document.body&&document.body.children.length===0){rbEmpty++;if(rbEmpty>=10&&!ov&&document.readyState==='complete'){var dark=(rbThemeName==='dark');var d=document.createElement('div');d.id='rb-error';d.style.cssText='position:fixed;inset:0;background:'+(dark?'#171410':'#fffdf8')+';color:'+(dark?'#f2ead9':'#201a15')+';font-family:Segoe UI,system-ui,sans-serif;display:flex;flex-direction:column;align-items:center;justify-content:center;z-index:2147483647;text-align:center;padding:24px';var h=document.createElement('h2');h.textContent='Cannot reach this page';d.appendChild(h);var p=document.createElement('p');p.textContent=loc;d.appendChild(p);var b=document.createElement('button');b.textContent='Retry';b.style.cssText='padding:10px 22px;border-radius:20px;border:none;background:'+(dark?'#ff8a3d':'#c14e08')+';color:'+(dark?'#2a1503':'#ffffff')+';font-size:15px;cursor:pointer';b.onclick=function(){location.reload();};d.appendChild(b);document.body.appendChild(d);}}else{rbEmpty=0;if(ov)ov.remove();}
}catch(e){}},700);
window.addEventListener('keydown',function(e){try{if(!e.ctrlKey||e.altKey)return;var k=(e.key||'').toLowerCase();var m=null;if(k==='t')m='newtab';else if(k==='w')m='closetab';else if(k==='l')m='focusaddr';else if(k==='f')m='find';else if(k==='n'&&e.shiftKey)m='incognito';else if(k==='tab')m=e.shiftKey?'cycleprev':'cyclenext';if(m){e.preventDefault();window.ipc.postMessage('key\t'+m);}}catch(err){}});
var rbMediaLast='';function rbMediaScan(){try{
var els=document.querySelectorAll('audio,video'),playing=false,muted=true,vol=100,first=true;
for(var i=0;i<els.length;i++){var e=els[i];if(!e.paused&&!e.ended){if(first){muted=!!e.muted||e.volume===0;vol=Math.round(e.volume*100);first=false;}playing=true;}}
var title='';try{var md=window.navigator&&navigator.mediaSession&&navigator.mediaSession.metadata;if(md&&md.title)title=String(md.title);}catch(x){}
var s=JSON.stringify({p:playing?1:0,m:muted?1:0,v:vol,t:title});
if(s!==rbMediaLast){rbMediaLast=s;window.ipc.postMessage('media\t'+s);}
}catch(e){}}
document.addEventListener('mousedown',function(){try{window.ipc.postMessage('paneloutside');}catch(e){}},true);
try{var rbMoT=0;var rbMo=new MutationObserver(function(){try{if(rbMoT)clearTimeout(rbMoT);rbMoT=setTimeout(rbMediaScan,400);}catch(e){}});var rbObs=function(){try{rbMo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}};if(document.documentElement)rbObs();else document.addEventListener('DOMContentLoaded',rbObs);}catch(e){}
['play','pause','volumechange','ended'].forEach(function(n){document.addEventListener(n,function(){rbMediaScan();},true);});
setInterval(rbMediaScan,1000);
// Diagnostics only: count page script exceptions (message content
// is never collected). Resource-load failures are NOT counted here:
// whether a request was blocked is decided and recorded in Rust.
window.addEventListener('error',function(){try{rbJsErr++;var now=Date.now();if(now-rbJsErrLast>2000){rbJsErrLast=now;window.ipc.postMessage('jserr\t'+rbJsErr);}}catch(e){}});
window.__rbApplyCosmeticCss=function(css,forUrl){try{
if(forUrl&&location.href!==forUrl)return;
var st=document.getElementById('rb-cosmetic');
if(!css){if(st)st.remove();return;}
var apply=function(){try{var el=document.getElementById('rb-cosmetic');if(!el){el=document.createElement('style');el.id='rb-cosmetic';(document.head||document.documentElement).appendChild(el);}if(el.textContent!==css)el.textContent=css;}catch(e){}};
if(document.head)apply();else{var rbCo=new MutationObserver(function(){if(document.head){rbCo.disconnect();apply();}});try{rbCo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}document.addEventListener('DOMContentLoaded',function(){apply();},{once:true});}
}catch(e){}};
var rbCosUrl='',rbCosInitFor='',rbSweepKey='',rbSweepTimer=0,rbSweepLast=0;
function rbCosmeticRequest(){try{var loc=location.href||'';if(loc.indexOf('http')!==0||loc===rbCosUrl)return;rbCosUrl=loc;rbSweepKey='';window.ipc.postMessage('cosmetic\t'+loc);}catch(e){}}
function rbCosmeticSweep(){try{
var loc=location.href||'';if(loc.indexOf('http')!==0||!window.__rbAdblockActive||document.readyState!=='complete')return;var rbNow=Date.now();if(rbNow-rbSweepLast<2000)return;rbSweepLast=rbNow;
var els=document.querySelectorAll('*');if(!els.length)return;
var cs={},is2={},n=0;
for(var i=0;i<els.length&&n<6000;i++){var e=els[i];n++;try{if(e.className&&typeof e.className==='string'){var parts=e.className.split(/\s+/);for(var j=0;j<parts.length;j++){if(parts[j])cs[parts[j]]=1;}}}catch(x){}try{if(e.id)is2[e.id]=1;}catch(x){}}
var c=Object.keys(cs).slice(0,2048),d=Object.keys(is2).slice(0,2048);
var key=loc+'\n'+c.join(' ')+'\n'+d.join(' ');
if(key===rbSweepKey)return;rbSweepKey=key;
window.ipc.postMessage('cosmeticsweep\t'+JSON.stringify({u:loc,c:c,i:d}));
}catch(e){}}
function rbCosmeticSweepSoon(){try{if(rbSweepTimer)clearTimeout(rbSweepTimer);rbSweepTimer=setTimeout(rbCosmeticSweep,600);}catch(e){}}
try{var rbCosMo=new MutationObserver(function(){rbCosmeticSweepSoon();});var rbCosObs=function(){try{rbCosMo.observe(document.documentElement,{childList:true,subtree:true});}catch(e){}};if(document.documentElement)rbCosObs();else document.addEventListener('DOMContentLoaded',rbCosObs,{once:true});}catch(e){}
rbCosmeticRequest();
try{if(/(^|\.)youtube\.com$/.test(location.hostname)){
try{Object.defineProperty(window,'ytInitialPlayerResponse',{configurable:true,get:function(){return this.__rbYtResp;},set:function(v){try{if(window.__rbAdblockActive&&v&&v.adPlacements){delete v.adPlacements;rbYtStrip();}}catch(e){}this.__rbYtResp=v;}});}catch(e){}
var rbOrigFetch=window.fetch;
if(rbOrigFetch){window.fetch=function(){var a=arguments,u='';try{u=String((a[0]&&a[0].url)||a[0]||'');}catch(e){}
var p=rbOrigFetch.apply(this,a);
if(window.__rbAdblockActive&&u.indexOf('/youtubei/')>=0){return p.then(function(res){try{return res.clone().json().then(function(j){try{if(j&&j.adPlacements){delete j.adPlacements;rbYtStrip();return new Response(JSON.stringify(j),{status:res.status,headers:{'Content-Type':'application/json'}});}}catch(e){}return res;},function(){return res;});}catch(e){return res;}});}
return p;};}
try{var rbXhrOpen=XMLHttpRequest.prototype.open,rbXhrSend=XMLHttpRequest.prototype.send;
XMLHttpRequest.prototype.open=function(m,u){try{this.__rbUrl=String(u||'');}catch(e){}return rbXhrOpen.apply(this,arguments);};
XMLHttpRequest.prototype.send=function(){var self=this;try{if(window.__rbAdblockActive&&self.__rbUrl&&self.__rbUrl.indexOf('/youtubei/')>=0&&(self.responseType===''||self.responseType==='text')){self.addEventListener('load',function(){try{var t=self.responseText;if(t&&t.indexOf('adPlacements')>=0){var j=JSON.parse(t);if(j&&j.adPlacements){delete j.adPlacements;rbYtStrip();var txt=JSON.stringify(j);Object.defineProperty(self,'responseText',{configurable:true,get:function(){return txt;}});}}}catch(e){}});}}catch(e){}return rbXhrSend.apply(this,arguments);};}
catch(e){}
}}catch(e){}
var rbWheelAcc=0,rbWheelTimer=0;
document.addEventListener('wheel',function(e){try{if(!e.ctrlKey)return;e.preventDefault();rbWheelAcc+=e.deltaY;if(rbWheelTimer)clearTimeout(rbWheelTimer);rbWheelTimer=setTimeout(function(){var a=rbWheelAcc;rbWheelAcc=0;if(a<=-40)window.ipc.postMessage('key\tzoomin');else if(a>=40)window.ipc.postMessage('key\tzoomout');},120);}catch(x){}},{capture:true,passive:false});
}catch(e){}