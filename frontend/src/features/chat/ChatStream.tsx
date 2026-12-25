import { useEffect, useRef, useState } from 'react';
import { folderLabel } from './folderLabel';
import {
  AlertTriangle,
  ArrowDown,
  Check,
  ChevronRight,
  CircleCheck,
  CircleX,
  Clock,
  Copy,
  GitFork,
  Pencil,
  Play,
  RotateCcw,
  Terminal,
  Undo2,
} from 'lucide-react';
import type { ApproveExtra, ChatMessage, FlavorData, HookRun, PrivateAsk, ToolStep } from '../../api/types';
import type { TurnAction } from '../../api/wire';
import { MarkdownView } from './MarkdownView';
import { SentChanges } from './SentChanges';
import { SubAgentCard } from './SubAgentCard';
import { McpImages, McpNote } from './McpCard';
import { QuestionCard, type QuestionAnswer } from './QuestionCard';
import { BackgroundLine } from './BackgroundLine';
import { leavesRunning } from '../../state/running';
import { OrchidIcon } from '../../ui/OrchidIcon';

const IMAGE_EXT_RE = /\.(png|jpe?g|webp|gif)$/i;

/** Cloud errors get a title and the two next actions (spec 04 §1.1). */
const ERROR_TITLE: Record<string, string> = {
  auth: 'API key rejected',
  quota: 'Quota or rate limit reached',
  no_key: 'No API key',
  offline: 'Offline',
  provider: 'Provider error',
  context_full: 'Context full',
};
const RECOVERABLE = new Set(['auth', 'quota', 'no_key', 'offline', 'provider', 'context_full']);

/** Footer note per stop reason (spec 03 §5). `done` and `error` show none. */
const STOP_LABEL: Record<string, string> = {
  user: 'Stopped by user',
  loop_guard: 'Stopped: the model was repeating itself',
  max_tokens: 'Reached the length limit',
  thinking_budget: 'Thinking budget reached',
  max_rounds: 'Tool round limit reached',
  permission_revoked: 'Permission revoked',
  context_full: 'The context is full',
};

/** The one next action a stop offers (last message only). */
const STOP_ACTION: Record<string, { label: string; mode: TurnAction }> = {
  context_full: { label: 'Compact & continue', mode: 'compact_continue' },
  loop_guard: { label: 'Retry with stronger anti-repetition', mode: 'retry_anti_repeat' },
  max_tokens: { label: 'Continue', mode: 'continue' },
  thinking_budget: { label: 'Continue', mode: 'continue' },
};

interface ChatStreamProps {
  sessionId: string | null;
  isEmptyState: boolean;
  greeting: string;
  /** The chat about to start is incognito (05 §17). */
  incognito?: boolean;
  messages: ChatMessage[];
  streamingMsg: ChatMessage | null;
  streamingActive: boolean;
  streamingStartedAt: number | null;
  statusMessage: string | null;
  flavor: FlavorData;
  thinkAnimation: 'pulse' | 'spin';
  onApproveTool: (approvalId: string, approved: boolean, extra?: ApproveExtra) => void | Promise<void>;
  /** Answer a question card (05 §16). */
  onAnswerQuestion: (questionId: string, answer: QuestionAnswer) => void;
  onCancelRun: () => void;
  /** False when it was refused: the text goes back to the editor. */
  onEditMessage: (index: number, newText: string, mentions: string[]) => Promise<boolean>;
  onRegenerate: (index: number) => void;
  /** Continue a cut answer or retry a looping one (last message only). */
  onTurnAction: (mode: TurnAction) => void | Promise<boolean>;
  /** Open Settings → Providers (cloud key or quota errors). */
  onOpenProviders: () => void;
  /** New session from the conversation up to this message (05 §11). */
  onFork: (index: number) => void;
  onRewind: (index: number) => void;
  onInspectFile: (filename: string) => void;
  onToast: (msg: string) => void;
}

/** 1234 -> "1,234" for the status line. */
function fmtCount(n: number) {
  return n.toLocaleString('en-US');
}

/** What the live line says (07-ui §4): a phase and, when there is
 *  something to count, done / total. No phase: just the word and the timer. */
export interface LivePhase {
  phase?: string;
  done?: number;
  total?: number | null;
}

/** One line per answer: live while it runs (flower, flavor word, phase,
 *  timer, counts), then "Thought for Xs" with the trace when it ends. */
function ThinkBlock({
  thinking,
  durationS,
  live,
  startedAt,
  flavor,
  thinkAnimation,
}: {
  thinking: string;
  durationS?: number;
  live: LivePhase | null;
  startedAt: number | null;
  flavor: FlavorData;
  thinkAnimation: 'pulse' | 'spin';
}) {
  const isStreamingThink = live !== null;
  const [expanded, setExpanded] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const [wordIdx, setWordIdx] = useState(() =>
    Math.floor(Math.random() * Math.max(1, flavor.thinking_words.length))
  );

  useEffect(() => {
    if (!isStreamingThink || !startedAt) return;
    const tick = setInterval(() => setElapsed((Date.now() - startedAt) / 1000), 100);
    const rot = setInterval(() => {
      setWordIdx((i) => (i + 1) % Math.max(1, flavor.thinking_words.length));
    }, flavor.thinking_rotation_ms || 2600);
    return () => {
      clearInterval(tick);
      clearInterval(rot);
    };
  }, [isStreamingThink, startedAt, flavor]);

  if (!thinking && !isStreamingThink) return null;

  const words = flavor.thinking_words.length ? flavor.thinking_words : ['Thinking'];
  const label = isStreamingThink
    ? words[wordIdx % words.length]
    : `Thought for ${(durationS ?? 0).toFixed(1)}s`;
  const counts =
    live && live.done !== undefined && live.done > 0
      ? ` · ${fmtCount(live.done)}${live.total ? ` / ${fmtCount(live.total)}` : ''} tks`
      : '';

  return (
    <div className="space-y-1.5">
      <button
        type="button"
        onClick={() => setExpanded((v) => !v)}
        className="group inline-flex items-center gap-2 py-1 pr-2 rounded-md text-xs text-obsidian-muted hover:text-obsidian-text transition"
      >
        <OrchidIcon
          className={`w-4 h-4 shrink-0 transition-colors ${
            isStreamingThink ? 'text-orchid-blue' : 'text-obsidian-muted/70'
          }`}
          animate={isStreamingThink ? thinkAnimation : 'none'}
          variant="sm"
        />
        <span
          className={`font-medium ${
            isStreamingThink
              ? 'text-obsidian-text/90'
              : 'text-obsidian-muted group-hover:text-obsidian-text'
          }`}
        >
          {label}
        </span>
        {live && (
          <span data-testid="live-status" className="font-mono text-[11px] text-obsidian-muted/70">
            {live.phase ? `· ${live.phase} ` : ''}· {Math.floor(elapsed)}s{counts}
          </span>
        )}
        <ChevronRight
          className={`w-3.5 h-3.5 text-obsidian-muted/60 transition-transform ${
            expanded ? 'rotate-90' : ''
          }`}
        />
      </button>

      {expanded && thinking && (
        <div className="pl-3.5 ml-2 border-l border-obsidian-border/80 font-mono text-[11.5px] leading-relaxed text-obsidian-muted/85 py-1 whitespace-pre-wrap">
          {thinking}
        </div>
      )}
    </div>
  );
}

function ToolStepCard({
  step,
  sessionId,
  onApprove,
  onCancel,
  onToast,
}: {
  step: ToolStep;
  sessionId: string | null;
  onToast: (m: string) => void;
  onApprove: (id: string, ok: boolean, extra?: ApproveExtra) => void | Promise<void>;
  onCancel: () => void;
}) {
  const about = step.preview?.mcp;
  const title = step.mcp ? `${step.mcp.server} · ${step.mcp.tool}` : about ? `${about.server} · ${about.tool}` : step.name;
  const [open, setOpen] = useState(false);
  const [runSec, setRunSec] = useState(0);

  useEffect(() => {
    if (step.status !== 'running' || !step.started_at) return;
    const t = setInterval(() => setRunSec((Date.now() - step.started_at!) / 1000), 100);
    return () => clearInterval(t);
  }, [step.status, step.started_at]);

  if (step.preview && (step.status === 'awaiting' || step.status === 'running' || step.approval_id)) {
    const isDiff = step.preview.kind === 'diff';
    const isAwaiting = step.status === 'awaiting';
    const isRunning = step.status === 'running';
    const isDone = step.status === 'done';
    const isError = step.status === 'error' || step.status === 'timeout';

    const borderCls =
      isAwaiting || isRunning
        ? 'border-orchid-amber/50'
        : isDone
          ? 'border-orchid-emerald/40'
          : isError
            ? 'border-orchid-crimson/40'
            : 'border-obsidian-border';

    const headerBg =
      isAwaiting || isRunning
        ? 'bg-orchid-amber/10 border-orchid-amber/30'
        : isDone
          ? 'bg-orchid-emerald/10 border-orchid-emerald/25'
          : 'bg-obsidian-elevated/40 border-obsidian-border';

    const badgeText = isAwaiting
      ? 'Awaiting Approval'
      : isRunning
        ? `Running ${runSec.toFixed(1)}s`
        : isDone
          ? isDiff
            ? 'Patch Applied'
            : 'Completed'
          : step.status === 'declined'
            ? 'Declined'
            : step.status === 'cancelled'
              ? 'Cancelled'
              : step.status === 'timeout' ? 'Timed out' : 'Error';

    const badgeCls =
      isAwaiting || isRunning
        ? 'bg-orchid-amber/20 text-orchid-amber'
        : isDone
          ? 'bg-orchid-emerald/20 text-orchid-emerald'
          : isError
            ? 'bg-orchid-crimson/20 text-orchid-crimson'
            : 'bg-obsidian-elevated text-obsidian-muted';

    return (
      <div className={`rounded-xl bg-obsidian-surface border overflow-hidden ${borderCls}`}>
        <div className={`px-3.5 py-2 border-b flex items-center justify-between gap-2 ${headerBg}`}>
          <div className="flex items-center gap-2 min-w-0">
            {isDiff ? (
              <AlertTriangle className="w-3.5 h-3.5 text-orchid-amber shrink-0" />
            ) : (
              <Terminal className="w-3.5 h-3.5 text-orchid-amber shrink-0" />
            )}
            <span className="font-mono text-xs font-medium text-obsidian-text truncate">
              {title} {step.preview.path ? `· ${step.preview.path}` : ''}
            </span>
            {step.is_subprocess && <p>Runs with your Windows account permissions, including access to files and the network.</p>}
            {step.preview.private && (
              <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-orchid-amber/20 text-orchid-amber border border-orchid-amber/30 shrink-0">
                Private file
              </span>
            )}
            {/* Every flag the command matched (05-agent §5, decision 0038). */}
            {step.preview.installs && step.preview.installs.length > 0 && (
              <span
                title={`${step.preview.installs.join(', ')}. Asks even on auto while Settings → Agent → Ask before installs and downloads is on.`}
                className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-orchid-amber/20 text-orchid-amber border border-orchid-amber/30 shrink-0"
              >
                Installs / Network
              </span>
            )}
            {leavesRunning(step) && (
              <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-orchid-blue/20 text-orchid-blue border border-orchid-blue/30 shrink-0">
                Keeps running in the background
              </span>
            )}
            {(step.preview.risky || []).map((r) => (
              <span key={r} className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-orchid-crimson/20 text-orchid-crimson border border-orchid-crimson/30 shrink-0">
                {r}
              </span>
            ))}
          </div>
          <span
            className={`font-mono text-[10px] px-1.5 py-0.5 rounded uppercase shrink-0 ${badgeCls} ${
              isRunning ? 'animate-subtle-pulse' : ''
            }`}
          >
            {badgeText}
          </span>
        </div>

        {step.preview.private && <PrivateNote ask={step.preview.private} />}
        {about && <McpNote ask={about} />}
        <div className="p-3 bg-obsidian-bg font-mono text-[11.5px] leading-relaxed overflow-x-auto max-h-56 overflow-y-auto">
          {isDiff && step.preview.diff ? (
            <div className="space-y-0.5">
              {step.preview.diff.split('\n').map((ln, idx) => {
                const cls =
                  ln.startsWith('+') && !ln.startsWith('+++')
                    ? 'bg-orchid-emerald/15 text-orchid-emerald'
                    : ln.startsWith('-') && !ln.startsWith('---')
                      ? 'bg-orchid-crimson/15 text-orchid-crimson'
                      : 'text-obsidian-muted';
                return (
                  <div key={idx} className={`px-2 py-0.5 rounded whitespace-pre ${cls}`}>
                    {ln}
                  </div>
                );
              })}
            </div>
          ) : (
            <>
            {step.preview.changes && <SentChanges changes={step.preview.changes} />}
            <pre className="text-obsidian-text whitespace-pre-wrap">
              {step.preview.command
                ? `PS> ${step.preview.command}`
                : step.preview.code ??
                  `${step.preview.note ? `${step.preview.note}

` : ''}${JSON.stringify(about?.args ?? step.preview.args ?? step.args, null, 2)}`}
            </pre>
            </>
          )}
        </div>

        <HookLines hooks={step.hooks} className="px-3.5 py-1.5 border-t border-obsidian-border" />

        {isAwaiting && leavesRunning(step) && (
          <div className="px-3.5 py-2 border-t border-obsidian-border text-[11px] text-obsidian-muted">
            It goes on after the answer ends, until you or the model stop it. Files it writes between answers can't be undone.
          </div>
        )}
        <BackgroundLine step={step} sessionId={sessionId} onToast={onToast} className="border-t border-obsidian-border" />
        {isAwaiting && step.approval_id && step.preview.always_allow && (
          <AlwaysAllowRow
            key={step.approval_id}
            background={leavesRunning(step)}
            suggestion={step.preview.always_allow}
            onAllow={(entry) => onApprove(step.approval_id!, true, { alwaysAllow: entry })}
          />
        )}

        {step.output && !isAwaiting && !isRunning && (
          <div className="px-3 py-2 border-t border-obsidian-border bg-obsidian-bg/60 font-mono text-[11px] text-obsidian-muted max-h-40 overflow-y-auto whitespace-pre-wrap">
            {step.output}
          </div>
        )}
        <McpImages images={step.images} sessionId={sessionId} />

        <div className="px-3.5 py-2 border-t border-obsidian-border flex items-center justify-between gap-2 bg-obsidian-surface">
          <span className="font-mono text-[10.5px] text-obsidian-muted">
            {isAwaiting
              ? step.is_subprocess
                ? 'Runs with your Windows rights in the workspace'
                : isDiff
                  ? 'Exact block patch'
                  : step.preview.note || 'Review before running'
              : isRunning
                ? step.starting ? `Starting ${step.mcp?.server}…` : step.mcp ? `Waiting for ${step.mcp.server}…` : 'Running in the workspace…'
                : 'Finished'}
          </span>
          <div className="flex items-center gap-2">
            {isAwaiting && step.approval_id && (
              <>
                <button
                  type="button"
                  onClick={() => onApprove(step.approval_id!, false)}
                  className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-muted hover:text-obsidian-text transition"
                >
                  {step.preview.private || about ? 'Decline' : 'Reject'}
                </button>
                {about?.remember.includes('tool') && (
                  <button
                    type="button"
                    onClick={() => onApprove(step.approval_id!, true, { inChat: 'tool' })}
                    className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-text transition"
                  >
                    Allow this tool in this chat
                  </button>
                )}
                {(step.preview.private?.remember || []).map((what) => (
                  <button
                    key={what}
                    type="button"
                    onClick={() => onApprove(step.approval_id!, true, { inChat: what })}
                    className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-text transition"
                  >
                    {what === 'folder' ? 'Allow this folder in this chat' : 'Allow in this chat'}
                  </button>
                ))}
                <button
                  type="button"
                  onClick={() => onApprove(step.approval_id!, true)}
                  className="px-3 py-1 rounded-md bg-orchid-blue hover:bg-blue-500 text-xs font-medium text-white flex items-center gap-1.5 transition"
                >
                  {isDiff ? <Check className="w-3.5 h-3.5" /> : <Play className="w-3 h-3" />}
                  <span>{step.preview.private ? 'Allow' : isDiff ? 'Approve Patch' : about ? 'Approve' : 'Run'}</span>
                </button>
              </>
            )}
            {isRunning && (
              <button
                type="button"
                onClick={onCancel}
                className="px-2.5 py-1 rounded-md bg-orchid-crimson/15 hover:bg-orchid-crimson/25 border border-orchid-crimson/40 font-mono text-[11px] text-orchid-crimson transition"
              >
                Cancel
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  const argsPreview = Object.entries(step.args || {})
    .map(([k, v]) => `${k}=${JSON.stringify(v)}`)
    .join(', ');
  const isOk = step.status === 'done';

  return (
    <div className="rounded-lg bg-obsidian-surface border border-obsidian-border overflow-hidden">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="w-full px-3 py-1.5 flex items-center justify-between text-xs hover:bg-obsidian-elevated/40 transition gap-2"
      >
        <span className="flex items-center gap-2 font-mono text-[11.5px] min-w-0">
          {step.status === 'running' ? (
            <Clock className="w-3.5 h-3.5 text-orchid-amber animate-subtle-pulse shrink-0" />
          ) : isOk ? (
            <CircleCheck className="w-3.5 h-3.5 text-orchid-emerald shrink-0" />
          ) : (
            <CircleX className="w-3.5 h-3.5 text-orchid-crimson shrink-0" />
          )}
          {step.name === 'load_skill' ? (
            <span className="text-obsidian-text truncate">
              Skill · {String(step.args.name || '')}
              {step.args.file ? <span className="text-obsidian-muted"> · {String(step.args.file)}</span> : null}
            </span>
          ) : (
            <>
              <span className="text-obsidian-text shrink-0">{title}</span>
              <span className="text-obsidian-muted truncate">({argsPreview})</span>
              {step.allowed_by && (
                <span
                  data-testid="allowed-by"
                  title="Ran without asking because it starts with an entry of Settings → Permissions → Always-allowed commands."
                  className="shrink-0 text-[10px] px-1.5 py-0.5 rounded bg-orchid-emerald/15 text-orchid-emerald border border-orchid-emerald/30"
                >
                  Allowed by your list: <code>{step.allowed_by}</code>
                </span>
              )}
            </>
          )}
        </span>
        <ChevronRight
          className={`w-3.5 h-3.5 text-obsidian-muted shrink-0 transition-transform ${
            open ? 'rotate-90' : ''
          }`}
        />
      </button>
      {open && (
        <div className="px-3 py-2 border-t border-obsidian-border bg-obsidian-bg font-mono text-[11px] text-obsidian-muted overflow-x-auto max-h-56 overflow-y-auto whitespace-pre-wrap">
          {step.output || '(no output)'}
        </div>
      )}
      <BackgroundLine step={step} sessionId={sessionId} onToast={onToast} className="border-t border-obsidian-border" />
      <McpImages images={step.images} sessionId={sessionId} />
      <HookLines hooks={step.hooks} className="px-3 pb-1.5" />
    </div>
  );
}

/** Hooks that ran on a call, or when the chat started or the answer ended
 * (05 §18). What a tool's hooks printed is in its result. */
function HookLines({ hooks, className = '' }: { hooks?: HookRun[]; className?: string }) {
  if (!hooks?.length) return null;
  return (
    <div data-testid="hook-lines" className={`space-y-0.5 font-mono text-[11px] text-obsidian-muted ${className}`}>
      {hooks.map((h, i) => {
        const line = (
          <>
            Hook · {h.name}
            {h.ms > 0 && ` · ${(h.ms / 1000).toFixed(1)}s`}
            {h.state !== 'done' && <span className={h.state === 'blocked' ? 'text-orchid-crimson' : 'text-orchid-amber'}> · {h.state}</span>}
          </>
        );
        return h.output ? (
          <details key={i}>
            <summary className="cursor-pointer hover:text-obsidian-text">{line}</summary>
            <pre className="mt-1 px-3 py-2 rounded-md bg-obsidian-bg border border-obsidian-border whitespace-pre-wrap max-h-56 overflow-y-auto">{h.output}</pre>
          </details>
        ) : (
          <div key={i}>{line}</div>
        );
      })}
    </div>
  );
}

/** Which private files a call would send, and to whom (05 §5.1). */
function PrivateNote({ ask }: { ask: PrivateAsk }) {
  return (
    <div data-testid="private-note" className="px-3.5 py-2 border-b border-obsidian-border bg-orchid-amber/5 text-[11.5px] text-obsidian-text space-y-0.5">
      {ask.files.map((f) => (
        <div key={f.path}>
          <code className="font-mono">{f.path}</code>{' '}
          <span className="text-obsidian-muted">{f.why === 'named' ? 'is named like a secret' : 'is ignored by git'}</span>
        </div>
      ))}
      <div className="text-obsidian-muted">What the call returns goes to {ask.providers.join(' and ')}.</div>
    </div>
  );
}

/** Always allow on a run_command card: an editable entry, saved for the
 * chat's folder before the command runs. A refusal shows under the box and
 * the card keeps waiting (05 §5). */
function AlwaysAllowRow({ suggestion, background, onAllow }: { suggestion: { entry: string; folder: string }; background: boolean; onAllow: (entry: string) => void | Promise<void> }) {
  const [entry, setEntry] = useState(suggestion.entry);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const allow = async () => {
    setBusy(true);
    setError('');
    try {
      await onAllow(entry.trim());
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="px-3.5 py-2 border-t border-obsidian-border bg-obsidian-surface/60 text-[11px]" data-testid="always-allow">
      <div className="flex items-center gap-2">
        <input
          aria-label="Command start to always allow"
          value={entry}
          onChange={(e) => setEntry(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              void allow();
            }
          }}
          className="flex-1 min-w-0 px-2 py-1 rounded-md bg-obsidian-bg border border-obsidian-border font-mono text-[11px] text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
        />
        <button
          type="button"
          disabled={busy || !entry.trim()}
          onClick={() => void allow()}
          className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-text disabled:opacity-50 transition shrink-0"
        >
          Always allow
        </button>
      </div>
      <div className="mt-1 text-obsidian-muted">
        Runs this and later commands that start with it, without asking, in {folderLabel(suggestion.folder)}{background ? ', also when they keep running in the background' : ''}.
      </div>
      {error && <div className="mt-1 text-orchid-crimson" role="alert">{error}</div>}
    </div>
  );
}

export function ChatStream({
  sessionId,
  isEmptyState,
  greeting,
  incognito = false,
  messages,
  streamingMsg,
  streamingActive,
  streamingStartedAt,
  statusMessage,
  flavor,
  thinkAnimation,
  onApproveTool,
  onAnswerQuestion,
  onCancelRun,
  onEditMessage,
  onRegenerate,
  onTurnAction,
  onOpenProviders,
  onFork,
  onRewind,
  onInspectFile,
  onToast,
}: ChatStreamProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickToBottomRef = useRef(true);
  const [showJumpBtn, setShowJumpBtn] = useState(false);
  const [editingIdx, setEditingIdx] = useState<number | null>(null);
  const [editDraft, setEditDraft] = useState('');
  const shownChat = useRef(sessionId);
  shownChat.current = sessionId;
  const submitEdit = async (idx: number, mentions: string[]) => {
    const text = editDraft.trim();
    setEditingIdx(null);
    if ((await onEditMessage(idx, text, mentions)) || shownChat.current !== sessionId) return;
    setEditDraft(text);
    setEditingIdx(idx);
  };

  const allMessages = streamingMsg ? [...messages, streamingMsg] : messages;

  // Re-stick when a new user message is appended or session switches
  useEffect(() => {
    stickToBottomRef.current = true;
    setShowJumpBtn(false);
    setEditingIdx(null);
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [sessionId, messages.length]);

  // Follow stream ONLY if user hasn't scrolled up
  useEffect(() => {
    if (!stickToBottomRef.current) return;
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [streamingMsg?.content, streamingMsg?.thinking, streamingMsg?.steps?.length]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    stickToBottomRef.current = nearBottom;
    setShowJumpBtn(!nearBottom);
  };

  const jumpToBottom = () => {
    const el = scrollRef.current;
    if (!el) return;
    stickToBottomRef.current = true;
    setShowJumpBtn(false);
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  };

  const handleCopy = (val: string) => {
    navigator.clipboard?.writeText(val).catch(() => {});
    onToast('Copied to clipboard');
  };

  return (
    <>
      <div
        className={`pointer-events-none absolute inset-0 transition-opacity duration-500 ${
          isEmptyState ? 'opacity-100' : 'opacity-0'
        }`}
        style={{
          background:
            'radial-gradient(circle at 50% 42%, rgba(59, 130, 246, 0.14) 0%, rgba(59, 130, 246, 0.085) 14%, rgba(59, 130, 246, 0.042) 28%, rgba(59, 130, 246, 0.016) 44%, rgba(59, 130, 246, 0.004) 58%, rgba(13, 15, 18, 0) 74%)',
        }}
      >
        <div className="ambient-noise absolute inset-0 opacity-[0.03] mix-blend-overlay" />
      </div>

      {isEmptyState ? (
        <div className="relative z-10 w-full flex flex-col items-center px-4 py-6 text-center select-none cursor-default">
          <OrchidIcon className="mb-4 w-14 h-14 text-orchid-blue drop-shadow-[0_0_20px_rgba(59,130,246,0.35)]" />
          <h1 className="w-full max-w-xl mx-auto text-center text-xl sm:text-2xl font-medium tracking-tight text-obsidian-text text-balance">
            {greeting}
          </h1>
          {incognito && (
            <p data-testid="incognito-note" className="mt-3 w-full max-w-md mx-auto text-xs leading-relaxed text-obsidian-muted text-balance">
              Deleted from this PC when you close it or quit Orchid. Not in search, no recap. A cloud provider or MCP server still receives what is sent to it.
            </p>
          )}
        </div>
      ) : (
        <div className="relative z-10 flex-1 min-h-0 flex flex-col">
          <div
            ref={scrollRef}
            onScroll={handleScroll}
            className="flex-1 overflow-y-auto px-4 py-6 select-text"
          >
            <div className="max-w-3xl mx-auto space-y-6">
              {allMessages.map((msg, idx) => {
                const isCurrentStream =
                  streamingActive && streamingMsg && idx === allMessages.length - 1;
                const isLastSaved = !isCurrentStream && idx === messages.length - 1;

                if (msg.role === 'user') {
                  const imgMentions = (msg.mentions || []).filter((m) => IMAGE_EXT_RE.test(m));
                  const otherMentions = (msg.mentions || []).filter((m) => !IMAGE_EXT_RE.test(m));
                  const isEditing = editingIdx === idx;

                  return (
                    <div key={msg.id} title={msg.at ? new Date(msg.at).toLocaleString() : undefined} className="group flex flex-col items-end gap-1.5 [content-visibility:auto] [contain-intrinsic-size:auto_60px]">
                      {imgMentions.length > 0 && sessionId && (
                        <div className="flex items-center gap-2 flex-wrap justify-end">
                          {imgMentions.map((imgName) => (
                            <button
                              key={imgName}
                              type="button"
                              onClick={() => onInspectFile(imgName)}
                              title={imgName}
                              className="rounded-lg overflow-hidden border border-obsidian-border hover:border-orchid-blue/60 bg-obsidian-surface transition"
                            >
                              <img
                                src={`/api/sessions/${encodeURIComponent(sessionId)}/files/${imgName.split('/').map(encodeURIComponent).join('/')}?raw=true`}
                                alt={imgName}
                                className="h-28 max-w-44 object-cover"
                              />
                            </button>
                          ))}
                        </div>
                      )}

                      {otherMentions.length > 0 && (
                        <div className="flex items-center gap-1.5 flex-wrap justify-end">
                          {otherMentions.map((m) => (
                            <span
                              key={m}
                              className="px-2 py-0.5 rounded bg-obsidian-surface border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted"
                            >
                              {/* A skill sent with /name shows as it was typed. */}
                              <span className="text-orchid-blue">{m.startsWith('skill:') ? '/' : '@'}</span>
                              {m.startsWith('skill:') ? m.slice(6) : m}
                            </span>
                          ))}
                        </div>
                      )}

                      {isEditing ? (
                        <div className="w-full max-w-[88%] rounded-xl bg-obsidian-elevated border border-orchid-blue/60 p-2.5 space-y-2">
                          <textarea
                            autoFocus
                            rows={3}
                            value={editDraft}
                            onChange={(e) => setEditDraft(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' && !e.shiftKey) {
                                e.preventDefault();
                                void submitEdit(idx, msg.mentions || []);
                              } else if (e.key === 'Escape') {
                                setEditingIdx(null);
                              }
                            }}
                            className="w-full bg-obsidian-bg border border-obsidian-border rounded-lg p-2 text-[13px] text-obsidian-text focus:outline-none focus:border-orchid-blue resize-y"
                          />
                          <div className="flex justify-end gap-1.5">
                            <button
                              type="button"
                              onClick={() => setEditingIdx(null)}
                              className="px-2.5 py-1 rounded-md bg-obsidian-surface border border-obsidian-border text-xs text-obsidian-muted hover:text-obsidian-text"
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              onClick={() => void submitEdit(idx, msg.mentions || [])}
                              className="px-2.5 py-1 rounded-md bg-orchid-blue hover:bg-blue-500 text-xs font-medium text-white"
                            >
                              Save &amp; Resend
                            </button>
                          </div>
                        </div>
                      ) : (
                        <>
                          <div className="max-w-[88%] min-w-0 overflow-hidden rounded-xl rounded-tr-sm bg-obsidian-elevated border border-obsidian-border px-4 py-2.5 text-[13.5px] leading-relaxed text-obsidian-text">
                            <MarkdownView text={msg.content} hardBreaks />
                          </div>
                          {!streamingActive && (
                            <div className="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity select-none">
                              <button
                                type="button"
                                onClick={() => handleCopy(msg.content)}
                                title="Copy message"
                                className="p-1 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                              >
                                <Copy className="w-3 h-3" />
                              </button>
                              <button
                                type="button"
                                onClick={() => {
                                  setEditingIdx(idx);
                                  setEditDraft(msg.content);
                                }}
                                title="Edit & resend from here"
                                className="p-1 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                              >
                                <Pencil className="w-3 h-3" />
                              </button>
                              <button
                                type="button"
                                onClick={() => onFork(idx)}
                                title="Fork: a new chat from here, with the files as they were"
                                className="p-1 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                              >
                                <GitFork className="w-3 h-3" />
                              </button>
                              {!isLastSaved && (
                                <button
                                  type="button"
                                  onClick={() => onRewind(idx)}
                                  title="Rewind chat to this message"
                                  className="p-1 rounded text-obsidian-muted hover:text-orchid-amber hover:bg-obsidian-surface transition"
                                >
                                  <Undo2 className="w-3 h-3" />
                                </button>
                              )}
                            </div>
                          )}
                        </>
                      )}
                    </div>
                  );
                }

                // The live line's phase, from per-round counters (reset at
                // each round), so later rounds after a tool read right too.
                const thinkTok = msg.think_tokens || 0;
                const writeTok = msg.content_tokens || 0;
                const starting = msg.rounds?.flatMap((r) => r.steps).find((st) => st.status === 'running' && st.starting)?.mcp?.server;
                const live: LivePhase | null = !isCurrentStream
                  ? null
                  : msg.hook_running
                  ? { phase: `Hook: ${msg.hook_running}` }
                  : starting
                  ? { phase: `Starting ${starting}…` }
                  : msg.reading
                    ? { phase: 'Reading', done: msg.reading.done, total: msg.reading.total }
                    : writeTok > 0
                      ? { phase: 'Writing', done: writeTok, total: msg.round_limits?.max_tokens || null }
                      : thinkTok > 0
                        ? { phase: 'Thinking', done: thinkTok, total: msg.round_limits?.thinking_budget ?? null }
                        : statusMessage
                          ? { phase: statusMessage }
                          : {};

                return (
                  <div key={msg.id} title={msg.at ? new Date(msg.at).toLocaleString() : undefined} className="group space-y-3 [content-visibility:auto] [contain-intrinsic-size:auto_160px]">
                    <ThinkBlock
                      thinking={msg.thinking || ''}
                      durationS={msg.think_duration_s}
                      live={live}
                      startedAt={streamingStartedAt}
                      flavor={flavor}
                      thinkAnimation={thinkAnimation}
                    />

                    <HookLines hooks={msg.hooks?.filter((h) => h.event === 'chat_start')} />

                    {/* Rounds in model order: each round's text, then its tool calls. */}
                    {(msg.rounds && msg.rounds.length > 0
                      ? msg.rounds
                      : [{ thinking: '', content: msg.content, steps: msg.steps || [] }]
                    ).map((round, ri) => (
                      <div key={ri} className="space-y-3">
                        {round.content && <MarkdownView text={round.content} />}
                        {round.loop && (
                          <div
                            className="inline-flex items-center gap-1.5 font-mono text-[11px] text-orchid-amber/90"
                            title="The loop guard stopped the model here; the repeated text is collapsed."
                          >
                            ⟳ {round.loop.repeats > 0 ? `repeated ×${round.loop.repeats}` : 'repeating'}
                            {round.loop.channel === 'thinking' ? ' (in thinking)' : ''}
                          </div>
                        )}
                        {round.steps.length > 0 && (
                          <div className="space-y-1.5">
                            {round.steps.map((st) =>
                              st.name === 'delegate' && st.status !== 'awaiting' ? (
                                <div key={st.call_id}>
                                  <SubAgentCard step={st} sessionId={sessionId} />
                                  <HookLines hooks={st.hooks} className="px-3 pt-1" />
                                </div>
                              ) : st.name === 'ask_user' ? (
                                <div key={st.call_id}>
                                  <QuestionCard step={st} onAnswer={onAnswerQuestion} />
                                  <HookLines hooks={st.hooks} className="px-3 pt-1" />
                                </div>
                              ) : (
                                <ToolStepCard
                                  key={st.call_id}
                                  step={st}
                                  sessionId={sessionId}
                                  onApprove={onApproveTool}
                                  onCancel={onCancelRun}
                                  onToast={onToast}
                                />
                              )
                            )}
                          </div>
                        )}
                      </div>
                    ))}

                    <HookLines hooks={msg.hooks?.filter((h) => h.event === 'turn_end')} />

                    {msg.error && (
                      <div className="px-3 py-2 rounded-lg bg-orchid-crimson/10 border border-orchid-crimson/35 font-mono text-[11px] text-orchid-crimson space-y-2">
                        <div>
                          {ERROR_TITLE[msg.error_code || ''] || 'Stream interrupted'}: {msg.error}
                        </div>
                        {RECOVERABLE.has(msg.error_code || '') && !streamingActive && (
                          <div className="flex items-center gap-1.5 font-sans">
                            <button
                              type="button"
                              onClick={() => onRegenerate(idx)}
                              className="px-2 py-0.5 rounded-md border border-obsidian-border bg-obsidian-surface hover:bg-obsidian-elevated text-obsidian-text text-[11px] transition"
                            >
                              Retry
                            </button>
                            {msg.error_code === 'context_full' ? (
                              <button
                                type="button"
                                onClick={async () => {
                                  // Summarize older messages, then ask again (Phase 7.7).
                                  if (await onTurnAction('compact')) onRegenerate(idx);
                                }}
                                className="px-2 py-0.5 rounded-md border border-obsidian-border bg-obsidian-surface hover:bg-obsidian-elevated text-obsidian-text text-[11px] transition"
                              >
                                Compact &amp; retry
                              </button>
                            ) : (
                              <>
                                <button
                                  type="button"
                                  onClick={onOpenProviders}
                                  className="px-2 py-0.5 rounded-md border border-obsidian-border bg-obsidian-surface hover:bg-obsidian-elevated text-obsidian-text text-[11px] transition"
                                >
                                  {msg.error_code === 'offline' ? 'Go online' : 'Open Providers'}
                                </button>
                                <span className="text-obsidian-muted">or switch model in the composer</span>
                              </>
                            )}
                          </div>
                        )}
                      </div>
                    )}

                    {!isCurrentStream && (
                      <div className="flex items-center justify-between gap-2 pt-0.5 flex-wrap">
                        <div className="font-mono text-[11px] text-obsidian-muted/80">
                          {msg.telemetry && (msg.telemetry.completion_tokens || 0) > 0 && (
                            <>
                              {msg.telemetry.tok_per_sec ?? 0} tok/s ·{' '}
                              {msg.telemetry.completion_tokens} out ·{' '}
                              {msg.telemetry.total_ctx ?? 0} ctx ·{' '}
                              <span className="text-orchid-emerald/90">
                                {msg.telemetry.cache_hit_pct ?? 0}% cached
                              </span>{' '}
                              · {msg.telemetry.model_id}
                            </>
                          )}
                          {msg.stopped && !msg.error && STOP_LABEL[msg.stop_reason || ''] && (
                            <span className="text-orchid-amber ml-2">· {STOP_LABEL[msg.stop_reason || '']}</span>
                          )}
                          {!streamingActive && idx === messages.length - 1 && STOP_ACTION[msg.stop_reason || ''] && (
                            <button
                              type="button"
                              onClick={() => onTurnAction(STOP_ACTION[msg.stop_reason || ''].mode)}
                              className="ml-2 px-2 py-0.5 rounded-md border border-obsidian-border bg-obsidian-surface hover:bg-obsidian-elevated text-obsidian-text text-[11px] transition"
                            >
                              {STOP_ACTION[msg.stop_reason || ''].label}
                            </button>
                          )}
                        </div>

                        {!streamingActive && (
                          <div className="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity select-none">
                            {msg.content && (
                              <button
                                type="button"
                                onClick={() => handleCopy(msg.content)}
                                title="Copy response"
                                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                              >
                                <Copy className="w-3 h-3" />
                                <span>Copy</span>
                              </button>
                            )}
                            <button
                              type="button"
                              onClick={() => onRegenerate(idx)}
                              title="Regenerate response"
                              className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                            >
                              <RotateCcw className="w-3 h-3" />
                              <span>Regen</span>
                            </button>
                            <button
                              type="button"
                              onClick={() => onFork(idx)}
                              title="Fork: a new chat up to this answer, with the files as they were"
                              className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-surface transition"
                            >
                              <GitFork className="w-3 h-3" />
                              <span>Fork</span>
                            </button>
                            {!isLastSaved && (
                              <button
                                type="button"
                                onClick={() => onRewind(idx)}
                                title="Rewind conversation here"
                                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded font-mono text-[10.5px] text-obsidian-muted hover:text-orchid-amber hover:bg-obsidian-surface transition"
                              >
                                <Undo2 className="w-3 h-3" />
                                <span>Rewind</span>
                              </button>
                            )}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          {showJumpBtn && (
            <button
              type="button"
              onClick={jumpToBottom}
              title="Jump to bottom"
              className="absolute bottom-3 left-1/2 -translate-x-1/2 z-20 px-3 py-1 rounded-full bg-obsidian-elevated/95 hover:bg-obsidian-surface border border-white/10 shadow-lg font-mono text-[11px] text-obsidian-text flex items-center gap-1.5 transition"
            >
              <ArrowDown className="w-3 h-3 text-orchid-blue" />
              <span>Latest</span>
            </button>
          )}
        </div>
      )}
    </>
  );
}
