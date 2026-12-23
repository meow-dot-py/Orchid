// Changes panel (spec 05 §7, 07-ui §5): every turn that changed files, a
// unified or split diff per file, Undo file / Undo turn, and Redo.
import { useEffect, useState } from 'react';
import { ChevronRight, RotateCcw, RotateCw } from 'lucide-react';
import { api } from '../../api/client';
import { leftNote, withFileRetry } from '../../ui/retry';
import type { ChangedFile, CheckpointTurn } from '../../api/types';
import { mayWriteAgain, useRunning } from '../../state/running';

const STATUS_COLOR: Record<string, string> = {
  added: 'text-orchid-emerald',
  modified: 'text-orchid-amber',
  deleted: 'text-orchid-crimson',
};

function DiffView({ text }: { text: string }) {
  return (
    <pre className="max-h-72 overflow-auto rounded bg-obsidian-bg border border-obsidian-border p-2 font-mono text-[10.5px] leading-snug">
      {text.split('\n').map((l, i) => (
        <div
          key={i}
          className={
            l.startsWith('+') && !l.startsWith('+++')
              ? 'text-orchid-emerald'
              : l.startsWith('-') && !l.startsWith('---')
                ? 'text-orchid-crimson'
                : l.startsWith('@@')
                  ? 'text-orchid-blue'
                  : 'text-obsidian-muted'
          }
        >
          {l || ' '}
        </div>
      ))}
    </pre>
  );
}

type Side = { n: number | null; text: string; kind: 'ctx' | 'del' | 'add' | 'none' };

/** Unified diff -> side-by-side rows: context on both sides, a run of
 *  removals paired line by line with the additions that follow it. */
export function splitRows(diff: string): Array<{ hunk?: string; left?: Side; right?: Side }> {
  const rows: Array<{ hunk?: string; left?: Side; right?: Side }> = [];
  let ln = 0;
  let rn = 0;
  let dels: Side[] = [];
  let adds: Side[] = [];
  const flush = () => {
    for (let i = 0; i < Math.max(dels.length, adds.length); i++) {
      rows.push({ left: dels[i] || { n: null, text: '', kind: 'none' }, right: adds[i] || { n: null, text: '', kind: 'none' } });
    }
    dels = [];
    adds = [];
  };
  for (const l of diff.split('\n')) {
    if (l.startsWith('---') || l.startsWith('+++')) continue;
    const h = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(l);
    if (h) {
      flush();
      ln = Number(h[1]);
      rn = Number(h[2]);
      rows.push({ hunk: l });
    } else if (l.startsWith('-')) dels.push({ n: ln++, text: l.slice(1), kind: 'del' });
    else if (l.startsWith('+')) adds.push({ n: rn++, text: l.slice(1), kind: 'add' });
    else if (l.startsWith('\\')) continue;
    else {
      flush();
      if (l === '' && rows.length === 0) continue;
      const text = l.startsWith(' ') ? l.slice(1) : l;
      rows.push({ left: { n: ln++, text, kind: 'ctx' }, right: { n: rn++, text, kind: 'ctx' } });
    }
  }
  flush();
  return rows;
}

const SIDE_CLS: Record<Side['kind'], string> = {
  ctx: 'text-obsidian-muted',
  del: 'bg-orchid-crimson/10 text-orchid-crimson',
  add: 'bg-orchid-emerald/10 text-orchid-emerald',
  none: 'bg-obsidian-elevated/30',
};

function SplitDiffView({ text }: { text: string }) {
  const cell = (s: Side | undefined, key: string) => (
    <div key={key} className={`flex min-w-0 ${SIDE_CLS[s?.kind || 'none']}`}>
      <span className="w-7 shrink-0 pr-1 text-right text-obsidian-muted/60 select-none">{s?.n ?? ''}</span>
      <span className="whitespace-pre overflow-hidden text-ellipsis">{s?.text || ' '}</span>
    </div>
  );
  return (
    <div data-testid="split-diff" className="max-h-72 overflow-auto rounded bg-obsidian-bg border border-obsidian-border py-1 font-mono text-[10.5px] leading-snug">
      {splitRows(text).map((r, i) =>
        r.hunk ? (
          <div key={i} className="px-2 text-orchid-blue">
            {r.hunk}
          </div>
        ) : (
          <div key={i} className="grid grid-cols-2 gap-px">
            {cell(r.left, 'l')}
            {cell(r.right, 'r')}
          </div>
        )
      )}
    </div>
  );
}

const MODE_KEY = 'orchid.diffMode';

function label(f: ChangedFile) {
  return `${f.root === 'linked' ? '@' : 'files'}/${f.path}`;
}

export function ChangesPanel({
  sessionId,
  refreshKey,
  busy,
  onToast,
  onChanged,
}: {
  sessionId: string;
  refreshKey: number;
  busy: boolean;
  onToast: (m: string) => void;
  onChanged: () => void;
}) {
  const [turns, setTurns] = useState<CheckpointTurn[]>([]);
  const [open, setOpen] = useState<string | null>(null);
  const [diffs, setDiffs] = useState<Record<string, ChangedFile[]>>({});
  const [mode, setMode] = useState<'unified' | 'split'>(() => (localStorage.getItem(MODE_KEY) === 'split' ? 'split' : 'unified'));
  const changeMode = (m: 'unified' | 'split') => {
    setMode(m);
    localStorage.setItem(MODE_KEY, m);
  };
  // The last Undo, offered back as Redo until the next action.
  const [lastUndo, setLastUndo] = useState<{ turnId: string; paths?: string[]; count: number } | null>(null);
  useEffect(() => {
    if (!lastUndo) return;
    const t = setTimeout(() => setLastUndo(null), 12_000);
    return () => clearTimeout(t);
  }, [lastUndo]);

  const load = () =>
    api
      .getCheckpoints(sessionId)
      .then((r) => setTurns(r.turns))
      .catch(() => setTurns([]));
  useEffect(() => {
    load();
    setDiffs({});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, refreshKey]);

  const toggle = async (turnId: string) => {
    if (open === turnId) {
      setOpen(null);
      return;
    }
    setOpen(turnId);
    if (!diffs[turnId]) {
      const d = await api.getCheckpointDiff(sessionId, turnId).catch(() => null);
      if (d) setDiffs((x) => ({ ...x, [turnId]: d.files }));
    }
  };

  useRunning(sessionId);
  const writes = mayWriteAgain(sessionId);
  // Undo needs no confirmation: the banner offers Redo.
  const undo = async (turnId: string, paths?: string[]) => {
    try {
      const r = await withFileRetry(() => api.undoCheckpoint(sessionId, turnId, paths));
      if (r.restored.length) setLastUndo({ turnId, paths, count: r.restored.length });
      const left = leftNote(r.left);
      if (left) onToast(left);
      setDiffs((x) => ({ ...x, [turnId]: undefined as unknown as ChangedFile[] }));
      await load();
      onChanged();
    } catch (e) {
      onToast(String(e));
    }
  };
  const redo = async (turnId: string, paths?: string[]) => {
    try {
      const r = await withFileRetry(() => api.redoCheckpoint(sessionId, turnId, paths));
      setLastUndo(null);
      onToast(leftNote(r.left) ?? `Redid ${r.reapplied.length} file(s)`);
      setDiffs((x) => ({ ...x, [turnId]: undefined as unknown as ChangedFile[] }));
      await load();
      onChanged();
    } catch (e) {
      onToast(String(e));
    }
  };

  if (turns.length === 0) {
    return (
      <div className="p-4 text-[11px] text-obsidian-muted leading-relaxed">
        No file changes yet. When a turn writes or runs code, the files it changed show up here, with a diff and Undo.
      </div>
    );
  }

  return (
    <div className="flex-1 overflow-y-auto p-2.5 space-y-2">
      {writes && <div className="px-2.5 py-1 rounded-md bg-orchid-amber/10 border border-orchid-amber/30 text-[11px] text-obsidian-text">{writes} Undo doesn't stop it.</div>}
      <div className="flex items-center justify-between gap-2">
        {lastUndo ? (
          <div role="status" className="flex-1 flex items-center gap-2 px-2.5 py-1 rounded-md bg-orchid-amber/10 border border-orchid-amber/30 text-[11px] text-obsidian-text">
            <span className="flex-1">Undone · {lastUndo.count} file{lastUndo.count === 1 ? '' : 's'}</span>
            <button type="button" disabled={busy} onClick={() => redo(lastUndo.turnId, lastUndo.paths)} className="inline-flex items-center gap-1 text-orchid-blue hover:underline disabled:opacity-35">
              <RotateCw className="w-3 h-3" /> Redo
            </button>
          </div>
        ) : (
          <span className="flex-1" />
        )}
        <div className="flex rounded-md border border-obsidian-border overflow-hidden font-mono text-[10px]" role="group" aria-label="Diff layout">
          {(['unified', 'split'] as const).map((m) => (
            <button
              key={m}
              type="button"
              aria-pressed={mode === m}
              onClick={() => changeMode(m)}
              className={`px-2 py-0.5 capitalize ${mode === m ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted hover:text-obsidian-text'}`}
            >
              {m}
            </button>
          ))}
        </div>
      </div>
      {turns.map((t) => {
        const live = t.files.filter((f) => !f.undone);
        return (
          <div key={t.turn_id} className="rounded-lg border border-obsidian-border bg-obsidian-bg/60">
            <div className="flex items-center gap-1.5 px-2.5 py-1.5">
              <button type="button" onClick={() => toggle(t.turn_id)} className="flex-1 flex items-center gap-1.5 text-left min-w-0">
                <ChevronRight className={`w-3.5 h-3.5 shrink-0 text-obsidian-muted transition-transform ${open === t.turn_id ? 'rotate-90' : ''}`} />
                <span className="text-[11px] text-obsidian-text truncate">
                  {new Date(t.at).toLocaleString()} · {t.files.length} file(s)
                </span>
              </button>
              <button
                type="button"
                disabled={busy || live.length === 0}
                onClick={() => undo(t.turn_id)}
                title="Undo this turn's file changes"
                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-obsidian-border text-[10.5px] text-obsidian-muted hover:text-obsidian-text disabled:opacity-35"
              >
                <RotateCcw className="w-3 h-3" /> Undo turn
              </button>
            </div>
            <div className="px-2.5 pb-2 space-y-1">
              {t.folder && (
                <div className="text-[10.5px] text-orchid-amber">
                  {t.folder_exists
                    ? `Its @/ files are in ${t.folder}. Link that folder again to undo them.`
                    : `Its @/ files were in ${t.folder}, which is no longer there, so they can't be undone from here.`}
                </div>
              )}
              {(diffs[t.turn_id] || t.files).map((f) => (
                <div key={label(f)} className="space-y-1">
                  <div className="flex items-center gap-2 font-mono text-[10.5px]">
                    <span className={`${STATUS_COLOR[f.status]} ${f.undone ? 'line-through opacity-50' : ''}`}>{f.status[0].toUpperCase()}</span>
                    <span className={`flex-1 truncate text-obsidian-text ${f.undone ? 'line-through opacity-50' : ''}`}>{label(f)}</span>
                    {!f.undone ? (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => undo(t.turn_id, [`${f.root}:${f.path}`])}
                        className="text-obsidian-muted hover:text-orchid-amber disabled:opacity-35"
                      >
                        Undo file
                      </button>
                    ) : (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => redo(t.turn_id, [`${f.root}:${f.path}`])}
                        className="text-obsidian-muted hover:text-orchid-blue disabled:opacity-35"
                      >
                        Redo file
                      </button>
                    )}
                  </div>
                  {open === t.turn_id && diffs[t.turn_id] && (f.binary ? (
                    <div className="font-mono text-[10.5px] text-obsidian-muted">Binary file changed</div>
                  ) : f.diff ? (
                    mode === 'split' ? <SplitDiffView text={f.diff} /> : <DiffView text={f.diff} />
                  ) : null)}
                </div>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}
