import { invoke } from '@tauri-apps/api/core';
import type { Job, JobRun } from '@/lib/job-draft';

export const listJobs = () => invoke<Job[]>('jobs_list');

/** Makes a job; a webhook job comes back with its secret, shown once. */
export const createJob = (job: object) => invoke<{ job: Job; secret?: string }>('jobs_create', { job });

/** Changes what a job does and when; queen checks it as it does a new one. */
export const updateJob = (id: string, job: object) => invoke<Job>('jobs_update', { id, job });

export const runJob = (id: string) => invoke<JobRun>('jobs_run', { id });

export const setJobEnabled = (id: string, enabled: boolean) => invoke<Job>('jobs_set_enabled', { id, enabled });

export const deleteJob = (id: string) => invoke('jobs_delete', { id });

export const jobRuns = (id: string) => invoke<JobRun[]>('jobs_runs', { id });

/** A new webhook secret, shown once; the old one stops working. */
export const newJobSecret = (id: string) => invoke<{ secret: string; url: string }>('jobs_new_secret', { id });
