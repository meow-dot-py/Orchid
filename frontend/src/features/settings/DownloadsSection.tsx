// Settings → Downloads (04-inference §2.5): the queue and recent downloads
// with progress, speed, the check done, Pause/Resume and Cancel.
import { Pause, Play, X } from 'lucide-react';
import { api } from '../../api/client';
import type { DownloadItem } from '../../api/types';
import { setDownloads, useDownloads } from '../../state/downloads';
import { btnCls, SectionTitle } from './parts';

export const gbOf = (b: number) => `${(b / (1 << 30)).toFixed(b >= 10 * (1 << 30) ? 0 : 1)} GB`;

function progress(d: DownloadItem) {
  const total = d.files.reduce((a, f) => a + f.size, 0);
  const done = d.state === 'done' ? total : d.live_done ?? d.files.reduce((a, f) => a + f.done, 0);
  return { total, done, pct: total ? Math.min(100, (done / total) * 100) : 0 };
}

const STATE: Record<DownloadItem['state'], string> = {
  queued: 'Waiting',
  running: 'Downloading',
  paused: 'Paused',
  failed: 'Failed',
  done: 'Done',
};

export function DownloadsSection({ onToast }: { onToast: (m: string) => void }) {
  const list = useDownloads();
  const act = (fn: () => Promise<{ downloads: DownloadItem[] }>) =>
    fn()
      .then((r) => setDownloads(r.downloads))
      .catch((e) => onToast(String(e instanceof Error ? e.message : e)));
  return (
    <section>
      <SectionTitle title="Downloads" hint="Started by you, one at a time, only from GitHub (llama.cpp) and Hugging Face. Offline stops them." />
      {list.length === 0 && <div className="text-[11.5px] text-obsidian-muted">Nothing downloaded yet.</div>}
      <div className="space-y-2">
        {[...list].reverse().map((d) => {
          const p = progress(d);
          return (
            <div key={d.id} data-testid="download-item" className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-1.5 text-xs">
              <div className="flex items-center justify-between gap-2">
                <span className="text-obsidian-text truncate">{d.label}</span>
                <span className="flex items-center gap-1 shrink-0">
                  {d.state === 'running' && (
                    <button type="button" title="Pause (keeps what's downloaded)" className={btnCls} onClick={() => act(() => api.pauseDownload(d.id))}>
                      <Pause className="w-3 h-3" />
                    </button>
                  )}
                  {(d.state === 'paused' || d.state === 'failed') && (
                    <button type="button" title="Resume" className={btnCls} onClick={() => act(() => api.resumeDownload(d.id))}>
                      <Play className="w-3 h-3" /> Resume
                    </button>
                  )}
                  {d.state !== 'done' && (
                    <button type="button" title="Cancel and delete the partial file" className={btnCls} onClick={() => act(() => api.cancelDownload(d.id))}>
                      <X className="w-3 h-3" />
                    </button>
                  )}
                </span>
              </div>
              <div className="h-1.5 rounded bg-obsidian-border overflow-hidden">
                <div className={`h-full ${d.state === 'failed' ? 'bg-orchid-crimson' : 'bg-orchid-blue'}`} style={{ width: `${p.pct}%` }} />
              </div>
              <div className="font-mono text-[10.5px] text-obsidian-muted">
                {STATE[d.state]} · {gbOf(p.done)} of {gbOf(p.total)}
                {d.state === 'running' && d.bytes_per_s ? ` · ${(d.bytes_per_s / (1 << 20)).toFixed(1)} MB/s` : ''}
                {d.state === 'done' && (d.verified === 'sha256' ? ' · SHA-256 checked' : ' · size checked (no published hash)')}
              </div>
              {d.error && d.state !== 'done' && <div className="text-[11px] text-orchid-amber">{d.error}</div>}
            </div>
          );
        })}
      </div>
    </section>
  );
}
