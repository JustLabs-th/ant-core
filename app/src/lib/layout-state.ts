export interface PanelState {
  terminalOpen: boolean;
  rightPanelOpen: boolean;
  previewOpen: boolean;
}
export type PanelAction = 'toggle-terminal' | 'close-terminal' | 'toggle-right' | 'close-right' | 'open-preview';
export function initialPanelState(compact: boolean): PanelState {
  return { terminalOpen: false, rightPanelOpen: !compact, previewOpen: false };
}
export function reducePanelState(state: PanelState, action: PanelAction): PanelState {
  switch (action) {
    case 'toggle-terminal': return { ...state, terminalOpen: !state.terminalOpen };
    case 'close-terminal': return { ...state, terminalOpen: false };
    case 'toggle-right': return { ...state, rightPanelOpen: !state.rightPanelOpen, previewOpen: false };
    case 'close-right': return state.previewOpen ? { ...state, previewOpen: false } : { ...state, rightPanelOpen: false };
    case 'open-preview': return { ...state, rightPanelOpen: true, previewOpen: true };
  }
}
