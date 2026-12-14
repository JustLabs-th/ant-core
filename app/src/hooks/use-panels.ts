import { useState } from 'react';
import { initialPanelState, reducePanelState, type PanelAction } from '@/lib/layout-state';

/** Wide and compact views remember their own preferences. Compact starts with the chat visible. */
export function usePanels(compact = false) {
  const [wide, setWide] = useState(() => initialPanelState(false));
  const [narrow, setNarrow] = useState(() => initialPanelState(true));
  const state = compact ? narrow : wide;
  const set = compact ? setNarrow : setWide;
  const dispatch = (action: PanelAction) => set(current => reducePanelState(current, action));
  return {
    ...state,
    toggleTerminal: () => dispatch('toggle-terminal'),
    closeTerminal: () => dispatch('close-terminal'),
    toggleRightPanel: () => dispatch('toggle-right'),
    closeRightPanel: () => dispatch('close-right'),
    openPreview: () => dispatch('open-preview'),
  };
}
