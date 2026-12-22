// Settings → Hooks (07-ui §6, 05-agent §18): the user's hooks in running
// order, a form for one, and the amber box while hooks.json isn't what was
// saved here.
import { useEffect, useState } from 'react';
import { ArrowDown, ArrowUp, Plus } from 'lucide-react';
import { api, ApiError } from '../../api/client';
import type { AppConfig, HookEntry, HookMoment, HooksInfo } from '../../api/types';
import { confirmDialog } from '../../ui/dialog';
import { folderLabel, folderOptions } from '../chat/folderLabel';
import { btnCls, Field, inputCls, primaryBtnCls, SectionTitle, Toggle } from './parts';
import { TOOL_GROUPS } from './OtherSections';

const WHEN: Array<[HookMoment, string]> = [
  ['before_tool', 'Before a tool runs'],
  ['after_tool', 'After a tool ran'],
  ['turn_end', 'When an answer ends'],
  ['chat_start', 'When a chat starts'],
];
const ofTools = (on: HookMoment) => on === 'before_tool' || on === 'after_tool';
// Tasks have no permission of their own, so Permissions doesn't list them.
const groupName = (g: string) =>
  g === 'tasks' ? 'Task list' : g === 'mcp' ? 'All MCP servers' : g.startsWith('mcp:') ? `MCP server ${g.slice(4)}` : TOOL_GROUPS.find(([id]) => id === g)?.[1] || g;
const toolName = (t: string) => (t === '*' ? 'any tool' : groupName(t));

/** One line: when, for what, where. */
function summary(h: HookEntry): string {
  const when = WHEN.find(([id]) => id === h.on)?.[1] || String(h.on);
  const tools = ofTools(h.on) ? `: ${(h.tools || []).map(toolName).join(', ')}` : '';
  const files = h.paths?.length ? ` · ${h.paths.join(', ')}` : '';
  return `${when}${tools}${files} · ${folderLabel(h.folder)}`;
}

const ORDER = ['enabled', 'on', 'tools', 'paths', 'folder', 'block', 'command'];
const place = (k: string) => (ORDER.includes(k) ? ORDER.indexOf(k) : ORDER.length);

/** Everything that counts, as text, to compare two versions of a hook. */
function facts(h: HookEntry): Array<[string, string]> {
  return Object.entries(h)
    .sort(([a], [b]) => place(a) - place(b))
    .filter(([k, v]) => k !== 'state' && k !== 'id' && v !== null && v !== undefined)
    .map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v)]);
}

const inFull = (h: HookEntry) =>
  facts(h)
    .filter(([k]) => k !== 'name')
    .map(([k, v]) => `${k}: ${v}`);

interface Difference {
  name: string;
  what: 'added' | 'removed' | 'changed';
  lines: string[];
}

/** What the file has that the saved list doesn't, and the other way round. */
export function differences(saved: HookEntry[], file: HookEntry[]): Difference[] {
  const twin = (h: HookEntry, list: HookEntry[]) => list.find((x) => (h.id ? x.id === h.id : x.name === h.name));
  const out: Difference[] = [];
  for (const h of file) {
    const old = twin(h, saved);
    if (!old) {
      out.push({ name: String(h.name), what: 'added', lines: inFull(h) });
      continue;
    }
    const [was, now] = [new Map(facts(old)), new Map(facts(h))];
    const lines = [...new Set([...was.keys(), ...now.keys()])]
      .filter((k) => was.get(k) !== now.get(k))
      .map((k) => `${k}: ${was.get(k) ?? '(nothing)'} → ${now.get(k) ?? '(nothing)'}`);
    if (lines.length) out.push({ name: String(h.name), what: 'changed', lines });
  }
  for (const h of saved) if (!twin(h, file)) out.push({ name: h.name, what: 'removed', lines: inFull(h) });
  if (!out.length) {
    const order = (list: HookEntry[]) => list.map((h) => h.name).join(', ');
    out.push({ name: 'The list', what: 'changed', lines: [order(saved) === order(file) ? 'Only the ids are different.' : `Now in this order: ${order(file)}`] });
  }
  return out;
}

const blank = (folder: string): HookEntry => ({ name: '', on: 'before_tool', tools: [], paths: [], folder, block: '' });

export function HooksSection({ config, linkedFolder, onToast }: { config: AppConfig; linkedFolder: string; onToast: (m: string) => void }) {
  const [info, setInfo] = useState<HooksInfo | null>(null);
  // `id`: the hook being edited, found again when it is saved, since the list
  // can change meanwhile. `null`: a new one. `key`: one per opened form.
  const [editing, setEditing] = useState<{ key: number; id: string | null; draft: HookEntry } | null>(null);
  const [problem, setProblem] = useState<{ field: string; reason: string } | null>(null);
  const [busy, setBusy] = useState(false);

  const reload = () =>
    api
      .getHooks()
      .then(setInfo)
      .catch((e) => onToast(e instanceof Error ? e.message : String(e)));
  useEffect(() => {
    void reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  if (!info) return null;
  const save = async (now: HookEntry[], from?: HookEntry): Promise<boolean> => {
    if (busy) return false;
    setBusy(true);
    try {
      setInfo(await api.saveHooks(info.hooks, now));
      setProblem(null);
      return true;
    } catch (e) {
      const about = e instanceof ApiError ? e.details : undefined;
      if (from && about?.field !== undefined && String(about.id || '') === (from.id || '')) {
        setProblem({ field: String(about.field), reason: String(about.reason) });
      } else {
        onToast(e instanceof Error ? e.message : String(e));
      }
      if (e instanceof ApiError && e.code === 'list_changed') void reload();
      return false;
    } finally {
      setBusy(false);
    }
  };
  const replaceAt = (i: number, h: HookEntry) => info.hooks.map((x, j) => (j === i ? h : x));
  const move = (i: number, by: number) => {
    const next = [...info.hooks];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    void save(next);
  };
  const open = (id: string | null, draft: HookEntry) => {
    setProblem(null);
    setEditing((was) => ({ key: (was?.key ?? 0) + 1, id, draft }));
  };
  const saveForm = async (h: HookEntry) => {
    if (!editing) return;
    const at = editing.id === null ? info.hooks.length : info.hooks.findIndex((x) => x.id === editing.id);
    if (at < 0) {
      setEditing({ ...editing, id: null });
      setProblem({ field: '', reason: 'This hook was removed in the meantime. Save again to add it as a new one.' });
      return;
    }
    if (await save(editing.id === null ? [...info.hooks, h] : replaceAt(at, h), h)) setEditing(null);
  };
  const start = linkedFolder;
  const form = editing && (
    <HookForm
      key={`form-${editing.key}`}
      first={editing.draft}
      info={info}
      linkedFolder={linkedFolder}
      defaultTimeout={config.limits?.hook_timeout_s}
      problem={problem}
      busy={busy}
      onCancel={() => setEditing(null)}
      onSave={saveForm}
    />
  );

  return (
    <div data-testid="hooks">
      <SectionTitle
        title="Hooks"
        hint="Rules Orchid applies by itself at a fixed moment. A hook can close files to the tools, check a call before it runs, tidy up after it, or test the work when an answer ends. They run from top to bottom."
      />
      <SettleBox info={info} busy={busy} onSave={(now) => void save(now)} />

      {info.saved && (
        <div className="space-y-1.5">
          {info.hooks.length === 0 && !editing && <div className="px-2 text-[11px] text-obsidian-muted">None yet.</div>}
          {/* One array, so the form keeps what was typed when its place changes. */}
          {[
            ...info.hooks.map((h, i) => editing && h.id === editing.id ? form : (
              <div key={h.id || i} data-testid="hook-row" className="flex items-start gap-2.5 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
                <input
                  type="checkbox"
                  aria-label={`${h.name} is on`}
                  checked={h.enabled !== false}
                  disabled={busy}
                  onChange={(e) => void save(replaceAt(i, { ...h, enabled: e.target.checked }))}
                  className="mt-0.5 accent-orchid-blue"
                />
                <div className="flex-1 min-w-0">
                  <div className="text-xs text-obsidian-text">{h.name}</div>
                  <div className="text-[11px] text-obsidian-muted">{summary(h)}</div>
                  <code className="block truncate font-mono text-[11px] text-obsidian-muted" title={h.block ?? h.command ?? ''}>
                    {h.block ? `Blocks: ${h.block}` : h.command}
                  </code>
                </div>
                <div className="flex items-center gap-2 text-[11px] text-obsidian-muted shrink-0">
                  <button type="button" title="Earlier" aria-label={`Move ${h.name} up`} disabled={busy || i === 0} onClick={() => move(i, -1)} className="hover:text-obsidian-text disabled:opacity-30">
                    <ArrowUp className="w-3.5 h-3.5" />
                  </button>
                  <button type="button" title="Later" aria-label={`Move ${h.name} down`} disabled={busy || i === info.hooks.length - 1} onClick={() => move(i, 1)} className="hover:text-obsidian-text disabled:opacity-30">
                    <ArrowDown className="w-3.5 h-3.5" />
                  </button>
                  <button type="button" disabled={busy} onClick={() => open(h.id ?? null, h)} className="hover:text-obsidian-text">
                    Edit
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={async () => {
                      if (await confirmDialog({ title: `Remove "${h.name}"?`, body: 'It stops working now. You can also switch it off and keep it.', confirmLabel: 'Remove', danger: true })) {
                        await save(info.hooks.filter((_, j) => j !== i));
                      }
                    }}
                    className="hover:text-orchid-crimson"
                  >
                    Remove
                  </button>
                </div>
              </div>
            )),
            editing && !info.hooks.some((h) => h.id === editing.id) ? form : null,
          ]}
          {!editing && (
            <div className="flex items-center gap-2 pt-1">
              <button type="button" onClick={() => open(null, blank(start))} className={btnCls}>
                <Plus className="w-3.5 h-3.5" /> New hook
              </button>
              {info.examples.length > 0 && (
                <select
                  aria-label="Start from an example"
                  value=""
                  onChange={(e) => {
                    const ex = info.examples[Number(e.target.value)];
                    if (ex) open(null, { ...ex, folder: start });
                  }}
                  className={`${inputCls} !w-auto`}
                >
                  <option value="">Start from an example…</option>
                  {info.examples.map((ex, i) => (
                    <option key={ex.name} value={i}>{ex.name}</option>
                  ))}
                </select>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** hooks.json isn't what was saved on this PC: show it and let the user say
 * which one counts (05 §18, Trust). */
function SettleBox({ info, busy, onSave }: { info: HooksInfo; busy: boolean; onSave: (now: HookEntry[]) => void }) {
  const { file, saved, hooks, problems } = info;
  if (saved && !file && !problems.length) return null;
  const wanted = saved ? file?.hooks : file && !hooks.length ? undefined : hooks;
  const words = { added: 'New in the file', removed: 'Not in the file', changed: 'Changed in the file' };
  const shown: Difference[] = saved
    ? file?.hooks
      ? differences(hooks, file.hooks)
      : []
    : hooks.map((h) => ({ name: String(h.name), what: 'added', lines: inFull(h) }));
  return (
    <div data-testid="hooks-settle" className="mb-4 rounded-lg border border-orchid-amber/40 bg-orchid-amber/5 p-3 space-y-2 text-[11.5px] text-obsidian-text">
      <div>
        {file?.error
          ? `The hooks can't be read: ${file.error}. ${saved ? 'The hooks you saved stay in force.' : 'Until this is settled no tool runs.'}`
          : !saved
            ? "These hooks come from the file, and nobody has saved them on this PC. The ones that block already work. Commands don't run until you say so, and the calls they would check are blocked."
            : file
              ? 'The hooks file was changed outside Settings. The hooks you saved stay in force until you choose.'
              : "A hook can't be used as it is written, so the tools it names are stopped. Edit it here."}
      </div>
      {shown.map((d, i) => (
        <div key={i} className="rounded border border-obsidian-border bg-obsidian-bg p-2">
          <div>
            <span className="font-medium">{d.name}</span>
            {saved && <span className="text-obsidian-muted"> · {words[d.what]}</span>}
          </div>
          <pre className="mt-1 whitespace-pre-wrap break-words font-mono text-[11px] text-obsidian-muted">{d.lines.join('\n')}</pre>
        </div>
      ))}
      {problems.map((p, i) => (
        <div key={i} className="text-orchid-crimson" role="alert">
          {p.name ? `"${p.name}"` : 'A hook without a name'} can't be used: {p.reason}
        </div>
      ))}
      {(file || !saved) && (
        <div className="flex items-center gap-2 pt-1">
          <button
            type="button"
            disabled={busy || !wanted || problems.length > 0}
            title={problems.length ? 'Fix the hook in the file first' : undefined}
            onClick={() => wanted && onSave(wanted)}
            className={btnCls}
          >
            Use the file
          </button>
          <button type="button" disabled={busy} onClick={() => onSave(saved ? hooks : [])} className={btnCls}>
            {saved ? 'Put back the saved ones' : hooks.length ? 'Remove them' : 'Start without hooks'}
          </button>
        </div>
      )}
    </div>
  );
}

function HookForm({
  first,
  info,
  linkedFolder,
  defaultTimeout,
  problem,
  busy,
  onCancel,
  onSave,
}: {
  first: HookEntry;
  info: HooksInfo;
  linkedFolder: string;
  defaultTimeout?: number;
  problem: { field: string; reason: string } | null;
  busy: boolean;
  onCancel: () => void;
  onSave: (h: HookEntry) => Promise<void>;
}) {
  const [h, setH] = useState<HookEntry>(first);
  const [files, setFiles] = useState((first.paths || []).join('\n'));
  const [blocks, setBlocks] = useState(first.command === undefined || first.command === null);
  const set = (patch: Partial<HookEntry>) => setH((prev) => ({ ...prev, ...patch }));
  const err = (field: string) => (problem?.field === field ? problem.reason : null);
  const canBlock = h.on === 'before_tool';
  const isBlock = canBlock && blocks;
  const tools = h.tools || [];
  const flip = (t: string, on: boolean) => set({ tools: on ? [...tools, t] : tools.filter((x) => x !== t) });
  const groups = [...new Set(info.tools.map((t) => t.group))];
  const command = h.command || '';
  const submit = () => {
    const out: HookEntry = { ...h, name: h.name.trim() };
    const paths = files.split('\n').map((p) => p.trim()).filter(Boolean);
    delete out.state;
    delete out.tools;
    delete out.paths;
    delete out.block;
    delete out.command;
    if (ofTools(h.on)) out.tools = tools;
    if (paths.length && h.on !== 'chat_start') out.paths = paths;
    if (isBlock) {
      out.block = (h.block || '').trim();
      delete out.timeout_s;
      delete out.incognito;
    } else {
      out.command = command.trim();
      if (!h.timeout_s) delete out.timeout_s;
      if (!h.incognito) delete out.incognito;
    }
    void onSave(out);
  };
  const box = 'w-full px-2.5 py-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60';
  return (
    <form
      data-testid="hook-form"
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
      className="rounded-lg border border-obsidian-border bg-obsidian-bg/40 p-4 space-y-3.5"
    >
      <Field label="Name" error={err('name')}>
        <input autoFocus value={h.name} onChange={(e) => set({ name: e.target.value })} className={inputCls} />
      </Field>
      <Field label="When" error={err('on')}>
        <select value={h.on} onChange={(e) => set({ on: e.target.value as HookMoment })} className={inputCls}>
          {WHEN.map(([id, label]) => (
            <option key={id} value={id}>{label}</option>
          ))}
        </select>
      </Field>
      {ofTools(h.on) && (
        <fieldset className="space-y-1">
          <legend className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">Which tools</legend>
          <Check label="Any tool" checked={tools.includes('*')} onChange={(on) => set({ tools: on ? ['*'] : [] })} />
          {!tools.includes('*') &&
            groups.map((g) => {
              const inside = info.tools.filter((t) => t.group === g).map((t) => t.name);
              return (
                <div key={g} className="flex flex-wrap items-center gap-x-3 gap-y-0.5">
                  <Check label={groupName(g)} checked={tools.includes(g)} onChange={(on) => set({ tools: on ? [...tools.filter((t) => !inside.includes(t)), g] : tools.filter((t) => t !== g) })} />
                  {inside.length > 1 &&
                    !tools.includes(g) &&
                    inside.map((t) => <Check key={t} mono label={t} checked={tools.includes(t)} onChange={(on) => flip(t, on)} />)}
                </div>
              );
            })}
          {!tools.includes('*') && <ServerTools info={info} tools={tools} onChange={(t) => set({ tools: t })} />}
          {err('tools') && <div className="text-[11px] text-orchid-crimson">{err('tools')}</div>}
        </fieldset>
      )}
      {h.on !== 'chat_start' && (
        <Field
          label="Which files"
          error={err('paths')}
          hint={
            h.on === 'turn_end'
              ? 'One per line. Runs only if the answer changed one of these. Empty: always. For example *.rs or @/src/**'
              : 'One per line. Empty: any call. *.rs is a file name, @/secrets/** a place in the linked folder, files/** the chat’s own files. Commands and MCP servers’ tools name no file Orchid can see, so they never match.' + (canBlock ? ' Reading a file also counts when it is copied, moved, edited or given to a sub-agent.' : '')
          }
        >
          <textarea rows={2} spellCheck={false} value={files} onChange={(e) => setFiles(e.target.value)} placeholder={'*.rs\n@/secrets/**'} className={box} />
          {files.includes(',') && (
            <div className="text-[11px] text-orchid-amber" role="note">
              A line is one pattern, commas included. Put each pattern on its own line.
            </div>
          )}
        </Field>
      )}
      <Field label="Where" error={err('folder')}>
        <select value={h.folder} onChange={(e) => set({ folder: e.target.value })} className={inputCls}>
          {folderOptions([linkedFolder, h.folder, ...info.folders]).map(([v, label]) => (
            <option key={v || 'none'} value={v}>{label}</option>
          ))}
        </select>
      </Field>
      <Field label="Do">
        <select value={isBlock ? 'block' : 'command'} onChange={(e) => setBlocks(e.target.value === 'block')} className={inputCls}>
          {canBlock && <option value="block">Block it</option>}
          <option value="command">Run a command</option>
        </select>
      </Field>
      {isBlock ? (
        <Field label="Reason" error={err('block') || err('command')} hint="The model gets this instead of a result. Closing files to reading also keeps them out of searches and of what sub-agents get; their names still show in lists.">
          <input value={h.block || ''} onChange={(e) => set({ block: e.target.value })} className={inputCls} />
        </Field>
      ) : (
        <>
          <Field
            label="Command"
            error={err('command')}
            hint={
              h.on === 'before_tool'
                ? 'Ends with 0: the call goes on. Anything else blocks it, and what it printed is the reason. It gets the call as JSON on its input.'
                : h.on === 'turn_end'
                  ? 'Ends with anything but 0: what it printed goes to the model, which works on.'
                  : 'What it prints is added for the model.'
            }
          >
            <textarea rows={3} spellCheck={false} value={command} onChange={(e) => set({ command: e.target.value })} className={box} />
          </Field>
          {command.includes('2>') && (
            <div className="text-[11px] text-orchid-amber" role="note">
              Don't redirect errors with 2&gt;. Orchid reads them anyway, and PowerShell counts each redirected line as a failure, so a green test run would end as failed.
            </div>
          )}
          <Field label="Stop it after, seconds" error={err('timeout_s')}>
            <input
              type="number"
              value={h.timeout_s ?? ''}
              placeholder={defaultTimeout ? String(defaultTimeout) : undefined}
              onChange={(e) => set({ timeout_s: e.target.value ? Number(e.target.value) : undefined })}
              className={inputCls}
            />
          </Field>
          <Toggle
            checked={Boolean(h.incognito)}
            onChange={(incognito) => set({ incognito })}
            label="Also in incognito chats"
            hint="A command can keep what it gets anywhere, so it doesn't run there unless you say so."
          />
          <p className="text-[11px] text-obsidian-muted leading-relaxed">
            Commands run with your Windows account, without asking each time, and so does the code they start, including files the agent wrote. What they print is sent to the model. A program that fails before the last line doesn't count as a failure unless you check{' '}
            <code>$LASTEXITCODE</code>. On Windows a file whose name has &amp;, |, &lt;, &gt;, ^ or % is not given to a command: that counts as a failure, because a .cmd program could run part of the name.
          </p>
        </>
      )}
      {['', 'enabled', 'incognito'].includes(problem?.field ?? 'none') && <div className="text-[11px] text-orchid-crimson" role="alert">{problem?.reason}</div>}
      <div className="flex items-center gap-2">
        <button type="submit" disabled={busy} className={primaryBtnCls}>
          Save hook
        </button>
        <button type="button" onClick={onCancel} className={btnCls}>
          Cancel
        </button>
      </div>
    </form>
  );
}

function Check({ label, checked, onChange, mono }: { label: string; checked: boolean; onChange: (on: boolean) => void; mono?: boolean }) {
  return (
    <label className={`inline-flex items-center gap-1.5 cursor-pointer text-obsidian-text ${mono ? 'font-mono text-[11px]' : 'text-xs'}`}>
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} className="accent-orchid-blue" />
      {label}
    </label>
  );
}

/** The tools of MCP servers a hook is for: all, a server's, or some of them
 * (05 §19). */
function ServerTools({ info, tools, onChange }: { info: HooksInfo; tools: string[]; onChange: (tools: string[]) => void }) {
  const flip = (t: string, on: boolean, inside: string[] = []) => onChange(on ? [...tools.filter((x) => !inside.includes(x)), t] : tools.filter((x) => x !== t));
  const known = info.servers.flatMap((s) => [s.group, ...s.tools]);
  // Of a server that is gone: still there to take out.
  const others = tools.filter((t) => t !== 'mcp' && t.startsWith('mcp') && !known.includes(t));
  if (!info.servers.length && !others.length && !tools.includes('mcp')) return null;
  return (
    <div data-testid="hook-servers" className="space-y-0.5">
      <Check label={groupName('mcp')} checked={tools.includes('mcp')} onChange={(on) => flip('mcp', on, known)} />
      {!tools.includes('mcp') &&
        info.servers.map((s) => (
          <div key={s.group} className="pl-5">
            <Check label={s.label} checked={tools.includes(s.group)} onChange={(on) => flip(s.group, on, s.tools)} />
            {!tools.includes(s.group) && s.tools.length > 0 && (
              <details className="pl-5 text-[11px] text-obsidian-muted" open={s.tools.some((t) => tools.includes(t)) || undefined}>
                <summary className="cursor-pointer">Only some of its tools</summary>
                <div className="flex flex-wrap gap-x-3 gap-y-0.5 max-h-40 overflow-y-auto">
                  {s.tools.map((t) => (
                    <Check key={t} mono label={t} checked={tools.includes(t)} onChange={(on) => flip(t, on)} />
                  ))}
                </div>
              </details>
            )}
          </div>
        ))}
      {others.map((t) => (
        <Check key={t} mono label={t} checked onChange={(on) => flip(t, on)} />
      ))}
    </div>
  );
}
