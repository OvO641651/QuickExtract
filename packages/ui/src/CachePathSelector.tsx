import { useEffect, useState } from 'react';
import type { CachePlan, CacheSettings, TaskConfig } from './bridge';
import { createBridge } from './bridge';
import './cache.css';

type Bridge = ReturnType<typeof createBridge>;
const gib = 1024 ** 3;
export const cacheBytes = (bytes: number) => `${(Math.max(0, bytes) / gib).toFixed(2)} GiB`;
export const validCacheSettings = (config: TaskConfig) => config.temp_mode !== 'custom' || !!config.temp_dir.trim();
export function cacheSettings(config: TaskConfig): CacheSettings {
  const { input_dir, output_dir, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib } = config;
  return { input_dir, output_dir, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib };
}
export function CachePathSelector({ bridge, config, onChange, disabled, onPlan }: { bridge: Bridge; config: TaskConfig; onChange: (change: Partial<TaskConfig>) => void; disabled?: boolean; onPlan?: (plan: CachePlan | null) => void }) {
  const [plan, setPlan] = useState<CachePlan | null>(null);
  const [error, setError] = useState('');
  const [checking, setChecking] = useState(false);
  const [revision, setRevision] = useState(0);
  const [advanced, setAdvanced] = useState(false);
  const { input_dir, output_dir, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib } = config;
  useEffect(() => {
    let alive = true;
    if (!input_dir.trim() || !output_dir.trim() || !validCacheSettings(config) || !Number.isFinite(reserve_system_gib) || !Number.isFinite(reserve_other_gib) || reserve_system_gib < 0 || reserve_other_gib < 0) {
      setPlan(null); onPlan?.(null); setError(''); setChecking(false); return;
    }
    setPlan(null); onPlan?.(null);
    const timer = setTimeout(() => {
      setChecking(true);
      void bridge.cachePlan({ input_dir, output_dir, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib }).then(result => {
        if (alive) { setPlan(result); onPlan?.(result); setError(''); }
      }).catch(e => { if (alive) { setPlan(null); onPlan?.(null); setError(e instanceof Error ? e.message : String(e)); } })
        .finally(() => { if (alive) setChecking(false); });
    }, 500);
    return () => { alive = false; clearTimeout(timer); };
  }, [bridge, input_dir, output_dir, temp_mode, temp_dir, reserve_system_gib, reserve_other_gib, revision]);
  async function browse() {
    try { const selected = await bridge.pickDirectory(); if (typeof selected === 'string') onChange({ temp_dir: selected }); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
  }
  return <div className="cache-selector"><div className="cache-heading"><strong>临时缓存位置</strong><span>仅桌面版 · 处理完成后自动清理</span></div>
    <label className="cache-field">缓存策略<select aria-label="缓存策略" disabled={disabled} value={temp_mode} onChange={e => onChange({ temp_mode: e.target.value as TaskConfig['temp_mode'] })}><option value="auto">自动选择（推荐）</option><option value="output">与输出目录同盘</option><option value="input">与输入目录同盘</option><option value="app">软件所在目录</option><option value="system">系统临时目录</option><option value="custom">自定义目录</option></select></label>
    {temp_mode === 'custom' && <div className="cache-custom"><label className="cache-field">自定义缓存文件夹<input aria-label="自定义缓存文件夹" disabled={disabled} value={temp_dir} onChange={e => onChange({ temp_dir: e.target.value })} placeholder="粘贴或输入缓存路径" /></label><button className="button secondary small" disabled={disabled} onClick={() => void browse()}>浏览</button></div>}
    <div className="cache-toolbar"><button className="button secondary small" disabled={disabled} onClick={() => onChange({ temp_mode: 'auto', temp_dir: '', reserve_system_gib: 3, reserve_other_gib: 2 })}>恢复默认</button><button className="button secondary small" disabled={checking || !input_dir || !output_dir} onClick={() => setRevision(v => v + 1)}>{checking ? '检测中…' : '重新检测容量'}</button><button className="button secondary small" aria-expanded={advanced} onClick={() => setAdvanced(v => !v)}>预留空间设置</button></div>
    {advanced && <div className="cache-reserves"><label>系统盘预留（GiB）<input type="number" min="0" step="0.5" disabled={disabled} value={reserve_system_gib} onChange={e => onChange({ reserve_system_gib: Number(e.target.value) })} /></label><label>其他盘预留（GiB）<input type="number" min="0" step="0.5" disabled={disabled} value={reserve_other_gib} onChange={e => onChange({ reserve_other_gib: Number(e.target.value) })} /></label></div>}
    {temp_mode === 'custom' && !temp_dir.trim() && <p role="alert" className="warning-note">请填写自定义缓存目录。</p>}
    {error && <p role="alert" className="warning-note">缓存容量检测失败：{error}</p>}
    {plan && <div className="cache-plan" role="status"><p>预计缓存：<strong title={plan.path}>{plan.path}</strong></p><p>缓存盘可用 {cacheBytes(plan.available_bytes)} · 输出盘可用 {cacheBytes(plan.output_available_bytes)} · 预留 {cacheBytes(plan.reserve_bytes)}</p><p>最大候选文件粗估 {plan.required_bytes === null ? '未知（运行时监测）' : cacheBytes(plan.required_bytes)}；不是展开峰值，实际空间需求可能更高{plan.same_volume ? ' · 与输出同盘' : ' · 缓存与输出异盘'}</p>{plan.warning && <p className="warning-note">{plan.warning}</p>}{!plan.ok && <p className="warning-note" role="alert">当前容量不足，请更换缓存或输出目录，再重新检测。</p>}</div>}
  </div>;
}
