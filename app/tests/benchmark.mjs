// Report-only synthetic client projection workload. No user data or LLM calls.
import assert from 'node:assert/strict';
import { performance } from 'node:perf_hooks';
import { writeFileSync } from 'node:fs';
import { ProjectionCache, recentStart, outputTail } from '../src/lib/render-performance.ts';
const summary = samples => {
  const sorted = [...samples].sort((a,b)=>a-b);
  const p = n => sorted[Math.max(0,Math.ceil(n*sorted.length)-1)];
  return {n:sorted.length,p50_ms:p(.5),p95_ms:p(.95),max_ms:sorted.at(-1)};
};
function run(size, cached, iterations) {
  const turns = Array.from({length:size}, (_,id)=>({id,text:'synthetic history '.repeat(64),steps:[{name:'test',output:'x'.repeat(256)}]}));
  let projections=0;
  const render = turn => {
    projections++;
    return [{id:turn.id,text:turn.text,steps:turn.steps.map(step=>({...step}))}];
  };
  const cache = new ProjectionCache(render);
  const project = () => cached ? cache.project(turns) : turns.flatMap(render);
  project();
  for(let i=0;i<10;i++){cache.invalidate(turns.at(-1));project();}
  projections=0;
  const samples=[];
  const initial=project()[0];
  projections=0;
  for(let i=0;i<iterations;i++){
    const start=performance.now();
    const last=turns.at(-1);
    last.text+='x';
    cache.invalidate(last);
    const messages=project();
    samples.push(performance.now()-start);
    assert.equal(messages.length,size);
    assert.equal(messages.at(-1).text,last.text);
    if(cached) assert.equal(messages[0],initial);
  }
  assert.equal(projections,cached?iterations:iterations*size);
  return {...summary(samples),projections};
}
const rows=[];
for(const size of [100,1000,5000]){
  const iterations=100;
  rows.push({turns:size,updates:iterations,uncached:run(size,false,iterations),cached:run(size,true,iterations),recent_mount_count:size-recentStart(size)});
}
const output='x'.repeat(1_000_000);
assert.equal(outputTail(output).text.length,16000);
const report={kind:'synthetic_projection',node:process.version,platform:process.platform,arch:process.arch,rows,output_preview_chars:16000,full_output_chars:output.length};
const json=JSON.stringify(report,null,2);
console.log(json);
if(process.env.ANT_BENCHMARK_OUTPUT) writeFileSync(process.env.ANT_BENCHMARK_OUTPUT,json+'\n');
