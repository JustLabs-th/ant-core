import { useSyncExternalStore } from 'react';
import { appendError, classifyError, type ErrorCategory, type ErrorEntry, type ErrorSource } from './error-state';
let entries: ErrorEntry[] = [];
let nextId = 0;
const listeners = new Set<() => void>();
function publish(next: ErrorEntry[]) { entries = next; listeners.forEach(listener=>listener()); }
const subscribe = (listener:()=>void) => { listeners.add(listener); return ()=>{listeners.delete(listener);}; };
const snapshot = () => entries;
export function notifyError(source:ErrorSource,error:unknown,fallback?:ErrorCategory) {
  publish(appendError(entries,source,classifyError(error,fallback),Date.now(),++nextId));
}
export function useNotifications() { return useSyncExternalStore(subscribe,snapshot,snapshot); }
export function markNotificationsRead() { if (entries.some(item=>!item.read)) publish(entries.map(item=>({...item,read:true}))); }
export function clearNotifications() { publish([]); }
