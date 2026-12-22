// Settings → Agent (05-agent §14, decision 0029): every limit and guard of
// the turn loop. Shipped values and ranges come from GET /config/agent, so
// no number is written here; this file only names and explains the rows.
import { useEffect, useState } from 'react';
import { RotateCcw } from 'lucide-react';
import { api, type ConfigPatch } from '../../api/client';
import type { AgentConfigInfo, AgentGuards, AgentRange, AppConfig, ModelProfile } from '../../api/types';
import { inputCls, SectionTitle, Toggle } from './parts';

type GuardFlag = 'loop_guard' | 'repeat_call_block' | 'output_cleanup' | 'ask_on_installs' | 'ask_on_private_files' | 'fetch_github_raw' | 'strip_thinking_history';

interface NumberRow {
  field: string; // "limits.x" or "guards.x"
  label: string;
  hint?: string;
}

const GROUPS: Array<{ title: string; hint?: string; rows: NumberRow[]; reviewer?: boolean; flags?: Array<{ key: GuardFlag; label: string; on: string; off: string }> }> = [
  {
    title: 'Turn',
    rows: [
      { field: 'limits.max_tool_rounds', label: 'Tool rounds per turn', hint: 'At the limit the model writes a summary of where it stopped.' },
      { field: 'limits.open_tasks_nudges', label: 'Nudges while tasks are open', hint: 'When the model stops with tasks still open, Orchid asks it to keep going.' },
      { field: 'limits.next_step_nudges', label: 'Nudges after an announced step', hint: 'When the model says what it will do and stops, Orchid asks it to do it.' },
    ],
  },
  {
    title: 'Loop guard',
    hint: 'Stops a model that keeps repeating itself. Empty thresholds use each model’s own (Settings → Models).',
    flags: [
      { key: 'loop_guard', label: 'Stop repeating answers', on: 'A repeating answer is stopped and can be retried with stronger anti-repetition.', off: 'Off: a repeating model runs until its token budget or until you press Stop.' },
      { key: 'repeat_call_block', label: 'Block the same tool call made 3 times', on: 'The 4th identical call in a turn is not run, and the model is told why. After a file edit the count starts again.', off: 'Off: a model stuck on one call repeats it until the round limit.' },
    ],
    rows: [
      { field: 'guards.loop_span_chars', label: 'Repeated span, characters', hint: 'How long a repeated piece must be to count.' },
      { field: 'guards.loop_repeats', label: 'Repeats in a row', hint: 'How many back-to-back repeats count as a loop.' },
    ],
  },
  {
    title: 'Asking even on auto',
    flags: [
      {
        key: 'ask_on_installs',
        label: 'Ask before installs and downloads',
        on: 'A command or Python code that installs software or downloads from the network waits for your approval, even when commands run automatically.',
        off: 'Off: with commands on auto, installs and downloads run without asking (the card still flags them).',
      },
      {
        key: 'ask_on_private_files',
        label: 'Ask before a cloud model sees a private file',
        on: 'Files git ignores, and files named like a secret (.env, keys), wait for your approval before their text goes to a cloud model. It checks the files tools open and the file names in a command; a script that opens one on its own is not caught, and neither is a secret inside an ordinary file.',
        off: 'Off: a cloud model can read any file in the workspace that its tools may open, .env files too.',
      },
    ],
    rows: [],
  },
  {
    title: 'Output cleanup',
    flags: [
      {
        key: 'output_cleanup',
        label: 'Clean up model output',
        on: 'Cuts chat-template text and fake next turns from answers, and refuses or cleans tool calls with format markup in them.',
        off: 'Off: answers keep template text, and a call with markup in its arguments runs as written.',
      },
      {
        key: 'strip_thinking_history',
        label: 'Strip thinking from chat history',
        on: 'Never sends past reasoning or <think> blocks back to the model on later turns (signed Anthropic blocks stay intact).',
        off: 'Off: keeps inline think tags and fallback-promoted reasoning in history as written.',
      },
    ],
    rows: [],
  },
  {
    title: 'Providers',
    hint: 'Applies to remote and external providers, not the local llama.cpp engine.',
    rows: [
      { field: 'limits.provider_retries', label: 'Retries on transient errors', hint: 'Retries HTTP 408, 429, 502–504, 529 and connection errors before failing.' },
      { field: 'limits.provider_retry_max_wait_s', label: 'Max retry wait, seconds', hint: 'Longest backoff or Retry-After wait accepted before giving up.' },
      { field: 'limits.stream_idle_timeout_s', label: 'Stream idle timeout, seconds', hint: 'Stops waiting if a provider sends no data for this long. Some stay silent for minutes while writing a long file.' },
      { field: 'limits.stream_idle_timeout_on_pc_s', label: 'Same, for servers on this PC', hint: 'Ollama, LM Studio and the like can take minutes to load a model.' },
    ],
  },
  {
    title: 'Sub-agents',
    reviewer: true,
    rows: [
      { field: 'limits.subagent_max_rounds', label: 'Rounds per sub-agent', hint: 'The sub-agent timeout still applies with no limit.' },
      { field: 'limits.max_parallel_subagents', label: 'Sub-agents at once' },
      { field: 'limits.subagent_timeout_s', label: 'Sub-agent timeout, seconds' },
      {
        field: 'limits.delegate_changes_max_chars',
        label: 'Changes sent to a sub-agent, characters',
        hint: 'For reviews. Never more than half of its context; files that don’t fit are only named.',
      },
    ],
  },
  {
    title: 'Tools',
    flags: [
      {
        key: 'fetch_github_raw',
        label: 'Fetch GitHub files as raw text',
        on: 'Rewrites github.com /blob/ and /raw/ links to raw.githubusercontent.com so fetch_url skips page chrome.',
        off: 'Off: fetches GitHub URLs as normal HTML pages.',
      },
    ],
    rows: [
      { field: 'limits.run_python_timeout_s', label: 'Python timeout, seconds' },
      { field: 'limits.run_command_timeout_s', label: 'Command timeout, seconds' },
      { field: 'limits.web_timeout_s', label: 'Web timeout, seconds' },
      { field: 'limits.fetch_cache_ttl_s', label: 'Fetch page cache TTL, seconds', hint: 'Keeps fetched pages in memory so paginated reads do not re-fetch.' },
      { field: 'limits.calc_timeout_s', label: 'Calc timeout, seconds' },
      { field: 'limits.tool_output_max_chars', label: 'Tool output the model sees, characters', hint: 'Longer output is cut in the middle, with a note.' },
      { field: 'limits.read_file_max_lines', label: 'File lines per read' },
    ],
  },
  {
    title: 'Hooks',
    hint: 'Your own rules are in Settings → Hooks.',
    rows: [
      { field: 'limits.hook_timeout_s', label: 'Hook timeout, seconds', hint: 'For hooks without their own.' },
      { field: 'limits.hook_output_max_chars', label: 'Hook output the model sees, characters', hint: 'Longer output keeps its start and its end.' },
      { field: 'limits.hook_continues', label: 'Times a failing check sends the model back', hint: 'Per answer, for hooks that run when an answer ends. After that you get a notice.' },
    ],
  },
  {
    title: 'MCP servers',
    hint: 'The servers are in Settings → MCP servers.',
    rows: [
      { field: 'limits.mcp_context_percent', label: "Share of the context for the servers' tools, %", hint: 'Tools that don\'t fit are sent as a list or as names, and the model looks up the ones it needs. 0: always names.' },
      { field: 'limits.mcp_timeout_s', label: 'Stop a call after, seconds', hint: 'For servers without their own.' },
      { field: 'limits.mcp_start_timeout_s', label: 'Give up starting a server after, seconds', hint: 'The first start may download it.' },
      { field: 'limits.mcp_idle_stop_min', label: 'Stop an unused server after, minutes' },
      { field: 'limits.mcp_text_max_chars', label: "Longest description or instructions a server can send, characters", hint: 'The rest is cut.' },
    ],
  },
];

function read(cfg: AppConfig, field: string): number | null | undefined {
  const [group, key] = field.split('.');
  const obj = (group === 'limits' ? cfg.limits : cfg.guards) as Record<string, unknown> | undefined;
  const v = obj?.[key];
  return typeof v === 'number' ? v : v === null ? null : undefined;
}

function shipped(info: AgentConfigInfo, field: string): number | null {
  const [group, key] = field.split('.');
  const v = (group === 'limits' ? info.defaults.limits : info.defaults.guards) as unknown as Record<string, unknown>;
  return typeof v[key] === 'number' ? (v[key] as number) : null;
}

function rangeText(r: AgentRange): string {
  return `${r.min}–${r.max}${r.zero ? `, or 0 (${r.zero})` : ''}${r.nullable ? ', or empty' : ''}`;
}

/** Parse a typed value against its range: a number, null (empty), or an error. */
function check(text: string, r: AgentRange): { value: number | null } | { error: string } {
  const t = text.trim();
  if (t === '') return r.nullable ? { value: null } : { error: `Required: ${rangeText(r)}` };
  if (!/^\d+$/.test(t)) return { error: `A whole number: ${rangeText(r)}` };
  const n = Number(t);
  if ((n >= r.min && n <= r.max) || (n === 0 && r.zero)) return { value: n };
  return { error: `Out of range: ${rangeText(r)}` };
}

function patchFor(field: string, value: unknown): ConfigPatch {
  const [group, key] = field.split('.');
  return { [group]: { [key]: value } } as ConfigPatch;
}

/** The model a review goes to first (05 §14, the review-loop skill). */
function ReviewerRow({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const [models, setModels] = useState<ModelProfile[]>([]);
  useEffect(() => {
    api.getModels().then((r) => setModels(r.models)).catch((e) => onToast(String(e)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const saved = config.reviewer_model_id || '';
  const pick = async (id: string) => {
    try {
      onConfigSaved(await api.saveConfig({ reviewer_model_id: id }));
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <div className="grid grid-cols-[1fr_auto] items-start gap-3 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
      <div className="min-w-0">
        <span className="block text-xs text-obsidian-text">Preferred reviewer</span>
        <span className="block text-[11px] text-obsidian-muted">The model asked first when work is reviewed (/review-loop). Not used in a chat that runs on it.</span>
      </div>
      <select aria-label="Preferred reviewer" className={`${inputCls} w-56`} value={saved} onChange={(e) => void pick(e.target.value)}>
        <option value="">The model picks</option>
        {models.map((m) => (
          <option key={m.id} value={m.id}>
            {m.label || m.id}
            {m.provider && m.provider !== 'local' ? ` · ${m.provider}` : ''}
          </option>
        ))}
        {saved && models.length > 0 && !models.some((m) => m.id === saved) && <option value={saved}>{saved} (no longer in your models)</option>}
      </select>
    </div>
  );
}

export function AgentSection({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const [info, setInfo] = useState<AgentConfigInfo | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  // A switch flips at once; it goes back if saving fails.
  const [flipped, setFlipped] = useState<Partial<AgentGuards>>({});

  useEffect(() => {
    api.getAgentConfig().then(setInfo).catch((e) => onToast(String(e)));
    // Once per opening: the shipped values and ranges don't change.
  }, []);

  if (!info) return <div className="text-xs text-obsidian-muted">Loading…</div>;
  const ranges = new Map(info.ranges.map((r) => [r.field, r]));
  const guards: AgentGuards = { ...(config.guards ?? info.defaults.guards), ...flipped };

  const flip = async (key: GuardFlag, value: boolean) => {
    setFlipped((f) => ({ ...f, [key]: value }));
    try {
      onConfigSaved(await api.saveConfig(patchFor(`guards.${key}`, value)));
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    } finally {
      setFlipped(({ [key]: _, ...rest }) => rest);
    }
  };

  const save = async (field: string, value: unknown) => {
    try {
      onConfigSaved(await api.saveConfig(patchFor(field, value)));
      setErrors((e) => ({ ...e, [field]: '' }));
      setDraft((d) => {
        const { [field]: _, ...rest } = d;
        return rest;
      });
    } catch (e) {
      setErrors((x) => ({ ...x, [field]: e instanceof Error ? e.message : String(e) }));
    }
  };

  const commit = (field: string) => {
    const r = ranges.get(field);
    const text = draft[field];
    if (!r || text === undefined) return;
    const res = check(text, r);
    if ('error' in res) {
      setErrors((e) => ({ ...e, [field]: res.error }));
      return;
    }
    if (res.value === read(config, field)) {
      setDraft(({ [field]: _, ...rest }) => rest);
      setErrors((e) => ({ ...e, [field]: '' }));
      return;
    }
    void save(field, res.value);
  };

  const rounds = read(config, 'limits.max_tool_rounds');
  const unbounded = rounds === 0 && !guards.loop_guard;

  return (
    <div className="space-y-6">
      <SectionTitle
        title="Agent"
        hint="The limits and guards of each turn. They ship on with values that suit small local models; change them for stronger models or longer jobs."
      />
      {GROUPS.map((g) => (
        <section key={g.title} aria-label={g.title} className="space-y-2">
          <h4 className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">{g.title}</h4>
          {g.hint && <p className="text-[11px] text-obsidian-muted -mt-1">{g.hint}</p>}
          {g.flags?.map((f) => (
            <div key={f.key} className="rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
              <Toggle checked={guards[f.key]} onChange={(v) => void flip(f.key, v)} label={f.label} hint={guards[f.key] ? f.on : f.off} />
            </div>
          ))}
          {g.reviewer && <ReviewerRow config={config} onConfigSaved={onConfigSaved} onToast={onToast} />}
          {g.rows.map((row) => {
            const r = ranges.get(row.field);
            if (!r) return null;
            const current = read(config, row.field);
            const def = shipped(info, row.field);
            const text = draft[row.field] ?? (current === null || current === undefined ? '' : String(current));
            const err = errors[row.field];
            const isDefault = (current ?? null) === def;
            const zeroOn = current === 0 && r.zero;
            return (
              <div key={row.field} className="grid grid-cols-[1fr_auto] items-start gap-3 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
                <div className="min-w-0">
                  <span className="block text-xs text-obsidian-text">{row.label}</span>
                  {err ? (
                    <span role="alert" className="block text-[11px] text-orchid-crimson">{err}</span>
                  ) : (
                    <span className="block text-[11px] text-obsidian-muted">
                      {zeroOn ? `${r.zero![0].toUpperCase()}${r.zero!.slice(1)}. ` : ''}
                      {row.hint ? `${row.hint} ` : ''}
                      {rangeText(r)}; default {def ?? 'the model’s'}.
                    </span>
                  )}
                </div>
                <div className="flex items-center gap-1">
                  <input
                    aria-label={row.label}
                    inputMode="numeric"
                    className={`${inputCls} w-24 text-right ${err ? 'border-orchid-crimson/70' : ''}`}
                    value={text}
                    placeholder={def === null ? 'model' : String(def)}
                    onChange={(e) => setDraft((d) => ({ ...d, [row.field]: e.target.value }))}
                    onBlur={() => commit(row.field)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') commit(row.field);
                      if (e.key === 'Escape') {
                        setDraft(({ [row.field]: _, ...rest }) => rest);
                        setErrors((x) => ({ ...x, [row.field]: '' }));
                      }
                    }}
                  />
                  <button
                    type="button"
                    title="Reset to default"
                    aria-label={`Reset ${row.label} to default`}
                    disabled={isDefault && !draft[row.field]}
                    onClick={() => save(row.field, def)}
                    className="p-1.5 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated disabled:opacity-30 disabled:pointer-events-none"
                  >
                    <RotateCcw className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            );
          })}
        </section>
      ))}
      {unbounded && (
        <p role="note" className="rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-[11.5px] text-obsidian-text">
          No round limit and no loop guard: a turn runs until the model stops on its own or you press Stop.
        </p>
      )}
      <p className="text-[11px] text-obsidian-muted leading-relaxed">
        Not settings: tools can’t reach outside the chat’s files and the linked folder (approvals and read-only folders depend on it), API keys never go
        into settings files, and calc’s work stays bounded whatever its timeout.
      </p>
    </div>
  );
}
