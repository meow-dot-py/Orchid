import { useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from 'react';
import { contextPresets, fmtCtx, isCloudModel, ModelBadges, ModelList } from './ModelList';
import { NumberInput } from '../../ui/NumberInput';
import { ChevronDown, ChevronRight, FilePenLine, Minimize2 } from 'lucide-react';
import { effortLevelsForModel, formatEffortLabel } from '../../state/drafts';
import type {
  SkillInfo,
  CommandData,
  EffortLevel,
  FamilyEffort,
  MentionItem,
  ModelProfile,
  PermissionLevel,
  PresetData,
  ProviderInfo,
  ProviderPreset,
  SamplersConfig,
  SessionDetail,
  SessionFileInfo,
  SessionSummary,
} from '../../api/types';

/**
 * Place a composer popover so it always fits the window (checklist C2):
 * open toward the side with more room and cap the height to that room; the
 * content scrolls inside.
 */
export function useFitToWindow(ref: RefObject<HTMLElement | null>): CSSProperties {
  const [style, setStyle] = useState<CSSProperties>({ bottom: '100%', marginBottom: 8, maxHeight: 360 });
  useLayoutEffect(() => {
    const place = () => {
      const anchor = ref.current?.offsetParent as HTMLElement | null;
      if (!anchor) return;
      const r = anchor.getBoundingClientRect();
      const margin = 12;
      // The top bar overlays the window's first pixels: measure from below it.
      const topLimit = document.querySelector('header')?.getBoundingClientRect().bottom ?? 0;
      const above = r.top - topLimit - margin;
      const below = window.innerHeight - r.bottom - margin;
      setStyle(
        above >= below
          ? { bottom: '100%', marginBottom: 8, maxHeight: Math.max(160, above - 8) }
          : { top: '100%', marginTop: 8, maxHeight: Math.max(160, below - 8) }
      );
    };
    place();
    window.addEventListener('resize', place);
    return () => window.removeEventListener('resize', place);
  }, [ref]);
  return style;
}

export type ActivePopover = 'slash' | 'mention' | 'permissions' | 'model' | 'ctx' | null;

const PERM_GROUPS: Array<{ key: string; label: string }> = [
  { key: 'calc', label: 'Calculator' },
  { key: 'files_read', label: 'Read files (incl. Office, PDF)' },
  { key: 'files_write', label: 'Write and edit files' },
  { key: 'run_python', label: 'Run Python (your account’s rights)' },
  { key: 'shell', label: 'Run PowerShell (your account’s rights)' },
  { key: 'web_search', label: 'Web search' },
  { key: 'fetch_url', label: 'Fetch web pages' },
  { key: 'recaps', label: 'Read other chats’ recaps' },
  { key: 'agents', label: 'Sub-agents (delegate)' },
  { key: 'skills', label: 'Load skills' },
  { key: 'questions', label: 'Ask you questions (cards)' },
];

const PLAN_LOCKED = new Set(['files_write', 'run_python', 'shell']);

/** Slash menu: system commands, prompt templates, then skills (05 §15). */
export function getSlashItems(commands: CommandData[], filter: string, skills: SkillInfo[] = []) {
  const q = filter.toLowerCase();
  const sys = [
    { cmd: '/plan', desc: 'Toggle read-only Plan Mode', cls: 'text-orchid-amber', isPrompt: false },
    { cmd: '/vision', desc: 'Reload with --mmproj', cls: 'text-orchid-blue', isPrompt: false },
    { cmd: '/compact', desc: 'Compress older turns', cls: 'text-obsidian-text', isPrompt: false },
    { cmd: '/unload', desc: 'Free 8 GB VRAM', cls: 'text-obsidian-text', isPrompt: false },
    { cmd: '/status', desc: 'Engine & model status', cls: 'text-obsidian-text', isPrompt: false },
  ].filter((c) => c.cmd.includes(q));

  const promptCmds = commands
    .filter((c) => `/${c.name}`.toLowerCase().includes(q))
    .map((c) => ({
      cmd: `/${c.name}`,
      desc: c.description,
      cls: 'text-obsidian-text',
      isPrompt: true,
      isSkill: false,
    }));

  // A command with the same name wins.
  const taken = new Set([...sys, ...promptCmds].map((c) => c.cmd));
  const skillCmds = skills
    .filter((s) => s.on && !taken.has(`/${s.name}`) && `/${s.name}`.includes(q))
    .map((s) => ({ cmd: `/${s.name}`, desc: s.description, cls: 'text-obsidian-text', isPrompt: true, isSkill: true }));

  return [...sys.map((c) => ({ ...c, isSkill: false })), ...promptCmds, ...skillCmds];
}

export function getMentionItems(
  files: SessionFileInfo[],
  sessions: SessionSummary[],
  activeSessionId: string | null,
  filter: string,
  linked: string[] = []
): MentionItem[] {
  const q = filter.toLowerCase();
  const fileItems: MentionItem[] = files
    .filter((f) => f.name.toLowerCase().includes(q))
    .map((f) => ({
      label: f.name,
      kind: f.tier,
      meta:
        f.tier === 'image'
          ? 'image'
          : f.tier === 'inline'
            ? `inline · ${f.lines ?? 0} lines`
            : `pointer · ${Math.max(1, Math.round(f.size / 1024))} KB`,
    }));

  const memItems: MentionItem[] = sessions
    .filter((s) => s.id !== activeSessionId && `mem:${s.id}`.toLowerCase().includes(q))
    .slice(0, 8)
    .map((s) => ({
      label: `mem:${s.id}`,
      kind: 'memory',
      meta: 'summary.md',
    }));

  // Linked-folder hits arrive already fuzzy-ranked by the server ("@/src/x.rs").
  const linkedItems: MentionItem[] = linked.map((p) => ({ label: p.replace(/^@/, ''), kind: 'linked', meta: 'linked folder' }));

  return [...fileItems, ...linkedItems, ...memItems];
}

export function SlashPopover({
  commands,
  skills = [],
  filter,
  activeIndex,
  onSelect,
}: {
  commands: CommandData[];
  skills?: SkillInfo[];
  filter: string;
  activeIndex: number;
  onSelect: (cmd: string) => void;
}) {
  const items = getSlashItems(commands, filter, skills);
  const sysItems = items.filter((i) => !i.isPrompt);
  const promptItems = items.filter((i) => i.isPrompt && !i.isSkill);
  const skillItems = items.filter((i) => i.isSkill);

  return (
    <div className="popover-panel animate-pop-in absolute bottom-full left-0 mb-2 w-72 max-h-[65vh] overflow-y-auto rounded-xl bg-obsidian-surface border border-white/[0.08] shadow-2xl p-1.5 z-50">
      <div className="px-2 py-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
        Mode &amp; System Commands
      </div>
      {items.length === 0 && (
        <div className="px-2.5 py-1.5 text-[11px] font-mono text-obsidian-muted/70">
          No matching commands
        </div>
      )}
      {sysItems.map((c, idx) => (
        <button
          key={c.cmd}
          type="button"
          onClick={() => onSelect(c.cmd)}
          className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center justify-between text-xs transition ${
            idx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
          }`}
        >
          <span className={`font-mono ${c.cls}`}>{c.cmd}</span>
          <span className="text-[11px] text-obsidian-muted">{c.desc}</span>
        </button>
      ))}
      {promptItems.length > 0 && (
        <>
          <div className="px-2 pt-2 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted border-t border-obsidian-border mt-1">
            Prompt Templates
          </div>
          {promptItems.map((c, idx) => {
            const globalIdx = sysItems.length + idx;
            return (
              <button
                key={c.cmd}
                type="button"
                onClick={() => onSelect(c.cmd)}
                className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center justify-between text-xs transition ${
                  globalIdx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
                }`}
              >
                <span className="font-mono text-obsidian-text">{c.cmd}</span>
                <span className="text-[11px] text-obsidian-muted truncate ml-2">{c.desc}</span>
              </button>
            );
          })}
        </>
      )}
      {skillItems.length > 0 && (
        <>
          <div className="px-2 pt-2 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted border-t border-obsidian-border mt-1">
            Skills
          </div>
          {skillItems.map((c, idx) => {
            const globalIdx = sysItems.length + promptItems.length + idx;
            return (
              <button
                key={c.cmd}
                type="button"
                title={c.desc}
                onClick={() => onSelect(c.cmd)}
                className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center justify-between text-xs transition ${
                  globalIdx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
                }`}
              >
                <span className="font-mono text-obsidian-text">{c.cmd}</span>
                <span className="text-[11px] text-obsidian-muted truncate ml-2">{c.desc}</span>
              </button>
            );
          })}
        </>
      )}
    </div>
  );
}

export function MentionPopover({
  files,
  sessions,
  activeSessionId,
  filter,
  linked,
  activeIndex,
  onSelect,
}: {
  files: SessionFileInfo[];
  sessions: SessionSummary[];
  activeSessionId: string | null;
  filter: string;
  linked: string[];
  activeIndex: number;
  onSelect: (m: MentionItem) => void;
}) {
  const items = getMentionItems(files, sessions, activeSessionId, filter, linked);
  const fileItems = items.filter((i) => i.kind !== 'memory' && i.kind !== 'linked');
  const linkedItems = items.filter((i) => i.kind === 'linked');
  const memItems = items.filter((i) => i.kind === 'memory');

  return (
    <div className="popover-panel animate-pop-in absolute bottom-full left-0 mb-2 w-72 max-h-[65vh] overflow-y-auto rounded-xl bg-obsidian-surface border border-white/[0.08] shadow-2xl p-1.5 z-50">
      <div className="px-2 py-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
        Session Files (files/)
      </div>
      {fileItems.length === 0 && (
        <div className="px-2.5 py-1.5 text-[11px] font-mono text-obsidian-muted/70">
          No matching files
        </div>
      )}
      {fileItems.map((item, idx) => (
        <button
          key={item.label}
          type="button"
          onClick={() => onSelect(item)}
          className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center justify-between text-xs transition ${
            idx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
          }`}
        >
          <span className="font-mono text-obsidian-text truncate">
            <span className="text-orchid-blue">@</span>
            {item.label}
          </span>
          <span className="font-mono text-[10px] text-obsidian-muted shrink-0 ml-2">
            {item.meta}
          </span>
        </button>
      ))}
      {linkedItems.length > 0 && (
        <>
          <div className="px-2 pt-2 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted border-t border-obsidian-border mt-1">
            Linked Folder (@/)
          </div>
          {linkedItems.map((item, idx) => {
            const globalIdx = fileItems.length + idx;
            const slash = item.label.lastIndexOf('/');
            return (
              <button
                key={item.label}
                type="button"
                onClick={() => onSelect(item)}
                title={`@${item.label}`}
                className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center gap-2 text-xs transition ${
                  globalIdx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
                }`}
              >
                <span className="font-mono text-obsidian-text shrink-0">
                  <span className="text-orchid-blue">@</span>
                  {item.label.slice(slash + 1)}
                </span>
                <span className="font-mono text-[10px] text-obsidian-muted truncate min-w-0" dir="rtl">
                  {item.label.slice(0, slash + 1)}
                </span>
              </button>
            );
          })}
        </>
      )}
      {memItems.length > 0 && (
        <>
          <div className="px-2 pt-2 pb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted border-t border-obsidian-border mt-1">
            Cross-Session Memory
          </div>
          {memItems.map((item, idx) => {
            const globalIdx = fileItems.length + linkedItems.length + idx;
            return (
              <button
                key={item.label}
                type="button"
                onClick={() => onSelect(item)}
                className={`w-full px-2.5 py-1.5 rounded-lg text-left flex items-center justify-between text-xs transition ${
                  globalIdx === activeIndex ? 'bg-obsidian-elevated' : 'hover:bg-obsidian-elevated'
                }`}
              >
                <span className="font-mono text-obsidian-text truncate">
                  <span className="text-orchid-blue">@</span>
                  {item.label}
                </span>
                <span className="font-mono text-[10px] text-obsidian-muted shrink-0 ml-2">
                  {item.meta}
                </span>
              </button>
            );
          })}
        </>
      )}
    </div>
  );
}

export function PermissionsPopover({
  permissions,
  planMode,
  onChange,
}: {
  permissions: Record<string, PermissionLevel>;
  planMode: boolean;
  onChange: (key: string, level: PermissionLevel) => void;
}) {
  const netOn = permissions.web_search !== 'off' || permissions.fetch_url !== 'off';

  return (
    <div className="popover-panel animate-pop-in absolute bottom-full right-0 mb-2 w-80 max-h-[70vh] overflow-y-auto rounded-xl bg-obsidian-surface border border-white/[0.08] shadow-2xl p-3 z-50">
      <div className="flex items-center justify-between pb-2 mb-2 border-b border-obsidian-border">
        <div>
          <div className="text-xs font-semibold text-obsidian-text">Tool Permissions</div>
          <div className="text-[10.5px] text-obsidian-muted">Independent 3-state session overrides</div>
        </div>
        <span
          className={`font-mono text-[10px] px-1.5 py-0.5 rounded border ${
            netOn
              ? 'bg-orchid-blue/20 text-orchid-blue border-orchid-blue/40'
              : 'bg-obsidian-elevated text-obsidian-muted border-obsidian-border'
          }`}
        >
          {netOn ? 'NET: ON' : 'NET: OFF'}
        </span>
      </div>

      {planMode && (
        <div className="px-2 py-1.5 rounded-lg bg-orchid-amber/10 border border-orchid-amber/30 font-mono text-[10.5px] text-orchid-amber mb-1.5">
          PLAN MODE: write / python / shell overlaid OFF
        </div>
      )}

      <div className="space-y-1.5">
        {PERM_GROUPS.map((g) => {
          const val = permissions[g.key] ?? 'off';
          const locked = planMode && PLAN_LOCKED.has(g.key);
          const btnCls = (mode: PermissionLevel) => {
            if (val !== mode) {
              return 'px-1.5 py-0.5 rounded font-mono text-[10px] text-obsidian-muted hover:text-obsidian-text transition';
            }
            if (mode === 'off') return 'px-1.5 py-0.5 rounded font-mono text-[10px] bg-orchid-crimson/20 text-orchid-crimson';
            if (mode === 'ask') return 'px-1.5 py-0.5 rounded font-mono text-[10px] bg-orchid-amber/20 text-orchid-amber';
            return 'px-1.5 py-0.5 rounded font-mono text-[10px] bg-orchid-emerald/20 text-orchid-emerald';
          };

          return (
            <div
              key={g.key}
              className="flex items-center justify-between gap-2 px-2 py-1 rounded-lg bg-obsidian-bg border border-obsidian-border/80"
            >
              <span className="font-mono text-[11px] text-obsidian-text truncate">{g.label}</span>
              {locked ? (
                <span className="px-2 py-0.5 rounded bg-orchid-amber/15 border border-orchid-amber/30 font-mono text-[10px] text-orchid-amber shrink-0">
                  PLAN→OFF
                </span>
              ) : (
                <div className="inline-flex items-center gap-0.5 p-0.5 rounded bg-obsidian-surface border border-obsidian-border shrink-0">
                  <button type="button" onClick={() => onChange(g.key, 'off')} className={btnCls('off')}>
                    OFF
                  </button>
                  <button type="button" onClick={() => onChange(g.key, 'ask')} className={btnCls('ask')}>
                    ASK
                  </button>
                  <button type="button" onClick={() => onChange(g.key, 'auto')} className={btnCls('auto')}>
                    AUTO
                  </button>
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function ModelPopover({
  models,
  familyEfforts = [],
  presets,
  activeModelId,
  activeCtx,
  runningModelId,
  runningCtx,
  effort,
  activePreset,
  samplers,
  customSamplers,
  onSelectDraftModel,
  onChangeDraftCtx,
  onChangeEffort,
  onSelectPreset,
  onChangeSamplers,
  onResetSamplers,
  onEditPreset,
  onApplyReload,
  onOpenModelsSettings,
  providers,
  providerPresets = [],
  offline,
}: {
  providers: ProviderInfo[];
  providerPresets?: ProviderPreset[];
  offline: boolean;
  models: ModelProfile[];
  familyEfforts?: FamilyEffort[];
  presets: PresetData[];
  activeModelId: string;
  activeCtx: number;
  runningModelId: string | null;
  runningCtx: number;
  effort: EffortLevel;
  activePreset: string;
  samplers: SamplersConfig;
  customSamplers: boolean;
  onSelectDraftModel: (id: string) => void;
  onChangeDraftCtx: (ctx: number) => void;
  onChangeEffort: (e: EffortLevel) => void;
  onSelectPreset: (name: string) => void;
  onChangeSamplers: (s: SamplersConfig) => void;
  onResetSamplers: () => void;
  onEditPreset: (name: string) => void;
  onApplyReload: () => void;
  onOpenModelsSettings: () => void;
}) {
  const [samplersOpen, setSamplersOpen] = useState(false);
  const [view, setView] = useState<'main' | 'list'>('main');
  const panelRef = useRef<HTMLDivElement>(null);
  const fit = useFitToWindow(panelRef);
  const selectedModel = models.find((m) => m.id === activeModelId);
  const effortLevels = effortLevelsForModel(selectedModel, familyEfforts);
  const activePresetObj = presets.find((p) => p.name === activePreset);
  const needsReload =
    Boolean(activeModelId) &&
    (activeModelId !== runningModelId || activeCtx !== runningCtx);

  return (
    <div
      ref={panelRef}
      style={fit}
      className="popover-panel animate-pop-in absolute right-0 w-80 sm:w-96 flex flex-col rounded-xl bg-obsidian-surface border border-white/[0.08] shadow-2xl p-3.5 z-50"
    >
      {view === 'list' ? (
        <ModelList
          models={models}
          providers={providers}
          providerPresets={providerPresets}
          offline={offline}
          activeModelId={activeModelId}
          loadedModelId={runningModelId}
          onPick={(id) => {
            onSelectDraftModel(id);
            setView('main');
          }}
          onBack={() => setView('main')}
          onManage={onOpenModelsSettings}
        />
      ) : (
      <div className="flex-1 min-h-0 overflow-y-auto space-y-3.5 pr-0.5">
      <div>
        <div className="flex items-center justify-between mb-1.5">
          <label className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">Model</label>
          <button type="button" onClick={onOpenModelsSettings} className="font-mono text-[10px] text-orchid-blue hover:underline">
            Manage
          </button>
        </div>
        {models.length === 0 ? (
          <button
            type="button"
            onClick={onOpenModelsSettings}
            className="w-full px-3 py-2.5 rounded-lg border border-dashed border-obsidian-border hover:border-orchid-blue text-xs text-obsidian-muted hover:text-obsidian-text text-center transition"
          >
            No models yet. Scan a GGUF folder or add a cloud provider.
          </button>
        ) : (
          <button
            type="button"
            onClick={() => setView('list')}
            title="Change model"
            className="w-full px-2.5 py-2 rounded-lg border border-obsidian-border bg-obsidian-bg hover:bg-obsidian-elevated text-left transition"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium text-obsidian-text truncate">{selectedModel?.label || 'Select a model'}</span>
              <span className="flex items-center gap-1 font-mono text-[10px] text-orchid-blue shrink-0">
                Change <ChevronRight className="w-3 h-3" />
              </span>
            </div>
            {selectedModel && <ModelBadges m={selectedModel} loaded={selectedModel.id === runningModelId} providers={providers} providerPresets={providerPresets} />}
          </button>
        )}
      </div>

      <div>
        <div className="flex items-center justify-between mb-1.5">
          <label className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
            Context
          </label>
          {selectedModel && isCloudModel(selectedModel) ? (
            <span className="text-[10px] text-obsidian-muted" title="The provider sets the real limit; Orchid uses this to size answers.">
              up to {selectedModel.default_ctx.toLocaleString('en-US')} · set by the provider
            </span>
          ) : (
            <span
              className="text-[10px] text-obsidian-muted"
              title="A larger context reserves more memory. On a GPU that is nearly full it spills into system RAM and every reply writes slower. Check Settings → Engine."
            >
              larger can write slower on a full GPU
            </span>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          <NumberInput
            aria-label="Context window"
            integer
            min={1024}
            step={1024}
            clampOnBlur
            value={activeCtx}
            onChange={onChangeDraftCtx}
            className="w-28 h-7 px-2 rounded-md bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
          />
          <div className="flex-1 flex items-center gap-1">
            {contextPresets(selectedModel).map((val) => (
              <button
                key={val}
                type="button"
                onClick={() => onChangeDraftCtx(val)}
                className={`flex-1 h-7 rounded-md border font-mono text-[10.5px] transition ${
                  activeCtx === val
                    ? 'bg-orchid-blue/15 border-orchid-blue/50 text-orchid-blue'
                    : 'bg-obsidian-bg hover:bg-obsidian-elevated border-obsidian-border text-obsidian-muted hover:text-obsidian-text'
                }`}
              >
                {fmtCtx(val)}
              </button>
            ))}
          </div>
        </div>
      </div>

      {effortLevels.length > 0 && (
        <div>
          <div className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted mb-1.5">
            Thinking Effort
          </div>
          <div className="flex flex-wrap gap-1 p-0.5 rounded-lg bg-obsidian-bg border border-obsidian-border">
            {effortLevels.map((lvl) => (
              <button
                key={lvl}
                type="button"
                title={lvl}
                onClick={() => onChangeEffort(lvl)}
                className={`flex-1 min-w-[3.2rem] px-1.5 py-1 rounded-md font-mono text-[11px] transition ${
                  effort.toLowerCase() === lvl.toLowerCase()
                    ? 'bg-obsidian-elevated text-obsidian-text'
                    : 'text-obsidian-muted hover:text-obsidian-text'
                }`}
              >
                {formatEffortLabel(lvl)}
              </button>
            ))}
          </div>
        </div>
      )}

      <div className="border-t border-obsidian-border pt-2.5 space-y-2.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 min-w-0">
            <span className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
              Preset &amp; Samplers
            </span>
            <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-obsidian-elevated text-obsidian-text border border-obsidian-border truncate">
              {activePresetObj?.label || activePreset}
            </span>
            {customSamplers && (
              <>
                <span className="font-mono text-[9.5px] px-1.5 py-0.5 rounded bg-orchid-amber/15 text-orchid-amber border border-orchid-amber/30">
                  Custom
                </span>
                <button
                  type="button"
                  onClick={onResetSamplers}
                  className="font-mono text-[10px] text-orchid-blue hover:underline"
                >
                  Reset
                </button>
              </>
            )}
          </div>
          <button
            type="button"
            onClick={() => setSamplersOpen((v) => !v)}
            className="flex items-center gap-1 font-mono text-[10px] text-obsidian-muted hover:text-obsidian-text transition"
          >
            <span>Values</span>
            <ChevronRight
              className={`w-3.5 h-3.5 transition-transform ${samplersOpen ? 'rotate-90' : ''}`}
            />
          </button>
        </div>

        <div className="flex items-center gap-1.5">
          <div className="relative flex-1">
            <select
              value={activePreset}
              onChange={(e) => onSelectPreset(e.target.value)}
              className="w-full h-7 pl-2 pr-6 rounded-md bg-obsidian-bg border border-obsidian-border text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue appearance-none cursor-pointer"
            >
              {presets.map((p) => (
                <option key={p.name} value={p.name}>
                  Preset: {p.label}
                </option>
              ))}
            </select>
            <ChevronDown className="w-3 h-3 text-obsidian-muted pointer-events-none absolute right-2 top-2" />
          </div>
          <button
            type="button"
            onClick={() => onEditPreset(activePreset)}
            title="Edit active preset .md"
            className="h-7 w-7 rounded-md bg-obsidian-bg border border-obsidian-border hover:bg-obsidian-elevated text-obsidian-muted hover:text-obsidian-text flex items-center justify-center transition shrink-0"
          >
            <FilePenLine className="w-3.5 h-3.5" />
          </button>
        </div>

        {samplersOpen && (
          <div className="grid grid-cols-2 gap-2">
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Temperature</span>
              <NumberInput
                step={0.05}
                min={0}
                clampOnBlur
                value={samplers.temperature}
                onChange={(n) => onChangeSamplers({ ...samplers, temperature: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Min-P</span>
              <NumberInput
                step={0.01}
                min={0}
                max={1}
                clampOnBlur
                value={samplers.min_p}
                onChange={(n) => onChangeSamplers({ ...samplers, min_p: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Top-P</span>
              <NumberInput
                step={0.05}
                min={0}
                max={1}
                clampOnBlur
                value={samplers.top_p}
                onChange={(n) => onChangeSamplers({ ...samplers, top_p: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Top-K</span>
              <NumberInput
                integer
                step={5}
                min={0}
                clampOnBlur
                value={samplers.top_k ?? 20}
                onChange={(n) => onChangeSamplers({ ...samplers, top_k: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Presence Pen.</span>
              <NumberInput
                step={0.1}
                value={samplers.presence_penalty ?? 0}
                onChange={(n) => onChangeSamplers({ ...samplers, presence_penalty: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Repeat Pen.</span>
              <NumberInput
                step={0.05}
                min={0}
                clampOnBlur
                value={samplers.repeat_penalty ?? 1.0}
                onChange={(n) => onChangeSamplers({ ...samplers, repeat_penalty: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
            <label className="block">
              <span className="font-mono text-[10px] text-obsidian-muted">Max Tokens</span>
              <NumberInput
                nullable
                integer
                step={256}
                min={1}
                clampOnBlur
                placeholder="Auto"
                value={samplers.max_tokens ?? null}
                onChange={(n) => onChangeSamplers({ ...samplers, max_tokens: n })}
                className="mt-0.5 w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue"
              />
            </label>
          </div>
        )}
      </div>

      {needsReload && (
        <div className="pt-2 border-t border-obsidian-border flex items-center justify-between gap-2">
          <span className="text-[11px] text-orchid-amber">Requires llama-server reload</span>
          <button
            type="button"
            onClick={onApplyReload}
            className="px-3 py-1.5 rounded-md bg-orchid-blue hover:bg-blue-500 text-xs font-medium text-white transition"
          >
            Apply &amp; Reload
          </button>
        </div>
      )}
      </div>
      )}
    </div>
  );
}

export function ContextPopover({
  session,
  draftCtx,
  onCompact,
}: {
  session: SessionDetail | null;
  /** Context limit of the model currently selected in the composer (updates before the session is saved). */
  draftCtx?: number;
  onCompact: () => void;
}) {
  const used = session?.used_tokens ?? 0;
  const limit = draftCtx || session?.ctx || 16384;
  const pct = Math.min(100, (used / Math.max(1, limit)) * 100);
  const lastTelemetry = [...(session?.messages || [])]
    .reverse()
    .find((m) => m.role === 'assistant' && m.telemetry)?.telemetry;

  return (
    <div className="popover-panel animate-pop-in absolute bottom-full right-0 mb-2 w-64 rounded-xl bg-obsidian-surface border border-white/[0.08] shadow-2xl p-3 z-50 space-y-2.5">
      <div className="flex items-center justify-between">
        <span className="text-xs font-semibold text-obsidian-text">Context Window</span>
        <span className="font-mono text-xs text-orchid-blue">{pct.toFixed(1)}%</span>
      </div>
      <div className="w-full h-1.5 rounded-full bg-obsidian-bg overflow-hidden">
        <div className="h-full bg-orchid-blue rounded-full transition-all" style={{ width: `${pct}%` }} />
      </div>
      <div className="space-y-1 font-mono text-[11px] text-obsidian-muted">
        <div className="flex justify-between">
          <span>Used tokens</span>
          <span className="text-obsidian-text">{used.toLocaleString()}</span>
        </div>
        <div className="flex justify-between">
          <span>Limit (-c)</span>
          <span className="text-obsidian-text">{limit.toLocaleString()}</span>
        </div>
        <div className="flex justify-between">
          <span>KV Cache hit</span>
          <span className="text-orchid-emerald">{lastTelemetry?.cache_hit_pct ?? 0}%</span>
        </div>
      </div>
      <button
        type="button"
        onClick={onCompact}
        className="w-full py-1.5 rounded-lg bg-obsidian-elevated hover:bg-obsidian-border border border-obsidian-border text-xs font-medium text-obsidian-text flex items-center justify-center gap-1.5 transition"
      >
        <Minimize2 className="w-3.5 h-3.5 text-orchid-blue" />
        <span>Compact History (/compact)</span>
      </button>
    </div>
  );
}
