import { useEffect, useRef, useState, type ChangeEvent } from 'react';
import type { TaskSnapshot } from './bridge';
import './webTools.css';

type FileInfo = { index: number; path: string; size: number };
type EnumerableDirectory = FileSystemDirectoryHandle & { entries(): AsyncIterableIterator<[string, FileSystemHandle]> };
function children(handle: FileSystemDirectoryHandle): AsyncIterableIterator<[string, FileSystemHandle]> { return (handle as EnumerableDirectory).entries(); }
type Entry = { from: string[]; to: string[]; status: 'move' | 'conflict' | 'unchanged' };
type Options = { mode: 'smart' | 'flat' | 'empty'; keep_top: boolean; conflict: 'skip' | 'rename'; clean_empty: boolean };
type Stamp = { size: number; modified: number };
type JournalItem = { from: string[]; to: string[]; stamp: Stamp; state: 'planned' | 'copied' | 'moved'; target?: Stamp };
type Journal = { root: FileSystemDirectoryHandle; items: JournalItem[]; created: number; completed?: boolean };
type Preview = { files: { path: string[]; stamp: Stamp }[]; dirs: string[][]; ignored: string[][]; items: Entry[]; conflicts: number; cleanable: number; cleanablePaths: string[][]; options: Options; root: FileSystemDirectoryHandle };
const terminal = new Set(['completed', 'complete', 'succeeded', 'success', 'failed', 'cancelled', 'canceled']);
const statusLabels: Record<string, string> = { queued: '等待处理', running: '正在整理', scanning: '正在扫描', extracting: '正在整理', completed: '已完成', complete: '已完成', succeeded: '已完成', success: '已完成', failed: '处理失败', cancelled: '已取消', canceled: '已取消' };
const journalDb = 'quickextract-web-organizer';
function errorText(error: unknown) { return error instanceof Error ? error.message : String(error); }
function readable(bytes: number) { return bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`; }
function legal(path: string): string[] {
  if (path.startsWith('/') || path.startsWith('\\') || /^[a-z]:/i.test(path) || path.includes('\\') || path.includes('\0')) throw new Error(`不安全的输出路径：${path}`);
  const parts = path.split('/');
  if (!parts.length || parts.some(part => !part || part === '.' || part === '..' || /[\u0000-\u001f]/.test(part))) throw new Error(`不安全的输出路径：${path}`);
  return parts;
}
function key(path: string[]) { return path.join('/').toLocaleLowerCase(); }
async function directory(root: FileSystemDirectoryHandle, parts: string[], create = false) {
  let node = root;
  for (const part of parts) node = await node.getDirectoryHandle(part, { create });
  return node;
}
async function fileAt(root: FileSystemDirectoryHandle, parts: string[], create = false) {
  const parent = await directory(root, parts.slice(0, -1), create);
  return parent.getFileHandle(parts[parts.length - 1], { create });
}
async function exists(root: FileSystemDirectoryHandle, parts: string[]) {
  try { await fileAt(root, parts); return true; }
  catch (e) { if (e instanceof DOMException && e.name === 'NotFoundError') return false; throw e; }
}
function stamp(file: File): Stamp { return { size: file.size, modified: file.lastModified }; }
async function streamCopy(source: File, target: FileSystemFileHandle, signal?: AbortSignal, onBytes?: (n: number) => void) {
  const writer = await target.createWritable();
  const reader = source.stream().getReader();
  try {
    for (;;) {
      if (signal?.aborted) throw new DOMException('已停止', 'AbortError');
      const { done, value } = await reader.read();
      if (done) break;
      await writer.write(value); onBytes?.(value.byteLength);
    }
    await writer.close();
  } catch (e) { await writer.abort().catch(() => undefined); throw e; }
  finally { reader.releaseLock(); }
}
// Byte-for-byte streaming comparison, independent of browser file timestamps.
async function identical(a: File, b: File): Promise<boolean> {
  if (a.size !== b.size) return false;
  const ra = a.stream().getReader(), rb = b.stream().getReader();
  try {
    let aa = new Uint8Array(0), bb = new Uint8Array(0), ia = 0, ib = 0, doneA = false, doneB = false;
    for (;;) {
      if (ia === aa.length && !doneA) { const r = await ra.read(); doneA = r.done; aa = r.value || new Uint8Array(0); ia = 0; }
      if (ib === bb.length && !doneB) { const r = await rb.read(); doneB = r.done; bb = r.value || new Uint8Array(0); ib = 0; }
      if (doneA || doneB) return doneA && doneB && ia === aa.length && ib === bb.length;
      const n = Math.min(aa.length - ia, bb.length - ib);
      for (let i = 0; i < n; i++) if (aa[ia + i] !== bb[ib + i]) return false;
      ia += n; ib += n;
    }
  } finally { await ra.cancel().catch(() => undefined); await rb.cancel().catch(() => undefined); ra.releaseLock(); rb.releaseLock(); }
}
function picker(): Promise<FileSystemDirectoryHandle> {
  const api = window as Window & { showDirectoryPicker?: (options?: { mode: 'read' | 'readwrite' }) => Promise<FileSystemDirectoryHandle> };
  if (!api.showDirectoryPicker || !window.isSecureContext) throw new Error('当前浏览器不支持本地文件夹授权；请使用 Chrome / Edge 的安全页面，或改用上传整理并下载 ZIP。');
  return api.showDirectoryPicker({ mode: 'readwrite' });
}
function database(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(journalDb, 1);
    request.onupgradeneeded = () => request.result.createObjectStore('records');
    request.onerror = () => reject(request.error);
    request.onsuccess = () => resolve(request.result);
  });
}
async function journalGet(): Promise<Journal | undefined> {
  const db = await database();
  try { return await new Promise((resolve, reject) => { const tx = db.transaction('records'); const req = tx.objectStore('records').get('latest'); req.onsuccess = () => resolve(req.result as Journal | undefined); req.onerror = () => reject(req.error); }); }
  finally { db.close(); }
}
async function journalSet(value: Journal | null): Promise<void> {
  const db = await database();
  try { await new Promise<void>((resolve, reject) => { const tx = db.transaction('records', 'readwrite'); if (value) tx.objectStore('records').put(value, 'latest'); else tx.objectStore('records').delete('latest'); tx.oncomplete = () => resolve(); tx.onerror = () => reject(tx.error); tx.onabort = () => reject(tx.error); }); }
  finally { db.close(); }
}

/** Streams server output directly to a user-authorized directory; the ZIP link remains in App. */
export function WebOutput({ task, overwrite }: { task: TaskSnapshot | null; overwrite: boolean }) {
  const [root, setRoot] = useState<FileSystemDirectoryHandle | null>(null);
  const [manifest, setManifest] = useState<FileInfo[]>([]);
  const [progress, setProgress] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [finished, setFinished] = useState<Set<number>>(new Set());
  const abort = useRef<AbortController | null>(null);
  useEffect(() => { abort.current?.abort(); setManifest([]); setFinished(new Set()); setProgress(''); setError(''); }, [task?.id]);
  useEffect(() => () => abort.current?.abort(), []);
  const ready = !!task && terminal.has(task.status) && (task.status === 'completed' || task.status === 'complete' || task.status === 'succeeded' || task.status === 'success' || task.report?.outcome === 'partial' || task.outcome === 'partial');
  async function choose() { try { setRoot(await picker()); setFinished(new Set()); setManifest([]); setProgress(''); setError(''); } catch (e) { if (!(e instanceof DOMException && e.name === 'AbortError')) setError(errorText(e)); } }
  async function load(id: string): Promise<FileInfo[]> {
    const res = await fetch(`/api/tasks/${encodeURIComponent(id)}/files`);
    if (!res.ok) throw new Error(`获取文件清单失败（${res.status}）：${await res.text()}`);
    const json: unknown = await res.json();
    if (!json || typeof json !== 'object' || !('files' in json) || !Array.isArray(json.files)) throw new Error('服务端文件清单格式不正确。');
    const used = new Set<number>(), destinations = new Set<string>();
    const files = json.files as FileInfo[];
    for (const f of files) {
      if (!Number.isSafeInteger(f.index) || f.index < 0 || used.has(f.index) || typeof f.path !== 'string' || !Number.isSafeInteger(f.size) || f.size < 0) throw new Error('服务端文件清单包含无效字段。');
      const destination = key(legal(f.path));
      if (destinations.has(destination)) throw new Error('服务端文件清单包含重复的目标路径。');
      destinations.add(destination); used.add(f.index);
    }
    setManifest(files); return files;
  }
  async function save() {
    if (!task || !root || busy) return;
    const controller = new AbortController(); abort.current = controller;
    setBusy(true); setError('');
    const failures: string[] = [], id = task.id;
    let saved = 0, skipped = 0;
    try {
      const files = await load(id);
      let bytes = 0;
      for (const info of files) {
        if (controller.signal.aborted) throw new DOMException('已停止', 'AbortError');
        if (finished.has(info.index)) { skipped++; continue; }
        const parts = legal(info.path);
        try {
          if (!overwrite && await exists(root, parts)) { skipped++; continue; }
          const response = await fetch(`/api/tasks/${encodeURIComponent(id)}/files/${info.index}`, { signal: controller.signal });
          if (!response.ok || !response.body) throw new Error(`下载失败（${response.status}）`);
          // Download into a random private staging name first; incomplete network transfers
          // never truncate a pre-existing destination, including overwrite mode.
          const parent = await directory(root, parts.slice(0, -1), true);
          const temporary = `.quickextract-${crypto.randomUUID()}.partial`;
          const tempHandle = await parent.getFileHandle(temporary, { create: true });
          try {
            const writer = await tempHandle.createWritable(); const reader = response.body.getReader();
            let received = 0;
            try {
              for (;;) {
                if (controller.signal.aborted) throw new DOMException('已停止', 'AbortError');
                const { done, value } = await reader.read(); if (done) break;
                await writer.write(value); received += value.byteLength;
                setProgress(`${saved + skipped + 1}/${files.length} · ${info.path} · ${readable(bytes + received)} / ${readable(files.reduce((n, f) => n + f.size, 0))}`);
              }
              if (received !== info.size) throw new Error(`文件长度不符（预期 ${info.size}，实际 ${received}）`);
              await writer.close();
            } catch (e) { await writer.abort().catch(() => undefined); throw e; }
            finally { reader.releaseLock(); }
            if (!overwrite && await exists(root, parts)) throw new Error('目标在下载期间出现冲突，原文件保持不变');
            const staged = await tempHandle.getFile();
            const prior = await exists(root, parts) ? await parent.getFileHandle(parts[parts.length - 1]) : null;
            const backupName = `.quickextract-${crypto.randomUUID()}.backup`;
            let backup: FileSystemFileHandle | null = null;
            if (prior) {
              backup = await parent.getFileHandle(backupName, { create: true });
              const previous = await prior.getFile();
              await streamCopy(previous, backup);
              if (!(await identical(previous, await backup.getFile()))) throw new Error(`旧文件备份校验失败；旧文件保持不变（备份 ${backupName}）`);
            }
            try {
              const target = await parent.getFileHandle(parts[parts.length - 1], { create: true });
              await streamCopy(staged, target, controller.signal);
              if (!(await identical(staged, await target.getFile()))) throw new Error('目标内容校验失败；源文件仍在服务端');
              bytes += received; saved++; setFinished(prev => new Set(prev).add(info.index));
              if (backup) await parent.removeEntry(backupName).catch(() => undefined);
            } catch (e) {
              if (backup) {
                try {
                  const saved = await backup.getFile();
                  const current = await parent.getFileHandle(parts[parts.length - 1], { create: true });
                  await streamCopy(saved, current);
                  if (!(await identical(saved, await current.getFile()))) throw new Error('旧文件恢复校验失败');
                  await parent.removeEntry(backupName).catch(() => undefined);
                } catch { throw new Error(`${errorText(e)}；恢复旧文件失败，请从 ${backupName} 手动恢复`); }
              }
              throw e;
            }
          } finally {
            // This randomly named staging file belongs only to this attempt. Even
            // after an aborted/failed write, remove its zero-byte/partial remnant.
            try { await parent.removeEntry(temporary); }
            catch (cleanupError) { failures.push(`${info.path}：暂存文件 ${temporary} 清理失败：${errorText(cleanupError)}`); }
          }
        } catch (e) { if (controller.signal.aborted) throw e; failures.push(`${info.path}：${errorText(e)}`); }
      }
      setProgress(`已保存 ${saved} 项 · 已存/跳过 ${skipped} 项 · 失败 ${failures.length} 项（共 ${files.length} 项）至「${root.name}」${failures.length ? '；可重新点击安全重试' : ''}`);
      if (failures.length) setError(failures.join('\n'));
    } catch (e) { setError(errorText(e)); }
    finally { abort.current = null; setBusy(false); }
  }
  return <section className="card web-tool web-output"><h2>保存到本地文件夹</h2><p className="field-hint">可授权输出目录逐个保存解压文件；原有「下载解压结果」ZIP 按钮仍可使用。浏览器不支持时请下载 ZIP。</p><div className="web-tool-actions"><button className="button secondary small" disabled={busy} onClick={() => void choose()}>{root ? `目标：${root.name}（更换）` : '授权选择输出目录'}</button><button className="button primary small" disabled={!ready || !root || busy} onClick={() => void save()}>{busy ? '保存中…' : finished.size ? '继续 / 重试保存' : '逐个保存文件'}</button>{busy && <button className="button secondary small" onClick={() => abort.current?.abort()}>停止</button>}</div>{manifest.length > 0 && <small>文件清单：{manifest.length} 项 · 已保存 {finished.size} 项{overwrite ? ' · 已授权覆盖同名文件' : ' · 同名文件将跳过'}</small>}{progress && <p role="status">{progress}</p>}{error && <p role="alert" className="warning-note web-error">{error}</p>}</section>;
}

async function scan(root: FileSystemDirectoryHandle) {
  const files: { path: string[]; stamp: Stamp }[] = [], dirs: string[][] = [], ignored: string[][] = [];
  async function walk(dir: FileSystemDirectoryHandle, parent: string[]) {
    for await (const [name, handle] of children(dir)) {
      // Never descend into hidden, marker or application-owned directories.
      if (name.startsWith('.') || name === 'node_modules' || name === '解压结果') { ignored.push([...parent, name]); continue; }
      const path = [...parent, name];
      if (files.length + dirs.length >= 100000) throw new Error('目录项目过多，已停止扫描（上限 100000 项）。');
      if (handle.kind === 'directory') { dirs.push(path); await walk(handle as FileSystemDirectoryHandle, path); }
      else if (handle.kind === 'file') files.push({ path, stamp: stamp(await (handle as FileSystemFileHandle).getFile()) });
    }
  }
  await walk(root, []);
  files.sort((a, b) => key(a.path).localeCompare(key(b.path)));
  dirs.sort((a, b) => key(a).localeCompare(key(b)));
  return { files, dirs, ignored };
}
function plan(root: FileSystemDirectoryHandle, data: Awaited<ReturnType<typeof scan>>, options: Options): Preview {
  const branches = new Map<string, Set<string>>();
  for (const { path } of data.files) for (let i = 0; i < path.length; i++) {
    const prefix = key(path.slice(0, i));
    if (!branches.has(prefix)) branches.set(prefix, new Set());
    branches.get(prefix)!.add(path[i].toLocaleLowerCase());
  }
  const occupied = new Set(data.files.map(file => key(file.path)));
  const items: Entry[] = [];
  let conflicts = 0;
  for (const file of data.files) {
    const from = file.path;
    let to = options.mode === 'empty' ? from : options.mode === 'flat' ? from.slice(-1) : from.filter((_, i) => i === from.length - 1 || (options.keep_top && i === 0) || (branches.get(key(from.slice(0, i)))?.size || 0) > 1);
    let status: Entry['status'] = key(from) === key(to) ? 'unchanged' : 'move';
    if (status === 'move' && (occupied.has(key(to)) || data.dirs.some(dir => key(dir) === key(to)))) {
      conflicts++;
      if (options.conflict === 'skip') status = 'conflict';
      else {
        const name = to[to.length - 1], dot = name.lastIndexOf('.');
        const base = dot > 0 ? name.slice(0, dot) : name, ext = dot > 0 ? name.slice(dot) : '';
        let found = false;
        for (let index = 2; index < 10000; index++) {
          const candidate = [...to.slice(0, -1), `${base} (${index})${ext}`];
          if (!occupied.has(key(candidate)) && !data.dirs.some(dir => key(dir) === key(candidate))) { to = candidate; found = true; break; }
        }
        if (!found) { status = 'conflict'; }
      }
    }
    if (status === 'move') occupied.add(key(to));
    items.push({ from, to, status });
  }
  const remaining = items.filter(item => item.status !== 'move').map(item => item.from);
  const destinations = items.filter(item => item.status === 'move').map(item => item.to);
  const occupiedDirs = [...remaining, ...destinations, ...data.ignored];
  const cleanable = data.dirs.filter(dir => !occupiedDirs.some(path => key(path.slice(0, dir.length)) === key(dir)));
  // A directory containing only directories that also become empty is itself removable.
  return { ...data, root, options, items, conflicts, cleanable: cleanable.length, cleanablePaths: cleanable };
}
async function cleanEmpty(root: FileSystemDirectoryHandle, dirs: string[][]) {
  let removed = 0;
  for (const parts of [...dirs].sort((a, b) => b.length - a.length)) {
    try {
      const node = await directory(root, parts);
      let empty = true;
      for await (const _entry of children(node)) { empty = false; break; }
      if (empty) { await (await directory(root, parts.slice(0, -1))).removeEntry(parts[parts.length - 1]); removed++; }
    } catch { /* never recursively remove a directory or delete one that changed */ }
  }
  return removed;
}
async function restore(): Promise<{ restored: number; errors: string[] }> {
  const journal = await journalGet();
  if (!journal) return { restored: 0, errors: ['没有可恢复的本地记录。'] };
  const root = journal.root;
  let restored = 0;
  const errors: string[] = [];
  for (const item of [...journal.items].reverse()) {
    if (item.state === 'planned') continue;
    try {
      const target = await (await fileAt(root, item.to)).getFile();
      if (!item.target || target.size !== item.target.size || target.lastModified !== item.target.modified) throw new Error('目标已变化，保留原件与目标');
      const sourceExists = await exists(root, item.from);
      if (!sourceExists) {
        const destination = await fileAt(root, item.from, true);
        await streamCopy(target, destination);
      }
      const source = await (await fileAt(root, item.from)).getFile();
      if (!(await identical(source, target))) throw new Error('回写后文件不一致，保留原件与目标');
      await (await directory(root, item.to.slice(0, -1))).removeEntry(item.to[item.to.length - 1]);
      item.state = 'planned'; await journalSet(journal); restored++;
    } catch (e) { errors.push(`${item.to.join('/')}：${errorText(e)}`); }
  }
  if (!errors.length) await journalSet(null);
  return { restored, errors };
}

/** Browser-local organizer with optional service-side upload → organized ZIP fallback. */
export function WebOrganizePage({ blocked, onBusyChange }: { blocked: boolean; onBusyChange: (busy: boolean) => void }) {
  const [root, setRoot] = useState<FileSystemDirectoryHandle | null>(null);
  const [options, setOptions] = useState<Options>({ mode: 'smart', keep_top: true, conflict: 'skip', clean_empty: false });
  const [preview, setPreview] = useState<Preview | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [showConfirmList, setShowConfirmList] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const [uploadFiles, setUploadFiles] = useState<File[]>([]);
  const [uploadTask, setUploadTask] = useState<TaskSnapshot | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const lock = blocked || busy;
  useEffect(() => { input.current?.setAttribute('webkitdirectory', ''); }, []);
  function change<K extends keyof Options>(key: K, value: Options[K]) { setOptions(prev => ({ ...prev, [key]: value })); setPreview(null); setConfirming(false); }
  async function running<T>(work: () => Promise<T>): Promise<T | undefined> {
    setBusy(true); onBusyChange(true); setError(''); setMessage('');
    try { return await work(); } catch (e) { setError(errorText(e)); return undefined; }
    finally { setBusy(false); onBusyChange(false); }
  }
  async function choose() { if (lock) return; try { setRoot(await picker()); setPreview(null); setConfirming(false); setError(''); } catch (e) { if (!(e instanceof DOMException && e.name === 'AbortError')) setError(errorText(e)); } }
  async function inspect() {
    if (!root || lock) return;
    setConfirming(false);
    await running(async () => { const data = await scan(root); setPreview(plan(root, data, options)); });
  }
  async function requestExecute() {
    if (!root || lock) return;
    if (!preview) {
      await running(async () => { const data = await scan(root); setPreview(plan(root, data, options)); setConfirming(true); });
    } else setConfirming(true);
  }
  async function executeConfirmed() {
    if (!preview || !confirming || lock) return;
    const proposed = preview;
    const moves = proposed.items.filter(item => item.status === 'move').length;
    const removals = proposed.options.clean_empty || proposed.options.mode === 'empty' ? proposed.cleanable : 0;
    if (!moves && !removals) return;
    setConfirming(false);
    await running(async () => {
      const current = await scan(proposed.root);
      if (JSON.stringify(current.files) !== JSON.stringify(proposed.files) || JSON.stringify(current.dirs) !== JSON.stringify(proposed.dirs) || JSON.stringify(current.ignored) !== JSON.stringify(proposed.ignored)) throw new Error('目录自预览以来已变化，请重新预览。');
      const old = moves ? await journalGet() : undefined;
      if (old) {
        if (!old.completed) throw new Error('上一次整理未完成，已有可恢复记录；请先尝试恢复，避免覆盖记录。');
        if (!window.confirm('上次整理已完成，但仍保存着撤销记录。继续将用本次整理记录替换上次记录，原文件及整理后的文件均不会因此删除；之后无法撤销上次整理。确认继续？')) return;
      }
      const items: JournalItem[] = proposed.items.filter(entry => entry.status === 'move').map(entry => ({ from: entry.from, to: entry.to, stamp: proposed.files.find(file => key(file.path) === key(entry.from))!.stamp, state: 'planned' }));
      const journal: Journal = { root: proposed.root, items, created: Date.now(), completed: false };
      if (items.length) await journalSet(journal); // If persistence unavailable, never delete an original.
      const issues: string[] = [];
      let moved = 0;
      for (const item of items) {
        try {
          const sourceHandle = await fileAt(proposed.root, item.from), source = await sourceHandle.getFile();
          if (source.size !== item.stamp.size || source.lastModified !== item.stamp.modified || await exists(proposed.root, item.to)) throw new Error('源文件已变化或目标已有文件，跳过');
          const dest = await fileAt(proposed.root, item.to, true);
          await streamCopy(source, dest);
          const copied = await dest.getFile();
          if (!(await identical(source, copied))) throw new Error('复制校验失败；已保留源文件');
          item.target = stamp(copied); item.state = 'copied'; await journalSet(journal);
          // Recheck source after the copy, prior to deletion. If changed, preserve it.
          const latest = await sourceHandle.getFile();
          if (latest.size !== item.stamp.size || latest.lastModified !== item.stamp.modified || !(await identical(latest, copied))) throw new Error('源文件在复制时被修改，已保留源文件');
          await (await directory(proposed.root, item.from.slice(0, -1))).removeEntry(item.from[item.from.length - 1]);
          item.state = 'moved'; await journalSet(journal); moved++;
        } catch (e) { issues.push(`${item.from.join('/')}：${errorText(e)}`); }
      }
      const removed = proposed.options.clean_empty || proposed.options.mode === 'empty' ? await cleanEmpty(proposed.root, proposed.dirs) : 0;
      if (items.length) {
        if (!moved && !journal.items.some(item => item.state === 'copied')) await journalSet(null);
        else if (!issues.length && items.every(item => item.state === 'moved')) {
          journal.completed = true;
          await journalSet(journal);
        }
      }
      setPreview(null);
      setMessage(`已整理 ${moved} 项 · 清理空目录 ${removed} 个 · 跳过/失败 ${proposed.items.length - moved - proposed.items.filter(i => i.status === 'unchanged').length} 项。${moved ? '恢复记录保存在此浏览器，可尝试恢复上次整理。' : ''}`);
      if (issues.length) setError(issues.join('\n'));
    });
  }
  async function recover() {
    if (lock || !window.confirm('尝试恢复上一次本地整理？仅当目标仍与记录一致且源文件可安全校验时才删除目标。')) return;
    await running(async () => {
      const result = await restore(); setMessage(`恢复 ${result.restored} 项。${result.errors.length ? '无法安全恢复的文件保持原状。' : ''}`);
      if (result.errors.length) setError(result.errors.join('\n'));
    });
  }
  async function upload() {
    if (lock || !uploadFiles.length) return;
    await running(async () => {
      const form = new FormData();
      form.append('paths', JSON.stringify(uploadFiles.map(file => file.webkitRelativePath || file.name)));
      uploadFiles.forEach(file => form.append('files', file, file.name));
      form.append('config', JSON.stringify({ input_dir: '', output_dir: '', password: '', overwrite: false, delete_source: false, media: 'all', keep_other: true, engine: 'auto', compact_dirs: false, nested_min_bytes: 0, temp_mode: 'auto', temp_dir: '', limits: { max_depth: 20, max_entries: 100000, max_bytes: 20 * 1024 ** 3 }, organize: { mode: options.mode === 'empty' ? 'smart' : options.mode, keep_top: options.mode === 'smart' && options.keep_top, conflict: options.conflict, clean_empty: options.mode === 'empty' || options.clean_empty } }));
      const response = await fetch('/api/tasks', { method: 'POST', body: form });
      if (!response.ok) throw new Error(`上传失败（${response.status}）：${await response.text()}`);
      const data = await response.json() as TaskSnapshot & { task_id?: string };
      const id = data.id || data.task_id;
      if (!id) throw new Error('任务响应缺少 ID');
      setUploadTask({ ...data, id, status: data.status || 'queued' });
      setMessage('上传成功，服务器正在整理；完成后可下载 ZIP。');
    });
  }
  useEffect(() => {
    if (!uploadTask || terminal.has(uploadTask.status)) return;
    let disposed = false; let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const response = await fetch(`/api/tasks/${encodeURIComponent(uploadTask.id)}`);
        if (!response.ok) throw new Error(`任务查询失败（${response.status}）`);
        if (!disposed) { const data = await response.json() as TaskSnapshot; setUploadTask(data); if (terminal.has(data.status)) return; }
      } catch (e) { if (!disposed) setError(errorText(e)); }
      if (!disposed) timer = setTimeout(poll, 1000);
    };
    timer = setTimeout(poll, 1000);
    return () => { disposed = true; clearTimeout(timer); };
  }, [uploadTask?.id, uploadTask?.status]);
  function added(e: ChangeEvent<HTMLInputElement>) { setUploadFiles(Array.from(e.target.files || [])); setUploadTask(null); e.target.value = ''; }
  return <section className="card utility-card web-tool"><div className="section-heading"><span className="step">01</span><h2>网页目录整理</h2><span className="section-caption">先预览，再执行</span></div><p className="field-hint">本机授权整理不会上传文件。仅在复制、逐字节验证并保存可恢复记录后才移除原件；浏览器关闭后可在同一浏览器尝试恢复。</p><div className="utility-fields"><label>授权目录<button className="button secondary small" disabled={lock} onClick={() => void choose()}>{root ? `已选「${root.name}」 · 更换` : '授权选择本机目录'}</button></label><label>模式<select disabled={lock} value={options.mode} onChange={e => change('mode', e.target.value as Options['mode'])}><option value="smart">智能整理（精简无分支目录）</option><option value="flat">全部提升到根目录</option><option value="empty">仅清理空目录</option></select></label><label className="checkbox-row"><input type="checkbox" checked={options.keep_top} disabled={lock || options.mode !== 'smart'} onChange={e => change('keep_top', e.target.checked)} /><span>保留顶层目录</span></label><label>同名冲突<select disabled={lock} value={options.conflict} onChange={e => change('conflict', e.target.value as Options['conflict'])}><option value="skip">跳过（不覆盖）</option><option value="rename">重命名</option></select></label><label className="checkbox-row"><input type="checkbox" checked={options.clean_empty || options.mode === 'empty'} disabled={lock || options.mode === 'empty'} onChange={e => change('clean_empty', e.target.checked)} /><span>清理空目录（只删确认空的目录）</span></label></div><div className="utility-actions">
<button className="button primary small" disabled={!root || lock} onClick={() => void inspect()}>预览整理方案</button><button className="button secondary small" disabled={!root || lock || !!preview && !preview.items.some(item => item.status === 'move') && (!(preview.options.clean_empty || preview.options.mode === 'empty') || preview.cleanable === 0)} onClick={() => void requestExecute()}>确认执行</button><button className="button secondary small" disabled={lock} onClick={() => void recover()}>恢复上次整理</button></div>{confirming && preview && <div className="web-confirm" role="dialog" aria-label="最终确认"><h3>最终确认：{preview.root.name}</h3><p>待移动 {preview.items.filter(item => item.status === 'move').length} 项 · 冲突 {preview.conflicts} 项 · 可清空目录 {preview.options.clean_empty || preview.options.mode === 'empty' ? preview.cleanable : 0} 个。仅在确认后逐一复制、校验并移除源文件。</p><button className="button secondary small" onClick={() => setShowConfirmList(value => !value)}>{showConfirmList ? '收起清单' : '查看清单'}</button>{showConfirmList && <div className="log-lines">{preview.items.map((item, i) => <div key={i}>{item.from.join('/')} → {item.to.join('/')}（{item.status === 'move' ? '待移动' : item.status === 'conflict' ? '冲突跳过' : '保持不变'}）</div>)}{preview.options.clean_empty || preview.options.mode === 'empty' ? <><div>预计清理空目录：{preview.cleanable} 个</div>{preview.cleanablePaths.map((parts, i) => <div key={`empty-${i}`}>待删除空目录：{parts.join('/')}</div>)}</> : null}</div>}<div className="utility-actions"><button className="button primary small" disabled={lock || !preview.items.some(item => item.status === 'move') && (!(preview.options.clean_empty || preview.options.mode === 'empty') || preview.cleanable === 0)} onClick={() => void executeConfirmed()}>执行已确认操作</button><button className="button secondary small" onClick={() => setConfirming(false)}>取消</button></div></div>}{preview && <div className="utility-result"><h3>预览清单</h3><p>扫描 {preview.files.length} 文件 · 待移动 {preview.items.filter(i => i.status === 'move').length} · 冲突 {preview.conflicts} · 可清理空目录 {preview.cleanable} · 目录 {preview.dirs.length}</p>
<div className="log-lines">{preview.items.slice(0, 200).map((item, i) => <div key={i}>{item.from.join('/')} → {item.to.join('/')} · {item.status}</div>)}{preview.items.length > 200 && <div>仅显示前 200 项，共 {preview.items.length} 项。</div>}</div></div>}<div className="utility-result"><h3>上传整理并下载 ZIP（兼容模式）</h3><p className="field-hint">不支持本地目录授权时，可选择文件夹上传到当前连接的服务；服务端按同一规则整理输出。</p><input ref={input} type="file" multiple onChange={added} disabled={lock} aria-label="上传整理文件夹" className="web-folder-input" tabIndex={-1} /><div className="web-tool-actions"><button className="button secondary small" disabled={lock} onClick={() => input.current?.click()}>选择待上传的文件夹</button><button className="button primary small" disabled={lock || !uploadFiles.length} onClick={() => void upload()}>上传并整理（{uploadFiles.length} 文件）</button></div>{uploadTask && <p role="status">服务器任务 {uploadTask.id} · {statusLabels[uploadTask.status] || '处理中'} {uploadTask.message || uploadTask.error || ''}{terminal.has(uploadTask.status) && <a className="button secondary small" href={`/api/tasks/${encodeURIComponent(uploadTask.id)}/result`} download>下载整理结果 ZIP</a>}</p>}</div>{busy && <p role="status">正在处理，请勿关闭页面或同时发起其他任务…</p>}{message && <p role="status">{message}</p>}{error && <p role="alert" className="warning-note web-error">{error}</p>}</section>;
}
