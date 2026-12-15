import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ProjectionCache, recentStart, earlierStart, outputTail, lastMatching } from '../src/lib/render-performance.ts';
test('stream updates project only invalidated turns, preserving historical message identity',()=>{
 let calls=0;
 const cache=new ProjectionCache<{id:number;text:string},{id:number;text:string}>(turn=>{calls++;return [{...turn}];});
 const turns=Array.from({length:1000},(_,id)=>({id,text:'initial'}));
 const before=cache.project(turns);
 for(let i=0;i<100;i++){cache.invalidate(turns[999]);turns[999].text+= 'x';cache.project(turns);}
 const after=cache.project(turns);
 assert.equal(calls,1100);
 assert.equal(after[0],before[0]);
 assert.equal(after[999].text.length,107);
 assert.notEqual(after[999],before[999]);
});
test('replaced source objects and late updates are rendered, while removed sources disappear',()=>{
 const cache=new ProjectionCache<{text:string},string>(turn=>[turn.text]);
 const a={text:'old'};
 assert.deepEqual(cache.project([a]),['old']);
 cache.invalidate(a);a.text='late';
 assert.deepEqual(cache.project([a]),['late']);
 assert.deepEqual(cache.project([{text:'replacement'}]),['replacement']);
 assert.deepEqual(cache.project([]),[]);
});
test('history reveals older messages in bounded batches',()=>{
 assert.equal(recentStart(1000),940);
 assert.equal(earlierStart(940),900);
 assert.equal(recentStart(12),0);
 assert.equal(earlierStart(12),0);
 assert.equal(lastMatching([1,2,3,4],n=>n%2===1),3);
});
test('output previews preserve the tail and avoid splitting emoji',()=>{
 assert.deepEqual(outputTail('abcdefgh',3),{text:'fgh',hidden:5});
 assert.deepEqual(outputTail('a😀b',2),{text:'😀b',hidden:1});
 assert.deepEqual(outputTail('abc',100),{text:'abc',hidden:0});
});
