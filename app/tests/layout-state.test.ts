import { test } from 'node:test';
import assert from 'node:assert/strict';
import { initialPanelState, reducePanelState } from '../src/lib/layout-state.ts';

test('compact starts with chat visible, wide keeps overview', () => {
  assert.equal(initialPanelState(true).rightPanelOpen, false);
  assert.equal(initialPanelState(false).rightPanelOpen, true);
});
test('preview opens panel and closing preview restores overview then chat', () => {
  const preview = reducePanelState(initialPanelState(true), 'open-preview');
  assert.deepEqual(preview, { terminalOpen: false, rightPanelOpen: true, previewOpen: true });
  const overview = reducePanelState(preview, 'close-right');
  assert.equal(overview.rightPanelOpen, true);
  assert.equal(overview.previewOpen, false);
  assert.equal(reducePanelState(overview, 'close-right').rightPanelOpen, false);
});
test('toggling panel clears preview without changing terminal', () => {
  const terminal = reducePanelState(initialPanelState(false), 'toggle-terminal');
  const preview = reducePanelState(terminal, 'open-preview');
  assert.deepEqual(reducePanelState(preview, 'toggle-right'), { terminalOpen: true, rightPanelOpen: false, previewOpen: false });
  assert.equal(reducePanelState(terminal, 'close-terminal').terminalOpen, false);
});
