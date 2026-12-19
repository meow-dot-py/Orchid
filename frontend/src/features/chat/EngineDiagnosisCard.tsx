// Why a model failed to load, with one-click fixes (spec 04-inference §2.3,
// decision 0033). Shown in the chat when a turn could not load its model and
// in Settings → Engine.
import { useState } from 'react';
import { AlertTriangle } from 'lucide-react';
import { api } from '../../api/client';
import type { EngineDiagnosis } from '../../api/types';

const FIX_LABEL: Record<string, string> = {
  fit: 'Let llama.cpp fit it',
  lower_context: 'Lower the context',
  cpu: 'Run on CPU',
  update_engine: 'Update the engine',
};

const FIX_HINT: Record<string, string> = {
  fit: "Clears this model's own layer settings and lets llama.cpp keep what doesn't fit on the CPU",
  lower_context: 'Halves the context of this model (and of this chat, if it sets its own)',
  cpu: 'Sets the device to CPU in Settings → Engine; slower, but needs no GPU memory',
  update_engine: 'Opens Settings → Engine: which llama.cpp release to download',
};

const btn =
  'px-2 py-0.5 rounded-md border border-obsidian-border bg-obsidian-surface hover:bg-obsidian-elevated text-obsidian-text text-[11px] transition disabled:opacity-40';

export function EngineDiagnosisCard({
  diagnosis,
  error,
  modelId,
  sessionId,
  retryLabel = 'Retry',
  onRetry,
  onOpenEngine,
  onDismiss,
  onToast,
  onFixed,
}: {
  diagnosis: EngineDiagnosis | null | undefined;
  /** The raw error, shown when no cause matched. */
  error?: string | null;
  modelId: string;
  sessionId?: string | null;
  retryLabel?: string;
  onRetry: () => void;
  onOpenEngine: () => void;
  onDismiss?: () => void;
  onToast: (m: string) => void;
  /** A fix changed settings on the server: reload them. */
  onFixed: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [applied, setApplied] = useState<string[]>([]);

  const fix = async (action: string) => {
    if (action === 'update_engine') {
      onOpenEngine();
      return;
    }
    setBusy(true);
    try {
      const r = await api.engineFix(action, modelId, sessionId);
      setApplied((a) => [...a, action]);
      onToast(r.changed);
      onFixed();
    } catch (e) {
      onToast(String(e instanceof Error ? e.message : e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div data-testid="engine-diagnosis" className="px-3 py-2 rounded-lg bg-orchid-crimson/10 border border-orchid-crimson/35 text-[11.5px] space-y-1.5">
      <div className="flex items-center gap-1.5 font-semibold text-orchid-crimson">
        <AlertTriangle className="w-3.5 h-3.5" />
        {diagnosis?.title || "The model couldn't load"}
      </div>
      <div className="text-obsidian-text/90 leading-relaxed">{diagnosis?.message || error}</div>
      <div className="flex flex-wrap items-center gap-1.5">
        {(diagnosis?.fixes || []).map((f) => (
          <button key={f} type="button" disabled={busy || applied.includes(f)} title={FIX_HINT[f]} onClick={() => void fix(f)} className={btn}>
            {applied.includes(f) ? `✓ ${FIX_LABEL[f] || f}` : FIX_LABEL[f] || f}
          </button>
        ))}
        <button type="button" disabled={busy} onClick={onRetry} className={`${btn} ${applied.length ? 'border-orchid-blue/60 text-orchid-blue' : ''}`}>
          {retryLabel}
        </button>
        {onDismiss && (
          <button type="button" onClick={onDismiss} className="text-obsidian-muted hover:text-obsidian-text text-[11px] ml-auto">
            Dismiss
          </button>
        )}
      </div>
    </div>
  );
}
