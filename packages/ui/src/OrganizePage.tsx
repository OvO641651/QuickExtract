import { useState } from 'react';
import { type OrganizeOptions, type OrganizePreview, type OrganizeResult, createBridge } from './bridge';

type Bridge = ReturnType<typeof createBridge>;
const defaults: OrganizeOptions = { input: '', output: '', mode: 'smart', keep_top: true, clean_empty: false, conflict: 'skip' };
function message(error: unknown) { return error instanceof Error ? error.message : String(error); }
export function OrganizePage({ bridge, blocked, onBusyChange }: { bridge: Bridge; blocked: boolean; onBusyChange: (busy: boolean) => void }) {
  const [options, setOptions] = useState(defaults);
  const [sameDir, setSameDir] = useState(true);
  const [preview, setPreview] = useState<OrganizePreview | null>(null);
  const [result, setResult] = useState<OrganizeResult | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const locked = blocked || busy;
  function setRunning(running: boolean) { setBusy(running); onBusyChange(running); }
  function change<K extends keyof OrganizeOptions>(key: K, value: OrganizeOptions[K]) { setOptions(old => ({ ...old, [key]: value })); setPreview(null); setResult(null); }
  async function choose(key: 'input' | 'output') { try { const path = await bridge.pickDirectory(); if (typeof path === 'string') change(key, path); } catch (e) { setError(message(e)); } }
  async function runPreview() {
    setPreview(null); setResult(null); setError('');
    if (!options.input.trim() || (!sameDir && !options.output.trim())) { setError('请选择源目录及目标目录。'); return; }
    setRunning(true);
    try { setPreview(await bridge.organizePreview({ ...options, output: sameDir ? options.input : options.output, keep_top: options.mode === 'smart' && options.keep_top, clean_empty: options.mode === 'empty' || options.clean_empty })); }
    catch (e) { setError(message(e)); }
    finally { setRunning(false); }
  }
  async function execute() {
    if (!preview || locked || !window.confirm(`确认执行目录整理？计划移动 ${preview.moves} 项，冲突 ${preview.conflicts} 项，清理最多 ${options.mode === 'empty' || options.clean_empty ? preview.empty_dirs : 0} 个空目录。请先确认预览结果。`)) return;
    const token = preview.token; setPreview(null); setError(''); setRunning(true);
    try { setResult(await bridge.organizeExecute(token)); } catch (e) { setError(message(e)); } finally { setRunning(false); }
  }
  async function recover() {
    if (locked || !window.confirm('确认尝试恢复上一次目录整理？系统会按恢复记录处理已移动的文件。')) return;
    setPreview(null); setError(''); setRunning(true);
    try { setResult(await bridge.organizeRecover()); } catch (e) { setError(message(e)); } finally { setRunning(false); }
  }
  return <section className="card utility-card"><div className="section-heading"><span className="step">01</span><h2>整理规则</h2><span className="section-caption">先预览，后执行</span></div>
    <div className="utility-fields"><label>源目录<div className="path-input"><input value={options.input} disabled={locked} onChange={e => change('input', e.target.value)} placeholder="选择需要整理的目录" /><button disabled={locked} onClick={() => void choose('input')}>浏览</button></div></label>
      <label className="checkbox-row"><input type="checkbox" checked={sameDir} disabled={locked} onChange={e => { setSameDir(e.target.checked); setPreview(null); setResult(null); }} /><span>原地整理（目标目录与源目录相同）</span></label>
      {!sameDir && <label>目标目录<div className="path-input"><input value={options.output} disabled={locked} onChange={e => change('output', e.target.value)} placeholder="选择输出目录" /><button disabled={locked} onClick={() => void choose('output')}>浏览</button></div></label>}
      <label>整理模式<select disabled={locked} value={options.mode} onChange={e => change('mode', e.target.value as OrganizeOptions['mode'])}><option value="smart">智能整理</option><option value="flat">全部提升</option><option value="empty">仅清理空目录</option></select></label>
      <label className="checkbox-row"><input type="checkbox" checked={options.mode === 'smart' && options.keep_top} disabled={locked || options.mode !== 'smart'} onChange={e => change('keep_top', e.target.checked)} /><span>保留顶层目录</span></label>
      <label className="checkbox-row"><input type="checkbox" checked={options.mode === 'empty' || options.clean_empty} disabled={locked || options.mode === 'empty'} onChange={e => change('clean_empty', e.target.checked)} /><span>整理后清理空目录</span></label>
      <label>同名冲突<select disabled={locked} value={options.conflict} onChange={e => change('conflict', e.target.value as OrganizeOptions['conflict'])}><option value="skip">跳过</option><option value="rename">重命名</option></select></label>
    </div><div className="utility-actions"><button className="button primary" disabled={locked} onClick={() => void runPreview()}>预览整理方案</button><button className="button secondary" disabled={locked} onClick={() => void recover()}>恢复上次整理</button></div>
    {error && <p role="alert" className="warning-note">{error}</p>}{busy && <p role="status">正在处理，请勿同时启动解压或其他整理任务…</p>}
    {preview && <div className="utility-result"><h3>预览清单</h3><p>扫描 {preview.scanned} 项 · 移动 {preview.moves} 项 · 冲突 {preview.conflicts} 项 · 空目录 {preview.empty_dirs} 个</p><div className="log-lines">{preview.items.slice(0, 200).map((item, index) => <div key={index}>{item.from} → {item.to} · {item.status}</div>)}{preview.items.length > 200 && <div>仅展示前 200 项，共 {preview.items.length} 项</div>}</div><button className="button primary" disabled={locked} onClick={() => void execute()}>确认执行</button></div>}
    {result && <div className="utility-result" role="status"><h3>处理结果</h3><p>移动 {result.moved} 项 · 清理 {result.removed} 个 · 跳过 {result.skipped} 项</p>{result.errors.length > 0 && <div className="log-lines">{result.errors.map((item, index) => <div key={index}>{item}</div>)}</div>}</div>}
  </section>;
}
