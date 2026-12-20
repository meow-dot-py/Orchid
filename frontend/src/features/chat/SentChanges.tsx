// On a delegate card (05 §13 `changes`): which files' diffs go to the other
// model, and which are only named, with the reason.
import type { SentChange } from '../../api/types';

const STATUS_CLS: Record<SentChange['status'], string> = {
  new: 'text-orchid-emerald',
  changed: 'text-orchid-amber',
  deleted: 'text-orchid-crimson',
};

/** 'deleted' is both the status and the reason its content isn't sent. */
function note(f: SentChange): string {
  const lines = f.added !== null && f.removed !== null ? `+${f.added} −${f.removed}` : '';
  const why = f.left_out && f.left_out !== f.status ? `name only: ${f.left_out}` : f.left_out ? 'name only' : '';
  return [lines, why].filter(Boolean).join(' · ');
}

export function SentChanges({ changes }: { changes: { scope: 'turn' | 'chat'; files: SentChange[] } }) {
  return (
    <div className="mb-2 space-y-0.5" data-testid="sent-changes">
      <div className="text-obsidian-muted">
        {changes.scope === 'turn' ? 'Changes since your last message' : 'Changes in this chat'} · {changes.files.length} file{changes.files.length === 1 ? '' : 's'}
      </div>
      <div className="max-h-40 overflow-y-auto">
        {changes.files.map((f) => (
          <div key={f.path} className="flex gap-2">
            <span className={`w-14 shrink-0 ${STATUS_CLS[f.status]}`}>{f.status}</span>
            <span className="min-w-0 break-all text-obsidian-text">{f.path}</span>
            <span className="ml-auto shrink-0 text-obsidian-muted">{note(f)}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
