// Settings → MCP servers (07-ui §6, 05-agent §19): the list, adding one by
// form or from pasted JSON, and each server's own page.
import { useState } from 'react';
import { ArrowLeft, ClipboardPaste, Plus } from 'lucide-react';
import { api, ApiError } from '../../api/client';
import type { AppConfig, McpEntry, McpServer } from '../../api/types';
import { useMcp } from '../../state/mcp';
import { confirmDialog } from '../../ui/dialog';
import { folderLabel, folderOptions } from '../chat/folderLabel';
import { btnCls, Field, inputCls, primaryBtnCls, SectionTitle, Segments, Toggle } from './parts';
import { McpForm } from './McpForm';
import { McpTools } from './McpTools';
import { inFull, isProgram, pastedSecrets } from './mcpEntry';

const STATE: Record<McpServer['state'], [string, string]> = {
  off: ['Off', 'text-obsidian-muted'],
  waiting: ['Waiting for you', 'text-orchid-amber'],
  stopped: ['Not running', 'text-obsidian-muted'],
  starting: ['Starting…', 'text-orchid-amber'],
  running: ['Running', 'text-orchid-emerald'],
  failed: ['Failed', 'text-orchid-crimson'],
};

const hostOf = (e: McpEntry) => {
  try {
    return new URL(e.url || '').host;
  } catch {
    return e.url || '';
  }
};
const count = (s: McpServer) => {
  const n = (s.tools || []).filter((t) => t.state === 'ok').length;
  return n === 1 ? '1 tool' : `${n} tools`;
};
const text = (e: unknown) => (e instanceof Error ? e.message : String(e));

interface Accept {
  accept?: { name: string; hash: string }[];
  accept_instructions?: boolean;
  forget?: string[];
}
interface Pasted {
  entry: McpEntry;
  secrets: Record<string, string>;
  done?: boolean;
}
type View =
  | { at: 'list' }
  | { at: 'paste' }
  | { at: 'form'; key: number; first: McpEntry; secrets?: Record<string, string>; server: McpServer | null; pasted?: number }
  | { at: 'server'; id: string };
let formKey = 0;

export function McpSection({ config, linkedFolder, keiki, onToast }: { config: AppConfig; linkedFolder: string; keiki?: boolean; onToast: (m: string) => void }) {
  const { info, reload } = useMcp(null, onToast);
  const [view, setView] = useState<View>({ at: 'list' });
  // What is left of a pasted text with several servers.
  const [pasted, setPasted] = useState<Pasted[]>([]);
  const [busy, setBusy] = useState(false);
  if (!info) return null;

  const form = (first: McpEntry, server: McpServer | null, secrets?: Record<string, string>, index?: number) => setView({ at: 'form', key: formKey++, first, secrets, server, pasted: index });
  /** Save something other than what runs. */
  const change = async (s: McpServer, entry: McpEntry, more: Accept = {}) => {
    if (busy) return;
    setBusy(true);
    try {
      await api.saveMcp({ was: s.entry, entry, ...more });
      await reload();
    } catch (e) {
      const code = e instanceof ApiError ? e.code : '';
      // Nobody has seen its tools yet.
      if (code === 'not_tried') form({ ...entry, enabled: true }, s);
      else onToast(text(e));
      if (code === 'changed') await reload();
    } finally {
      setBusy(false);
    }
  };
  const remove = async (s: McpServer) => {
    const name = s.entry.name || 'this server';
    if (!(await confirmDialog({ title: `Remove "${name}"?`, body: 'It stops now, and its secrets are deleted. You can also switch it off and keep it.', confirmLabel: 'Remove', danger: true }))) return;
    try {
      await api.removeMcp(s.entry);
      setView({ at: 'list' });
    } catch (e) {
      onToast(text(e));
    }
    await reload();
  };

  if (view.at === 'form') {
    const from = view.server;
    return (
      <div data-testid="mcp">
        <SectionTitle title={from ? from.entry.name || 'MCP server' : 'New MCP server'} />
        <McpForm
          key={view.key}
          first={view.first}
          firstSecrets={view.secrets}
          server={from}
          info={info}
          linkedFolder={linkedFolder}
          keiki={keiki}
          onCancel={() => setView(from?.entry.id && from.state !== 'waiting' ? { at: 'server', id: from.entry.id } : { at: 'list' })}
          onSaved={(s) => {
            const rest = pasted.map((p, i) => (i === view.pasted ? { ...p, secrets: {}, done: true } : p));
            const more = rest.some((p) => !p.done);
            setPasted(more ? rest : []);
            void reload().then(() => setView(more ? { at: 'list' } : { at: 'server', id: String(s.entry.id) }));
          }}
        />
      </div>
    );
  }
  const open = view.at === 'server' ? info.servers.find((s) => s.entry.id === view.id) : undefined;
  if (open && open.state !== 'waiting') {
    return (
      <ServerPage
        key={open.entry.id}
        server={open}
        config={config}
        folders={[linkedFolder, ...info.folders]}
        busy={busy}
        onBack={() => setView({ at: 'list' })}
        onEdit={() => form(open.entry, open)}
        onChange={(entry, more) => void change(open, entry, more)}
        onRemove={() => void remove(open)}
        onToast={onToast}
      />
    );
  }

  return (
    <div data-testid="mcp">
      <SectionTitle
        title="MCP servers"
        hint="Programs and services that give the model more tools: GitHub, Blender, a database. They speak the Model Context Protocol. Their tools ask before they run, like Orchid's own, and each chat can turn a server off."
      />
      {info.error && (
        <div role="alert" className="mb-3 rounded-lg border border-orchid-crimson/40 bg-orchid-crimson/5 p-3 text-[11.5px] text-obsidian-text">
          The file with your servers can't be read, so none is used: {info.error}
        </div>
      )}
      <div className="space-y-1.5">
        {info.servers.length === 0 && !info.error && <div className="px-2 text-[11px] text-obsidian-muted">None yet.</div>}
        {info.servers.map((s, i) =>
          s.state === 'waiting' ? (
            <Waiting key={s.entry?.id || i} server={s} busy={busy} onOpen={() => form(s.entry, s)} onBack={() => void change(s, s.differs!)} onRemove={() => void remove(s)} />
          ) : (
            <div key={s.entry.id} data-testid="mcp-row" className="flex items-start gap-2.5 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
              <input
                type="checkbox"
                aria-label={`${s.entry.name} is on`}
                checked={s.entry.enabled !== false}
                disabled={busy}
                onChange={(e) => void change(s, { ...s.entry, enabled: e.target.checked })}
                className="mt-0.5 accent-orchid-blue"
              />
              <button type="button" onClick={() => setView({ at: 'server', id: String(s.entry.id) })} className="flex-1 min-w-0 text-left">
                <span className="flex items-center gap-2 text-xs text-obsidian-text">
                  {s.entry.name}
                  <span className={`text-[11px] ${STATE[s.state][1]}`}>{STATE[s.state][0]}</span>
                  {(s.tools || []).some((t) => t.state === 'new' || t.state === 'changed') ? (
                    <span className="text-[11px] text-orchid-amber">Its tools changed</span>
                  ) : (
                    s.new_instructions !== undefined && <span className="text-[11px] text-orchid-amber">Its instructions changed</span>
                  )}
                </span>
                <span className="block truncate text-[11px] text-obsidian-muted">
                  {s.on_this_pc ? 'On this PC' : <span className="text-violet-300">{hostOf(s.entry)}</span>} · {count(s)} · {folderLabel(s.entry.folder)}
                </span>
                {s.error && <span className="block text-[11px] text-orchid-crimson">{s.error}</span>}
              </button>
            </div>
          )
        )}
      </div>

      {pasted.some((p) => !p.done) && (
        <div className="mt-3 flex flex-wrap items-center gap-2 text-[11px] text-obsidian-muted">
          From what you pasted:
          {pasted.map((p, i) => (
            <button key={i} type="button" disabled={p.done} onClick={() => form(p.entry, null, p.secrets, i)} className={btnCls}>
              {p.entry.name} {p.done && '✓'}
            </button>
          ))}
          <button type="button" onClick={() => setPasted([])} className="hover:text-obsidian-text">Forget the rest</button>
        </div>
      )}

      {view.at === 'paste' ? (
        <Paste
          onCancel={() => setView({ at: 'list' })}
          onFound={(list) => {
            const ready = list.map((x) => ({ ...x, entry: { level: 'ask' as const, ...x.entry } }));
            if (ready.length === 1) form(ready[0].entry, null, ready[0].secrets);
            else {
              setPasted(ready);
              setView({ at: 'list' });
            }
          }}
        />
      ) : (
        !info.error && (
          <div className="flex items-center gap-2 pt-3">
            <button type="button" onClick={() => form({ name: '', type: 'stdio', command: '', folder: '*', level: 'ask' }, null)} className={btnCls}>
              <Plus className="w-3.5 h-3.5" /> Add
            </button>
            <button type="button" onClick={() => setView({ at: 'paste' })} className={btnCls}>
              <ClipboardPaste className="w-3.5 h-3.5" /> Paste the JSON
            </button>
          </div>
        )
      )}
    </div>
  );
}

/** An entry that isn't what was saved on this PC (05 §19, Trust). */
function Waiting({ server, busy, onOpen, onBack, onRemove }: { server: McpServer; busy: boolean; onOpen: () => void; onBack: () => void; onRemove: () => void }) {
  return (
    <div data-testid="mcp-waiting" className="rounded-lg border border-orchid-amber/40 bg-orchid-amber/5 p-3 space-y-2 text-[11.5px] text-obsidian-text">
      <div>
        <span className="font-medium">{String(server.entry?.name || 'A server without a name')}</span> <span className="text-orchid-amber">Waiting for you</span>
      </div>
      <div className="text-obsidian-muted">
        {server.problem
          ? `It can't be used as it is written: ${server.problem.reason}`
          : server.differs
            ? 'The file was changed outside Settings. It does not run until you look at it and save it.'
            : 'It is in the file, and nobody has saved it on this PC. It does not run until you do.'}
      </div>
      <pre className="whitespace-pre-wrap break-words rounded border border-obsidian-border bg-obsidian-bg p-2 font-mono text-[11px] text-obsidian-muted">{inFull(server.entry).join('\n')}</pre>
      <div className="flex items-center gap-2">
        <button type="button" disabled={busy} onClick={onOpen} className={primaryBtnCls}>Look at it</button>
        {server.differs && server.tried && (
          <button type="button" disabled={busy} onClick={onBack} className={btnCls}>Put back the saved one</button>
        )}
        <button type="button" disabled={busy} onClick={onRemove} className={btnCls}>Remove</button>
      </div>
    </div>
  );
}

/** The `mcpServers` JSON that servers publish. */
function Paste({ onCancel, onFound }: { onCancel: () => void; onFound: (list: Pasted[]) => void }) {
  const [json, setJson] = useState('');
  const [error, setError] = useState<string | null>(null);
  const read = async () => {
    try {
      const p = await api.parseMcp(json);
      onFound(p.entries.map((entry, i) => ({ entry, secrets: pastedSecrets(json, p.secrets_found, i) })));
    } catch (e) {
      setError(text(e));
    }
  };
  return (
    <div data-testid="mcp-paste" className="mt-3 rounded-lg border border-obsidian-border bg-obsidian-bg/40 p-4 space-y-3">
      <Field label="JSON from the server's page" error={error} hint={'The block that starts with "mcpServers". Nothing runs yet. Keys that Orchid recognizes are kept apart from the file; the next step shows which.'}>
        <textarea
          autoFocus
          rows={8}
          spellCheck={false}
          value={json}
          onChange={(e) => setJson(e.target.value)}
          className="w-full px-2.5 py-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
        />
      </Field>
      <div className="flex items-center gap-2">
        <button type="button" disabled={!json.trim()} onClick={() => void read()} className={primaryBtnCls}>Read it</button>
        <button type="button" onClick={onCancel} className={btnCls}>Cancel</button>
      </div>
    </div>
  );
}

type Flag = 'local_files' | 'stop_offline' | 'in_plan' | 'use_instructions' | 'never_full';

function ServerPage({
  server: s,
  config,
  folders,
  busy,
  onBack,
  onEdit,
  onChange,
  onRemove,
  onToast,
}: {
  server: McpServer;
  config: AppConfig;
  folders: string[];
  busy: boolean;
  onBack: () => void;
  onEdit: () => void;
  onChange: (entry: McpEntry, more?: Accept) => void;
  onRemove: () => void;
  onToast: (m: string) => void;
}) {
  const e = s.entry;
  const id = String(e.id);
  const program = isProgram(e);
  const saved = e.timeout_s ? String(e.timeout_s) : '';
  const [log, setLog] = useState<string[] | null>(null);
  const [limit, setLimit] = useState(saved);
  const set = (patch: Partial<McpEntry>) => onChange({ ...e, ...patch });
  const act = (what: Promise<unknown>) => void what.catch((x) => onToast(text(x)));
  const flag = (k: Flag, label: string, hint: string) => <Toggle checked={Boolean(e[k])} onChange={(on) => !busy && set({ [k]: on })} label={label} hint={hint} />;
  return (
    <div data-testid="mcp-server" className="space-y-5">
      <div className="flex items-center gap-2">
        <button type="button" onClick={onBack} aria-label="Back to the list" className="p-1 rounded-md text-obsidian-muted hover:text-obsidian-text">
          <ArrowLeft className="w-4 h-4" />
        </button>
        <h3 className="text-sm font-semibold text-obsidian-text">{e.name}</h3>
        <span data-testid="mcp-state" className={`flex-1 text-[11.5px] ${STATE[s.state][1]}`}>{STATE[s.state][0]}</span>
        {s.state === 'running' || s.state === 'starting' ? (
          <button type="button" onClick={() => act(api.stopMcp(id))} className={btnCls}>Stop</button>
        ) : (
          s.state !== 'off' && <button type="button" onClick={() => act(api.startMcp(id))} className={btnCls}>Start</button>
        )}
        <button type="button" disabled={busy} onClick={onEdit} className={btnCls}>Edit</button>
        <button type="button" disabled={busy} onClick={onRemove} className={btnCls}>Remove</button>
      </div>
      <div className="text-[11.5px] text-obsidian-muted">
        {s.on_this_pc ? 'On this PC: ' : <span className="text-violet-300">Goes to </span>}
        <code className="font-mono break-all">{program ? [e.command, ...(e.args || [])].join(' ') : e.url}</code>
        {s.error && <div className="mt-1 text-orchid-crimson">{s.error}</div>}
      </div>
      <McpTools
        server={s}
        busy={busy}
        onSave={set}
        onAccept={(tools, instructions) => onChange(e, { accept: tools.map(({ name, hash }) => ({ name, hash })), accept_instructions: instructions })}
        onForget={(tools) => onChange(e, { forget: tools.map((t) => t.name) })}
      />
      <section className="space-y-3.5">
        <div className="flex flex-wrap items-end gap-4">
          <div className="space-y-1">
            <div className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">In chats without their own setting</div>
            <Segments label="Level for new chats" disabled={busy} value={e.level || 'ask'} options={[['off', 'off'], ['ask', 'ask'], ['auto', 'auto']]} onChange={(level) => set({ level: level as McpEntry['level'] })} />
          </div>
          <Field label="Where it applies">
            <select value={e.folder} disabled={busy} onChange={(ev) => set({ folder: ev.target.value })} className={inputCls}>
              {folderOptions([e.folder, ...folders]).map(([v, label]) => (
                <option key={v || 'none'} value={v}>{label}</option>
              ))}
            </select>
          </Field>
          <Field label="Stop a call after, seconds">
            <input
              type="number"
              min={1}
              value={limit}
              placeholder={config.limits?.mcp_timeout_s ? String(config.limits.mcp_timeout_s) : undefined}
              onChange={(ev) => setLimit(ev.target.value)}
              onBlur={() => limit !== saved && set({ timeout_s: limit ? Number(limit) : undefined })}
              className={`${inputCls} !w-28`}
            />
          </Field>
        </div>
        {program &&
          flag(
            'local_files',
            'Works with files on this PC',
            'The model gets the full paths of the linked folder and of the chat’s files. What the server changes there shows in Changes and can be undone. A cloud model sees those paths, with your Windows user name in them.'
          )}
        {flag('in_plan', 'Also in Plan mode', 'Only for a server you know only reads. What it says about itself is not checked.')}
        {program && flag('stop_offline', 'Stop it when Offline', 'For a program that uses the internet. Orchid can’t tell by itself.')}
        {flag('use_instructions', 'Give the model this server’s instructions', s.instructions ? 'They take room in every message, and can try to steer the model.' : 'This server has none now.')}
        {s.instructions && (
          <details className="pl-6 text-[11px] text-obsidian-muted">
            <summary className="cursor-pointer">Read them</summary>
            <pre className="mt-1 whitespace-pre-wrap font-mono">{s.instructions}</pre>
          </details>
        )}
        {flag('never_full', 'Never send in full', 'For a server whose tools a provider refuses. The model then has to look each tool up, which costs a step.')}
      </section>
      <details
        onToggle={(ev) => {
          if (ev.currentTarget.open) act(api.mcpLog(id).then((r) => setLog(r.lines)));
        }}
      >
        <summary className="cursor-pointer text-xs font-semibold text-obsidian-text">Log</summary>
        <pre data-testid="mcp-log" className="mt-2 max-h-60 overflow-auto rounded-lg bg-obsidian-bg border border-obsidian-border p-3 font-mono text-[11px] text-obsidian-muted whitespace-pre-wrap">
          {log?.length ? log.join('\n') : 'Nothing yet. This is what the server prints as errors; the model never gets it.'}
        </pre>
      </details>
    </div>
  );
}
