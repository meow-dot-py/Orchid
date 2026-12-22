// Sub-agent card (spec 07-ui §4, 05 §13): under a `delegate` call, the model
// and effort, the task, a live status while it runs, then its answer. The
// full transcript loads on demand.
import { useEffect, useState } from 'react';
import { ChevronRight, CornerDownRight } from 'lucide-react';
import { api } from '../../api/client';
import type { ToolStep } from '../../api/types';
import { MarkdownView } from './MarkdownView';

/** Changed files named on the card; the rest are counted. */
const SHOWN_FILES = 12;

export function SubAgentCard({ step, sessionId }: { step: ToolStep; sessionId: string | null }) {
  const live = step.agent;
  const modelId = live?.model_id || String(step.args.model_id || '');
  const effort = live?.effort || String(step.args.effort || '');
  const task = live?.task || String(step.args.task || '');
  const terminal =
    step.status === 'done' ||
    step.status === 'error' ||
    step.status === 'cancelled' ||
    step.status === 'timeout' ||
    step.status === 'blocked' ||
    step.status === 'declined';
  const running = step.status === 'running' || (Boolean(live && !live.finished) && !terminal);
  const answer = step.status === 'done' ? step.output.replace(/^\[Sub-agent[^\]]*\]\n?/, '') : live?.text || '';
  const agentId = live?.id || step.agent_id;

  // Unfolded while it runs, folded when done, unless the user chose.
  const [choice, setChoice] = useState<boolean | null>(null);
  const expanded = choice ?? Boolean(running);
  const [open, setOpen] = useState(false);
  const [transcript, setTranscript] = useState<string | null>(null);
  const [transcriptMeta, setTranscriptMeta] = useState<{ rounds_used?: number; files_opened?: string[]; changes?: { files: string[] } } | null>(null);
  const reviewed = live?.changes?.files ?? transcriptMeta?.changes?.files;
  const rounds = live?.rounds_used ?? step.agent_rounds ?? transcriptMeta?.rounds_used;

  const loadTranscript = async () => {
    if (!sessionId || !agentId || transcript !== null) return;
    try {
      const t = await api.agentTranscript(sessionId, agentId);
      const savedRounds = (t.messages[1]?.rounds || []) as { content?: string; tool_calls?: { name: string; status: string; output: string; mcp?: { server: string; tool: string } }[] }[];
      const hdr = (t.header || {}) as { rounds_used?: number; files_opened?: string[]; changes?: { files: string[] } };
      const rUsed = typeof hdr.rounds_used === 'number' ? hdr.rounds_used : savedRounds.length;
      const files = Array.isArray(hdr.files_opened) ? hdr.files_opened : [];
      setTranscriptMeta({ rounds_used: rUsed, files_opened: files, changes: hdr.changes });
      const metaLine = `Rounds: ${rUsed}${files.length ? ` · Files opened: ${files.join(', ')}` : ''}`;
      const lines = savedRounds.flatMap((r) => [
        ...(r.tool_calls || []).map((c) => `· ${c.mcp ? `${c.mcp.server} · ${c.mcp.tool}` : c.name} (${c.status}): ${c.output.split('\n')[0].slice(0, 160)}`),
        ...(r.content ? [r.content] : []),
      ]);
      setTranscript([metaLine, ...(lines.length ? lines : ['(empty)'])].join('\n\n'));
    } catch (e) {
      setTranscript(`Could not load the transcript: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  // A reopened chat: the names of the changes it was given are in its transcript.
  const named = expanded && !running && Boolean(step.args.changes);
  useEffect(() => {
    if (named) void loadTranscript();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [named, agentId]);

  return (
    <div className="rounded-lg border border-violet-400/25 bg-violet-400/[0.04] px-3 py-2 space-y-1.5">
      <button
        type="button"
        onClick={() => setChoice(!expanded)}
        aria-expanded={expanded}
        className="w-full flex items-center gap-1.5 text-[11.5px] text-left hover:opacity-90"
      >
        <ChevronRight className={`w-3.5 h-3.5 shrink-0 text-obsidian-muted transition-transform ${expanded ? 'rotate-90' : ''}`} />
        <CornerDownRight className="w-3.5 h-3.5 shrink-0 text-violet-300" />
        <span className="font-medium text-obsidian-text">Sub-agent</span>
        <span className="font-mono text-obsidian-muted truncate">· {modelId}{effort ? ` · ${effort}` : ''}</span>
        {rounds != null && (
          <span className="font-mono text-[10px] text-obsidian-muted shrink-0">· {rounds}r</span>
        )}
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
      {expanded && Boolean(reviewed?.length) && (
        <div className="text-[11px] text-obsidian-muted" data-testid="agent-changes">
          Changes it was given: <span className="font-mono text-[10.5px] text-obsidian-text">{reviewed!.slice(0, SHOWN_FILES).join(', ')}</span>
          {reviewed!.length > SHOWN_FILES ? ` and ${reviewed!.length - SHOWN_FILES} more` : ''}
        </div>
      )}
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
