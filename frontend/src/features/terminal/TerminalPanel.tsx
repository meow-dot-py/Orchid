// The panel under the chat (05-agent §20.7, §21): the chat's terminals and
// the commands the model left running, as tabs. Loaded when it is opened.
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import { ChevronDown, Plus, SquareTerminal, X } from 'lucide-react';
import { api } from '../../api/client';
import type { ShellChoice, ShellInfo, TerminalInfo } from '../../api/types';
import { addToMessage, refreshRunning, runs, useRunning } from '../../state/running';
import { ContextMenu } from '../../ui/ContextMenu';
import { ProcessView } from './ProcessView';
import { stateDot } from './processText';

const TerminalView = lazy(() => import('./TerminalView'));

const HEIGHT_KEY = 'orchid.terminal.height';
const HEIGHT = { initial: 280, min: 120, ofWindow: 0.75 };
/** How long a tab waits for the second click that closes it. */
const SURE_MS = 4000;

/** The tab each chat was left on, and the ended commands put away. */
const lastTab = new Map<string, string>();
const putAway = new Set<string>();

/** In the page's own pixels, which Orchid's zoom makes bigger. */
function useHeight(zoom: number) {
  const [height, set] = useState(() => Number(localStorage.getItem(HEIGHT_KEY)) || HEIGHT.initial);
  const fit = (h: number) => Math.max(HEIGHT.min, Math.min((window.innerHeight / zoom) * HEIGHT.ofWindow, h));
  const change = (h: number) => {
    const fits = Math.round(fit(h));
    set(fits);
    localStorage.setItem(HEIGHT_KEY, String(fits));
  };
  return { height: fit(height), change, reset: () => change(HEIGHT.initial) };
}

/** A code block that nothing in the text can end. */
function codeBlock(text: string, max: number): string {
  const whole = text.replace(/[ \t]+$/gm, '').replace(/^\n+|\s+$/g, '');
  const cut = whole.length - max;
  const kept = cut > 0 ? `[… ${cut.toLocaleString('en-US')} characters before this were left out]\n${whole.slice(cut)}` : whole;
  const longest = Math.max(2, ...[...kept.matchAll(/`+/g)].map((m) => m[0].length));
  const fence = '`'.repeat(longest + 1);
  return `${fence}\n${kept}\n${fence}\n`;
}

interface Props {
  sessionId: string;
  /** Who would get what is sent to the chat, if that isn't this PC. */
  goesTo: string | null;
  zoom: number;
  limits: { terminalKb: number; processKb: number; messageChars: number };
  /** Set each time the user asks for the panel: on a tab, or on a terminal. */
  ask: { tab?: string } | null;
  onClose: () => void;
  onOpenSettings: () => void;
  onToast: (m: string) => void;
}

export default function TerminalPanel({ sessionId, goesTo, zoom, limits, ask, onClose, onOpenSettings, onToast }: Props) {
  const { processes, terminals } = useRunning(sessionId);
  const { height, change, reset } = useHeight(zoom);
  const [tab, setTabNow] = useState<string | null>(lastTab.get(sessionId) ?? null);
  const [titles, setTitles] = useState<Record<string, string>>({});
  const [sure, setSure] = useState<string | null>(null);
  const [shells, setShells] = useState<ShellInfo[] | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const [opening, setOpening] = useState(false);
  /** Goes up each time the user asks for a terminal: it takes the keys. */
  const [picked, setPicked] = useState(0);
  const taken = useRef(0);
  const [, redraw] = useState(0);
  // Terminals shown once stay connected while the panel is on this chat.
  const [seen, setSeen] = useState<Set<string>>(new Set());
  const box = useRef<HTMLElement>(null);

  const setTab = useCallback(
    (t: string | null) => {
      if (t) lastTab.set(sessionId, t);
      setTabNow(t);
    },
    [sessionId]
  );

  const shownProcesses = processes.filter((p) => runs(p) || !putAway.has(`${sessionId}/${p.id}`));
  const tabs = [...terminals.map((t) => `t:${t.id}`), ...shownProcesses.map((p) => `p:${p.id}`)];
  const active = tab && tabs.includes(tab) ? tab : (tabs[0] ?? null);

  const start = async (shell?: ShellChoice) => {
    if (opening) return;
    setOpening(true);
    try {
      // The view measures itself and says the real size at once.
      const { terminal } = await api.openTerminal(sessionId, { shell, cols: 100, rows: 24 });
      await refreshRunning(sessionId);
      setTab(`t:${terminal.id}`);
      setPicked((n) => n + 1);
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    } finally {
      setOpening(false);
    }
  };

  // Asked for by the user: on that tab, or on a terminal, a new one if there
  // is none. A panel left open doesn't start shells in every chat.
  const handled = useRef<Props['ask']>(null);
  useEffect(() => {
    if (!ask || handled.current === ask) return;
    handled.current = ask;
    if (ask.tab) {
      putAway.delete(`${sessionId}/${ask.tab.slice(2)}`);
      setTab(ask.tab);
      return;
    }
    void refreshRunning(sessionId).then((r) => {
      if (r.terminals.length === 0) return void start();
      if (!lastTab.get(sessionId)?.startsWith('t:')) setTab(`t:${r.terminals[0].id}`);
      setPicked((n) => n + 1);
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ask]);

  useEffect(() => {
    if (active?.startsWith('t:')) setSeen((s) => (s.has(active) ? s : new Set(s).add(active)));
  }, [active]);
  useEffect(() => {
    if (!sure) return;
    const t = setTimeout(() => setSure(null), SURE_MS);
    return () => clearTimeout(t);
  }, [sure]);

  const close = async (t: TerminalInfo) => {
    if (sure !== t.id) {
      // As it is now: a program may have started since the list was read.
      const fresh = (await refreshRunning(sessionId)).terminals.find((x) => x.id === t.id);
      if (fresh?.busy) {
        setSure(t.id);
        return;
      }
    }
    setSure(null);
    await api.closeTerminal(t.id).catch(() => {});
    await refreshRunning(sessionId);
    setPicked((n) => n + 1);
  };

  const menuItems = (shells ?? []).map((s) => ({ label: s.name, onSelect: () => void start(s.id) }));
  const count = (t: TerminalInfo) => {
    const same = terminals.filter((x) => x.title === t.title);
    return same.length > 1 ? ` ${same.indexOf(t) + 1}` : '';
  };
  const current = terminals.find((t) => `t:${t.id}` === active);
  const tabCls = (on: boolean) =>
    `group/tab shrink-0 flex items-center gap-1.5 h-7 pl-2.5 pr-1.5 rounded-md text-[11.5px] cursor-pointer select-none ${on ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted hover:text-obsidian-text'}`;
  const xCls = 'p-0.5 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-border';

  return (
    <section ref={box} aria-label="Terminal panel" style={{ height }} className="relative shrink-0 flex flex-col border-t border-obsidian-border bg-obsidian-bg">
      <div
        role="separator"
        aria-orientation="horizontal"
        aria-label="Resize the terminal panel"
        title="Resize the terminal panel (drag; double-click resets)"
        onDoubleClick={reset}
        onPointerDown={(e) => {
          e.preventDefault();
          const handle = e.currentTarget;
          const [y, h] = [e.clientY, height];
          handle.setPointerCapture(e.pointerId);
          const move = (ev: PointerEvent) => change(h + (y - ev.clientY) / zoom);
          const up = () => {
            handle.removeEventListener('pointermove', move);
            handle.removeEventListener('pointerup', up);
            handle.removeEventListener('pointercancel', up);
          };
          handle.addEventListener('pointermove', move);
          handle.addEventListener('pointerup', up);
          handle.addEventListener('pointercancel', up);
        }}
        className="absolute inset-x-0 -top-1 h-2 z-20 cursor-row-resize group"
      >
        <div className="w-full h-px mt-1 bg-transparent group-hover:bg-orchid-blue/60 transition-colors" />
      </div>
      <div className="shrink-0 flex items-center gap-1 px-2 py-1 border-b border-obsidian-border">
        <div role="tablist" aria-label="Terminals and background commands" className="min-w-0 flex items-center gap-1 overflow-x-auto">
          {terminals.map((t) => (
            <div
              key={t.id}
              role="tab"
              tabIndex={0}
              aria-selected={active === `t:${t.id}`}
              title={[titles[t.id], t.state === 'ended' ? 'Ended' : ''].filter(Boolean).join('\n') || t.title}
              onClick={() => {
                setTab(`t:${t.id}`);
                setPicked((n) => n + 1);
              }}
              onKeyDown={(e) => e.key === 'Enter' && e.currentTarget === e.target && e.currentTarget.click()}
              className={tabCls(active === `t:${t.id}`)}
            >
              <SquareTerminal className="w-3.5 h-3.5 shrink-0" />
              <span className={t.state === 'ended' ? 'line-through opacity-70' : ''}>
                {t.title}
                {count(t)}
              </span>
              <button
                type="button"
                aria-label={sure === t.id ? `Close ${t.title}: a program still runs in it` : `Close ${t.title}`}
                title={sure === t.id ? 'A program still runs in it. Click again to end it.' : 'Close'}
                onClick={(e) => {
                  e.stopPropagation();
                  void close(t);
                }}
                className={sure === t.id ? 'px-1.5 rounded bg-orchid-crimson/20 text-orchid-crimson text-[10.5px]' : xCls}
              >
                {sure === t.id ? 'End it?' : <X className="w-3 h-3" />}
              </button>
            </div>
          ))}
          {shownProcesses.map((p) => (
            <div
              key={p.id}
              role="tab"
              tabIndex={0}
              aria-selected={active === `p:${p.id}`}
              title={p.command}
              onClick={() => setTab(`p:${p.id}`)}
              onKeyDown={(e) => e.key === 'Enter' && e.currentTarget === e.target && e.currentTarget.click()}
              className={tabCls(active === `p:${p.id}`)}
            >
              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${stateDot(p)}`} />
              <span className="max-w-48 truncate">
                {p.id} · {p.command}
              </span>
              {runs(p) ? (
                <span className="w-1" />
              ) : (
                <button
                  type="button"
                  aria-label={`Put ${p.id} away`}
                  title="Put away"
                  onClick={(e) => {
                    e.stopPropagation();
                    putAway.add(`${sessionId}/${p.id}`);
                    redraw((n) => n + 1);
                  }}
                  className={xCls}
                >
                  <X className="w-3 h-3" />
                </button>
              )}
            </div>
          ))}
        </div>
        <div className="shrink-0 flex items-center">
          <button type="button" onClick={() => void start()} disabled={opening} title="New terminal" aria-label="New terminal" className="p-1 rounded-l-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated disabled:opacity-50">
            <Plus className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            title="New terminal with another shell, just once"
            aria-label="Choose a shell"
            onClick={(e) => {
              e.stopPropagation();
              const r = e.currentTarget.getBoundingClientRect();
              setMenu({ x: r.left, y: r.bottom + 4 });
              api.shells().then((s) => setShells(s.shells)).catch((x) => onToast(String(x)));
            }}
            className="p-1 rounded-r-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated"
          >
            <ChevronDown className="w-3 h-3" />
          </button>
        </div>
        <span className="flex-1" />
        <button type="button" onClick={onClose} title="Close the panel (Ctrl+`). What runs goes on." aria-label="Close the panel" className="p-1 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated">
          <X className="w-3.5 h-3.5" />
        </button>
      </div>
      {menu && shells && <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)} items={[...menuItems, { label: 'Terminal settings', onSelect: onOpenSettings }]} />}

      {current && !current.traceless && (
        <div className="shrink-0 px-3 py-1 border-b border-obsidian-border text-[11px] text-orchid-amber">Orchid can't promise that this shell writes down nothing of what you type.</div>
      )}
      <div className="relative flex-1 min-h-0">
        {!active && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 text-[11.5px] text-obsidian-muted">
            {opening ? (
              'Starting…'
            ) : (
              <>
                <span>No terminal is open in this chat.</span>
                <button type="button" onClick={() => void start()} className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-obsidian-text">
                  Open a terminal
                </button>
              </>
            )}
          </div>
        )}
        <Suspense fallback={<div className="p-3 text-[11.5px] text-obsidian-muted">Loading…</div>}>
          {terminals
            .filter((t) => seen.has(`t:${t.id}`))
            .map((t) => (
              <TerminalView
                key={t.id}
                info={t}
                visible={active === `t:${t.id}`}
                picked={picked}
                taken={taken}
                zoom={zoom}
                keptKb={limits.terminalKb}
                sendLabel={goesTo ? `Send to chat (goes to ${goesTo})` : 'Send to chat'}
                onSend={(text) => addToMessage(codeBlock(text, limits.messageChars))}
                onTitle={(title) => setTitles((all) => ({ ...all, [t.id]: title }))}
                onChanged={() => void refreshRunning(sessionId)}
                onToast={onToast}
              />
            ))}
        </Suspense>
        {shownProcesses.map((p) =>
          active === `p:${p.id}` ? <ProcessView key={p.id} sessionId={sessionId} process={p} visible keptKb={limits.processKb} onToast={onToast} /> : null
        )}
      </div>
      {current?.state === 'ended' && (
        <div data-testid="terminal-ended" className="shrink-0 flex items-center gap-3 px-3 py-1.5 border-t border-obsidian-border text-[11.5px] text-obsidian-muted">
          <span className="flex-1">The shell ended{current.exit_code === null ? '' : ` with code ${current.exit_code}`}.</span>
          <button
            type="button"
            onClick={async () => {
              await api.closeTerminal(current.id).catch(() => {});
              await start(current.shell);
            }}
            className="text-orchid-blue hover:underline"
          >
            Restart
          </button>
        </div>
      )}
    </section>
  );
}
