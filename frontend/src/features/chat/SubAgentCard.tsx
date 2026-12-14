// Sub-agent card (spec 07-ui §4, 05 §13): under a `delegate` call, the model
// and effort, the task, a live status while it runs, then its answer. The
// full transcript loads on demand.
import { useState } from 'react';
import { ChevronRight, CornerDownRight } from 'lucide-react';
import { api } from '../../api/client';
import type { ToolStep } from '../../api/types';
import { MarkdownView } from './MarkdownView';

export function SubAgentCard({ step, sessionId }: { step: ToolStep; sessionId: string | null }) {
  const live = step.agent;
  const modelId = live?.model_id || String(step.args.model_id || '');
  const effort = live?.effort || String(step.args.effort || '');
  const task = live?.task || String(step.args.task || '');
  const running = step.status === 'running' || (live && !live.finished && step.status !== 'done' && step.status !== 'error');
  const answer = step.status === 'done' ? step.output.replace(/^\[Sub-agent[^\]]*\]\n?/, '') : live?.text || '';
  const agentId = live?.id || step.agent_id;

  const [expanded, setExpanded] = useState(Boolean(running));
  const [open, setOpen] = useState(false);
  const [transcript, setTranscript] = useState<string | null>(null);

  const loadTranscript = async () => {
    if (!sessionId || !agentId || transcript !== null) return;
    try {
      const t = await api.agentTranscript(sessionId, agentId);
      const rounds = (t.messages[1]?.rounds || []) as { content?: string; tool_calls?: { name: string; status: string; output: string }[] }[];
      const lines = rounds.flatMap((r) => [
        ...(r.tool_calls || []).map((c) => `· ${c.name} (${c.status}): ${c.output.split('\n')[0].slice(0, 160)}`),
        ...(r.content ? [r.content] : []),
      ]);
      setTranscript(lines.join('\n\n') || '(empty)');
    } catch (e) {
      setTranscript(`Could not load the transcript: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  return (
    <div className="rounded-lg border border-violet-400/25 bg-violet-400/[0.04] px-3 py-2 space-y-1.5">
      <button
        type="button"
        onClick={() => setExpanded((v) => !v)}
        aria-expanded={expanded}
        className="w-full flex items-center gap-1.5 text-[11.5px] text-left hover:opacity-90"
      >
        <ChevronRight className={`w-3.5 h-3.5 shrink-0 text-obsidian-muted transition-transform ${expanded ? 'rotate-90' : ''}`} />
        <CornerDownRight className="w-3.5 h-3.5 shrink-0 text-violet-300" />
        <span className="font-medium text-obsidian-text">Sub-agent</span>
        <span className="font-mono text-obsidian-muted truncate">· {modelId}{effort ? ` · ${effort}` : ''}</span>
        {live?.provider && live.provider !== 'local' && (
          <span className="px-1 rounded border border-violet-400/40 font-mono text-[9.5px] text-violet-300 shrink-0">CLOUD</span>
        )}
        <span
          className={`ml-auto font-mono text-[10.5px] shrink-0 ${
            running ? 'text-orchid-amber' : step.status === 'done' ? 'text-orchid-emerald' : 'text-orchid-crimson'
          }`}
        >
          {running ? live?.status || 'working…' : step.status}
        </span>
      </button>
      <div
        className={`text-[11px] text-obsidian-muted ${expanded ? 'line-clamp-3' : 'truncate'}`}
        title={task}
      >
        {task}
      </div>
      {expanded && answer && (
        <div className="text-[12.5px] border-t border-violet-400/15 pt-1.5">
          <MarkdownView text={answer} />
        </div>
      )}
      {expanded && step.status !== 'done' && !running && step.output && (
        <div className="font-mono text-[11px] text-orchid-crimson whitespace-pre-wrap">{step.output}</div>
      )}
      {expanded && agentId && !running && (
        <button
          type="button"
          onClick={() => {
            setOpen((v) => !v);
            void loadTranscript();
          }}
          className="flex items-center gap-1 text-[10.5px] text-obsidian-muted hover:text-obsidian-text"
        >
          <ChevronRight className={`w-3 h-3 transition-transform ${open ? 'rotate-90' : ''}`} /> Transcript
        </button>
      )}
      {expanded && open && transcript !== null && (
        <pre className="max-h-64 overflow-auto rounded bg-obsidian-bg border border-obsidian-border p-2 font-mono text-[10.5px] text-obsidian-muted whitespace-pre-wrap">
          {transcript}
        </pre>
      )}
    </div>
  );
}
