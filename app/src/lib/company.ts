import { invoke, isTauri } from '@tauri-apps/api/core';
import { useSyncExternalStore } from 'react';

/** Who signed in with the company's SSO (Enterprise build only). */
export interface CompanyProfile {
  name?: string;
  email?: string;
  username?: string;
  employeeId?: string;
  department?: string;
  title?: string;
  groups?: string[];
  roles?: string[];
  other?: Record<string, string>;
}

export interface CompanyStatus {
  enterprise: boolean;
  configError?: string | null;
  signedIn?: boolean;
  profile?: CompanyProfile | null;
  expiresAt?: string | null;
  model?: string | null;
  models?: string[];
  modelsError?: string | null;
  gateway?: string | null;
  /** What the company tells people about recording conversations. */
  notice?: string | null;
  /** The most permissive permission mode the company allows, when it limits it. */
  maxMode?: string | null;
}

/** A device sign-in in progress: the code the person confirms in the browser. */
export interface DeviceCode { userCode: string; verificationUri: string; verificationUriComplete: string }

type State = { loading: boolean; signingIn: boolean; device: DeviceCode | null; status: CompanyStatus; error: string | null };

let state: State = { loading: true, signingIn: false, device: null, status: { enterprise: false }, error: null };
const listeners = new Set<() => void>();
const set = (next: Partial<State>) => {
  state = { ...state, ...next };
  listeners.forEach(l => l());
};

export async function refreshCompany(): Promise<void> {
  if (!isTauri()) {
    set({ loading: false });
    return;
  }
  try {
    set({ status: await invoke<CompanyStatus>('company_status'), loading: false });
  } catch (e) {
    set({ loading: false, error: String(e) });
  }
}

export async function companySignIn(): Promise<void> {
  set({ signingIn: true, device: null, error: null });
  try {
    set({ device: await invoke<DeviceCode>('company_sign_in_start') });
    set({ status: await invoke<CompanyStatus>('company_sign_in_finish'), signingIn: false, device: null });
  } catch (e) {
    set({ signingIn: false, device: null, error: String(e) });
  }
}

export async function cancelCompanySignIn(): Promise<void> {
  await invoke('company_sign_in_cancel');
}

export async function companySignOut(): Promise<void> {
  set({ status: await invoke<CompanyStatus>('company_sign_out'), error: null });
}

/** A company connector (from ant-queen): its tools come through the company gateway. */
export interface CompanyConnector {
  name: string;
  /** shared: everyone uses the company's account; per_user: each person connects their own. */
  auth: 'shared' | 'per_user';
  connected: boolean;
  account?: string;
}

export async function companyConnectors(): Promise<CompanyConnector[]> {
  return invoke<CompanyConnector[]>('company_connectors');
}

/** Opens the browser to connect the person's own account; afterwards reload the connectors. */
export async function connectCompanyConnector(name: string): Promise<void> {
  await invoke('company_connector_connect', { name });
}

export async function disconnectCompanyConnector(name: string): Promise<void> {
  await invoke('company_connector_disconnect', { name });
}

void refreshCompany();

export function useCompany(): State {
  return useSyncExternalStore(
    l => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => state,
  );
}

/** Whether this is the Enterprise build. Known once the first status arrived. */
export const isEnterprise = () => state.status.enterprise;
