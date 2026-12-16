import { useEffect, useState } from 'react';
import { Copy, Eye, EyeOff, LockKeyhole, Pencil, Plus, Search, Settings2, Trash2, X } from 'lucide-react';
import { listen } from '@tauri-apps/api/event';
import { createBridge, type VaultList } from './bridge';
import './vault.css';

type Bridge = ReturnType<typeof createBridge>;
function message(error: unknown) { return error instanceof Error ? error.message : String(error); }
export function VaultPage({ bridge, blocked, onChange, standalone = false }: { bridge: Bridge; blocked: boolean; onChange: (list: VaultList) => void; standalone?: boolean }) {
  const [list, setList] = useState<VaultList | null>(null);
  const [search, setSearch] = useState('');
  const [selected, setSelected] = useState<string[]>([]);
  const [editing, setEditing] = useState<string | null>(null);
  const [label, setLabel] = useState('');
  const [password, setPassword] = useState('');
  const [visible, setVisible] = useState(false);
  const [revealed, setRevealed] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [showSettings, setShowSettings] = useState(false);
  const locked = busy || blocked;
  async function refresh() { const next = await bridge.vaultList(); setList(next); onChange(next); }
  useEffect(() => {
    let cancelled = false;
    void bridge.vaultList().then(next => { if (!cancelled) { setList(next); onChange(next); } }).catch(e => { if (!cancelled) setError(message(e)); });
    const unlisten = listen('vault-changed', () => { if (!cancelled) void refresh().catch(e => setError(message(e))); });
    return () => { cancelled = true; void unlisten.then(stop => stop()); };
  }, [bridge, onChange]);
  function close() { setEditing(null); setPassword(''); setLabel(''); setVisible(false); }
  async function begin(id: string) {
    if (locked) return;
    setError(''); setNotice(''); setBusy(true); close();
    try { const value = await bridge.vaultRead(id); setLabel(list?.entries.find(entry => entry.id === id)?.label || ''); setPassword(value); setEditing(id); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function save() {
    if (!password) { setError('请填写密码，备注可留空。'); return; }
    setError(''); setBusy(true);
    try {
      if (editing && editing !== 'new') await bridge.vaultUpdate({ id: editing, label: label.trim(), password });
      else await bridge.vaultSave({ label: label.trim(), password });
      close(); await refresh(); setNotice('密码已保存在本机。');
    } catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function remove(ids: string[]) {
    if (!ids.length || locked || !window.confirm(`确认删除 ${ids.length} 条密码记录？此操作无法撤销。`)) return;
    setError(''); setBusy(true);
    try { await bridge.vaultDelete(ids); close(); setSelected([]); setRevealed({}); await refresh(); setNotice('选中的密码已删除。'); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function copy(id: string) {
    if (locked) return;
    setError('');
    try { await navigator.clipboard.writeText(await bridge.vaultRead(id)); setNotice('密码已复制到剪贴板，请注意及时清除剪贴板内容。'); }
    catch (e) { setError(message(e)); }
  }
  async function reveal(id: string) {
    if (revealed[id]) { setRevealed(current => { const next = { ...current }; delete next[id]; return next; }); return; }
    try { const value = await bridge.vaultRead(id); setRevealed(current => ({ ...current, [id]: value })); }
    catch (e) { setError(message(e)); }
  }
  async function settings(key: 'auto_fill' | 'ask_save', value: boolean) {
    if (!list || locked) return;
    setError(''); setBusy(true);
    try { await bridge.vaultSettings(key === 'auto_fill' ? value : list.auto_fill, key === 'ask_save' ? value : list.ask_save); await refresh(); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  const entries = list?.entries.filter(item => (item.label || '无备注密码').toLocaleLowerCase().includes(search.toLocaleLowerCase())) || [];
  return <section className={`vault-page ${standalone ? 'vault-standalone' : ''}`}>
    <header className="vault-header"><div className="vault-mark"><LockKeyhole size={24} /></div><div><small>LOCAL PASSWORD VAULT</small><h2>本机密码库 · 密码管理</h2><p>安心存放每一把解压密钥，所有记录仅保留在本机。</p></div><span className="vault-total">{list?.entries.length || 0} 条记录</span></header>
    <div className="vault-toolbar"><div className="vault-search"><Search size={18} /><input aria-label="搜索密码备注" value={search} onChange={e => setSearch(e.target.value)} placeholder="搜索密码备注" /></div><button className="button primary" disabled={locked} onClick={() => { close(); setError(''); setEditing('new'); }}><Plus size={17} />新增密码</button><button className="button secondary" disabled={locked || !selected.length} onClick={() => void remove(selected)}><Trash2 size={16} />批量删除 ({selected.length})</button><button className="vault-icon-button" aria-label="密码库设置" onClick={() => setShowSettings(v => !v)}><Settings2 size={18} /></button></div>
    {showSettings && <div className="vault-settings"><label className="checkbox-row"><input type="checkbox" checked={!!list?.auto_fill} disabled={locked || !list} onChange={e => void settings('auto_fill', e.target.checked)} /><span>启动时自动填入最近使用的密码</span></label><label className="checkbox-row"><input type="checkbox" checked={!!list?.ask_save} disabled={locked || !list} onChange={e => void settings('ask_save', e.target.checked)} /><span>验证成功后询问是否保存密码</span></label><p>不会依次尝试密码库中的密码；仅在验证成功且有输出时更新最近使用。</p></div>}
    {error && <p role="alert" className="warning-note vault-alert">{error}</p>}{notice && <p role="status" className="field-hint vault-alert">{notice}</p>}
    <div className="vault-list"><div className="vault-list-title"><span>保存的密码</span><small>双击记录即可编辑</small></div>{entries.length === 0 && <div className="vault-empty"><LockKeyhole size={30} /><p>暂无匹配的密码记录</p><small>新增记录后，可在解压页面直接选用</small></div>}{entries.map(entry => <div className="vault-row" key={entry.id} onDoubleClick={() => void begin(entry.id)}><label><input type="checkbox" aria-label={`选择 ${entry.label}`} checked={selected.includes(entry.id)} disabled={locked} onChange={e => setSelected(old => e.target.checked ? [...old, entry.id] : old.filter(id => id !== entry.id))} /><span className="vault-entry-icon"><LockKeyhole size={18} /></span><span className="vault-entry-main"><strong>{entry.label || '无备注密码'}</strong><small title={revealed[entry.id] || ''}>{revealed[entry.id] || '••••••••••••'}</small></span></label><div className="vault-row-actions"><button aria-label={`显示 ${entry.label}`} disabled={locked} onClick={() => void reveal(entry.id)}>{revealed[entry.id] ? <EyeOff size={16} /> : <Eye size={16} />}<span>{revealed[entry.id] ? '隐藏' : '显示'}</span></button><button disabled={locked} onClick={() => void copy(entry.id)}><Copy size={16} /><span>复制</span></button><button disabled={locked} onClick={() => void begin(entry.id)}><Pencil size={16} /><span>编辑</span></button><button disabled={locked} onClick={() => void remove([entry.id])}><Trash2 size={16} /><span>删除</span></button></div></div>)}</div>
    {editing && <div className="vault-modal-backdrop" role="presentation" onMouseDown={event => { if (event.target === event.currentTarget && !busy) close(); }}><div className="vault-modal" role="dialog" aria-modal="true" aria-label={editing === 'new' ? '新增密码' : '编辑密码'}><div className="vault-modal-heading"><div><small>SECURE RECORD</small><h2>{editing === 'new' ? '新增密码' : '编辑密码'}</h2></div><button aria-label="关闭弹窗" disabled={busy} onClick={close}><X size={20} /></button></div><label>备注 <small>选填</small><input aria-label="密码备注" value={label} disabled={locked} onChange={e => setLabel(e.target.value)} placeholder="例如：照片备份" /></label><label>密码 <span className="vault-password-field"><input aria-label="密码内容" type={visible ? 'text' : 'password'} autoComplete="off" value={password} disabled={locked} onChange={e => setPassword(e.target.value)} placeholder="输入解压密码" /><button aria-label={visible ? '隐藏编辑密码' : '显示编辑密码'} onClick={() => setVisible(old => !old)}>{visible ? <EyeOff size={17} /> : <Eye size={17} />}</button></span></label><div className="vault-modal-actions"><button className="button secondary" disabled={busy} onClick={close}>取消</button><button className="button primary" disabled={busy || !password} onClick={() => void save()}>确认保存</button></div></div></div>}
  </section>;
}
