import { useEffect, useMemo, useRef, useState, type ChangeEvent, type DragEvent } from 'react';
import { ArrowDownToLine, ArrowDown, ArrowUp, Copy, FileArchive, FilePlus2, Folder, FolderPlus, Layers3, LockKeyhole, Plus, RefreshCw, ShieldCheck, Square, Trash2, Upload } from 'lucide-react';
import { collectDrop } from './webFiles';
import { createBridge, type CompressConfig, type CompressEntry, type CompressLayer, type CompressProject, type Mode, type TaskConfig, type TaskSnapshot } from './bridge';
import './compress.css';

const terminal = new Set(['completed', 'complete', 'succeeded', 'success', 'failed', 'cancelled', 'canceled']);
const successful = new Set(['completed', 'complete', 'succeeded', 'success']);
const MiB = 1024 * 1024;
type Source = { id: string; path: string; label: string; files: File[]; mode: 'fixed' | 'dynamic' };
type Project = CompressProject & { id: string };
type PasswordPolicy = 'none' | 'all' | 'perLayer' | 'selected' | 'first' | 'last';
type Template = { schemaVersion: 1; kind: 'quickextract-compress-template'; submission: 'perProject' | 'merge'; projects: { name: string; layers: CompressLayer[] }[]; sources: { id: string; label: string; mode: 'fixed' | 'dynamic' }[]; retainIntermediates: boolean; partBytes: number; passwordPolicy: PasswordPolicy };
const passwordNames: Record<PasswordPolicy, string> = { none: '不加密', all: '统一密码', perLayer: '每层独立', selected: '指定层', first: '仅最内层', last: '仅最外层' };
const levels = ['smart', 'store', 'fast', 'normal', 'high', 'max'] as const;
const levelNames = ['智能', '仅存储', '快速', '普通', '高', '最大'];
function blankLayer(index: number): CompressLayer { return { name: `{project}-${index.toString().padStart(2, '0')}.zip`, format: 'zip', compression: 'smart', entries: index === 1 ? [] : [{ previousLayer: true, target: `层${index - 1}/` }] }; }
function freshProject(): Project { return { id: crypto.randomUUID(), name: '新项目', layers: [blankLayer(1)] }; }
function safeName(name: string): boolean { return !!name.trim() && !/[\\/:*?"<>|\u0000-\u001f]/.test(name) && !/^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\.|$)/i.test(name) && !/\.\.?$/.test(name); }
function safeTarget(value: string, allowEmpty = false): boolean { const path = value.replace(/\/$/, ''); return allowEmpty && !path || !!path && !path.startsWith('/') && !path.includes('\\') && !/^[A-Za-z]:/.test(path) && path.split('/').every(piece => safeName(piece) && piece !== '.' && piece !== '..'); }
function expand(value: string, project: string, layer: number, index: number): string { return value.replace(/\{(project|layer|index|date)\}/g, (_, variable: string) => ({ project, layer: String(layer), index: String(index), date: new Date().toISOString().slice(0, 10) })[variable] || ''); }
function message(error: unknown): string { return error instanceof Error ? error.message : String(error); }
function sourcePath(file: File): string { return file.webkitRelativePath || file.name; }
function fileSize(bytes: number): string { return bytes >= MiB ? `${(bytes / MiB).toFixed(1)} MiB` : `${Math.ceil(bytes / 1024)} KiB`; }
function downloadJson(name: string, value: object) { const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2)], { type: 'application/json' })); const a = document.createElement('a'); a.href = url; a.download = name; a.click(); window.setTimeout(() => URL.revokeObjectURL(url), 30000); }
function isTemplate(input: unknown): input is Template { if (!input || typeof input !== 'object') return false; const obj = input as Record<string, unknown>; return obj.schemaVersion === 1 && obj.kind === 'quickextract-compress-template' && Array.isArray(obj.projects) && Array.isArray(obj.sources) && obj.projects.length <= 100 && obj.sources.length <= 256; }
function redactProject(project: Project): Template['projects'][number] { return { name: project.name, layers: project.layers.map(layer => ({ name: layer.name, format: layer.format, compression: layer.compression, entries: layer.entries.map(entry => ({ ...entry, target: entry.target })), encryptHeader: !!layer.encryptHeader })) }; }
function statusText(task: TaskSnapshot | null) { if (!task) return '未开始'; return ({ queued: '等待处理', planning: '规划中', scanning: '扫描中', compressing: '压缩中', verifying: '验证中', splitting: '切分中', committing: '交付中', running: '运行中', succeeded: '已完成', completed: '已完成', failed: '失败', cancelled: '已取消', cancelling: '正在取消' } as Record<string, string>)[task.status] || task.status; }
function reportFiles(task: TaskSnapshot): { index: number; path: string; size: number }[] { const raw = task.report?.files; return Array.isArray(raw) ? raw.filter((f): f is { index: number; path: string; size: number } => !!f && typeof f === 'object' && typeof f.index === 'number' && typeof f.path === 'string' && typeof f.size === 'number') : []; }

export function CompressPage({ mode, onActiveChange }: { mode: Mode; onActiveChange?: (active: boolean) => void }) {
  const bridge = useMemo(() => createBridge(mode), [mode]);
  const [projects, setProjects] = useState<Project[]>(() => [freshProject()]);
  const [selectedProject, setSelectedProject] = useState(0);
  const [selectedLayer, setSelectedLayer] = useState(0);
  const [sources, setSources] = useState<Source[]>([]);
  const [output, setOutput] = useState('');
  const [submission, setSubmission] = useState<'perProject' | 'merge'>('perProject');
  const [passwordPolicy, setPasswordPolicy] = useState<PasswordPolicy>('none');
  const [commonPassword, setCommonPassword] = useState('');
  const [retainIntermediates, setRetainIntermediates] = useState(false);
  const [partMiB, setPartMiB] = useState(0);
  const [task, setTask] = useState<TaskSnapshot | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [dragging, setDragging] = useState(false);
  const [savedTemplates, setSavedTemplates] = useState<Template[]>([]);
  const [templateName, setTemplateName] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const folderInput = useRef<HTMLInputElement>(null);
  const templateInput = useRef<HTMLInputElement>(null);
  const guard = useRef(false);
  const project = projects[Math.min(selectedProject, projects.length - 1)];
  const layer = project?.layers[Math.min(selectedLayer, project.layers.length - 1)];
  const active = !!task && !terminal.has(task.status);
  const locked = active || busy;
  useEffect(() => { folderInput.current?.setAttribute('webkitdirectory', ''); }, []);
  useEffect(() => { onActiveChange?.(locked); return () => onActiveChange?.(false); }, [locked, onActiveChange]);
  useEffect(() => {
    try { const list: unknown = JSON.parse(localStorage.getItem('quickextract-compress-templates-v1') || '[]'); if (Array.isArray(list)) setSavedTemplates(list.filter(isTemplate).slice(0, 20)); } catch { /* optional storage */ }
  }, []);
  useEffect(() => {
    if (!task || terminal.has(task.status)) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try { const next = await bridge.status(task.id); if (!stopped) { setTask(next); setError(''); } }
      catch (e) { if (!stopped) setError(`暂时无法读取进度：${message(e)}，正在重试。`); }
      if (!stopped) timer = setTimeout(poll, 900);
    };
    void poll(); return () => { stopped = true; clearTimeout(timer); };
  }, [task?.id, active, bridge]);
  function changeProject(index: number, update: (current: Project) => Project) { setProjects(old => old.map((item, i) => i === index ? update(item) : item)); }
  function changeLayer(index: number, update: (current: CompressLayer) => CompressLayer) { changeProject(selectedProject, current => ({ ...current, layers: current.layers.map((entry, i) => i === index ? update(entry) : entry) })); }
  function addFiles(files: File[], directory = false) {
    if (locked || !files.length) return;
    const groups = directory ? new Map<string, File[]>() : undefined;
    if (groups) for (const file of files) { const root = sourcePath(file).split('/')[0]; groups.set(root, [...(groups.get(root) || []), file]); }
    const incoming = groups ? [...groups].map(([path, members]) => ({ path, label: `${path}/ · ${members.length} 文件`, files: members })) : files.map(file => ({ path: sourcePath(file), label: sourcePath(file), files: [file] }));
    const fresh = incoming.filter(item => !sources.some(source => source.path === item.path));
    const added = fresh.map(item => ({ ...item, id: crypto.randomUUID(), mode: 'fixed' as const }));
    if (!added.length) return;
    setSources(old => [...old, ...added]);
    const target = selectedProject;
    changeProject(target, current => ({ ...current, layers: current.layers.map((entry, i) => i === selectedLayer ? { ...entry, entries: [...entry.entries, ...added.map(source => ({ sourceId: source.id, target: source.files.length > 1 ? source.path + '/' : source.path.split('/').at(-1) || source.path }))] } : entry) }));
  }
  async function selectFiles(directory: boolean) {
    if (mode === 'desktop') {
      try {
        const paths = directory ? [await bridge.pickDirectory()].filter((path): path is string => typeof path === 'string') : await bridge.pickFiles();
        const added = paths.filter(path => !sources.some(item => item.path === path)).map(path => ({ id: crypto.randomUUID(), path, label: path, files: [], mode: 'fixed' as const }));
        setSources(old => [...old, ...added]);
        changeLayer(selectedLayer, current => ({ ...current, entries: [...current.entries, ...added.map(source => ({ sourceId: source.id, target: directory ? '' : source.path.split(/[\\/]/).at(-1) || '' }))] }));
      } catch (e) { setError(message(e)); }
    } else (directory ? folderInput : fileInput).current?.click();
  }
  function selectedFiles(e: ChangeEvent<HTMLInputElement>, directory: boolean) { const files = Array.from(e.target.files || []); e.target.value = ''; addFiles(files, directory); }
  async function dropped(e: DragEvent<HTMLDivElement>) { e.preventDefault(); setDragging(false); if (locked) return; try { const files = await collectDrop(e.dataTransfer); addFiles(files, files.some(file => !!file.webkitRelativePath && file.webkitRelativePath.includes('/'))); } catch (err) { setError(message(err)); } }
  function addLayer() { if (!project || project.layers.length >= 20 || locked) return; changeProject(selectedProject, p => ({ ...p, layers: [...p.layers, blankLayer(p.layers.length + 1)] })); setSelectedLayer(project.layers.length); }
  function removeLayer() { if (!project || project.layers.length <= 1 || locked) return; const index = selectedLayer; changeProject(selectedProject, p => ({ ...p, layers: p.layers.filter((_, i) => i !== index).map((item, i) => ({ ...item, entries: i === 0 ? item.entries.filter(e => !e.previousLayer) : item.entries.some(e => e.previousLayer) ? item.entries : [...item.entries, { previousLayer: true, target: `层${i}/` }] })) })); setSelectedLayer(Math.max(0, index - 1)); }
  function duplicateLayer() { if (!project || project.layers.length >= 20 || locked) return; const insert = selectedLayer + 1; const copy = { ...layer, entries: layer.entries.map(e => ({ ...e })) }; changeProject(selectedProject, p => ({ ...p, layers: [...p.layers.slice(0, insert), { ...copy, entries: [{ previousLayer: true, target: `层${insert}/` }, ...copy.entries.filter(e => !e.previousLayer)] }, ...p.layers.slice(insert)] })); setSelectedLayer(insert); }
  function moveLayer(direction: number) { const other = selectedLayer + direction; if (!project || other < 0 || other >= project.layers.length || locked) return; changeProject(selectedProject, p => { const layers = [...p.layers]; [layers[selectedLayer], layers[other]] = [layers[other], layers[selectedLayer]]; return { ...p, layers: layers.map((item, index) => ({ ...item, entries: index === 0 ? item.entries.filter(e => !e.previousLayer) : item.entries.some(e => e.previousLayer) ? item.entries : [{ previousLayer: true, target: `层${index}/` }, ...item.entries] })) }; }); setSelectedLayer(other); }
  function addEntry(id: string) { if (locked) return; const source = sources.find(item => item.id === id); if (!source) return; changeLayer(selectedLayer, l => ({ ...l, entries: [...l.entries, { sourceId: id, target: source.files.length > 1 || (mode === 'desktop' && /[\\/]$/.test(source.path)) ? '' : source.path.split(/[\\/]/).at(-1) || '' }] })); }
  function changeEntry(index: number, change: (entry: CompressEntry) => CompressEntry) { changeLayer(selectedLayer, l => ({ ...l, entries: l.entries.map((e, i) => i === index ? change(e) : e) })); }
  function moveEntry(index: number, direction: number) { const destination = index + direction; if (destination < 0 || destination >= layer.entries.length) return; changeLayer(selectedLayer, l => { const entries = [...l.entries]; [entries[index], entries[destination]] = [entries[destination], entries[index]]; return { ...l, entries }; }); }
  function template(): Template { return { schemaVersion: 1, kind: 'quickextract-compress-template', submission, sources: sources.map(({ id, label, mode: sourceMode }) => ({ id, label: label.split(' · ')[0].replace(/[\\/]$/, '').split(/[\\/]/).at(-1) || '未绑定素材', mode: sourceMode })), projects: projects.map(redactProject), retainIntermediates, partBytes: partMiB * MiB, passwordPolicy }; }
  function saveTemplate() { const sanitized = template(); const name = templateName.trim() || projects[0]?.name || '未命名模板'; sanitized.projects[0] = { ...sanitized.projects[0], name }; const next = [...savedTemplates.filter(item => item.projects[0]?.name !== name), sanitized].slice(-20); try { localStorage.setItem('quickextract-compress-templates-v1', JSON.stringify(next)); setSavedTemplates(next); setTemplateName(''); setError(''); } catch { setError('浏览器本地存储不可用，可改用导出 JSON。'); } }
  function applyTemplate(input: unknown) {
    if (!isTemplate(input)) throw new Error('模板版本或格式不受支持。');
    const safe = input as Template;
    if (safe.projects.length < 1 || safe.projects.some(item => !item || !Array.isArray(item.layers) || item.layers.length < 1 || item.layers.length > 20 || item.layers.some(l => !l || !Array.isArray(l.entries) || !['zip', '7z'].includes(l.format) || !levels.includes(l.compression)))) throw new Error('模板层数或压缩格式无效。');
    const sourceIds = new Set(safe.sources.map(item => item.id));
    if (sourceIds.size !== safe.sources.length || safe.projects.some(item => item.layers.some((l, index) => l.entries.filter(e => e.previousLayer).length !== (index ? 1 : 0) || l.entries.some(e => e.sourceId && !sourceIds.has(e.sourceId))))) throw new Error('模板素材引用或前层结构无效。');
    setSources(safe.sources.map(source => ({ id: source.id, label: source.label, mode: source.mode === 'dynamic' ? 'dynamic' : 'fixed', path: '', files: [] })));
    setProjects(safe.projects.map(item => ({ id: crypto.randomUUID(), name: item.name, layers: item.layers.map(l => ({ name: l.name, format: l.format, compression: l.compression, encryptHeader: !!l.encryptHeader, entries: l.entries.map(e => ({ sourceId: e.sourceId, previousLayer: e.previousLayer, target: e.target })) })) })));
    setSubmission(safe.submission === 'merge' ? 'merge' : 'perProject'); setRetainIntermediates(!!safe.retainIntermediates); setPartMiB(Number.isSafeInteger(safe.partBytes / MiB) && safe.partBytes >= 0 ? safe.partBytes / MiB : 0); setPasswordPolicy(passwordNames[safe.passwordPolicy] ? safe.passwordPolicy : 'none'); setCommonPassword(''); setSelectedProject(0); setSelectedLayer(0); setTask(null); setError('模板已导入；请重新绑定素材路径和密码，再检查虚拟树。');
  }
  async function importTemplate(event: ChangeEvent<HTMLInputElement>) { const file = event.target.files?.[0]; event.target.value = ''; if (!file) return; try { if (file.size > MiB) throw new Error('模板文件超过 1 MiB'); applyTemplate(JSON.parse(await file.text())); } catch (e) { setError(message(e)); } }
  function layerPassword(l: CompressLayer, index: number, count: number): string | undefined { if (passwordPolicy === 'none' || passwordPolicy === 'selected' && !l.password || passwordPolicy === 'first' && index !== 0 || passwordPolicy === 'last' && index !== count - 1) return undefined; return passwordPolicy === 'all' || passwordPolicy === 'first' || passwordPolicy === 'last' ? commonPassword || undefined : l.password || undefined; }
  function prepare(): { compress: CompressConfig; uploads: File[] } {
    if (projects.length < 1 || projects.some(p => !safeName(expand(p.name, p.name, 1, 1)))) throw new Error('项目名称不能为空或包含非法字符。');
    if (mode === 'desktop' && !output.trim()) throw new Error('请指定输出文件夹。');
    if (!Number.isSafeInteger(partMiB) || partMiB < 0 || partMiB > 1024 * 1024) throw new Error('分卷大小必须为整数 MiB（0 表示关闭）。');
    const referenced = new Set(projects.flatMap(p => p.layers.flatMap(l => l.entries.map(e => e.sourceId).filter((id): id is string => !!id))));
    if (referenced.size === 0) throw new Error('请至少向虚拟树添加一个素材。');
    const selectedSources = sources.filter(s => referenced.has(s.id));
    if (selectedSources.some(s => !s.path)) throw new Error('模板中的素材尚未重新绑定路径。');
    const uploads = [...new Map(selectedSources.flatMap(s => s.files).map(file => [sourcePath(file), file])).values()];
    if (mode === 'web' && uploads.length === 0) throw new Error('请先选择浏览器文件或文件夹。');
    if (mode === 'web' && uploads.reduce((sum, f) => sum + f.size, 0) > 2 * 1024 ** 3) throw new Error('当前网页服务上传上限为 2 GiB，请使用桌面版或减少素材。');
    const sourceWire = selectedSources.map(source => ({ id: source.id, path: source.path }));
    const prepared = projects.map((p, projectIndex) => {
      if (p.layers.length < 1 || p.layers.length > 20) throw new Error(`${p.name}：层数必须为 1–20。`);
      const layers = p.layers.map((l, index) => {
        const name = expand(l.name, p.name, index + 1, projectIndex + 1);
        if (!safeName(name)) throw new Error(`${p.name}：第 ${index + 1} 层名称含非法字符。`);
        if (!['zip', '7z'].includes(l.format) || !levels.includes(l.compression)) throw new Error(`${p.name}：第 ${index + 1} 层格式或级别无效。`);
        if (l.entries.filter(e => !!e.previousLayer).length !== (index ? 1 : 0)) throw new Error(`${p.name}：第 ${index + 1} 层须恰好包含一个前层归档。`);
        for (const e of l.entries) if (!safeTarget(e.target, !!e.sourceId && selectedSources.some(s => s.id === e.sourceId && (s.files.length > 1 || mode === 'desktop')) || !!e.previousLayer) || e.sourceId && !referenced.has(e.sourceId) || !e.sourceId && !e.previousLayer) throw new Error(`${p.name}：第 ${index + 1} 层有无效素材或包内路径。`);
        const password = layerPassword(l, index, p.layers.length);
        if ((passwordPolicy === 'all' || passwordPolicy === 'first' && index === 0 || passwordPolicy === 'last' && index === p.layers.length - 1) && !password) throw new Error('已启用密码但统一密码为空。');
        if (passwordPolicy === 'perLayer' && !password) throw new Error(`${p.name}：第 ${index + 1} 层尚未输入密码。`);
        return { name, format: l.format, compression: l.compression, ...(password ? { password } : {}), ...(password && l.format === '7z' && l.encryptHeader ? { encryptHeader: true } : {}), entries: l.entries.map(e => ({ ...e, target: e.previousLayer && e.target.endsWith('/') ? `${e.target}${expand(p.layers[index - 1].name, p.name, index, projectIndex + 1)}` : e.target })) };
      });
      return { name: p.name, layers };
    });
    if (submission === 'merge' && prepared.length > 1) {
      if (!prepared.every(p => p.layers.length === prepared[0].layers.length)) throw new Error('批量合并需各项目层数一致；请调整后重试。');
      const combined = prepared[0].layers.map((l, index) => ({ ...l, entries: [...l.entries, ...prepared.slice(1).flatMap(p => p.layers[index].entries.filter(e => !e.previousLayer))] }));
      prepared.splice(0, prepared.length, { name: prepared[0].name, layers: combined });
    }
    const names = new Set<string>();
    for (const p of prepared) { const key = p.layers.at(-1)!.name.toLocaleLowerCase(); if (names.has(key)) throw new Error('不同项目的最外层归档文件名冲突，请使用 {project} 或 {index}。'); names.add(key); }
    return { compress: { sources: sourceWire, projects: prepared, retainIntermediates, partBytes: partMiB * MiB }, uploads };
  }
  async function start() {
    if (guard.current || locked) return;
    guard.current = true;
    try {
      setError(''); const { compress, uploads } = prepare();
      // An empty uniform password is intentional: each layer carries only its own secret.
      const config: TaskConfig = { input_dir: '', output_dir: mode === 'desktop' ? output : '', password: '', overwrite: false, delete_source: false, media_only: false, engine: 'auto', media: 'all', max_depth: 20, max_files: 100000, max_bytes: 20 * 1024 ** 3, nested_min_bytes: 0, compact_dirs: false, create_result_folder: false, direct_output: false, temp_mode: 'auto', temp_dir: '', reserve_system_gib: 3, reserve_other_gib: 2, compress };
      setBusy(true); setTask(null);
      try { setTask(await bridge.start(config, uploads)); } finally { setBusy(false); }
    } catch (e) { setError(message(e)); } finally { guard.current = false; }
  }
  async function cancel() { if (!task || !active) return; try { await bridge.cancel(task.id); } catch (e) { setError(message(e)); } }
  const preview = project?.layers.map((l, index) => ({ name: expand(l.name, project.name, index + 1, selectedProject + 1), entries: l.entries.map(e => e.previousLayer ? (e.target.endsWith('/') || !e.target ? `${e.target}${index ? expand(project.layers[index - 1].name, project.name, index, selectedProject + 1) : '前层归档'}` : e.target) : `${e.target || '(文件夹内容直入根目录)'} ← ${sources.find(s => s.id === e.sourceId)?.label || '未绑定'}`) })) || [];
  return <><div className="content-grid compress-grid"><div className="form-column">
    <section className="card compress-card"><div className="section-heading"><span className="step">01</span><h2>项目与素材</h2><span className="section-caption">工作空间</span></div><div className="compress-toolbar"><select aria-label="当前项目" value={selectedProject} disabled={locked} onChange={e => { setSelectedProject(Number(e.target.value)); setSelectedLayer(0); }}>{projects.map((p, index) => <option key={p.id} value={index}>{p.name || `项目 ${index + 1}`}</option>)}</select><button className="button secondary small" disabled={locked} onClick={() => { setProjects(p => [...p, freshProject()]); setSelectedProject(projects.length); setSelectedLayer(0); }}><Plus size={15} />项目</button><button className="button secondary small" disabled={locked || projects.length < 2} aria-label="删除项目" onClick={() => { setProjects(p => p.filter((_, i) => i !== selectedProject)); setSelectedProject(0); setSelectedLayer(0); }}><Trash2 size={15} /></button></div><label className="compress-field">项目名称<input value={project?.name || ''} disabled={locked} onChange={e => changeProject(selectedProject, p => ({ ...p, name: e.target.value }))} placeholder="相册A" /></label>
    <div className="compress-toolbar"><label><input type="radio" checked={submission === 'perProject'} disabled={locked} onChange={() => setSubmission('perProject')} />按项目单独生成</label><label><input type="radio" checked={submission === 'merge'} disabled={locked} onChange={() => setSubmission('merge')} />批量合并为一条链</label></div><p className="field-hint">合并时各项目须有相同层数，所有素材并入第一项目各对应层，只输出一组归档。</p>
    {mode === 'web' && <><input className="visually-hidden" ref={fileInput} type="file" multiple onChange={e => selectedFiles(e, false)} /><input className="visually-hidden" ref={folderInput} type="file" multiple onChange={e => selectedFiles(e, true)} /></>}
    <div className={`compress-drop ${dragging ? 'dragging' : ''}`} onDragOver={e => { e.preventDefault(); setDragging(true); }} onDragLeave={() => setDragging(false)} onDrop={e => void dropped(e)}><Upload size={23} /><span>添加素材到当前层 · 可拖入文件或文件夹</span><div className="compress-toolbar"><button disabled={locked} className="button secondary small" onClick={() => void selectFiles(false)}><FilePlus2 size={15} />选择文件</button><button disabled={locked} className="button secondary small" onClick={() => void selectFiles(true)}><FolderPlus size={15} />选择文件夹</button></div></div>
    <div className="compress-source-list">{sources.map(source => <div className="compress-source" key={source.id}><Folder size={16} /><div title={source.path || '需重新绑定'}><strong>{source.label}</strong><small>{source.path ? source.files.length > 1 ? `${source.files.length} 文件 · ${fileSize(source.files.reduce((n, file) => n + file.size, 0))}` : source.path : '请重新选择素材'}</small></div>{!source.path && <button className="button secondary small" disabled={locked} onClick={() => void (async () => { try { if (mode === 'desktop') { const chosen = await bridge.pickFiles(); const path = chosen[0] || await bridge.pickDirectory(); if (path) setSources(old => old.map(s => s.id === source.id ? { ...s, path } : s)); } else { const input = document.createElement('input'); input.type = 'file'; input.onchange = () => { const file = input.files?.[0]; if (file) setSources(old => old.map(s => s.id === source.id ? { ...s, path: sourcePath(file), files: [file] } : s)); }; input.click(); } } catch (e) { setError(message(e)); } })()}>重新绑定</button>}<button className="compress-icon" disabled={locked} title="加入当前层" onClick={() => addEntry(source.id)}><Plus size={16} /></button><button className="compress-icon" disabled={locked} title="移除素材及引用" onClick={() => { setSources(old => old.filter(s => s.id !== source.id)); setProjects(old => old.map(p => ({ ...p, layers: p.layers.map(l => ({ ...l, entries: l.entries.filter(e => e.sourceId !== source.id) })) }))); }}><Trash2 size={15} /></button></div>)}{!sources.length && <p className="field-hint">还没有素材。文件夹只会上传/处理其中可读取的文件。</p>}</div></section>
    <section className="card compress-card"><div className="section-heading"><span className="step">02</span><h2>1–20 层压缩链</h2><span className="section-caption">由内到外</span></div><div className="compress-layers" role="tablist" aria-label="压缩层">{project?.layers.map((item, index) => <button key={index} role="tab" aria-selected={selectedLayer === index} className={selectedLayer === index ? 'selected' : ''} onClick={() => setSelectedLayer(index)}>L{index + 1}<span>{item.format.toUpperCase()}</span></button>)}<button className="compress-add-layer" disabled={locked || project.layers.length >= 20} onClick={addLayer} title="增加外层"><Plus size={17} /></button></div><div className="compress-toolbar"><button className="button secondary small" disabled={locked || selectedLayer === 0} onClick={() => moveLayer(-1)}><ArrowUp size={14} />内移</button><button className="button secondary small" disabled={locked || selectedLayer === project.layers.length - 1} onClick={() => moveLayer(1)}><ArrowDown size={14} />外移</button><button className="button secondary small" disabled={locked || project.layers.length >= 20} onClick={duplicateLayer}><Copy size={14} />复制层</button><button className="button secondary small" disabled={locked || project.layers.length === 1} onClick={removeLayer}><Trash2 size={14} />删除层</button></div>
    <div className="compress-two"><label className="compress-field">归档名（可无后缀）<input disabled={locked} value={layer?.name || ''} onChange={e => changeLayer(selectedLayer, l => ({ ...l, name: e.target.value }))} placeholder="{project}-{layer}.zip" /></label><label className="compress-field">物理格式<select disabled={locked} value={layer?.format} onChange={e => changeLayer(selectedLayer, l => ({ ...l, format: e.target.value as CompressLayer['format'], encryptHeader: e.target.value === '7z' && l.encryptHeader }))}><option value="zip">ZIP</option><option value="7z">7z</option></select></label></div><label className="compress-field">压缩级别<select disabled={locked} value={layer?.compression} onChange={e => changeLayer(selectedLayer, l => ({ ...l, compression: e.target.value as CompressLayer['compression'] }))}>{levels.map((level, i) => <option key={level} value={level}>{levelNames[i]}</option>)}</select></label><p className="field-hint">名称可用 {'{project}、{layer}、{index}、{date}'}；智能估计不代表最终字节数。格式独立于扩展名。</p>
    <div className="compress-entry-heading"><strong>本层虚拟树</strong><small>调整仅修改包内路径，不移动源文件</small></div>{layer?.entries.map((entry, index) => <div className="compress-entry" key={`${selectedLayer}-${index}`}><div className="compress-entry-source"><FileArchive size={16} /><span title={entry.previousLayer ? '前一层产物' : sources.find(s => s.id === entry.sourceId)?.label}>{entry.previousLayer ? `前一层归档 L${selectedLayer}` : sources.find(s => s.id === entry.sourceId)?.label || '未绑定素材'}</span></div><label>包内目标路径<input disabled={locked} value={entry.target} placeholder={entry.previousLayer ? '文件夹/（留空=根目录）' : '留空=仅放文件夹内容'} onChange={e => changeEntry(index, old => ({ ...old, target: e.target.value }))} /></label><div className="compress-entry-actions"><button className="compress-icon" disabled={locked || index === 0} title="向上" onClick={() => moveEntry(index, -1)}><ArrowUp size={14} /></button><button className="compress-icon" disabled={locked || index === layer.entries.length - 1} title="向下" onClick={() => moveEntry(index, 1)}><ArrowDown size={14} /></button><button className="compress-icon" disabled={locked || !!entry.previousLayer} title="从本层移除" onClick={() => changeLayer(selectedLayer, l => ({ ...l, entries: l.entries.filter((_, i) => i !== index) }))}><Trash2 size={14} /></button></div></div>)}{!layer?.entries.length && <p className="field-hint">该层为空，请从上方加入素材。</p>}</section>
    <section className="card compress-card"><div className="section-heading"><span className="step">03</span><h2>密码与交付</h2><span className="section-caption">按需设置</span></div><label className="compress-field">加密策略<select value={passwordPolicy} disabled={locked} onChange={e => setPasswordPolicy(e.target.value as PasswordPolicy)}>{Object.entries(passwordNames).map(([id, name]) => <option key={id} value={id}>{name}</option>)}</select></label>{['all', 'first', 'last'].includes(passwordPolicy) && <label className="compress-field">统一密码<input type="password" autoComplete="new-password" value={commonPassword} disabled={locked} onChange={e => setCommonPassword(e.target.value)} /></label>}{['perLayer', 'selected'].includes(passwordPolicy) && <label className="compress-field">本层密码（{passwordPolicy === 'selected' ? '留空则不加密' : '每层必填'}）<input type="password" autoComplete="new-password" value={layer?.password || ''} disabled={locked} onChange={e => changeLayer(selectedLayer, l => ({ ...l, password: e.target.value }))} /></label>}{mode === 'desktop' && ['all', 'first', 'last', 'perLayer', 'selected'].includes(passwordPolicy) && <button className="button secondary small" disabled={locked} onClick={() => void (async () => { try { const vault = await bridge.vaultList(); if (!vault.entries.length) throw new Error('密码库暂无可用密码。'); const selected = window.prompt(`选择密码库条目编号：\n${vault.entries.map((item, i) => `${i + 1}. ${item.label || `条目 ${i + 1}`}`).join('\n')}`); if (!selected) return; const chosen = vault.entries[Number(selected) - 1]; if (!chosen) throw new Error('请选择有效编号。'); if (['all', 'first', 'last'].includes(passwordPolicy)) setCommonPassword(chosen.password); else changeLayer(selectedLayer, l => ({ ...l, password: chosen.password })); } catch (e) { setError(message(e)); } })()}><LockKeyhole size={15} />从本机密码库选择</button>}{passwordPolicy !== 'none' && <button className="button secondary small" disabled={locked} onClick={() => { const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_'; const bytes = crypto.getRandomValues(new Uint8Array(24)); const password = Array.from(bytes, b => chars[b & 63]).join(''); if (['all', 'first', 'last'].includes(passwordPolicy)) setCommonPassword(password); else changeLayer(selectedLayer, l => ({ ...l, password })); const copied = window.prompt('请安全复制随机密码并核对，丢失后无法恢复。点击确定后仍需确认已备份：', password); if (copied !== password || !window.confirm('确认已将随机密码安全保存？未保存则请先取消任务并重新生成。')) { if (['all', 'first', 'last'].includes(passwordPolicy)) setCommonPassword(''); else changeLayer(selectedLayer, l => ({ ...l, password: '' })); } }}><RefreshCw size={14} />生成随机密码并显示</button>}<label className="compress-checkbox"><input type="checkbox" checked={!!layer?.encryptHeader} disabled={locked || layer?.format !== '7z' || passwordPolicy === 'none'} onChange={e => changeLayer(selectedLayer, l => ({ ...l, encryptHeader: e.target.checked }))} />本层 7z 加密文件名（须同时设置该层密码）</label><p className="field-hint">模板不保存密码；Web 密码只用于本次任务。ZIP 不支持文件名头加密。</p><div className="compress-two"><label className="compress-field">分卷大小（整数 MiB，0 = 不分卷）<input type="number" min="0" step="1" value={partMiB} disabled={locked} onChange={e => setPartMiB(Number(e.target.value))} /></label>{mode === 'desktop' && <label className="compress-field">输出目录<button className="button secondary small" disabled={locked} onClick={() => void bridge.pickDirectory().then(path => { if (typeof path === 'string') setOutput(path); }).catch(e => setError(message(e)))}><Folder size={15} />{output ? '更换目录' : '选择目录'}</button><small title={output}>{output}</small></label>}</div><label className="compress-checkbox"><input type="checkbox" checked={retainIntermediates} disabled={locked} onChange={e => setRetainIntermediates(e.target.checked)} />保留中间层归档作为附加交付物</label><p className="field-hint">分卷是对最终归档的物理字节切分，输出 .001 等卷及 .qesplit.json 清单，不是 ZIP 原生分卷。</p></section>
    <section className="card compress-card"><div className="section-heading"><span className="step">04</span><h2>结构模板</h2></div><div className="compress-toolbar"><input aria-label="模板名称" placeholder="命名模板" value={templateName} disabled={locked} onChange={e => setTemplateName(e.target.value)} /><button className="button secondary small" disabled={locked} onClick={saveTemplate}>保存模板</button><button className="button secondary small" disabled={locked} onClick={() => downloadJson('quickextract-template.json', template())}>导出 JSON</button><input className="visually-hidden" ref={templateInput} type="file" accept=".json,application/json" onChange={e => void importTemplate(e)} /><button className="button secondary small" disabled={locked} onClick={() => templateInput.current?.click()}>导入 JSON</button></div>{savedTemplates.map((item, i) => <div className="compress-source" key={`${item.projects[0]?.name}-${i}`}><FileArchive size={16} /><div><strong>{item.projects[0]?.name || '模板'}</strong><small>{item.projects.length} 项目 · 不含密码与本机路径</small></div><button className="button secondary small" disabled={locked} onClick={() => { try { applyTemplate(item); } catch (e) { setError(message(e)); } }}>加载</button><button className="compress-icon" disabled={locked} onClick={() => { const next = savedTemplates.filter((_, index) => index !== i); setSavedTemplates(next); try { localStorage.setItem('quickextract-compress-templates-v1', JSON.stringify(next)); } catch { /* storage unavailable */ } }} title="删除模板"><Trash2 size={15} /></button></div>)}<p className="field-hint">导入后必须重新绑定素材与密码，不会静默恢复旧路径或口令。</p></section>
    {error && <div className="error-banner" role="alert">{error}<button className="compress-icon" onClick={() => setError('')}>×</button></div>}</div>
    <div className="results-column"><section className="card compress-card compress-preview"><div className="result-heading"><h2>实时压缩树</h2><span className="status-pill">{project?.layers.length || 0} 层</span></div><p className="field-hint">{submission === 'merge' ? '合并所有项目为同一条链' : `当前项目：${project?.name}`} · 最内层 → 最外层</p><div className="compress-preview-list">{preview.map((item, index) => <div className={`compress-preview-layer ${selectedLayer === index ? 'selected' : ''}`} key={index} onClick={() => setSelectedLayer(index)}><div><span>L{index + 1}</span><strong>{item.name}</strong><small>{project.layers[index].format.toUpperCase()}</small></div>{item.entries.map((entry, i) => <p key={i}>{entry}</p>)}{!item.entries.length && <p>空层 · 请添加素材</p>}</div>)}</div><div className="compress-summary"><span>素材 {sources.length} · 项目 {projects.length}</span><span>预计源文件 {sources.reduce((sum, source) => sum + source.files.length, 0)} 个 · {fileSize(sources.reduce((sum, source) => sum + source.files.reduce((n, file) => n + file.size, 0), 0))}</span><span>目标 {mode === 'desktop' ? output || '未选择' : '浏览器下载 / 授权输出目录'}</span><span>分卷 {partMiB ? `约 ${partMiB} MiB/卷（数量以完成后为准）` : '关闭'} · {retainIntermediates ? '保留中间层' : '仅交付最外层'}</span></div></section>
    <section className="card result-card"><div className="result-heading"><h2>任务进度</h2><span className={`status-pill ${active ? 'live' : task && successful.has(task.status) ? 'success' : ''}`}>{busy ? '正在创建' : statusText(task)}</span></div>{task ? <div className="compress-task"><p>{task.message || (task.report?.message as string | undefined) || (task.status === 'failed' ? task.error || '处理失败' : '正在处理…')}</p>{typeof task.progress === 'number' && <progress value={task.progress <= 1 ? task.progress * 100 : task.progress} max="100" />}{typeof task.current_file === 'string' && <small>{task.current_file}</small>}{task.report?.error_code && <p className="warning-note">{task.report.error_code as string}</p>}{active && <button className="button secondary full" onClick={() => void cancel()}><Square size={14} />取消任务</button>}{mode === 'desktop' && successful.has(task.status) && <p className="field-hint">结果保存在：{output}</p>}{mode === 'web' && successful.has(task.status) && <CompressDownloads task={task} />}</div> : <div className="empty-result"><Layers3 size={40} /><h3>完成配置后即可开始</h3><p>这里显示各层与分卷进度、结果及下载入口。</p></div>}</section></div></div><div className="start-row sticky-start"><span><ShieldCheck size={15} />{mode === 'desktop' ? '本机生成归档' : '上传至本地服务处理'}</span><button className="button primary start-button" disabled={locked} onClick={() => void start()}>{busy ? '正在创建…' : active ? '正在处理…' : '开始多层压缩'}</button></div></>;
}

function CompressDownloads({ task }: { task: TaskSnapshot }) {
  const [files, setFiles] = useState<{ index: number; path: string; size: number }[]>(() => reportFiles(task));
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [root, setRoot] = useState<FileSystemDirectoryHandle | null>(null);
  useEffect(() => {
    let stale = false;
    void fetch(`/api/tasks/${encodeURIComponent(task.id)}/files`).then(async response => { if (!response.ok) throw new Error(`获取产物清单失败（${response.status}）`); return response.json() as Promise<{ files: typeof files }> }).then(value => { if (!stale && Array.isArray(value.files)) setFiles(value.files); }).catch(e => { if (!stale) setError(message(e)); });
    return () => { stale = true; };
  }, [task.id]);
  async function choose() { try { const picker = (window as Window & { showDirectoryPicker?: () => Promise<FileSystemDirectoryHandle> }).showDirectoryPicker; if (!picker) throw new Error('浏览器不支持授权本地目录，请逐卷下载。'); setRoot(await picker()); } catch (e) { setError(message(e)); } }
  async function saveAll() {
    if (!root) return;
    setSaving(true); setError('');
    try {
      for (const info of files) {
        const path = info.path.split('/');
        if (!path.length || path.some(piece => !safeName(piece))) throw new Error('服务端产物名称不安全。');
        let parent = root;
        for (const segment of path.slice(0, -1)) parent = await parent.getDirectoryHandle(segment, { create: true });
        try { await parent.getFileHandle(path.at(-1)!); throw new Error(`文件已存在，不会覆盖：${info.path}`); } catch (e) { if (!(e instanceof DOMException && e.name === 'NotFoundError')) throw e; }
        const response = await fetch(`/api/tasks/${encodeURIComponent(task.id)}/files/${info.index}`);
        if (!response.ok || !response.body) throw new Error(`下载 ${info.path} 失败（${response.status}）`);
        const handle = await parent.getFileHandle(path.at(-1)!, { create: true });
        const writer = await handle.createWritable(); let read = 0;
        try { const reader = response.body.getReader(); for (;;) { const { done, value } = await reader.read(); if (done) break; await writer.write(value); read += value.length; } if (read !== info.size) throw new Error(`${info.path} 长度校验失败`); await writer.close(); }
        catch (e) { await writer.abort().catch(() => undefined); await parent.removeEntry(path.at(-1)!).catch(() => undefined); throw e; }
      }
    } catch (e) { setError(message(e)); } finally { setSaving(false); }
  }
  return <div className="compress-downloads"><h3>已验证产物 · {files.length} 个文件</h3><p className="field-hint">分卷请连同 .qesplit.json 清单全部保存到同一文件夹；浏览器多文件下载可能需逐一授权。</p>{files.map(info => <a className="button secondary small" key={info.index} href={`/api/tasks/${encodeURIComponent(task.id)}/files/${info.index}`} download={info.path.split('/').at(-1)}><ArrowDownToLine size={14} />{info.path} · {fileSize(info.size)}</a>)}<div className="compress-toolbar"><button className="button secondary small" onClick={() => void choose()}><Folder size={14} />{root ? `已授权 ${root.name}` : '授权输出文件夹'}</button><button className="button primary small" disabled={!root || !files.length || saving} onClick={() => void saveAll()}>{saving ? '正在保存…' : '逐卷保存到授权目录'}</button></div>{error && <p className="warning-note" role="alert">{error}</p>}</div>;
}
