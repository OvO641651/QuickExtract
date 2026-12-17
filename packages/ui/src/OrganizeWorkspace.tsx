import { useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { createBridge } from './bridge';
import { OrganizePage } from './OrganizePage';
import { WebOrganizePage } from './WebTools';
import { Switch } from './Switch';
import './organizeWorkspace.css';

export type MoveMode = 'move' | 'smart' | 'flat';
type Filter = 'all' | 'image' | 'video' | 'media' | 'archive' | 'custom';
type Conflict = 'rename' | 'skip';
type Mapping = { input: string; output: string };
type MoveOptions = { rows: Mapping[]; mode: MoveMode; keep_top: boolean; clean_empty: boolean; conflict: Conflict; filter: Filter; include: string[]; exclude: string[] };
type MovePreview = { token: string; scanned: number; moves: number; conflicts: number; empty_dirs: number; bytes: number; items: { from: string; to: string; status: string }[] };
type MoveResult = { moved: number; removed: number; skipped: number; errors: string[] };
type Template = { name: string; mode: MoveMode; keep_top: boolean; clean_empty: boolean; conflict: Conflict; filter: Filter; include: string; exclude: string; batch: boolean; rows?: Mapping[]; sharedOutput?: string; tab?: 'quick' | 'combined' };
const templateKey = 'quickextract-move-templates-v1';
function templateStorageKey(mode: 'desktop' | 'web') { return `${templateKey}-${mode}`; }
const initial: MoveOptions = { rows: [{ input: '', output: '' }], mode: 'move', keep_top: false, clean_empty: false, conflict: 'rename', filter: 'all', include: [], exclude: [] };
function text(error: unknown) { return error instanceof Error ? error.message : String(error); }
function lines(value: string) { return value.split(/[\r\n,;]+/).map(x => x.trim()).filter(Boolean); }
function validPatterns(value: string) { return lines(value).map(x => x.trim().replace(/^\*?\./, '').toLocaleLowerCase()).filter(Boolean); }
function extensionMatch(name: string, extension: string) { return name === extension || name.endsWith(`.${extension}`); }
function parseMappings(value: string): Mapping[] { return value.split(/\r?\n/).map(x => x.trim()).filter(Boolean).map(row => { const pair = row.split(/\s*(?:\t|→|=>)\s*/); return { input: pair[0].trim(), output: (pair[1] || '').trim() }; }); }
function loadTemplates(mode: 'desktop' | 'web'): Template[] { try { const raw: unknown = JSON.parse(localStorage.getItem(templateStorageKey(mode)) || '[]'); return Array.isArray(raw) ? raw.filter((item): item is Template => !!item && typeof item.name === 'string' && ['move', 'smart', 'flat'].includes(item.mode)) : []; } catch { return []; } }
function isAbort(error: unknown) { return error instanceof DOMException && error.name === 'AbortError'; }

type BrowserRow = { id: number; source: FileSystemDirectoryHandle | null; destination: FileSystemDirectoryHandle | null };
type BrowserItem = { row: number; path: string[]; target: string[]; file: File; status: 'copy' | 'skip' };
type BrowserPreview = { items: BrowserItem[]; scanned: number; bytes: number; conflicts: number; signature: string };
type BrowserDirectory = FileSystemDirectoryHandle & { entries(): AsyncIterableIterator<[string, FileSystemHandle]> };
function entries(dir: FileSystemDirectoryHandle) { return (dir as BrowserDirectory).entries(); }
function pathKey(path: string[]) { return path.join('/').toLocaleLowerCase(); }
async function browserDir(root: FileSystemDirectoryHandle, path: string[], create = false) { let current = root; for (const part of path) current = await current.getDirectoryHandle(part, { create }); return current; }
async function browserExists(root: FileSystemDirectoryHandle, path: string[]) {
  try { const parent = await browserDir(root, path.slice(0, -1)); for await (const [name] of entries(parent)) if (name.toLocaleLowerCase() === path[path.length - 1].toLocaleLowerCase()) return true; return false; }
  catch (error) { if (error instanceof DOMException && error.name === 'NotFoundError') return false; throw error; }
}
function browserPicker() {
  const browser = window as Window & { showDirectoryPicker?: (options: { mode: 'read' | 'readwrite' }) => Promise<FileSystemDirectoryHandle> };
  if (!window.isSecureContext || !browser.showDirectoryPicker) throw new Error('当前浏览器不支持目录授权。请使用安全上下文中的新版 Chrome / Edge；不能授权时请使用「原目录整理」的上传并下载 ZIP。');
  return browser.showDirectoryPicker({ mode: 'readwrite' });
}
function accepted(path: string[], filter: Filter, include: string[], exclude: string[]) {
  const name = path[path.length - 1].toLowerCase();
  const image = /\.(png|jpe?g|gif|webp|bmp|heic|avif|tiff?)$/i.test(name), video = /\.(mp4|mkv|mov|avi|webm|m4v|flv|wmv)$/i.test(name), archive = /\.(zip|7z|rar|tar|gz|bz2|xz)$/i.test(name);
  const filterPass = filter === 'all' || (filter === 'image' && image) || (filter === 'video' && video) || (filter === 'media' && (image || video)) || (filter === 'archive' && (archive || name.endsWith('.qesplit.json'))) || filter === 'custom';
  const matching = (rule: string) => extensionMatch(name, rule);
  return filterPass && (filter !== 'custom' || include.length > 0) && (!include.length || include.some(matching)) && !exclude.some(matching);
}
async function browserScan(root: FileSystemDirectoryHandle, filter: Filter, include: string[], exclude: string[]) {
  const result: { path: string[]; file: File }[] = [];
  async function walk(dir: FileSystemDirectoryHandle, parent: string[]) {
    for await (const [name, handle] of entries(dir)) {
      if (name.startsWith('.') || name === 'node_modules') continue;
      const path = [...parent, name];
      if (result.length >= 100000) throw new Error('文件数量超过 100000 项，请缩小授权范围。');
      if (handle.kind === 'directory') await walk(handle as FileSystemDirectoryHandle, path);
      else if (handle.kind === 'file') {
        if (/\.qesplit\.json$|\.\d{3,4}$/i.test(name)) throw new Error('发现分卷或分卷清单：网页无法验证完整卷组，已停止。请使用桌面版安全移动完整卷组。');
        if (accepted(path, filter, include, exclude)) result.push({ path, file: await (handle as FileSystemFileHandle).getFile() });
      }
    }
  }
  await walk(root, []); return result;
}
function browserTarget(path: string[], mode: MoveMode, keepTop: boolean, rootName: string, branches: Map<string, Set<string>>): string[] {
  const out = mode === 'flat' ? path.slice(-1) : mode === 'smart' ? path.filter((_, i) => i === path.length - 1 || (keepTop && i === 0) || (branches.get(pathKey(path.slice(0, i)))?.size || 0) > 1) : path;
  return [...(keepTop ? [rootName] : []), ...out];
}
async function nestedDestination(source: FileSystemDirectoryHandle, destination: FileSystemDirectoryHandle): Promise<boolean> {
  async function search(node: FileSystemDirectoryHandle, depth: number): Promise<boolean> {
    if (await node.isSameEntry(destination)) return true;
    if (depth > 80) throw new Error('目录嵌套过深，无法安全验证目标目录。');
    for await (const [name, child] of entries(node)) if (child.kind === 'directory' && !name.startsWith('.') && await search(child as FileSystemDirectoryHandle, depth + 1)) return true;
    return false;
  }
  return search(source, 0);
}
async function browserPlan(rows: BrowserRow[], options: MoveOptions): Promise<BrowserPreview> {
  const items: BrowserItem[] = [], used = new Set<string>(); let bytes = 0, conflicts = 0;
  for (const row of rows) {
    if (!row.source || !row.destination) throw new Error('每一行都必须授权来源和目标目录。');
    if (await nestedDestination(row.source, row.destination) || await nestedDestination(row.destination, row.source)) throw new Error('来源与目标目录重叠，无法安全规划；请另选不重叠的授权目录。');
    const files = await browserScan(row.source, options.filter, options.include, options.exclude);
    const branches = new Map<string, Set<string>>();
    for (const { path } of files) for (let i = 0; i < path.length; i++) { const prefix = pathKey(path.slice(0, i)); if (!branches.has(prefix)) branches.set(prefix, new Set()); branches.get(prefix)!.add(path[i].toLocaleLowerCase()); }
    for (const { path, file } of files) {
      bytes += file.size;
      const target = browserTarget(path, options.mode, options.keep_top, row.source.name, branches);
      let chosen = target, collision = used.has(pathKey(chosen)) || await browserExists(row.destination, chosen);
      if (collision) {
        conflicts++;
        if (options.conflict === 'rename') {
          const name = target[target.length - 1], dot = name.lastIndexOf('.'), base = dot > 0 ? name.slice(0, dot) : name, ext = dot > 0 ? name.slice(dot) : '';
          for (let index = 2; index < 10000; index++) {
            const candidate = [...target.slice(0, -1), `${base} (${index})${ext}`];
            if (!used.has(pathKey(candidate)) && !await browserExists(row.destination, candidate)) { chosen = candidate; collision = false; break; }
          }
        }
      }
      if (!collision) used.add(pathKey(chosen));
      items.push({ row: row.id, path, target: chosen, file, status: collision ? 'skip' : 'copy' });
    }
  }
  if (!items.length) throw new Error('没有符合当前文件类型和包含/排除规则的文件，请调整选择后重试。');
  return { items, scanned: items.length, bytes, conflicts, signature: rows.map(row => `${row.id}:${row.source?.name}:${row.destination?.name}`).join('|') };
}
async function sameBytes(a: File, b: File) {
  if (a.size !== b.size) return false;
  const first = a.stream().getReader(), second = b.stream().getReader();
  try {
    let aBuf = new Uint8Array(0), bBuf = new Uint8Array(0), ai = 0, bi = 0, aDone = false, bDone = false;
    while (true) {
      if (ai === aBuf.length && !aDone) { const next = await first.read(); aDone = next.done; aBuf = next.value || new Uint8Array(0); ai = 0; }
      if (bi === bBuf.length && !bDone) { const next = await second.read(); bDone = next.done; bBuf = next.value || new Uint8Array(0); bi = 0; }
      if (aDone || bDone) return aDone && bDone && ai === aBuf.length && bi === bBuf.length;
      const n = Math.min(aBuf.length - ai, bBuf.length - bi);
      for (let i = 0; i < n; i++) if (aBuf[ai + i] !== bBuf[bi + i]) return false;
      ai += n; bi += n;
    }
  } finally { await first.cancel().catch(() => undefined); await second.cancel().catch(() => undefined); first.releaseLock(); second.releaseLock(); }
}
async function browserCopy(source: File, target: FileSystemFileHandle, signal: AbortSignal) {
  const writer = await target.createWritable(), reader = source.stream().getReader();
  try { while (true) { if (signal.aborted) throw new DOMException('已取消', 'AbortError'); const next = await reader.read(); if (next.done) break; await writer.write(next.value); } await writer.close(); }
  catch (error) { await writer.abort().catch(() => undefined); throw error; }
  finally { reader.releaseLock(); }
}

/** Owns the three organizing tabs. App integration only needs to render this component in place of the old organizer. */
export function OrganizeWorkspace({ mode, blocked, onBusyChange }: { mode: 'desktop' | 'web'; blocked: boolean; onBusyChange: (value: boolean) => void }) {
  const [tab, setTab] = useState<'original' | 'quick' | 'combined'>('original');
  const [options, setOptions] = useState<MoveOptions>(initial);
  const [batch, setBatch] = useState(false), [keepRoot, setKeepRoot] = useState(false);
  const [sharedOutput, setSharedOutput] = useState(''), [paste, setPaste] = useState('');
  const [includeText, setIncludeText] = useState(''), [excludeText, setExcludeText] = useState('');
  const [templates, setTemplates] = useState(() => loadTemplates(mode)), [templateName, setTemplateName] = useState(''), [selectedTemplate, setSelectedTemplate] = useState('');
  const [preview, setPreview] = useState<MovePreview | BrowserPreview | null>(null), [result, setResult] = useState<MoveResult | null>(null);
  const [error, setError] = useState(''), [busy, setBusy] = useState(false), [stage, setStage] = useState('');
  const [browserRows, setBrowserRows] = useState<BrowserRow[]>([{ id: 1, source: null, destination: null }]);
  const cancel = useRef<AbortController | null>(null);
  const locked = blocked || busy, rows = options.rows;
  function invalidate() { setPreview(null); setResult(null); setError(''); }
  function update<K extends keyof MoveOptions>(key: K, value: MoveOptions[K]) { setOptions(previous => ({ ...previous, [key]: value })); invalidate(); }
  function editRow(index: number, key: keyof Mapping, value: string) { update('rows', rows.map((row, i) => i === index ? { ...row, [key]: value } : row)); }
  function running(value: boolean) { setBusy(value); onBusyChange(value); }
  async function pick(index: number, key: keyof Mapping) { try { const selected = await createBridge('desktop').pickDirectory(); if (typeof selected === 'string') editRow(index, key, selected); } catch (e) { setError(text(e)); } }
  async function pickBrowser(index: number, key: 'source' | 'destination') { try { const handle = await browserPicker(); setBrowserRows(previous => previous.map((row, i) => i === index ? { ...row, [key]: handle } : row)); invalidate(); } catch (e) { if (!isAbort(e)) setError(text(e)); } }
  function addRows(value: Mapping[]) {
    if (!value.length) return;
    const next = [...(batch ? rows : rows.filter(row => row.input.trim() || row.output.trim())), ...value];
    update('rows', next);
    setBatch(true);
    setPaste('');
  }
  function effective(): MoveOptions {
    const selected = batch ? rows : rows.slice(0, 1);
    const mapped = selected.map(row => ({ input: row.input.trim(), output: (batch ? row.output.trim() || sharedOutput.trim() : sharedOutput.trim() || row.output.trim()) }));
    if (!mapped.length || mapped.some(row => !row.input || !row.output)) throw new Error('请选择每一项的源目录和目标目录。');
    if (mapped.some(row => row.input === row.output)) throw new Error('源目录与目标目录不能相同。');
    if (options.filter === 'custom' && validPatterns(includeText).length === 0) throw new Error('自定义文件类型需要填写至少一个扩展名。');
    return { ...options, rows: mapped, keep_top: keepRoot, include: validPatterns(includeText), exclude: validPatterns(excludeText), mode: tab === 'quick' ? 'move' : options.mode };
  }
  async function previewNow() {
    if (locked) return;
    invalidate(); setStage('正在扫描并生成预览…'); running(true);
    try {
      if (mode === 'desktop') setPreview(await invoke<MovePreview>('move_preview', { options: effective() }));
      else {
        const selected = batch ? browserRows : browserRows.slice(0, 1);
        if (!selected.length || selected.some(row => !row.source || !row.destination)) throw new Error('请逐项授权源目录和目标目录。浏览器不能根据文本路径访问本机文件。');
        if (options.filter === 'custom' && validPatterns(includeText).length === 0) throw new Error('自定义文件类型需要填写至少一个扩展名。');
        setPreview(await browserPlan(selected, { ...options, keep_top: keepRoot, include: validPatterns(includeText), exclude: validPatterns(excludeText), mode: tab === 'quick' ? 'move' : options.mode }));
      }
    } catch (e) { setError(text(e)); }
    finally { setStage(''); running(false); }
  }
  async function execute() {
    if (!preview || locked) return;
    const count = mode === 'desktop' ? (preview as MovePreview).moves : (preview as BrowserPreview).items.filter(item => item.status === 'copy').length;
    const summary = mode === 'web' ? `确认复制 ${count} 个文件？浏览器无法验证跨卷/重叠路径，本功能不会删除源文件、不会清理源目录；复制后请自行核对并删除原件。` : `确认执行预览中的 ${count} 项移动？如需撤销，可使用恢复记录。`;
    if (!window.confirm(summary)) return;
    const proposed = preview;
    setPreview(null); setError(''); setResult(null); running(true);
    try {
      if (mode === 'desktop') setResult(await invoke<MoveResult>('move_execute', { token: (proposed as MovePreview).token }));
      else {
        const plan = proposed as BrowserPreview;
        const selected = batch ? browserRows : browserRows.slice(0, 1);
        if (plan.signature !== selected.map(row => `${row.id}:${row.source?.name}:${row.destination?.name}`).join('|')) throw new Error('目录授权已变化，请重新预览。');
        const controller = new AbortController(); cancel.current = controller;
        const issues: string[] = []; let copied = 0, skipped = 0;
        for (const item of plan.items) {
          if (controller.signal.aborted) break;
          if (item.status === 'skip') { skipped++; continue; }
          const row = selected.find(x => x.id === item.row);
          if (!row?.source || !row.destination) { issues.push('授权目录丢失，请重新选择。'); break; }
          const shown = `${row.source.name}/${item.path.join('/')}`;
          try {
            const sourceDir = await browserDir(row.source, item.path.slice(0, -1));
            const fresh = await (await sourceDir.getFileHandle(item.path[item.path.length - 1])).getFile();
            if (fresh.size !== item.file.size || fresh.lastModified !== item.file.lastModified) throw new Error('源文件自预览后已改变');
            if (await browserExists(row.destination, item.target)) throw new Error('目标在预览后已被占用（不会覆盖）');
            const parent = await browserDir(row.destination, item.target.slice(0, -1), true);
            const target = await parent.getFileHandle(item.target[item.target.length - 1], { create: true });
            try {
              await browserCopy(fresh, target, controller.signal);
              if (!await sameBytes(fresh, await target.getFile())) throw new Error('复制后逐字节校验失败，源文件保留');
              copied++;
            } catch (e) {
              // Only remove the newly created destination owned by this operation; never remove a source.
              try { await parent.removeEntry(item.target[item.target.length - 1]); } catch (cleanup) { issues.push(`${shown}：目标残留，请人工检查：${text(cleanup)}`); }
              throw e;
            }
            setStage(`已校验复制 ${copied}/${plan.items.length} 项`);
          } catch (e) { issues.push(`${shown}：${text(e)}`); }
        }
        if (controller.signal.aborted) issues.push('操作已取消；已复制的目标保留，所有源文件保留。');
        setResult({ moved: copied, removed: 0, skipped, errors: issues }); cancel.current = null;
      }
    } catch (e) { setError(text(e)); }
    finally { setStage(''); running(false); }
  }
  async function command(name: 'move_undo' | 'move_recover') {
    if (locked || mode !== 'desktop' || !window.confirm(name === 'move_undo' ? '确认撤销上一次移动？' : '确认尝试恢复中断的移动？')) return;
    invalidate(); running(true);
    try { setResult(await invoke<MoveResult>(name)); } catch (e) { setError(text(e)); } finally { running(false); }
  }
  async function stop() {
    if (!busy) return;
    cancel.current?.abort();
    if (mode === 'desktop') try { await invoke('move_cancel'); } catch (e) { setError(text(e)); }
  }
  function saveTemplate() {
    const name = templateName.trim(); if (!name) { setError('请输入模板名称。'); return; }
    const item: Template = { name, mode: options.mode, keep_top: keepRoot, clean_empty: options.clean_empty, conflict: options.conflict, filter: options.filter, include: includeText, exclude: excludeText, batch, ...(mode === 'desktop' ? { rows: rows.map(row => ({ ...row })), sharedOutput, tab: tab === 'quick' ? 'quick' as const : 'combined' as const } : {}) };
    const updated = [...templates.filter(x => x.name !== name), item];
    try { localStorage.setItem(templateStorageKey(mode), JSON.stringify(updated)); setTemplates(updated); setSelectedTemplate(name); setError(''); }
    catch (e) { setError(`无法保存本地模板：${text(e)}`); }
  }
  function applyTemplate() {
    const item = templates.find(x => x.name === selectedTemplate); if (!item) return;
    setOptions(old => ({ ...old, mode: item.mode, keep_top: item.keep_top, clean_empty: item.clean_empty, conflict: item.conflict, filter: item.filter, include: validPatterns(item.include), exclude: validPatterns(item.exclude), ...(mode === 'desktop' && Array.isArray(item.rows) && item.rows.length ? { rows: item.rows.filter(row => row && typeof row.input === 'string' && typeof row.output === 'string').map(row => ({ input: row.input, output: row.output })) } : {}) }));
    setIncludeText(item.include); setExcludeText(item.exclude);
    setKeepRoot(item.keep_top); setBatch(item.batch); setTemplateName(item.name);
    if (mode === 'desktop') { setSharedOutput(item.sharedOutput || ''); if (item.tab) setTab(item.tab); }
    invalidate();
  }
  function removeTemplate() {
    if (!selectedTemplate || !window.confirm(`删除本地模板「${selectedTemplate}」？`)) return;
    const updated = templates.filter(x => x.name !== selectedTemplate);
    try { localStorage.setItem(templateStorageKey(mode), JSON.stringify(updated)); setTemplates(updated); setSelectedTemplate(''); setTemplateName(''); }
    catch (e) { setError(text(e)); }
  }
  return <div className="organize-workspace"><div className="move-tabs" role="tablist" aria-label="目录整理方式">{(['original', 'quick', 'combined'] as const).map((name, index) => <button key={name} role="tab" aria-selected={tab === name} className={tab === name ? 'selected' : ''} disabled={locked} onClick={() => { setTab(name); invalidate(); }}>{['原目录整理', '快速移动', '整理后移动'][index]}</button>)}</div>
    {tab === 'original' ? (mode === 'desktop' ? <OrganizePage bridge={createBridge(mode)} blocked={blocked} onBusyChange={onBusyChange} /> : <WebOrganizePage blocked={blocked} onBusyChange={onBusyChange} />) : <section className="card utility-card move-panel"><div className="section-heading"><span className="step">{tab === 'quick' ? '02' : '03'}</span><h2>{tab === 'quick' ? '快速移动' : '整理后移动'}</h2><span className="section-caption">先预览，再确认执行</span></div>
      {mode === 'web' && <p className="warning-note" role="note">网页模式只使用您主动授权的文件夹句柄。跨卷和目录重叠不能可靠证明安全，因此这里<strong>仅复制、逐字节校验，绝不删除源文件</strong>；不覆盖目标。若要移动或自动清理，请使用桌面版。</p>}
      <div className="move-settings"><label className="move-switch"><Switch label="批量处理多个来源" checked={batch} disabled={locked} onChange={value => { setBatch(value); invalidate(); }} /><span>批量处理多个来源</span></label><label className="move-switch"><Switch label="包含来源根目录名" checked={keepRoot} disabled={locked} onChange={value => { setKeepRoot(value); invalidate(); }} /><span>包含来源根目录名（默认只处理内容；智能模式同时保留目录第一层）</span></label></div>
      {mode === 'desktop' ? <><div className="move-rows">{(batch ? rows : rows.slice(0, 1)).map((row, index) => <div className="move-row" key={index}><strong>来源 {index + 1}</strong><div className="path-input"><input aria-label={`来源目录 ${index + 1}`} value={row.input} disabled={locked} placeholder="源目录路径" onChange={e => editRow(index, 'input', e.target.value)} /><button disabled={locked} onClick={() => void pick(index, 'input')}>浏览</button></div>{batch && <div className="path-input"><input aria-label={`单独目标目录 ${index + 1}`} value={row.output} disabled={locked} placeholder="单独目标（留空使用统一目标）" onChange={e => editRow(index, 'output', e.target.value)} /><button disabled={locked} onClick={() => void pick(index, 'output')}>浏览</button></div>}{batch && <button className="button secondary small" disabled={locked} onClick={() => update('rows', rows.filter((_, i) => i !== index).length ? rows.filter((_, i) => i !== index) : initial.rows)}>移除</button>}</div>)}</div>{batch && <><button className="button secondary small" disabled={locked} onClick={() => update('rows', [...rows, { input: '', output: '' }])}>添加来源</button><label className="move-paste">粘贴来源（每行一个路径；也支持 Excel 制表符或「→」分隔来源和目标）<textarea value={paste} disabled={locked} onChange={e => setPaste(e.target.value)} rows={3} placeholder={'C:\\来源一\tD:\\目标一\nC:\\来源二 → D:\\目标二'} /></label><button className="button secondary small" disabled={locked || !paste.trim()} onClick={() => addRows(parseMappings(paste))}>导入粘贴内容</button></>}<label className="move-full">统一目标目录<div className="path-input"><input value={sharedOutput} disabled={locked} onChange={e => { setSharedOutput(e.target.value); invalidate(); }} placeholder={batch ? '可留空，逐一填写目标' : '目标目录路径'} /><button disabled={locked} onClick={async () => { try { const selected = await createBridge('desktop').pickDirectory(); if (typeof selected === 'string') { setSharedOutput(selected); invalidate(); } } catch (e) { setError(text(e)); } }}>浏览</button></div></label></> : <><div className="move-rows">{(batch ? browserRows : browserRows.slice(0, 1)).map((row, index) => <div className="move-row" key={row.id}><strong>授权组合 {index + 1}</strong><button className="button secondary small" disabled={locked} onClick={() => void pickBrowser(index, 'source')}>{row.source ? `来源：${row.source.name}（更换）` : '授权来源文件夹'}</button><button className="button secondary small" disabled={locked} onClick={() => void pickBrowser(index, 'destination')}>{row.destination ? `目标：${row.destination.name}（更换）` : '授权目标文件夹'}</button>{batch && <button className="button secondary small" disabled={locked} onClick={() => { setBrowserRows(previous => previous.filter(x => x.id !== row.id).length ? previous.filter(x => x.id !== row.id) : [{ id: Date.now(), source: null, destination: null }]); invalidate(); }}>移除</button>}</div>)}</div>{batch && <button className="button secondary small" disabled={locked} onClick={() => { setBrowserRows(old => [...old, { id: Date.now(), source: null, destination: null }]); invalidate(); }}>添加授权组合</button>}<small className="field-hint">网页无法使用粘贴的绝对路径。每一组都需要通过浏览器弹窗授权源和目标。</small></>}
      {tab === 'combined' && <label>移动前整理<select value={options.mode} disabled={locked} onChange={e => update('mode', e.target.value as MoveMode)}><option value="smart">智能整理</option><option value="flat">全部提升</option><option value="move">保留原结构</option></select></label>}

      <label>文件类型<select value={options.filter} disabled={locked} onChange={e => update('filter', e.target.value as Filter)}><option value="all">全部文件</option><option value="image">图片</option><option value="video">视频</option><option value="media">图片与视频</option><option value="archive">压缩包</option><option value="custom">自定义</option></select></label>
      <label className="move-full">包含扩展名 / 文件名（每行一项，例如 .jpg、*.zip；自定义模式至少填写一项）<textarea disabled={locked} value={includeText} onChange={e => { setIncludeText(e.target.value); invalidate(); }} rows={2} /></label><label className="move-full">排除扩展名 / 文件名（每行一项）<textarea disabled={locked} value={excludeText} onChange={e => { setExcludeText(e.target.value); invalidate(); }} rows={2} /></label>
      <label>同名文件<select value={options.conflict} disabled={locked} onChange={e => update('conflict', e.target.value as Conflict)}><option value="rename">自动重命名（默认）</option><option value="skip">跳过（不覆盖）</option></select></label><label className="move-switch"><Switch label="完成后清理空目录" checked={options.clean_empty} disabled={locked || mode === 'web'} onChange={value => update('clean_empty', value)} /><span>完成后清理空目录（默认关闭；网页复制模式不适用）</span></label>
      <div className="move-template"><h3>本地规则模板</h3><div className="move-template-controls"><select aria-label="选择模板" value={selectedTemplate} disabled={locked} onChange={e => setSelectedTemplate(e.target.value)}><option value="">选择已保存模板</option>{templates.map(item => <option key={item.name} value={item.name}>{item.name}</option>)}</select><button className="button secondary small" disabled={locked || !selectedTemplate} onClick={applyTemplate}>加载</button><button className="button secondary small" disabled={locked || !selectedTemplate} onClick={removeTemplate}>删除</button><input aria-label="模板名称" value={templateName} disabled={locked} onChange={e => setTemplateName(e.target.value)} placeholder="模板名称（同名则更新）" /><button className="button secondary small" disabled={locked} onClick={saveTemplate}>保存 / 更新</button></div><small>{mode === 'desktop' ? '桌面模板保存在本机浏览器存储中，包含完整源/目标路径、统一目标和规则；载入后执行前务必核对路径。' : '网页模板仅保存规则，不保存文件夹授权；载入后必须重新授权来源和目标。'}</small></div>
      <div className="utility-actions"><button className="button primary" disabled={locked} onClick={() => void previewNow()}>开始 · 自动生成预览</button>{busy && <button className="button secondary" onClick={() => void stop()}>取消当前操作</button>}{mode === 'desktop' && <><button className="button secondary" disabled={locked} onClick={() => void command('move_undo')}>撤销上次移动</button><button className="button secondary" disabled={locked} onClick={() => void command('move_recover')}>恢复中断操作</button></>}</div>
      {stage && <p role="status">{stage}</p>}{error && <p className="warning-note" role="alert">{error}</p>}{preview && <div className="utility-result"><h3>待确认预览</h3>{mode === 'desktop' ? <p>扫描 {(preview as MovePreview).scanned} 项 · 计划移动 {(preview as MovePreview).moves} 项 · 冲突 {(preview as MovePreview).conflicts} 项 · 空目录 {(preview as MovePreview).empty_dirs} 个 · {((preview as MovePreview).bytes / 1048576).toFixed(1)} MB</p> : <p>扫描 {(preview as BrowserPreview).scanned} 项 · 可安全复制 {(preview as BrowserPreview).items.filter(item => item.status === 'copy').length} 项 · 冲突 {(preview as BrowserPreview).conflicts} 项 · {((preview as BrowserPreview).bytes / 1048576).toFixed(1)} MB。源文件不会删除。</p>}<div className="log-lines">{mode === 'desktop' ? (preview as MovePreview).items.slice(0, 200).map((item, i) => <div key={i}>{item.from} → {item.to} · {item.status}</div>) : (preview as BrowserPreview).items.slice(0, 200).map((item, i) => <div key={i}>{item.path.join('/')} → {item.target.join('/')} · {item.status === 'copy' ? '复制后校验' : '冲突跳过'}</div>)}{(preview as MovePreview | BrowserPreview).items.length > 200 && <div>仅展示前 200 项</div>}</div><button className="button primary" disabled={locked} onClick={() => void execute()}>确认并执行预览</button></div>}{result && <div className="utility-result" role="status"><h3>处理结果</h3><p>{mode === 'web' ? '已校验复制' : '移动'} {result.moved} 项 · 清理 {result.removed} 项 · 跳过 {result.skipped} 项</p>{result.errors.length > 0 && <div className="log-lines">{result.errors.map((item, i) => <div key={i}>{item}</div>)}</div>}</div>}
    </section>}</div>;
}
