// Static preflight only: this neither signs, publishes nor attests to passing CI.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const read = path => readFileSync(new URL('../'+path, import.meta.url),'utf8');
const cargo = read('Cargo.toml');
const version = cargo.match(/\[workspace\.package\][\s\S]*?\nversion\s*=\s*"([^"]+)"/)?.[1];
assert.ok(version,'Missing workspace version');
const tauri = JSON.parse(read('app/src-tauri/tauri.conf.json'));
const pkg = JSON.parse(read('app/package.json'));
assert.equal(pkg.version,version,'Frontend and Cargo versions differ');
assert.equal(tauri.version,version,'Tauri and Cargo versions differ');
for(const name of ['ant-app','ant-codex','ant-link','ant-worker']){
 const block = read('Cargo.lock').split('[[package]]').find(block=>block.includes('name = "'+name+'"'));
 assert.ok(block,'Missing lockfile package '+name);
 assert.ok(block.includes('version = "'+version+'"'),'Lockfile version differs: '+name);
}
const fetch = read('scripts/fetch-codex.ps1');
const codexVersion = fetch.match(/\$version\s*=\s*"([^"]+)"/)?.[1];
assert.ok(codexVersion,'Missing Codex pin');
assert.match(fetch,/\$sha256\s*=\s*"[a-fA-F0-9]{64}"/);
assert.match(read('scripts/fetch-mingit.ps1'),/\$sha256\s*=\s*"[a-fA-F0-9]{64}"/);
assert.equal(tauri.bundle.resources['git/'],'git/');
assert.equal(tauri.bundle.resources['certs/'],'certs/');
assert.equal(JSON.parse(read('app/src-tauri/tauri.codex.conf.json')).bundle.resources['codex/'],'codex/');
console.log(JSON.stringify({status:'static_preflight_passed',version,codexVersion,publish:false,releaseApproval:false},null,2));
