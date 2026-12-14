// Model list for the composer's model panel (checklist C3–C7): grouped by
// Local then each provider, with search, keyboard navigation, badges, and
// unavailable models greyed with the reason.
import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowLeft, Cloud, Search } from 'lucide-react';
import type { ModelProfile, ProviderInfo, ProviderPreset } from '../../api/types';
import { useModelFit } from '../../state/modelFit';
import { FitBadge } from './FitBadge';

/** 131072 -> "128K", 1048576 -> "1M". */
export function fmtCtx(n: number): string {
  if (n >= 1048576 && n % 1048576 === 0) return `${n / 1048576}M`;
  if (n >= 1048576) return `${(n / 1048576).toFixed(1)}M`;
  return `${Math.round(n / 1024)}K`;
}

/** Context presets for a model (checklist C8b): local models get 4K–128K;
 *  cloud models get powers of two up to their own window, plus the window. */
export function contextPresets(m?: ModelProfile | null): number[] {
  if (!m || !isCloudModel(m)) return [4096, 8192, 16384, 32768, 65536, 131072];
  const max = Math.max(1024, m.default_ctx || 0);
  const steps = [32768, 131072, 262144, 524288, 1048576, 2097152].filter((s) => s < max);
  return [...steps.slice(-4), max];
}

export function isCloudModel(m: ModelProfile) {
  return Boolean(m.provider && m.provider !== 'local');
}

/** Served by a provider marked "runs on this PC" (decision 0032): nothing
 *  leaves the machine, so no CLOUD chip, no key needed, works offline. */
export function isOnThisPc(m: ModelProfile | null | undefined, providers: ProviderInfo[]) {
  return Boolean(m && isCloudModel(m) && providers.find((p) => p.id === m.provider)?.on_this_pc);
}

/** Why a model cannot be used right now, or null. */
export function unavailableReason(m: ModelProfile, providers: ProviderInfo[], offline: boolean): string | null {
  if (!isCloudModel(m)) return null;
  const p = providers.find((x) => x.id === m.provider);
  if (!p) return 'Provider not configured';
  if (p.on_this_pc) return null;
  if (offline) return 'Offline';
  if (!p.has_key) return 'No API key';
  return null;
}

/** The "Local (external)" chip for a model served by a provider on this PC. */
export function LocalExternalChip({ className = '' }: { className?: string }) {
  return (
    <span
      title="Served by another program on this PC: nothing leaves the machine"
      className={`px-1 rounded border border-orchid-emerald/40 text-orchid-emerald font-mono text-[9.5px] ${className}`}
    >
      Local (external)
    </span>
  );
}

export function ModelBadges({
  m,
  loaded,
  providers = [],
  providerPresets = [],
}: {
  m: ModelProfile;
  loaded: boolean;
  providers?: ProviderInfo[];
  providerPresets?: ProviderPreset[];
}) {
  const cloud = isCloudModel(m);
  const canSee = cloud
    ? m.vision ?? Boolean(providerPresets.find((p) => p.kind === providers.find((pr) => pr.id === m.provider)?.kind)?.model_vision)
    : Boolean(m.mmproj_path);
  return (
    <span className="flex items-center gap-1 font-mono text-[9.5px] text-obsidian-muted">
      {isOnThisPc(m, providers) ? (
        <LocalExternalChip />
      ) : cloud ? (
        <span className="px-1 rounded border border-violet-400/40 text-violet-300">CLOUD</span>
      ) : (
        <span className="px-1 rounded border border-obsidian-border">{m.type === 'moe' ? 'MoE' : 'local'}</span>
      )}
      {m.supports_thinking && <span className="px-1 rounded border border-obsidian-border">think</span>}
      {canSee && <span className="px-1 rounded border border-obsidian-border">vision</span>}
      <span>{Math.round((m.default_ctx || 0) / 1024)}K</span>
      {loaded && <span className="px-1 rounded bg-orchid-emerald/15 text-orchid-emerald">loaded</span>}
    </span>
  );
}

export function ModelList({
  models,
  providers,
  providerPresets = [],
  offline,
  activeModelId,
  loadedModelId,
  onPick,
  onBack,
  onManage,
}: {
  models: ModelProfile[];
  providers: ProviderInfo[];
  providerPresets?: ProviderPreset[];
  offline: boolean;
  activeModelId: string;
  loadedModelId: string | null;
  onPick: (id: string) => void;
  onBack: () => void;
  onManage: () => void;
}) {
  const [query, setQuery] = useState('');
  const [cursor, setCursor] = useState(0);
  const fit = useModelFit();
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => inputRef.current?.focus(), []);

  const groups = useMemo(() => {
    const q = query.trim().toLowerCase();
    const match = (m: ModelProfile) => !q || `${m.label} ${m.id} ${m.provider || ''} ${m.remote_model || ''}`.toLowerCase().includes(q);
    const label = (pid: string) => providers.find((p) => p.id === pid)?.label || pid;
    const byGroup = new Map<string, ModelProfile[]>();
    for (const m of models.filter(match)) {
      const key = isCloudModel(m) ? label(m.provider!) : 'Local';
      byGroup.set(key, [...(byGroup.get(key) || []), m]);
    }
    return [...byGroup.entries()].sort(([a], [b]) => (a === 'Local' ? -1 : b === 'Local' ? 1 : a.localeCompare(b)));
  }, [models, providers, query]);
  const flat = groups.flatMap(([, ms]) => ms);
  useEffect(() => setCursor(0), [query]);

  const pick = (m: ModelProfile) => {
    if (unavailableReason(m, providers, offline)) return;
    onPick(m.id);
  };

  return (
    <div
      className="flex flex-col min-h-0 h-full"
      onKeyDown={(e) => {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          setCursor((c) => Math.min(c + 1, flat.length - 1));
        } else if (e.key === 'ArrowUp') {
          e.preventDefault();
          setCursor((c) => Math.max(c - 1, 0));
        } else if (e.key === 'Enter' && flat[cursor]) {
          e.preventDefault();
          pick(flat[cursor]);
        } else if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onBack();
        }
      }}
    >
      <div className="flex items-center gap-2 pb-2 shrink-0">
        <button type="button" onClick={onBack} title="Back (Esc)" className="p-1 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated">
          <ArrowLeft className="w-3.5 h-3.5" />
        </button>
        <div className="flex-1 flex items-center gap-1.5 h-7 px-2 rounded-md bg-obsidian-bg border border-obsidian-border focus-within:border-orchid-blue/60">
          <Search className="w-3 h-3 text-obsidian-muted" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search models"
            className="flex-1 min-w-0 bg-transparent text-xs text-obsidian-text focus:outline-none"
          />
        </div>
      </div>
      <div className="flex-1 min-h-0 overflow-y-auto space-y-2.5 pr-0.5">
        {flat.length === 0 && <div className="py-4 text-center text-[11px] text-obsidian-muted">No models match</div>}
        {groups.map(([name, ms]) => (
          <div key={name}>
            <div className="flex items-center gap-1 px-1 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
              {name !== 'Local' && <Cloud className="w-3 h-3 text-violet-300" />}
              {name}
            </div>
            <div className="space-y-1">
              {ms.map((m) => {
                const idx = flat.indexOf(m);
                const reason = unavailableReason(m, providers, offline);
                const selected = m.id === activeModelId;
                return (
                  <button
                    key={m.id}
                    type="button"
                    disabled={Boolean(reason)}
                    title={reason || m.id}
                    onMouseEnter={() => setCursor(idx)}
                    onClick={() => pick(m)}
                    className={`w-full px-2.5 py-1.5 rounded-lg border text-left transition disabled:opacity-45 disabled:cursor-not-allowed ${
                      selected
                        ? 'border-orchid-blue bg-orchid-blue/10'
                        : idx === cursor
                          ? 'border-obsidian-border bg-obsidian-elevated'
                          : 'border-transparent hover:bg-obsidian-elevated/60'
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-medium text-obsidian-text truncate">{m.label}</span>
                      {reason && <span className="font-mono text-[10px] text-orchid-amber shrink-0">{reason}</span>}
                    </div>
                    <span className="flex items-center gap-1">
                      <ModelBadges m={m} loaded={m.id === loadedModelId} providers={providers} providerPresets={providerPresets} />
                      {(() => {
                        const f = fit?.models.find((x) => x.id === m.id);
                        return f && !isCloudModel(m) ? <FitBadge badge={f.estimate.badge} reason={f.estimate.reason} /> : null;
                      })()}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </div>
      <button type="button" onClick={onManage} className="mt-2 shrink-0 text-left font-mono text-[10.5px] text-orchid-blue hover:underline">
        Manage models…
      </button>
    </div>
  );
}
