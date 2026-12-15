/** Memoize projections of mutable source objects. Invalidate before every mutation.
 * Weak keys allow old snapshots to be collected when the source is replaced or archived.
 */
export class ProjectionCache<K extends object,V> {
  private cache = new WeakMap<K,V[]>();
  private render: (key:K)=>V[];
  constructor(render:(key:K)=>V[]) { this.render=render; }
  invalidate(key:K) { this.cache.delete(key); }
  project(keys:K[]):V[] {
    return keys.flatMap(key=>{
      // V is a single projected item; the map stores each source's complete projection.
      const found=this.cache.get(key);
      if(found !== undefined) return found;
      const rendered=this.render(key);
      this.cache.set(key,rendered);
      return rendered;
    });
  }
}
export const HISTORY_BATCH=40;
export const RECENT_MESSAGES=60;
export function recentStart(length:number) { return Math.max(0,length-RECENT_MESSAGES); }
export function earlierStart(start:number) { return Math.max(0,start-HISTORY_BATCH); }
export function lastMatching<T>(items:readonly T[],predicate:(item:T)=>boolean):T|undefined {
  for(let i=items.length-1;i>=0;i--) if(predicate(items[i])) return items[i];
  return undefined;
}
export const OUTPUT_BATCH=16000;
export function outputTail(text:string,limit=OUTPUT_BATCH) {
  let start=Math.max(0,text.length-limit);
  // Avoid splitting a UTF-16 surrogate pair at the display boundary.
  if(start>0 && /[\uDC00-\uDFFF]/.test(text[start])) start--;
  return {text:text.slice(start),hidden:start};
}
