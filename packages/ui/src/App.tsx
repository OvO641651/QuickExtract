import { useEffect, useMemo, useRef, useState, type DragEvent, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { listen } from '@tauri-apps/api/event';
import { Archive, ArrowDownToLine, ArrowRight, Check, CheckCircle2, ChevronDown, CircleHelp, Clock3, FileArchive, FileText, Folder, FolderOpen, HardDrive, Layers3, LoaderCircle, LockKeyhole, Play, Plus, Settings2, ShieldCheck, Square, Upload, X, XCircle, Zap, Trash2, Replace, FolderTree, FolderInput } from 'lucide-react';
import { createBridge, type Mode, type OutputProbe, type TaskConfig, type TaskIssue, type TaskSnapshot, type VaultList } from './bridge';
import { collectDrop } from './webFiles';
import { WebOutput } from './WebTools';
import { BatchWorkspace } from './BatchWorkspace';
import { CachePathSelector, cacheSettings, validCacheSettings } from './CachePathSelector';
import { CacheManager } from './CacheManager';
import { VolumeResults, VolumeSettings } from './VolumeSettings';
import { LayerPasswordEditor } from './LayerPasswordEditor';
import { Switch } from './Switch';
import { OrganizeWorkspace } from './OrganizeWorkspace';
import { GuidePage } from './GuidePage';
import { VaultPage } from './VaultPage';
import { CompressPage } from './CompressPage';
import uiPackage from '../package.json';

const terminal = new Set(['completed', 'complete', 'succeeded', 'success', 'failed', 'cancelled', 'canceled']);
const statusLabels: Record<string, string> = { queued: '等待处理', cancelling: '正在取消', running: '正在解压', scanning: '正在扫描', extracting: '正在解压', completed: '解压完成', complete: '解压完成', succeeded: '解压完成', success: '解压完成', failed: '处理失败', cancelled: '已取消', canceled: '已取消' };
const initialConfig: TaskConfig = { input_dir: '', output_dir: '', password: '', overwrite: false, delete_source: false, media_only: true, engine: 'auto', media: 'all', max_depth: 20, max_files: 100000, max_bytes: 20 * 1024 ** 3, nested_min_bytes: 0, compact_dirs: false, create_result_folder: false, direct_output: false, output_mode: 'archive_name', temp_mode: 'auto', temp_dir: '', reserve_system_gib: 3, reserve_other_gib: 2, volume_enabled: true, volume_cross_dirs: true };
const preferenceKey = 'quickextract-task-preferences-v1';
const preferenceBooleans = ['media_only', 'compact_dirs', 'create_result_folder', 'direct_output'] as const;
function loadPreferences(): TaskConfig {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(preferenceKey) || '{}');
    if (!stored || typeof stored !== 'object' || Array.isArray(stored)) return { ...initialConfig };
    const values = stored as Record<string, unknown>;
    const config = { ...initialConfig };
    for (const key of preferenceBooleans) if (typeof values[key] === 'boolean') config[key] = values[key];
    if (values.media === 'all' || values.media === 'image' || values.media === 'video') config.media = values.media;
    if (values.output_mode === 'archive_name' || values.output_mode === 'leaf_directory' || values.output_mode === 'direct') config.output_mode = values.output_mode;
    else config.output_mode = config.direct_output ? 'direct' : 'archive_name';
    for (const key of ['max_depth', 'max_files', 'max_bytes'] as const) if (typeof values[key] === 'number' && Number.isFinite(values[key]) && values[key] > 0) config[key] = values[key];
    if (typeof values.nested_min_bytes === 'number' && Number.isFinite(values.nested_min_bytes) && values.nested_min_bytes >= 0) config.nested_min_bytes = values.nested_min_bytes;
    if (['auto', 'output', 'input', 'app', 'system', 'custom'].includes(String(values.temp_mode))) config.temp_mode = values.temp_mode as TaskConfig['temp_mode'];
    if (typeof values.temp_dir === 'string') config.temp_dir = values.temp_dir;
    for (const key of ['reserve_system_gib', 'reserve_other_gib'] as const) if (typeof values[key] === 'number' && Number.isFinite(values[key]) && values[key] >= 0) config[key] = values[key];
    return config;
  } catch { return { ...initialConfig }; }
}
function previewRoot(config: TaskConfig, mode: Mode): string {
  const raw = mode === 'desktop' ? config.output_dir.trim() : '所选下载或授权目录';
  const driveRoot = /^[A-Za-z]:[\\/]?$/.test(raw);
  const base = driveRoot ? `${raw[0]}:\\` : raw.replace(/[\\/]+$/, '') || '所选输出目录';
  if (!config.create_result_folder) return base;
  return `${base}${base.endsWith('\\') || base.endsWith('/') ? '' : mode === 'desktop' ? '\\' : '/'}解压结果`;
}
function size(bytes: number) { return bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1)} GB` : bytes >= 1024 ** 2 ? `${(bytes / 1024 ** 2).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`; }
function errorText(error: unknown) { return error instanceof Error ? error.message : String(error); }
const issueDescriptions: Record<string, string> = {
  PASSWORD_REQUIRED: '压缩包需要密码。请输入密码后重试。',
  WRONG_PASSWORD: '密码不正确。请核对大小写及开头、结尾的空格，修改密码后重试。',
  DECRYPTION_FAILED: '解密失败。请核对密码大小写和空格，并检查压缩包是否损坏。',
  NESTED_PASSWORD_ERROR: '内层压缩包密码不匹配。请确认各层密码后重试。',
  ARCHIVE_CORRUPTED: '压缩包已损坏或内容不完整，请重新获取原文件。',
  UNSUPPORTED_FORMAT: '压缩格式暂不支持，请换用受支持的压缩包。',
  ACCESS_DENIED: '访问被拒绝。请检查文件或目录权限。',
  LOW_INTEGRITY: '当前便携版运行环境受限。请将便携版解包到普通独立目录后运行，不建议使用管理员模式或修改目录权限。',
  DISK_FULL: '磁盘空间不足。请释放空间后重试。',
  CACHE_DISK_FULL: '临时缓存盘空间不足。请更换缓存位置或清理缓存后重试。',
  OUTPUT_DISK_FULL: '输出盘空间不足。请更换输出目录或释放空间后重试。',
  PATH_TOO_LONG: '文件路径过长。请缩短目录或文件名后重试。',
  FILE_IN_USE: '文件正被其他程序占用。请关闭占用程序后重试。',
  ENGINE_MISSING: '缺少所需解压引擎。请安装或配置对应引擎后重试。',
  RESOURCE_LIMIT: '处理达到资源上限。请调整高级选项中的限制后重试。',
  VOLUME_FIRST_MISSING: '分卷缺少首卷。请补选首卷后重试。',
  VOLUME_MISSING: '分卷不完整。请查看缺失卷号并补充对应文件后重试。',
  VOLUME_AMBIGUOUS: '找到多个分卷候选。请指定首选候选文件后重试。',
  VOLUME_UNSUPPORTED: '不支持此分卷格式。请确认卷组类型与文件完整性。',
  VOLUME_DUPLICATE: '找到重复分卷。请指定首选候选文件后重试。',
  VOLUME_CONFLICT: '分卷候选存在冲突。请指定首选文件或更换搜索目录。',
  VOLUME_INVALID: '分卷组无效。请核对分卷与清单后重试。',
  VOLUME_CORRUPTED: '分卷损坏。请重新取得对应分卷后重试。',
  PART_MISSING: '清单分卷不完整。请按卷号补选对应文件后重试。',
  PART_MIXED: '清单分卷与该组不匹配。请更换冲突分卷后重试。',
  PART_DUPLICATE: '发现额外重复分卷。请排除重复文件后重试。',
  PART_CORRUPTED: '分卷内容不完整。请重新取得对应文件后重试。',
  SPLIT_MANIFEST_INVALID: '分卷清单无效。请核对清单与文件后重试。',
  UNKNOWN_ERROR: '处理失败。请查看问题清单或处理日志。'
};
const passwordIssues = new Set(['PASSWORD_REQUIRED', 'WRONG_PASSWORD', 'DECRYPTION_FAILED', 'NESTED_PASSWORD_ERROR']);
const outputIssues = new Set(['ACCESS_DENIED', 'LOW_INTEGRITY', 'OUTPUT_DISK_FULL', 'DISK_FULL', 'PATH_TOO_LONG', 'FILE_IN_USE']);
const cacheIssues = new Set(['CACHE_DISK_FULL']);
function taskIssues(task: TaskSnapshot | null): TaskIssue[] {
  if (!task?.report) return [];
  const issues = Array.isArray(task.report.issues) ? task.report.issues.filter((item): item is TaskIssue => !!item && typeof item === 'object') : [];
  const failures = Array.isArray(task.report.failures) ? task.report.failures.map(item => typeof item === 'string' ? { message: item } : item).filter((item): item is TaskIssue => !!item && typeof item === 'object') : [];
  return issues.length ? issues : failures;
}
function issueCode(task: TaskSnapshot | null): string {
  const code = [task?.report?.error_code, task?.error_code, ...taskIssues(task).map(issue => issue.code)].find((value): value is string => typeof value === 'string' && value in issueDescriptions);
  return code || 'UNKNOWN_ERROR';
}
function issueMessage(task: TaskSnapshot | null): string {
  if (!task) return '';
  const code = issueCode(task);
  if (code !== 'UNKNOWN_ERROR') return issueDescriptions[code];
  const volumeCode = [task.report?.error_code, task.error_code, ...taskIssues(task).map(issue => issue.code)].find(value => typeof value === 'string' && value.startsWith('VOLUME_'));
  if (volumeCode) return `${volumeCode}：请根据结果中的具体卷号或候选路径补充分卷后重试。`;
  const raw = (typeof task.report?.message === 'string' && task.report.message) || task.error || task.message || '';
  if (/CACHE_DISK_FULL|(?:缓存).*(?:不足|full)/i.test(raw)) return issueDescriptions.CACHE_DISK_FULL;
  if (/OUTPUT_DISK_FULL|(?:输出).*(?:不足|full)/i.test(raw)) return issueDescriptions.OUTPUT_DISK_FULL;
  return raw || issueDescriptions.UNKNOWN_ERROR;
}
function historySnapshot(task: TaskSnapshot, password = ''): TaskSnapshot {
  // Never retain credentials or raw backend diagnostics in session history.
  const redact = (value?: string) => password && value ? value.split(password).join('***') : value;
  return { id: task.id, status: task.status, outcome: task.outcome, error: redact(task.error), message: redact(task.message), report: { outcome: task.report?.outcome, files_written: metric(task, 'files_written'), error_code: task.report?.error_code, message: redact(task.report?.message), issues: taskIssues(task).map(issue => ({ ...issue, source: redact(issue.source), message: redact(issue.message) })) } };
}
function isPartial(task: TaskSnapshot | null) { return !!task && terminal.has(task.status) && metric(task, 'files_written', 'extracted_files', 'files') > 0 && (task.report?.outcome === 'partial' || task.outcome === 'partial' || task.status === 'failed' || taskIssues(task).length > 0); }
function resultLabel(task: TaskSnapshot | null) {
  if (!task) return '等待开始';
  if (!terminal.has(task.status)) return statusLabels[task.status] || task.status;
  if (isPartial(task)) return '部分完成';
  const outcome = task.report?.outcome || task.outcome;
  if (outcome === 'no_archives') return '未发现压缩包';
  if (outcome === 'filtered') return '没有符合条件的文件';
  if (outcome === 'skipped') return '文件均已跳过';
  if (['completed', 'complete', 'succeeded', 'success'].includes(task.status) && metric(task, 'files_written', 'extracted_files', 'files') === 0) return '未生成输出文件';
  return statusLabels[task.status] || task.status;
}
function metric(task: TaskSnapshot | null, ...keys: string[]) {
  for (const source of [task?.report, task]) for (const key of keys) if (typeof source?.[key] === 'number') return source[key] as number;
  if (keys.includes('files_written') && Array.isArray(task?.report?.outputs)) return task.report.outputs.length;
  if (keys.includes('failures') && Array.isArray(task?.report?.failures)) return task.report.failures.length;
  if (keys.includes('failures') && (task?.status === 'failed' || task?.report?.error)) return 1;
  return 0;
}
export function App({ mode }: { mode: Mode }) {
  const bridge = useMemo(() => createBridge(mode), [mode]);
  const [config, setConfig] = useState<TaskConfig>(loadPreferences);
  function selectOutputMode(mode: NonNullable<TaskConfig['output_mode']>) {
    setConfig(old => ({ ...old, output_mode: mode, direct_output: mode === 'direct' }));
  }
  const [confirmDelete, setConfirmDelete] = useState(false);
  const startGuard = useRef(false);
  useEffect(() => {
    try {
      const { media_only, media, compact_dirs, create_result_folder, direct_output, output_mode, max_depth, max_files, max_bytes, nested_min_bytes, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib } = config;
      localStorage.setItem(preferenceKey, JSON.stringify({ media_only, media, compact_dirs, create_result_folder, direct_output, output_mode, max_depth, max_files, max_bytes, nested_min_bytes, ...(mode === 'desktop' ? { temp_mode, temp_dir, reserve_system_gib, reserve_other_gib } : {}) }));
    } catch { /* Storage can be disabled; task options still work for this session. */ }
  }, [config]);
  const [files, setFiles] = useState<File[]>([]);
  const [task, setTask] = useState<TaskSnapshot | null>(null);
  const [history, setHistory] = useState<TaskSnapshot[]>([]);
  const [page, setPage] = useState<'task' | 'compress' | 'history' | 'help' | 'organize' | 'vault'>('task');
  const [compressionActive, setCompressionActive] = useState(false);
  const [layerPasswords, setLayerPasswords] = useState<string[]>([]);
  const [layerFallback, setLayerFallback] = useState<'global' | 'none'>('global');
  const [batchMode, setBatchMode] = useState(false);
  const [batchBusy, setBatchBusy] = useState(false);
  const [vault, setVault] = useState<VaultList | null>(null);
  const [selectedPassword, setSelectedPassword] = useState<string | null>(null);
  const [vaultError, setVaultError] = useState('');
  const [vaultOpen, setVaultOpen] = useState(false);
  const [vaultFiltering, setVaultFiltering] = useState(false);
  const [vaultHighlight, setVaultHighlight] = useState(0);
  const [showWebPassword, setShowWebPassword] = useState(false);
  const [saveDialog, setSaveDialog] = useState<'manual' | 'task' | null>(null);
  const [outputCheck, setOutputCheck] = useState<OutputProbe | null>(null);
  const [cachePanelKey, setCachePanelKey] = useState(0);
  const [showCacheManager, setShowCacheManager] = useState(false);
  const [cacheResidual, setCacheResidual] = useState(0);
  useEffect(() => { if (mode !== 'desktop') return; let alive = true; void bridge.desktopClosePreference().then(value => { if (alive) setDesktopClosePreference(value); }).catch(() => {}); return () => { alive = false; }; }, [bridge, mode]);
  useEffect(() => { if (mode !== 'desktop') return; let alive = true; void bridge.cacheList().then(entries => { if (alive) setCacheResidual(entries.filter(item => item.status === 'pending' || item.status === 'legacy').length); }).catch(() => {}); return () => { alive = false; }; }, [bridge, mode, cachePanelKey]);
  const [checkingOutput, setCheckingOutput] = useState(false);
  const [showDetails, setShowDetails] = useState(false);
  const [askSave, setAskSave] = useState(false);
  const rememberedTask = useRef<string | null>(null);
  const submittedPassword = useRef<{ password: string; selectedId: string | null } | null>(null);
  const vaultListSequence = useRef(0);
  const passwordSequence = useRef(0);
  const selectedPasswordRef = useRef<string | null>(null);
  const pendingPasswordRef = useRef<string | null>(null);
  const latestVaultRef = useRef<VaultList | null>(null);
  const [busy, setBusy] = useState(false);
  const [organizing, setOrganizing] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState('');
  const [pollError, setPollError] = useState('');
  const [dragging, setDragging] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const passwordRef = useRef<HTMLInputElement>(null);
  const [vaultPosition, setVaultPosition] = useState<{ top: number; left: number; width: number; maxHeight: number }>({ top: 0, left: 0, width: 280, maxHeight: 240 });
  const [desktopClosePreference, setDesktopClosePreference] = useState<'ask' | 'hide' | 'quit'>('ask');
  const [desktopTrayAvailable, setDesktopTrayAvailable] = useState(false);
  useEffect(() => { if (mode !== 'desktop') return; let alive = true; void bridge.desktopTrayAvailable().then(value => { if (alive) setDesktopTrayAvailable(value); }).catch(() => {}); return () => { alive = false; }; }, [bridge, mode]);
  const [closeDialog, setCloseDialog] = useState(false);
  const [rememberCloseChoice, setRememberCloseChoice] = useState(true);
  const [quitDialog, setQuitDialog] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const folderRef = useRef<HTMLInputElement>(null);
  const active = !!task && !terminal.has(task.status);
  const locked = active || busy || organizing || batchBusy || compressionActive;
  useEffect(() => {
    if (mode !== 'desktop') return;
    let disposed = false;
    const listeners: (() => void)[] = [];
    void listen('desktop-close-requested', () => {
      if (desktopClosePreference === 'quit') { if (locked) setQuitDialog(true); else void bridge.desktopExitAction('wait').catch(e => setError(errorText(e))); }
      else if (locked && !desktopTrayAvailable) setQuitDialog(true);
      else setCloseDialog(true);
    }).then(fn => { if (disposed) fn(); else listeners.push(fn); });
    void listen('desktop-quit-requested', () => {
      if (locked) setQuitDialog(true);
      else void bridge.desktopExitAction('wait').catch(e => setError(errorText(e)));
    }).then(fn => { if (disposed) fn(); else listeners.push(fn); });
    return () => { disposed = true; listeners.forEach(fn => fn()); };
  }, [bridge, mode, desktopClosePreference, locked, desktopTrayAvailable]);
  const complete = !!task && ['completed', 'complete', 'succeeded', 'success'].includes(task.status);
  async function closeChoice(action: 'keep' | 'hide' | 'wait' | 'cancel') {
    try {
      if (action === 'hide' && rememberCloseChoice && closeDialog) {
        await bridge.setDesktopClosePreference('hide'); setDesktopClosePreference('hide');
      }
      if (action === 'wait' && rememberCloseChoice && closeDialog) {
        await bridge.setDesktopClosePreference('quit'); setDesktopClosePreference('quit');
      }
      setCloseDialog(false); setQuitDialog(false);
      await bridge.desktopExitAction(action === 'cancel' ? 'cancel' : action === 'hide' ? 'hide' : action === 'keep' ? 'keep' : 'wait');
    } catch (e) { setError(`关闭操作失败：${errorText(e)}`); }
  }
  const outcome = typeof task?.report?.outcome === 'string' ? task.report.outcome : task?.outcome;
  const outputs = metric(task, 'files_written', 'extracted_files', 'files');
  const hasOutput = outputs > 0;
  const partial = isPartial(task);
  const failed = !!task && (task.status === 'failed' || (terminal.has(task.status) && (outcome === 'partial' || taskIssues(task).length > 0)));
  const failureCode = issueCode(task);
  const needsPassword = failed && passwordIssues.has(failureCode);
  const needsOutput = failed && outputIssues.has(failureCode);
  const needsCache = failed && (cacheIssues.has(failureCode) || failureCode === 'UNKNOWN_ERROR' && /CACHE_DISK_FULL|(?:缓存).*(?:不足|full)/i.test(task?.error || task?.report?.message || ''));
  const volumeError = (code?: string) => !!code && (code.startsWith('VOLUME_') || code.startsWith('PART_') || code === 'SPLIT_MANIFEST_INVALID');
  const needsVolume = failed && (volumeError(failureCode) || volumeError(task?.error_code as string | undefined) || taskIssues(task).some(issue => volumeError(issue.code)) || !!task?.report?.volume_groups?.some(group => volumeError(group.code)));
  const resultText = resultLabel(task);
  const successOutput = complete && !partial && !['no_archives', 'filtered', 'skipped'].includes(outcome || '') && hasOutput;
  const downloadReady = (successOutput || partial) && hasOutput;
  const totalSize = files.reduce((sum, file) => sum + file.size, 0);
  const visibleVaultEntries = (vault?.entries || []).filter(entry => !vaultFiltering || entry.password.toLocaleLowerCase().includes(config.password.toLocaleLowerCase()));
  useEffect(() => { folderRef.current?.setAttribute('webkitdirectory', ''); }, [page]);
  useEffect(() => {
    if (!vaultOpen) return;
    const place = () => {
      const rect = passwordRef.current?.closest('.password-input')?.getBoundingClientRect();
      if (!rect) return;
      const below = window.innerHeight - rect.bottom - 16;
      const above = rect.top - 16;
      const belowSelected = below >= 120 || below >= above;
      const maxHeight = Math.max(80, Math.min(260, belowSelected ? below : above));
      const top = belowSelected ? rect.bottom + 8 : Math.max(8, rect.top - maxHeight - 8);
      setVaultPosition({ top, left: Math.max(8, Math.min(rect.left, window.innerWidth - rect.width - 8)), width: Math.min(rect.width, window.innerWidth - 16), maxHeight });
    };
    place();
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, true);
    const onEscape = (event: KeyboardEvent) => { if (event.key === 'Escape') setVaultOpen(false); };
    document.addEventListener('keydown', onEscape);
    const onOutside = (event: PointerEvent) => {
      if (!(event.target as Element)?.closest('.options-card .password-input, .options-card .vault-combo')) { setVaultOpen(false); setVaultFiltering(false); }
    };
    document.addEventListener('pointerdown', onOutside);
    return () => { document.removeEventListener('pointerdown', onOutside); document.removeEventListener('keydown', onEscape); window.removeEventListener('resize', place); window.removeEventListener('scroll', place, true); };
  }, [vaultOpen]);
  useEffect(() => { if (task && terminal.has(task.status)) setShowDetails(task.status === 'failed' || task.report?.outcome === 'partial' || taskIssues(task).length > 0); }, [task?.id, task?.status]);
  function applyVaultList(list: VaultList, sequence: number) {
    if (sequence !== vaultListSequence.current) return;
    latestVaultRef.current = list;
    setVault(list);
    if (pendingPasswordRef.current && !list.entries.some(entry => entry.id === pendingPasswordRef.current)) {
      pendingPasswordRef.current = null;
      passwordSequence.current++;
    }
    const selectedId = selectedPasswordRef.current;
    if (selectedId && !list.entries.some(entry => entry.id === selectedId)) {
      passwordSequence.current++;
      selectedPasswordRef.current = null;
      setSelectedPassword(null);
      setConfig(old => ({ ...old, password: '' }));
    } else if (selectedId) {
      // Refresh the selected password from the same list snapshot after edits.
      const password = list.entries.find(entry => entry.id === selectedId)!.password;
      setConfig(old => ({ ...old, password }));
    }
  }
  async function refreshVault() {
    const sequence = ++vaultListSequence.current;
    try { applyVaultList(await bridge.vaultList(), sequence); setVaultError(''); }
    catch (e) { if (sequence === vaultListSequence.current) setVaultError(errorText(e)); }
  }
  useEffect(() => {
    if (mode !== 'desktop') return;
    let disposed = false;
    const unlisten = listen('vault-changed', () => { if (!disposed) void refreshVault(); });
    // Initial refresh owns the autofill only if no newer vault event, manual edit or selection intervenes.
    const sequence = ++vaultListSequence.current;
    const passwordRequest = passwordSequence.current;
    void bridge.vaultList().then(list => {
      if (disposed || sequence !== vaultListSequence.current) return;
      applyVaultList(list, sequence);
      if (list.auto_fill && list.last_id && list.entries.some(entry => entry.id === list.last_id) && !selectedPasswordRef.current && passwordRequest === passwordSequence.current) {
        if (disposed || sequence !== vaultListSequence.current || passwordRequest !== passwordSequence.current || selectedPasswordRef.current) return;
        selectedPasswordRef.current = list.last_id;
        setConfig(old => ({ ...old, password: list.entries.find(entry => entry.id === list.last_id)!.password }));
        setSelectedPassword(list.last_id);
      }
    }).catch(e => { if (!disposed && sequence === vaultListSequence.current) setVaultError(errorText(e)); });
    return () => { disposed = true; vaultListSequence.current++; passwordSequence.current++; void unlisten.then(stop => stop()); };
  }, [bridge, mode]);
  useEffect(() => {
    if (mode !== 'desktop' || !task || !terminal.has(task.status) || rememberedTask.current === task.id) return;
    rememberedTask.current = task.id;
    const submitted = submittedPassword.current;
    if (!['completed', 'complete', 'succeeded', 'success'].includes(task.status) || task.report?.outcome === 'partial' || task.outcome === 'partial' || task.report?.password_verified !== true || metric(task, 'files_written') <= 0 || !submitted?.password) return;
    if (submitted.selectedId) void bridge.vaultUsed(submitted.selectedId).then(() => refreshVault()).catch(e => setVaultError(errorText(e)));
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
        if (terminal.has(next.status)) { setHistory(old => [historySnapshot(next, submittedPassword.current?.password), ...old.filter(item => item.id !== next.id)].slice(0, 30)); setCancelling(false); setCachePanelKey(value => value + 1); return; }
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
  function navigate(next: typeof page) { if (!organizing && !compressionActive && !(batchBusy && next === 'compress')) setPage(next); }
  function update<K extends keyof TaskConfig>(key: K, value: TaskConfig[K]) {
    if (key === 'delete_source') setConfirmDelete(false);
    if (key === 'password') { passwordSequence.current++; pendingPasswordRef.current = null; selectedPasswordRef.current = null; setSelectedPassword(null); }
    if (key === 'output_dir') setOutputCheck(null);
    setConfig(old => ({ ...old, [key]: value, ...(key === 'delete_source' && !value ? { volume_delete_confirmed: false } : {}) }));
  }
  function selectPassword(id: string) {
    const entry = latestVaultRef.current?.entries.find(item => item.id === id);
    if (!entry) return;
    passwordSequence.current++;
    selectedPasswordRef.current = id;
    setConfig(old => ({ ...old, password: entry.password })); setSelectedPassword(id); setVaultOpen(false); setVaultFiltering(false); setVaultHighlight(0); setVaultError('');
  }
  function editPassword() {
    setPage('task'); setVaultOpen(false);
    passwordRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    passwordRef.current?.focus(); passwordRef.current?.select();
  }
  function passwordKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (mode !== 'desktop' || event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.key === 'Escape') { if (vaultOpen) { event.preventDefault(); setVaultOpen(false); setVaultFiltering(false); } return; }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp' && event.key !== 'Enter') return;
    if (!vaultOpen && event.key !== 'Enter') { event.preventDefault(); setVaultFiltering(false); setVaultHighlight(0); setVaultOpen(true); return; }
    if (!vaultOpen || !visibleVaultEntries.length) return;
    event.preventDefault();
    if (event.key === 'Enter') selectPassword(visibleVaultEntries[Math.min(vaultHighlight, visibleVaultEntries.length - 1)].id);
    else setVaultHighlight(old => (old + (event.key === 'ArrowDown' ? 1 : -1) + visibleVaultEntries.length) % visibleVaultEntries.length);
  }
  async function savePassword(source: 'manual' | 'task') {
    const password = source === 'task' ? submittedPassword.current?.password : config.password;
    if (!password) { setVaultError('请先输入密码。'); return; }
    try {
      const id = await bridge.vaultSave({ label: '', password });
      if (source === 'manual') { selectedPasswordRef.current = id; passwordSequence.current++; setSelectedPassword(id); }
      await refreshVault(); setVaultError(''); setAskSave(false); setSaveDialog(null);
    } catch (e) { setVaultError(errorText(e)); }
  }
  async function probeOutput() {
    if (mode !== 'desktop' || !config.output_dir.trim()) { setOutputCheck({ ok: false, error: '请先选择输出目录。' }); return; }
    setCheckingOutput(true); setOutputCheck(null);
    try { setOutputCheck(await bridge.probeOutput(config.output_dir)); }
    catch (e) { setOutputCheck({ ok: false, error: errorText(e) }); }
    finally { setCheckingOutput(false); }
  }
  function addFiles(incoming: File[]) {
    if (locked) return;
    setFiles(old => [...new Map([...old, ...incoming].map(file => [`${file.webkitRelativePath || file.name}:${file.size}:${file.lastModified}`, file])).values()]);
    setError('');
  }
  function addFromInput(input: HTMLInputElement) {
    // Snapshot the live FileList before clearing the input; some browsers invalidate it.
    const selected = Array.from(input.files || []);
    addFiles(selected);
    input.value = '';
  }
  async function pick(key: 'input_dir' | 'output_dir') {
    try { const path = await bridge.pickDirectory(); if (typeof path === 'string') update(key, path); } catch (e) { setError(errorText(e)); }
  }
  async function start() {
    if (startGuard.current || locked || compressionActive || checkingOutput || confirmDelete || saveDialog || askSave || document.querySelector('[role="dialog"]')) return;
    startGuard.current = true;
    try {
    setError(''); setPollError('');
    if (mode === 'desktop' && (!config.input_dir.trim() || !config.output_dir.trim())) { setError('请先选择输入目录和输出目录。'); return; }
    if (mode === 'web' && !files.length) { setError('请先添加需要解压的文件。'); return; }
    if (![config.max_depth, config.max_files, config.max_bytes].every(value => Number.isFinite(value) && value > 0)) { setError('请填写有效的资源限制，所有上限必须大于 0。'); return; }
    if (!Number.isFinite(config.nested_min_bytes) || config.nested_min_bytes < 0) { setError('内层归档探测阈值必须大于等于 0。'); return; }
    if (mode === 'desktop' && !validCacheSettings(config)) { setError('自定义临时目录不能为空。'); return; }
    if (mode === 'desktop' && (![config.reserve_system_gib, config.reserve_other_gib].every(value => Number.isFinite(value) && value >= 0))) { setError('缓存磁盘预留量必须为有效的非负数。'); return; }
    if (mode === 'desktop') {
      try { const plan = await bridge.cachePlan(cacheSettings(config)); if (!plan.ok) { setError(plan.warning || '缓存或输出空间不足，请调整位置后重试。'); return; } }
      catch (e) { setError(`缓存容量检测失败：${errorText(e)}`); return; }
    }
    if (mode === 'desktop') {
      setCheckingOutput(true);
      try {
        const check = await bridge.probeOutput(config.output_dir);
        setOutputCheck(check);
        if (!check.ok) { setError(check.error || '输出目录不可用，请更换输出目录。'); return; }
      } catch (e) { setOutputCheck({ ok: false, error: errorText(e) }); setError(`无法检测输出目录：${errorText(e)}`); return; }
      finally { setCheckingOutput(false); }
    }
    if (mode === 'desktop' && config.delete_source && config.volume_delete_confirmed && !window.confirm('再次确认：跨目录分卷源文件在成功解压后会被删除，此操作不可撤销。')) return;
    submittedPassword.current = { password: config.password, selectedId: selectedPassword };
    setBusy(true); setElapsed(0); setTask(null); setAskSave(false); rememberedTask.current = null;
    try {
      const next = await bridge.start({ ...config, layer_passwords: layerPasswords, password: layerFallback === 'none' ? '' : config.password }, files); setTask(next); setCachePanelKey(value => value + 1);
      if (terminal.has(next.status)) setHistory(old => [historySnapshot(next, submittedPassword.current?.password), ...old].slice(0, 30));
    } catch (e) { setError(errorText(e)); } finally { setBusy(false); }
    } finally { startGuard.current = false; setConfig(old => old.volume_delete_confirmed ? { ...old, volume_delete_confirmed: false } : old); }
  }
  async function cancel() {
    if (!task || cancelling) return;
    setCancelling(true);
    try { await bridge.cancel(task.id); } catch (e) { setError(errorText(e)); setCancelling(false); }
  }
  async function drop(event: DragEvent) {
    event.preventDefault(); setDragging(false);
    if (locked) return;
    try { addFiles(await collectDrop(event.dataTransfer)); } catch (e) { setError(`无法读取拖放文件：${errorText(e)}`); }
  }
  useEffect(() => {
    const onShortcut = (event: KeyboardEvent) => {
      if (event.ctrlKey && event.key === 'Enter' && page === 'task' && !locked && !checkingOutput && !confirmDelete && !saveDialog && !askSave && !document.querySelector('[role="dialog"]')) {
        event.preventDefault(); void start();
      }
    };
    window.addEventListener('keydown', onShortcut);
    return () => window.removeEventListener('keydown', onShortcut);
  });
  function probeStepName(name: string) {
    return ({ path: '路径检查', file: '文件检查', directory: '目录检查', read_write: '读写检查', rename: '重命名检查', space: '空间检查', cleanup: '清理检查', token: '权限令牌检查', process_token: '工作进程权限' } as Record<string, string>)[name] || name;
  }
  async function copyProbe() {
    if (!outputCheck) return;
    const report = ['输出目录诊断', `目录：${config.output_dir}`, `结果：${outputCheck.ok ? '可用' : '不可用'}`, outputCheck.error ? `错误：${outputCheck.error}` : '', ...((outputCheck.steps || []).map(step => `${step.ok === null ? '·' : step.ok ? '✓' : '✗'} ${probeStepName(step.name)}：${step.detail}`))].filter(Boolean).join('\n');
    try { await navigator.clipboard.writeText(report); } catch (e) { setError(`复制诊断报告失败：${errorText(e)}`); }
  }
  const progress = task?.status === 'failed' && !hasOutput ? undefined : complete && hasOutput ? 100 : typeof task?.progress === 'number' ? Math.min(task?.status === 'failed' ? 99 : 100, Math.max(0, task.progress <= 1 ? task.progress * 100 : task.progress)) : undefined;
  if (mode === 'desktop' && new URLSearchParams(window.location.search).get('vault') === '1') return <VaultPage bridge={bridge} blocked={false} onChange={setVault} standalone />;
  return <div className="app-shell">
    <aside className="sidebar">
      <a className="brand" href="#" onClick={e => { e.preventDefault(); navigate('task'); }}><span className="brand-icon"><Archive size={24} /></span><span>轻解<small>QUICK EXTRACT</small></span></a>
      <div className="workspace-label">工作空间</div>
      <nav aria-label="主导航">
        <button className={page === 'task' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('task')}><Layers3 size={19} />批量解压{page === 'task' && <span className="nav-dot" />}</button>
        <button className={page === 'compress' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('compress')}><FileArchive size={19} />多层压缩{page === 'compress' && <span className="nav-dot" />}</button>
        <button className={page === 'history' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('history')}><Clock3 size={19} />本次任务记录{page === 'history' && <span className="nav-dot" />}{history.length > 0 && <span className="count">{history.length}</span>}</button>
        <button className={page === 'organize' ? 'nav-item selected' : 'nav-item'} disabled={organizing && page !== 'organize'} onClick={() => navigate('organize')}><FolderOpen size={19} />目录整理{page === 'organize' && <span className="nav-dot" />}</button>{mode === 'desktop' && <button className={page === 'vault' ? 'nav-item selected' : 'nav-item'} onClick={() => void bridge.openVaultWindow().catch(e => setVaultError(errorText(e)))}><LockKeyhole size={19} />密码管理</button>}
      </nav>
      <div className="sidebar-bottom"><div className="local-note"><ShieldCheck size={20} /><div>{mode === 'desktop' ? '文件留在你的设备' : '本地服务处理'}<p>{mode === 'desktop' ? '本机解压 · 无需上传' : '上传至当前连接的解压服务'}</p></div></div><button className={page === 'help' ? 'nav-item selected' : 'nav-item'} onClick={() => navigate('help')}><CircleHelp size={18} />使用指南{page === 'help' && <span className="nav-dot" />}<ArrowRight size={15} /></button><div className="version">轻解 <span>v{uiPackage.version} · {mode === 'desktop' ? '桌面版' : '网页版'}</span></div></div>
    </aside>
    <div className="main-shell"><header className="topbar"><div><span className="breadcrumb">工作空间</span><span className="slash">/</span>{page === 'task' ? '批量解压' : page === 'compress' ? '多层压缩' : page === 'history' ? '任务记录' : page === 'organize' ? '目录整理' : page === 'vault' ? '密码管理' : '使用指南'}</div><span className="environment"><span />{mode === 'desktop' ? '桌面工作空间' : '网页工作空间'}</span></header>
    <main>
      <div className="page-heading"><div className="eyebrow">LESS WAITING. MORE CREATING.</div><h1>{page === 'task' ? '解压，从此轻一点。' : page === 'compress' ? '层层打包，尽在掌握。' : page === 'history' ? '每一次处理，都有记录。' : page === 'organize' ? '整理目录，清清爽爽。' : page === 'vault' ? '密码管理，安全便捷。' : '把复杂的解压，交给轻解。'}</h1><p>{page === 'task' ? '识别隐藏压缩包，自动展开多层嵌套，让文件回到该在的地方。' : page === 'compress' ? '设计 1–20 层归档、虚拟树与物理分卷，按项目安全交付。' : page === 'history' ? '查看当前会话已结束的任务与处理结果。' : page === 'organize' ? '预览移动计划，确认后才修改文件。' : page === 'vault' ? '仅存储在本机安全密码库，不会上传至网页。' : '从添加文件到获取结果，只需要三个步骤。'}</p></div>
      {page === 'task' && <div className="batch-mode-switch"><Switch checked={batchMode} onChange={setBatchMode} disabled={locked || checkingOutput} label="多目录串行解压" /><span>多目录串行解压</span></div>}
      <div style={{ display: page === 'task' && batchMode ? 'block' : 'none' }}><BatchWorkspace enabled={page === 'task' && batchMode} mode={mode} bridge={bridge} config={config} globalLayers={layerPasswords} layerFallback={layerFallback} onLayerFallbackChange={setLayerFallback} onGlobalPasswordChange={value => update('password', value)} onGlobalLayersChange={setLayerPasswords} onConfigChange={setConfig} blocked={active || busy || organizing || compressionActive || checkingOutput} onActiveChange={setBatchBusy} /></div>
      {page === 'task' && !batchMode && <div className="content-grid"><div className="form-column">
        <section className="card source-card"><div className="section-heading"><span className="step">01</span><h2>{mode === 'desktop' ? '选择文件夹' : '添加待解压文件'}</h2><span className="section-caption">{mode === 'desktop' ? '本地处理' : '批量上传'}</span></div>
          {mode === 'web' ? <><input ref={inputRef} className="visually-hidden" type="file" multiple tabIndex={-1} onChange={e => addFromInput(e.currentTarget)} /><input ref={folderRef} className="visually-hidden" type="file" multiple tabIndex={-1} onChange={e => addFromInput(e.currentTarget)} /><div className={`dropzone ${dragging ? 'dragging' : ''}`} onDragOver={e => { e.preventDefault(); if (!locked) setDragging(true); }} onDragLeave={() => setDragging(false)} onDrop={drop}><div className="upload-symbol"><Upload size={27} /></div><h3>将文件拖到这里</h3><p>支持多文件选择，也可以添加整个文件夹</p><div className="upload-actions"><button className="button primary small" disabled={locked} onClick={() => inputRef.current?.click()}><Plus size={16} />选择文件</button><button className="button secondary small" disabled={locked} onClick={() => folderRef.current?.click()}><Folder size={16} />选择文件夹</button></div><span className="dropzone-foot">按文件内容识别压缩包，无需修改后缀</span></div>{files.length > 0 && <p role="status" className="selection-count">已选择 {files.length} 个文件，可继续添加或开始解压。</p>}{files.length > 0 && <div className="file-list"><div className="file-list-heading">已添加 {files.length} 个文件 <span>{size(totalSize)}<button disabled={locked} onClick={() => setFiles([])}>清空</button></span></div>{files.slice(0, 5).map((file, i) => <div className="file-row" key={`${file.name}-${i}`}><FileArchive size={18} /><span title={file.webkitRelativePath || file.name}>{file.webkitRelativePath || file.name}</span><small>{size(file.size)}</small><button className="icon-button" aria-label={`移除 ${file.name}`} disabled={locked} onClick={() => setFiles(old => old.filter((_, index) => index !== i))}><X size={15} /></button></div>)}{files.length > 5 && <p className="more-files">另有 {files.length - 5} 个文件将一并处理</p>}</div>}</> : <div className="directory-fields"><label htmlFor="input-dir">输入目录<span>递归查找目录中的压缩包</span></label><div className="path-input"><Folder size={19} /><input id="input-dir" value={config.input_dir} disabled={locked} onChange={e => update('input_dir', e.target.value)} placeholder="选择需要扫描的文件夹" /><button disabled={locked} onClick={() => pick('input_dir')}>浏览</button></div><label htmlFor="output-dir">输出目录<span>保留原文件名与归档分支结构</span></label><div className="path-input"><FolderOpen size={19} /><input id="output-dir" value={config.output_dir} disabled={locked} onChange={e => update('output_dir', e.target.value)} placeholder="选择解压后文件的保存位置" /><button disabled={locked} onClick={() => pick('output_dir')}>浏览</button></div></div>}
          {mode === 'desktop' && <><CachePathSelector bridge={bridge} config={config} disabled={locked} onChange={patch => setConfig(old => ({ ...old, ...patch }))} /><button className="button secondary small" aria-expanded={showCacheManager} onClick={() => setShowCacheManager(value => !value)}>{showCacheManager ? '收起缓存管理' : `查看与清理历史缓存${cacheResidual ? `（${cacheResidual} 项残留）` : ''}`}</button>{showCacheManager && <CacheManager key={cachePanelKey} bridge={bridge} active={active} />}</>}
           <div className="info-strip"><ShieldCheck size={16} /><span>默认保留原始压缩包，遇到同名文件自动跳过。</span></div>
        </section>
        <section className="card options-card"><div className="section-heading"><span className="step">02</span><h2>解压选项</h2><span className="section-caption">按需调整</span></div><label className="field-label" htmlFor="password">解压密码 <span>选填</span></label><div className="password-input"><LockKeyhole size={18} /><input ref={passwordRef} id="password" role={mode === 'desktop' ? 'combobox' : undefined} aria-expanded={mode === 'desktop' ? vaultOpen : undefined} aria-controls={mode === 'desktop' ? 'vault-password-options' : undefined} type={mode === 'desktop' || showWebPassword ? 'text' : 'password'} autoComplete="off" disabled={locked} value={config.password} onKeyDown={passwordKeyDown} onChange={e => { update('password', e.target.value); if (mode === 'desktop') { setVaultFiltering(true); setVaultHighlight(0); setVaultOpen(true); } }} placeholder="加密压缩包的密码" />{mode === 'web' && <button aria-label={showWebPassword ? '隐藏密码' : '显示密码'} onClick={() => setShowWebPassword(old => !old)}>{showWebPassword ? '隐藏' : '显示'}</button>}{mode === 'desktop' && <button aria-label="选择密码" aria-expanded={vaultOpen} disabled={locked} onClick={() => { setVaultFiltering(false); setVaultHighlight(0); setVaultOpen(open => !open); }}><ChevronDown size={17} /></button>}</div><p className="field-hint">同一密码会用于本次任务中的各层压缩包。分层密码按外到内逐行输入。</p><LayerPasswordEditor value={layerPasswords} onChange={setLayerPasswords} disabled={locked} mode={mode} /><label className="field-label">未指定层密码<select value={layerFallback} disabled={locked} onChange={e => setLayerFallback(e.target.value as 'global' | 'none')}><option value="global">使用统一备用密码</option><option value="none">不使用密码</option></select></label><p className="field-hint">留空行代表该层无密码；分卷解压可选择任一 .NNN 卷或 .qesplit.json 清单，并须补齐同目录所有分卷与清单。Web 请一次上传整组。</p>{mode === 'desktop' && <div className="vault-shortcuts"><button className="button secondary small" disabled={locked || !config.password} onClick={() => setSaveDialog('manual')}>记住密码</button><button className="button secondary small" onClick={() => void bridge.openVaultWindow().catch(e => setVaultError(errorText(e)))}>新增 / 管理</button>{vaultOpen && <div id="vault-password-options" className="vault-combo" style={{ position: 'fixed', top: vaultPosition.top, left: vaultPosition.left, width: vaultPosition.width, maxHeight: vaultPosition.maxHeight, right: 'auto', zIndex: 60 }} role="listbox" aria-label="选择保存的密码"><div className="vault-combo-results">{visibleVaultEntries.map((entry, index) => <button role="option" aria-selected={index === vaultHighlight} className={index === vaultHighlight ? 'vault-option-active' : ''} key={entry.id} onMouseEnter={() => setVaultHighlight(index)} onClick={() => selectPassword(entry.id)}>{entry.password}</button>)}{visibleVaultEntries.length === 0 && <span>{vault?.entries.length ? '没有匹配的密码' : '暂无已保存密码'}</span>}</div></div>}{vaultError && <span className="warning-note" role="alert">{vaultError}</span>}{askSave && <span className="field-hint">本次密码验证成功。<button onClick={() => setSaveDialog('task')}>记住本次密码</button><button onClick={() => setAskSave(false)}>暂不保存</button></span>}</div>}
          <div className="toggle-row"><div className="option-icon"><FileText size={19} /></div><div><strong>仅提取图片与视频</strong><p>保留识别到的媒体文件，自动展开内层压缩包</p></div><button role="switch" aria-checked={config.media_only} aria-label="仅提取图片与视频" className={`toggle ${config.media_only ? 'on' : ''}`} disabled={locked} onClick={() => update('media_only', !config.media_only)}><span /></button></div>
          <div className="output-settings"><h3>输出位置和结构</h3><div className="toggle-row"><div className="option-icon"><FolderInput size={17} /></div><div><strong>创建「解压结果」文件夹</strong><p>在所选输出位置新建同名文件夹，集中保存这次的结果</p></div><button role="switch" aria-checked={config.create_result_folder} aria-label="创建解压结果文件夹" className={`toggle ${config.create_result_folder ? 'on' : ''}`} disabled={locked} onClick={() => update('create_result_folder', !config.create_result_folder)}><span /></button></div><fieldset className="output-structure" disabled={locked}><legend>输出结构</legend><label><input type="radio" name="output-structure" checked={(config.output_mode || (config.direct_output ? 'direct' : 'archive_name')) === 'archive_name'} onChange={() => selectOutputMode('archive_name')} /><FolderTree size={17} /><span><strong>按压缩包名分目录</strong><small>不同压缩包的文件分别存放</small></span></label><label><input type="radio" name="output-structure" checked={config.output_mode === 'leaf_directory'} onChange={() => selectOutputMode('leaf_directory')} /><Folder size={17} /><span><strong>按末级目录分组</strong><small>精简空的包装层，保留文件所属目录</small></span></label><label><input type="radio" name="output-structure" checked={(config.output_mode || (config.direct_output ? 'direct' : 'archive_name')) === 'direct'} onChange={() => selectOutputMode('direct')} /><FolderOpen size={17} /><span><strong>直接输出文件</strong><small>不额外创建包名目录，仍保留压缩包内部层级</small></span></label></fieldset><p className="output-preview">预计输出根目录：<strong>{previewRoot(config, mode)}</strong>{config.output_mode === 'archive_name' && ' / 压缩包名（去扩展名）'}</p></div><button className="advanced-button" aria-expanded={showAdvanced} onClick={() => setShowAdvanced(v => !v)}><Settings2 size={16} />高级选项<ChevronDown size={16} className={showAdvanced ? 'rotated' : ''} /></button>
          {showAdvanced && <div className="advanced-panel"><VolumeSettings mode={mode} bridge={bridge} config={config} disabled={locked} onChange={patch => setConfig(old => ({ ...old, ...patch }))} onError={setError} /><label className="engine-label">媒体类型<select value={config.media} disabled={locked} onChange={e => update('media', e.target.value as TaskConfig['media'])}><option value="all">图片与视频</option><option value="image">仅图片</option><option value="video">仅视频</option></select></label><div className="limit-fields"><label>最大嵌套层数<input type="number" min="1" max="100" value={config.max_depth} disabled={locked} onChange={e => update('max_depth', Number(e.target.value))} /></label><label>最多文件数<input type="number" min="1" value={config.max_files} disabled={locked} onChange={e => update('max_files', Number(e.target.value))} /></label><label>展开上限（GB）<input type="number" min="0.1" step="0.1" value={config.max_bytes / 1024 ** 3} disabled={locked} onChange={e => update('max_bytes', Math.round(Number(e.target.value) * 1024 ** 3))} /></label><label>内层归档阈值（MB，0=关闭）<input type="number" min="0" step="0.1" value={config.nested_min_bytes / 1024 ** 2} disabled={locked} onChange={e => update('nested_min_bytes', Math.max(0, Math.round(Number(e.target.value) * 1024 ** 2)))} /></label></div><p className="field-hint">开启后，压缩包内层文件小于该阈值时直接作为最终结果，不再继续解压；0 表示关闭。</p><div className="toggle-row"><div className="option-icon"><Layers3 size={17} /></div><div><strong>精简中间目录</strong><p>移除空的中间层级，保留文件所属结构</p></div><button role="switch" aria-checked={config.output_mode === 'leaf_directory' || config.compact_dirs} aria-label="精简中间目录" className={`toggle ${config.output_mode === 'leaf_directory' || config.compact_dirs ? 'on' : ''}`} disabled={locked || config.output_mode === 'leaf_directory'} onClick={() => config.output_mode !== 'leaf_directory' && update('compact_dirs', !config.compact_dirs)}><span /></button></div><div className="toggle-row"><div className="option-icon"><Replace size={17} /></div><div><strong>覆盖同名文件</strong><p>同名目标已存在时覆盖原文件；建议先备份</p></div><button role="switch" aria-checked={config.overwrite} aria-label="覆盖同名文件" className={`toggle ${config.overwrite ? 'on' : ''}`} disabled={locked} onClick={() => update('overwrite', !config.overwrite)}><span /></button></div>{mode === 'desktop' && <><div className="toggle-row destructive-option"><div className="option-icon"><Trash2 size={17} /></div><div><strong>删除源压缩包</strong><p>仅在完整解压成功后删除原始压缩包；请先备份</p></div><button role="switch" aria-checked={config.delete_source} aria-label="删除源压缩包" className={`toggle ${config.delete_source ? 'on' : ''}`} disabled={locked} onClick={() => { if (config.delete_source) update('delete_source', false); else setConfirmDelete(true); }}><span /></button></div>{config.delete_source && <p className="warning-note">已启用：完整解压成功后删除源文件，重新打开应用时此选项将关闭。</p>}<span className="field-hint">解压引擎：ZIP / AES 内置引擎，7z / RAR 使用 7-Zip</span></>}</div>}
        </section>
        {error && <div className="error-banner" role="alert"><XCircle size={19} /><span>{error}</span><button className="icon-button" aria-label="关闭错误提示" onClick={() => setError('')}><X size={16} /></button></div>}{mode === 'desktop' && (!failed || needsOutput) && <div className="output-check"><button className="button secondary small" disabled={!config.output_dir || checkingOutput} onClick={() => void probeOutput()}>{checkingOutput ? '检测中…' : '重新检测输出目录'}</button><button className="button secondary small" disabled={locked} onClick={() => void pick('output_dir')}>更换输出目录</button>{outputCheck && <div className="probe-report" role="status"><span className={outputCheck.ok ? 'field-hint' : 'warning-note'}>{outputCheck.ok ? `输出目录可用${typeof outputCheck.available_bytes === 'number' ? ` · 可用 ${size(outputCheck.available_bytes)}` : ''}` : `输出不可用：${outputCheck.error || '请检查权限和磁盘空间'}`}</span>{outputCheck.steps && outputCheck.steps.length > 0 && <ul className="probe-steps">{outputCheck.steps.map((step, index) => <li key={`${step.name}-${index}`}><span aria-label={step.ok === null ? '未检测' : step.ok ? '通过' : '失败'}>{step.ok === null ? '·' : step.ok ? '✓' : '✗'}</span> {probeStepName(step.name)}：{step.detail}</li>)}</ul>}<button className="button secondary small" onClick={() => void copyProbe()}>复制诊断报告</button></div>}</div>}

      </div><div className="results-column"><section className="card result-card"><div className="result-heading"><h2>任务进度</h2><span className={`status-pill ${active || busy ? 'live' : successOutput ? 'success' : ''}`}>{busy ? '准备中' : resultText}</span></div>
        {!task && !busy ? <div className="empty-result"><div className="empty-illustration"><div className="orbit one" /><div className="orbit two" /><div className="archive-block"><Archive size={36} /></div><span className="spark spark-one">+</span><span className="spark spark-two">+</span></div><h3>一切就绪，只差你的文件</h3><p>添加文件并开始解压后，<br />这里会显示实时进度和处理结果。</p></div> : <div className="live-result"><div className={`result-symbol ${successOutput ? 'done' : task?.status === 'failed' ? 'failed' : ''}`}>{successOutput ? <CheckCircle2 size={35} /> : task && terminal.has(task.status) ? <Square size={29} /> : <LoaderCircle size={35} className="spin" />}</div><h3>{busy ? '正在准备文件' : task ? resultText : '正在处理'}</h3><p className="current-message">{failed ? issueMessage(task) : (task && terminal.has(task.status) && typeof task.report?.message === 'string' ? task.report.message : '') || task?.message || (busy ? '请保持窗口打开，文件上传完成后开始处理。' : '正在读取任务进度…')}</p>{failed && <div className="result-error-actions"><button className="button secondary small" onClick={() => setShowDetails(v => !v)} aria-expanded={showDetails}>{showDetails ? '收起详情' : '查看详情'}</button>{needsPassword && <button className="button secondary small" onClick={editPassword}>修改密码</button>}{needsVolume && mode === 'desktop' && <><button className="button secondary small" onClick={() => { setShowAdvanced(true); document.querySelector('.options-card .advanced-button')?.scrollIntoView({ behavior: 'smooth', block: 'center' }); }}>补选分卷</button><button className="button secondary small" disabled={locked} onClick={() => void start()}>补选后重试</button></>}{needsOutput && mode === 'desktop' && <><button className="button secondary small" disabled={checkingOutput} onClick={() => void probeOutput()}>重新检测</button><button className="button secondary small" onClick={() => void pick('output_dir')}>更换输出</button><button className="button secondary small" disabled={locked} onClick={() => void start()}>修改后重试</button></>}{needsCache && mode === 'desktop' && <><button className="button secondary small" onClick={() => document.querySelector('.source-card .cache-selector')?.scrollIntoView({ behavior: 'smooth', block: 'center' })}>更换缓存位置</button><button className="button secondary small" disabled={locked} onClick={() => void start()}>修改后重试</button></>}{showDetails && <div className="failure-details" role="alert">{taskIssues(task).length > 0 ? <><strong>未完成项目（{taskIssues(task).length}）</strong><ul>{taskIssues(task).map((item, i) => <li key={i}><strong>{item.source || `项目 ${i + 1}`}</strong>{item.stage && <span> · {item.stage}</span>}<p>{item.code && issueDescriptions[item.code] ? issueDescriptions[item.code] : item.message || '处理失败'}</p>{item.message && item.code && issueDescriptions[item.code] && <small>{item.message}</small>}</li>)}</ul></> : <p>{task?.report?.message || task?.error || task?.message || issueDescriptions.UNKNOWN_ERROR}</p>}</div>}{needsOutput && outputCheck && <p className={outputCheck.ok ? 'field-hint' : 'warning-note'}>{outputCheck.ok ? '输出目录可用' : outputCheck.error || '输出目录不可用'}</p>}</div>}<div className={`progress-track ${progress === undefined && locked ? 'indeterminate' : ''}`} role="progressbar" aria-label="解压进度" aria-valuenow={progress} aria-valuemin={0} aria-valuemax={100}><span style={{ width: progress === undefined ? (locked ? '35%' : '0') : `${progress}%` }} /></div><div className="progress-label"><span>{progress === undefined ? '按实际处理进度更新' : `${Math.round(progress)}%`}</span><span>{Math.floor(elapsed / 60)} 分 {elapsed % 60} 秒</span></div>{task?.current_file && <p className="current-file" title={task.current_file}>{task.current_file}</p>}{pollError && <p className="warning-note" role="status">{pollError}</p>}<div className="metrics"><div><strong>{metric(task, 'source_count', 'source_archives', 'archives_found', 'archives')}</strong><span>源归档</span></div><div><strong>{metric(task, 'files_written', 'extracted_files', 'files')}</strong><span>已提取</span></div><div><strong>{metric(task, 'failures', 'errors', 'failed')}</strong><span>失败</span></div></div>
{mode === 'desktop' && task?.cache_path && <p className="field-hint">缓存位置：{task.cache_path}</p>}{mode === 'desktop' && task?.cleanup && <p className="field-hint">缓存清理：已释放 {size(task.cleanup.released_bytes)}，待清理 {size(task.cleanup.pending_bytes)}{task.cleanup.errors.length ? `；失败：${task.cleanup.errors.join('；')}` : ''}</p>}{active && <button className="button secondary full" onClick={cancel} disabled={cancelling}><Square size={14} />{cancelling ? '正在取消…' : '取消任务'}</button>}{downloadReady && mode === 'web' && <a className="button primary full" href={bridge.resultUrl(task!.id)} download><ArrowDownToLine size={17} />下载解压结果</a>}{downloadReady && mode === 'desktop' && <div className="output-note"><FolderOpen size={17} /><span>文件已保存至<strong>{typeof task?.report?.result_root === 'string' && task.report.result_root ? task.report.result_root : previewRoot(config, mode)}</strong></span></div>}</div>}
        <div className="result-footer"><span className="tiny-dot" />{active ? '任务运行中 · 自动更新' : '所有进度来自实际任务'}</div></section>
        {mode === 'web' && <WebOutput task={task} overwrite={config.overwrite} />}
        <section className="feature-card"><div className="feature-title"><Zap size={18} /><h3>少一些操作，多一点效率</h3></div><div className="feature"><span><Layers3 size={17} /></span><div><strong>嵌套压缩，一次展开</strong><p>自动继续处理压缩包里的压缩包</p></div></div><div className="feature"><span><FileArchive size={17} /></span><div><strong>看内容，不只看后缀</strong><p>识别被改名或隐藏后缀的归档文件</p></div></div><div className="feature"><span><FolderOpen size={17} /></span><div><strong>原有结构，清晰保留</strong><p>按来源分支保存，方便查找和整理</p></div></div></section>
      </div>{task?.report && <section className="card log-card"><h2>结果清单</h2><p className="field-hint">归档节点 {metric(task, 'archive_count')} · 跳过 {metric(task, 'skipped')} · 阈值跳过 {metric(task, 'threshold_skipped')} · 展开 {size(metric(task, 'bytes'))}{typeof task.report.engine === 'string' ? ` · 引擎 ${task.report.engine}` : ''}{typeof task.report.result_root === 'string' && task.report.result_root ? ` · 输出根目录 ${task.report.result_root}` : ''}</p>{Array.isArray(task.report.outputs) && task.report.outputs.length > 0 && <div className="log-lines">{task.report.outputs.slice(0, 200).map((output: unknown, i: number) => <div key={i}>{typeof output === 'string' ? output : JSON.stringify(output)}</div>)}{task.report.outputs.length > 200 && <div>仅显示前 200 项，共 {task.report.outputs.length} 项。</div>}</div>}</section>}<VolumeResults config={config} report={task?.report} secrets={[config.password, ...layerPasswords]} />{task?.logs && task.logs.length > 0 && <section className="card log-card"><h2>处理日志</h2><div className="log-lines">{task.logs.slice(-100).map((log, i) => <div key={i}>{typeof log === 'string' ? log : log.message}</div>)}</div></section>}</div>}
      {page === 'compress' && <CompressPage mode={mode} onActiveChange={setCompressionActive} />}
       {page === 'organize' && <OrganizeWorkspace mode={mode} blocked={active || busy || checkingOutput || compressionActive || batchBusy} onBusyChange={setOrganizing} />}
      {mode === 'desktop' && page === 'vault' && <VaultPage bridge={bridge} blocked={locked} onChange={setVault} />}
      {page === 'history' && <section className="card history-card">{history.length === 0 ? <div className="history-empty"><Clock3 size={38} /><h3>还没有已结束的任务</h3><p>完成一次解压后，可在这里查看本次会话记录。</p><button className="button primary" onClick={() => navigate('task')}>创建解压任务<ArrowRight size={16} /></button></div> : history.map(item => <div className="history-row" key={item.id}><FileArchive size={23} /><div><strong>{resultLabel(item)}</strong><small>任务 {item.id}</small><p>{item.error || item.message}</p></div>{mode === 'web' && (['completed', 'succeeded', 'success', 'complete'].includes(item.status) || isPartial(item)) && metric(item, 'files_written') > 0 && <a className="button secondary small" href={bridge.resultUrl(item.id)} download><ArrowDownToLine size={16} />下载结果</a>}</div>)}</section>}
      {page === 'help' && <GuidePage mode={mode} />}
      {mode === 'desktop' && <div className="desktop-close-setting"><label>关闭按钮行为 <select value={desktopClosePreference} onChange={e => { const value = e.target.value as 'ask' | 'hide' | 'quit'; void bridge.setDesktopClosePreference(value).then(() => setDesktopClosePreference(value)).catch(error => setError(errorText(error))); }}><option value="ask">每次询问</option>{desktopTrayAvailable && <option value="hide">隐藏到托盘</option>}<option value="quit">退出轻解</option></select></label></div>}
      {mode === 'desktop' && closeDialog && <div className="vault-modal-backdrop" role="presentation"><div className="vault-modal" role="dialog" aria-modal="true" aria-label="关闭轻解"><div className="vault-modal-heading"><div><h2>关闭轻解</h2></div><button aria-label="取消关闭" onClick={() => setCloseDialog(false)}><X size={19} /></button></div><div className="vault-modal-actions"><button className="button secondary" onClick={() => void closeChoice('keep')}>继续使用</button>{desktopTrayAvailable && <button className="button primary" onClick={() => void closeChoice('hide')}>隐藏到托盘</button>}<button className="button secondary" onClick={() => void closeChoice('wait')}>退出轻解</button></div><label><input type="checkbox" checked={rememberCloseChoice} onChange={e => setRememberCloseChoice(e.target.checked)} />记住此选择</label></div></div>}
      {mode === 'desktop' && quitDialog && <div className="vault-modal-backdrop" role="presentation"><div className="vault-modal" role="dialog" aria-modal="true" aria-label="退出运行中的任务"><div className="vault-modal-heading"><div><h2>仍有任务正在处理</h2></div><button aria-label="继续运行" onClick={() => setQuitDialog(false)}><X size={19} /></button></div><p>退出前等待当前操作和队列完成，或停止可取消任务并等待清理结束。</p><div className="vault-modal-actions"><button className="button secondary" onClick={() => void closeChoice('keep')}>继续运行</button>{desktopTrayAvailable && <button className="button secondary" onClick={() => void closeChoice('hide')}>隐藏并继续</button>}<button className="button primary" onClick={() => void closeChoice('wait')}>完成后退出</button><button className="button danger" onClick={() => void closeChoice('cancel')}>停止并退出</button></div></div></div>}
      {confirmDelete && <div className="vault-modal-backdrop" role="presentation"><div className="vault-modal" role="dialog" aria-modal="true" aria-label="确认删除源压缩包"><div className="vault-modal-heading"><div><small>危险操作</small><h2>确认删除源压缩包？</h2></div><button aria-label="关闭弹窗" onClick={() => setConfirmDelete(false)}><X size={19} /></button></div><p className="warning-note">仅完整解压成功后才会删除原始压缩包，此操作不可撤销。请确认源文件已备份。</p><div className="vault-modal-actions"><button className="button secondary" onClick={() => setConfirmDelete(false)}>保留源文件</button><button className="button danger" onClick={() => { update('delete_source', true); setConfirmDelete(false); }}>确认开启删除</button></div></div></div>}
      {saveDialog && <div className="vault-modal-backdrop" role="presentation"><div className="vault-modal" role="dialog" aria-modal="true" aria-label="记住密码"><div className="vault-modal-heading"><div><small>LOCAL PASSWORD VAULT</small><h2>{saveDialog === 'task' ? '记住本次验证成功的密码' : '记住当前密码'}</h2></div><button aria-label="关闭弹窗" onClick={() => setSaveDialog(null)}><X size={19} /></button></div><p className="field-hint">将当前密码保存到本机密码库，可在以后直接选择。</p><div className="vault-modal-actions"><button className="button secondary" onClick={() => setSaveDialog(null)}>取消</button><button className="button primary" onClick={() => void savePassword(saveDialog)}>确认保存</button></div></div></div>}
      <footer className="page-footer"><span><Archive size={14} />轻解 · 让文件整理更轻松</span><span>保留结构，化繁为简。</span></footer>
    </main>{page === 'task' && !batchMode && <div className="start-row sticky-start"><span><ShieldCheck size={15} />{mode === 'desktop' ? '文件在本地安全处理' : '处理完成后可下载结果'}</span><button className="button primary start-button" onClick={start} disabled={locked || checkingOutput}>{busy ? <LoaderCircle size={18} className="spin" /> : <Play size={17} fill="currentColor" />}{busy ? (mode === 'web' ? '正在上传…' : '正在创建任务…') : active ? '正在处理…' : '开始解压'}{!locked && <ArrowRight size={17} />}</button><small className="shortcut-hint">Ctrl+Enter</small></div>}</div>
  </div>;
}
