import { test } from 'node:test';
import assert from 'node:assert/strict';
import { commandMatches, insertSkill, matchesQuery, mcpMatches } from '../src/lib/integration-ux.ts';
test('skill search covers descriptions and prefers prefix matches without mutating the catalog', () => {
  const list = [{name:'review',description:'Run tests'}, {name:'test-suite',description:'Verify changes'}];
  assert.deepEqual(commandMatches(list,'/TEST').map(c=>c.name),['test-suite','review']);
  assert.equal(list[0].name,'review');
  assert.equal(matchesQuery('Git',undefined,'GitHub'),true);
});
test('skill insertion preserves draft and replaces existing leading command', () => {
  assert.equal(insertSkill('fix failing tests','review'),'/review fix failing tests');
  assert.equal(insertSkill('/old  fix failing tests','review'),'/review fix failing tests');
  assert.equal(insertSkill('','review'),'/review ');
  assert.equal(insertSkill('https://example.test','review'),'/review https://example.test');
});
test('MCP filters distinguish connected, inactive and attention states', () => {
  assert.equal(mcpMatches('connected','connected'),true);
  assert.equal(mcpMatches('authenticationRequired','attention'),true);
  assert.equal(mcpMatches('failed','attention'),true);
  assert.equal(mcpMatches('disabled','attention'),false);
  assert.equal(mcpMatches('notStarted','inactive'),true);
  assert.equal(mcpMatches('unknown','attention'),true);
  assert.equal(mcpMatches('unknown','all'),true);
});
