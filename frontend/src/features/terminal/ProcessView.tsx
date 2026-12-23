// What a command the model left running prints (05-agent §20.7). Read-only:
// typing goes to terminals only.
import { useEffect, useRef, useState } from 'react';
import { Copy } from 'lucide-react';
import { api } from '../../api/client';
import type { BackgroundProcess } from '../../api/types';
import { runs } from '../../state/running';
import { stateDot, stateText } from './processText';
import { StopProcess } from './StopProcess';
import { useTick } from './useTick';

/** While it is on the screen (06 §2). */
const ASK_EVERY_MS = 1000;

export function ProcessView({ sessionId, process, visible, keptKb, onToast }: { sessionId: string; process: BackgroundProcess; visible: boolean; keptKb: number; onToast: (m: string) => void }) {
  const [out, setOut] = useState({ text: '', line: '', gone: 0 });
  const next = useRef(0);
  const box = useRef<HTMLPreElement>(null);
  const atEnd = useRef(true);
  const active = runs(process);
  useTick(visible && active);

  useEffect(() => {
    if (!visible) return;
    let on = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ask = async () => {
      try {
        const since = next.current;
        const r = await api.processOutput(sessionId, process.id, since);
        if (!on) return;
        next.current = r.next;
        setOut((o) => ({ text: (o.text + r.text).slice(-keptKb * 1024), line: r.line, gone: o.gone + r.dropped }));
      } catch {
        // Not known any more: what is here stays.
      }
      if (on && active) timer = setTimeout(ask, ASK_EVERY_MS);
    };
    void ask();
    return () => {
      on = false;
      clearTimeout(timer);
    };
  }, [sessionId, process.id, visible, active, keptKb]);
  useEffect(() => {
    if (atEnd.current && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [out, visible]);

  const all = out.text + out.line;
  return (
    <div data-testid="process-view" className={`absolute inset-0 flex flex-col ${visible ? '' : 'hidden'}`}>
      <div className="shrink-0 flex items-center gap-2 px-3 py-1.5 border-b border-obsidian-border text-[11px]">
        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${stateDot(process)}`} />
        <code className="font-mono text-obsidian-text truncate" title={`${process.command}\nin ${process.folder}`}>
          {process.command}
        </code>
        <span data-testid="process-state" className="shrink-0 text-obsidian-muted">{stateText(process)}</span>
        <span className="flex-1" />
        <button
          type="button"
          onClick={() => void navigator.clipboard.writeText(all).then(() => onToast('Copied the output')).catch((e) => onToast(String(e)))}
          title="Copy what it printed"
          className="shrink-0 inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated"
        >
          <Copy className="w-3 h-3" /> Copy
        </button>
        <StopProcess sessionId={sessionId} process={process} onToast={onToast} />
      </div>
      <pre
        ref={box}
        tabIndex={0}
        aria-label={`Output of ${process.id}`}
        onScroll={(e) => {
          const b = e.currentTarget;
          atEnd.current = b.scrollHeight - b.scrollTop - b.clientHeight < 24;
        }}
        className="flex-1 min-h-0 overflow-auto px-3 py-2 font-mono text-[11.5px] leading-snug text-obsidian-text whitespace-pre-wrap break-words focus:outline-none"
      >
        {out.gone > 0 && <span className="text-obsidian-muted">[… {Math.ceil(out.gone / 1024)} KB earlier are gone]{'\n'}</span>}
        {all || <span className="text-obsidian-muted">{active ? 'It printed nothing yet.' : 'It printed nothing.'}</span>}
      </pre>
    </div>
  );
}
