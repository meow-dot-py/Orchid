// Find in chat, Ctrl+Shift+F (checklist E9): highlights the next match in
// the page and scrolls to it; Shift+Enter goes back.
import { useEffect, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, X } from 'lucide-react';

type FindFn = (s: string, caseSensitive: boolean, backwards: boolean, wrap: boolean) => boolean;

export function FindBar({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [text, setText] = useState('');
  const [missing, setMissing] = useState(false);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (open) requestAnimationFrame(() => ref.current?.select());
  }, [open]);
  if (!open) return null;

  const find = (backwards: boolean) => {
    if (!text) return;
    const fn = (window as unknown as { find?: FindFn }).find;
    const hit = fn ? fn(text, false, backwards, true) : false;
    setMissing(!hit);
    ref.current?.focus();
  };

  return (
    <div className="absolute top-2 right-4 z-30 flex items-center gap-1 rounded-lg bg-obsidian-surface border border-obsidian-border shadow-xl px-2 py-1">
      <input
        ref={ref}
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          setMissing(false);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            find(e.shiftKey);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            onClose();
          }
        }}
        placeholder="Find in chat"
        className={`w-48 h-7 bg-transparent text-xs focus:outline-none ${missing ? 'text-orchid-crimson' : 'text-obsidian-text'}`}
      />
      {missing && <span className="text-[10px] text-orchid-crimson">no match</span>}
      <button type="button" title="Previous (Shift+Enter)" onClick={() => find(true)} className="p-1 text-obsidian-muted hover:text-obsidian-text">
        <ChevronUp className="w-3.5 h-3.5" />
      </button>
      <button type="button" title="Next (Enter)" onClick={() => find(false)} className="p-1 text-obsidian-muted hover:text-obsidian-text">
        <ChevronDown className="w-3.5 h-3.5" />
      </button>
      <button type="button" title="Close (Esc)" onClick={onClose} className="p-1 text-obsidian-muted hover:text-obsidian-text">
        <X className="w-3.5 h-3.5" />
      </button>
    </div>
  );
}
