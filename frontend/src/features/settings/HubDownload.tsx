// Settings → Models → Download from Hugging Face (04-inference §2.5): a
// repo's GGUF files, the picked file's facts and fit badge before anything
// downloads, the projector, and the starter catalog.
import { useEffect, useState } from 'react';
import { Download, Search } from 'lucide-react';
import { api, ApiError } from '../../api/client';
import type { CatalogTier, HubFile, ModelFit } from '../../api/types';
import { FitBadge } from '../composer/FitBadge';
import { fmtCtx } from '../composer/ModelList';
import { refreshDownloads } from '../../state/downloads';
import { promptDialog } from '../../ui/dialog';
import { btnCls, inputCls, primaryBtnCls, SectionTitle } from './parts';
import { gbOf } from './DownloadsSection';

export function HubDownload({ offline, onToast, onOpenDownloads }: { offline: boolean; onToast: (m: string) => void; onOpenDownloads: () => void }) {
  const [repo, setRepo] = useState('');
  const [files, setFiles] = useState<HubFile[] | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [info, setInfo] = useState<Pick<ModelFit, 'header' | 'estimate' | 'ctx'> | null>(null);
  const [withProjector, setWithProjector] = useState(true);
  const [busy, setBusy] = useState(false);
  const [catalog, setCatalog] = useState<{ tiers: CatalogTier[]; matched: boolean } | null>(null);
  useEffect(() => {
    api.modelCatalog().then(setCatalog).catch(() => {});
  }, []);

  /** Run `fn`; a gated repo asks for a token once and retries. */
  const run = async <T,>(fn: () => Promise<T>): Promise<T | null> => {
    setBusy(true);
    try {
      return await fn();
    } catch (e) {
      if (e instanceof ApiError && e.code === 'hf_token_required') {
        const token = await promptDialog({
          title: 'Hugging Face token',
          body: 'This repository needs a token (huggingface.co → Settings → Access Tokens, read access). It is kept in Windows Credential Manager and only sent to Hugging Face.',
          confirmLabel: 'Save token',
        });
        if (token && token.trim()) {
          await api.setHfToken(token.trim());
          return run(fn);
        }
      } else {
        onToast(String(e instanceof Error ? e.message : e));
      }
      return null;
    } finally {
      setBusy(false);
    }
  };

  const look = async (r = repo, quant?: string) => {
    setFiles(null);
    setPicked(null);
    setInfo(null);
    const res = await run(() => api.hubFiles(r));
    if (!res) return;
    setRepo(res.repo);
    setFiles(res.files);
    const want = quant ? res.files.find((f) => !f.mmproj && f.quant?.toLowerCase() === quant.toLowerCase()) : null;
    if (want) void pick(res.repo, want.name);
  };

  const pick = async (r: string, name: string) => {
    setPicked(name);
    setInfo(null);
    const h = await run(() => api.hubHeader(r, name));
    if (h) setInfo(h);
  };

  const models = (files || []).filter((f) => !f.mmproj);
  const projectors = (files || []).filter((f) => f.mmproj);
  const projector = projectors.find((p) => /f16/i.test(p.name)) || projectors[0];

  return (
    <div data-testid="hub-download" className="space-y-4">
      <SectionTitle title="Download from Hugging Face" hint="Type org/repo or paste its link. Orchid reads the file's header first, so you see whether it fits before downloading." />
      <div className="flex items-center gap-1.5">
        <input
          aria-label="Hugging Face repository"
          className={inputCls}
          placeholder="unsloth/Qwen3.5-4B-GGUF"
          value={repo}
          onChange={(e) => setRepo(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && repo.trim() && void look()}
        />
        <button type="button" className={btnCls} disabled={busy || offline || !repo.trim()} onClick={() => void look()}>
          <Search className="w-3 h-3" /> Look up
        </button>
      </div>
      {offline && <div className="text-[11px] text-orchid-amber">Offline is on: downloads are off.</div>}

      {files && (
        <div className="space-y-1">
          {models.length === 0 && <div className="text-[11px] text-obsidian-muted">No GGUF files in this repository.</div>}
          {models.map((f) => (
            <button
              key={f.name}
              type="button"
              onClick={() => void pick(repo, f.name)}
              className={`w-full flex items-center justify-between gap-2 px-2 py-1 rounded text-left font-mono text-[11px] ${
                picked === f.name ? 'bg-orchid-blue/15 text-obsidian-text' : 'text-obsidian-muted hover:bg-obsidian-elevated'
              }`}
            >
              <span className="truncate">{f.quant || f.name}</span>
              <span className="shrink-0">
                {gbOf(f.size)}
                {f.shards > 1 ? ` · ${f.shards} files` : ''}
              </span>
            </button>
          ))}
        </div>
      )}

      {picked && (
        <div data-testid="hub-fit" className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-2 text-xs">
          {!info ? (
            <div className="text-obsidian-muted">{busy ? 'Reading the header…' : 'No header read.'}</div>
          ) : (
            <>
              {info.header && (
                <div className="font-mono text-[11px] text-obsidian-muted">
                  {info.header.architecture} · {info.header.layers} layers
                  {info.header.experts > 0 ? ` · ${info.header.experts_used} of ${info.header.experts} experts` : ''}
                  {info.header.native_ctx ? ` · native ${fmtCtx(info.header.native_ctx)} context` : ''}
                </div>
              )}
              <div className="flex items-start gap-2">
                <FitBadge badge={info.estimate.badge} reason={info.estimate.reason} />
                <span className="text-[11.5px] text-obsidian-muted">
                  About: {info.estimate.reason} (at {fmtCtx(info.ctx)})
                </span>
              </div>
            </>
          )}
          {projector && (
            <label className="flex items-center gap-1.5 text-[11.5px] text-obsidian-muted">
              <input type="checkbox" checked={withProjector} onChange={(e) => setWithProjector(e.target.checked)} />
              Include vision projector ({projector.name}, {gbOf(projector.size)})
            </label>
          )}
          <button
            type="button"
            className={primaryBtnCls}
            disabled={busy || offline}
            onClick={async () => {
              const r = await run(() => api.modelDownload(repo, picked, withProjector ? projector?.name : null));
              if (r) {
                await refreshDownloads();
                onToast('Download started (Settings → Downloads)');
                onOpenDownloads();
              }
            }}
          >
            <Download className="w-3 h-3" /> Download
          </button>
        </div>
      )}

      {catalog && catalog.tiers.length > 0 && (
        <div className="space-y-2">
          <SectionTitle title="Starter models" hint={catalog.matched ? 'Your GPU’s tier first.' : 'Pick one to look it up.'} />
          {catalog.tiers.map((t, i) => (
            <div key={t.label} data-testid={i === 0 ? 'catalog-first-tier' : undefined} className="space-y-1">
              <div className="text-[11px] text-obsidian-text">{t.label}</div>
              {t.models.map((m) => (
                <button
                  key={`${m.repo}-${m.quant}`}
                  type="button"
                  disabled={busy || offline}
                  onClick={() => {
                    setRepo(m.repo);
                    void look(m.repo, m.quant);
                  }}
                  className="w-full text-left px-2 py-1 rounded hover:bg-obsidian-elevated text-[11.5px] text-obsidian-muted disabled:opacity-40"
                >
                  <span className="text-obsidian-text">{m.label}</span> <span className="font-mono text-[10.5px]">{m.quant}</span>
                  {m.note ? ` · ${m.note}` : ''}
                </button>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
