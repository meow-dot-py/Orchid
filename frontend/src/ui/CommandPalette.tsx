// Command palette, Ctrl+K (checklist I1): chats, actions, settings sections
// and models in one searchable list.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Search } from 'lucide-react';

export interface PaletteItem {
  id: string;
  group: string;
  label: string;
  hint?: string;
  run: () => void;
}

/** Every query word must appear, in order of best match: label start first. */
function score(item: PaletteItem, words: string[]): number {
  const text = `${item.label} ${item.hint || ''} ${item.group}`.toLowerCase();
  if (!words.every((w) => text.includes(w))) return -1;
  return item.label.toLowerCase().startsWith(words[0] || '') ? 2 : 1;
}

export function CommandPalette({ open, items, onClose }: { open: boolean; items: PaletteItem[]; onClose: () => void }) {
  const [query, setQuery] = useState('');
  const [cursor, setCursor] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  // Before the next key can arrive: what is typed right after the shortcut is
  // for here, all of it.
  useLayoutEffect(() => {
    if (open) {
      setQuery('');
      setCursor(0);
      inputRef.current?.focus();
    }
  }, [open]);

  const list = useMemo(() => {
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    return items
      .map((it) => ({ it, s: words.length ? score(it, words) : 1 }))
      .filter((x) => x.s >= 0)
      .sort((a, b) => b.s - a.s)
      .slice(0, 60)
      .map((x) => x.it);
  }, [items, query]);
  useEffect(() => setCursor(0), [query]);

  if (!open) return null;
  const pick = (it?: PaletteItem) => {
    if (!it) return;
    onClose();
    it.run();
  };

  let lastGroup = '';
  return (
    <div onClick={(e) => e.target === e.currentTarget && onClose()} className="fixed inset-0 z-[70] bg-black/50 flex items-start justify-center pt-[12vh] px-4">
      <div
        className="w-full max-w-xl rounded-xl bg-obsidian-surface border border-obsidian-border shadow-2xl overflow-hidden"
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown') {
            e.preventDefault();
            setCursor((c) => Math.min(c + 1, list.length - 1));
          } else if (e.key === 'ArrowUp') {
            e.preventDefault();
            setCursor((c) => Math.max(c - 1, 0));
          } else if (e.key === 'Enter') {
            e.preventDefault();
            pick(list[cursor]);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            onClose();
          }
        }}
      >
        <div className="flex items-center gap-2 px-3 h-11 border-b border-obsidian-border">
          <Search className="w-4 h-4 text-obsidian-muted" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search chats, actions, settings, models"
            className="flex-1 bg-transparent text-sm text-obsidian-text focus:outline-none"
          />
          <kbd className="font-mono text-[10px] text-obsidian-muted">Esc</kbd>
        </div>
        <div className="max-h-[50vh] overflow-y-auto py-1">
          {list.length === 0 && <div className="px-4 py-6 text-center text-xs text-obsidian-muted">Nothing matches</div>}
          {list.map((it, i) => {
            const header = it.group !== lastGroup ? it.group : null;
            lastGroup = it.group;
            return (
              <div key={it.id}>
                {header && <div className="px-3 pt-2 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">{header}</div>}
                <button
                  type="button"
                  onMouseEnter={() => setCursor(i)}
                  onClick={() => pick(it)}
                  className={`w-full flex items-center justify-between gap-3 px-3 py-1.5 text-left text-xs ${i === cursor ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted'}`}
                >
                  <span className="truncate">{it.label}</span>
                  {it.hint && <span className="shrink-0 font-mono text-[10px] text-obsidian-muted">{it.hint}</span>}
                </button>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
