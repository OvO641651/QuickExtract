// Real-browser smoke test: node tests/web-browser-smoke.mjs <local-url> <sample-archive>.
// Use an isolated Edge profile and an already-running local API; never mutate the sample.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createServer } from 'node:net';
import { access, mkdir, mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { resolve, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const origin = new URL(process.argv[2] || 'http://127.0.0.1:18787');
assert(['127.0.0.1', 'localhost'].includes(origin.hostname), 'Only a local browser/API is supported');
const sample = resolve(process.argv[3] || 'docs/docs.zi删.png');
assert((await stat(sample)).isFile(), 'Pass a valid sample archive path');
const password = process.env.QUICKEXTRACT_WEB_SAMPLE_PASSWORD;
assert(password, 'Set QUICKEXTRACT_WEB_SAMPLE_PASSWORD');
const candidates = [process.env.QUICKEXTRACT_EDGE, process.env.EDGE_PATH,
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe'];
let edgePath;
for (const path of candidates.filter(Boolean)) {
  if (await access(path).then(() => true, () => false)) { edgePath = path; break; }
}
assert(edgePath, 'Set QUICKEXTRACT_EDGE to installed Edge executable');
const tempRoot = resolve('.build-tools/temp/profiles');
await mkdir(tempRoot, { recursive: true });
const profile = await mkdtemp(join(tempRoot, 'web-browser-'));
const folderFixture = join(profile, 'folder-fixture');
await mkdir(folderFixture);
await writeFile(join(folderFixture, 'folder-fixture.bin'), new Uint8Array([1, 2, 3]));
const port = await new Promise((ok, fail) => {
  const server = createServer();
  server.once('error', fail);
  server.listen(0, '127.0.0.1', () => {
    const value = server.address().port;
    server.close(error => error ? fail(error) : ok(value));
  });
});
let browser, socket;
async function until(fn, timeout = 25_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await fn();
    if (result) return result;
    await delay(200);
  }
  throw new Error('Timed out waiting for browser UI');
}
try {
  const ready = await fetch(origin).catch(() => null);
  assert(ready?.ok, 'Start the local web server before running the browser test');
  browser = spawn(edgePath, [
    '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
    `--user-data-dir=${profile}`, `--remote-debugging-port=${port}`,
    '--remote-debugging-address=127.0.0.1', origin.href,
  ], { stdio: 'ignore' });
  let launchError;
  browser.once('error', error => { launchError = error; });
  const target = await until(async () => {
    if (launchError) throw launchError;
    if (browser.exitCode !== null) throw new Error('Edge exited before the page opened');
    const response = await fetch(`http://127.0.0.1:${port}/json/list`).catch(() => null);
    return response?.ok && (await response.json()).find(page => page.type === 'page' && page.url.startsWith(origin.origin));
  });
  socket = new WebSocket(target.webSocketDebuggerUrl);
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
      pending.set(id, message => message.error ? fail(new Error(`CDP ${method} failed`)) : ok(message.result));
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const result = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    // Do not expose exceptionDetails: password-containing source may be embedded in it.
    if (result.exceptionDetails) throw new Error('Browser page evaluation failed');
    return result.result.value;
  }
  async function setFileInputFiles(selector, files) {
    const { root } = await cdp('DOM.getDocument');
    const { nodeId } = await cdp('DOM.querySelector', { nodeId: root.nodeId, selector });
    assert(nodeId, `Missing file picker ${selector}`);
    await cdp('DOM.setFileInputFiles', { files, nodeId });
  }
  await until(() => evaluate(`Boolean(document.querySelector('input[type="file"]') && document.querySelector('.dropzone'))`));
  const filePicker = 'input[type="file"]:not([webkitdirectory])';
  const folderPicker = 'input[type="file"][webkitdirectory]';
  await setFileInputFiles(filePicker, [sample]);
  assert(await until(() => evaluate(`document.body.innerText.includes('已添加 1 个文件')`)), 'file picker adds sample');
  assert(await evaluate(`Boolean(document.querySelector('nav .nav-item.selected .nav-dot'))`), 'selected files show purple navigation dot');
  assert(await evaluate(`Boolean(document.querySelector('.sticky-start .start-button'))`), 'sticky top action button exists');
  await setFileInputFiles(folderPicker, [folderFixture]);
  assert(await until(() => evaluate(`document.body.innerText.includes('已添加 2 个文件')`)), 'folder picker adds a separate file');
  await evaluate(`document.querySelector('.file-list-heading button')?.click()`);
  assert(await until(() => evaluate(`!document.querySelector('.file-list')`)), 'clear resets selected files');
  await setFileInputFiles(filePicker, [sample]);
  assert(await until(() => evaluate(`document.body.innerText.includes('已添加 1 个文件')`)), 'reselect works');
  await evaluate(`document.querySelector('.file-list-heading button')?.click()`);
  assert(await until(() => evaluate(`!document.querySelector('.file-list')`)), 'clear before drag/drop');
  // A tiny synthetic drag/drop fixture exercises DataTransfer without moving a real archive.
  assert(await evaluate(`(() => {
    const transfer = new DataTransfer();
    transfer.items.add(new File([new Uint8Array([1, 2, 3])], 'drop-fixture.bin'));
    const zone = document.querySelector('.dropzone');
    zone.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: transfer }));
    zone.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: transfer }));
    return true;
  })()`));
  assert(await until(() => evaluate(`document.body.innerText.includes('drop-fixture.bin')`)), 'drop adds file from DataTransfer');
  await evaluate(`document.querySelector('.file-list-heading button')?.click()`);
  await setFileInputFiles(filePicker, [sample]);
  // Track only the task ID; never log requests, responses, or password content.
  await evaluate(`(() => {
    const original = window.fetch.bind(window);
    window.fetch = async (...args) => {
      const response = await original(...args);
      if (response.status === 202 && String(args[0]).includes('/api/tasks')) {
        const payload = await response.clone().json();
        window.__smokeTaskId = payload.id || payload.task_id;
      }
      return response;
    };
  })()`);
  assert(await evaluate(`(() => {
    const input = document.querySelector('#password');
    if (!input) return false;
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
    setter.call(input, ${JSON.stringify(password)});
    input.dispatchEvent(new Event('input', { bubbles: true }));
    input.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  })()`), 'password field exists');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(e => e.textContent.includes('开始解压')); b?.click(); return !!b; })()`), 'start button exists');
  const taskId = await until(() => evaluate(`window.__smokeTaskId || false`), 40_000);
  const completed = await until(async () => {
    const response = await fetch(new URL(`/api/tasks/${encodeURIComponent(taskId)}`, origin));
    assert(response.ok, 'task status must be readable');
    const result = await response.json();
    if (result.status === 'failed') throw new Error('Browser task failed (details intentionally suppressed)');
    return ['succeeded', 'completed'].includes(result.status) ? result : false;
  }, 180_000);
  assert((completed.report?.files_written || completed.report?.outputs?.length || 0) > 0, 'browser upload/extract must produce output');
  assert(await until(() => evaluate(`Boolean([...document.querySelectorAll('a')].find(e => e.textContent.includes('下载解压结果')))`)), 'download remains available');
  const download = await fetch(new URL(`/api/tasks/${encodeURIComponent(taskId)}/result`, origin));
  assert(download.ok && (await download.arrayBuffer()).byteLength > 0, 'legacy ZIP download remains available');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(e => e.textContent.includes('使用指南')); b?.click(); return !!b; })()`));
  assert(await until(() => evaluate(`Boolean(document.querySelector('.sidebar .nav-item.selected'))`)), 'navigation stays selected');
  console.log(JSON.stringify({ passed: true, browser: true, filePicker: true, folderPicker: true, reselect: true, drop: true, upload: true, download: true }));
} finally {
  socket?.close();
  if (browser && browser.exitCode === null) {
    browser.kill();
    await Promise.race([new Promise(ok => browser.once('exit', ok)), delay(8_000)]);
  }
  // The profile was created solely by this test inside the project scratch directory.
  await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
}
