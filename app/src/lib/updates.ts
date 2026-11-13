import { invoke, isTauri } from '@tauri-apps/api/core';
import { useSyncExternalStore } from 'react';

export interface UpdateInfo { version: string; current: string; notes?: string | null }
type State =
  | { status: 'idle' | 'checking' | 'none' | 'installing' }
  | { status: 'available'; update: UpdateInfo }
  | { status: 'error'; message: string };

let state: State = { status: 'idle' };
const listeners = new Set<() => void>();
const set = (next: State) => {
  state = next;
  listeners.forEach(l => l());
};

/** Asks the releases feed for a newer version. Quiet ones (on start) do not show errors. */
export async function checkForUpdate(quiet = false) {
  if (!isTauri() || state.status === 'checking' || state.status === 'installing') return;
  set({ status: 'checking' });
  try {
    const update = await invoke<UpdateInfo | null>('update_check');
    set(update ? { status: 'available', update } : { status: 'none' });
  } catch (error) {
    set(quiet ? { status: 'idle' } : { status: 'error', message: String(error) });
  }
}

/** Downloads and installs the update; the app closes and the new version starts. */
export async function installUpdate() {
  set({ status: 'installing' });
  try {
    await invoke('update_install');
  } catch (error) {
    set({ status: 'error', message: String(error) });
  }
}

export function useUpdate(): State {
  return useSyncExternalStore(
    l => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => state,
  );
}
