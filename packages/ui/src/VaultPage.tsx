import { useEffect, useState } from 'react';
import { Copy, LockKeyhole, Pencil, Plus, Search, Trash2, X } from 'lucide-react';
import { listen } from '@tauri-apps/api/event';
import { createBridge, type VaultList } from './bridge';
import './vault.css';

type Bridge = ReturnType<typeof createBridge>;
function message(error: unknown) { return error instanceof Error ? error.message : String(error); }
export function VaultPage({ bridge, blocked, onChange, standalone = false }: { bridge: Bridge; blocked: boolean; onChange: (list: VaultList) => void; standalone?: boolean }) {
  const [list, setList] = useState<VaultList | null>(null);
  const [search, setSearch] = useState('');
  const [editing, setEditing] = useState<string | null>(null);
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const locked = busy || blocked;
  async function refresh() { const next = await bridge.vaultList(); setList(next); onChange(next); }
  useEffect(() => {
    let cancelled = false;
    void bridge.vaultList().then(next => { if (!cancelled) { setList(next); onChange(next); } }).catch(e => { if (!cancelled) setError(message(e)); });
    const unlisten = listen('vault-changed', () => { if (!cancelled) void refresh().catch(e => setError(message(e))); });
    return () => { cancelled = true; void unlisten.then(stop => stop()); };
  }, [bridge, onChange]);
  function close() { setEditing(null); setPassword(''); }
  function begin(id: string) {
    if (locked) return;
    const entry = list?.entries.find(item => item.id === id);
    if (!entry) return;
    setError(''); setNotice(''); setPassword(entry.password); setEditing(id);
  }
  async function save() {
    if (!password) { setError('请填写密码。'); return; }
    setError(''); setBusy(true);
    try {
      if (editing && editing !== 'new') await bridge.vaultUpdate({ id: editing, label: '', password });
      else await bridge.vaultSave({ label: '', password });
      close(); await refresh(); setNotice('密码已保存在本机。');
    } catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function remove(id: string) {
    if (locked || !window.confirm('确认删除这条密码记录？此操作无法撤销。')) return;
    setError(''); setBusy(true);
    try { await bridge.vaultDelete([id]); close(); await refresh(); setNotice('密码已删除。'); }
    catch (e) { setError(message(e)); }
    finally { setBusy(false); }
  }
  async function copy(passwordToCopy: string) {
    try { await navigator.clipboard.writeText(passwordToCopy); setNotice('密码已复制到剪贴板。'); }
    catch (e) { setError(message(e)); }
  }
  const entries = list?.entries.filter(item => item.password.toLocaleLowerCase().includes(search.toLocaleLowerCase())) || [];
  return <section className={`vault-page ${standalone ? 'vault-standalone' : ''}`}>
    <header className="vault-header"><div className="vault-mark"><LockKeyhole size={24} /></div><div><h2>本机密码库</h2><p>解压密码保存在本机，记录以明文显示，便于直接查找与使用。</p></div><span className="vault-total">{list?.entries.length || 0} 条记录</span></header>
    <div className="vault-toolbar"><div className="vault-search"><Search size={18} /><input aria-label="搜索密码" value={search} onChange={e => setSearch(e.target.value)} placeholder="搜索密码内容" /></div><button className="button primary" disabled={locked} onClick={() => { close(); setError(''); setEditing('new'); }}><Plus size={17} />新增密码</button></div>
    {error && <p role="alert" className="warning-note vault-alert">{error}</p>}{notice && <p role="status" className="field-hint vault-alert">{notice}</p>}
    <div className="vault-list"><div className="vault-list-title"><span>保存的密码</span><small>点击编辑可修改密码</small></div>{entries.length === 0 && <div className="vault-empty"><LockKeyhole size={30} /><p>暂无匹配的密码记录</p><small>新增记录后，可在解压页面直接选用</small></div>}{entries.map(entry => <div className="vault-row" key={entry.id}><span className="vault-password" title={entry.password}>{entry.password}</span><div className="vault-row-actions"><button disabled={locked} onClick={() => void copy(entry.password)}><Copy size={16} /><span>复制</span></button><button disabled={locked} onClick={() => begin(entry.id)}><Pencil size={16} /><span>编辑</span></button><button disabled={locked} onClick={() => void remove(entry.id)}><Trash2 size={16} /><span>删除</span></button></div></div>)}</div>
    {editing && <div className="vault-modal-backdrop" role="presentation" onMouseDown={event => { if (event.target === event.currentTarget && !busy) close(); }}><div className="vault-modal" role="dialog" aria-modal="true" aria-label={editing === 'new' ? '新增密码' : '编辑密码'}><div className="vault-modal-heading"><h2>{editing === 'new' ? '新增密码' : '编辑密码'}</h2><button aria-label="关闭弹窗" disabled={busy} onClick={close}><X size={20} /></button></div><label>密码<input className="vault-password-input" aria-label="密码内容" type="text" autoComplete="off" value={password} disabled={locked} onChange={e => setPassword(e.target.value)} placeholder="输入解压密码" /></label><div className="vault-modal-actions"><button className="button secondary" disabled={busy} onClick={close}>取消</button><button className="button primary" disabled={busy || !password} onClick={() => void save()}>确认保存</button></div></div></div>}
  </section>;
}
