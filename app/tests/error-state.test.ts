import { test } from 'node:test';
import assert from 'node:assert/strict';
import { classifyError, appendError, diagnosticSummary } from '../src/lib/error-state.ts';
test('classifies common failures without assuming unknown errors are retryable',()=>{
 assert.equal(classifyError('HTTP 401'),'authentication');
 assert.equal(classifyError('HTTP 403 forbidden'),'permission');
 assert.equal(classifyError('HTTP 429'),'rate-limit');
 assert.equal(classifyError('request timed out'),'timeout');
 assert.equal(classifyError('selected model no longer available'),'validation');
 assert.equal(classifyError('websocket disconnected'),'connection');
 assert.equal(classifyError('unexpected result'),'unknown');
});
test('duplicates are bounded and scoped to source and category',()=>{
 let list=appendError([],'Local engine','connection',1000,1);
 list=appendError(list,'Local engine','connection',2000,2);
 assert.equal(list.length,1);assert.equal(list[0].count,2);
 list=appendError(list,'Remote engine','connection',3000,3);
 assert.equal(list.length,2);
 for(let i=0;i<60;i++)list=appendError(list,'Local engine','connection',20000+i*20000,4+i);
 assert.equal(list.length,50);
});
test('diagnostics contain only category metadata',()=>{
 const summary=diagnosticSummary(appendError([],'Local engine','unknown',1000,1));
 assert.match(summary,/Local engine \| unknown \| count=1/);
 assert.doesNotMatch(summary,/raw error|prompt|token=/);
});
