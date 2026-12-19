import { useState } from 'react';
import type { Mode, TaskConfig } from './bridge';
import { createBridge } from './bridge';
import { Switch } from './Switch';
import './volume.css';

type Bridge = ReturnType<typeof createBridge>;
type VolumeKey = 'volume_dirs' | 'volume_files' | 'volume_preferred';
const name = (path: string) => path.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || path;
export function VolumeSettings({ mode, bridge, config, disabled, onChange, onError }: { mode: Mode; bridge: Bridge; config: TaskConfig; disabled: boolean; onChange: (patch: Partial<TaskConfig>) => void; onError: (message: string) => void }) {
  const [preferredName, setPreferredName] = useState('');
  function add(key: VolumeKey, paths: string[]) {
    onChange({ [key]: [...new Set([...(config[key] || []), ...paths])] });
  }
  async function pick(key: VolumeKey, directory: boolean) {
    try {
      if (directory) add(key, await bridge.pickDirectories());
      else add(key, await bridge.pickFiles());
    } catch (error) { onError(error instanceof Error ? error.message : String(error)); }
  }
  function paths(key: VolumeKey, label: string, directory: boolean) {
    const items = config[key] || [];
    return <div className="volume-paths"><div className="volume-paths-heading"><strong>{label}</strong><button type="button" className="button secondary small" disabled={disabled} onClick={() => void pick(key, directory)}>添加{directory ? '目录' : '文件'}</button></div>{items.length > 0 && <ul>{items.map((path, index) => <li key={`${path}-${index}`}><span title={path}>{name(path)}<small>{path}</small></span><button type="button" className="button secondary small" disabled={disabled} aria-label={`移除 ${path}`} onClick={() => onChange({ [key]: items.filter((_, i) => i !== index) })}>移除</button></li>)}</ul>}</div>;
  }
  return <div className="volume-settings" aria-label="分卷设置">
    <label className="volume-switch"><Switch checked={config.volume_enabled !== false} disabled={disabled} onChange={checked => onChange({ volume_enabled: checked })} label="识别分卷" />识别分卷</label>
    {config.volume_enabled !== false && <><label className="volume-switch"><Switch checked={config.volume_cross_dirs !== false} disabled={disabled} onChange={checked => onChange({ volume_cross_dirs: checked })} label="搜索补充分卷目录" />允许搜索补充分卷目录</label>
      {mode === 'desktop' && <><p className="field-hint">默认只查当前输入目录；以下路径仅供当前会话查找，遇到重复候选可指定首选路径。</p>{paths('volume_dirs', '补充分卷搜索目录', true)}{paths('volume_files', '手选缺失分卷', false)}{paths('volume_preferred', '首选候选文件或逻辑名', false)}<div className="volume-preferred-input"><input value={preferredName} disabled={disabled} onChange={event => setPreferredName(event.target.value)} aria-label="首选候选逻辑名" placeholder="输入有歧义的分卷逻辑名" /><button type="button" className="button secondary small" disabled={disabled || !preferredName.trim()} onClick={() => { add('volume_preferred', [preferredName.trim()]); setPreferredName(''); }}>添加逻辑名</button></div><label className="volume-switch"><Switch checked={!!config.volume_delete_confirmed} disabled={disabled || !config.delete_source} onChange={checked => onChange({ volume_delete_confirmed: checked })} label="确认删除跨目录分卷源文件" />确认删除跨目录分卷源文件</label><p className="field-hint">仅当已开启删除源压缩包时生效；跨目录删除须每次重新确认，不会保存此选择。</p></>}
    </>}
  </div>;
}
export function VolumeResults({ config, report, secrets = [] }: { config: TaskConfig; report?: { volume_groups?: { name: string; parts: string[]; method: string; bytes: number; code?: string; message?: string }[] }; secrets?: string[] }) {
  if (!report?.volume_groups?.length) return null;
  const display = (value: string) => secrets.reduce((text, secret) => secret ? text.split(secret).join('***') : text, value);
  return <div className="volume-results"><strong>分卷结果</strong><ul>{report.volume_groups.map((group, index) => <li key={`${group.name}-${index}`}><strong>{display(group.name)}</strong><span>{group.parts.length} 卷 · {display(group.method)} · {Math.ceil(group.bytes / 1024)} KiB</span>{group.parts.length > 0 && <small>实际分卷：{group.parts.map(display).join('、')}</small>}{(group.code || group.message) && <small className="warning-note">{group.code ? `${display(group.code)}：` : ''}{group.message ? display(group.message) : '请按故障提示补齐分卷。'}</small>}</li>)}</ul>{config.volume_enabled !== false && <p className="field-hint">缺失卷号及重复候选以实际报告为准，可补目录或选择具体文件后重试。</p>}</div>;
}
