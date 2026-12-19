import { useCallback, useEffect, useState } from 'react';
import type { CacheCleanResult, CacheEmptyCandidate, CacheEntry } from './bridge';
import { createBridge } from './bridge';
import { cacheBytes } from './CachePathSelector';
import './cache.css';

type Bridge = ReturnType<typeof createBridge>;
export function CacheManager({ bridge, active = false }: { bridge: Bridge; active?: boolean }) {
  const [entries, setEntries] = useState<CacheEntry[]>([]);
  const [selected, setSelected] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [error, setError] = useState('');
  const [result, setResult] = useState<CacheCleanResult | null>(null);
  const [ready, setReady] = useState(false);
  const [legacyId, setLegacyId] = useState<string | null>(null);
  const [confirmation, setConfirmation] = useState('');
  const [emptyRoot, setEmptyRoot] = useState('');
  const [emptyCandidates, setEmptyCandidates] = useState<CacheEmptyCandidate[] | null>(null);
  const [emptySelected, setEmptySelected] = useState<string[]>([]);
  const [emptyResult, setEmptyResult] = useState<{ removed: number; errors: string[] } | null>(null);
  const [markerRoot, setMarkerRoot] = useState('');
  const [markerCandidates, setMarkerCandidates] = useState<CacheEmptyCandidate[]>([]);
  const [markerSelected, setMarkerSelected] = useState<string[]>([]);
  const [markerResult, setMarkerResult] = useState<{ removed: number; errors: string[] } | null>(null);
  const scan = useCallback(async () => {
    setLoading(true);
    try {
      const list = await bridge.cacheList();
      setEntries(list); setSelected(ids => ids.filter(id => list.some(entry => entry.id === id && entry.cleanable && entry.status !== 'active' && entry.status !== 'legacy')));
      setLegacyId(id => id && list.some(entry => entry.id === id && entry.status === 'legacy' && entry.cleanable) ? id : null);
      setReady(true); setError('');
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setLoading(false); }
  }, [bridge]);
  useEffect(() => { void scan(); }, [scan]);
  const cleanable = entries.filter(entry => entry.cleanable && entry.status !== 'active' && entry.status !== 'legacy');
  const total = entries.reduce((sum, entry) => sum + entry.bytes, 0);
  async function clean() {
    const ids = selected.filter(id => cleanable.some(item => item.id === id));
    if (!ids.length || !window.confirm(`确认清理选中的 ${ids.length} 项缓存？仅清理可安全释放的缓存；运行中的缓存不会删除。`)) return;
    setCleaning(true); setResult(null); setError('');
    try { const outcome = await bridge.cacheClean(ids); setResult(outcome); setSelected([]); await scan(); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setCleaning(false); }
  }
  async function cleanLegacy() {
    if (!legacyId || confirmation !== legacyId || !entries.some(entry => entry.id === legacyId && entry.status === 'legacy' && entry.cleanable)) return;
    setCleaning(true); setResult(null); setError('');
    try { const outcome = await bridge.cacheCleanLegacy(legacyId, confirmation); setResult(outcome); setLegacyId(null); setConfirmation(''); await scan(); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setCleaning(false); }
  }
  async function scanEmpty(root = emptyRoot) {
    if (!root.trim()) { setError('请先选择要搜索的目录。'); return; }
    setLoading(true); setEmptyCandidates(null); setEmptySelected([]); setEmptyResult(null); setError('');
    try { setEmptyCandidates(await bridge.cacheEmptyScan(root.trim())); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setLoading(false); }
  }
  async function cleanEmpty() {
    const ids = emptySelected.filter(id => emptyCandidates?.some(item => item.id === id));
    if (!ids.length || !window.confirm(`确认清理已选中的 ${ids.length} 个空缓存目录？`)) return;
    setCleaning(true); setError(''); setEmptyResult(null);
    try { setEmptyResult(await bridge.cacheEmptyClean(ids)); setEmptySelected([]); setEmptyCandidates(null); await scan(); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setCleaning(false); }
  }
  async function scanMarkers() {
    if (!markerRoot.trim()) return;
    setLoading(true); setMarkerCandidates([]); setMarkerSelected([]); setError('');
    try { setMarkerCandidates(await bridge.resultMarkerScan(markerRoot.trim())); }
    catch (failure) { setError(failure instanceof Error ? failure.message : String(failure)); }
    finally { setLoading(false); }
  }
  async function cleanMarkers() {
    if (!markerSelected.length || !window.confirm(`确认移除 ${markerSelected.length} 个旧结果标记？索引保留，内容不会删除。`)) return;
    setCleaning(true); setError('');
    try { setMarkerResult(await bridge.resultMarkerClean(markerSelected)); setMarkerCandidates([]); setMarkerSelected([]); }
    catch (failure) { setError(failure instanceof Error ? failure.message : String(failure)); }
    finally { setCleaning(false); }
  }
  return <section className="cache-manager" aria-label="缓存管理"><div className="cache-heading"><strong>缓存管理</strong><span>{ready ? `${entries.length} 项 · 当前占用 ${cacheBytes(total)}` : '正在扫描历史缓存'}</span></div>
    {ready && entries.some(entry => entry.status === 'legacy' || entry.status === 'pending') && <p className="warning-note" role="status">发现旧任务残留或待清理缓存。旧缓存必须逐项输入 ID 单独确认；活动任务不会被删除。</p>}
    <div className="cache-toolbar"><button className="button secondary small" disabled={loading || cleaning} onClick={() => void scan()}>{loading ? '扫描中…' : '重新扫描'}</button><button className="button secondary small" disabled={loading || cleaning || !cleanable.length} onClick={() => setSelected(cleanable.map(item => item.id))}>选择可清理项</button><button className="button secondary small" disabled={loading || cleaning || !selected.length} onClick={() => void clean()}>{cleaning ? '清理中…' : `清理所选（${selected.length}）`}</button></div>
    {ready && entries.length === 0 && <p className="field-hint">暂无缓存记录。</p>}
    {entries.length > 0 && <div className="cache-list">{entries.map(entry => <div className="cache-entry" key={entry.id}><label><input type="checkbox" aria-label={`选择缓存 ${entry.id}`} checked={selected.includes(entry.id)} disabled={loading || cleaning || !entry.cleanable || entry.status === 'active' || entry.status === 'legacy'} onChange={e => setSelected(old => e.target.checked ? [...old, entry.id] : old.filter(id => id !== entry.id))} /><span title={entry.path}>{entry.path}</span></label><small>{({ active: '运行中', pending: '待清理', legacy: '旧任务残留', blocked: '不可清理' } as Record<CacheEntry['status'], string>)[entry.status]} · {entry.files} 个文件 · {cacheBytes(entry.bytes)}</small><button className="button secondary small" onClick={() => void bridge.cacheOpen(entry.id).catch(e => setError(e instanceof Error ? e.message : String(e)))}>打开位置</button>{entry.status === 'legacy' && entry.cleanable && <button className="button secondary small" disabled={loading || cleaning} onClick={() => { setLegacyId(entry.id); setConfirmation(''); }}>单独确认清理旧缓存</button>}</div>)}</div>}
    {legacyId && <div className="cache-legacy-confirm" role="group" aria-label="旧缓存清理确认"><strong>单独确认旧缓存</strong><p className="warning-note">旧缓存不可加入普通批量清理。确认此项不再由任务使用后，完整输入下方 ID 才能清理。</p><code>{legacyId}</code><label>输入上方缓存 ID<input autoComplete="off" value={confirmation} onChange={e => setConfirmation(e.target.value)} aria-label="输入旧缓存 ID 确认" /></label><div className="cache-toolbar"><button className="button danger small" disabled={loading || cleaning || confirmation !== legacyId} onClick={() => void cleanLegacy()}>确认清理此旧缓存</button><button className="button secondary small" onClick={() => { setLegacyId(null); setConfirmation(''); }}>取消</button></div></div>}
    <fieldset className="cache-empty" disabled={loading || cleaning || active}><legend>查找空缓存目录</legend><p className="field-hint">仅扫描指定目录内可识别的空缓存；不会自动选择或清理。</p><div className="cache-custom"><label className="cache-field">搜索目录<input aria-label="空缓存搜索目录" value={emptyRoot} onChange={e => { setEmptyRoot(e.target.value); setEmptyCandidates(null); setEmptySelected([]); }} placeholder="选择要检查的目录" /></label><button className="button secondary small" onClick={() => void bridge.pickDirectory().then(root => { if (typeof root === 'string') { setEmptyRoot(root); setEmptyCandidates(null); setEmptySelected([]); } }).catch(e => setError(e instanceof Error ? e.message : String(e)))}>选择目录</button><button className="button secondary small" disabled={!emptyRoot.trim()} onClick={() => void scanEmpty()}>扫描预览</button></div>{emptyCandidates !== null && <><p role="status" className="field-hint">找到 {emptyCandidates.length} 个空缓存目录，请逐项确认。</p><div className="cache-list">{emptyCandidates.map(item => <label className="cache-entry" key={item.id}><span><input type="checkbox" checked={emptySelected.includes(item.id)} onChange={e => setEmptySelected(old => e.target.checked ? [...old, item.id] : old.filter(id => id !== item.id))} />{item.path}</span></label>)}</div><button className="button danger small" disabled={active || !emptySelected.length} onClick={() => void cleanEmpty()}>确认清理所选（{emptySelected.length}）</button></>}{emptyResult && <p role="status" className="field-hint">已移除 {emptyResult.removed} 项{emptyResult.errors.length ? `；失败：${emptyResult.errors.join('；')}` : '。'}</p>}</fieldset>
    <fieldset className="cache-empty" disabled={loading || cleaning || active}><legend>历史结果标记</legend><div className="cache-custom"><label className="cache-field">搜索目录<input aria-label="历史结果标记搜索目录" value={markerRoot} onChange={event => { setMarkerRoot(event.target.value); setMarkerCandidates([]); setMarkerSelected([]); setMarkerResult(null); }} placeholder="选择要检查的目录" /></label><button className="button secondary small" onClick={() => void bridge.pickDirectory().then(path => { if (typeof path === 'string') { setMarkerRoot(path); setMarkerCandidates([]); setMarkerSelected([]); setMarkerResult(null); } }).catch(failure => setError(String(failure)))}>选择目录</button><button className="button secondary small" disabled={!markerRoot.trim()} onClick={() => void scanMarkers()}>扫描预览</button></div>{markerCandidates.length > 0 && <><div className="cache-list">{markerCandidates.map(item => <label className="cache-entry" key={item.id}><span><input type="checkbox" checked={markerSelected.includes(item.id)} onChange={event => setMarkerSelected(previous => event.target.checked ? [...previous, item.id] : previous.filter(id => id !== item.id))} />{item.path}</span></label>)}</div><button className="button danger small" disabled={!markerSelected.length} onClick={() => void cleanMarkers()}>确认移除所选标记</button></>}{markerResult && <p role="status" className="field-hint">已移除 {markerResult.removed} 项{markerResult.errors.length ? `；失败：${markerResult.errors.join('；')}` : ''}</p>}</fieldset>
    {result && <p role="status" className="field-hint">本次释放 {cacheBytes(result.released_bytes)}；待清理 {cacheBytes(result.pending_bytes)}。{result.errors.length ? `部分失败：${result.errors.join('；')}` : '清理完成。'}</p>}
    {error && <p role="alert" className="warning-note">缓存操作失败：{error}</p>}
    {active && <p className="field-hint">运行中的任务正在使用缓存，请勿手动删除。</p>}
  </section>;
}
