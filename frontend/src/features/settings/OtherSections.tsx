// Settings sections: Profile, Engine, Permissions, Shortcuts, About.
import { useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { api } from '../../api/client';
import type { AllowedCommand, AppConfig, EditionInfo, EngineStatus, PermissionLevel } from '../../api/types';
import { folderLabel, folderOptions } from '../chat/folderLabel';
import { EngineChoice } from './EngineChoice';
import { EngineDiagnosisCard } from '../chat/EngineDiagnosisCard';
import { LastRequests } from './LastRequests';
import { btnCls, primaryBtnCls, SectionTitle, Toggle } from './parts';

/** How the loaded model's layers were placed (04-inference §2.2). */
const PLACEMENT: Record<string, string> = { fit: 'fit by llama.cpp', layers: 'fixed GPU layers', cpu: 'CPU only' };

export function ProfileSection({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const [which, setWhich] = useState<'instructions' | 'about'>('instructions');
  const [text, setText] = useState({ instructions: '', about: '' });
  const [saved, setSaved] = useState({ instructions: '', about: '' });
  useEffect(() => {
    Promise.all([api.getInstructions(), api.getAboutMe()])
      .then(([i, a]) => {
        setText({ instructions: i.content, about: a.content });
        setSaved({ instructions: i.content, about: a.content });
      })
      .catch(() => {});
  }, []);
  const save = async () => {
    try {
      if (which === 'instructions') await api.saveInstructions(text.instructions);
      else await api.saveAboutMe(text.about);
      setSaved((s) => ({ ...s, [which]: text[which] }));
      onToast(which === 'instructions' ? 'Saved Instructions' : 'Saved About me');
    } catch (e) {
      onToast(String(e));
    }
  };
  return (
    <div className="flex flex-col h-full min-h-0 space-y-3">
      <SectionTitle
        title="Profile"
        hint="Instructions go first in every chat's prompt. About me is a short note about you, added to chats where it is turned on."
      />
      <div className="flex items-center gap-1">
        {(['instructions', 'about'] as const).map((k) => (
          <button key={k} type="button" onClick={() => setWhich(k)} className={`${btnCls} ${which === k ? 'border-orchid-blue text-orchid-blue' : ''}`}>
            {k === 'instructions' ? 'Instructions' : 'About me'}
            {text[k] !== saved[k] && <span className="w-1.5 h-1.5 rounded-full bg-orchid-amber" />}
          </button>
        ))}
      </div>
      {which === 'about' && (
        <Toggle
          checked={config.about_me_default}
          onChange={async (v) => onConfigSaved(await api.saveConfig({ about_me_default: v }))}
          label="Turn on About me in new chats"
        />
      )}
      <textarea
        value={text[which]}
        onChange={(e) => setText((t) => ({ ...t, [which]: e.target.value }))}
        className="flex-1 min-h-[220px] w-full p-3 rounded-lg bg-obsidian-bg border border-obsidian-border font-mono text-xs leading-relaxed text-obsidian-text focus:outline-none focus:border-orchid-blue resize-none"
      />
      <div className="flex justify-between items-center">
        <span className="text-[11px] text-obsidian-muted">Presets and commands are Markdown files in Profile\presets and Profile\commands.</span>
        <button type="button" onClick={save} disabled={text[which] === saved[which]} className={primaryBtnCls}>
          Save
        </button>
      </div>
    </div>
  );
}

interface Memory {
  loaded: boolean;
  dedicated_mb?: number;
  shared_mb?: number;
  spill?: boolean;
  unavailable?: boolean;
}

/** Settings → Engine (checklist G4): status, GPU memory with a spill hint, logs, last requests. */
export function EngineSection({
  engine,
  sessionId,
  config,
  onConfigSaved,
  onToast,
}: {
  engine: EngineStatus;
  sessionId: string | null;
  config: AppConfig;
  onConfigSaved: (c: AppConfig) => void;
  onToast: (m: string) => void;
}) {
  const [mem, setMem] = useState<Memory | null>(null);
  const [logs, setLogs] = useState<string[]>([]);
  useEffect(() => {
    let alive = true;
    const tick = () =>
      fetch('/api/engine/memory')
        .then((r) => r.json())
        .then((m) => alive && setMem(m))
        .catch(() => {});
    tick();
    const t = setInterval(tick, 3000);
    api.engineLogs().then((r) => setLogs(r.logs)).catch(() => {});
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, []);
  const gb = (mb?: number) => `${((mb || 0) / 1024).toFixed(1)} GB`;
  return (
    <div className="space-y-5">
      <section>
        <SectionTitle title="Engine" hint="The local llama-server. Cloud models don't use it." />
        <div className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 space-y-1.5 text-xs">
          <div className="text-obsidian-text">
            {engine.state === 'ready' || engine.state === 'loading' ? `${engine.model_label || engine.model_id} · ${Math.round(engine.ctx / 1024)}K context · ${engine.state}` : 'No model loaded'}
          </div>
          {engine.engine && (engine.state === 'ready' || engine.state === 'loading') && (
            <div className="font-mono text-[11px] text-obsidian-muted">
              on {engine.engine}
              {engine.device ? ` · ${engine.device}` : ''}
              {engine.placement ? ` · ${PLACEMENT[engine.placement] || engine.placement}` : ''}
            </div>
          )}
          {engine.state === 'error' && engine.model_id && (
            <EngineDiagnosisCard
              diagnosis={engine.diagnosis}
              error={engine.error}
              modelId={engine.model_id}
              retryLabel="Load again"
              onRetry={() => {
                // The model's own context: a fix may have lowered it.
                api.engineLoad(engine.model_id!, undefined, engine.vision).catch((e) => onToast(String(e instanceof Error ? e.message : e)));
              }}
              onOpenEngine={() => document.getElementById('engine-download-guide')?.setAttribute('open', '')}
              onToast={onToast}
              onFixed={() => void api.getConfig().then(onConfigSaved).catch(() => {})}
            />
          )}
          {engine.notice && <div className="text-[11.5px] text-orchid-amber">{engine.notice}</div>}
          {mem?.loaded && !mem.unavailable && (
            <>
              <div className="font-mono text-[11px] text-obsidian-muted">
                VRAM in use {gb(mem.dedicated_mb)} · shared (system RAM read by the GPU) {gb(mem.shared_mb)}
              </div>
              {mem.spill ? (
                <div className="text-[11.5px] text-orchid-amber">
                  The model doesn't fit in VRAM: the GPU reads part of it from system RAM, which slows every reply. Put more
                  experts on the CPU (Models → Experts on CPU), use a smaller context, or a smaller quant.
                </div>
              ) : (
                <div className="text-[11.5px] text-orchid-emerald">Fits in VRAM.</div>
              )}
            </>
          )}
          {mem?.unavailable && <div className="text-[11px] text-obsidian-muted">GPU memory counters are not available on this system.</div>}
        </div>
      </section>
      <EngineChoice config={config} onConfigSaved={onConfigSaved} onToast={onToast} />
      <section>
        <div className="flex items-center justify-between mb-2">
          <span className="text-xs font-semibold text-obsidian-text">Log</span>
          <button type="button" onClick={() => api.engineLogs().then((r) => setLogs(r.logs))} className={btnCls}>
            <RefreshCw className="w-3 h-3" /> Refresh
          </button>
        </div>
        <pre className="font-mono text-[11px] leading-relaxed p-3 rounded-lg bg-obsidian-bg border border-obsidian-border text-obsidian-muted h-48 overflow-y-auto whitespace-pre-wrap">
          {logs.length ? logs.join('\n') : 'No log yet. Load a model to see its output.'}
        </pre>
      </section>
      <section>
        <LastRequests sessionId={sessionId} />
      </section>
    </div>
  );
}

export const TOOL_GROUPS: Array<[string, string]> = [
  ['calc', 'Calculator'],
  ['files_read', 'Read workspace files'],
  ['files_write', 'Write workspace files'],
  ['run_python', 'Run Python'],
  ['shell', 'Run PowerShell commands'],
  ['web_search', 'Web search'],
  ['fetch_url', 'Fetch web pages'],
  ['recaps', 'Read other chats’ recaps'],
  ['agents', 'Sub-agents (delegate)'],
  ['skills', 'Load skills'],
  ['questions', 'Ask you questions (cards)'],
];

/** Settings → Permissions: defaults for new chats (05 §5). */
export function PermissionsSection({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const set = async (group: string, level: PermissionLevel) => {
    try {
      onConfigSaved(await api.saveConfig({ permission_defaults: { [group]: level } }));
    } catch (e) {
      onToast(String(e));
    }
  };
  return (
    <div>
      <SectionTitle
        title="Permissions"
        hint="Defaults for new chats; each chat can change its own. Python and PowerShell run with your Windows account's rights, not in a sandbox."
      />
      <div className="space-y-1.5">
        {TOOL_GROUPS.map(([g, label]) => (
          <div key={g} className="flex items-center justify-between gap-3 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
            <span className="text-xs text-obsidian-text">{label}</span>
            <div className="inline-flex p-0.5 rounded-lg bg-obsidian-bg border border-obsidian-border">
              {(['off', 'ask', 'auto'] as PermissionLevel[]).map((lvl) => (
                <button
                  key={lvl}
                  type="button"
                  onClick={() => set(g, lvl)}
                  className={`px-2.5 py-0.5 rounded-md font-mono text-[11px] ${
                    (config.permission_defaults[g] || 'off') === lvl ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted hover:text-obsidian-text'
                  }`}
                >
                  {lvl}
                </button>
              ))}
            </div>
          </div>
        ))}
      </div>
      <AlwaysAllowedList config={config} onConfigSaved={onConfigSaved} />
    </div>
  );
}

const same = (a: AllowedCommand, b: AllowedCommand) => a.command === b.command && a.folder === b.folder;

/** Settings → Permissions → Always-allowed commands (05 §5, decision 0046). */
function AlwaysAllowedList({ config, onConfigSaved }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void }) {
  const list = config.always_allowed_commands || [];
  const [info, setInfo] = useState<{ suggestions: string[]; folders: string[] }>({ suggestions: [], folders: [] });
  const [draft, setDraft] = useState('');
  const [folder, setFolder] = useState('*');
  const [error, setError] = useState('');
  // One save at a time: each builds on the list the last one returned.
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.alwaysAllowedInfo().then(setInfo).catch(() => {});
  }, []);
  // Changes apply to the saved list (an approval card may have added to it).
  const save = async (change: (saved: AllowedCommand[]) => AllowedCommand[]) => {
    if (busy) return false;
    setBusy(true);
    try {
      onConfigSaved(await api.updateConfigList('always_allowed_commands', change));
      setError('');
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const add = async (command: string, where = folder) => {
    const c = command.trim().split(/\s+/).join(' ');
    if (!c) return;
    if (await save((saved) => (saved.some((e) => e.command === c && e.folder === where) ? saved : [...saved, { command: c, folder: where }]))) setDraft('');
  };
  const options = folderOptions([...info.folders, ...list.map((e) => e.folder)]);
  const selectCls = 'px-1.5 py-1 rounded-md bg-obsidian-bg border border-obsidian-border text-[11px] text-obsidian-text max-w-[14rem]';
  return (
    <div className="mt-5" data-testid="always-allowed">
      <SectionTitle
        title="Always-allowed commands"
        hint="Commands that start with one of these run without asking while PowerShell is on ask. Anything chained, flagged, quoted, pointing outside the workspace, or with characters beyond plain text still asks."
      />
      <div className="space-y-1">
        {list.length === 0 && <div className="px-2 text-[11px] text-obsidian-muted">None yet.</div>}
        {list.map((e) => (
          <div key={`${e.command}|${e.folder}`} className="flex items-center gap-2 rounded-md px-2 py-1 hover:bg-obsidian-elevated/40">
            <code className="flex-1 min-w-0 truncate font-mono text-[11.5px] text-obsidian-text">{e.command}</code>
            <select
              aria-label={`Where ${e.command} applies`}
              value={e.folder}
              disabled={busy}
              onChange={(ev) => {
                // Read now: by the time the change runs, the select shows the old value again.
                const to = ev.target.value;
                // Moving onto a folder that already has this command leaves one entry.
                void save((saved) => saved.map((x) => (same(x, e) ? { ...x, folder: to } : x)).filter((x, i, all) => all.findIndex((y) => same(x, y)) === i));
              }}
              className={selectCls}
              title={folderLabel(e.folder)}
            >
              {options.map(([v, label]) => (
                <option key={v || 'none'} value={v}>{label}</option>
              ))}
            </select>
            <label className="shrink-0 flex items-center gap-1 text-[11px] text-obsidian-muted cursor-pointer" title="Off: it still asks when the model wants to leave it running">
              <input
                type="checkbox"
                aria-label={`${e.command} also in the background`}
                checked={Boolean(e.background)}
                disabled={busy}
                onChange={(ev) => {
                  const on = ev.target.checked;
                  void save((saved) => saved.map((x) => (same(x, e) ? { ...x, background: on } : x)));
                }}
                className="accent-orchid-blue"
              />
              Also in the background
            </label>
            <button type="button" disabled={busy} onClick={() => save((saved) => saved.filter((x) => !same(x, e)))} className="disabled:opacity-50 text-[11px] text-obsidian-muted hover:text-orchid-crimson">
              Remove
            </button>
          </div>
        ))}
      </div>
      <div className="mt-2 flex items-center gap-2">
        <input
          aria-label="Command start to add"
          placeholder="git status"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              void add(draft);
            }
          }}
          className="flex-1 min-w-0 px-2 py-1 rounded-md bg-obsidian-bg border border-obsidian-border font-mono text-[11.5px] text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
        />
        <select aria-label="Where the new command applies" value={folder} onChange={(e) => setFolder(e.target.value)} className={selectCls}>
          {options.map(([v, label]) => (
            <option key={v || 'none'} value={v}>{label}</option>
          ))}
        </select>
        <button type="button" disabled={busy} onClick={() => void add(draft)} className={btnCls}>
          Add
        </button>
      </div>
      {error && <div className="mt-1 px-2 text-[11px] text-orchid-crimson" role="alert">{error}</div>}
      {info.suggestions.some((s) => !list.some((e) => e.command === s)) && (
        <div className="mt-2 flex flex-wrap items-center gap-1.5 px-2">
          <span className="text-[11px] text-obsidian-muted">Suggestions:</span>
          {info.suggestions
            .filter((s) => !list.some((e) => e.command === s))
            .map((s) => (
              <button
                key={s}
                type="button"
                disabled={busy}
                onClick={() => void add(s)}
                className="px-1.5 py-0.5 rounded border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated/50"
              >
                + {s}
              </button>
            ))}
        </div>
      )}
      <p className="mt-2 px-2 text-[11px] text-obsidian-muted">
        Allowing a command allows all its options. Test and build commands run the project's own code, including files the agent wrote.
      </p>
    </div>
  );
}

export const SHORTCUTS: Array<[string, string]> = [
  ['Ctrl+N', 'New chat'],
  ['Ctrl+Shift+N', 'New incognito chat'],
  ['Ctrl+K', 'Command palette'],
  ['Ctrl+F', 'Search chats'],
  ['Ctrl+Shift+F', 'Find in this chat'],
  ['Ctrl+B', 'Toggle sidebar'],
  ['Ctrl+\\', 'Toggle right panel'],
  ['Ctrl+`', 'Open or close the terminal (the key left of 1)'],
  ['Ctrl+L', 'Focus the message box'],
  ['Enter', 'Send · queue while an answer runs'],
  ['Ctrl+Enter', 'Interrupt the answer and send now'],
  ['Esc', 'Stop the answer · close a panel'],
  ['↑', 'Recall your last message (empty box)'],
  ['Shift+Tab', 'Toggle Plan mode'],
  ['Shift+Enter', 'New line'],
  ['Ctrl+= / Ctrl+- / Ctrl+0', 'Zoom in / out / reset'],
  ['Ctrl+/', 'This shortcut list'],
];

export function ShortcutsSection() {
  return (
    <div>
      <SectionTitle title="Shortcuts" />
      <div className="space-y-1">
        {SHORTCUTS.map(([k, what]) => (
          <div key={k} className="flex items-center justify-between gap-4 px-2 py-1.5 rounded-md hover:bg-obsidian-elevated/40">
            <span className="text-xs text-obsidian-text">{what}</span>
            <kbd className="font-mono text-[11px] px-1.5 py-0.5 rounded border border-obsidian-border bg-obsidian-bg text-obsidian-muted">{k}</kbd>
          </div>
        ))}
      </div>
    </div>
  );
}

export function AboutSection({ edition, apiVersion }: { edition?: EditionInfo; apiVersion?: number }) {
  return (
    <div className="space-y-3 text-xs">
      <SectionTitle title="About Orchid" hint="A local-first AI studio: one local model at a time through llama.cpp, cloud models when you want them, and tools under your control." />
      <div className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-3 font-mono text-[11px] text-obsidian-muted space-y-1">
        <div>Edition: {edition?.mode === 'keiki' ? 'Keiki (portable)' : 'Main'}</div>
        <div>Orchid {__APP_VERSION__}</div>
        <div>API version: {apiVersion ?? '?'}</div>
        <div>Home: {edition?.home}</div>
        <div>Runtime: {edition?.runtime}</div>
      </div>
    </div>
  );
}
