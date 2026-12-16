import { useEffect, useState } from 'react';
import { createBridge, type VaultList } from './bridge';

type Bridge = ReturnType<typeof createBridge>;
function message(error: unknown) { return error instanceof Error ? error.message : String(error); }
export function VaultPage({ bridge, blocked, onChange }: { bridge: Bridge; blocked: boolean; onChange: (list: VaultList) => void }) {
  const [list, setList] = useState<VaultList | null>(null);
  const [search, setSearch] = useState('');
  const [selected, setSelected] = useState<string[]>([]);
  const [editing, setEditing] = useState<string | null>(null);
  const [label, setLabel] = useState('');
  const [password, setPassword] = useState('');
  const [visible, setVisible] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const locked = busy || blocked;
  async function refresh() { const next = await bridge.vaultList(); setList(next); onChange(next); }
  useEffect(() => { let cancelled = false; void bridge.vaultList().then(next => { if (!cancelled) { setList(next); onChange(next); } }).catch(e => { if (!cancelled) setError(message(e)); }); return () => { cancelled = true; }; }, [bridge, onChange]);
  function close() { setEditing(null); setPassword(''); setLabel(''); setVisible(false); }
  async function begin(id: string) {
    if (locked) return;
    setError(''); setNotice(''); setBusy(true); close();
    try { const value = await bridge.vaultRead(id); setLabel(list?.entries.find(entry => entry.id === id)?.label || ''); setPassword(value); setEditing(id); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function save() {
    if (!label.trim() || !password) { setError('请填写备注和密码。'); return; }
    setError(''); setBusy(true);
    try { await bridge.vaultSave({ ...(editing && editing !== 'new' ? { id: editing } : {}), label: label.trim(), password }); close(); await refresh(); setNotice('密码已保存在本机。'); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function remove(ids: string[]) {
    if (!ids.length || locked || !window.confirm(`确认删除 ${ids.length} 条密码记录？此操作无法撤销。`)) return;
    setError(''); setBusy(true);
    try { await bridge.vaultDelete(ids); close(); setSelected([]); await refresh(); setNotice('选中的密码已删除。'); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function copy(id: string) {
    if (locked) return;
    setError('');
    try { await navigator.clipboard.writeText(await bridge.vaultRead(id)); setNotice('密码已复制到剪贴板，请注意及时清除剪贴板内容。'); }
    catch (e) { setError(message(e)); }
  }
  async function settings(key: 'auto_fill' | 'ask_save', value: boolean) {
    if (!list || locked) return;
    setError(''); setBusy(true);
    try { await bridge.vaultSettings(key === 'auto_fill' ? value : list.auto_fill, key === 'ask_save' ? value : list.ask_save); await refresh(); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  const entries = list?.entries.filter(item => item.label.toLocaleLowerCase().includes(search.toLocaleLowerCase())) || [];
  return <section className="card utility-card"><div className="section-heading"><span className="step">01</span><h2>本机密码库</h2><span className="section-caption">仅桌面版</span></div>
    <p className="field-hint">只有密码验证成功且产生文件时，才更新最近使用；不会依次尝试密码库中的密码。</p>
    <div className="utility-fields"><label className="checkbox-row"><input type="checkbox" checked={!!list?.auto_fill} disabled={locked || !list} onChange={e => void settings('auto_fill', e.target.checked)} /><span>启动时自动填入最近使用的密码</span></label><label className="checkbox-row"><input type="checkbox" checked={!!list?.ask_save} disabled={locked || !list} onChange={e => void settings('ask_save', e.target.checked)} /><span>验证成功后询问是否保存密码</span></label><input aria-label="搜索密码备注" value={search} onChange={e => setSearch(e.target.value)} placeholder="搜索备注" /></div>
    <div className="utility-actions"><button className="button primary" disabled={locked} onClick={() => { close(); setEditing('new'); }}>新增密码</button><button className="button secondary" disabled={locked || selected.length === 0} onClick={() => void remove(selected)}>批量删除 ({selected.length})</button></div>
    {error && <p role="alert" className="warning-note">{error}</p>}{notice && <p role="status" className="field-hint">{notice}</p>}
    <div className="vault-list">{entries.length === 0 && <p className="field-hint">暂无匹配的密码备注。</p>}{entries.map(entry => <div className="vault-row" key={entry.id}><label><input type="checkbox" aria-label={`选择 ${entry.label}`} checked={selected.includes(entry.id)} disabled={locked} onChange={e => setSelected(old => e.target.checked ? [...old, entry.id] : old.filter(id => id !== entry.id))} /><strong>{entry.label}</strong></label><div><button disabled={locked} onClick={() => void copy(entry.id)}>复制</button><button disabled={locked} onClick={() => void begin(entry.id)}>编辑</button><button disabled={locked} onClick={() => void remove([entry.id])}>删除</button></div></div>)}</div>
    {editing && <div className="utility-result"><h3>{editing === 'new' ? '新增密码' : '编辑密码'}</h3><div className="utility-fields"><label>备注<input value={label} disabled={locked} onChange={e => setLabel(e.target.value)} placeholder="例如：旧相册" /></label><label>密码<div className="password-input"><input type={visible ? 'text' : 'password'} autoComplete="off" value={password} disabled={locked} onChange={e => setPassword(e.target.value)} /><button onClick={() => setVisible(old => !old)}>{visible ? '隐藏' : '显示'}</button></div></label></div><div className="utility-actions"><button className="button primary" disabled={locked} onClick={() => void save()}>保存</button><button className="button secondary" disabled={locked} onClick={close}>取消</button></div></div>}
  </section>;
}
