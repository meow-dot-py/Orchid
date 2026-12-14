// Settings → Models (checklist G3): one list grouped by provider with a
// details pane. Cloud models hide local-only fields; sampler numbers sit
// under Advanced. Budgets and loop-guard overrides stay in models.json.
import { useEffect, useMemo, useState } from 'react';
import { ChevronRight, Download, FolderSearch, Plus, Search, Trash2 } from 'lucide-react';
import { api } from '../../api/client';
import type { AppConfig, FamilyEffort, ModelProfile, ProviderInfo, ProviderPreset, SamplersConfig } from '../../api/types';
import { effortLevelsForModel } from '../../state/drafts';
import { fmtCtx, isCloudModel, ModelBadges } from '../composer/ModelList';
import { FitBadge } from '../composer/FitBadge';
import { HubDownload } from './HubDownload';
import { refreshModelFit, useModelFit } from '../../state/modelFit';
import { btnCls, Field, inputCls, primaryBtnCls, SectionTitle, Toggle } from './parts';
import { confirmDialog } from '../../ui/dialog';
import { NumberInput } from '../../ui/NumberInput';

const SAMPLER_FIELDS: Array<[keyof SamplersConfig, string, number]> = [
  ['temperature', 'Temperature', 0.05],
  ['top_p', 'Top P', 0.01],
  ['top_k', 'Top K', 1],
  ['min_p', 'Min P', 0.01],
  ['presence_penalty', 'Presence penalty', 0.1],
  ['repeat_penalty', 'Repeat penalty', 0.01],
];

function SamplerEditor({ label, value, onChange }: { label: string; value?: SamplersConfig | null; onChange: (s: SamplersConfig) => void }) {
  const v = (value || {}) as SamplersConfig;
  return (
    <div className="space-y-1.5">
      <div className="text-[11px] font-medium text-obsidian-text">{label}</div>
      <div className="grid grid-cols-3 gap-2">
        {SAMPLER_FIELDS.map(([k, name, step]) => (
          <Field key={k} label={name}>
            <NumberInput
              nullable
              step={step}
              integer={k === 'top_k'}
              className={inputCls}
              value={v[k] as number | undefined}
              onChange={(n) => onChange({ ...v, [k]: n === null ? undefined : n } as SamplersConfig)}
            />
          </Field>
        ))}
      </div>
    </div>
  );
}

function validate(m: ModelProfile, all: ModelProfile[]): Record<string, string> {
  const e: Record<string, string> = {};
  if (!m.id.trim()) e.id = 'Needs an id';
  else if (all.filter((x) => x.id === m.id).length > 1) e.id = 'Another model has this id';
  if (!m.label.trim()) e.label = 'Needs a name';
  if (!isCloudModel(m) && !m.gguf_path.trim()) e.gguf = 'Path to the .gguf file';
  if (isCloudModel(m) && !(m.remote_model || '').trim()) e.remote = 'The model name as the provider knows it';
  if (!(m.default_ctx >= 1024)) e.ctx = 'At least 1024';
  return e;
}

/** The details pane shows the Hugging Face download panel. */
const HUB = '__download__';

export function ModelsSection({
  config,
  models,
  familyEfforts = [],
  providers,
  providerPresets = [],
  loadedModelId,
  onModelsSaved,
  onConfigSaved,
  onToast,
  onOpenDownloads,
}: {
  config: AppConfig;
  models: ModelProfile[];
  familyEfforts?: FamilyEffort[];
  providers: ProviderInfo[];
  providerPresets?: ProviderPreset[];
  loadedModelId: string | null;
  onModelsSaved: (m: ModelProfile[]) => void;
  onConfigSaved: (c: AppConfig) => void;
  onToast: (m: string) => void;
  onOpenDownloads: () => void;
}) {
  const [draft, setDraft] = useState<ModelProfile[]>(models);
  const [selected, setSelected] = useState<string | null>(models[0]?.id ?? null);
  const [query, setQuery] = useState('');
  const [advanced, setAdvanced] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [benching, setBenching] = useState<string | null>(null);
  const [effortDraft, setEffortDraft] = useState('');
  const fitReport = useModelFit();
  useEffect(() => setDraft(models), [models]);

  const current = draft.find((m) => m.id === selected) || null;
  useEffect(() => {
    setEffortDraft(
      current?.effort_levels && current.effort_levels.length > 0 ? current.effort_levels.join(', ') : ''
    );
  }, [current?.id]);
  const familyDefaultEfforts = current
    ? effortLevelsForModel({ ...current, effort_levels: null }, familyEfforts)
    : [];
  const effortHidden = Array.isArray(current?.effort_levels) && current.effort_levels.length === 0;
  const commitEffortLevels = () => {
    if (!current || effortHidden) return;
    const seen = new Set<string>();
    const parsed = effortDraft
      .split(',')
      .map((s) => s.trim().toLowerCase())
      .filter((s) => s.length > 0 && !seen.has(s) && (seen.add(s), true));
    update({ effort_levels: parsed.length > 0 ? parsed : null });
    setEffortDraft(parsed.join(', '));
  };
  const errors = current ? validate(current, draft) : {};
  const allValid = draft.every((m) => Object.keys(validate(m, draft)).length === 0);
  const dirty = JSON.stringify(draft) !== JSON.stringify(models);

  const groups = useMemo(() => {
    const q = query.trim().toLowerCase();
    const label = (pid: string) => providers.find((p) => p.id === pid)?.label || pid;
    const g = new Map<string, ModelProfile[]>();
    for (const m of draft.filter((m) => !q || `${m.label} ${m.id}`.toLowerCase().includes(q))) {
      const key = isCloudModel(m) ? label(m.provider!) : 'Local';
      g.set(key, [...(g.get(key) || []), m]);
    }
    return [...g.entries()].sort(([a], [b]) => (a === 'Local' ? -1 : b === 'Local' ? 1 : a.localeCompare(b)));
  }, [draft, providers, query]);

  const update = (patch: Partial<ModelProfile>) => {
    if (!current) return;
    const nextId = patch.id ?? current.id;
    setDraft((d) => d.map((m) => (m.id === current.id ? { ...m, ...patch } : m)));
    if (patch.id !== undefined) setSelected(nextId);
  };

  const save = async () => {
    try {
      const r = await api.saveModels(draft);
      onModelsSaved(r.models);
      void refreshModelFit();
      onToast('Saved models.json');
    } catch (e) {
      onToast(String(e));
    }
  };

  const scan = async () => {
    setScanning(true);
    try {
      const r = await api.scanModels(config.models_dir);
      const known = new Set(draft.map((m) => m.gguf_path.toLowerCase()));
      const found = r.models.filter((m) => !known.has(m.gguf_path.toLowerCase()));
      setDraft((d) => [...d, ...found]);
      if (found[0]) setSelected(found[0].id);
      onToast(`Found ${r.models.length} GGUF (${found.length} new). Save to keep them.`);
    } catch (e) {
      onToast(String(e));
    } finally {
      setScanning(false);
    }
  };

  const addLocal = () => {
    const id = `local-${draft.length + 1}`;
    const m = { id, label: 'New local model', type: 'dense', gguf_path: '', mmproj_path: null, default_ctx: 16384, default_cpu_moe: null, mmproj_cpu_moe_delta: 2, kv_quant: null, supports_thinking: true, cache_reuse: 0, extra_args: [] } as ModelProfile;
    setDraft((d) => [...d, m]);
    setSelected(id);
  };

  return (
    <div className="flex flex-col h-full min-h-0">
      <SectionTitle title="Models" hint="Local models from your models folder, and cloud models added under Providers." />
      <div className="flex-1 min-h-0 grid grid-cols-[minmax(180px,240px)_1fr] gap-3">
        {/* List */}
        <div className="flex flex-col min-h-0 rounded-lg border border-obsidian-border bg-obsidian-bg/50">
          <div className="p-2 border-b border-obsidian-border flex items-center gap-1.5">
            <Search className="w-3 h-3 text-obsidian-muted" />
            <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search" className="flex-1 min-w-0 bg-transparent text-xs text-obsidian-text focus:outline-none" />
          </div>
          <div className="flex-1 min-h-0 overflow-y-auto p-1.5 space-y-2">
            {groups.map(([name, ms]) => (
              <div key={name}>
                <div className="px-1.5 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">{name}</div>
                {ms.map((m) => {
                  const bad = Object.keys(validate(m, draft)).length > 0;
                  return (
                    <button
                      key={m.id}
                      type="button"
                      onClick={() => setSelected(m.id)}
                      className={`w-full text-left px-2 py-1.5 rounded-md text-xs transition ${
                        m.id === selected ? 'bg-orchid-blue/15 text-obsidian-text' : 'text-obsidian-muted hover:bg-obsidian-elevated hover:text-obsidian-text'
                      }`}
                    >
                      <span className="flex items-center gap-1">
                        <span className="truncate">{m.label}</span>
                        {bad && <span className="w-1.5 h-1.5 rounded-full bg-orchid-crimson shrink-0" title="Has errors" />}
                      </span>
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
          <div className="p-2 border-t border-obsidian-border flex flex-wrap gap-1.5">
            <button type="button" onClick={scan} disabled={scanning} className={btnCls}>
              <FolderSearch className="w-3 h-3" /> {scanning ? 'Scanning…' : 'Scan folder'}
            </button>
            <button type="button" onClick={addLocal} className={btnCls}>
              <Plus className="w-3 h-3" /> Add
            </button>
            <button type="button" onClick={() => setSelected(HUB)} className={btnCls} title="Download a model from Hugging Face">
              <Download className="w-3 h-3" /> Download
            </button>
          </div>
        </div>

        {/* Details */}
        <div className="min-h-0 overflow-y-auto pr-1">
          {selected === HUB ? (
            <HubDownload offline={config.offline} onToast={onToast} onOpenDownloads={onOpenDownloads} />
          ) : !current ? (
            <div className="h-full flex items-center justify-center text-xs text-obsidian-muted">
              No models yet. Scan your models folder, or add a cloud provider.
            </div>
          ) : (
            <div className="space-y-4">
              <div className="flex items-center justify-between gap-2">
                <ModelBadges m={current} loaded={current.id === loadedModelId} providers={providers} providerPresets={providerPresets} />
                <button
                  type="button"
                  title="Remove from the list (files stay on disk)"
                  onClick={() => {
                    setDraft((d) => d.filter((m) => m.id !== current.id));
                    setSelected(null);
                  }}
                  className="p-1.5 rounded text-obsidian-muted hover:text-orchid-crimson"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <Field label="Name" error={errors.label}>
                  <input className={inputCls} value={current.label} onChange={(e) => update({ label: e.target.value })} />
                </Field>
                <Field label="Id" error={errors.id} hint="Used by sessions; change with care">
                  <input className={inputCls} value={current.id} onChange={(e) => update({ id: e.target.value.trim() })} />
                </Field>
                <Field label="Default context" error={errors.ctx}>
                  <NumberInput
                    integer
                    step={1024}
                    enforceBoundsLive={false}
                    className={inputCls}
                    value={current.default_ctx}
                    onChange={(n) => update({ default_ctx: n })}
                  />
                </Field>
                <Field label="Max output tokens" hint="Empty: Auto (provider default; Anthropic uses config ceiling)">
                  <NumberInput
                    nullable
                    integer
                    min={1}
                    step={1024}
                    placeholder="Auto"
                    className={inputCls}
                    value={current.max_output ?? null}
                    onChange={(n) => update({ max_output: n })}
                  />
                </Field>
                {isCloudModel(current) ? (
                  <>
                    <Field label="Model name at the provider" error={errors.remote}>
                      <input className={inputCls} value={current.remote_model || ''} onChange={(e) => update({ remote_model: e.target.value })} />
                    </Field>
                    <Field label="Sees images" hint="Images go to it with every message (04 §2.4)">
                      <select
                        aria-label="Sees images"
                        className={inputCls}
                        value={current.vision === true ? 'yes' : current.vision === false ? 'no' : ''}
                        onChange={(e) => update({ vision: e.target.value === '' ? null : e.target.value === 'yes' })}
                      >
                        <option value="">Provider default</option>
                        <option value="yes">Yes</option>
                        <option value="no">No (text only)</option>
                      </select>
                    </Field>
                  </>
                ) : (
                  <Field label="Type">
                    <select className={inputCls} value={current.type} onChange={(e) => update({ type: e.target.value as ModelProfile['type'] })}>
                      <option value="dense">Dense</option>
                      <option value="moe">MoE</option>
                    </select>
                  </Field>
                )}
              </div>

              {!isCloudModel(current) && (() => {
                const f = fitReport?.models.find((x) => x.id === current.id);
                const saved = models.find((m) => m.id === current.id);
                const h = f?.header;
                const gb = (mb: number) => `${(mb / 1024).toFixed(1)} GB`;
                const b = saved?.benchmark;
                return (
                  <div data-testid="model-fit" className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-1.5 text-xs">
                    {h ? (
                      <div className="font-mono text-[11px] text-obsidian-muted">
                        {h.architecture} · {h.layers} layers
                        {h.experts > 0 ? ` · ${h.experts_used} of ${h.experts} experts` : ''}
                        {h.native_ctx ? ` · native ${fmtCtx(h.native_ctx)} context` : ''} · {gb(h.weights_mb)}
                        {h.shards > 1 ? ` in ${h.shards} files` : ''}
                      </div>
                    ) : f?.damaged ? (
                      <div className="text-[11.5px] text-orchid-crimson">The model file can't be read (damaged?): {f.damaged}</div>
                    ) : null}
                    {f && (
                      <div className="flex items-start gap-2">
                        <FitBadge badge={f.estimate.badge} reason={f.estimate.reason} />
                        <span className="text-[11.5px] text-obsidian-muted">
                          About: {f.estimate.reason}
                          {f.estimate.kv_mb ? ` · KV cache ${gb(f.estimate.kv_mb)} at ${fmtCtx(f.ctx)}` : ''}
                          {dirty ? ' (save to update)' : ''}
                        </span>
                      </div>
                    )}
                    <div className="flex items-center gap-2 pt-1">
                      <button
                        type="button"
                        className={btnCls}
                        disabled={benching !== null || dirty}
                        title={dirty ? 'Save first' : 'Loads the model and measures tokens per second on a short fixed prompt'}
                        onClick={async () => {
                          setBenching(current.id);
                          try {
                            const r = await api.benchmarkModel(current.id);
                            onModelsSaved(models.map((m) => (m.id === current.id ? { ...m, benchmark: r } : m)));
                            onToast(`${current.label}: ${r.gen_tps.toFixed(1)} tok/s`);
                          } catch (e) {
                            onToast(String(e instanceof Error ? e.message : e));
                          } finally {
                            setBenching(null);
                          }
                        }}
                      >
                        {benching === current.id ? 'Benchmarking…' : 'Benchmark'}
                      </button>
                      {b && (
                        <span data-testid="benchmark-result" className="font-mono text-[11px] text-obsidian-muted">
                          {b.gen_tps.toFixed(1)} tok/s · prompt {b.prompt_tps.toFixed(0)} tok/s · {b.placement || '?'}
                          {b.device ? ` · ${b.device}` : ''} · {fmtCtx(b.ctx)} · {b.at.slice(0, 10)}
                        </span>
                      )}
                    </div>
                  </div>
                );
              })()}

              {!isCloudModel(current) && (
                <div className="space-y-3">
                  <Field label="GGUF file" error={errors.gguf}>
                    <input className={inputCls} value={current.gguf_path} onChange={(e) => update({ gguf_path: e.target.value })} />
                  </Field>
                  <Field label="Vision projector (mmproj)" hint="Optional">
                    <input className={inputCls} value={current.mmproj_path || ''} onChange={(e) => update({ mmproj_path: e.target.value || null })} />
                  </Field>
                  {current.mmproj_path && (
                    <Field label="Projector loads" hint="Always: every chat sees images, at the projector's memory cost. When needed: /vision turns it on per chat">
                      <select
                        aria-label="Projector loads"
                        className={inputCls}
                        value={current.vision_load || ''}
                        onChange={(e) => update({ vision_load: (e.target.value || null) as ModelProfile['vision_load'] })}
                      >
                        <option value="">Default ({config.vision_load_default === 'when_needed' ? 'when needed' : 'always'})</option>
                        <option value="always">Always</option>
                        <option value="when_needed">When needed</option>
                      </select>
                    </Field>
                  )}
                  <div className="grid grid-cols-3 gap-3">
                    {current.type === 'moe' && (
                      <Field label="Experts on CPU" hint="--n-cpu-moe; raise it if Engine shows spill">
                        <NumberInput nullable integer min={0} className={inputCls} value={current.default_cpu_moe} onChange={(n) => update({ default_cpu_moe: n })} />
                      </Field>
                    )}
                    <Field label="GPU layers" hint="Empty: llama.cpp fits the model to memory">
                      <NumberInput nullable integer min={0} placeholder="auto" className={inputCls} value={current.gpu_layers} onChange={(n) => update({ gpu_layers: n })} />
                    </Field>
                    <Field label="KV cache">
                      <select className={inputCls} value={current.kv_quant || ''} onChange={(e) => update({ kv_quant: e.target.value || null })}>
                        <option value="">f16 (default)</option>
                        <option value="q8_0">q8_0</option>
                        <option value="q4_0">q4_0</option>
                      </select>
                    </Field>
                    <Field label="Cache reuse">
                      <NumberInput integer min={0} clampOnBlur className={inputCls} value={current.cache_reuse} onChange={(n) => update({ cache_reuse: n })} />
                    </Field>
                  </div>
                  <Field label="Extra llama-server arguments" hint="Space separated, e.g. -t 6 --no-mmproj-offload">
                    <input className={inputCls} value={current.extra_args.join(' ')} onChange={(e) => update({ extra_args: e.target.value.split(/\s+/).filter(Boolean) })} />
                  </Field>
                </div>
              )}
              <Toggle checked={current.supports_thinking} onChange={(v) => update({ supports_thinking: v })} label="Thinking model" hint="Shows the effort control and sends the family's thinking settings." />

              {current.supports_thinking && (
                <div className="space-y-2 rounded-lg border border-obsidian-border bg-obsidian-bg/40 p-3">
                  <label className="flex items-center gap-2 text-xs text-obsidian-text">
                    <input
                      type="checkbox"
                      checked={effortHidden}
                      onChange={(e) => {
                        if (e.target.checked) {
                          update({ effort_levels: [] });
                          setEffortDraft('');
                        } else {
                          update({ effort_levels: null });
                          setEffortDraft('');
                        }
                      }}
                    />
                    <span>Hide effort picker for this model</span>
                  </label>
                  {!effortHidden && (
                    <Field
                      label="Effort levels (comma-separated)"
                      hint={
                        familyDefaultEfforts.length > 0
                          ? `Empty inherits family default (${familyDefaultEfforts.join(', ')})`
                          : 'Empty inherits family default'
                      }
                    >
                      <input
                        className={inputCls}
                        value={effortDraft}
                        placeholder={familyDefaultEfforts.length > 0 ? familyDefaultEfforts.join(', ') : 'off, low, med, high'}
                        onChange={(e) => setEffortDraft(e.target.value)}
                        onBlur={commitEffortLevels}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            commitEffortLevels();
                          }
                        }}
                      />
                    </Field>
                  )}
                </div>
              )}

              <button type="button" onClick={() => setAdvanced((v) => !v)} className="flex items-center gap-1 text-[11px] text-obsidian-muted hover:text-obsidian-text">
                <ChevronRight className={`w-3 h-3 transition-transform ${advanced ? 'rotate-90' : ''}`} /> Advanced: sampler values
              </button>
              {advanced && (
                <div className="space-y-3 rounded-lg border border-obsidian-border p-3">
                  <SamplerEditor label="With thinking" value={current.samplers_thinking} onChange={(s) => update({ samplers_thinking: s })} />
                  <SamplerEditor label="Without thinking" value={current.samplers_instruct} onChange={(s) => update({ samplers_instruct: s })} />
                  <p className="text-[11px] text-obsidian-muted">Token budgets, thinking budgets and loop-guard thresholds come from the model family and can be overridden in models.json.</p>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
      <div className="pt-3 flex items-center justify-end gap-2">
        {!allValid && <span className="text-[11px] text-orchid-crimson">Fix the marked models to save</span>}
        <button
          type="button"
          onClick={async () => {
            if (current && config.default_model_id !== current.id && (await confirmDialog({ title: `Make ${current.label} the default for new chats?`, confirmLabel: 'Make default' }))) {
              onConfigSaved(await api.saveConfig({ ...config, default_model_id: current.id }));
            }
          }}
          disabled={!current || config.default_model_id === current?.id}
          className={btnCls}
        >
          {current && config.default_model_id === current.id ? 'Default model' : 'Make default'}
        </button>
        <button type="button" onClick={save} disabled={!dirty || !allValid} className={primaryBtnCls}>
          Save models
        </button>
      </div>
    </div>
  );
}
