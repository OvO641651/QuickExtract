import { useEffect, useMemo, useRef, useState, type DragEvent } from 'react';
import { Archive, ArrowDownToLine, ArrowRight, Check, CheckCircle2, ChevronDown, CircleHelp, Clock3, FileArchive, FileText, Folder, FolderOpen, HardDrive, Layers3, LoaderCircle, LockKeyhole, Play, Plus, Settings2, ShieldCheck, Square, Upload, X, XCircle, Zap } from 'lucide-react';
import { createBridge, type Mode, type TaskConfig, type TaskSnapshot, type VaultList } from './bridge';
import { OrganizePage } from './OrganizePage';
import { VaultPage } from './VaultPage';
import uiPackage from '../package.json';

const terminal = new Set(['completed', 'complete', 'succeeded', 'success', 'failed', 'cancelled', 'canceled']);
const statusLabels: Record<string, string> = { queued: '等待处理', cancelling: '正在取消', running: '正在解压', scanning: '正在扫描', extracting: '正在解压', completed: '解压完成', complete: '解压完成', succeeded: '解压完成', success: '解压完成', failed: '处理失败', cancelled: '已取消', canceled: '已取消' };
const initialConfig: TaskConfig = { input_dir: '', output_dir: '', password: '', overwrite: false, delete_source: false, media_only: true, engine: 'auto', media: 'all', max_depth: 20, max_files: 100000, max_bytes: 20 * 1024 ** 3, nested_min_bytes: 0, compact_dirs: false };
function size(bytes: number) { return bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1)} GB` : bytes >= 1024 ** 2 ? `${(bytes / 1024 ** 2).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`; }
function errorText(error: unknown) { return error instanceof Error ? error.message : String(error); }
function historySnapshot(task: TaskSnapshot): TaskSnapshot {
  return { id: task.id, status: task.status, outcome: task.outcome, report: { outcome: task.report?.outcome, files_written: metric(task, 'files_written') } };
}
function metric(task: TaskSnapshot | null, ...keys: string[]) {
  for (const source of [task?.report, task]) for (const key of keys) if (typeof source?.[key] === 'number') return source[key] as number;
  if (keys.includes('files_written') && Array.isArray(task?.report?.outputs)) return task.report.outputs.length;
  if (keys.includes('failures') && (task?.status === 'failed' || task?.report?.error)) return 1;
  return 0;
}
export function App({ mode }: { mode: Mode }) {
  const bridge = useMemo(() => createBridge(mode), [mode]);
  const [config, setConfig] = useState(initialConfig);
  const [files, setFiles] = useState<File[]>([]);
  const [task, setTask] = useState<TaskSnapshot | null>(null);
  const [history, setHistory] = useState<TaskSnapshot[]>([]);
  const [page, setPage] = useState<'task' | 'history' | 'help' | 'organize' | 'vault'>('task');
  const [vault, setVault] = useState<VaultList | null>(null);
  const [selectedPassword, setSelectedPassword] = useState<string | null>(null);
  const [vaultError, setVaultError] = useState('');
  const [askSave, setAskSave] = useState(false);
  const rememberedTask = useRef<string | null>(null);
  const submittedPassword = useRef<{ password: string; selectedId: string | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const [organizing, setOrganizing] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState('');
  const [pollError, setPollError] = useState('');
  const [dragging, setDragging] = useState(false);
  const [showPassword, setShowPassword] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const folderRef = useRef<HTMLInputElement>(null);
  const active = !!task && !terminal.has(task.status);
  const locked = active || busy || organizing;
  const complete = !!task && ['completed', 'complete', 'succeeded', 'success'].includes(task.status);
  const outcome = typeof task?.report?.outcome === 'string' ? task.report.outcome : task?.outcome;
  const outputs = metric(task, 'files_written', 'extracted_files', 'files');
  const hasOutput = outputs > 0;
  const partial = outcome === 'partial' && !!task && terminal.has(task.status);
  const resultText = task && terminal.has(task.status) ? (partial ? '部分完成' : outcome === 'no_archives' ? '未发现压缩包' : outcome === 'filtered' ? '没有符合条件的文件' : outcome === 'skipped' ? '文件均已跳过' : task.status === 'failed' ? '处理失败' : statusLabels[task.status] || task.status) : task ? statusLabels[task.status] || task.status : '等待开始';
  const successOutput = complete && !partial && !['no_archives', 'filtered', 'skipped'].includes(outcome || '') && hasOutput;
  const downloadReady = (successOutput || partial) && hasOutput;
  const totalSize = files.reduce((sum, file) => sum + file.size, 0);
  useEffect(() => { folderRef.current?.setAttribute('webkitdirectory', ''); }, [page]);
  useEffect(() => {
    if (mode !== 'desktop') return;
    let cancelled = false;
    void bridge.vaultList().then(async list => {
      if (cancelled) return;
      setVault(list);
      if (list.auto_fill && list.last_id) {
        try { const password = await bridge.vaultRead(list.last_id); if (!cancelled) { setConfig(old => ({ ...old, password })); setSelectedPassword(list.last_id); } }
        catch (e) { if (!cancelled) setVaultError(errorText(e)); }
      }
    }).catch(e => { if (!cancelled) setVaultError(errorText(e)); });
    return () => { cancelled = true; };
  }, [bridge, mode]);
  useEffect(() => {
    if (mode !== 'desktop' || !task || !terminal.has(task.status) || rememberedTask.current === task.id) return;
    rememberedTask.current = task.id;
    const submitted = submittedPassword.current;
    if (!['completed', 'complete', 'succeeded', 'success'].includes(task.status) || task.report?.outcome === 'partial' || task.outcome === 'partial' || task.report?.password_verified !== true || metric(task, 'files_written') <= 0 || !submitted?.password) return;
    if (submitted.selectedId) void bridge.vaultUsed(submitted.selectedId).then(() => bridge.vaultList()).then(setVault).catch(e => setVaultError(errorText(e)));
    else if (vault?.ask_save) setAskSave(true);
  }, [bridge, mode, task, vault?.ask_save]);
  useEffect(() => {
    if (!task || terminal.has(task.status)) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await bridge.status(task.id);
        if (stopped) return;
        setTask(next); setPollError('');
        if (terminal.has(next.status)) { setHistory(old => [historySnapshot(next), ...old.filter(item => item.id !== next.id)].slice(0, 30)); setCancelling(false); return; }
      } catch (e) { if (!stopped) setPollError(`暂时无法读取进度：${errorText(e)}。正在自动重试。`); }
      if (!stopped) timer = setTimeout(poll, 800);
    };
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  }, [bridge, task?.id, active]);
  useEffect(() => {
    if (!locked) return;
    const timer = setInterval(() => setElapsed(time => time + 1), 1000);
    return () => clearInterval(timer);
  }, [locked]);
  function navigate(next: typeof page) { if (!organizing) setPage(next); }
  function update<K extends keyof TaskConfig>(key: K, value: TaskConfig[K]) { if (key === 'password') setSelectedPassword(null); setConfig(old => ({ ...old, [key]: value })); }
  async function selectPassword(id: string) {
    try { update('password', await bridge.vaultRead(id)); setSelectedPassword(id); setVaultError(''); }
    catch (e) { setVaultError(errorText(e)); }
  }
  async function savePassword() {
    const label = window.prompt('请输入密码备注', '解压密码');
    const password = askSave ? submittedPassword.current?.password : config.password;
    if (label === null || !label.trim() || !password) return;
    try { const id = await bridge.vaultSave({ label: label.trim(), password }); setSelectedPassword(id); setVault(await bridge.vaultList()); setVaultError(''); setAskSave(false); }
    catch (e) { setVaultError(errorText(e)); }
  }
  function addFiles(incoming: FileList | File[]) {
    if (locked) return;
    setFiles(old => [...new Map([...old, ...Array.from(incoming)].map(file => [`${file.webkitRelativePath || file.name}:${file.size}:${file.lastModified}`, file])).values()]);
    setError('');
  }
  async function pick(key: 'input_dir' | 'output_dir') {
    try { const path = await bridge.pickDirectory(); if (typeof path === 'string') update(key, path); } catch (e) { setError(errorText(e)); }
  }
  async function start() {
    setError(''); setPollError('');
    if (mode === 'desktop' && (!config.input_dir.trim() || !config.output_dir.trim())) { setError('请先选择输入目录和输出目录。'); return; }
    if (mode === 'web' && !files.length) { setError('请先添加需要解压的文件。'); return; }
    if (![config.max_depth, config.max_files, config.max_bytes].every(value => Number.isFinite(value) && value > 0)) { setError('请填写有效的资源限制，所有上限必须大于 0。'); return; }
    if (!Number.isFinite(config.nested_min_bytes) || config.nested_min_bytes < 0) { setError('内层归档探测阈值必须大于等于 0。'); return; }
    submittedPassword.current = { password: config.password, selectedId: selectedPassword };
    setBusy(true); setElapsed(0); setTask(null); setAskSave(false); rememberedTask.current = null;
    try {
      const next = await bridge.start(config, files); setTask(next);
      if (terminal.has(next.status)) setHistory(old => [historySnapshot(next), ...old].slice(0, 30));
    } catch (e) { setError(errorText(e)); } finally { setBusy(false); }
  }
  async function cancel() {
    if (!task || cancelling) return;
    setCancelling(true);
    try { await bridge.cancel(task.id); } catch (e) { setError(errorText(e)); setCancelling(false); }
  }
  function drop(event: DragEvent) { event.preventDefault(); setDragging(false); addFiles(event.dataTransfer.files); }
  const progress = complete ? 100 : typeof task?.progress === 'number' ? Math.min(100, Math.max(0, task.progress <= 1 ? task.progress * 100 : task.progress)) : undefined;
  return <div className="app-shell">
    <aside className="sidebar">
      <a className="brand" href="#" onClick={e => { e.preventDefault(); navigate('task'); }}><span className="brand-icon"><Archive size={24} /></span><span>轻解<small>QUICK EXTRACT</small></span></a>
      <div className="workspace-label">工作空间</div>
      <nav aria-label="主导航">
        <button className={page === 'task' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('task')}><Layers3 size={19} />批量解压<span className="nav-dot" /></button>
        <button className={page === 'history' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('history')}><Clock3 size={19} />本次任务记录{history.length > 0 && <span className="count">{history.length}</span>}</button>
        {mode === 'desktop' && <><button className={page === 'organize' ? 'nav-item selected' : 'nav-item'} disabled={organizing && page !== 'organize'} onClick={() => navigate('organize')}><FolderOpen size={19} />目录整理</button><button className={page === 'vault' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('vault')}><LockKeyhole size={19} />密码管理</button></>}
      </nav>
      <div className="sidebar-bottom"><div className="local-note"><ShieldCheck size={20} /><div>{mode === 'desktop' ? '文件留在你的设备' : '本地服务处理'}<p>{mode === 'desktop' ? '本机解压 · 无需上传' : '上传至当前连接的解压服务'}</p></div></div><button className={page === 'help' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('help')}><CircleHelp size={18} />使用指南<ArrowRight size={15} /></button><div className="version">轻解 <span>v{uiPackage.version} · {mode === 'desktop' ? '桌面版' : '网页版'}</span></div></div>
    </aside>
    <div className="main-shell"><header className="topbar"><div><span className="breadcrumb">工作空间</span><span className="slash">/</span>{page === 'task' ? '批量解压' : page === 'history' ? '任务记录' : page === 'organize' ? '目录整理' : page === 'vault' ? '密码管理' : '使用指南'}</div><span className="environment"><span />{mode === 'desktop' ? '桌面工作空间' : '网页工作空间'}</span></header>
    <main>
      <div className="page-heading"><div className="eyebrow">LESS WAITING. MORE CREATING.</div><h1>{page === 'task' ? '解压，从此轻一点。' : page === 'history' ? '每一次处理，都有记录。' : page === 'organize' ? '整理目录，清清爽爽。' : page === 'vault' ? '密码管理，安全便捷。' : '把复杂的解压，交给轻解。'}</h1><p>{page === 'task' ? '识别隐藏压缩包，自动展开多层嵌套，让文件回到该在的地方。' : page === 'history' ? '查看当前会话已结束的任务与处理结果。' : page === 'organize' ? '预览移动计划，确认后才修改文件。' : page === 'vault' ? '仅存储在本机安全密码库，不会上传至网页。' : '从添加文件到获取结果，只需要三个步骤。'}</p></div>
      {page === 'task' && <div className="content-grid"><div className="form-column">
        <section className="card source-card"><div className="section-heading"><span className="step">01</span><h2>{mode === 'desktop' ? '选择文件夹' : '添加待解压文件'}</h2><span className="section-caption">{mode === 'desktop' ? '本地处理' : '批量上传'}</span></div>
          {mode === 'web' ? <><input ref={inputRef} className="visually-hidden" type="file" multiple tabIndex={-1} onChange={e => { if (e.target.files) addFiles(e.target.files); e.target.value = ''; }} /><input ref={folderRef} className="visually-hidden" type="file" multiple tabIndex={-1} onChange={e => { if (e.target.files) addFiles(e.target.files); e.target.value = ''; }} /><div className={`dropzone ${dragging ? 'dragging' : ''}`} onDragOver={e => { e.preventDefault(); if (!locked) setDragging(true); }} onDragLeave={() => setDragging(false)} onDrop={drop}><div className="upload-symbol"><Upload size={27} /></div><h3>将文件拖到这里</h3><p>支持多文件选择，也可以添加整个文件夹</p><div className="upload-actions"><button className="button primary small" disabled={locked} onClick={() => inputRef.current?.click()}><Plus size={16} />选择文件</button><button className="button secondary small" disabled={locked} onClick={() => folderRef.current?.click()}><Folder size={16} />选择文件夹</button></div><span className="dropzone-foot">按文件内容识别压缩包，无需修改后缀</span></div>{files.length > 0 && <div className="file-list"><div className="file-list-heading">已添加 {files.length} 个文件 <span>{size(totalSize)}<button disabled={locked} onClick={() => setFiles([])}>清空</button></span></div>{files.slice(0, 5).map((file, i) => <div className="file-row" key={`${file.name}-${i}`}><FileArchive size={18} /><span title={file.webkitRelativePath || file.name}>{file.webkitRelativePath || file.name}</span><small>{size(file.size)}</small><button className="icon-button" aria-label={`移除 ${file.name}`} disabled={locked} onClick={() => setFiles(old => old.filter((_, index) => index !== i))}><X size={15} /></button></div>)}{files.length > 5 && <p className="more-files">另有 {files.length - 5} 个文件将一并处理</p>}</div>}</> : <div className="directory-fields"><label htmlFor="input-dir">输入目录<span>递归查找目录中的压缩包</span></label><div className="path-input"><Folder size={19} /><input id="input-dir" value={config.input_dir} disabled={locked} onChange={e => update('input_dir', e.target.value)} placeholder="选择需要扫描的文件夹" /><button disabled={locked} onClick={() => pick('input_dir')}>浏览</button></div><label htmlFor="output-dir">输出目录<span>保留原文件名与归档分支结构</span></label><div className="path-input"><FolderOpen size={19} /><input id="output-dir" value={config.output_dir} disabled={locked} onChange={e => update('output_dir', e.target.value)} placeholder="选择解压后文件的保存位置" /><button disabled={locked} onClick={() => pick('output_dir')}>浏览</button></div></div>}
          <div className="info-strip"><ShieldCheck size={16} /><span>默认保留原始压缩包，遇到同名文件自动跳过。</span></div>
        </section>
        <section className="card options-card"><div className="section-heading"><span className="step">02</span><h2>解压选项</h2><span className="section-caption">按需调整</span></div><label className="field-label" htmlFor="password">解压密码 <span>选填</span></label><div className="password-input"><LockKeyhole size={18} /><input id="password" type={showPassword ? 'text' : 'password'} autoComplete="off" disabled={locked} value={config.password} onChange={e => update('password', e.target.value)} placeholder="加密压缩包的密码" /><button onClick={() => setShowPassword(v => !v)} aria-label={showPassword ? '隐藏密码' : '显示密码'}>{showPassword ? '隐藏' : '显示'}</button></div><p className="field-hint">同一密码会用于本次任务中的各层压缩包。</p>{mode === 'desktop' && <div className="vault-shortcuts"><select aria-label="最近使用的密码" value={selectedPassword || ''} disabled={locked} onChange={e => { if (e.target.value) void selectPassword(e.target.value); }}><option value="">选择最近保存的密码</option>{vault?.entries.slice().sort((a, b) => b.last_used - a.last_used).map(entry => <option key={entry.id} value={entry.id}>{entry.label}</option>)}</select><button className="button secondary small" disabled={locked || !config.password} onClick={() => void savePassword()}>记住密码</button>{vaultError && <span className="warning-note" role="alert">{vaultError}</span>}{askSave && <span className="field-hint">密码验证成功。<button onClick={() => void savePassword()}>记住本次密码</button><button onClick={() => setAskSave(false)}>暂不保存</button></span>}</div>}
          <div className="toggle-row"><div className="option-icon"><FileText size={19} /></div><div><strong>仅提取图片与视频</strong><p>保留识别到的媒体文件，自动展开内层压缩包</p></div><button role="switch" aria-checked={config.media_only} aria-label="仅提取图片与视频" className={`toggle ${config.media_only ? 'on' : ''}`} disabled={locked} onClick={() => update('media_only', !config.media_only)}><span /></button></div>
          <button className="advanced-button" aria-expanded={showAdvanced} onClick={() => setShowAdvanced(v => !v)}><Settings2 size={16} />高级选项<ChevronDown size={16} className={showAdvanced ? 'rotated' : ''} /></button>
          {showAdvanced && <div className="advanced-panel"><label className="engine-label">媒体类型<select value={config.media} disabled={locked} onChange={e => update('media', e.target.value as TaskConfig['media'])}><option value="all">图片与视频</option><option value="image">仅图片</option><option value="video">仅视频</option></select></label><div className="limit-fields"><label>最大嵌套层数<input type="number" min="1" max="100" value={config.max_depth} disabled={locked} onChange={e => update('max_depth', Number(e.target.value))} /></label><label>最多文件数<input type="number" min="1" value={config.max_files} disabled={locked} onChange={e => update('max_files', Number(e.target.value))} /></label><label>展开上限（GB）<input type="number" min="0.1" step="0.1" value={config.max_bytes / 1024 ** 3} disabled={locked} onChange={e => update('max_bytes', Math.round(Number(e.target.value) * 1024 ** 3))} /></label><label>内层归档阈值（MB，0=关闭）<input type="number" min="0" step="0.1" value={config.nested_min_bytes / 1024 ** 2} disabled={locked} onChange={e => update('nested_min_bytes', Math.max(0, Math.round(Number(e.target.value) * 1024 ** 2)))} /></label></div><p className="field-hint">开启后，压缩包内层文件小于该阈值时直接作为最终结果，不再继续解压；0 表示关闭。</p><label className="checkbox-row"><input type="checkbox" checked={config.compact_dirs} disabled={locked} onChange={e => update('compact_dirs', e.target.checked)} /><span>精简空的中间目录，保留文件所属结构</span></label><label className="checkbox-row"><input type="checkbox" checked={config.overwrite} disabled={locked} onChange={e => update('overwrite', e.target.checked)} /><span>覆盖输出目录中已存在的同名文件</span></label>{mode === 'desktop' && <><label className="checkbox-row"><input type="checkbox" checked={config.delete_source} disabled={locked} onChange={e => update('delete_source', e.target.checked)} /><span>完整解压成功后删除原始压缩包</span></label>{config.delete_source && <p className="warning-note">此选项会删除符合完整解压条件的源文件，请确认已做好备份。</p>}<span className="field-hint">解压引擎：ZIP / AES 内置引擎，7z / RAR 使用 7-Zip</span></>}</div>}
        </section>
        {error && <div className="error-banner" role="alert"><XCircle size={19} /><span>{error}</span><button className="icon-button" aria-label="关闭错误提示" onClick={() => setError('')}><X size={16} /></button></div>}
        <div className="start-row"><span><ShieldCheck size={15} />{mode === 'desktop' ? '文件在本地安全处理' : '处理完成后可下载结果'}</span><button className="button primary start-button" onClick={start} disabled={locked}>{busy ? <LoaderCircle size={18} className="spin" /> : <Play size={17} fill="currentColor" />}{busy ? (mode === 'web' ? '正在上传…' : '正在创建任务…') : active ? '正在处理…' : '开始解压'}{!locked && <ArrowRight size={17} />}</button></div>
      </div><div className="results-column"><section className="card result-card"><div className="result-heading"><h2>任务进度</h2><span className={`status-pill ${active || busy ? 'live' : successOutput ? 'success' : ''}`}>{busy ? '准备中' : resultText}</span></div>
        {!task && !busy ? <div className="empty-result"><div className="empty-illustration"><div className="orbit one" /><div className="orbit two" /><div className="archive-block"><Archive size={36} /></div><span className="spark spark-one">+</span><span className="spark spark-two">+</span></div><h3>一切就绪，只差你的文件</h3><p>添加文件并开始解压后，<br />这里会显示实时进度和处理结果。</p></div> : <div className="live-result"><div className={`result-symbol ${successOutput ? 'done' : task?.status === 'failed' ? 'failed' : ''}`}>{successOutput ? <CheckCircle2 size={35} /> : task && terminal.has(task.status) ? <Square size={29} /> : <LoaderCircle size={35} className="spin" />}</div><h3>{busy ? '正在准备文件' : task ? resultText : '正在处理'}</h3><p className="current-message">{task?.error || (task && terminal.has(task.status) && typeof task.report?.message === 'string' ? task.report.message : '') || task?.message || (busy ? '请保持窗口打开，文件上传完成后开始处理。' : '正在读取任务进度…')}</p><div className={`progress-track ${progress === undefined && locked ? 'indeterminate' : ''}`} role="progressbar" aria-label="解压进度" aria-valuenow={progress} aria-valuemin={0} aria-valuemax={100}><span style={{ width: progress === undefined ? (locked ? '35%' : '0') : `${progress}%` }} /></div><div className="progress-label"><span>{progress === undefined ? '按实际处理进度更新' : `${Math.round(progress)}%`}</span><span>{Math.floor(elapsed / 60)} 分 {elapsed % 60} 秒</span></div>{task?.current_file && <p className="current-file" title={task.current_file}>{task.current_file}</p>}{pollError && <p className="warning-note" role="status">{pollError}</p>}<div className="metrics"><div><strong>{metric(task, 'source_count', 'source_archives', 'archives_found', 'archives')}</strong><span>源归档</span></div><div><strong>{metric(task, 'files_written', 'extracted_files', 'files')}</strong><span>已提取</span></div><div><strong>{metric(task, 'failures', 'errors', 'failed')}</strong><span>失败</span></div></div>
{active && <button className="button secondary full" onClick={cancel} disabled={cancelling}><Square size={14} />{cancelling ? '正在取消…' : '取消任务'}</button>}{downloadReady && mode === 'web' && <a className="button primary full" href={bridge.resultUrl(task!.id)} download><ArrowDownToLine size={17} />下载解压结果</a>}{downloadReady && mode === 'desktop' && <div className="output-note"><FolderOpen size={17} /><span>文件已保存至<strong>{typeof task?.report?.result_root === 'string' && task.report.result_root ? task.report.result_root : config.output_dir}</strong></span></div>}</div>}
        <div className="result-footer"><span className="tiny-dot" />{active ? '任务运行中 · 自动更新' : '所有进度来自实际任务'}</div></section>
        <section className="feature-card"><div className="feature-title"><Zap size={18} /><h3>少一些操作，多一点效率</h3></div><div className="feature"><span><Layers3 size={17} /></span><div><strong>嵌套压缩，一次展开</strong><p>自动继续处理压缩包里的压缩包</p></div></div><div className="feature"><span><FileArchive size={17} /></span><div><strong>看内容，不只看后缀</strong><p>识别被改名或隐藏后缀的归档文件</p></div></div><div className="feature"><span><FolderOpen size={17} /></span><div><strong>原有结构，清晰保留</strong><p>按来源分支保存，方便查找和整理</p></div></div></section>
      </div>{task?.report && <section className="card log-card"><h2>结果清单</h2><p className="field-hint">归档节点 {metric(task, 'archive_count')} · 跳过 {metric(task, 'skipped')} · 阈值跳过 {metric(task, 'threshold_skipped')} · 展开 {size(metric(task, 'bytes'))}{typeof task.report.engine === 'string' ? ` · 引擎 ${task.report.engine}` : ''}{typeof task.report.result_root === 'string' && task.report.result_root ? ` · 输出根目录 ${task.report.result_root}` : ''}</p>{Array.isArray(task.report.outputs) && task.report.outputs.length > 0 && <div className="log-lines">{task.report.outputs.slice(0, 200).map((output: unknown, i: number) => <div key={i}>{typeof output === 'string' ? output : JSON.stringify(output)}</div>)}{task.report.outputs.length > 200 && <div>仅显示前 200 项，共 {task.report.outputs.length} 项。</div>}</div>}</section>}{task?.logs && task.logs.length > 0 && <section className="card log-card"><h2>处理日志</h2><div className="log-lines">{task.logs.slice(-100).map((log, i) => <div key={i}>{typeof log === 'string' ? log : log.message}</div>)}</div></section>}</div>}
      {mode === 'desktop' && page === 'organize' && <OrganizePage bridge={bridge} blocked={active || busy} onBusyChange={setOrganizing} />}
      {mode === 'desktop' && page === 'vault' && <VaultPage bridge={bridge} blocked={locked} onChange={setVault} />}
      {page === 'history' && <section className="card history-card">{history.length === 0 ? <div className="history-empty"><Clock3 size={38} /><h3>还没有已结束的任务</h3><p>完成一次解压后，可在这里查看本次会话记录。</p><button className="button primary" onClick={() => navigate('task')}>创建解压任务<ArrowRight size={16} /></button></div> : history.map(item => <div className="history-row" key={item.id}><FileArchive size={23} /><div><strong>{item.report?.outcome === 'partial' ? '部分完成' : item.report?.outcome === 'no_archives' ? '未发现压缩包' : item.report?.outcome === 'filtered' ? '没有符合条件的文件' : item.report?.outcome === 'skipped' ? '文件均已跳过' : statusLabels[item.status] || item.status}</strong><small>任务 {item.id}</small><p>{item.error || item.message}</p></div>{mode === 'web' && (['completed', 'succeeded', 'success', 'complete'].includes(item.status) || item.report?.outcome === 'partial') && metric(item, 'files_written') > 0 && <a className="button secondary small" href={bridge.resultUrl(item.id)} download><ArrowDownToLine size={16} />下载结果</a>}</div>)}</section>}
      {page === 'help' && <section className="card help-card">{[{ title: mode === 'desktop' ? '选择输入与输出目录' : '添加需要处理的文件', text: mode === 'desktop' ? '输入目录会被递归扫描；输出目录可以与输入相同，此时结果自动写入“解压结果”子目录。' : '选择多个文件，或选择整个文件夹。浏览器会上传所选文件，并保留文件夹内的相对路径。' }, { title: '设置密码与提取选项', text: '如果文件已加密，请输入密码。默认仅提取图片和视频；关闭此选项可提取其他普通文件。默认保留原始压缩包，跳过已存在的文件。' }, { title: '开始处理并查看结果', text: mode === 'desktop' ? '开始后可查看实时状态，或随时取消任务。处理完成的文件位于你选择的输出目录。' : '上传完成后自动开始处理。完成后点击「下载解压结果」获取 ZIP 文件。' }].map((item, i) => <div className="help-step" key={item.title}><span className="step">0{i + 1}</span><div><h2>{item.title}</h2><p>{item.text}</p></div></div>)}<div className="info-strip"><CircleHelp size={18} /><span>支持 ZIP / 7z / RAR（7z/RAR 使用随包 7-Zip）；遇到密码错误、损坏文件或不支持的格式，请查看任务提示与日志。</span></div></section>}
      <footer className="page-footer"><span><Archive size={14} />轻解 · 让文件整理更轻松</span><span>保留结构，化繁为简。</span></footer>
    </main></div>
  </div>;
}
