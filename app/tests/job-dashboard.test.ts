import { test } from 'node:test';
import assert from 'node:assert/strict';
import { dashboardJobs, upcomingJobs, matchesRun, durationLabel, validateWhen, validateJobFields, filterTasks } from '../src/lib/job-dashboard.ts';
import { emptyDraft } from '../src/lib/job-draft.ts';
const base = {id:'a',name:'Build',description:'',model:'',worker_id:'w',trigger:'schedule' as const,schedule:'0 8 * * *',time_zone:'Asia/Bangkok',prompt:'tests',folder:'',enabled:true,next_run_at:'2026-12-16T01:00:00Z',notify:'failure',time_limit_minutes:30};
test('dashboard filters and upcoming times use server-reported values',()=>{
 const jobs=[base,{...base,id:'b',enabled:false},{...base,id:'c',next_run_at:'2026-12-15T01:00:00Z'},{...base,id:'d',trigger:'webhook' as const}];
 assert.deepEqual(upcomingJobs(jobs).map(j=>j.id),['c','a']);
 assert.deepEqual(dashboardJobs(jobs,'spark','paused','w',[{id:'w',label:'Spark'}]).map(j=>j.id),['b']);
 assert.equal(jobs[0].id,'a');
});
test('run attention and durations are truthful',()=>{
 assert.equal(matchesRun('worker_offline','attention'),true);
 assert.equal(matchesRun('running','attention'),false);
 assert.equal(durationLabel('2026-12-15T00:00:00Z','2026-12-15T00:01:05Z'),'1m 5s');
 assert.equal(durationLabel('invalid','invalid'),'Unknown');
 assert.equal(durationLabel('invalid',null),'Not ended');
});
test('schedule and job fields reject invalid inputs before submission',()=>{
 assert.ok(validateWhen({kind:'weekly',days:[],time:'08:00'}));
 assert.ok(validateWhen({kind:'once',at:'invalid'}));
 assert.ok(validateWhen({kind:'cron',cron:'* * *'}));
 assert.equal(validateWhen({kind:'daily',time:'08:00'}),'');
 const draft={...emptyDraft('w'),name:'Build',prompt:'Run tests'};
 assert.equal(validateJobFields(draft),'');
 assert.ok(validateJobFields({...draft,timeLimitMinutes:'121'}));
 assert.ok(validateJobFields({...draft,timeLimitMinutes:'1.5'}));
 assert.ok(validateJobFields({...draft,timeZone:'not/a-zone'}));
});
test('task filters retain the task currently being edited',()=>{
 const tasks=[{id:'a',title:'Build',description:'',cwd:'a',enabled:true,nextRun:20},{id:'b',title:'Review',description:'',cwd:'b',enabled:false,nextRun:null}];
 assert.deepEqual(filterTasks(tasks,'build',true,'b').map(t=>t.id),['a','b']);
});
