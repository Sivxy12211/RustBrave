;function rbIpc(m){try{window.ipc.postMessage(m);}catch(e){}}
var q=document.getElementById('q'),sugBox=document.getElementById('suggest'),sugItems=[],sugSel=-1,sugTimer=0;
function rbSugRender(){sugBox.innerHTML='';sugItems.forEach(function(it,i){var b=document.createElement('button');b.type='button';b.className='sugg'+(i===sugSel?' sel':'');b.id='sugopt'+i;b.setAttribute('role','option');b.setAttribute('aria-selected',i===sugSel?'true':'false');var t=document.createElement('span');t.className='sgt';t.textContent=it.t||it.u;b.appendChild(t);var u=document.createElement('span');u.className='sgu';u.textContent=it.u;b.appendChild(u);b.addEventListener('mousedown',function(e){e.preventDefault();rbIpc('go\t'+it.u);rbSugHide();});sugBox.appendChild(b);});sugBox.hidden=!sugItems.length;q.setAttribute('aria-expanded',sugItems.length?'true':'false');if(sugSel>=0)q.setAttribute('aria-activedescendant','sugopt'+sugSel);else q.removeAttribute('aria-activedescendant');}
function rbSugHide(){sugBox.hidden=true;sugSel=-1;q.setAttribute('aria-expanded','false');q.removeAttribute('aria-activedescendant');}
window.rbSuggest=function(d){if(!d||d.for!==q.value)return;sugItems=d.items||[];sugSel=-1;rbSugRender();};
window.rbSuggestRemote=function(d){if(!d||d.for!==q.value)return;(d.items||[]).forEach(function(it){if(!sugItems.some(function(x){return x.u===it.u;}))sugItems.push(it);});if(sugItems.length>8)sugItems=sugItems.slice(0,8);rbSugRender();};
q.addEventListener('input',function(){clearTimeout(sugTimer);var v=q.value;sugTimer=setTimeout(function(){if(q.value!==v)return;if(!v.trim()){rbSugHide();return;}rbIpc('suggest\t'+v);},120);});
q.addEventListener('blur',function(){setTimeout(rbSugHide,150);});
q.addEventListener('keydown',function(e){if(e.key==='ArrowDown'&&sugItems.length){e.preventDefault();sugSel=(sugSel+1)%sugItems.length;rbSugRender();}else if(e.key==='ArrowUp'&&sugItems.length){e.preventDefault();sugSel=(sugSel<=0?sugItems.length-1:sugSel-1);rbSugRender();}else if(e.key==='Escape'){rbSugHide();}});
document.getElementById('f').onsubmit=function(e){e.preventDefault();var v=q.value;if(sugSel>=0&&sugItems[sugSel])v=sugItems[sugSel].u;rbIpc('go\t'+v);rbSugHide();};
function el(tag,cls,txt){var e=document.createElement(tag);if(cls)e.className=cls;if(txt!=null)e.textContent=txt;return e;}
function rbLetter(s){var c=String(s||'?').trim().charAt(0);return (c||'?').toUpperCase();}
function rbHue(s){var h=0;for(var i=0;i<s.length;i++)h=(h*31+s.charCodeAt(i))%360;return h;}
var topsEl=document.getElementById('tops'),marksEl=document.getElementById('marks'),recentEl=document.getElementById('recent');
var shLbl=document.getElementById('shlbl'),bkLbl=document.getElementById('bklbl'),rcLbl=document.getElementById('rclbl');
var modal=document.getElementById('topmodal'),mTitle=document.getElementById('mtitle'),mName=document.getElementById('mname'),mUrl=document.getElementById('murl'),mErr=document.getElementById('merr');
var editing=-1,menu=null,undoData=null,toastTimer=0,lastFocus=null;
function closeMenu(){if(menu){menu.remove();menu=null;}var ks=document.querySelectorAll('.kebab[aria-expanded="true"]');for(var i=0;i<ks.length;i++)ks[i].setAttribute('aria-expanded','false');}
function showErr(t){mErr.textContent=t||'';mErr.hidden=!t;}
function openMenu(i,wrap){closeMenu();var m=el('div','tmenu');m.setAttribute('role','menu');m.setAttribute('aria-label','Shortcut options');
 function item(label,fn,opts){var b=el('button','tmi'+(opts&&opts.danger?' danger':''),label);b.type='button';b.setAttribute('role','menuitem');if(opts&&opts.disabled){b.disabled=true;}else{b.onclick=function(e){e.stopPropagation();closeMenu();fn();};}m.appendChild(b);return b;}
 item('Edit',function(){startEdit(i);});
 item('Move left',function(){rbIpc('topmove\t'+JSON.stringify({from:i,to:i-1}));},{disabled:i===0});
 item('Move right',function(){rbIpc('topmove\t'+JSON.stringify({from:i,to:i+1}));},{disabled:i>=(S||[]).length-1});
 item('Remove',function(){rbIpc('topremove\t'+i);},{danger:true});
 wrap.appendChild(m);menu=m;var f=m.querySelector('button:not([disabled])');if(f)f.focus();
}
function renderTops(){closeMenu();topsEl.innerHTML='';shLbl.hidden=!!INC;topsEl.hidden=!!INC;
 if(INC)return;
 (S||[]).forEach(function(s,i){
  var wrap=el('div','tilewrap');
  var btn=el('button','tile');btn.type='button';btn.draggable=true;btn.title=(s.t||s.u)+' - '+s.u;btn.setAttribute('aria-label','Open '+(s.t||s.u));btn.style.animationDelay=(i*24)+'ms';
  btn.onclick=function(){rbIpc('go\t'+s.u);};
  btn.addEventListener('dragstart',function(e){try{e.dataTransfer.setData('text/plain',String(i));e.dataTransfer.effectAllowed='move';}catch(x){}wrap.classList.add('dragging');});
  btn.addEventListener('dragend',function(){wrap.classList.remove('dragging');});
  wrap.addEventListener('dragover',function(e){e.preventDefault();try{e.dataTransfer.dropEffect='move';}catch(x){}wrap.classList.add('drop');});
  wrap.addEventListener('dragleave',function(){wrap.classList.remove('drop');});
  wrap.addEventListener('drop',function(e){e.preventDefault();wrap.classList.remove('drop');var from=-1;try{from=parseInt(e.dataTransfer.getData('text/plain'),10);}catch(x){}if(from>=0&&from!==i)rbIpc('topmove\t'+JSON.stringify({from:from,to:i}));});
  var ico;
  if(s.f){ico=document.createElement('img');ico.src=s.f;ico.alt='';ico.draggable=false;ico.className='ico';}
  else{ico=el('span','ico ph',rbLetter(s.t||s.u));ico.style.setProperty('--h',String(rbHue(s.u)));}
  btn.appendChild(ico);btn.appendChild(el('span','lbl',s.t||s.u));
  var keb=el('button','kebab','\u22EE');keb.type='button';keb.setAttribute('aria-haspopup','menu');keb.setAttribute('aria-expanded','false');keb.setAttribute('aria-label','Options for '+(s.t||s.u));
  keb.onclick=function(e){e.stopPropagation();var open=menu&&menu.parentNode===wrap;closeMenu();if(!open){openMenu(i,wrap);keb.setAttribute('aria-expanded','true');}};
  wrap.appendChild(btn);wrap.appendChild(keb);topsEl.appendChild(wrap);
 });
 var add=el('button','tile tile-add');add.type='button';add.setAttribute('aria-label','Add shortcut');
 add.appendChild(el('span','ico','+'));add.appendChild(el('span','lbl','Add site'));
 add.onclick=function(){startAdd();};
 topsEl.appendChild(add);
}
function renderChips(){
 marksEl.innerHTML='';recentEl.innerHTML='';
 var b=B||[],t=(INC?[]:(T||[]));
 bkLbl.hidden=!b.length;marksEl.hidden=!b.length;
 rcLbl.hidden=!t.length;recentEl.hidden=!t.length;
 b.forEach(function(x,i){var btn=el('button','mark');btn.type='button';btn.style.animationDelay=(i*24)+'ms';btn.onclick=function(){rbIpc('go\t'+x.u);};if(x.f){var img=document.createElement('img');img.src=x.f;img.alt='';img.draggable=false;img.className='chipico';btn.appendChild(img);}btn.appendChild(el('span',null,x.t||x.u));marksEl.appendChild(btn);});
 t.forEach(function(x,i){var btn=el('button','mark mark-recent');btn.type='button';btn.style.animationDelay=(i*24)+'ms';btn.onclick=function(){rbIpc('go\t'+x.u);};if(x.f){var img=document.createElement('img');img.src=x.f;img.alt='';img.draggable=false;img.className='chipico';btn.appendChild(img);}btn.appendChild(el('span',null,x.t||x.u));recentEl.appendChild(btn);});
}
function startAdd(){lastFocus=document.activeElement;editing=-1;mTitle.textContent='Add site';mName.value='';mUrl.value='';showErr('');modal.hidden=false;setTimeout(function(){mUrl.focus();},20);}
function startEdit(i){var s=(S||[])[i];if(!s)return;lastFocus=document.activeElement;editing=i;mTitle.textContent='Edit site';mName.value=s.t||'';mUrl.value=s.u||'';showErr('');modal.hidden=false;setTimeout(function(){mName.focus();mName.select();},20);}
function closeModal(){if(modal.hidden)return;modal.hidden=true;editing=-1;showErr('');if(lastFocus&&lastFocus.focus)lastFocus.focus();lastFocus=null;closeMenu();}
document.getElementById('mcancel').onclick=closeModal;
document.getElementById('msave').onclick=function(){
 var u=mUrl.value.trim();
 if(!u){showErr('Enter a web address such as example.com.');mUrl.focus();return;}
 if(editing>=0)rbIpc('topedit\t'+JSON.stringify({i:editing,t:mName.value,u:u}));
 else rbIpc('topadd\t'+JSON.stringify({t:mName.value,u:u}));
};
modal.addEventListener('mousedown',function(e){if(e.target===modal)closeModal();});
[mName,mUrl].forEach(function(inp){inp.addEventListener('keydown',function(e){if(e.key==='Enter'){e.preventDefault();document.getElementById('msave').click();}});});
function rbToast(msg,data){var t=document.getElementById('toast');document.getElementById('toastmsg').textContent=msg;undoData=data||null;document.getElementById('undobtn').hidden=!undoData;t.hidden=false;clearTimeout(toastTimer);toastTimer=setTimeout(function(){t.hidden=true;},5000);}
document.getElementById('undobtn').onclick=function(){if(undoData)rbIpc('topundo\t'+JSON.stringify(undoData));undoData=null;document.getElementById('toast').hidden=true;};
document.addEventListener('keydown',function(e){if(e.key!=='Escape')return;if(menu){closeMenu();}else if(!modal.hidden){closeModal();}});
document.addEventListener('mousedown',function(e){if(menu&&!menu.contains(e.target)&&!(e.target.classList&&e.target.classList.contains('kebab')))closeMenu();},true);
window.rbTopRender=function(list){S=list||[];renderTops();};
window.rbTopError=function(msg){showErr(msg);};
window.rbTopSaved=function(){closeModal();};
window.rbTopToast=function(msg,data){rbToast(msg,data);};
window.rbWallpaper=function(u){var b=document.body;if(!u){b.classList.remove('has-wall');b.style.removeProperty('--nt-wall');return;}b.style.setProperty('--nt-wall','url('+u+')');b.classList.add('has-wall');};
if(INC){var inn=document.getElementById('incnote');if(inn)inn.hidden=false;}
renderTops();renderChips();
