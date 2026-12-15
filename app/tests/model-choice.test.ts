import { test } from 'node:test';
import assert from 'node:assert/strict';
import { normalizeCatalog, defaultSupportedEffort, resolveModelChoice, turnModelOptions, contextMetrics } from '../src/lib/model-choice.ts';

const {models, defaultModel} = normalizeCatalog([
  {id:'alias-a',model:'actual-a',isDefault:true,defaultReasoningEffort:'medium',supportedReasoningEfforts:[{reasoningEffort:'high'},{reasoningEffort:'low'},{reasoningEffort:'unknown'},{reasoningEffort:'low'}]},
  {id:'b',model:'b',supportedReasoningEfforts:[{reasoningEffort:'none'},{reasoningEffort:'ultra'}],defaultReasoningEffort:'ultra'},
  {id:'plain',model:'plain'},
]);
test('catalog uses selectable ID and only advertised, distinct levels', () => {
  assert.equal(defaultModel,'alias-a');
  assert.deepEqual(models[0].efforts,['low','high']);
  assert.equal(defaultSupportedEffort(models[0]),'low');
  assert.equal(defaultSupportedEffort(models[2]),undefined);
});
test('model and thinking preferences derive synchronously from the current catalog', () => {
  assert.equal(resolveModelChoice(models,defaultModel).modelId,'alias-a');
  assert.equal(resolveModelChoice(models,defaultModel,{modelId:'b',efforts:{b:'none'}}).effort,'none');
  assert.equal(resolveModelChoice(models,defaultModel,{modelId:'b',efforts:{b:'medium'}}).effort,'ultra');
  assert.equal(resolveModelChoice([models[2]],'plain',{modelId:'b',efforts:{b:'ultra'}}).effort,undefined);
  assert.equal(resolveModelChoice([],defaultModel).modelId,'');
});
test('send options never inject unsupported effort or silently replace revoked model', () => {
  assert.deepEqual(turnModelOptions(models,'b','none'),{model:'b',effort:'none'});
  assert.deepEqual(turnModelOptions(models,'plain'),{model:'plain'});
  assert.deepEqual(turnModelOptions([],''),{});
  assert.throws(()=>turnModelOptions(models,'removed','high'),/no longer available/);
  assert.throws(()=>turnModelOptions(models,'plain','high'),/no longer supported/);
});
test('context uses the reported total, not a sum including thinking twice', () => {
  const last={total:100,input:80,cached:30,output:20,reasoning:12};
  assert.deepEqual(contextMetrics({last,total:last,window:200}),{window:200,used:100,free:100,percent:50,fresh:50,cached:30,output:20,reasoning:12});
  assert.equal(contextMetrics({last,total:last,window:50}).percent,100);
  assert.equal(contextMetrics({last,total:last,window:null}).free,null);
  assert.equal(contextMetrics().percent,null);
});
