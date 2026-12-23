// Under the call that left a command running: its state now, and Stop
// (05-agent §20.7).
import type { ToolStep } from '../../api/types';
import { leavesRunning, runs, showPanel, useProcess } from '../../state/running';
import { StopProcess } from '../terminal/StopProcess';
import { stateDot, stateText } from '../terminal/processText';
import { useTick } from '../terminal/useTick';

export function BackgroundLine({ step, sessionId, onToast, className = '' }: { step: ToolStep; sessionId: string | null; onToast: (m: string) => void; className?: string }) {
  const process = useProcess(sessionId, leavesRunning(step) ? step.process?.id : undefined);
  useTick(Boolean(process && runs(process)));
  if (!process || !sessionId) return null;
  return (
    <div data-testid="background-line" className={`px-3 py-1.5 flex items-center gap-2 text-[11px] text-obsidian-muted ${className}`}>
      <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${stateDot(process)}`} />
      <span className="flex-1 min-w-0 truncate">
        {process.id} · {stateText(process)}
      </span>
      <button type="button" onClick={() => showPanel({ tab: `p:${process.id}` })} className="shrink-0 hover:text-obsidian-text hover:underline">
        Show output
      </button>
      <StopProcess sessionId={sessionId} process={process} onToast={onToast} />
    </div>
  );
}
