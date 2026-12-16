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
  await cdp('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
  await until(() => evaluate(`Boolean(document.querySelector('input[type="file"]') && document.querySelector('.dropzone'))`));
  const filePicker = 'input[type="file"]:not([webkitdirectory])';
  const folderPicker = 'input[type="file"][webkitdirectory]';
  await setFileInputFiles(filePicker, [sample]);
  assert(await until(() => evaluate(`document.body.innerText.includes('已添加 1 个文件')`)), 'file picker adds sample');
  assert(await evaluate(`Boolean(document.querySelector('nav .nav-item.selected .nav-dot'))`), 'selected files show purple navigation dot');
  assert(await evaluate(`Boolean(document.querySelector('main > .sticky-start .start-button'))`), 'top start button exists');
  assert(await evaluate(`(() => { const card = document.querySelector('.web-output'); return !!card && getComputedStyle(card).paddingTop === '24px' && getComputedStyle(card).paddingLeft === '24px' && document.querySelector('.result-card')?.getBoundingClientRect().bottom < card.getBoundingClientRect().top; })()`), 'save card has separate 24px spacing');
  assert(await evaluate(`(() => { const card = document.querySelector('.web-output'); const before = card.getBoundingClientRect().width; const css = getComputedStyle(card).paddingLeft; const media = matchMedia('(max-width: 600px)').matches; return before > 0 && (media ? css === '16px' : css === '24px'); })()`), 'save card padding matches viewport');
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
    window.__smokeTaskIds = [];
    const original = window.fetch.bind(window);
    window.fetch = async (...args) => {
      const response = await original(...args);
      if (response.status === 202 && String(args[0]).includes('/api/tasks')) {
        const payload = await response.clone().json();
        window.__smokeTaskId = payload.id || payload.task_id;
        window.__smokeTaskIds.push(window.__smokeTaskId);
      }
      return response;
    };
  })()`);
  async function browserPassword(value) {
    return evaluate(`(() => {
      const input = document.querySelector('#password');
      if (!input) return false;
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(input, ${JSON.stringify(value)});
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    })()`);
  }
  assert(await browserPassword('wrong-smoke-password'), 'password field exists');
  assert(await evaluate(`(() => { const b = document.querySelector('.sticky-start .start-button'); b?.click(); return !!b; })()`), 'wrong-password task submitted');
  const wrongId = await until(() => evaluate(`window.__smokeTaskIds?.[0] || false`), 40_000);
  const wrongTask = await until(async () => {
    const response = await fetch(new URL(`/api/tasks/${encodeURIComponent(wrongId)}`, origin));
    assert(response.ok, 'wrong-password task status must be readable');
    const result = await response.json();
    return ['failed', 'completed', 'succeeded'].includes(result.status) ? result : false;
  }, 180_000);
  assert.equal(wrongTask.status, 'failed', 'wrong password must fail without producing output');
  assert.equal(wrongTask.report?.files_written || 0, 0, 'wrong password must not extract files');
  assert(await until(() => evaluate(`Boolean([...document.querySelectorAll('.result-error-actions button')].find(b => b.textContent.includes('修改密码')))`)), 'wrong password offers password correction');
  assert(await evaluate(`![...document.querySelectorAll('.result-error-actions button, .output-check button')].some(b => /更换输出|重新检测输出目录|重新检测/.test(b.textContent))`), 'wrong password does not offer directory repair');
  assert(await browserPassword(password), 'corrected password can be entered');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('button')].find(e => e.textContent.includes('开始解压')); b?.click(); return !!b; })()`), 'start button exists');
  const taskId = await until(() => evaluate(`window.__smokeTaskIds?.[1] || false`), 40_000);
  assert.notEqual(taskId, wrongId, 'retry must create a new task');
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
  assert(await until(() => evaluate(`Boolean(document.querySelector('.guide-tabs [role="tab"]'))`)), 'guide opens');
  const guideEnvironmentRight = await evaluate(`document.querySelector('.environment').getBoundingClientRect().right`);
  assert(await evaluate(`(() => { const guide = document.querySelector('.guide-tabs'); const tab = guide?.querySelectorAll('[role="tab"]')[1]; tab?.click(); return !!tab; })()`), 'organize guide tab exists');
  assert(await until(() => evaluate(`document.querySelector('.guide-tabs [role="tab"]:nth-child(2)')?.getAttribute('aria-selected') === 'true' && document.querySelector('[role="tabpanel"]')?.textContent.length > 0`)), 'guide tabs stay functional');
  assert(Math.abs(await evaluate(`document.querySelector('.environment').getBoundingClientRect().right`) - guideEnvironmentRight) <= 1, 'guide tab switch keeps top environment horizontally stable');
  assert(await evaluate(`document.querySelector('.sidebar .nav-item.selected')?.textContent.includes('使用指南')`), 'guide navigation stays selected');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('nav button')].find(e => e.textContent.includes('目录整理')); b?.click(); return !!b; })()`), 'organizer navigation exists');
  assert(await until(() => evaluate(`Boolean(document.querySelector('.web-tool .utility-actions'))`)), 'organizer opens');
  assert(await evaluate(`(() => { const labels = [...document.querySelectorAll('.web-tool > .utility-actions button')].map(b => b.textContent.trim()); const upload = document.querySelector('input.web-folder-input'); return ['预览整理方案', '确认执行', '恢复上次整理'].every(label => labels.includes(label)) && upload && getComputedStyle(upload).display === 'none'; })()`), 'organizer actions persist and native upload input is hidden');
  // In-memory directory fixture: no host files are ever authorized, moved or deleted.
  await evaluate(`(() => {
    window.__smokeDirectoryWrites = 0;
    let exists = true;
    const empty = { kind: 'directory', name: 'empty', async *entries() {} };
    const root = { kind: 'directory', name: 'smoke-fixture',
      async *entries() { if (exists) yield ['empty', empty]; },
      async getDirectoryHandle(name) { if (name === 'empty' && exists) return empty; throw new DOMException('Missing', 'NotFoundError'); },
      async removeEntry(name) { if (name !== 'empty' || !exists) throw Error('Unexpected deletion'); window.__smokeDirectoryWrites++; exists = false; }
    };
    window.showDirectoryPicker = async () => root;
  })()`);
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('.utility-fields button')].find(e => e.textContent.includes('授权选择本机目录')); b?.click(); return !!b; })()`), 'fixture directory can be selected');
  assert(await until(() => evaluate(`document.body.innerText.includes('已选「smoke-fixture」')`)), 'fixture directory selected');
  assert(await evaluate(`(() => { const select = document.querySelector('.utility-fields select'); select.value = 'empty'; select.dispatchEvent(new Event('change', { bubbles: true })); return true; })()`), 'empty-only mode can be selected');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('.web-tool > .utility-actions button')].find(e => e.textContent.includes('确认执行')); b?.click(); return !!b; })()`), 'confirmation triggers read-only scan');
  assert(await until(() => evaluate(`Boolean(document.querySelector('.web-confirm'))`)), 'final confirmation appears without prior preview');
  assert.equal(await evaluate(`window.__smokeDirectoryWrites`), 0, 'read-only scan must not mutate directory');
  assert(await evaluate(`(() => { const dialog = document.querySelector('.web-confirm'); return dialog.textContent.includes('可清空目录 1 个') && !dialog.querySelector('button.primary').disabled; })()`), 'empty-only mode correctly enables cleanup');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('.web-confirm button')].find(e => e.textContent.includes('查看清单')); b?.click(); return !!b; })()`), 'final confirmation list toggle exists');
  assert(await until(() => evaluate(`document.querySelector('.web-confirm .log-lines')?.textContent.includes('待删除空目录：empty')`)), 'final confirmation shows actual empty-directory list');
  await evaluate(`document.querySelector('.web-confirm button.primary').click()`);
  assert(await until(() => evaluate(`window.__smokeDirectoryWrites === 1`)), 'cleanup only happens after explicit final confirmation');
  assert(await evaluate(`(() => { const b = [...document.querySelectorAll('.web-tool > .utility-actions button')].find(e => e.textContent.includes('确认执行')); return !!b && !b.disabled; })()`), 'actions stay visible after cleanup');
  await cdp('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await evaluate(`(() => { const organizer = document.querySelector('.web-tool'); const actions = [...organizer.querySelectorAll(':scope > .utility-actions button')]; return actions.length === 3 && actions.every(button => button.getBoundingClientRect().width > 0); })()`), 'organizer actions remain visible on narrow screens');
  await evaluate(`(() => { const b = [...document.querySelectorAll('nav button')].find(e => e.textContent.includes('批量解压')); b?.click(); })()`);
  assert(await until(() => evaluate(`getComputedStyle(document.querySelector('.web-output')).paddingLeft === '16px'`)), 'save card uses 16px padding on narrow screens');
  await cdp('Emulation.clearDeviceMetricsOverride');
  console.log(JSON.stringify({ passed: true, browser: true, filePicker: true, folderPicker: true, reselect: true, drop: true, wrongPassword: true, upload: true, download: true, organizerActions: true }));
} finally {
  socket?.close();
  if (browser && browser.exitCode === null) {
    browser.kill();
    await Promise.race([new Promise(ok => browser.once('exit', ok)), delay(8_000)]);
  }
  // The profile was created solely by this test inside the project scratch directory.
  await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
}
