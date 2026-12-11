// Settings → Engine → Engine & device (spec 04-inference §2.1, 07-ui):
// every llama.cpp build under engine/<name>/, its devices, the choice
// (auto by default), Refresh, and which download fits which GPU.
import { useEffect, useState } from 'react';
import { ChevronRight, RefreshCw } from 'lucide-react';
import { api } from '../../api/client';
import type { AppConfig, EngineReleaseRow, EnginesInfo } from '../../api/types';
import { refreshDownloads, useDownloads } from '../../state/downloads';
import { gbOf } from './DownloadsSection';
import { btnCls, SectionTitle } from './parts';

const selectCls =
  'h-8 px-2 rounded-md bg-obsidian-bg border border-obsidian-border text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60';

const gbFree = (mb: number) => `${(mb / 1024).toFixed(1)} GB free`;

export function EngineChoice({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const [info, setInfo] = useState<EnginesInfo | null>(null);
  const [busy, setBusy] = useState(false);
  // Check for a build (04-inference §2.5): the newest llama.cpp release.
  const [release, setRelease] = useState<{ build: string; rows: EngineReleaseRow[] } | null>(null);
  const [checking, setChecking] = useState(false);
  const downloads = useDownloads();
  // A finished engine download shows up in the list.
  const engineDone = downloads.filter((d) => d.kind === 'engine' && d.state === 'done').length;
  useEffect(() => {
    if (engineDone) load(true);
  }, [engineDone]); // eslint-disable-line react-hooks/exhaustive-deps
  const load = (refresh: boolean) => {
    setBusy(true);
    (refresh ? api.refreshEngines() : api.getEngines())
      .then(setInfo)
      .catch((e) => onToast(String(e)))
      .finally(() => setBusy(false));
  };
  useEffect(() => load(false), []); // eslint-disable-line react-hooks/exhaustive-deps

  const save = async (patch: Partial<AppConfig>) => {
    try {
      onConfigSaved(await api.saveConfig({ ...config, ...patch }));
      setInfo(await api.getEngines());
    } catch (e) {
      onToast(String(e));
    }
  };

  const engines = info?.engines || [];
  const chosen = engines.find((e) => e.name === config.engine);
  const devices = (chosen ? [chosen] : engines.filter((e) => !e.error)).flatMap((e) => e.devices.map((d) => ({ ...d, engine: e.name })));
  const uniqueDevices = devices.filter((d, i) => devices.findIndex((x) => x.id === d.id) === i);

  return (
    <section>
      <div className="flex items-center justify-between mb-2">
        <SectionTitle title="Engine & device" hint="Any llama.cpp build in its own folder under engine/. Auto picks the GPU with the most free memory." />
        <button type="button" onClick={() => load(true)} disabled={busy} className={btnCls}>
          <RefreshCw className={`w-3 h-3 ${busy ? 'animate-spin' : ''}`} /> Refresh
        </button>
      </div>
      <div className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-2.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          <label className="flex items-center gap-1.5 text-obsidian-muted">
            Engine
            <select aria-label="Engine" className={selectCls} value={config.engine} onChange={(e) => void save({ engine: e.target.value, engine_device: 'auto' })}>
              <option value="auto">auto</option>
              {engines.map((e) => (
                <option key={e.name} value={e.name}>
                  {e.name}
                  {e.build ? ` (build ${e.build})` : ''}
                  {e.error ? ' (not working)' : ''}
                </option>
              ))}
            </select>
          </label>
          <label className="flex items-center gap-1.5 text-obsidian-muted">
            Device
            <select aria-label="Device" className={selectCls} value={config.engine_device} onChange={(e) => void save({ engine_device: e.target.value })}>
              <option value="auto">auto</option>
              {uniqueDevices.map((d) => (
                <option key={d.id} value={d.id}>
                  {d.id} · {d.name} · {gbFree(d.free_mb)}
                </option>
              ))}
              <option value="cpu">cpu (no GPU)</option>
            </select>
          </label>
        </div>
        <label className="flex items-center gap-1.5 text-obsidian-muted">
          Vision projector
          <select
            aria-label="Vision projector default"
            className={selectCls}
            value={config.vision_load_default}
            onChange={(e) => void save({ vision_load_default: e.target.value as AppConfig['vision_load_default'] })}
          >
            <option value="always">Always loads</option>
            <option value="when_needed">When needed (/vision)</option>
          </select>
          <span className="text-[11px]">for local models with a projector, unless the model says</span>
        </label>
        {engines.some((e) => e.fit) && (
          <label className="flex items-start gap-2 text-obsidian-muted">
            <input type="checkbox" aria-label="Fit models to memory" checked={config.engine_fit} onChange={(e) => void save({ engine_fit: e.target.checked })} className="mt-0.5" />
            <span>
              <span className="text-obsidian-text">Fit models to memory</span>
              <span className="block text-[11px]">
                llama.cpp puts as many layers on the GPU as fit and keeps the rest on the CPU. A model with its own GPU layers setting keeps it.
              </span>
            </span>
          </label>
        )}
        {info?.selected.error ? (
          <div className="text-[11.5px] text-orchid-amber">{info.selected.error}</div>
        ) : info?.selected.engine ? (
          <div data-testid="engine-selected" className="font-mono text-[11px] text-obsidian-muted">
            Next load uses {info.selected.engine}
            {info.selected.device ? ` · ${info.selected.device}` : ' · llama.cpp decides the device'}
          </div>
        ) : null}
        <div className="space-y-1 pt-1 border-t border-obsidian-border">
          {engines.length === 0 && !busy && <div className="text-[11px] text-obsidian-muted">No engine folders found under engine/.</div>}
          {engines.map((e) => (
            <div key={e.name} className="flex items-start gap-2 font-mono text-[11px]">
              <span className={`w-1.5 h-1.5 mt-1.5 rounded-full shrink-0 ${e.error ? 'bg-orchid-crimson' : 'bg-orchid-emerald'}`} />
              <span className="text-obsidian-text shrink-0">{e.name}</span>
              <span className="text-obsidian-muted min-w-0 break-words">
                {e.error ? e.error : `${e.build ? `build ${e.build} · ` : ''}${e.devices.length ? e.devices.map((d) => d.id).join(', ') : 'CPU only'}`}
              </span>
            </div>
          ))}
        </div>
        <div className="pt-1 border-t border-obsidian-border space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-obsidian-muted">
              {release ? `Newest llama.cpp build: ${release.build}` : 'Get a llama.cpp build from its official releases.'}
            </span>
            <button
              type="button"
              className={btnCls}
              disabled={checking || config.offline}
              title={config.offline ? 'Offline is on' : 'Reads the newest release from GitHub'}
              onClick={async () => {
                setChecking(true);
                try {
                  setRelease(await api.engineReleases());
                } catch (e) {
                  onToast(String(e instanceof Error ? e.message : e));
                } finally {
                  setChecking(false);
                }
              }}
            >
              {checking ? 'Checking…' : 'Check for a build'}
            </button>
          </div>
          {release?.rows.length === 0 && <div className="text-[11px] text-obsidian-muted">No build for this system can be downloaded; use the guide below.</div>}
          {release?.rows.map((r) => {
            const have = engines.some((e) => e.name === r.folder);
            return (
              <div key={r.row} data-testid="engine-release-row" className="flex items-center justify-between gap-2 font-mono text-[11px]">
                <span className="min-w-0 truncate text-obsidian-text">
                  {r.gpu}
                  {r.suggested && <span className="ml-1.5 px-1 rounded border border-orchid-emerald/40 text-orchid-emerald">Suggested</span>}
                  <span className="ml-1.5 text-obsidian-muted">{gbOf(r.size)}</span>
                </span>
                <button
                  type="button"
                  className={btnCls}
                  disabled={have || config.offline}
                  onClick={async () => {
                    try {
                      await api.engineDownload(r.row);
                      await refreshDownloads();
                      onToast(`Downloading ${r.folder} (Settings → Downloads)`);
                    } catch (e) {
                      onToast(String(e instanceof Error ? e.message : e));
                    }
                  }}
                >
                  {have ? 'Installed' : 'Download'}
                </button>
              </div>
            );
          })}
        </div>
        {info?.guide && (
          <details id="engine-download-guide" className="group pt-1 border-t border-obsidian-border">
            <summary className="flex items-center gap-1 cursor-pointer list-none text-obsidian-text select-none">
              <ChevronRight className="w-3 h-3 transition-transform group-open:rotate-90" /> Which download?
            </summary>
            <div className="mt-2 space-y-2">
              <p className="text-[11.5px] text-obsidian-muted leading-relaxed">{info.guide.intro}</p>
              {info.guide.rows.map((r) => (
                <div key={r.gpu} className="text-[11.5px]">
                  <div className="text-obsidian-text">{r.gpu}</div>
                  <div className="font-mono text-[10.5px] text-orchid-blue/90 break-all">{r.zip}</div>
                  <div className="text-obsidian-muted">{r.note}</div>
                </div>
              ))}
              <button type="button" className={btnCls} onClick={() => void api.openUrl(info.guide!.releases_url)}>
                Open llama.cpp releases
              </button>
            </div>
          </details>
        )}
      </div>
    </section>
  );
}
