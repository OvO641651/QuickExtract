import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';

export type Mode = 'desktop' | 'web';
export interface TaskConfig {
  input_dir: string; output_dir: string; password: string;
  overwrite: boolean; delete_source: boolean; media_only: boolean; engine: string;
  media: 'all' | 'image' | 'video'; max_depth: number; max_files: number; max_bytes: number;
  nested_min_bytes: number;
}
export interface TaskSnapshot {
  id: string; status: string; progress?: number; message?: string;
  current_file?: string; error?: string; report?: Record<string, unknown>;
  logs?: (string | { message: string; level?: string })[];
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
export function createBridge(mode: Mode) {
  return {
    async pickDirectory() {
      return open({ directory: true, multiple: false, title: '选择文件夹' });
    },
    async start(config: TaskConfig, files: File[]): Promise<TaskSnapshot> {
      let result: TaskSnapshot | string | { task_id: string };
      const { media_only, max_depth, max_files, max_bytes, ...settings } = config;
      const wireConfig = { ...settings, keep_other: !media_only, limits: { max_depth, max_entries: max_files, max_bytes } };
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
    resultUrl(taskId: string) { return `/api/tasks/${encodeURIComponent(taskId)}/result`; }
  };
}
