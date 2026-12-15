// Only the isolated CI/dev WebView2 launched by desktop-smoke.ps1 is inspected.
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';

const port = Number(process.env.ANT_SMOKE_CDP_PORT);
assert.ok(Number.isInteger(port) && port > 0 && port < 65536, 'Missing local CDP port');
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const trusted = new Set(['http://tauri.localhost','https://tauri.localhost','tauri://localhost']);
let observed = [];
const until = Date.now() + 90000;
let socketUrl;
while (Date.now() < until) {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) });
    const targets = await response.json();
    observed = targets.filter(target=>target.type==='page').map(target=>{try {const url=new URL(target.url);return url.protocol+'//'+url.host;}catch{return 'unknown';}});
    const page = targets.find(target => {
      if (target.type !== 'page' || !target.webSocketDebuggerUrl) return false;
      try { const url = new URL(target.url); return trusted.has(url.protocol+'//'+url.host); } catch { return false; }
    });
    if (page) { socketUrl = page.webSocketDebuggerUrl; break; }
  } catch { /* Wait for this process's WebView2 to initialize. */ }
  await pause(500);
}
assert.ok(socketUrl, `Desktop webview did not expose the bundled app page; observed origins: ${observed.join(', ') || 'none'}`);
const address = new URL(socketUrl);
assert.ok(address.protocol === 'ws:' && ['127.0.0.1','localhost'].includes(address.hostname) && Number(address.port) === port, 'Refusing a non-local debugger endpoint');

const ws = new WebSocket(socketUrl);
await new Promise((resolve,reject) => {
  const timer = setTimeout(() => reject(new Error('Debugger connection timed out')), 10000);
  ws.addEventListener('open', () => { clearTimeout(timer); resolve(); }, { once: true });
  ws.addEventListener('error', () => { clearTimeout(timer); reject(new Error('Debugger connection failed')); }, { once: true });
});
let next = 0;
const pending = new Map();
ws.addEventListener('message', event => {
  const reply = JSON.parse(event.data);
  const entry = pending.get(reply.id);
  if (!entry) return;
  pending.delete(reply.id);
  clearTimeout(entry.timer);
  if (reply.error) entry.reject(new Error(reply.error.message));
  else entry.resolve(reply.result);
});
function call(method, params = {}) {
  const id = ++next;
  return new Promise((resolve,reject) => {
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`${method} timed out`)); }, 90000);
    pending.set(id,{resolve,reject,timer});
    ws.send(JSON.stringify({id,method,params}));
  });
}
async function evaluate(expression) {
  const result = await call('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
  return result.result.value;
}
try {
  let ready = false;
  for (let attempt = 0; attempt < 80; attempt++) {
    ready = await evaluate("Boolean(window.__TAURI_INTERNALS__?.invoke && document.querySelector('#root')?.textContent?.trim() && !document.body.innerText.includes('The interface could not render'))");
    if (ready) break;
    await pause(500);
  }
  assert.ok(ready, 'React root or Tauri IPC did not initialize');
  const uiReadyMs = Date.now() - Number(process.env.ANT_SMOKE_STARTED_AT);
  const result = await evaluate(`(async () => {
    const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
    const company = await invoke('company_status');
    const first = await invoke('codex_connect');
    const version = await invoke('engine_version');
    const models = await invoke('codex_request', {method:'model/list',params:{limit:1}});
    const pending = await invoke('codex_pending');
    const thread = await invoke('codex_request', {method:'thread/start',params:{cwd:${JSON.stringify(process.env.ANT_SMOKE_WORKSPACE)}}});
    await invoke('codex_disconnect');
    let disconnected = false;
    try { await invoke('engine_version'); } catch { disconnected = true; }
    const reconnectStart = performance.now();
    const second = await invoke('codex_connect');
    const reconnectMs = performance.now() - reconnectStart;
    const rpcSamples = [];
    for(let i=0;i<55;i++) {
      const started=performance.now();
      const reply=await invoke('codex_request',{method:'model/list',params:{limit:1}});
      if(!Array.isArray(reply.data)) throw new Error('Invalid model list');
      if(i>=5) rpcSamples.push(performance.now()-started);
    }
    let staleApprovalRejected = false;
    try {
      await invoke('codex_respond',{connectionId:first.connectionId,id:987654,decision:'decline',answer:null});
    } catch(error) { staleApprovalRejected = String(error).includes('previous Codex connection'); }
    // Deliberately keep the second engine running: the PowerShell wrapper checks shutdown cleanup.
    return { local: company.externalEngine === 'codex' && first.company === false,
      engine:first.engine, version, models:Array.isArray(models.data), approvals:Array.isArray(pending),
      threadCreated:typeof thread.thread?.id === 'string', disconnected,
      reconnected:second.connectionId !== first.connectionId && second.engine === 'codex',
      staleApprovalRejected, reconnectMs, rpcSamples };
  })()`);
  assert.equal(result.local,true,'Unexpected company mode');
  assert.equal(result.engine,'codex');
  assert.match(result.version,/0\.175\.0/);
  for (const field of ['models','approvals','threadCreated','disconnected','reconnected','staleApprovalRejected']) assert.equal(result[field],true,field);
  const report = {kind:'desktop_local_ipc',ui_observed_ready_ms:uiReadyMs,reconnect_ms:result.reconnectMs,model_list_ms:result.rpcSamples};
  assert.ok(Number.isFinite(uiReadyMs) && uiReadyMs >= 0);
  assert.equal(result.rpcSamples.length,50);
  assert.ok(result.rpcSamples.every(n=>Number.isFinite(n)&&n>=0));
  if(process.env.ANT_DESKTOP_BENCHMARK_OUTPUT) writeFileSync(process.env.ANT_DESKTOP_BENCHMARK_OUTPUT,JSON.stringify(report,null,2));
  console.log('ANT_BENCHMARK '+JSON.stringify(report));
  console.log('PASS: rendered desktop, native IPC, Codex version/catalog/thread start, disconnect/reconnect, stale approval rejection');
} finally {
  for (const entry of pending.values()) clearTimeout(entry.timer);
  ws.close();
}
