import { invoke } from '@tauri-apps/api/core';

/** An ant-worker this person may drive, from ant-queen. */
export interface Worker {
  id: string;
  label: string;
  online: boolean;
}

export const listWorkers = () => invoke<Worker[]>('worker_list');
