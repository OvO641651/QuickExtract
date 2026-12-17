export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label: string;
}

/** Shared geometry with legacy .toggle buttons, including destructive-option color. */
export function Switch({ checked, onChange, disabled = false, label }: SwitchProps) {
  return <button type="button" role="switch" aria-label={label} aria-checked={checked} className={`toggle ${checked ? 'on' : ''}`} disabled={disabled} onClick={() => onChange(!checked)}><span aria-hidden="true" /></button>;
}
