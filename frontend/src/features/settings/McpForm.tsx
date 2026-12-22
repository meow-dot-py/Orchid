// Settings → MCP servers: the form for one server (07-ui §6, 05-agent §19).
// Connect shows what it offers; only then can it be saved.
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Lock, Plus, X } from 'lucide-react';
import { api, ApiError } from '../../api/client';
import type { McpEntry, McpInfo, McpServer, McpTry } from '../../api/types';
import { folderOptions } from '../chat/folderLabel';
import { btnCls, Field, inputCls, primaryBtnCls, Segments } from './parts';
import { differences, isKnown, isProgram, keyInTheText, keysInTheOpen, secretName, secretsIn } from './mcpEntry';
import { ToolDetails } from './McpTools';

type Pair = { key: number; name: string; value: string };
let nextKey = 0;
const pairs = (o?: Record<string, string>): Pair[] => Object.entries(o || {}).map(([name, value]) => ({ key: nextKey++, name, value: String(value) }));
const box = 'w-full px-2.5 py-2 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60';
const FIELDS = ['name', 'command', 'args', 'cwd', 'env', 'url', 'headers', 'folder', 'level', 'secrets'];

export function McpForm({
  first,
  firstSecrets = {},
  server,
  info,
  linkedFolder,
  keiki,
  onCancel,
  onSaved,
}: {
  first: McpEntry;
  /** Keys found in pasted text. */
  firstSecrets?: Record<string, string>;
  /** The saved server this changes. */
  server: McpServer | null;
  info: McpInfo;
  linkedFolder: string;
  keiki?: boolean;
  onCancel: () => void;
  onSaved: (s: McpServer) => void;
}) {
  const [e, setE] = useState<McpEntry>(first);
  const [args, setArgs] = useState((Array.isArray(first.args) ? first.args : []).join('\n'));
  const [env, setEnv] = useState(() => pairs(first.env));
  const [headers, setHeaders] = useState(() => pairs(first.headers));
  const [typed, setTyped] = useState<Record<string, string>>(firstSecrets);
  const [problem, setProblem] = useState<{ field: string; reason: string; log?: string[] } | null>(server?.problem ?? null);
  const [busy, setBusy] = useState<'connect' | 'save' | null>(null);
  const [tried, setTried] = useState<{ of: string; got: McpTry } | null>(null);
  const tryId = useRef<string | null>(null);
  const gone = useRef(false);

  // Leaving the form ends the server that was only tried.
  useEffect(() => {
    gone.current = false;
    return () => {
      gone.current = true;
      if (tryId.current) void api.endMcpTry(tryId.current).catch(() => {});
    };
  }, []);

  const set = (patch: Partial<McpEntry>) => setE((prev) => ({ ...prev, ...patch }));
  const err = (field: string) => (problem?.field === field ? problem.reason : null);
  const program = isProgram(e);
  const map = (l: Pair[]) => Object.fromEntries(l.filter((p) => p.name.trim()).map((p) => [p.name.trim(), p.value]));
  const built = (): McpEntry => {
    const out: McpEntry = { ...e, name: String(e.name || '').trim() };
    for (const k of program ? ['url', 'headers'] : ['command', 'args', 'cwd', 'env', 'local_files', 'stop_offline']) delete out[k];
    if (program) {
      const list = args.split('\n').filter((a) => a !== '');
      const vars = map(env);
      out.command = e.command?.trim() || '';
      if (list.length || out.args) out.args = list;
      if (Object.keys(vars).length || out.env) out.env = vars;
      if (!out.cwd?.trim()) delete out.cwd;
    } else {
      const list = map(headers);
      out.url = e.url?.trim() || '';
      if (Object.keys(list).length || out.headers) out.headers = list;
    }
    return out;
  };
  const entry = built();
  const names = secretsIn(entry);
  const isSet = (n: string) => Boolean(server?.secrets?.find((s) => s.name === n)?.set);
  const given = Object.fromEntries(names.filter((n) => typed[n]).map((n) => [n, typed[n]]));
  // What was connected to, so a later change asks for it again.
  const now = JSON.stringify([program ? [entry.type, entry.command, entry.args, entry.cwd, entry.env] : [entry.type, entry.url, entry.headers], given]);
  const fresh = tried?.of === now ? tried.got : null;
  const known = isKnown(server, entry) && !Object.keys(given).length;
  const missing = names.filter((n) => !typed[n] && !isSet(n));
  const short = names.filter((n) => typed[n] && typed[n].length < info.secret_min_chars);

  const said = (x: unknown) => {
    const d = x instanceof ApiError ? x.details : undefined;
    setProblem({
      field: d?.field === undefined ? '' : String(d.field),
      reason: d?.reason ? String(d.reason) : x instanceof Error ? x.message : String(x),
      log: Array.isArray(d?.log) ? (d.log as string[]) : undefined,
    });
  };
  const connect = async () => {
    setBusy('connect');
    setProblem(null);
    try {
      const got = await api.tryMcp(entry, given, server?.entry.id);
      // The form was closed meanwhile.
      if (gone.current) {
        void api.endMcpTry(got.try_id).catch(() => {});
        return;
      }
      tryId.current = got.try_id;
      setTried({ of: now, got });
    } catch (x) {
      tryId.current = null;
      setTried(null);
      said(x);
    } finally {
      setBusy(null);
    }
  };
  const save = async (enabled: boolean) => {
    setBusy('save');
    setProblem(null);
    try {
      const r = await api.saveMcp({ was: server?.entry ?? null, entry: { ...entry, enabled }, secrets: given, try_id: fresh?.try_id });
      if (fresh) tryId.current = null;
      onSaved(r.server);
    } catch (x) {
      said(x);
      setBusy(null);
    }
  };

  /** Keep a value in the Credential Manager instead of the file. */
  const lock = (list: Pair[], put: (l: Pair[]) => void, p: Pair) => {
    const scheme = /^(bearer|basic|token) +(?=\S)/i.exec(p.value)?.[0] ?? '';
    const name = secretName(p.name, names);
    setTyped((t) => ({ ...t, [name]: p.value.slice(scheme.length) }));
    put(list.map((x) => (x.key === p.key ? { ...x, value: `${scheme}\${secret:${name}}` } : x)));
  };
  const rows = (list: Pair[], put: (l: Pair[]) => void, what: string) => (
    <div className="space-y-1.5">
      {list.map((p) => {
        const edit = (patch: Partial<Pair>) => put(list.map((x) => (x.key === p.key ? { ...x, ...patch } : x)));
        const plain = Boolean(p.value) && !p.value.includes('${secret:');
        const looksSecret = plain && info.secret_names.some((s) => p.name.toLowerCase().includes(s));
        return (
          <div key={p.key} className="space-y-0.5">
            <div className="flex items-center gap-1.5">
              <input aria-label={`${what} name`} value={p.name} onChange={(ev) => edit({ name: ev.target.value })} className={`${inputCls} !w-44`} />
              <input aria-label={`${what} value`} value={p.value} onChange={(ev) => edit({ value: ev.target.value })} className={inputCls} />
              <button
                type="button"
                disabled={!plain}
                title="Keep this value apart from the file"
                aria-label={`Keep ${p.name || what} secret`}
                onClick={() => lock(list, put, p)}
                className={`p-1 disabled:opacity-30 ${looksSecret ? 'text-orchid-amber' : 'text-obsidian-muted hover:text-obsidian-text'}`}
              >
                <Lock className="w-3.5 h-3.5" />
              </button>
              <button type="button" title="Remove" aria-label={`Remove ${p.name || what}`} onClick={() => put(list.filter((x) => x.key !== p.key))} className="p-1 text-obsidian-muted hover:text-orchid-crimson">
                <X className="w-3.5 h-3.5" />
              </button>
            </div>
            {looksSecret && (
              <div className="text-[11px] text-orchid-amber" role="note">
                This looks like a key, and would be written in a file as it is. The lock keeps it apart.
              </div>
            )}
          </div>
        );
      })}
      <button type="button" aria-label={`Add ${what.toLowerCase()}`} onClick={() => put([...list, { key: nextKey++, name: '', value: '' }])} className="inline-flex items-center gap-1 text-[11px] text-obsidian-muted hover:text-obsidian-text">
        <Plus className="w-3 h-3" /> Add
      </button>
    </div>
  );
  const group = (label: string, field: string, body: ReactNode, hint?: string) => (
    <div className="space-y-1">
      <div className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">{label}</div>
      {body}
      {err(field) ? <div className="text-[11px] text-orchid-crimson">{err(field)}</div> : hint && <div className="text-[11px] text-obsidian-muted">{hint}</div>}
    </div>
  );
  const elsewhere = problem && !(FIELDS.includes(problem.field) || (problem.field === 'type' && !program));

  return (
    <form
      data-testid="mcp-form"
      onSubmit={(ev) => {
        ev.preventDefault();
        if (!busy) void (fresh || known ? save(e.enabled !== false) : connect());
      }}
      className="rounded-lg border border-obsidian-border bg-obsidian-bg/40 p-4 space-y-3.5"
    >
      {server?.state === 'waiting' && (
        <div data-testid="mcp-differs" className="rounded border border-orchid-amber/40 bg-orchid-amber/5 p-2 text-[11.5px] text-obsidian-text">
          {server.differs ? 'The file says something else than what you saved here:' : 'This server is in the file, and nobody has saved it on this PC. This is what it would run or contact.'}
          {server.differs && <pre className="mt-1 whitespace-pre-wrap break-words font-mono text-[11px] text-obsidian-muted">{differences(server.differs, server.entry).join('\n')}</pre>}
        </div>
      )}
      <Field label="Name" error={err('name')}>
        <input autoFocus value={e.name || ''} onChange={(ev) => set({ name: ev.target.value })} className={inputCls} />
      </Field>
      {group(
        'What it is',
        program ? 'type' : 'none',
        <Segments label="What it is" value={program ? 'stdio' : 'http'} options={[['stdio', 'A program on this PC'], ['http', 'An address']]} onChange={(type) => set({ type })} />
      )}
      {program ? (
        <>
          <Field label="Command" error={err('command')} hint="A program, for example npx, uvx, python or a full path.">
            <input value={e.command || ''} spellCheck={false} onChange={(ev) => set({ command: ev.target.value })} className={inputCls} />
          </Field>
          <Field label="Arguments" error={err('args')} hint="One per line, without quotes.">
            <textarea rows={Math.min(8, Math.max(2, args.split('\n').length))} spellCheck={false} value={args} onChange={(ev) => setArgs(ev.target.value)} className={box} />
          </Field>
          {args.includes('${secret:') && (
            <div className="text-[11px] text-orchid-amber" role="note">Other programs on this PC can see a key in an argument. If the server also takes it as a variable, use that.</div>
          )}
          {group('Variables', 'env', rows(env, setEnv, 'Variable'))}
          <Field label="Folder it runs in" error={err('cwd')} hint="Empty: your user folder.">
            <input value={e.cwd || ''} spellCheck={false} onChange={(ev) => set({ cwd: ev.target.value })} className={inputCls} />
          </Field>
        </>
      ) : (
        <>
          <Field label="Address" error={err('url') || err('type')}>
            <input
              value={e.url || ''}
              spellCheck={false}
              placeholder="https://example.com/mcp"
              onChange={(ev) => set({ url: ev.target.value, type: 'http' })}
              className={inputCls}
            />
          </Field>
          {group('Headers', 'headers', rows(headers, setHeaders, 'Header'))}
          {keysInTheOpen(entry) && (
            <div className="text-[11px] text-orchid-amber" role="note">This address starts with http://, so anyone on the way can read what is sent, keys included. Use https:// if the server has it.</div>
          )}
        </>
      )}
      {keyInTheText(entry, info.secret_names) && (
        <div className="text-[11px] text-orchid-amber" role="note">
          {program ? 'An argument' : 'The address'} holds what looks like a key, and would be written in a file as it is. Put {'${secret:NAME}'} in its place, and type the key under Secrets.
        </div>
      )}
      {names.length > 0 &&
        group(
          'Secrets',
          'secrets',
          <div data-testid="mcp-secrets" className="space-y-1.5">
            {names.map((n) => (
              <label key={n} className="flex items-center gap-2">
                <code className="w-44 shrink-0 truncate font-mono text-[11px] text-obsidian-text" title={`\${secret:${n}}`}>{n}</code>
                <input
                  type="password"
                  autoComplete="off"
                  aria-label={n}
                  value={typed[n] || ''}
                  placeholder={isSet(n) ? 'Saved. Type to replace it' : 'Type or paste it'}
                  onChange={(ev) => setTyped((t) => ({ ...t, [n]: ev.target.value }))}
                  className={inputCls}
                />
              </label>
            ))}
          </div>,
          `${keiki ? 'Kept in memory until Orchid closes' : 'Kept in the Windows Credential Manager'}, never in a file. If a server sends one back, Orchid shows [secret NAME] instead${short.length ? `, but not for ${short.join(', ')}: too short to tell from other text` : ''}.`
        )}
      <div className="flex flex-wrap gap-4">
        <Field label="Where it applies" error={err('folder')}>
          <select value={e.folder ?? '*'} onChange={(ev) => set({ folder: ev.target.value })} className={inputCls}>
            {folderOptions([linkedFolder, e.folder ?? '*', ...info.folders]).map(([v, label]) => (
              <option key={v || 'none'} value={v}>{label}</option>
            ))}
          </select>
        </Field>
        {group(
          'In chats without their own setting',
          'level',
          <Segments label="Level for new chats" value={e.level || 'ask'} options={[['off', 'off'], ['ask', 'ask'], ['auto', 'auto']]} onChange={(level) => set({ level: level as McpEntry['level'] })} />
        )}
      </div>
      <p className="text-[11px] text-obsidian-muted leading-relaxed">
        {program
          ? `A program runs with your Windows account and is not sandboxed. Orchid asks before the model uses it, not before what it does by itself. All chats share one copy of it, so what one chat does there another can see. Add only servers you trust.${keiki ? ' npx and uvx leave what they download on this PC.' : ''}`
          : 'Connecting already sends the headers and keys to this address. Add only servers you trust.'}
      </p>
      {elsewhere && <div className="text-[11.5px] text-orchid-crimson" role="alert">{problem.reason}</div>}
      {problem?.log && problem.log.length > 0 && (
        <details>
          <summary className="cursor-pointer text-[11px] text-obsidian-muted">What the server printed</summary>
          <pre className="mt-1 max-h-48 overflow-auto rounded bg-obsidian-bg border border-obsidian-border p-2 font-mono text-[11px] text-obsidian-muted whitespace-pre-wrap">{problem.log.join('\n')}</pre>
        </details>
      )}
      {fresh && <Offered got={fresh} />}
      <div className="flex items-center gap-2">
        {fresh || known ? (
          <button type="submit" disabled={busy !== null} className={primaryBtnCls}>
            {busy === 'save' ? 'Saving…' : 'Save'}
          </button>
        ) : (
          <button type="submit" disabled={busy !== null || missing.length > 0} title={missing.length ? `Still missing: ${missing.join(', ')}` : undefined} className={primaryBtnCls}>
            {busy === 'connect' ? 'Connecting…' : 'Connect'}
          </button>
        )}
        {!fresh && !known && busy === null && problem && (
          <button type="button" onClick={() => void save(false)} title="For a server that can't be reached now. It needs a connection before it can be switched on." className={btnCls}>
            Save switched off
          </button>
        )}
        <button type="button" onClick={onCancel} className={btnCls}>
          Cancel
        </button>
        {busy === 'connect' && program && <span className="text-[11px] text-obsidian-muted">The first time, it may have to download itself.</span>}
      </div>
    </form>
  );
}

/** What the server offers, before it is saved. */
function Offered({ got }: { got: McpTry }) {
  return (
    <div data-testid="mcp-offered" className="rounded border border-obsidian-border bg-obsidian-bg p-2.5 space-y-1.5">
      <div className="text-xs text-obsidian-text">
        Connected. {got.tools.length === 1 ? 'It offers one tool' : `It offers ${got.tools.length} tools`}. Look at {got.tools.length === 1 ? 'it' : 'them'}, then save.
      </div>
      <div className="max-h-64 overflow-y-auto space-y-0.5">
        {got.tools.map((t) => (
          <ToolDetails key={t.name} tool={{ ...t, reason: got.unusable.find((u) => u.name === t.name)?.reason }} />
        ))}
      </div>
      {got.instructions && (
        <details className="text-[11px] text-obsidian-muted">
          <summary className="cursor-pointer">Its instructions for the model (not given unless you say so)</summary>
          <pre className="mt-1 whitespace-pre-wrap font-mono">{got.instructions}</pre>
        </details>
      )}
    </div>
  );
}
