// Settings → Providers (spec 07-ui §6, 04-inference §1.1): the Offline
// switch, any number of OpenAI-compatible providers with their keys, and
// adding models per provider by hand or from the provider's own list. The
// full Models/Providers redesign comes in Phase 7 (UX polish) on top of this API.
import { useEffect, useState } from 'react';
import { Check, Cloud, Cpu, KeyRound, Plus, RefreshCw, Search, Trash2, WifiOff } from 'lucide-react';
import { api } from '../../api/client';
import type { AppConfig, LocalServer, ModelProfile, ProviderInfo, ProviderPreset } from '../../api/types';
import { LocalExternalChip } from '../composer/ModelList';
import { confirmDialog } from '../../ui/dialog';

interface Props {
  config: AppConfig;
  providers: ProviderInfo[];
  presets: ProviderPreset[];
  models: ModelProfile[];
  onConfigSaved: (cfg: AppConfig) => void;
  onProvidersChange: (p: ProviderInfo[]) => void;
  onModelsChange: (m: ModelProfile[]) => void;
  onToast: (msg: string) => void;
}

const input =
  'w-full h-8 px-2.5 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60';
const btn =
  'inline-flex items-center gap-1 px-2.5 h-7 rounded-md border border-obsidian-border bg-obsidian-elevated hover:bg-obsidian-border text-[11px] text-obsidian-text transition disabled:opacity-40';

/** 127.x, ::1 or localhost: the only addresses "Runs on this PC" allows (decision 0032). */
export function isLoopbackUrl(url: string): boolean {
  try {
    const h = new URL(url.trim()).hostname.toLowerCase().replace(/^\[|\]$/g, '');
    return h === 'localhost' || h === '::1' || /^127\.\d+\.\d+\.\d+$/.test(h);
  } catch {
    return false;
  }
}

function slug(s: string): string {
  return s.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48);
}

function ProviderCard({
  p,
  models,
  onRemove,
  onToggleLocal,
  onKeyChanged,
  onModelsChange,
  onToast,
}: {
  p: ProviderInfo;
  models: ModelProfile[];
  onRemove: () => void;
  onToggleLocal: (on: boolean) => void;
  onKeyChanged: (hasKey: boolean) => void;
  onModelsChange: (m: ModelProfile[]) => void;
  onToast: (msg: string) => void;
}) {
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [fetched, setFetched] = useState<string[] | null>(null);
  const [contexts, setContexts] = useState<Record<string, number>>({});
  const [maxOutputs, setMaxOutputs] = useState<Record<string, number>>({});
  const [visionOfFetched, setVisionOfFetched] = useState<Record<string, boolean>>({});
  const [thinkingOfFetched, setThinkingOfFetched] = useState<Record<string, boolean>>({});
  const [effortLevelsOfFetched, setEffortLevelsOfFetched] = useState<Record<string, string[]>>({});
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [byHand, setByHand] = useState('');
  const [error, setError] = useState<string | null>(null);
  const mine = models.filter((m) => m.provider === p.id);
  const have = new Set(mine.map((m) => m.remote_model));
  const local = Boolean(p.on_this_pc);
  const reachable = p.has_key || local;

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const addModels = (ids: string[]) =>
    run(async () => {
      const r = await api.addProviderModels(p.id, ids, {
        contexts,
        max_outputs: maxOutputs,
        vision: visionOfFetched,
        thinking: thinkingOfFetched,
        effort_levels: effortLevelsOfFetched,
      });
      onModelsChange(r.models);
      onToast(r.added.length ? `Added ${r.added.length} model(s) to ${p.label}` : 'Those models are already in the list');
      setPicked(new Set());
      setByHand('');
    });

  return (
    <div className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-2.5">
      <div className="flex items-center justify-between gap-2">
        <div className="min-w-0">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-obsidian-text">
            {local ? <Cpu className="w-3.5 h-3.5 text-orchid-emerald" /> : <Cloud className="w-3.5 h-3.5 text-violet-400" />}
            {p.label}
            <span className="font-mono text-[10px] font-normal text-obsidian-muted">({p.id})</span>
            {local && <LocalExternalChip />}
          </div>
          <div className="font-mono text-[10px] text-obsidian-muted truncate">{p.base_url}</div>
          {isLoopbackUrl(p.base_url) && (
            <label className="mt-1 flex items-center gap-1.5 text-[11px] text-obsidian-muted" title="A local proxy can still forward to the cloud: tick only if the server itself runs here">
              <input type="checkbox" checked={local} onChange={(e) => onToggleLocal(e.target.checked)} />
              Runs on this PC (no key needed, works offline, no cloud confirmation)
            </label>
          )}
        </div>
        <button type="button" onClick={onRemove} title="Remove provider and its key" className={btn}>
          <Trash2 className="w-3 h-3" />
        </button>
      </div>

      <div className="flex items-center gap-1.5">
        <KeyRound className={`w-3.5 h-3.5 shrink-0 ${p.has_key ? 'text-orchid-emerald' : 'text-obsidian-muted'}`} />
        <input
          type="password"
          autoComplete="off"
          placeholder={p.has_key ? 'Key saved in Windows Credential Manager' : local ? 'Key (optional for a server on this PC)' : 'Paste API key'}
          value={key}
          onChange={(e) => setKey(e.target.value)}
          className={input}
        />
        <button
          type="button"
          disabled={busy || !key.trim()}
          className={btn}
          onClick={() =>
            run(async () => {
              await api.setProviderKey(p.id, key.trim());
              setKey('');
              onKeyChanged(true);
              onToast(`Saved key for ${p.label}`);
            })
          }
        >
          Save key
        </button>
        {p.has_key && (
          <button
            type="button"
            disabled={busy}
            className={btn}
            onClick={() =>
              run(async () => {
                await api.deleteProviderKey(p.id);
                onKeyChanged(false);
              })
            }
          >
            Forget
          </button>
        )}
        <button
          type="button"
          disabled={busy || !reachable}
          className={btn}
          onClick={() =>
            run(async () => {
              const r = await api.testProvider(p.id);
              if (r.ok) onToast(`${p.label}: connected (${r.models ?? 0} models)`);
              else setError(r.error?.message || 'Test failed');
            })
          }
        >
          Test
        </button>
      </div>

      <div className="space-y-1.5">
        <div className="flex items-center justify-between">
          <span className="text-[11px] text-obsidian-muted">
            Models ({mine.length}){mine.length ? ': ' + mine.map((m) => m.label).join(', ') : ''}
          </span>
          <button
            type="button"
            disabled={busy || !reachable}
            className={btn}
            onClick={() =>
              run(async () => {
                const r = await api.fetchProviderModels(p.id);
                setFetched(r.models);
                setContexts(r.contexts || {});
                setMaxOutputs(r.max_outputs || {});
                setVisionOfFetched(r.vision || {});
                setThinkingOfFetched(r.thinking || {});
                setEffortLevelsOfFetched(r.effort_levels || {});
              })
            }
          >
            <RefreshCw className="w-3 h-3" /> Fetch models
          </button>
        </div>
        {fetched && (
          <div className="max-h-40 overflow-y-auto rounded border border-obsidian-border p-1.5 space-y-0.5">
            {fetched.map((id) => (
              <label key={id} className="flex items-center gap-2 font-mono text-[11px] text-obsidian-text">
                <input
                  type="checkbox"
                  disabled={have.has(id)}
                  checked={have.has(id) || picked.has(id)}
                  onChange={(e) =>
                    setPicked((s) => {
                      const n = new Set(s);
                      if (e.target.checked) n.add(id);
                      else n.delete(id);
                      return n;
                    })
                  }
                />
                {id}
              </label>
            ))}
            <button type="button" disabled={busy || picked.size === 0} className={btn} onClick={() => addModels([...picked])}>
              <Check className="w-3 h-3" /> Add {picked.size || ''} selected
            </button>
          </div>
        )}
        <div className="flex items-start gap-1.5">
          <textarea
            rows={2}
            placeholder="Or add by hand: model ids, one per line"
            value={byHand}
            onChange={(e) => setByHand(e.target.value)}
            className={`${input} h-auto py-1.5 resize-none`}
          />
          <button
            type="button"
            disabled={busy || !byHand.trim()}
            className={btn}
            onClick={() => addModels(byHand.split('\n').map((s) => s.trim()).filter(Boolean))}
          >
            <Plus className="w-3 h-3" /> Add
          </button>
        </div>
      </div>
      {error && <div className="font-mono text-[11px] text-orchid-crimson">{error}</div>}
    </div>
  );
}

export function ProvidersPanel({ config, providers, presets, models, onConfigSaved, onProvidersChange, onModelsChange, onToast }: Props) {
  const [presetIdx, setPresetIdx] = useState(0);
  const [draft, setDraft] = useState({ id: '', label: '', base_url: '' });
  // "Runs on this PC" for the provider being added: ticked for a loopback
  // URL until the user unticks it (decision 0032).
  const [draftLocal, setDraftLocal] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [detected, setDetected] = useState<LocalServer[] | null>(null);
  const [detecting, setDetecting] = useState(false);
  const draftLoopback = isLoopbackUrl(draft.base_url);
  const draftOnThisPc = draftLoopback && (draftLocal ?? true);

  useEffect(() => {
    const p = presets[presetIdx];
    if (p) setDraft({ id: p.id, label: p.label, base_url: p.base_url });
  }, [presetIdx, presets]);

  const save = async (next: ProviderInfo[]) => {
    setError(null);
    try {
      const r = await api.saveProviders(next);
      onProvidersChange(r.providers);
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    }
  };

  const add = async () => {
    const id = slug(draft.id || draft.label);
    if (providers.some((p) => p.id === id)) {
      setError(`A provider with id '${id}' already exists`);
      return;
    }
    const kind = presets[presetIdx]?.kind || 'openai';
    const entry: ProviderInfo = { id, kind, label: draft.label.trim() || id, base_url: draft.base_url.trim() };
    if (draftOnThisPc) entry.on_this_pc = true;
    if (await save([...providers, entry])) {
      onToast(draftOnThisPc ? `Added ${entry.label}. Fetch its models next.` : `Added ${draft.label || id}. Paste its key next.`);
      setDraftLocal(null);
    }
  };

  const detect = async () => {
    setDetecting(true);
    setError(null);
    try {
      setDetected((await api.detectLocalServers()).servers);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDetecting(false);
    }
  };

  const addDetected = async (s: LocalServer) => {
    let id = slug(s.label.split('/')[0]) || 'local';
    for (let n = 2; providers.some((p) => p.id === id); n++) id = `${slug(s.label.split('/')[0]) || 'local'}-${n}`;
    const entry: ProviderInfo = { id, kind: 'openai', label: s.label, base_url: s.base_url, on_this_pc: true };
    if (await save([...providers, entry])) {
      setDetected((d) => d?.map((x) => (x.base_url === s.base_url ? { ...x, added: true } : x)) ?? null);
      onToast(`Added ${s.label}. Fetch its models next.`);
    }
  };

  return (
    <div className="space-y-4">
      <label className="flex items-center justify-between gap-3 rounded-lg border border-obsidian-border bg-obsidian-bg/60 px-3 py-2">
        <span className="flex items-center gap-2 text-xs text-obsidian-text">
          <WifiOff className="w-3.5 h-3.5 text-orchid-crimson" />
          <span>
            <span className="font-semibold">Offline</span>
            <span className="block text-[11px] text-obsidian-muted">Turns off cloud models, web tools and remote access together. Servers on this PC keep working.</span>
          </span>
        </span>
        <input
          type="checkbox"
          checked={config.offline}
          onChange={async (e) => {
            try {
              onConfigSaved(await api.saveConfig({ ...config, offline: e.target.checked }));
            } catch (err) {
              onToast(String(err));
            }
          }}
        />
      </label>

      {providers.length === 0 && (
        <div className="text-[11px] text-obsidian-muted">
          No providers yet. Everything runs on Orchid's own engine until you add one.
        </div>
      )}
      {providers.map((p) => (
        <ProviderCard
          key={p.id}
          p={p}
          models={models}
          onToast={onToast}
          onModelsChange={onModelsChange}
          onToggleLocal={(on) => void save(providers.map((x) => (x.id === p.id ? { ...x, on_this_pc: on || undefined } : x)))}
          onKeyChanged={(has) => onProvidersChange(providers.map((x) => (x.id === p.id ? { ...x, has_key: has } : x)))}
          onRemove={async () => {
            if (await confirmDialog({ title: `Remove ${p.label}?`, body: 'Its saved key is deleted too. Its models stay in the list.', confirmLabel: 'Remove', danger: true })) {
              void save(providers.filter((x) => x.id !== p.id));
            }
          }}
        />
      ))}

      <div className="rounded-lg border border-dashed border-obsidian-border p-3 space-y-2">
        <div className="flex items-center justify-between gap-2">
          <div>
            <div className="text-xs font-semibold text-obsidian-text">Servers on this PC</div>
            <div className="text-[11px] text-obsidian-muted">Ollama, LM Studio, llama-server and others already running here. Asks only 127.0.0.1.</div>
          </div>
          <button type="button" onClick={detect} disabled={detecting} className={btn}>
            <Search className="w-3 h-3" /> {detecting ? 'Looking…' : 'Detect local servers'}
          </button>
        </div>
        {detected && detected.length === 0 && <div className="text-[11px] text-obsidian-muted">No server answered on the usual ports. Add one by hand below.</div>}
        {detected?.map((s) => (
          <div key={s.base_url} className="flex items-center justify-between gap-2 rounded border border-obsidian-border px-2 py-1.5">
            <span className="min-w-0">
              <span className="text-xs text-obsidian-text">{s.label}</span>
              <span className="ml-2 font-mono text-[10px] text-obsidian-muted">{s.base_url} · {s.models} model(s)</span>
            </span>
            <button type="button" disabled={s.added} onClick={() => void addDetected(s)} className={btn}>
              {s.added ? <><Check className="w-3 h-3" /> Added</> : <><Plus className="w-3 h-3" /> Add</>}
            </button>
          </div>
        ))}
      </div>

      <div className="rounded-lg border border-dashed border-obsidian-border p-3 space-y-2">
        <div className="text-xs font-semibold text-obsidian-text">Add provider</div>
        <div className="grid grid-cols-2 gap-2">
          <select value={presetIdx} onChange={(e) => setPresetIdx(Number(e.target.value))} className={input}>
            {presets.map((p, i) => (
              <option key={p.label} value={i}>
                {p.label}
              </option>
            ))}
          </select>
          <input placeholder="Name" value={draft.label} onChange={(e) => setDraft({ ...draft, label: e.target.value })} className={input} />
          <input placeholder="id (e.g. openrouter)" value={draft.id} onChange={(e) => setDraft({ ...draft, id: e.target.value })} className={input} />
          <input placeholder="Base URL (…/v1)" value={draft.base_url} onChange={(e) => setDraft({ ...draft, base_url: e.target.value })} className={input} />
        </div>
        {draftLoopback && (
          <label className="flex items-center gap-1.5 text-[11px] text-obsidian-muted">
            <input type="checkbox" checked={draftOnThisPc} onChange={(e) => setDraftLocal(e.target.checked)} />
            Runs on this PC: no key needed, works offline. Untick if this address forwards to a cloud service.
          </label>
        )}
        <button type="button" onClick={add} disabled={!draft.base_url.trim()} className={btn}>
          <Plus className="w-3 h-3" /> Add provider
        </button>
        {error && <div className="font-mono text-[11px] text-orchid-crimson">{error}</div>}
      </div>
    </div>
  );
}
