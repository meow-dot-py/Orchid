// One terminal on the page (05-agent §21): xterm.js on a WebSocket. What it
// prints isn't trusted.
import '@xterm/xterm/css/xterm.css';
import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import { useEffect, useRef, useState, type MutableRefObject } from 'react';
import { api } from '../../api/client';
import type { TerminalInfo } from '../../api/types';
import { ContextMenu } from '../../ui/ContextMenu';
import { confirmDialog } from '../../ui/dialog';
import { linksOn, openLink, textIn } from './links';
import { isPanelKey } from './keys';

/** The server is told what was taken in once it is this much. */
const TOLD_AT = 32 * 1024;
/** Another page shows it now (06 §2). */
const TAKEN_OVER = 4001;
const FONT_PX = 13;
/** For how many lines to keep on the page. */
const BYTES_PER_LINE = 100;
/** Everything that isn't text, a tab or the end of a line: in what is pasted
 *  it could end the paste early and have the rest run. */
// eslint-disable-next-line no-control-regex
const CODES = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g;

const color = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(`--color-${name}`).trim();

interface Props {
  info: TerminalInfo;
  visible: boolean;
  /** Goes up when the user asks for a terminal: only then it takes the keys.
   *  One that just appears must not get what is being typed elsewhere. */
  picked: number;
  /** The last one that was answered, by any of the panel's terminals. */
  taken: MutableRefObject<number>;
  /** Orchid's own zoom; the terminal measures itself without it. */
  zoom: number;
  keptKb: number;
  sendLabel: string;
  onSend: (text: string) => void;
  onTitle: (title: string) => void;
  /** It ended, or isn't there any more. */
  onChanged: () => void;
  onToast: (m: string) => void;
}

export default function TerminalView(props: Props) {
  const { info, visible, picked, taken, zoom } = props;
  const host = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const measure = useRef<() => void>(() => {});
  const shownAgain = useRef(0);
  const pasteText = useRef<(text: string) => Promise<void>>(async () => {});
  const now = useRef(props);
  now.current = props;
  const [lost, setLost] = useState<'elsewhere' | 'gone' | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [button, setButton] = useState<{ left: number; top: number } | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);

  useEffect(() => {
    const box = host.current!;
    const open = (e: MouseEvent, address: string, shown: string) => void openLink(e, address, shown, now.current.onToast);
    const hover = (address: string | null) => {
      box.title = address ? `${address}\nCtrl+click to open` : '';
    };
    const t = new Terminal({
      fontFamily: getComputedStyle(document.documentElement).getPropertyValue('--font-mono') || 'monospace',
      fontSize: FONT_PX * now.current.zoom,
      cursorBlink: true,
      scrollback: Math.round((now.current.keptKb * 1024) / BYTES_PER_LINE),
      theme: {
        background: color('obsidian-bg'),
        foreground: color('obsidian-text'),
        cursor: color('obsidian-text'),
        selectionBackground: `${color('orchid-blue')}66`,
      },
      ...(info.windows_build ? { windowsPty: { backend: 'conpty' as const, buildNumber: info.windows_build } } : {}),
      linkHandler: { activate: (e, address, range) => open(e, address, textIn(t, range)), hover: (_, address) => hover(address), leave: () => hover(null) },
    });
    const fit = new FitAddon();
    t.loadAddon(fit);
    t.registerLinkProvider({ provideLinks: (y, found) => found(linksOn(t, y, open, hover)) });
    t.open(box);
    term.current = t;

    const socket = new WebSocket(api.terminalSocket(info.id));
    socket.binaryType = 'arraybuffer';
    const tell = (v: unknown) => socket.readyState === WebSocket.OPEN && socket.send(JSON.stringify(v));
    // What the shell asked before is not answered again: the answers would
    // arrive as if typed.
    let live = false;
    let ended = false;
    let left = false;
    let size = '';
    let taken = 0;
    const measured = () => {
      if (!box.clientWidth || !box.clientHeight) return;
      fit.fit();
      if (live && size !== `${t.cols}x${t.rows}`) {
        size = `${t.cols}x${t.rows}`;
        tell({ resize: [t.cols, t.rows] });
      }
    };
    measure.current = measured;
    measured();
    const type = (data: Uint8Array<ArrayBuffer>) => {
      if (live && !ended && socket.readyState === WebSocket.OPEN) socket.send(data);
    };
    const encoder = new TextEncoder();
    t.onData((d) => type(encoder.encode(d)));
    t.onBinary((d) => type(Uint8Array.from(d, (c) => c.charCodeAt(0))));
    t.onTitleChange((title) => now.current.onTitle(title.replace(CODES, '').slice(0, 80)));
    socket.onmessage = (e: MessageEvent<ArrayBuffer | string>) => {
      if (typeof e.data === 'string') {
        const said = JSON.parse(e.data) as { replayed?: boolean; exit?: number | null };
        // Once everything before it is on the screen.
        t.write('', () => {
          if (said.replayed) {
            live = true;
            measured();
          } else if ('exit' in said) {
            ended = true;
            t.options.cursorBlink = false;
            now.current.onChanged();
          }
        });
        return;
      }
      const bytes = new Uint8Array(e.data);
      t.write(bytes, () => {
        taken += bytes.length;
        if (taken >= TOLD_AT) {
          tell({ seen: taken });
          taken = 0;
        }
      });
    };
    socket.onclose = (e) => {
      if (left) return;
      if (e.code === TAKEN_OVER) setLost('elsewhere');
      else if (!ended) {
        setLost('gone');
        now.current.onChanged();
      }
    };

    const paste = async (given: string) => {
      const text = given.replace(CODES, '');
      if (!text) return;
      if (/[\r\n]/.test(text) && !t.modes.bracketedPasteMode) {
        const lines = text.replace(/[\r\n]+$/, '').split(/\r\n|\r|\n/).length;
        const ok = await confirmDialog({
          title: lines > 1 ? `Paste ${lines} lines?` : 'Paste a line that ends with Enter?',
          body: `This shell runs each line as soon as it arrives.\n\n${text.length > 600 ? `${text.slice(0, 600)}…` : text}`,
          confirmLabel: 'Paste',
        });
        t.focus();
        if (!ok) return;
      }
      t.paste(text);
    };
    pasteText.current = paste;
    const onPaste = (e: ClipboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      void paste(e.clipboardData?.getData('text/plain') ?? '');
    };
    box.addEventListener('paste', onPaste, true);
    t.attachCustomKeyEventHandler((e) => {
      if (isPanelKey(e)) return false;
      const key = e.key.toLowerCase();
      if (!e.ctrlKey || e.altKey || e.metaKey) return true;
      if (key === 'c' && (e.shiftKey || t.hasSelection())) {
        if (e.type === 'keydown') {
          e.preventDefault();
          void navigator.clipboard.writeText(t.getSelection()).catch((x) => now.current.onToast(String(x)));
          t.clearSelection();
        }
        return false;
      }
      // The browser pastes.
      return key !== 'v';
    });

    // The button sits at the end of what is selected.
    const place = () => {
      const at = t.getSelectionPosition();
      const screen = box.querySelector('.xterm-screen');
      if (!at || !screen || !t.getSelection().trim()) return setButton(null);
      const row = Math.min(Math.max(at.end.y - t.buffer.active.viewportY, 0), t.rows - 1);
      const top = ((row + 1) * screen.clientHeight) / t.rows;
      setButton({ left: Math.min((at.end.x * screen.clientWidth) / t.cols, screen.clientWidth - 220), top: Math.min(top + 4, screen.clientHeight - 28) });
    };
    const selected = t.onSelectionChange(() => {
      if (!t.hasSelection()) setButton(null);
    });
    box.addEventListener('mouseup', place);
    const scrolled = t.onScroll(() => setButton(null));

    const watch = new ResizeObserver(() => requestAnimationFrame(measured));
    watch.observe(box);
    return () => {
      left = true;
      watch.disconnect();
      box.removeEventListener('paste', onPaste, true);
      box.removeEventListener('mouseup', place);
      selected.dispose();
      scrolled.dispose();
      socket.close();
      t.dispose();
      term.current = null;
      measure.current = () => {};
    };
  }, [info.id, info.windows_build, attempt]);

  useEffect(() => {
    if (!term.current) return;
    term.current.options.fontSize = FONT_PX * zoom;
    measure.current();
  }, [zoom]);
  useEffect(() => {
    if (!visible) return;
    measure.current();
    if (picked !== taken.current || attempt !== shownAgain.current) term.current?.focus();
    taken.current = picked;
    shownAgain.current = attempt;
  }, [visible, picked, taken, attempt]);

  const send = () => {
    const text = term.current?.getSelection() ?? '';
    term.current?.clearSelection();
    setButton(null);
    if (text.trim()) props.onSend(text);
  };
  const hasText = Boolean(menu && term.current?.hasSelection());

  return (
    <div className={`absolute inset-0 ${visible ? '' : 'hidden'}`} data-terminal={info.id}>
      <div
        style={{ zoom: 1 / zoom }}
        className="absolute inset-0 p-2"
        // In the terminal every key is the shell's, also Orchid's own ones.
        onKeyDown={(e) => {
          if (!isPanelKey(e.nativeEvent)) e.stopPropagation();
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
      >
        <div ref={host} className="relative w-full h-full overflow-hidden" />
        {button && (
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={send}
            style={{ left: button.left + 8, top: button.top + 8 }}
            className="absolute z-10 px-2 py-1 rounded-md bg-obsidian-elevated border border-obsidian-border shadow-xl text-[11px] text-obsidian-text hover:border-orchid-blue/60"
          >
            {props.sendLabel}
          </button>
        )}
      </div>
      {lost && (
        <div className="absolute inset-x-0 bottom-0 z-10 flex items-center gap-3 px-3 py-2 bg-obsidian-surface border-t border-obsidian-border text-[11.5px] text-obsidian-muted">
          <span className="flex-1">{lost === 'elsewhere' ? 'Another window shows this terminal now.' : 'The connection to this terminal ended.'}</span>
          <button
            type="button"
            onClick={() => {
              setLost(null);
              setAttempt((n) => n + 1);
            }}
            className="text-orchid-blue hover:underline"
          >
            {lost === 'elsewhere' ? 'Show it here' : 'Connect again'}
          </button>
        </div>
      )}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          onClose={() => setMenu(null)}
          items={[
            ...(hasText
              ? [
                  { label: 'Copy', onSelect: () => void navigator.clipboard.writeText(term.current?.getSelection() ?? '').catch((e) => props.onToast(String(e))) },
                  { label: props.sendLabel, onSelect: send },
                ]
              : []),
            {
              label: 'Paste',
              onSelect: () => {
                term.current?.focus();
                navigator.clipboard
                  .readText()
                  .then((text) => pasteText.current(text))
                  .catch(() => props.onToast('Press Ctrl+V to paste'));
              },
            },
            { label: 'Select all', onSelect: () => term.current?.selectAll() },
            { label: 'Clear', onSelect: () => term.current?.clear() },
          ]}
        />
      )}
    </div>
  );
}
