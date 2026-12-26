'use strict';
const $=s=>document.querySelector(s), el=id=>document.getElementById(id);
const icons={
 plus:'M12 5v14M5 12h14',search:'M20 20l-5-5M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0',
 panel:'M3 4h18v16H3zM9 4v16',power:'M12 2v10M6 5a9 9 0 1 0 12 0',
 folder:'M2 6q0-2 2-2h5l3 3h8q2 0 2 2v9q0 2-2 2H4q-2 0-2-2z',
 close:'M6 6l12 12M6 18L18 6',refresh:'M21 10a9 9 0 1 0-1 7M21 4v6h-6',
 down:'M6 9l6 6 6-6',up:'M12 20V4M5 11l7-7 7 7',stop:'M6 6h12v12H6z',
 code:'M7 6l-6 6 6 6M17 6l6 6-6 6M14 3l-4 18',
 bug:'M7 11a5 5 0 0 1 10 0v5a5 5 0 0 1-10 0zM3 13h4m10 0h4M3 7l4 3m10 0 4-3M3 20l4-3m10 0 4 3M8 3l2 3m4 0 2-3M12 13v7',
 test:'M12 2l9 4v6q-1 6-9 10-8-4-9-10V6zM8 12l3 3 5-6',
 arrow:'M6 18L18 6M6 6h12v12',file:'M5 2h9l5 5v15H5zM14 2v6h5',
 claude:'M12 1v22M1 12h22M4 4l16 16M4 20L20 4M8 2l8 20M2 8l20 8M2 16l20-8M8 22l8-20',
 codex:'M12 2l10 6v9l-10 5-10-5V8zM7 10l3 3-3 3m6-1h4'
};
const icon=(name,size=17)=>'<svg aria-hidden="true" width="'+size+'" height="'+size+'" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="'+(name==='stop'?'currentColor':'none')+'"><path d="'+icons[name]+'"/></svg>';
document.querySelectorAll('[data-icon]').forEach(n=>n.insertAdjacentHTML('afterbegin',icon(n.dataset.icon)));
let en=(localStorage.getItem('navo.locale')??localStorage.getItem('pairkeel.locale'))!=='zh-CN', config, list=[], current=null, selected='', busy=false, timer, lastRender='', lastList='', fileEpoch=0;
const task=el('task'),peer=el('peer'),lead=el('lead'), log=el('log'),article=$('article');
const t=key=>en?key:(Object.hasOwn(zhCN,key)?zhCN[key]:key);
const format=(key,values)=>t(key).replace(/\{(\w+)\}/g,(_,name)=>values[name]);
const label=s=>t(({queued:'Queued',running:'Running',completed:'Done',failed:'Failed',cancelled:'Stopped'})[s]);
const active=r=>r&&['queued','running'].includes(r.status);
const agent=a=>a==='claude'?'Claude Code':'Codex';
function node(tag,text,cls,parent){
 const n=document.createElement(tag);n.textContent=text||'';n.className=cls||'';parent?.append(n);return n;
}
function warn(e){
 el('toast').textContent=t(e.message||e);el('toast').hidden=false;
 clearTimeout(timer);timer=setTimeout(()=>el('toast').hidden=true,4200);
}
async function api(path,body){
 const r=await fetch('/api/'+path,body?{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)}:{cache:'no-store'});
 if(r.status===202)return;
 const data=await r.json();if(!r.ok)throw Error(t(data.error||r.statusText));
 return data;
}
function connection(ok){
 $('.service').classList.toggle('online',ok);
 el('mode').textContent=ok?(config.mock?t('Mock mode'):t('Local server online')):t('Disconnected');
}
function preferences(){
 const engine=profile(lead.value)?.engine||'claude',a=profile(lead.value)?.name||agent(engine),b=profile(reviewer.value)?.name||'—';
 el('leadIcon').innerHTML=icon(engine);el("leadIcon").className=engine;
 el('sub').textContent=format(peer.checked?'{lead} leads · {peer} reviews':'{lead} works independently',{lead:a,peer:b});
}
function translate(){
 document.documentElement.lang=en?'en':'zh-CN';
 document.querySelectorAll('[data-t]').forEach(n=>n.textContent=t(n.dataset.t));
 el('lang').textContent=en?'ZH':'EN';
 el('lang').title=t('Switch language');
 el('lang').setAttribute('aria-label',el('lang').title);
 document.querySelectorAll('[data-label]').forEach(n=>n.setAttribute('aria-label',t(n.dataset.label)));
 el('query').placeholder=t('Search projects and chats');
 for(const [id,s] of Object.entries({menu:'Toggle sidebar',quit:'Stop server',refresh:'Refresh',close:'Close',dismiss:'Close',files:'Workspace'})){
  el(id).title=t(s);el(id).setAttribute('aria-label',t(s));
 }
 el('templates').replaceChildren();
 for(const [kind,title,prompt] of [
 ['code','Explore code','Map this project’s structure, stack, entry points and execution flow.'],
 ['bug','Find bugs','Find reproducible bugs, explain their causes and suggest fixes.'],
 ['test','Add tests','Add edge case tests for the core logic and run the suite.']]){
  const btn=node('button',t(title),'',el('templates'));
  btn.insertAdjacentHTML('afterbegin',icon(kind,20));btn.insertAdjacentHTML('beforeend',icon('arrow',15));
  btn.onclick=()=>{task.value=t(prompt);task.focus();};
 }
 selectors(lead.value,reviewer.value,flow.value);preferences();lastList=lastRender='';sidebar();render();if(config)connection(true);navigation();paint(true);
}
function render(){
 const r=current, running=active(r), follow=r?.status==='completed'&&r.workspace===config?.workspace;
 const key=JSON.stringify([!!config,r?.id,r?.status,r?.events.length,r?.live,busy]);
 if(lastRender===key)return;lastRender=key;
 $('main').classList.toggle('active',!!r);
 if(el('hero').hidden!==!!r)el('hero').hidden=!!r;el('templates').hidden=!!r;log.hidden=!r;
 el('title').textContent=r?runLabel(r)+' · '+r.task:t('New task');
 el('send').innerHTML=icon(running?'stop':'up',21);
 el('send').title=running?t('Stop task'):t('Send');
 el('send').setAttribute('aria-label',el('send').title);
 el('send').classList.toggle('stop',!!running);el('send').disabled=busy||!config;
 task.disabled=!!running||busy;el('suite').disabled=el('repairs').disabled=task.disabled;checkNotice();
 lockSelectors();
 task.placeholder=running?t('Task in progress…'):follow?t('Continue this conversation…'):t('Describe a task, paste code or an error…');
 el('hint').textContent=running?t('Stopping keeps existing file changes'):follow?t('Recent context included · Enter to send'):t('Enter to send   ·   Shift + Enter for a new line');
 el('transcript').hidden=!r?.transcript_path;
 if(!r)return;
 el('transcript').href='/api/sessions/'+r.id+'/transcript';
 const assigned=engine=>[r.assignment?.lead,r.assignment?.reviewer].find(p=>p?.engine===engine)?.name||agent(engine);
 const bottom=log.scrollHeight-log.scrollTop-log.clientHeight<80||article.dataset.id!==r.id;
 const expanded=[...article.querySelectorAll('details')].map(d=>d.open);
 if(article.dataset.id!==r.id)expanded.length=0;
 article.dataset.id=r.id;article.replaceChildren();
 if(r.assignment){
   const a=r.assignment;
   node('div',[a.workflow?.name,a.lead.name+(a.lead.model?' / '+a.lead.model:''),a.reviewer?'→ '+a.reviewer.name:'',r.usage?(' · '+(r.usage[0]+r.usage[1]).toLocaleString(document.documentElement.lang)+t(' tokens')):''].filter(Boolean).join('  '),'meta',article);
 }
 if(r.parent_id)node('button','↖ '+t('Previous')+' · '+(list.find(x=>x.id===r.parent_id)?.task||''),'prior',article).onclick=()=>openSession(r.parent_id);
 if(r.assignment){
  const a=r.assignment,d=node('details','','audit',article);d.open=!!expanded[0];
  node('summary',t('Run configuration'),'',d);
  for(const p of [a.lead,a.reviewer].filter(Boolean)){
   node('div',p.name+' · '+agent(p.engine)+' · '+(p.model||t('Default model'))+'\n'+p.instructions,'content',d);
  }
  if(a.workflow)node('div',a.workflow.name+' · '+a.workflow.rounds+t(' round limit')+'\n'+a.workflow.brief,'content',d);
 }
 node('div',r.task,'question content',article);
 let turn=null,index=r.assignment?1:0;
 for(const e of r.events){
  if(e.type==='delivery'){
   const item=milestone(e,article);
   if(item)item.open=!!expanded[index++];
  }
  if(e.type==='turn_started')turn=e;
  if(e.type==='turn_finished'||e.type==='message'){
   const d=node('details','','',article);d.open=!!expanded[index++];
   const m=e.message;
   const caption=m?assigned(m.from)+' → '+assigned(m.to)+(e.auto?t(' · Relay'):''):'#'+e.turn+'  '+assigned(e.agent)+' · '+(e.duration_ms/1000).toFixed(1)+' s';
   node('summary',caption,'',d);node('div',m?m.text:e.raw_output,'content',d);
   if(!m)turn=null;
  }
 }
 if(r.delivery)evidence(r,article);
 const role=turn?.agent||r.lead_agent;
 const by=node('div',(r.delivery&&running&&!turn?'Navo':assigned(role))+' · '+(r.status==='completed'?t('Final response'):runLabel(r)),'by '+role,article);
 by.insertAdjacentHTML('afterbegin',icon(role,21));
 if(running)node('i','',r.status,by);
 if(r.output)node('button',t('Copy'),'',by).onclick=()=>navigator.clipboard.writeText(r.output).then(()=>warn(t('Copied'))).catch(warn);
 node('div',r.error||r.output||r.live||(r.status==='queued'?t('Waiting for workspace…'):''),'content '+(r.error?'error':''),article);
 if(['failed','cancelled'].includes(r.status))node('button',t('Edit and retry'),'',article).onclick=()=>{task.value=r.task;task.focus();};
 if(bottom)log.scrollTop=log.scrollHeight;
}
let epoch=0;
const drafts=new Map();
async function openSession(id,record,initial=false,folder=null){
 if(busy&&!record)return;
 const ticket=++epoch;
 try{
  const next=id?(record||await api('sessions/'+id)):null;
  if(ticket!==epoch)return;
  if(!initial)page="chat";
  if(next?.assignment&&(!profile(next.assignment.lead.id)?.enabled||(next.assignment.reviewer&&!profile(next.assignment.reviewer.id)?.enabled)||(next.assignment.workflow&&!catalog.workflows.some(f=>f.id===next.assignment.workflow.id&&usable(f)))))warn(t('Previous configuration unavailable. Check the team before sending.'));
  drafts.set(draftKey(),task.value);
  selected=id;current=next;
  activateProject(next?.workspace||folder||config.workspace);
  if(next)collapsed.delete(next.workspace);
  task.value=drafts.get(draftKey())||'';

  el('suite').value=next?.delivery?.suite||'';el('repairs').value=next?.delivery?.repairs??1;
  peer.checked=next?.peer_review??((localStorage.getItem('agentHub.peerReview')??String(config.peer_review))==='true');
  if(innerWidth<=800)document.body.classList.remove('fold');
  selectors(next?.assignment?.lead.id||next?.lead_agent||localStorage.getItem('agentHub.lead')||config.lead_agent,next?.assignment?.reviewer?.id,next?.assignment?.workflow?.id);
  lastRender="";preferences();sidebar();render();showFiles();navigation();paint(true);
  if(!active(next))task.focus();
 }catch(e){warn(e);}
}
async function sync(){
 const ticket=epoch;
 try{
  if(!config){
   [config,catalog,folders]=await Promise.all([api('config'),api('registry'),api('projects')]);
   const previous=localStorage.getItem('hub.folder.'+folders[0]);
   if(folders.includes(previous))config.workspace=previous;
   el('path').title=el('path').textContent=config.workspace;
   await openSession('',null,true);
  }
  const rows=await api('sessions');connection(true);
  allSessions=rows;filterProject();sidebar();paint();
  if(ticket===epoch&&selected&&!busy&&active(current)){
   const next=await api('sessions/'+selected);
   if(ticket===epoch&&!busy){current=next;render();if(!active(next))showFiles();}
  }
 }catch(e){connection(false);if(!config)warn(e);}
 setTimeout(sync,active(current)?400:list.some(active)?900:2600);
}
async function submit(){
 if(busy||!config)return;
 const text=task.value.trim();
 if(!active(current)&&!text){task.focus();return;}
 busy=true;render();
 try{
  if(active(current)){
   await api('sessions/'+selected+'/cancel',{});return;
  }
  const parent=current?.status==='completed'&&current.workspace===config.workspace?selected:null;
  if(!folders.includes(config.workspace))throw Error(t("Re-add this project first"));
  if(!lead.value||(peer.checked&&!reviewer.value))throw Error(t('Enable matching agents first'));
  const r=await api('sessions',{task:text,project:config.workspace,delivery:el('suite').value?{suite:el('suite').value,repairs:Number(el('repairs').value)}:null,profile_id:lead.value,peer_review:peer.checked,reviewer_id:reviewer.value||null,workflow_id:flow.value||null,revision:catalog.revision,parent_id:parent});
  task.value='';allSessions=[r,...allSessions.filter(x=>x.id!==r.id)];await openSession(r.id,r);
 }catch(e){warn(e);}finally{busy=false;render();}
}
async function showFiles(){
 const ticket=++fileEpoch;
 if(el('drawer').hidden)return;
 const tree=el('tree'),base='sessions/'+(selected||'current');
 tree.replaceChildren();
 try{
  const folder=encodeURIComponent(config.workspace);
  const files=await api(base+'/files?project='+folder);
  if(ticket!==fileEpoch)return;
  if(!files.length)node('div',t('No files yet'),'empty',tree);
  for(const f of files){
   const btn=node('button','','',tree);btn.innerHTML=icon('file');
   node('span',f.path,'',btn);btn.title=f.path;
   node('small',f.size<1024?f.size+' B':(f.size/1024).toFixed(1)+' KB','',btn);
   btn.onclick=async()=>{
    try{
     const data=await api(base+'/file?project='+folder+'&path='+encodeURIComponent(f.path));
     if(ticket!==fileEpoch)return;
     el('filename').textContent=f.path+(data.truncated?t(' (truncated)'):'');
     el('source').textContent=data.content;$('dialog').showModal();el('source').scrollTop=0;
    }catch(e){warn(e);}
   };
  }
 }catch(e){warn(e);}
}
el('dismiss').onclick=()=>$('dialog').close();
el('files').onclick=()=>{el('drawer').hidden=!el('drawer').hidden;showFiles();};
el('close').onclick=()=>{el('drawer').hidden=true;fileEpoch++;};
el('refresh').onclick=showFiles;
el('menu').onclick=el('shade').onclick=()=>document.body.classList.toggle('fold');
el('query').oninput=sidebar;
el('new').onclick=()=>{if(config&&!busy){if(!selected&&page==='chat')task.value='';el('query').value='';openSession('');}};
el('send').onclick=submit;
task.onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing&&e.keyCode!==229){e.preventDefault();submit();}};
document.onkeydown=e=>{
 if(!document.querySelector('dialog[open]')&&(e.ctrlKey||e.metaKey)&&e.key.toLowerCase()==='k'){e.preventDefault();el('new').click();}
 if(e.key==='Escape'&&!document.querySelector('dialog[open]')){el('close').click();if(innerWidth<=800)document.body.classList.remove('fold');}
};

el('lang').onclick=()=>{en=!en;localStorage.setItem('navo.locale',en?'en':'zh-CN');el('toast').hidden=true;translate();if(config)activateProject(config.workspace);showFiles();};
el('quit').onclick=async()=>{
 if(confirm(t('Stop the local service?'))){
  try{await api('shutdown',{});connection(false);window.close();}catch(e){warn(e);}
 }
};

// Two braided ribbons. Cache the fine strands and animate only the travelling lights.
function artwork(){
 const c=$('canvas'),ctx=c.getContext('2d'),{sin,cos,PI}=Math;
 const base=document.createElement('canvas');base.width=c.width;base.height=c.height;
 const g=base.getContext('2d');g.globalCompositeOperation='lighter';
 const point=(a,v)=>{
  const x=238*cos(a),y=91*sin(a*2),twist=a*3+v*.85;
  return [750+x+29*cos(twist)*v+v*18,193+y+v*(30+22*sin(twist))];
 };
 const grad=g.createLinearGradient(460,0,1040,0);
 grad.addColorStop(0,'#33d7ff');grad.addColorStop(.46,'#468bff');grad.addColorStop(1,'#aa65ff');
 g.strokeStyle=g.fillStyle=grad;
 let seed=773;
 function rand(){seed=seed*16807%2147483647;return seed/2147483647;}
 for(let i=0;i<74;i++){
  let v=i/37-1;
  g.beginPath();
  for(let j=0;j<=520;j++){
   const a=PI*j/260,[x,y]=point(a,v);
   g.lineTo(x,y);
   if(rand()<.13){g.globalAlpha=rand()*.75;g.fillRect(x+rand()*8,y+rand()*6,2,2);}
  }
  g.lineWidth=i%12?1:2.5;g.globalAlpha=i%12?.16:.6;g.stroke();
 }
 for(let i=0;i<1250;i++){
  const [x,y]=point(rand()*PI*2,rand()*2-1),s=rand()*3;
  g.globalAlpha=rand()*.7;g.fillRect(x+(rand()-.5)*250,y+(rand()-.5)*120,s,s);
 }
 const reduced=matchMedia('(prefers-reduced-motion: reduce)').matches;
 let last=-100;
 function frame(ms){
  if(!reduced&&!el('hero').hidden&&page==='chat')requestAnimationFrame(frame);
  if(ms-last<42)return;last=ms;
  ctx.clearRect(0,0,c.width,c.height);
  ctx.globalAlpha=.5;ctx.filter='blur(22px)';ctx.drawImage(base,0,0);
  ctx.filter='none';ctx.globalAlpha=1;ctx.drawImage(base,0,0);
  for(let i=0;i<6;i++){
   const [x,y]=point(ms*.00056+i*PI/3,sin(i)*.82);
   const glow=ctx.createRadialGradient(x,y,0,x,y,30);
   glow.addColorStop(0,'#fff');glow.addColorStop(.14,'#c0efff');glow.addColorStop(1,'#618aff00');
   ctx.fillStyle=glow;ctx.fillRect(x-30,y-30,60,60);
  }
 }
 frame(0);
 new MutationObserver(()=>{if(!el('hero').hidden&&!reduced&&page==='chat')requestAnimationFrame(frame);}).observe(el('hero'),{attributes:true,attributeFilter:['hidden']});
}
