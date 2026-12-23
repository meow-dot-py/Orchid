import { useState } from 'react';
import { Square } from 'lucide-react';
import { api } from '../../api/client';
import type { BackgroundProcess } from '../../api/types';
import { runs } from '../../state/running';

export function StopProcess({ sessionId, process, onToast }: { sessionId: string; process: BackgroundProcess; onToast: (m: string) => void }) {
  const [busy, setBusy] = useState(false);
  if (!runs(process)) return null;
  return (
    <button
      type="button"
      disabled={busy}
      onClick={async () => {
        setBusy(true);
        await api.stopProcess(sessionId, process.id).catch((e) => onToast(e instanceof Error ? e.message : String(e)));
        setBusy(false);
      }}
      title={`Stop ${process.id} and everything it started`}
      className="shrink-0 inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-orchid-crimson/15 hover:bg-orchid-crimson/25 border border-orchid-crimson/40 font-mono text-[10.5px] text-orchid-crimson disabled:opacity-50 transition"
    >
      <Square className="w-2.5 h-2.5" /> {busy ? 'Stopping…' : 'Stop'}
    </button>
  );
}
