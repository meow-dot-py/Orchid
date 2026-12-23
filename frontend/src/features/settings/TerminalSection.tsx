// Settings → Terminal (05-agent §21): which shell the user's terminals run.
import { useEffect, useState } from 'react';
import { api } from '../../api/client';
import type { AgentConfigInfo, AppConfig, ShellChoice, ShellInfo } from '../../api/types';
import { NumberRows } from './NumberRows';
import { btnCls, Field, inputCls, SectionTitle } from './parts';

const OTHER = 'other';
const ROWS = [
  { field: 'limits.terminal_max', label: 'Terminals open at once, in all chats' },
  { field: 'limits.terminal_scrollback_kb', label: 'Output kept of each, KB', hint: 'In memory only. Shown again when you come back to a chat.' },
];

/** One argument per line, so none has to be quoted. */
const toArgs = (text: string) => text.split(/\r?\n/).filter((a) => a !== '');

export function TerminalSection({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const saved: ShellChoice = config.terminal?.shell ?? 'auto';
  const program = typeof saved === 'string' ? null : saved;
  const [shells, setShells] = useState<ShellInfo[] | null>(null);
  const [info, setInfo] = useState<AgentConfigInfo | null>(null);
  const [other, setOther] = useState(program !== null);
  const [command, setCommand] = useState(program?.command ?? '');
  const [args, setArgs] = useState(program?.args.join('\n') ?? '');
  const [error, setError] = useState('');
  useEffect(() => {
    api.shells().then((r) => setShells(r.shells)).catch((e) => onToast(String(e)));
    api.getAgentConfig().then(setInfo).catch((e) => onToast(String(e)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const save = async (shell: ShellChoice) => {
    try {
      onConfigSaved(await api.saveConfig({ terminal: { shell } }));
      setError('');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const first = shells?.[0]?.name;
  return (
    <div className="space-y-5">
      <SectionTitle title="Terminal" hint="The panel under a chat (Ctrl+`). It is your own shell, with your rights, in the chat's folder. The model can't see it." />
      <div className="space-y-3 max-w-xl">
        <Field label="Shell" hint="For new terminals. The menu beside + in the panel opens another one just once.">
          <select
            aria-label="Shell"
            className={inputCls}
            value={other ? OTHER : typeof saved === 'string' ? saved : OTHER}
            onChange={(e) => {
              const v = e.target.value;
              setOther(v === OTHER);
              setError('');
              if (v !== OTHER) void save(v);
            }}
          >
            <option value="auto">Automatic{first ? ` (${first})` : ''}</option>
            {(shells ?? []).map((s) => (
              <option key={s.id} value={s.id}>
                {s.name}
              </option>
            ))}
            {shells && typeof saved === 'string' && saved !== 'auto' && !shells.some((s) => s.id === saved) && <option value={saved}>{saved} (not on this PC)</option>}
            <option value={OTHER}>Another program…</option>
          </select>
        </Field>
        {other && (
          <>
            <Field label="Program" hint="A name on the PATH, or a full path.">
              <input aria-label="Program" className={inputCls} value={command} onChange={(e) => setCommand(e.target.value)} />
            </Field>
            <Field label="Arguments, one per line">
              <textarea aria-label="Arguments" rows={3} className={`${inputCls} h-auto py-1.5`} value={args} onChange={(e) => setArgs(e.target.value)} />
            </Field>
            <button
              type="button"
              className={btnCls}
              disabled={!command.trim() || (program?.command === command.trim() && program.args.join('\n') === toArgs(args).join('\n'))}
              onClick={() => void save({ command: command.trim(), args: toArgs(args) })}
            >
              Use this program
            </button>
          </>
        )}
        {error && (
          <div role="alert" className="text-[11px] text-orchid-crimson">
            {error}
          </div>
        )}
      </div>
      <section aria-label="Limits" className="space-y-2">
        {info && <NumberRows rows={ROWS} info={info} config={config} onConfigSaved={onConfigSaved} />}
      </section>
    </div>
  );
}
