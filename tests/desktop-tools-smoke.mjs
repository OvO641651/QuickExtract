// End-to-end desktop-only smoke test. Run after packaging the release binaries.
// This script copies only the executables into an isolated release-shaped directory:
// vault, organize journal and WebView runtime can never land in the real release tree.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { cp, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { randomBytes } from 'node:crypto';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const sourceApp = resolve(process.argv[2] || 'release/QuickExtract/QuickExtract.exe');
const sourceWorker = join(resolve(sourceApp, '..'), 'quickextract-worker.exe');
const tempRoot = resolve('.build-tools/temp');
await mkdir(tempRoot, { recursive: true });
const scratch = await mkdtemp(join(tempRoot, 'desktop-tools-'));
const packageDir = join(scratch, 'release', 'QuickExtract');
const input = join(scratch, 'fixture', 'input');
const target = join(input, 'A', 'B', 'C', '1.jpg');
const raised = join(input, 'A', '1.jpg');
const vaultFile = join(scratch, '.quickextract-data', 'passwords.dat');
const journalFile = join(scratch, '.quickextract-data', 'organize-recovery.json');
const secret = randomBytes(24).toString('base64url');
const label = `smoke-${randomBytes(6).toString('hex')}`;
let app, socket, vaultSocket, port;

async function freePort() {
  const server = createServer();
  await new Promise((ok, fail) => server.once('error', fail).listen(0, '127.0.0.1', ok));
  const picked = server.address().port;
  await new Promise((ok, fail) => server.close(error => error ? fail(error) : ok()));
  return picked;
}
async function until(fn, timeout = 25_000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await fn();
    if (result) return result;
    await delay(250);
  }
  throw new Error('Timed out waiting for isolated desktop interface');
}
async function exists(file) { return stat(file).then(() => true, () => false); }
try {
  await mkdir(packageDir, { recursive: true });
  await cp(sourceApp, join(packageDir, 'QuickExtract.exe'));
  await cp(sourceWorker, join(packageDir, 'quickextract-worker.exe'));
  await mkdir(join(input, 'A', 'B', 'C'), { recursive: true });
  await writeFile(target, 'isolated smoke fixture');
  port = await freePort();
  app = spawn(join(packageDir, 'QuickExtract.exe'), [], {
    cwd: packageDir,
    stdio: 'ignore',
    env: {
      ...process.env,
      TEMP: tempRoot,
      TMP: tempRoot,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1`,
    },
  });
  let launchError;
  app.once('error', e => { launchError = e; });
  const page = await until(async () => {
    if (launchError) throw launchError;
    if (app.exitCode !== null) throw new Error(`Desktop exited early: ${app.exitCode}`);
    const response = await fetch(`http://127.0.0.1:${port}/json/list`).catch(() => null);
    return response?.ok && (await response.json()).find(item => item.type === 'page' && item.url.includes('tauri.localhost'));
  });
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok, fail) => { socket.onopen = ok; socket.onerror = fail; });
  let sequence = 0;
  const pending = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    pending.get(message.id)?.(message);
    pending.delete(message.id);
  };
  function cdp(method, params = {}) {
    const id = ++sequence;
    return new Promise((ok, fail) => {
      pending.set(id, message => message.error ? fail(new Error('CDP request failed')) : ok(message.result));
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const result = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    // Never include exceptionDetails: they may echo the evaluated secret or source.
    if (result.exceptionDetails) throw new Error('WebView evaluation failed');
    return result.result.value;
  }
  async function invoke(command, payload = {}, verify) {
    // Evaluate in the actual WebView; return only assertions/metadata, never secrets.
    const expression = `(async () => {
      const result = await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, {payload:${JSON.stringify(payload)}});
      return ${verify || 'result'};
    })()`;
    return evaluate(expression);
  }
  await until(() => evaluate(`Boolean(document.querySelector('#input-dir') && window.__TAURI_INTERNALS__?.invoke)`));
  const nav = await evaluate(`(() => {
    const names = [...document.querySelectorAll('button')].map(e => e.textContent.trim());
    return { organize: names.some(s => s.includes('目录整理')), vault: names.some(s => s.includes('密码管理')) };
  })()`);
  assert.deepEqual(nav, { organize: true, vault: true }, 'desktop navigation entries must exist');
  const vaultNav = await evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(e => e.textContent.includes('密码管理')); b?.click(); return !!b; })()`);
  assert(vaultNav);
  const vaultTarget = await until(async () => {
    const response = await fetch(`http://127.0.0.1:${port}/json/list`).catch(() => null);
    return response?.ok && (await response.json()).find(item => item.type === 'page' && item.url.includes('vault=1'));
  });
  assert(vaultTarget.webSocketDebuggerUrl, 'vault navigation must open a real second WebView window');
  vaultSocket = new WebSocket(vaultTarget.webSocketDebuggerUrl);
  await new Promise((ok, fail) => { vaultSocket.onopen = ok; vaultSocket.onerror = fail; });
  let vaultSequence = 0;
  const vaultPending = new Map();
  vaultSocket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    vaultPending.get(message.id)?.(message);
    vaultPending.delete(message.id);
  };
  function cdpVault(method, params = {}) {
    const id = ++vaultSequence;
    return new Promise((ok, fail) => {
      vaultPending.set(id, message => message.error ? fail(new Error('Vault CDP request failed')) : ok(message.result));
      vaultSocket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluateVault(expression) {
    const result = await cdpVault('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error('Vault WebView evaluation failed');
    return result.result.value;
  }
  assert(await until(() => evaluateVault(`Boolean([...document.querySelectorAll('h2')].some(e => e.textContent.includes('本机密码库')))`)));
  const initial = await invoke('vault_list');
  assert.deepEqual(initial.entries, [], 'isolated vault must start empty');
  const ids = [];
  for (let index = 0; index < 10; index++) {
    ids.push(await invoke('vault_save', { label: index ? '' : label, password: `${secret}-${index}` }));
  }
  const id = ids[0];
  assert.equal(typeof id, 'string');
  const listed = await invoke('vault_list');
  assert.equal(listed.entries.length, 10);
  assert.equal(new Set(listed.entries.map(entry => entry.id)).size, 10, 'each record must have a stable ID');
  assert.equal(listed.entries[0].label, label);
  assert.equal(listed.entries[1].label, '', 'a new record does not require a note');
  assert.equal(listed.entries[0].password === `${secret}-0`, true, 'desktop IPC must return plaintext for local vault display');
  assert.equal(await invoke('vault_read', { id }, `result === ${JSON.stringify(`${secret}-0`)}`), true);
  assert.equal(await invoke('vault_save', { label: 'duplicate', password: `${secret}-0` }).then(() => false, () => true), true);
  assert.equal(await invoke('vault_update', { id: ids[1], label: 'duplicate edit', password: `${secret}-0` }).then(() => false, () => true), true);
  assert.equal(await invoke('vault_update', { id, label: `${label}-updated`, password: `${secret}-new` }), id);
  assert.equal(await invoke('vault_read', { id }, `result === ${JSON.stringify(`${secret}-new`)}`), true);
  assert.equal((await invoke('vault_list')).entries.find(entry => entry.id === id)?.password === `${secret}-new`, true);
  const probe = await invoke('probe_output', { output: scratch });
  assert.equal(probe.ok, true, 'worker output probe must succeed on isolated writable folder');
  assert.equal(typeof probe.available_bytes, 'number');
  if ('steps' in probe) assert(Array.isArray(probe.steps), 'worker diagnostic steps must pass unchanged through desktop IPC');
  await evaluate(`window.__TAURI_INTERNALS__.invoke('open_vault_window')`);
  assert(await until(() => evaluateVault(`Boolean([...document.querySelectorAll('h2')].some(e => e.textContent.includes('本机密码库')))`)));
  assert(await until(() => evaluateVault(`Boolean([...document.querySelectorAll('.vault-row .vault-password')].some(e => e.textContent.includes(${JSON.stringify(`${secret}-new`)})))`)), 'vault window must receive vault-changed and show plaintext by default');
  assert(await until(() => evaluate(`(() => { const comboboxes = document.querySelectorAll('#password[role="combobox"]'); return comboboxes.length === 1 && document.querySelectorAll('select[aria-label="最近使用的密码"]').length === 0; })()`)), 'main page must have a single saved-password combobox, not the legacy select');
  await evaluate(`document.querySelector('button[aria-label="选择密码"]')?.click()`);
  assert(await until(() => evaluate(`[...document.querySelectorAll('[role="option"]')].some(e => e.textContent.includes(${JSON.stringify(`${secret}-new`)}))`)), 'single combobox must display saved password');
  await evaluate(`window.__TAURI_INTERNALS__.invoke('open_vault_window')`);
  const vaultTargets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).filter(item => item.type === 'page' && item.url.includes('vault=1'));
  assert.equal(vaultTargets.length, 1, 'opening vault again must focus instead of creating a second window');
  await invoke('vault_settings', { auto_fill: true, ask_save: true });
  await invoke('vault_used', { id });
  const settings = await invoke('vault_list');
  assert.equal(settings.auto_fill, true);
  assert.equal(settings.ask_save, true);
  assert.equal(settings.last_id, id);
  assert.equal(settings.entries[0].last_used > 0, true);
  assert(await exists(vaultFile), 'vault must be stored in isolated app data');
  assert.equal((await readFile(vaultFile)).includes(Buffer.from(secret)), false, 'vault must not expose plaintext');
  await invoke('vault_delete', { ids: [id] });
  assert.equal((await invoke('vault_list')).entries.length, 9);
  assert(await until(() => evaluateVault(`![...document.querySelectorAll('.vault-row .vault-password')].some(e => e.textContent.includes(${JSON.stringify(`${secret}-new`)}))`)), 'vault window must remove deleted row without reload');
  assert(await until(() => evaluate(`(() => { const options = [...document.querySelectorAll('[role="option"]')]; return options.length === 9 && !options.some(e => e.textContent.includes(${JSON.stringify(`${secret}-new`)})); })()`)), 'main combobox must remove deleted row and retain other entries');
  assert.equal((await evaluateVault(`window.__TAURI_INTERNALS__.invoke('vault_list',{payload:{}}).then(v=>v.entries.length)`)), 9, 'independent vault window must see persisted entries');
  await cdpVault('Page.enable');
  await cdpVault('Page.reload');
  assert(await until(() => evaluateVault(`Boolean(document.body?.innerText.includes('本机密码库') && document.querySelectorAll('.vault-row').length === 9 && [...document.querySelectorAll('.vault-password')].some(e => e.textContent.includes(${JSON.stringify(`${secret}-1`)})))`).catch(() => false)), 'vault must restore plaintext entries after WebView reload');

  const organizeNav = await evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(e => e.textContent.includes('目录整理')); b?.click(); return !!b; })()`);
  assert(organizeNav);
  assert(await until(() => evaluate(`Boolean([...document.querySelectorAll('h2')].some(e => e.textContent.includes('整理规则')))`)));
  const options = { input, output: input, mode: 'smart', keep_top: true, clean_empty: true, conflict: 'rename' };
  const plan = await invoke('organize_preview', options);
  assert.equal(plan.scanned, 1);
  assert.equal(plan.moves, 1);
  assert.equal(plan.items.length, 1);
  assert.equal(plan.items[0].status, 'move');
  assert.equal(plan.items[0].to.toLowerCase(), raised.toLowerCase());
  assert(await exists(target), 'preview must not move anything');
  assert(!(await exists(journalFile)), 'preview must not write recovery data');
  const moved = await invoke('organize_execute', { token: plan.token });
  assert.equal(moved.moved, 1);
  assert.deepEqual(moved.errors, []);
  assert(await exists(raised));
  assert(!(await exists(target)));
  assert(await exists(journalFile));
  const restored = await invoke('organize_recover');
  assert.equal(restored.moved, 1);
  assert.deepEqual(restored.errors, []);
  assert(await exists(target));
  assert(!(await exists(raised)));
  console.log(JSON.stringify({ passed: true, navigation: true, vault: true, organize: true }));
} finally {
  vaultSocket?.close();
  socket?.close();
  if (app && app.exitCode === null) {
    await Promise.race([
      new Promise(resolveExit => { app.once('exit', resolveExit); app.kill(); }),
      delay(8_000).then(() => { throw new Error('Isolated desktop did not exit; preserving fixture instead of deleting live WebView files'); }),
    ]);
  }
  // scratch was created by this script under .build-tools/temp only.
  await rm(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
}
