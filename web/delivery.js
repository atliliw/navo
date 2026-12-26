const runners={node:'node --test --test-reporter=tap',python:'python -m unittest discover -v',cargo:'cargo test --workspace --color never'};
const phaseName=p=>t(({implement:'Implement',test:'Testing',repair:'Repair',review:'Review',revision:'Changes requested',retest:'Retesting',tested:'Test finished',blocked:'Blocked'})[p]||'Preparing');
function runLabel(r){
 if(!r.delivery||['cancelled','queued'].includes(r.status))return label(r.status);
 if(r.status==='completed')return t('Verified');
 if(r.status==='failed')return t('Not verified');
 return phaseName(r.phase||r.events?.findLast(e=>e.type==='delivery')?.phase);
}
function checkNotice(){
 const suite=el('suite').value;
 el('budget').hidden=el('checkNotice').hidden=!suite;
 if(!suite)return;
 el('checkNotice').textContent=runners[suite]+' · '+t('Runs project code locally. Trusted projects only. Retry limit replaces workflow rounds.');
}
el('suite').onchange=checkNotice;
function milestone(e,parent){
 if(e.report){
  const r=e.report,d=node('details','',r.passed?'proof pass':'proof fail',parent);
  node('summary',[r.passed?t('Passed'):t('Test failed'),r.command,t('Exit code ')+(r.exit_code??'—'),(r.duration_ms/1000).toFixed(2)+'s'].join(' · '),'',d);
  node('pre',[r.problem,r.log].filter(Boolean).join('\n'),'trace',d);
  return d;
 }
 const line=node('div','','stageLine',parent);
 node('span',String(e.attempt).padStart(2,'0'),'',line);
 node('b',phaseName(e.phase),'',line);
}
function evidence(r,parent){
 const events=r.events.filter(e=>e.type==='delivery'),last=events.at(-1),reports=events.filter(e=>e.report);
 const n=reports.filter(e=>e.report.passed).length;
 const box=node('div','','evidence '+(r.status==='completed'?'pass':r.status==='failed'?'fail':''),parent);
 const title=node('div','','grouphead',box);
 node('b',runLabel(r),'',title);
 action(title,'Export report ↓',()=>{
  const blob=new Blob([JSON.stringify({id:r.id,task:r.task,status:r.status,workspace:r.workspace,created_at_ms:r.created_at_ms,updated_at_ms:r.updated_at_ms,plan:r.delivery,lead:r.assignment?.lead.name,reviewer:r.assignment?.reviewer?.name,events:r.events,output:r.output,error:r.error},null,2)],{type:'application/json'});
  const a=document.createElement('a');a.href=URL.createObjectURL(blob);a.download='delivery-'+r.id+'.json';a.click();setTimeout(()=>URL.revokeObjectURL(a.href),3000);
 },'subtle');
 node('div',[r.delivery.suite.toUpperCase(),t('Repairs ')+Math.max(0,(last?.attempt||1)-1)+' / '+r.delivery.repairs,t('Checks passed ')+n+' / '+reports.length,r.peer_review?t('Peer review'):t('Solo')].join('   ·   '),'meta',box);
}
function deliveryPage(top){
 const button=top.querySelector('button');
 button.textContent=t('+ Verified task');
 button.onclick=async()=>{await compose();el('suite').value='node';checkNotice();el('suite').focus();};
 const runs=list.filter(r=>r.delivery);
 const accepted=runs.filter(r=>r.status==='completed');
 const grid=node('div','','metrics',manager);
 for(const [key,value] of [['Checked tasks',runs.length],['First pass',accepted.filter(r=>r.attempt===1).length],['Recovered',accepted.filter(r=>r.attempt>1).length],['Not verified',runs.filter(r=>r.status==='failed').length]]){
  const card=node('div','','metric',grid);node('div',t(key),'',card);node('b',String(value),'',card);
 }
 const box=node('div','','box',manager);
 head(box,'Verification history');
 if(!runs.length){
  node('p',t('Choose a test runner and repair budget. Ordinary sessions are excluded.'),'',box);
  for(const [suite,command] of Object.entries(runners)){
   const btn=action(box,'',async()=>{await compose();el('suite').value=suite;checkNotice();task.focus();},'runner');
   node('b',suite.toUpperCase(),'',btn);node('code',command,'',btn);node('span','↗','',btn);
  }
 }
 for(const r of runs)row(box,r);
}
