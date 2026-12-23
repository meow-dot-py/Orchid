// Tasks panel (spec 05 §8): the session's task list, live, editable. User
// edits are written back and the model sees them on its next turn.
import { useEffect, useState, type DragEvent } from 'react';
import { Check, Circle, CircleDot, GripVertical, Plus, X } from 'lucide-react';
import { api } from '../../api/client';
import type { TaskItem, TaskList } from '../../api/types';

const NEXT: Record<TaskItem['status'], TaskItem['status']> = {
  pending: 'in_progress',
  in_progress: 'done',
  done: 'pending',
  dropped: 'pending',
};

export function TasksPanel({
  sessionId,
  tasks,
  onTasks,
  onToast,
}: {
  sessionId: string;
  tasks: TaskList | null;
  onTasks: (t: TaskList) => void;
  onToast: (m: string) => void;
}) {
  const [draft, setDraft] = useState('');
  useEffect(() => setDraft(''), [sessionId]);
  const items = tasks?.items || [];
  // Drag to reorder (checklist F5): the row being dragged and the gap it
  // would drop into (0..items.length).
  const [dragFrom, setDragFrom] = useState<number | null>(null);
  const [dropAt, setDropAt] = useState<number | null>(null);
  const move = (from: number, to: number) => {
    // `to` is a gap index; dropping just above or below itself is a no-op.
    if (to === from || to === from + 1) return;
    const next = [...items];
    const [it] = next.splice(from, 1);
    next.splice(to > from ? to - 1 : to, 0, it);
    void save(next);
  };

  /** The gap the mouse is nearest to, over row `i`. */
  const gapUnder = (e: DragEvent<HTMLElement>, i: number) => {
    const r = e.currentTarget.getBoundingClientRect();
    return e.clientY < r.top + r.height / 2 ? i : i + 1;
  };

  const save = async (next: TaskItem[]) => {
    try {
      onTasks(await api.putTasks(sessionId, next));
    } catch (e) {
      onToast(String(e));
    }
  };

  return (
    <div className="flex-1 overflow-y-auto p-3 space-y-2">
      {items.length === 0 && (
        <div className="text-[11px] text-obsidian-muted leading-relaxed">
          No tasks yet. For multi-step work the model keeps a checklist here, and you can add, tick or drag items yourself.
        </div>
      )}
      {items.map((it, i) => (
        <div
          key={it.id}
          data-testid="task-row"
          tabIndex={0}
          draggable
          onDragStart={(e) => {
            setDragFrom(i);
            e.dataTransfer.effectAllowed = 'move';
            e.dataTransfer.setData('text/plain', it.text);
          }}
          onDragOver={(e) => {
            if (dragFrom === null) return;
            e.preventDefault();
            setDropAt(gapUnder(e, i));
          }}
          onDrop={(e) => {
            e.preventDefault();
            // Asked again, not taken from `dropAt`: after a quick drop that may
            // not be there yet.
            if (dragFrom !== null) move(dragFrom, gapUnder(e, i));
            setDragFrom(null);
            setDropAt(null);
          }}
          onDragEnd={() => {
            setDragFrom(null);
            setDropAt(null);
          }}
          onKeyDown={(e) => {
            // Alt+↑/↓ moves the focused task, for keyboard users.
            if (!e.altKey) return;
            if (e.key === 'ArrowUp' && i > 0) {
              e.preventDefault();
              move(i, i - 1);
            } else if (e.key === 'ArrowDown' && i < items.length - 1) {
              e.preventDefault();
              move(i, i + 2);
            }
          }}
          className={`group relative flex items-start gap-2 rounded focus:outline-none focus-visible:ring-1 focus-visible:ring-orchid-blue/60 ${
            dragFrom === i ? 'opacity-40' : ''
          } ${dropAt === i && dragFrom !== null ? 'before:absolute before:-top-1 before:inset-x-0 before:h-0.5 before:bg-orchid-blue' : ''} ${
            dropAt === i + 1 && i === items.length - 1 && dragFrom !== null ? 'after:absolute after:-bottom-1 after:inset-x-0 after:h-0.5 after:bg-orchid-blue' : ''
          }`}
        >
          <GripVertical
            aria-hidden
            className="w-3 h-3 mt-0.5 -mr-1 shrink-0 text-obsidian-muted/50 opacity-0 group-hover:opacity-100 cursor-grab"
          />
          <button
            type="button"
            title={`Status: ${it.status} (click to change)`}
            onClick={() => save(items.map((x, j) => (j === i ? { ...x, status: NEXT[x.status] } : x)))}
            className="mt-0.5"
          >
            {it.status === 'done' ? (
              <Check className="w-3.5 h-3.5 text-orchid-emerald" />
            ) : it.status === 'in_progress' ? (
              <CircleDot className="w-3.5 h-3.5 text-orchid-amber animate-subtle-pulse" />
            ) : (
              <Circle className="w-3.5 h-3.5 text-obsidian-muted" />
            )}
          </button>
          <span
            className={`flex-1 text-xs ${
              it.status === 'done' || it.status === 'dropped' ? 'line-through text-obsidian-muted' : 'text-obsidian-text'
            }`}
          >
            {it.text}
          </span>
          <button
            type="button"
            title="Drop"
            onClick={() => save(items.filter((_, j) => j !== i))}
            className="opacity-0 group-hover:opacity-100 text-obsidian-muted hover:text-orchid-crimson"
          >
            <X className="w-3 h-3" />
          </button>
        </div>
      ))}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (!draft.trim()) return;
          void save([...items, { id: '', text: draft.trim(), status: 'pending' }]);
          setDraft('');
        }}
        className="flex items-center gap-1.5 pt-1"
      >
        <input
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          placeholder="Add a task"
          className="flex-1 h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
        />
        <button type="submit" className="p-1.5 rounded border border-obsidian-border text-obsidian-muted hover:text-obsidian-text">
          <Plus className="w-3 h-3" />
        </button>
      </form>
    </div>
  );
}
