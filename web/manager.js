// Management views share the existing session polling loop and composer.
let catalog={revision:0,profiles:[],workflows:[]},page='overview',fingerprint='';
let filterId='';
const manager=el('manager'),flow=el('flow'),reviewer=el('reviewer');
const pages={
 overview:['Overview','M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z'],
 profiles:['Agents','M4 7h16v13H4zM12 3v4M9 12v2m6-2v2M1 12v4m22-4v4'],
 delivery:['Delivery','M12 2l9 4v6q-1 6-9 10-8-4-9-10V6zM8 12l3 3 5-6'],
 board:['Task board','M3 4h18v16H3zM9 4v16M15 4v16M5 8h2m4 0h2m4 0h2'],
 workflows:['Workflows','M3 4h6v6H3zM15 14h6v6h-6zM9 7h6q3 0 3 3v4M6 10v4q0 3 3 3h6'],
 monitor:['Activity','M2 12h5l3-9 4 18 3-9h5']
};
const profile=id=>catalog.profiles.find(p=>p.id===id);
const usable=f=>profile(f.lead)?.enabled&&(!f.reviewer||profile(f.reviewer)?.enabled);
const enabled=()=>catalog.profiles.filter(p=>p.enabled);
const metric=n=>n.toLocaleString(en?'en-US':'zh-CN');
const time=ms=>new Date(ms).toLocaleString(en?'en-GB':'zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
function action(parent,title,fn,cls=''){
 const btn=node('button',t(title),cls,parent);btn.type='button';btn.onclick=fn;return btn;
}
function options(select,rows,value){
 select.replaceChildren(...rows.map(r=>new Option(r.name,r.id)));
 if(rows.some(r=>r.id===value))select.value=value;
}
function selectors(id,review,workflow){
 const f=catalog.workflows.find(x=>x.id===workflow&&usable(x));
 options(flow,[{id:'',name:t('Custom team')},...catalog.workflows.filter(usable)],f?.id||'');
 options(lead,enabled(),f?.lead||id);
 options(reviewer,enabled().filter(p=>p.engine!==profile(lead.value)?.engine),f?.reviewer||review);
 if(f)peer.checked=!!f.reviewer;
 else if(!reviewer.value)peer.checked=false;
 lockSelectors();preferences();
}
function lockSelectors(){
 const locked=busy||!!active(current);
 flow.disabled=locked;
 lead.disabled=locked||!!flow.value;
 peer.disabled=locked||!!flow.value||!reviewer.value;
 reviewer.hidden=!peer.checked;reviewer.disabled=locked||!!flow.value;
 el('assignment').textContent=flow.value?t('Workflow settings'):t('Lead → Review');
}
lead.onchange=peer.onchange=reviewer.onchange=()=>{
 localStorage.setItem('agentHub.lead',lead.value);
 localStorage.setItem('agentHub.peerReview',peer.checked);
 selectors(lead.value,reviewer.value,'');
};
flow.onchange=()=>selectors(lead.value,reviewer.value,flow.value);
async function compose(id,workflow){
 if(!config||busy)return;
 await openSession('');
 selectors(id||lead.value,reviewer.value,workflow);
 task.focus();
}
function navigation(){
 const bar=el('sections');bar.replaceChildren();
 for(const [key,[title,path]] of Object.entries(pages)){
  icons[key]=path;
  const btn=action(bar,title,()=>{
   if(!config||busy)return;
   filterId='';++epoch;if(page==='chat')drafts.set(draftKey(),task.value);page=key;selected='';current=null;task.value=drafts.get(draftKey())||'';
   document.body.classList.remove('fold');el('close').click();
   lastRender='';navigation();sidebar();paint(true);manager.scrollTop=0;
  },page===key?'chosen':'');
  btn.id='tab-'+key;btn.insertAdjacentHTML('afterbegin',icon(key,18));
  if(['profiles','workflows','monitor'].includes(key)&&page!==key)btn.classList.add('extraNav');
 }
 const more=action(bar,bar.classList.contains('expanded')?'Less':'More',()=>{bar.classList.toggle('expanded');navigation();},'moreNav');
 more.insertAdjacentHTML('afterbegin',icon('dots',18));
}
function head(parent,title,link,fn){
 const h=node('div','','grouphead',parent);node('h3',t(title),'',h);
 if(link)action(h,link,fn,'subtle');return h;
}
function team(r){return [r.lead_name,r.reviewer_name].filter(Boolean).join(' → ');}
function row(parent,r,compact=false){
 const b=action(parent,'',()=>openSession(r.id),'taskrow');
 node('i','',r.status,b);
 const text=node('div','','rowbody',b);node('div',r.task,'oneline',text);
 node('div',[r.workflow_name,team(r),!compact&&format(r.turns===1?'{n} turn':'{n} turns',{n:r.turns}),!compact&&r.usage?metric(r.usage[0]+r.usage[1])+t(' tokens'):null].filter(Boolean).join('  ·  '),'meta oneline',text);
 node('span',runLabel(r),'badge '+r.status,b);
 node('time',time(r.created_at_ms),'meta',b);b.title=r.task;
}
function avatar(parent,p){
 const a=node('span','','avatar '+p.engine,parent);a.innerHTML=icon(p.engine,23);
}
function stateFor(p){
 if(list.some(r=>r.status==='running'&&(!r.delivery||r.active_agent)&&(r.active_agent?((r.active_agent===p.engine&&[r.lead_id,r.reviewer_id].includes(p.id))):r.lead_id===p.id)))return t('Running');
 if(!p.enabled)return t('Disabled');
 if(list.some(r=>r.status==='queued'&&[r.lead_id,r.reviewer_id].includes(p.id)))return t('Queued');
 return t('Idle');
}
function stats(parent,monitor){
 const totals=node('div','','metrics',parent);
 const measured=list.filter(r=>r.usage),sum=k=>measured.reduce((n,r)=>n+r.usage[k],0);
 const finished=list.filter(r=>r.status==='completed').length;
 const failed=list.filter(r=>r.status==='failed').length;
 const items=monitor?[
 ['Input tokens',measured.length?metric(sum(0)):'—','up'],
 ['Output tokens',measured.length?metric(sum(1)):'—','down'],
 ['Metered tasks',measured.length+' / '+list.length,'monitor'],
 ['Finished turns',list.reduce((n,r)=>n+r.turns,0),'refresh']
 ]:[
 ['Enabled agents',enabled().length,'profiles','profiles'],
 ['Running',list.filter(r=>r.status==='running').length,'monitor','monitor'],
 ['Queued',list.filter(r=>r.status==='queued').length,'board','board'],
 ['Completed',finished,'test','board']
 ];
 for(const [name,value,ico,tab] of items){
  const card=tab?action(totals,'',()=>el('tab-'+tab).click(),'metric'):node('div','','metric',totals);
  const line=node('div',t(name),'',card);line.insertAdjacentHTML('beforeend',icon(ico,19));
  node('b',String(value),'',card);
 }
 if(monitor)node('p',t('Only reported input and output tokens are counted.'),'meta',parent);
 if(!monitor&&failed)action(parent,t('Failed tasks')+' · '+failed+'  ↗',()=>el('tab-board').click(),'attention');
}
function overview(){
 stats(manager,false);
 const line=action(manager,'',()=>el('tab-delivery').click(),'featured');line.innerHTML=icon('test',20);node('b',t('Verified delivery'),'',line);node('span',t('Test → Repair → Review → Retest'),'',line);node('strong','↗','',line);
 const grid=node('div','','split',manager);
 const trend=node('div','','box',grid);
 head(trend,'Task activity','Last 7 days',()=>el('tab-monitor').click());
 const chart=node('div','','bars',trend);
 const days=Array.from({length:7},(_,i)=>{
  const d=new Date();d.setDate(d.getDate()-6+i);
  return {d,n:list.filter(r=>new Date(r.created_at_ms).toDateString()===d.toDateString()).length};
 });
 const max=Math.max(1,...days.map(x=>x.n));
 for(const {d,n} of days){
  const col=node('div','','col',chart);
  node('span',String(n),'',col);
  node('div','','bar',col).style.height=(n?Math.max(4,100*n/max):2)+'px';
  node('div',(d.getMonth()+1)+'/'+d.getDate(),'meta',col);
 }
 const roster=node('div','','box',grid);
 head(roster,'Team status','Manage ↗',()=>el('tab-profiles').click());
 for(const p of catalog.profiles.slice(0,4)){
  const b=action(roster,'',()=>edit('profiles',p),'member');avatar(b,p);
  const n=node('div','','rowbody',b);node('div',p.name,'oneline',n);
  node('div',p.model||(p.name===agent(p.engine)?t('Default model'):agent(p.engine)),'meta oneline',n);
  node('span',stateFor(p),'meta',b);
 }
 const recent=node('div','','box',manager);
 head(recent,'Recent tasks','All tasks ↗',()=>el('tab-board').click());
 list.slice(0,5).forEach(r=>row(recent,r,true));
 if(!list.length)action(recent,'Start your first task →',()=>compose(),'subtle');
}
function filtered(){
 return filterId?list.filter(r=>[r.lead_id,r.reviewer_id].includes(filterId)):list;
}
function board(){
 const grid=node('div','','kanban',manager);
 for(const [name,statuses] of [['Queued',['queued']],['Running',['running']],['Completed',['completed']],['Failed / stopped',['failed','cancelled']]]){
  const col=node('div','','lane',grid),rows=filtered().filter(r=>statuses.includes(r.status));
  const h=head(col,name);node('small',String(rows.length),'',h);
  if(!rows.length)node('div',t('No tasks'),'empty',col);
  for(const r of rows){
   const card=action(col,'',()=>openSession(r.id),'ticket');
   const top=node('div','','by',card);node('i','',r.status,top);node('span',runLabel(r),'meta',top);
   node('div',r.task,'clip',card);
   node('div',r.workflow_name||team(r),'oneline meta',card);
   node('div',time(r.created_at_ms),'meta',card);
  }
 }
}
function cards(type){
 const profiles=type==='profiles';
 const grid=node('div','','deck',manager);
 for(const p of catalog[type]){
  const card=node('div','','box person',grid);
  const h=node('div','','member',card);
  if(profiles)avatar(h,p);else h.innerHTML=icon('workflows',22);
  node('h3',p.name,'oneline',h);
  node('span',profiles?stateFor(p):usable(p)?t('Ready'):t('Unavailable'),'meta',h);
  const route=profiles?agent(p.engine)+' · '+(p.model||t('Default model')):[profile(p.lead)?.name,profile(p.reviewer)?.name].filter(Boolean).join(' → ');
  node('div',route,'route',card);
  node('div',(profiles?p.instructions:p.brief)||t('No additional instructions'),'clip meta',card);
  if(profiles){
   const count=list.filter(r=>[r.lead_id,r.reviewer_id].includes(p.id)).length;
   const link=action(card,format(count===1?'{n} linked task ↗':'{n} linked tasks ↗',{n:count}),()=>{el('tab-board').click();filterId=p.id;paint(true);},'linked');
   link.disabled=!count;
  }
  else node('div',p.reviewer?t('Up to ')+p.rounds+t(' rounds'):t('Single agent'),'meta',card);
  const buttons=node('div','','actions',card);
  action(buttons,'Edit',()=>edit(type,p));
  const run=action(buttons,profiles?'Assign ↗':'Use workflow ↗',()=>profiles?compose(p.id):compose(p.lead,p.id),'subtle');
  run.disabled=profiles?!p.enabled:!usable(p);
 }
 action(grid,profiles?'+ Register agent':'+ Create workflow',()=>edit(type),'addcard');
}
function paint(force=false){
 const chat=page==='chat';
 manager.hidden=chat;el('stage').hidden=!chat;
 if(chat){if(force&&!current)el('hero').hidden=false;return;}
 el('title').textContent=t(pages[page][0]);el('transcript').hidden=true;
 const key=JSON.stringify([page,en,config?.workspace,catalog.revision,list.map(r=>[r.id,r.status,r.active_agent,r.turns,r.usage,r.phase,r.attempt])]);
 if(!force&&fingerprint===key)return;fingerprint=key;
 manager.replaceChildren();
 const top=node('div','','pagehead',manager);
 const text=node('div','','',top);
 node('h2',t(({delivery:'Verified delivery',overview:'Workspace overview',profiles:'Agents',workflows:'Workflows',board:'Task board',monitor:'Activity'})[page]),'',text);
 const desc={delivery:'Local tests, repairs and verification records.',overview:'Local workspace · ',profiles:'Configure models, roles and instructions.',workflows:'Save reusable teams and instructions.',board:'Open a task to inspect progress or follow up.',monitor:'Inspect turns and reported usage.'};
 node('p',t(desc[page])+(page==='overview'?(config?.workspace.split(/[\\/]/).pop()||'') :''),'',text);
 const add=['profiles','workflows'].includes(page);
 action(top,add?page==='profiles'?'+ Register agent':'+ New workflow':'+ New task',()=>add?edit(page):compose(),'primary').disabled=!config;
 if(page==='overview')overview();
 else if(page==='delivery')deliveryPage(top);
 else if(page==='board'){
  const filter=node('select','','filter',manager);
  filter.setAttribute('aria-label',t('Filter by agent'));
  options(filter,[{id:'',name:t('All agents')},...catalog.profiles],filterId);
  filter.onchange=()=>{filterId=filter.value;paint(true);};
  board();
 }
 else if(page==='monitor'){
  stats(manager,true);
  const box=node('div','','box',manager);head(box,'Runs');
  list.forEach(r=>row(box,r));if(!list.length)node('div',t('No runs'),'empty',box);
 }else cards(page);
}
function edit(type,existing){
 const dialog=el('editor'),form=el('editForm'),isAgent=type==='profiles';
 const id=existing?.id||crypto.randomUUID(),builtin=['claude','codex'].includes(id);
 form.replaceChildren();
 const heading=head(form,existing?isAgent?'Edit agent':'Edit workflow':isAgent?'Register agent':'New workflow');
 action(heading,'×',()=>dialog.close());
 function field(title,tag,value){
  const wrap=node('label',t(title),'',form),input=node(tag,'','',wrap);
  input.value=value??'';return input;
 }
 const name=field('Name','input',existing?.name);name.required=true;name.maxLength=40;
 let engine,model,instructions,on,primary,secondary,brief,rounds;
 if(isAgent){
  engine=field('Engine','select');
  options(engine,['claude','codex'].map(id=>({id,name:agent(id)})),existing?.engine);engine.disabled=builtin;
  model=field('Model ID (optional)','input',existing?.model);
  model.maxLength=100;
  instructions=field('Role and instructions','textarea',existing?.instructions);
  instructions.placeholder=t('Describe responsibilities and checks.');
  instructions.maxLength=4000;
  on=field('Enabled','input');on.type='checkbox';on.checked=existing?.enabled??true;
 }else{
  primary=field('Lead agent','select');
  options(primary,catalog.profiles.filter(p=>p.enabled||p.id===existing?.lead),existing?.lead);primary.required=true;
  secondary=field('Reviewer','select');
  const update=id=>options(secondary,[{id:'',name:t('No review')},...catalog.profiles.filter(p=>p.engine!==profile(primary.value)?.engine&&(p.enabled||p.id===id))],id);
  update(existing?.reviewer);
  primary.onchange=()=>update('');
  rounds=field('Maximum review rounds (2–12)','input',existing?.rounds||4);
  rounds.type='number';rounds.min=2;rounds.max=12;rounds.required=true;
  brief=field('Shared instructions','textarea',existing?.brief);brief.maxLength=4000;
  brief.placeholder=t('Describe the steps and acceptance criteria.');
 }
 const err=node('div','','error',form);
 const actions=node('div','','actions',form);
 async function save(value){
  const next=structuredClone(catalog);
  const items=next[type],pos=items.findIndex(p=>p.id===id);
  if(!value)items.splice(pos,1);else if(pos<0)items.push(value);else items[pos]=value;
  try{
   if(!value&&isAgent&&next.workflows.some(f=>[f.lead,f.reviewer].includes(id)))throw Error(t('Remove workflow references first.'));
   if(value&&items.some(p=>p.id!==id&&p.name.toLowerCase()===value.name.toLowerCase()))throw Error(t('Duplicate name'));
   if(!next.profiles.some(p=>p.enabled))throw Error(t('Keep one agent enabled'));
   if(isAgent&&next.workflows.some(f=>f.reviewer&&items.find(p=>p.id===f.lead)?.engine===items.find(p=>p.id===f.reviewer)?.engine))throw Error(t('A workflow would use the same engine twice'));
   submit.disabled=true;
   catalog=await api('registry',next);
   dialog.close();selectors(lead.value,reviewer.value,flow.value);paint(true);
   warn(t('Settings saved'));
  }catch(e){err.textContent=e.message;submit.disabled=false;}
 }
 if(existing&&!builtin)action(actions,'Delete',()=>{if(confirm(t('Delete configuration? History will be kept.')))save(null);},'danger');
 const submit=node('button',t('Save'),'primary',actions);submit.type='submit';
 form.onsubmit=e=>{
  e.preventDefault();
  const base={name:name.value.trim(),id};
  if(!base.name){name.focus();return;}
  save(isAgent?{...base,engine:engine.value,model:model.value.trim(),instructions:instructions.value.trim(),enabled:on.checked}
   :{...base,lead:primary.value,reviewer:secondary.value||null,rounds:Number(rounds.value),brief:brief.value.trim()});
 };
 dialog.showModal();name.focus();
}
