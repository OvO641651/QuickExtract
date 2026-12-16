import { spawn } from 'node:child_process';
import { mkdtemp, rm, readFile } from 'node:fs/promises';
import { resolve, join } from 'node:path';
import { createHash } from 'node:crypto';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

const password = process.env.QUICKEXTRACT_SAMPLE_PASSWORD;
assert(password, 'Set QUICKEXTRACT_SAMPLE_PASSWORD');
const scratch = await mkdtemp(resolve('.build-tools/temp/web-'));
const server = spawn(resolve(process.env.QUICKEXTRACT_API || 'release/Web/quickextract-api.exe'), [], {
  env: { ...process.env, QUICKEXTRACT_PORT: '0', QUICKEXTRACT_SCRATCH: scratch,
    QUICKEXTRACT_WORKER: resolve(process.env.QUICKEXTRACT_WORKER || 'release/Web/quickextract-worker.exe'),
    QUICKEXTRACT_WEB_DIST: resolve(process.env.QUICKEXTRACT_WEB_DIST || 'release/Web/web') },
});
let output = '';
let socket;
const port = await new Promise((ok, fail) => {
  const timeout = setTimeout(() => fail(new Error('API did not start: ' + output)), 15_000);
  server.stderr.on('data', chunk => {
    output += chunk;
    const match = output.match(/listening at http:\/\/127\.0\.0\.1:(\d+)/);
    if (match) { clearTimeout(timeout); ok(match[1]); }
  });
  server.once('exit', code => fail(new Error(`API exited early (${code}): ${output}`)));
});
const origin = `http://127.0.0.1:${port}`;
async function until(fn, timeout = 40_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await fn();
    if (result) return result;
    await delay(250);
  }
  throw new Error('Timed out waiting for web task');
}
try {
  const bad = await fetch(`${origin}/api/tasks/probe`, { headers: { Origin: 'http://evil.example' } });
  assert.equal(bad.status, 403);
  const paths = ['docs/docs.zi删.png', 'docs/123/1.zi1'];
  const form2 = new FormData();
  form2.append('config', JSON.stringify({
    password, overwrite: false, limits: { max_bytes: 67108864, max_entries: 200, max_depth: 8 },
    media: 'image', keep_other: false,
  }));
  form2.append('paths', JSON.stringify(paths));
  for (const path of paths) {
    form2.append('files', new Blob([await readFile(path)]), path.split('/').at(-1));
  }
  const created = await fetch(`${origin}/api/tasks`, { method: 'POST', headers: { Origin: origin }, body: form2 });
  assert.equal(created.status, 202);
  const { id } = await created.json();
  const task = await until(async () => {
    const response = await fetch(`${origin}/api/tasks/${id}`);
    const snapshot = await response.json();
    if (snapshot.status === 'failed') throw new Error(JSON.stringify(snapshot));
    return snapshot.status === 'succeeded' && snapshot;
  });
  const report = task.report;
  assert(report.outputs.every(path => !/^[A-Za-z]:|^[/\\]/.test(path)), 'report must contain only relative output paths');
  assert(!JSON.stringify(task).includes(scratch.replaceAll('\\', '\\\\')), 'report must not expose scratch path');
  assert.equal(report.source_count, 2, JSON.stringify(report));
  assert.equal(report.archive_count, 5, JSON.stringify(report));
  const fileResponse = await fetch(`${origin}/api/tasks/${id}/files`);
  assert.equal(fileResponse.status, 200);
  const { files } = await fileResponse.json();
  assert(files.length >= 3, JSON.stringify(files));
  for (const [index, file] of files.entries()) {
    assert.equal(file.index, index);
    assert(!file.path.startsWith('/') && !file.path.includes('..'));
    const single = await fetch(`${origin}/api/tasks/${id}/files/${index}`);
    assert.equal(single.status, 200);
    assert.equal((await single.arrayBuffer()).byteLength, file.size);
  }
  assert.equal((await fetch(`${origin}/api/tasks/${id}/files/999999`)).status, 404);
  const download = await fetch(`${origin}/api/tasks/${id}/result`);
  assert.equal(download.status, 200);
  const zipBytes = Buffer.from(await download.arrayBuffer());
  const resultPath = join(scratch, 'result.zip');
  const { writeFile } = await import('node:fs/promises');
  await writeFile(resultPath, zipBytes);
  const { execFileSync } = await import('node:child_process');
  const listing = JSON.parse(execFileSync('python', ['-c', 'import sys,zipfile,json; z=zipfile.ZipFile(sys.argv[1]); print(json.dumps(z.namelist(),ensure_ascii=True))', resultPath], { encoding: 'utf8' }));
  const jpgs = listing.filter(path => /\.jpg$/i.test(path)).sort();
  assert.deepEqual(jpgs, [
    'docs/123/1.zi1/1.zip.123/1.jpg',
    'docs/docs.zi删.png/12.zi/12.jpg',
    'docs/docs.zi删.png/123.zi删.mp4/123.jpg',
  ]);
  const organizeForm = new FormData();
  organizeForm.append('config', JSON.stringify({ limits: { max_bytes: 67108864, max_entries: 200, max_depth: 8 }, organize: { mode: 'flat', keep_top: false, conflict: 'rename', clean_empty: true } }));
  organizeForm.append('paths', JSON.stringify(['folder-a/notes.txt', 'folder-b/notes.txt', 'pictures/photo.png']));
  for (const [name, content] of [['notes.txt', 'first'], ['notes.txt', 'second'], ['photo.png', 'picture']]) {
    organizeForm.append('files', new Blob([content]), name);
  }
  const organizeResponse = await fetch(`${origin}/api/tasks`, { method: 'POST', body: organizeForm });
  assert.equal(organizeResponse.status, 202);
  const organizedId = (await organizeResponse.json()).id;
  const organized = await until(async () => {
    const snapshot = await (await fetch(`${origin}/api/tasks/${organizedId}`)).json();
    if (snapshot.status === 'failed') throw Error(JSON.stringify(snapshot));
    return snapshot.status === 'succeeded' && snapshot;
  });
  assert.deepEqual(organized.report.outputs.sort(), ['notes (2).txt', 'notes.txt', 'photo.png']);
  const organizedFiles = (await (await fetch(`${origin}/api/tasks/${organizedId}/files`)).json()).files;
  assert.equal(organizedFiles.length, 3);
  const singleText = await fetch(`${origin}/api/tasks/${organizedId}/files/${organizedFiles.find(f => f.path === 'notes.txt').index}`);
  assert.equal(await singleText.text(), 'first');
  assert.equal((await fetch(`${origin}/api/tasks/${organizedId}/result`)).status, 200);
  const duplicate = new FormData();
  duplicate.append('config', JSON.stringify({ limits: { max_bytes: 1000, max_entries: 10, max_depth: 2 } }));
  duplicate.append('paths', JSON.stringify(['duplicate.txt', 'duplicate.txt']));
  duplicate.append('files', new Blob(['a']), 'duplicate.txt');
  duplicate.append('files', new Blob(['b']), 'duplicate.txt');
  assert.equal((await fetch(`${origin}/api/tasks`, {method:'POST',body:duplicate})).status, 400);
  console.log(JSON.stringify({ passed: true, source_count: report.source_count, archives: report.archive_count, files: jpgs, zipBytes: zipBytes.length }));
} finally {
  socket?.close();
  if (server.exitCode === null) await new Promise(ok => { server.once('exit', ok); server.kill(); });
  await rm(scratch, { recursive: true, force: true, maxRetries: 4 });
}
