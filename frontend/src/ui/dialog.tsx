// In-app dialogs in Orchid's own style, replacing the browser's confirm()
// and prompt() (which showed "127.0.0.1:8000 says"). Call confirmDialog() or
// promptDialog() from anywhere and await the answer; <DialogHost /> (mounted
// once in App) draws whichever is open.
import { useEffect, useRef, useState, useSyncExternalStore } from 'react';

interface Base {
  title: string;
  body?: string;
  confirmLabel?: string;
  cancelLabel?: string;
  /** Red confirm button for destructive actions. */
  danger?: boolean;
}
interface ConfirmReq extends Base {
  kind: 'confirm';
  resolve: (ok: boolean) => void;
}
interface PromptReq extends Base {
  kind: 'prompt';
  label?: string;
  initial?: string;
  placeholder?: string;
  resolve: (value: string | null) => void;
}
type Req = ConfirmReq | PromptReq;

let current: Req | null = null;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

function open(req: Req) {
  // A second dialog while one is open: the first one counts as cancelled.
  if (current) close(null);
  current = req;
  emit();
}

function close(answer: boolean | string | null) {
  const req = current;
  if (!req) return;
  current = null;
  emit();
  if (req.kind === 'confirm') req.resolve(answer === true);
  else req.resolve(typeof answer === 'string' ? answer : null);
}

export function confirmDialog(opts: Base): Promise<boolean> {
  return new Promise((resolve) => open({ ...opts, kind: 'confirm', resolve }));
}

export function promptDialog(opts: Base & { label?: string; initial?: string; placeholder?: string }): Promise<string | null> {
  return new Promise((resolve) => open({ ...opts, kind: 'prompt', resolve }));
}

export function DialogHost() {
  const req = useSyncExternalStore(subscribe, () => current);
  const [value, setValue] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const okRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!req) return;
    if (req.kind === 'prompt') {
      setValue(req.initial || '');
      setTimeout(() => inputRef.current?.select(), 0);
    } else {
      setTimeout(() => okRef.current?.focus(), 0);
    }
  }, [req]);

  if (!req) return null;
  const accept = () => close(req.kind === 'confirm' ? true : value.trim() ? value.trim() : null);

  return (
    <div
      className="fixed inset-0 z-[80] flex items-center justify-center bg-black/50 backdrop-blur-[2px] animate-pop-in"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) close(null);
      }}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === 'Escape') close(null);
        else if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          accept();
        }
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="orchid-dialog-title"
        className="w-[min(440px,calc(100vw-32px))] rounded-xl bg-obsidian-surface border border-obsidian-border shadow-2xl p-5 space-y-3"
      >
        <h2 id="orchid-dialog-title" className="text-sm font-semibold text-obsidian-text">
          {req.title}
        </h2>
        {req.body && <p className="text-xs leading-relaxed text-obsidian-muted whitespace-pre-line">{req.body}</p>}
        {req.kind === 'prompt' && (
          <label className="block space-y-1">
            {req.label && <span className="text-[11px] text-obsidian-muted">{req.label}</span>}
            <input
              ref={inputRef}
              value={value}
              placeholder={req.placeholder}
              onChange={(e) => setValue(e.target.value)}
              className="w-full h-8 px-2.5 rounded-md bg-obsidian-bg border border-obsidian-border text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
            />
          </label>
        )}
        <div className="flex justify-end gap-2 pt-1">
          <button
            type="button"
            onClick={() => close(null)}
            className="h-8 px-3 rounded-md border border-obsidian-border text-xs text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
          >
            {req.cancelLabel || 'Cancel'}
          </button>
          <button
            ref={okRef}
            type="button"
            onClick={accept}
            className={`h-8 px-3 rounded-md text-xs font-medium text-white transition ${
              req.danger ? 'bg-orchid-crimson/90 hover:bg-orchid-crimson' : 'bg-orchid-blue hover:bg-blue-500'
            }`}
          >
            {req.confirmLabel || 'OK'}
          </button>
        </div>
      </div>
    </div>
  );
}
