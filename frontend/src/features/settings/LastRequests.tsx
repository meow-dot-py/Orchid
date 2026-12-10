// Settings → Engine → Last requests (spec 04-inference §4.4 items 4–5): the
// last 5 requests of the current chat, with where the wait went. A slow first
// token or a loop report is read from here, not guessed.
import { useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { api } from '../../api/client';

interface Latency {
  load_ms?: number | null;
  prompt_tokens?: number | null;
  cached_tokens?: number | null;
  prompt_ms?: number | null;
  prompt_per_second?: number | null;
  first_thinking_ms?: number | null;
  first_answer_ms?: number | null;
  generated_tokens?: number | null;
  generation_per_second?: number | null;
}

interface RequestRecord {
  at: string;
  turn_id: string;
  round: number;
  provider: string;
  model_id: string;
  outcome: string;
  latency: Latency;
  resolved: Record<string, unknown>;
  payload: Record<string, unknown>;
}

const s = (ms?: number | null) => (ms == null ? '–' : `${(ms / 1000).toFixed(1)} s`);
const n = (x?: number | null, digits = 0) => (x == null ? '–' : x.toFixed(digits));

export function LastRequests({ sessionId }: { sessionId: string | null }) {
  const [items, setItems] = useState<RequestRecord[]>([]);
  const [open, setOpen] = useState<number | null>(null);

  const refresh = () => {
    if (!sessionId) return;
    api
      .lastRequests(sessionId)
      .then((r) => setItems(r.requests as RequestRecord[]))
      .catch(() => setItems([]));
  };
  useEffect(refresh, [sessionId]);

  if (!sessionId) return <div className="text-[11px] text-obsidian-muted">Open a chat to see its last requests.</div>;

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between">
        <span className="text-xs text-obsidian-muted">Last requests of this chat (newest first)</span>
        <button
          type="button"
          onClick={refresh}
          className="px-2.5 py-1 rounded bg-obsidian-elevated border border-obsidian-border font-mono text-[11px] text-obsidian-text flex items-center gap-1.5"
        >
          <RefreshCw className="w-3 h-3 text-orchid-blue" />
          <span>Refresh</span>
        </button>
      </div>
      {items.length === 0 && <div className="text-[11px] text-obsidian-muted">No requests yet in this run of Orchid.</div>}
      {items.map((r, i) => {
        const l = r.latency || {};
        return (
          <div key={i} className="rounded-lg border border-obsidian-border bg-obsidian-bg p-2.5 font-mono text-[11px] text-obsidian-muted space-y-1">
            <div className="flex items-center justify-between gap-2 text-obsidian-text">
              <span>
                {r.model_id} · round {r.round} · <span className={r.outcome === 'done' ? 'text-orchid-emerald' : 'text-orchid-amber'}>{r.outcome}</span>
              </span>
              <span className="text-obsidian-muted">{new Date(r.at).toLocaleTimeString()}</span>
            </div>
            <div>
              load {s(l.load_ms)} · prompt {n(l.prompt_tokens)} tok ({n(l.cached_tokens)} cached) in {s(l.prompt_ms)} at{' '}
              {n(l.prompt_per_second)} tok/s
            </div>
            <div>
              first thinking {s(l.first_thinking_ms)} · first answer {s(l.first_answer_ms)} · {n(l.generated_tokens)} tok at{' '}
              {n(l.generation_per_second, 1)} tok/s
            </div>
            <button type="button" onClick={() => setOpen(open === i ? null : i)} className="text-orchid-blue hover:underline">
              {open === i ? 'Hide' : 'Show'} settings & payload
            </button>
            {open === i && (
              <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded bg-obsidian-surface p-2 text-[10.5px]">
                {JSON.stringify({ resolved: r.resolved, payload: r.payload }, null, 2)}
              </pre>
            )}
          </div>
        );
      })}
    </div>
  );
}
