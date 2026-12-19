import { useEffect, useRef, useState, type DragEvent } from 'react';
import { listen } from '@tauri-apps/api/event';
import { type TaskConfig, type TaskSnapshot, createBridge, type Mode } from './bridge';
import { collectDrop } from './webFiles';
import { WebOutput } from './WebTools';
import { LayerPasswordEditor } from './LayerPasswordEditor';
import { Switch } from './Switch';
import { CachePathSelector, cacheSettings, validCacheSettings } from './CachePathSelector';
import { CacheManager } from './CacheManager';
import { VolumeResults, VolumeSettings } from './VolumeSettings';
import './batch.css';

type Bridge = ReturnType<typeof createBridge>;
type PasswordMode = 'global' | 'own' | 'layers' | 'none';
type RowState = 'pending' | 'running' | 'completed' | 'failed' | 'cancelled' | 'skipped';
interface Row { id: number; input: string; output: string; files: File[]; passwordMode: PasswordMode; password: string; layers: string[]; cacheMode: 'inherit' | TaskConfig['temp_mode']; cacheDir: string; state: RowState; error: string; task: TaskSnapshot | null }
const terminal = new Set(['completed', 'complete', 'succeeded', 'success', 'failed', 'cancelled', 'canceled']);
const succeeded = new Set(['completed', 'complete', 'succeeded', 'success']);
const text = (e: unknown) => e instanceof Error ? e.message : String(e);
const strip = (s: string) => s.trim().replace(/^["']|["']$/g, '').trim();
const key = (s: string) => s.replace(/\\/g, '/').replace(/\/+$/, '').toLocaleLowerCase();
function leaf(path: string) { return path.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || '目录'; }
function join(root: string, child: string) { return `${root.replace(/[\\/]+$/, '')}${root.includes('\\') ? '\\' : '/'}${child}`; }
function safeLeaf(value: string) { return value.replace(/[\\/:*?"<>|\x00-\x1f]/g, '_').replace(/[. ]+$/, '').slice(0, 120) || '目录'; }
function webGroup(files: File[]): { input: string; files: File[] }[] {
  const groups = new Map<string, File[]>();
  for (const file of files) {
    const path = file.webkitRelativePath || file.name;
    const root = path.includes('/') ? path.split('/')[0] : file.name;
    if (!groups.has(root)) groups.set(root, []);
    groups.get(root)!.push(file);
  }
  return [...groups].map(([input, members]) => ({ input, files: members }));
}
function redact(value: string, secrets: string[]) { return secrets.reduce((str, secret) => secret ? str.split(secret).join('***') : str, value); }
function volumeError(code?: string) { return !!code && (code.startsWith('VOLUME_') || code.startsWith('PART_') || code === 'SPLIT_MANIFEST_INVALID'); }
export function BatchWorkspace({ enabled, mode, bridge, config, globalLayers, layerFallback, onLayerFallbackChange, onGlobalPasswordChange, onGlobalLayersChange, onConfigChange, blocked, onActiveChange }: { enabled: boolean; mode: Mode; bridge: Bridge; config: TaskConfig; globalLayers: string[]; layerFallback: 'global' | 'none'; onLayerFallbackChange: (value: 'global' | 'none') => void; onGlobalPasswordChange: (password: string) => void; onGlobalLayersChange: (passwords: string[]) => void; onConfigChange: (config: TaskConfig | ((previous: TaskConfig) => TaskConfig)) => void; blocked: boolean; onActiveChange: (busy: boolean) => void }) {
  const [rows, setRows] = useState<Row[]>([]);
  useEffect(() => {
    if (mode !== 'desktop') return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen('desktop-cancel-queue', () => { stop.current = 'all'; skip.current = false; }).then(fn => { if (disposed) fn(); else unlisten = fn; });
    return () => { disposed = true; unlisten?.(); };
  }, [mode]);
  const rowsRef = useRef(rows); rowsRef.current = rows;
  const nextId = useRef(0);
  const running = useRef(false);
  const stop = useRef<'none' | 'after' | 'all'>('none');
  const skip = useRef(false);
  const currentId = useRef<string | null>(null);
  const cancelRequested = useRef(false);
  const shouldStop = () => stop.current !== 'none';
  const stopAll = () => stop.current === 'all';
  const [busy, setBusy] = useState(false);
  const locked = blocked || busy;
  const [mapping, setMapping] = useState<'inplace' | 'common' | 'individual'>('inplace');
  const [commonOutput, setCommonOutput] = useState('');
  const [separateSources, setSeparateSources] = useState(true);
  const [paste, setPaste] = useState('');
  const [error, setError] = useState('');
  const [dragging, setDragging] = useState(false);
  const [showReport, setShowReport] = useState(false);
  const [cacheMapping, setCacheMapping] = useState<'automatic' | 'common' | 'individual'>('automatic');
  const [cachePanelKey, setCachePanelKey] = useState(0);
  const [showCacheManager, setShowCacheManager] = useState(false);
  const [cacheResidual, setCacheResidual] = useState(0);
  useEffect(() => { if (mode !== 'desktop' || !enabled) return; let alive = true; void bridge.cacheList().then(entries => { if (alive) setCacheResidual(entries.filter(item => item.status === 'pending' || item.status === 'legacy').length); }).catch(() => {}); return () => { alive = false; }; }, [bridge, mode, enabled, cachePanelKey]);
  const [spacePaused, setSpacePaused] = useState(false);
  const [crossQueueVolumes, setCrossQueueVolumes] = useState(false);
  const [volumeOverrides, setVolumeOverrides] = useState<Record<number, Partial<TaskConfig>>>({});
  const fileInput = useRef<HTMLInputElement>(null);
  const folderInput = useRef<HTMLInputElement>(null);
  useEffect(() => { folderInput.current?.setAttribute('webkitdirectory', ''); }, []);
  useEffect(() => {
    if (mode !== 'desktop' || !enabled) return;
    let disposed = false;
    const unlisten = listen<{ paths?: string[]; path?: string }>('tauri://drag-drop', event => {
      if (disposed || locked) return;
      const paths = event.payload.paths || (event.payload.path ? [event.payload.path] : []);
      addDesktop(paths);
    });
    return () => { disposed = true; void unlisten.then(off => off()); };
  }, [mode, locked, enabled]);
  useEffect(() => { onActiveChange(busy); return () => onActiveChange(false); }, [busy, onActiveChange]);
  function change(id: number, patch: Partial<Row>) { setRows(old => old.map(row => row.id === id ? { ...row, ...patch } : row)); }
  function addDesktop(paths: string[]) {
    setRows(old => {
      const used = new Set(old.map(row => key(row.input)));
      const additions: Row[] = [];
      for (const item of paths) {
        const input = strip(item);
        if (!input || used.has(key(input))) continue;
        used.add(key(input)); additions.push({ id: ++nextId.current, input, output: '', files: [], passwordMode: 'global', password: '', layers: [], cacheMode: 'inherit', cacheDir: '', state: 'pending', error: '', task: null });
      }
      return [...old, ...additions];
    }); setError('');
  }
  function addWeb(incoming: File[]) {
    setRows(old => {
      const known = new Set(old.flatMap(row => row.files.map(file => `${file.webkitRelativePath || file.name}:${file.size}:${file.lastModified}`)));
      const fresh = incoming.filter(file => { const id = `${file.webkitRelativePath || file.name}:${file.size}:${file.lastModified}`; if (known.has(id)) return false; known.add(id); return true; });
      const grouped = webGroup(fresh);
      return [...old, ...grouped.map(group => ({ id: ++nextId.current, input: group.input, output: '', files: group.files, passwordMode: 'global' as const, password: '', layers: [] as string[], cacheMode: 'inherit' as const, cacheDir: '', state: 'pending' as const, error: '', task: null }))];
    }); setError('');
  }
  async function pick() { try { addDesktop(await bridge.pickDirectories()); } catch (e) { setError(text(e)); } }
  async function pickOutput(id?: number) { try { const dir = await bridge.pickDirectory(); if (typeof dir === 'string') id === undefined ? setCommonOutput(dir) : change(id, { output: dir }); } catch (e) { setError(text(e)); } }
  function output(row: Row, index: number): string {
    if (mapping === 'inplace') return row.input;
    if (mapping === 'individual') return row.output.trim();
    if (!separateSources) return commonOutput.trim();
    // Distinct children prevent different sources with identical filenames from colliding.
    const sameName = rows.filter(item => key(leaf(item.input)) === key(leaf(row.input)));
    const child = `${safeLeaf(leaf(row.input))}${sameName.length > 1 ? `-${index + 1}` : ''}`;
    return join(commonOutput.trim(), child);
  }
  function secrets(row: Row) { return [config.password, row.password, ...globalLayers, ...row.layers]; }
  function taskConfig(row: Row, target: string): TaskConfig {
    const layers = row.passwordMode === 'layers' ? row.layers : row.passwordMode === 'global' ? globalLayers : [];
    const password = row.passwordMode === 'none' ? '' : row.passwordMode === 'global' ? layerFallback === 'none' ? '' : config.password : row.password;
    const cacheMode = cacheMapping === 'automatic' ? 'auto' : cacheMapping === 'common' ? config.temp_mode : row.cacheMode === 'inherit' ? config.temp_mode : row.cacheMode;
    const others = crossQueueVolumes && mode === 'desktop' ? rowsRef.current.filter(item => item.id !== row.id && item.input).map(item => item.input) : [];
    return { ...config, ...volumeOverrides[row.id], input_dir: mode === 'desktop' ? row.input : '', output_dir: mode === 'desktop' ? target : '', temp_mode: mode === 'desktop' ? cacheMode : 'auto', temp_dir: mode === 'desktop' && cacheMapping === 'individual' && row.cacheMode !== 'inherit' ? row.cacheDir : config.temp_dir, password, layer_passwords: layers, ...(mode === 'desktop' ? { volume_queue_dirs: others } : {}) };
  }
  async function run() {
    if (locked || running.current || !rows.length) return;
    if (![config.max_depth, config.max_files, config.max_bytes].every(value => Number.isFinite(value) && value > 0) || !Number.isFinite(config.nested_min_bytes) || config.nested_min_bytes < 0) { setError('请填写有效的解压资源限制。'); return; }
    if (mode === 'desktop' && (!Number.isFinite(config.reserve_system_gib) || config.reserve_system_gib < 0 || !Number.isFinite(config.reserve_other_gib) || config.reserve_other_gib < 0)) { setError('缓存预留空间必须是非负数。'); return; }
    setSpacePaused(false);
    const list = rowsRef.current.filter(row => row.state === 'pending');
    if (!list.length) { setError('没有待处理目录；可将失败项加入重试队列。'); return; }
    if (mode === 'desktop' && !separateSources && mapping === 'common' && rowsRef.current.length > 1 && !window.confirm('不同来源会写入同一个输出根目录，同名文件可能发生覆盖或跳过。确定继续？')) return;
    if (mode === 'desktop' && crossQueueVolumes && !window.confirm('跨队列搜索会让每项任务读取其他明确加入队列的目录；分卷组以首卷所在任务的输出与密码为准。确认继续？')) return;
    if (mode === 'desktop' && config.delete_source && list.some(row => volumeOverrides[row.id]?.volume_delete_confirmed || config.volume_delete_confirmed) && !window.confirm('确认删除跨目录分卷源文件？此操作不可撤销，且仅本轮确认有效。')) return;
    if (mode === 'desktop') {
      const pairs = rowsRef.current.map((row, index) => ({ input: row.input.trim(), output: output(row, index) }));
      if (pairs.some(pair => !pair.input || !pair.output)) { setError('输入或输出目录不能为空。'); return; }
      if (mapping === 'common' && !commonOutput.trim()) { setError('请选择统一输出根目录。'); return; }
      setBusy(true);
      try {
        const issues = await bridge.validateBatchPaths(pairs);
        if (!Array.isArray(issues) || issues.length !== pairs.length || issues.some(item => typeof item !== 'string')) throw new Error('目录校验返回结果无效。');
        setRows(old => old.map((row, index) => ({ ...row, error: issues[index] || '' })));
        if (issues.some(Boolean)) { setError('请修正列表中标记的目录后重试。'); return; }
      } catch (e) { setError(`批量路径校验失败：${text(e)}`); return; }
      finally { setBusy(false); }
    }
    running.current = true; stop.current = 'none'; skip.current = false; setBusy(true); setError(''); setShowReport(true);
    try {
      if (mode === 'desktop') await bridge.desktopQueueState(true);
      for (const original of list) {
        if (mode === 'desktop' && await bridge.desktopQueueCancelRequested()) stop.current = 'all';
        if (shouldStop()) break;
        const row = rowsRef.current.find(item => item.id === original.id);
        if (!row || row.state !== 'pending') continue;
        change(row.id, { state: 'running', error: '', task: null });
        try {
          const target = mode === 'desktop' ? output(row, rowsRef.current.findIndex(item => item.id === row.id)) : '';
          const settings = taskConfig(row, target);
          if (mode === 'desktop') {
            if (!validCacheSettings(settings)) throw new Error('自定义缓存目录不能为空，请修改该项设置后重试。');
            let plan;
            try { plan = await bridge.cachePlan(cacheSettings(settings)); }
            catch (e) { change(row.id, { state: 'failed', error: `缓存容量预检失败：${redact(text(e), secrets(row))}` }); setSpacePaused(true); setError('无法验证缓存或输出容量，队列已暂停；确认位置与权限后重试。'); break; }
            if (!plan.ok) { change(row.id, { state: 'failed', error: plan.warning || '缓存或输出空间不足，请修改该项位置并重试。' }); setSpacePaused(true); setError('队列已因缓存或输出空间不足而暂停；更换位置后点击开始队列继续。'); break; }
          }
          const next = await bridge.start(settings, row.files); setCachePanelKey(value => value + 1);
          currentId.current = next.id;
          cancelRequested.current = false;
          change(row.id, { task: next });
          let snapshot = next;
          while (!terminal.has(snapshot.status)) {
            if (mode === 'desktop' && await bridge.desktopQueueCancelRequested()) stop.current = 'all';
            if ((stopAll() || skip.current) && !cancelRequested.current) { cancelRequested.current = true; await bridge.cancel(next.id); }
            await new Promise(resolve => setTimeout(resolve, 800));
            snapshot = await bridge.status(next.id);
            change(row.id, { task: snapshot });
          }
          const code = snapshot.report?.error_code;
          const diskFull = code === 'CACHE_DISK_FULL' || code === 'OUTPUT_DISK_FULL' || code === 'DISK_FULL' || /(?:缓存|输出|磁盘|disk|space).*(?:不足|full|insufficient)/i.test(snapshot.error || snapshot.report?.message || '');
          setCachePanelKey(value => value + 1);
          change(row.id, { task: snapshot, state: skip.current ? 'skipped' : snapshot.status === 'cancelled' || snapshot.status === 'canceled' ? 'cancelled' : succeeded.has(snapshot.status) && snapshot.report?.outcome !== 'partial' ? 'completed' : 'failed', error: redact(snapshot.error || snapshot.report?.message || '', secrets(row)) });
          if (snapshot.status === 'failed' && diskFull) { setSpacePaused(true); setError('磁盘空间不足，后续队列已暂停。更换缓存或输出位置、重试失败项后可继续。'); break; }
        } catch (e) { const message = text(e); change(row.id, { state: 'failed', error: redact(message, secrets(row)) }); if (/CACHE_DISK_FULL|OUTPUT_DISK_FULL|DISK_FULL|(?:缓存|输出|磁盘|disk|space).*(?:不足|full|insufficient)/i.test(message)) { setSpacePaused(true); setError('磁盘空间不足，后续队列已暂停；更换位置后可继续。'); break; } }
        finally { currentId.current = null; skip.current = false; }
      }
      if (stopAll()) setRows(old => old.map(row => row.state === 'pending' ? { ...row, state: 'cancelled', error: '已取消队列中尚未启动的任务' } : row));
    } finally { running.current = false; setBusy(false); if (mode === 'desktop') await bridge.desktopQueueState(false).catch(e => setError(`队列退出状态更新失败：${text(e)}`)); setVolumeOverrides(old => Object.fromEntries(Object.entries(old).map(([id, value]) => [id, { ...value, volume_delete_confirmed: false }]))); onConfigChange(old => ({ ...old, volume_delete_confirmed: false })); }
  }
  async function cancelCurrent(alsoStop = false, skipItem = false) {
    if (alsoStop) stop.current = 'all';
    else skip.current = skipItem;
    if (currentId.current && !cancelRequested.current) try { cancelRequested.current = true; await bridge.cancel(currentId.current); } catch (e) { cancelRequested.current = false; setError(`取消当前任务失败：${text(e)}`); }
  }
  function report() { return rowsRef.current.map((row, index) => `${index + 1}. ${row.input} → ${mode === 'desktop' ? output(row, index) : '网页授权下载'} | ${row.state}${row.error ? ` | ${redact(row.error, secrets(row))}` : ''}${row.task ? ` | 任务 ${row.task.id}` : ''}`).join('\n'); }
  async function copy() { try { await navigator.clipboard.writeText(report()); } catch (e) { setError(`复制报告失败：${text(e)}`); } }
  async function drop(event: DragEvent) { event.preventDefault(); setDragging(false); if (locked || mode !== 'web') return; try { addWeb(await collectDrop(event.dataTransfer)); } catch (e) { setError(text(e)); } }
  return <section className="card batch-card"><div className="section-heading"><span className="step">01</span><h2>多目录串行队列</h2><span className="section-caption">逐项处理，不并发</span></div>
    <p className="field-hint">每项可独立设定密码；空间不足时暂停后续任务，其他单项失败不阻塞队列。队列仅保留在当前页面会话，不保存密码或上传历史。</p>
    {mode === 'desktop' ? <><div className="batch-actions"><button className="button secondary small" disabled={locked} onClick={() => void pick()}>多选文件夹</button><button className="button secondary small" disabled={locked} onClick={() => void bridge.pickDirectory().then(path => { if (typeof path === 'string') addDesktop([path]); }).catch(e => setError(text(e)))}>添加文件夹</button></div><label className="field-label">粘贴目录（每行一项，支持引号）</label><textarea value={paste} disabled={locked} onChange={e => setPaste(e.target.value)} rows={3} placeholder={'"D:\\资料一"\n"D:\\资料二"'} /><button className="button secondary small" disabled={locked || !paste.trim()} onClick={() => { addDesktop(paste.split(/\r?\n/)); setPaste(''); }}>添加粘贴目录</button>
      <fieldset className="batch-mapping" disabled={locked}><legend>输出映射</legend><label><input type="radio" checked={mapping === 'inplace'} onChange={() => setMapping('inplace')} />原地解压（默认）</label><label><input type="radio" checked={mapping === 'common'} onChange={() => setMapping('common')} />统一输出（各来源独立子目录）</label><label><input type="radio" checked={mapping === 'individual'} onChange={() => setMapping('individual')} />逐项指定输出</label></fieldset>
      {mapping === 'common' && <><div className="path-input"><input aria-label="统一输出根目录" value={commonOutput} disabled={locked} onChange={e => setCommonOutput(e.target.value)} placeholder="统一输出根目录" /><button disabled={locked} onClick={() => void pickOutput()}>浏览</button></div><label className="batch-inline-switch"><Switch checked={separateSources} disabled={locked} onChange={setSeparateSources} label="按来源分目录" />按来源分目录（关闭时不同来源文件可能同名冲突）</label></>}
      <label className="batch-inline-switch"><Switch checked={crossQueueVolumes} disabled={locked} onChange={setCrossQueueVolumes} label="跨队列补充分卷" />跨队列补充分卷（默认关闭；其他任务目录只作授权搜索）</label><p className="field-hint">开启后将其他已加入队列的输入目录传给每项任务。首卷所在任务的输出目录和密码生效。</p><fieldset className="batch-mapping" disabled={locked}><legend>队列缓存位置</legend><label><input type="radio" checked={cacheMapping === 'automatic'} onChange={() => setCacheMapping('automatic')} />每项自动选择（默认）</label><label><input type="radio" checked={cacheMapping === 'common'} onChange={() => setCacheMapping('common')} />统一缓存设置</label><label><input type="radio" checked={cacheMapping === 'individual'} onChange={() => setCacheMapping('individual')} />逐项指定缓存</label></fieldset>
      {cacheMapping !== 'automatic' && <CachePathSelector bridge={bridge} config={config} disabled={locked} onChange={patch => onConfigChange(old => ({ ...old, ...patch }))} />}<button className="button secondary small" aria-expanded={showCacheManager} onClick={() => setShowCacheManager(value => !value)}>{showCacheManager ? '收起缓存管理' : `查看与清理历史缓存${cacheResidual ? `（${cacheResidual} 项残留）` : ''}`}</button>{showCacheManager && enabled && <CacheManager key={cachePanelKey} bridge={bridge} active={busy} />}</> : <><input className="visually-hidden" ref={fileInput} type="file" multiple onChange={e => { addWeb(Array.from(e.currentTarget.files || [])); e.currentTarget.value = ''; }} /><input className="visually-hidden" ref={folderInput} type="file" multiple onChange={e => { addWeb(Array.from(e.currentTarget.files || [])); e.currentTarget.value = ''; }} /><div className={`batch-drop ${dragging ? 'dragging' : ''}`} onDragOver={e => { e.preventDefault(); if (!locked) setDragging(true); }} onDragLeave={() => setDragging(false)} onDrop={e => void drop(e)}><p>拖入文件夹，或按浏览器授权选择；网页不会读取客户端绝对路径。</p><button className="button secondary small" disabled={locked} onClick={() => fileInput.current?.click()}>添加文件</button><button className="button secondary small" disabled={locked} onClick={() => folderInput.current?.click()}>添加文件夹</button></div></>}
    <details className="batch-options"><summary>全局解压选项（应用于每项任务）</summary><VolumeSettings mode={mode} bridge={bridge} config={config} disabled={locked} onChange={patch => onConfigChange(old => ({ ...old, ...patch }))} onError={setError} /><fieldset className="batch-mapping" disabled={locked}><legend>输出结构</legend>{([['archive_name', '按压缩包名分目录'], ['leaf_directory', '按末级目录分组'], ['direct', '直接输出文件']] as const).map(([value, label]) => <label key={value}><input type="radio" checked={(config.output_mode || (config.direct_output ? 'direct' : 'archive_name')) === value} onChange={() => onConfigChange(old => ({ ...old, output_mode: value, direct_output: value === 'direct', compact_dirs: old.compact_dirs }))} />{label}</label>)}</fieldset><label>统一备用密码<input type="password" autoComplete="off" value={config.password} disabled={locked} onChange={e => onGlobalPasswordChange(e.target.value)} /></label><LayerPasswordEditor value={globalLayers} onChange={onGlobalLayersChange} disabled={locked} mode={mode} /><label>未指定层密码<select value={layerFallback} disabled={locked} onChange={e => onLayerFallbackChange(e.target.value as 'global' | 'none')}><option value="global">使用统一备用密码</option><option value="none">不使用密码</option></select></label><label>媒体类型<select value={config.media} disabled={locked} onChange={e => onConfigChange(old => ({ ...old, media: e.target.value as TaskConfig['media'] }))}><option value="all">图片与视频</option><option value="image">仅图片</option><option value="video">仅视频</option></select></label>{([['media_only', '仅提取图片与视频'], ['compact_dirs', '精简中间目录'], ['create_result_folder', '创建解压结果目录'], ['direct_output', '直接输出文件'], ['overwrite', '覆盖同名文件'], ['delete_source', '成功后删除源压缩包']] as const).map(([key, label]) => <label className="batch-inline-switch" key={key}><Switch checked={config[key]} disabled={locked} onChange={value => { if (key === 'delete_source' && value && !window.confirm('确定成功后删除源压缩包？删除不可撤销，请确认已有备份。')) return; onConfigChange(old => ({ ...old, [key]: value, ...(key === 'delete_source' && !value ? { volume_delete_confirmed: false } : {}) })); }} label={label} />{label}</label>)}<div className="batch-limits"><label>最大嵌套层数<input type="number" min="1" disabled={locked} value={config.max_depth} onChange={e => onConfigChange(old => ({ ...old, max_depth: Number(e.target.value) }))} /></label><label>最多文件数<input type="number" min="1" disabled={locked} value={config.max_files} onChange={e => onConfigChange(old => ({ ...old, max_files: Number(e.target.value) }))} /></label><label>展开上限（GB）<input type="number" min="0.1" step="0.1" disabled={locked} value={config.max_bytes / 1024 ** 3} onChange={e => onConfigChange(old => ({ ...old, max_bytes: Math.round(Number(e.target.value) * 1024 ** 3) }))} /></label></div></details>
    <div className="batch-list-heading">队列 {rows.length} 项 <button disabled={locked} onClick={() => setRows([])}>清空</button></div>
    {rows.map((row, index) => <div className="batch-row" key={row.id}><div className="batch-row-head"><strong>{index + 1}. {row.input}</strong><span>{({ pending: '待处理', running: '正在解压', completed: '已完成', failed: '失败', cancelled: '已取消', skipped: '已跳过' } as Record<RowState, string>)[row.state]}</span></div>
      {mode === 'desktop' && <div className="batch-row-output">输出：{mapping === 'individual' ? <div className="path-input"><input aria-label={`${row.input} 输出目录`} disabled={locked} value={row.output} onChange={e => change(row.id, { output: e.target.value })} /><button disabled={locked} onClick={() => void pickOutput(row.id)}>浏览</button></div> : output(row, index)}</div>}
      {mode === 'web' && <small>已授权 {row.files.length} 个文件</small>}
       {mode === 'desktop' && cacheMapping === 'individual' && <><label>缓存策略<select disabled={locked} value={row.cacheMode} onChange={e => change(row.id, { cacheMode: e.target.value as Row['cacheMode'] })}><option value="inherit">继承统一设置</option><option value="auto">自动选择</option><option value="output">输出同盘</option><option value="input">输入同盘</option><option value="app">软件目录</option><option value="system">系统临时目录</option><option value="custom">自定义目录</option></select></label>{row.cacheMode === 'custom' && <div className="path-input"><input disabled={locked} aria-label={`${row.input} 缓存目录`} value={row.cacheDir} onChange={e => change(row.id, { cacheDir: e.target.value })} placeholder="输入或粘贴缓存目录" /><button disabled={locked} onClick={() => void bridge.pickDirectory().then(path => { if (typeof path === 'string') change(row.id, { cacheDir: path }); }).catch(e => setError(text(e)))}>浏览</button></div>}</>}
      <label>密码方式 <select disabled={locked} value={row.passwordMode} onChange={e => change(row.id, { passwordMode: e.target.value as PasswordMode })}><option value="global">继承全局</option><option value="own">独立密码</option><option value="layers">独立分层密码</option><option value="none">无密码</option></select></label>
      {(row.passwordMode === 'own' || row.passwordMode === 'layers') && <input type="password" autoComplete="off" aria-label={`${row.input} 备用密码`} disabled={locked} value={row.password} onChange={e => change(row.id, { password: e.target.value })} placeholder="该目录的密码（选填）" />}
      {row.passwordMode === 'layers' && <LayerPasswordEditor value={row.layers} onChange={layers => change(row.id, { layers })} disabled={locked} mode={mode} />}
      {mode === 'desktop' && row.state === 'failed' && (volumeError(row.task?.report?.error_code) || volumeError(row.task?.error_code as string | undefined) || row.task?.report?.issues?.some(issue => volumeError(issue.code)) || row.task?.report?.volume_groups?.some(group => volumeError(group.code))) && <details className="batch-volume-fix"><summary>补选分卷并重试</summary><VolumeSettings mode={mode} bridge={bridge} config={{ ...config, ...volumeOverrides[row.id] }} disabled={locked} onChange={patch => setVolumeOverrides(old => ({ ...old, [row.id]: { ...old[row.id], ...patch } }))} onError={setError} /></details>}{row.error && <p role="alert" className="warning-note">{row.error}</p>}<VolumeResults config={config} report={row.task?.report} secrets={secrets(row)} />
      {row.task?.cache_path && <p className="field-hint">缓存位置：{row.task.cache_path}</p>}{row.task?.cleanup && <p className="field-hint">缓存清理：已释放 {Math.round(row.task.cleanup.released_bytes / 1024 ** 2)} MiB，待清理 {Math.round(row.task.cleanup.pending_bytes / 1024 ** 2)} MiB{row.task.cleanup.errors.length ? `；${row.task.cleanup.errors.join('；')}` : ''}</p>}
       {row.task && <p className="field-hint">任务 {row.task.id} · {redact(row.task.message || row.task.status, secrets(row))}{typeof row.task.progress === 'number' ? ` · ${Math.round(row.task.progress <= 1 ? row.task.progress * 100 : row.task.progress)}%` : ''}</p>}
      {mode === 'web' && row.task && terminal.has(row.task.status) && succeeded.has(row.task.status) && <><a className="button secondary small" href={bridge.resultUrl(row.task.id)} download>下载本项结果</a><WebOutput task={row.task} overwrite={config.overwrite} /></>}
      <div className="batch-row-actions"><button disabled={locked || index === 0} onClick={() => setRows(old => { const copy = [...old]; [copy[index - 1], copy[index]] = [copy[index], copy[index - 1]]; return copy; })}>上移</button><button disabled={locked || index === rows.length - 1} onClick={() => setRows(old => { const copy = [...old]; [copy[index + 1], copy[index]] = [copy[index], copy[index + 1]]; return copy; })}>下移</button><button disabled={locked} onClick={() => setRows(old => old.filter(item => item.id !== row.id))}>删除</button>{row.state === 'pending' && <button disabled={locked} onClick={() => change(row.id, { state: 'skipped', error: '已手动跳过' })}>跳过</button>}{row.state === 'failed' && <button disabled={locked} onClick={() => change(row.id, { state: 'pending', error: '', task: null })}>加入重试</button>}</div>
    </div>)}
    <div className="batch-actions"><button className="button primary" disabled={locked || !rows.some(row => row.state === 'pending')} onClick={() => void run()}>开始队列</button>{busy && <><button className="button secondary small" disabled={!currentId.current} onClick={() => void cancelCurrent()}>取消当前并继续</button><button className="button secondary small" disabled={!currentId.current} onClick={() => void cancelCurrent(false, true)}>跳过当前</button><button className="button secondary small" onClick={() => { stop.current = 'after'; }}>停止后续</button><button className="button secondary small" onClick={() => void cancelCurrent(true)}>全部取消</button></>}{showReport && <button className="button secondary small" onClick={() => void copy()}>复制报告</button>}</div>
    {spacePaused && <p className="warning-note" role="status">空间不足已暂停后续任务；调整缓存或输出位置，重新加入失败项后点击开始队列。</p>}{error && <p className="warning-note" role="alert">{error}</p>}
  </section>;
}
