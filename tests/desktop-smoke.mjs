import { spawn } from 'node:child_process';
import { cp, mkdir, mkdtemp, readdir, rm, readFile } from 'node:fs/promises';
import { resolve, join } from 'node:path';
import { createHash } from 'node:crypto';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

const password = process.env.QUICKEXTRACT_SAMPLE_PASSWORD;
assert(password, 'Set QUICKEXTRACT_SAMPLE_PASSWORD');
const executable = resolve(process.argv[2] || 'release/QuickExtract/QuickExtract.exe');
const scratch = await mkdtemp(resolve('.build-tools/temp/desktop-'));
const input = join(scratch, 'input');
const output = join(scratch, 'output');
await mkdir(join(input, '123'), { recursive: true });
await cp(resolve('docs/docs.zi删.png'), join(input, 'docs.zi删.png'));
await cp(resolve('docs/123/1.zi1'), join(input, '123', '1.zi1'));
const port = 19309;
const app = spawn(executable, [], { env: { ...process.env, QUICKEXTRACT_SAMPLE_PASSWORD: '', WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1` } });
let socket;
async function until(fn, timeout = 20_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await fn();
    if (result) return result;
    await delay(250);
  }
  throw new Error('Timed out waiting for desktop interface');
}
try {
  const page = await until(async () => {
    const response = await fetch(`http://127.0.0.1:${port}/json/list`).catch(() => null);
    return response?.ok && (await response.json()).find(item => item.type === 'page' && item.url.includes('tauri.localhost'));
  });
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok, fail) => { socket.onopen = ok; socket.onerror = fail; });
  let seq = 0;
  const pending = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    pending.get(message.id)?.(message);
    pending.delete(message.id);
  };
  function cdp(method, params = {}) {
    const id = ++seq;
    return new Promise((ok, fail) => {
      pending.set(id, message => message.error ? fail(new Error(message.error.message)) : ok(message.result));
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const result = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.text);
    return result.result.value;
  }
  await until(() => evaluate(`Boolean(document.querySelector('#input-dir') && document.querySelector('#output-dir') && document.querySelector('#password'))`));
  for (const [field, value] of Object.entries({ 'input-dir': input, 'output-dir': output, password })) {
    await evaluate(`(() => { const el = document.getElementById(${JSON.stringify(field)}); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, ${JSON.stringify(value)}); el.dispatchEvent(new Event('input', {bubbles:true})); })()`);
  }
  await evaluate(`document.querySelector('.start-button').click()`);
  const result = await until(async () => {
    const state = await evaluate(`({status:document.querySelector('.status-pill').innerText,text:document.querySelector('.result-card').innerText,error:document.querySelector('[role="alert"]')?.innerText})`);
    if (state.error || /失败/.test(state.status)) throw new Error(JSON.stringify(state));
    return /完成|成功/.test(state.status) && state.text;
  }, 30_000);
  assert(result);
  const files = (await readdir(output, { recursive: true })).filter(path => /\.jpg$/i.test(path));
  assert.deepEqual(files.map(path => path.split(/[\\/]/).at(-1)).sort(), ['1.jpg', '12.jpg', '123.jpg']);
  for (const path of files) assert.equal(createHash('sha256').update(await readFile(join(output, path))).digest('hex'), '1654ff55df06002b052e6cb95da5e7cbce8c0b51d02cb199424d9219465f3ca3');
  console.log(JSON.stringify({ passed: true, files }));
} finally {
  socket?.close();
  if (app.exitCode === null) await new Promise(ok => { app.once('exit', ok); app.kill(); });
  await rm(scratch, { recursive: true, force: true, maxRetries: 4 });
}
