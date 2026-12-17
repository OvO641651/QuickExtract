import { useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type KeyboardEvent } from 'react';
import { ArrowDown, ArrowUp, Eye, EyeOff, GripVertical, LockKeyhole, Plus, RotateCcw, Trash2, X } from 'lucide-react';
import { createBridge, type Mode, type VaultEntry } from './bridge';
import './LayerPasswordEditor.css';

export interface LayerPasswordEditorProps {
  value: string[];
  onChange: (value: string[]) => void;
  disabled: boolean;
  mode: Mode;
}

// Passwords stay in the controlled value only: never store them in attributes, storage or diagnostics.
export function LayerPasswordEditor({ value, onChange, disabled, mode }: LayerPasswordEditorProps) {
  const [visible, setVisible] = useState<number[]>([]);
  const [vaultRow, setVaultRow] = useState<number | null>(null);
  const [vaultEntries, setVaultEntries] = useState<VaultEntry[]>([]);
  const [vaultError, setVaultError] = useState('');
  const request = useRef(0);
  const dragIndex = useRef<number | null>(null);
  useEffect(() => { return () => { request.current++; }; }, []);
  useEffect(() => { if (vaultRow !== null && vaultRow >= Math.max(1, value.length)) setVaultRow(null); }, [vaultRow, value.length]);

  function update(index: number, password: string) {
    if (disabled) return;
    const next = [...value];
    if (next.length === 0) next.push(password);
    else next[index] = password;
    onChange(next);
  }
  function remove(index: number) {
    if (disabled) return;
    onChange(value.filter((_, i) => i !== index));
    setVisible(old => old.filter(i => i !== index).map(i => i > index ? i - 1 : i));
    if (vaultRow === index) setVaultRow(null);
  }
  function move(from: number, to: number) {
    if (disabled || from < 0 || to < 0 || from >= value.length || to >= value.length || from === to) return;
    const next = [...value];
    next.splice(to, 0, next.splice(from, 1)[0]);
    onChange(next);
    setVisible(old => old.map(i => i === from ? to : from < to && i > from && i <= to ? i - 1 : from > to && i >= to && i < from ? i + 1 : i));
    setVaultRow(old => old === null ? null : old === from ? to : from < to && old > from && old <= to ? old - 1 : from > to && old >= to && old < from ? old + 1 : old);
  }
  function paste(event: ClipboardEvent<HTMLInputElement>, index: number) {
    if (disabled) return;
    const text = event.clipboardData.getData('text/plain');
    if (!/\r|\n/.test(text)) return; // Normal paste keeps caret placement inside one password.
    event.preventDefault();
    const layers = text.replace(/\r\n?/g, '\n').split('\n');
    onChange(value.length ? [...value.slice(0, index), ...layers, ...value.slice(index + 1)] : layers);
    setVisible([]);
    setVaultRow(null);
  }
  function stopShortcut(event: KeyboardEvent<HTMLInputElement>) {
    // App owns Ctrl+Enter to launch a task; it must never launch while editing a password.
    if (event.ctrlKey && event.key === 'Enter') event.stopPropagation();
  }
  async function openVault(index: number) {
    if (disabled || mode !== 'desktop') return;
    if (vaultRow === index) { setVaultRow(null); request.current++; return; }
    setVaultRow(index);
    setVaultEntries([]);
    setVaultError('');
    const current = ++request.current;
    try {
      const list = await createBridge(mode).vaultList();
      if (request.current === current) setVaultEntries(list.entries);
    } catch {
      if (request.current === current) setVaultError('无法读取本机密码库，请稍后重试。');
    }
  }
  function drop(event: DragEvent<HTMLDivElement>, index: number) {
    event.preventDefault();
    const from = dragIndex.current;
    dragIndex.current = null;
    if (from !== null) move(from, index);
  }
  const rows = value.length || 1;
  return <div className="layer-password-editor" aria-label="分层解压密码（外到内）">
    <div className="layer-password-toolbar"><span>外层 → 内层 · 每行对应一层，空行表示该层无密码</span><div>
      <button type="button" disabled={disabled || value.length < 2} onClick={() => { onChange([...value].reverse()); setVisible(old => old.map(i => value.length - 1 - i)); setVaultRow(null); }}><RotateCcw size={15} />反转顺序</button>
      <button type="button" disabled={disabled} onClick={() => onChange(value.length ? [...value, ''] : ['', ''])}><Plus size={15} />增加一层</button>
      <button type="button" disabled={disabled || value.length === 0} onClick={() => { onChange([]); setVisible([]); setVaultRow(null); request.current++; }}><Trash2 size={15} />全部清空</button>
    </div></div>
    <div className="layer-password-list">{Array.from({ length: rows }, (_, index) => <div className="layer-password-row" key={index} onDragOver={event => { if (!disabled && dragIndex.current !== null) event.preventDefault(); }} onDrop={event => drop(event, index)}>
      <span className="layer-password-index">{index + 1}</span>
      <button type="button" className="layer-password-grip" aria-label={`拖动第 ${index + 1} 层排序`} title="拖动排序" disabled={disabled || value.length < 2} draggable={!disabled && value.length > 1} onDragStart={event => { dragIndex.current = index; event.dataTransfer.effectAllowed = 'move'; event.dataTransfer.setData('text/plain', String(index)); }} onDragEnd={() => { dragIndex.current = null; }}><GripVertical size={16} /></button>
      <input aria-label={`第 ${index + 1} 层密码`} type={visible.includes(index) ? 'text' : 'password'} autoComplete="new-password" spellCheck={false} disabled={disabled} value={value[index] ?? ''} placeholder={index === 0 ? '输入外层密码；可粘贴多行批量添加' : '留空表示该层无密码'} onChange={event => update(index, event.target.value)} onPaste={event => paste(event, index)} onKeyDown={stopShortcut} />
      <button type="button" className="layer-password-icon" aria-label={`${visible.includes(index) ? '隐藏' : '显示'}第 ${index + 1} 层密码`} disabled={disabled} onClick={() => setVisible(old => old.includes(index) ? old.filter(i => i !== index) : [...old, index])}>{visible.includes(index) ? <EyeOff size={16} /> : <Eye size={16} />}</button>
      {mode === 'desktop' && <button type="button" className="layer-password-icon" aria-label={`从本机密码库选择第 ${index + 1} 层密码`} aria-expanded={vaultRow === index} disabled={disabled} onClick={() => void openVault(index)}><LockKeyhole size={16} /></button>}
      <button type="button" className="layer-password-icon" aria-label={`清空第 ${index + 1} 层密码`} title="清空（保留空层）" disabled={disabled || !value[index]} onClick={() => update(index, '')}><X size={16} /></button>
      <button type="button" className="layer-password-icon" aria-label={`上移第 ${index + 1} 层`} disabled={disabled || index === 0 || value.length < 2} onClick={() => move(index, index - 1)}><ArrowUp size={16} /></button>
      <button type="button" className="layer-password-icon" aria-label={`下移第 ${index + 1} 层`} disabled={disabled || index >= value.length - 1} onClick={() => move(index, index + 1)}><ArrowDown size={16} /></button>
      <button type="button" className="layer-password-icon" aria-label={`删除第 ${index + 1} 层`} title="删除整层" disabled={disabled || value.length === 0} onClick={() => remove(index)}><Trash2 size={16} /></button>
      {vaultRow === index && <div className="layer-password-vault" role="group" aria-label={`第 ${index + 1} 层本机密码库`}><div className="layer-password-vault-heading">本机密码库 <button type="button" aria-label="关闭密码库选项" onClick={() => { setVaultRow(null); request.current++; }}><X size={15} /></button></div>{vaultError && <p role="alert">{vaultError}</p>}{!vaultError && !vaultEntries.length && <p>暂无可选密码</p>}{vaultEntries.map((entry, i) => <button type="button" key={entry.id} onClick={() => { update(index, entry.password); setVaultRow(null); }}><LockKeyhole size={14} />{entry.label || `密码库条目 ${i + 1}`}</button>)}</div>}
    </div>)}</div>
    <p className="layer-password-help">批量粘贴会按换行拆成多层，保留首尾空格与空行；清空只清除本层密码，删除会移除整层。密码仅随本次任务提交。</p>
  </div>;
}
