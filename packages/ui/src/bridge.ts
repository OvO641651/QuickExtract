import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';

export type Mode = 'desktop' | 'web';
export interface CompressEntry { sourceId?: string; previousLayer?: boolean; target: string }
export interface CompressLayer { name: string; format: 'zip' | '7z'; compression: 'smart' | 'store' | 'fast' | 'normal' | 'high' | 'max'; password?: string; encryptHeader?: boolean; entries: CompressEntry[] }
export interface CompressSource { id: string; path: string }
export interface CompressProject { name: string; layers: CompressLayer[] }
export interface CompressConfig { sources: CompressSource[]; projects: CompressProject[]; retainIntermediates: boolean; partBytes: number }
export interface TaskConfig {
  input_dir: string; output_dir: string; password: string;
  layer_passwords?: string[]; compress?: CompressConfig;
  overwrite: boolean; delete_source: boolean; media_only: boolean; engine: string;
  media: 'all' | 'image' | 'video'; max_depth: number; max_files: number; max_bytes: number;
  nested_min_bytes: number; compact_dirs: boolean;
  create_result_folder: boolean; direct_output: boolean;
  output_mode?: 'archive_name' | 'leaf_directory' | 'direct';
  temp_mode: 'auto' | 'output' | 'input' | 'app' | 'system' | 'custom'; temp_dir: string;
  reserve_system_gib: number; reserve_other_gib: number;
  volume_enabled?: boolean; volume_cross_dirs?: boolean; volume_dirs?: string[]; volume_files?: string[]; volume_preferred?: string[]; volume_queue_dirs?: string[]; volume_delete_confirmed?: boolean;
}
export interface CachePlan { path: string; available_bytes: number; output_available_bytes: number; required_bytes: number | null; reserve_bytes: number; same_volume: boolean; warning?: string; ok: boolean }
export interface CacheEntry { id: string; path: string; bytes: number; files: number; created_ms: number; status: 'active' | 'pending' | 'legacy' | 'blocked'; cleanable: boolean }
export interface CacheCleanResult { released_bytes: number; pending_bytes: number; errors: string[] }
export interface CacheEmptyCandidate { id: string; path: string }
export type CacheSettings = Pick<TaskConfig, 'input_dir' | 'output_dir' | 'temp_mode' | 'temp_dir' | 'reserve_system_gib' | 'reserve_other_gib'>;
export interface TaskIssue { source?: string; code?: string; message?: string; stage?: string }
export interface TaskReport extends Record<string, unknown> {
  error_code?: string; issues?: TaskIssue[]; message?: string;
  volume_groups?: { name: string; parts: string[]; method: string; bytes: number; code?: string; message?: string }[];
  failures?: number | string[] | TaskIssue[];
  outcome?: string; files_written?: number; outputs?: unknown[];
}
export interface TaskSnapshot {
  id: string; status: string; progress?: number; message?: string;
  current_file?: string; error?: string; report?: TaskReport;
  cache_path?: string; cleanup?: CacheCleanResult;
  logs?: (string | { message: string; level?: string })[];
  outcome?: 'completed' | 'partial' | 'no_archives' | 'filtered' | 'skipped';
  [key: string]: unknown;
}
async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  if (!response.ok) {
    const text = await response.text();
    let message = text;
    try { const data = JSON.parse(text); message = data.error || data.message || text; } catch { /* plain text error */ }
    throw new Error(message || `请求失败（${response.status}）`);
  }
  if (response.status === 204) return undefined as T;
  return response.json() as Promise<T>;
}
export interface OrganizeOptions { input: string; output: string; mode: 'smart' | 'flat' | 'empty'; keep_top: boolean; clean_empty: boolean; conflict: 'skip' | 'rename' }
export interface OrganizePreview { token: string; scanned: number; moves: number; conflicts: number; empty_dirs: number; items: { from: string; to: string; status: string }[] }
export interface OrganizeResult { moved: number; removed: number; skipped: number; errors: string[] }
export interface VaultEntry { id: string; label: string; password: string; last_used: number }
export interface ProbeStep { name: string; ok: boolean | null; detail: string }
export interface OutputProbe { ok: boolean; error?: string; available_bytes?: number; steps?: ProbeStep[] }
export interface VaultList { entries: VaultEntry[]; auto_fill: boolean; ask_save: boolean; last_id: string | null }
export function createBridge(mode: Mode) {
  return {
    desktopTrayAvailable(): Promise<boolean> {
      return mode === 'desktop' ? invoke('desktop_tray_available') : Promise.resolve(false);
    },
    desktopClosePreference(): Promise<'ask' | 'hide' | 'quit'> {
      return mode === 'desktop' ? invoke('desktop_close_preference_read') : Promise.resolve('ask');
    },
    setDesktopClosePreference(value: 'ask' | 'hide' | 'quit'): Promise<void> {
      return mode === 'desktop' ? invoke('desktop_close_preference', { value }) : Promise.reject(new Error('仅桌面版支持此设置'));
    },
    desktopQueueCancelRequested(): Promise<boolean> {
      return mode === 'desktop' ? invoke('desktop_queue_cancel_requested') : Promise.resolve(false);
    },
    desktopQueueState(running: boolean): Promise<void> {
      return mode === 'desktop' ? invoke('desktop_queue_state', { running }) : Promise.resolve();
    },
    desktopExitAction(action: 'keep' | 'hide' | 'wait' | 'cancel'): Promise<void> {
      return mode === 'desktop' ? invoke('desktop_exit_action', { action }) : Promise.reject(new Error('仅桌面版支持此操作'));
    },
    async pickDirectory() {
      return open({ directory: true, multiple: false, title: '选择文件夹' });
    },
    async pickDirectories(): Promise<string[]> {
      const selected = await open({ directory: true, multiple: true, title: '选择多个文件夹' });
      return typeof selected === 'string' ? [selected] : selected || [];
    },
    cachePlan(config: CacheSettings): Promise<CachePlan> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可读取本机缓存路径'));
      return invoke('cache_plan', { config });
    },
    cacheList(): Promise<CacheEntry[]> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可管理本机缓存'));
      return invoke('cache_list');
    },
    cacheEmptyScan(root: string): Promise<CacheEmptyCandidate[]> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可扫描本机空缓存'));
      return invoke('cache_empty_scan', { root });
    },
    cacheEmptyClean(ids: string[]): Promise<{ removed: number; errors: string[] }> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可清理本机空缓存'));
      return invoke('cache_empty_clean', { ids });
    },
    resultMarkerScan(root: string): Promise<CacheEmptyCandidate[]> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可管理本机历史标记'));
      return invoke('result_marker_scan', { root });
    },
    resultMarkerClean(ids: string[]): Promise<{ removed: number; errors: string[] }> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可管理本机历史标记'));
      return invoke('result_marker_clean', { ids });
    },
    cacheClean(ids: string[]): Promise<CacheCleanResult> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可清理本机缓存'));
      return invoke('cache_clean', { ids });
    },
    cacheCleanLegacy(id: string, confirmation: string): Promise<CacheCleanResult> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可清理本机旧缓存'));
      return invoke('cache_clean_legacy', { id, confirmation });
    },
    cacheOpen(id: string): Promise<void> {
      if (mode !== 'desktop') return Promise.reject(new Error('网页模式不可打开本机缓存'));
      return invoke('cache_open', { id });
    },
    validateBatchPaths(rows: { input: string; output: string }[]): Promise<string[]> {
      if (mode !== 'desktop') throw new Error('网页模式不支持本地绝对路径校验');
      return invoke('validate_batch_paths', { rows });
    },
    async pickFiles() {
      const selected = await open({ directory: false, multiple: true, title: '选择素材文件' });
      return typeof selected === 'string' ? [selected] : selected || [];
    },
    async start(config: TaskConfig, files: File[]): Promise<TaskSnapshot> {
      let result: TaskSnapshot | string | { task_id: string };
      const { media_only, max_depth, max_files, max_bytes, volume_dirs, volume_files, volume_preferred, volume_queue_dirs, volume_delete_confirmed, ...settings } = config;
      const volumePaths = mode === 'desktop' ? { volume_dirs, volume_files, volume_preferred, volume_queue_dirs, volume_delete_confirmed } : {};
      const wireConfig = { ...settings, ...volumePaths, ...(mode === 'web' ? { input_dir: '', output_dir: '', temp_mode: 'auto', temp_dir: '' } : {}), keep_other: !media_only, limits: { max_depth, max_entries: max_files, max_bytes } };
      if (mode === 'desktop') result = await invoke('start_task', { config: wireConfig });
      else {
        const form = new FormData();
        form.append('config', JSON.stringify(wireConfig));
        const paths = files.map(file => file.webkitRelativePath || file.name);
        form.append('paths', JSON.stringify(paths));
        files.forEach(file => form.append('files', file, file.name));
        result = await request('/api/tasks', { method: 'POST', body: form });
      }
      if (typeof result === 'string') return { id: result, status: 'queued' };
      if ('task_id' in result && !('id' in result)) return { id: String(result.task_id), status: 'queued' };
      return result as TaskSnapshot;
    },
    status(taskId: string): Promise<TaskSnapshot> {
      return mode === 'desktop' ? invoke('get_task_status', { taskId }) : request(`/api/tasks/${encodeURIComponent(taskId)}`);
    },
    async cancel(taskId: string): Promise<void> {
      if (mode === 'desktop') await invoke('cancel_task', { taskId });
      else await request(`/api/tasks/${encodeURIComponent(taskId)}/cancel`, { method: 'POST' });
    },
    resultUrl(taskId: string) { return `/api/tasks/${encodeURIComponent(taskId)}/result`; },
    organizePreview(payload: OrganizeOptions): Promise<OrganizePreview> { return invoke('organize_preview', { payload }); },
    organizeExecute(token: string): Promise<OrganizeResult> { return invoke('organize_execute', { payload: { token } }); },
    organizeRecover(): Promise<OrganizeResult> { return invoke('organize_recover', { payload: {} }); },
    vaultList(): Promise<VaultList> { return invoke('vault_list', { payload: {} }); },
    vaultRead(id: string): Promise<string> { return invoke('vault_read', { payload: { id } }); },
    probeOutput(output: string): Promise<OutputProbe> { return invoke('probe_output', { payload: { output } }); },
    openVaultWindow(): Promise<void> { return invoke('open_vault_window'); },
    vaultSave(payload: { label: string; password: string }): Promise<string> { return invoke('vault_save', { payload }); },
    vaultUpdate(payload: { id: string; label: string; password: string }): Promise<string> { return invoke('vault_update', { payload }); },
    vaultDelete(ids: string[]): Promise<void> { return invoke('vault_delete', { payload: { ids } }); },
    vaultSettings(auto_fill: boolean, ask_save: boolean): Promise<void> { return invoke('vault_settings', { payload: { auto_fill, ask_save } }); },
    vaultUsed(id: string): Promise<void> { return invoke('vault_used', { payload: { id } }); }
  };
}
