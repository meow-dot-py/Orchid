// A small right-click menu at the cursor (checklists H2, F3). Any click or key
// closes it; it stays inside the window.
import { useEffect, useRef } from 'react';
import { createPortal } from 'react-dom';

export interface MenuItem {
  label: string;
  onSelect: () => void;
  danger?: boolean;
}

export function ContextMenu({ x, y, items, onClose }: { x: number; y: number; items: MenuItem[]; onClose: () => void }) {
  useEffect(() => {
    const close = () => onClose();
    window.addEventListener('click', close);
    window.addEventListener('keydown', close);
    window.addEventListener('blur', close);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', close);
      window.removeEventListener('blur', close);
    };
  }, [onClose]);
  // Drawn at the top of the page: inside a panel, a transformed or contained
  // ancestor makes `fixed` relative to the panel in some engines (WebKit).
  return createPortal(
    <div
      role="menu"
      onContextMenu={(e) => e.preventDefault()}
      style={{ left: Math.min(x, window.innerWidth - 200), top: Math.min(y, window.innerHeight - (items.length * 30 + 12)) }}
      className="fixed z-[60] w-48 py-1 rounded-lg bg-obsidian-surface border border-obsidian-border shadow-2xl"
    >
      {items.map((it) => (
        <button
          key={it.label}
          type="button"
          role="menuitem"
          onClick={it.onSelect}
          className={`w-full text-left px-3 py-1.5 text-xs ${
            it.danger ? 'text-orchid-crimson hover:bg-orchid-crimson/10' : 'text-obsidian-text hover:bg-obsidian-elevated'
          }`}
        >
          {it.label}
        </button>
      ))}
    </div>,
    document.body
  );
}

/** Inline name editor: Enter saves, Esc cancels, clicking away keeps a
 *  changed name (like Explorer). A blur right after opening (WebKit moves
 *  focus once the menu item's click ends) takes focus back instead. */
export function RenameInput({ initial, onSave, onCancel }: { initial: string; onSave: (v: string) => void; onCancel: () => void }) {
  const focusedAt = useRef(0);
  const done = useRef(false);
  const finish = (v: string | null) => {
    if (done.current) return;
    done.current = true;
    if (v && v !== initial) onSave(v);
    else onCancel();
  };
  return (
    <input
      autoFocus
      defaultValue={initial}
      aria-label="New name"
      onFocus={(e) => {
        if (!focusedAt.current) focusedAt.current = Date.now();
        // Select the name without its extension, like Explorer.
        const dot = initial.lastIndexOf('.');
        e.currentTarget.setSelectionRange(0, dot > 0 ? dot : initial.length);
      }}
      onClick={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === 'Enter') finish(e.currentTarget.value.trim());
        else if (e.key === 'Escape') finish(null);
      }}
      onBlur={(e) => {
        const input = e.currentTarget;
        if (Date.now() - focusedAt.current < 300) {
          setTimeout(() => input.focus(), 0);
          return;
        }
        finish(input.value.trim());
      }}
      className="flex-1 min-w-0 h-5 px-1 rounded bg-obsidian-bg border border-orchid-blue/60 font-mono text-[11px] text-obsidian-text focus:outline-none"
    />
  );
}
