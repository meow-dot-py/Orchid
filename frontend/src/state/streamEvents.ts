import { toolStep } from '../api/adapter';
import type { ChatMessage, DisplayRound, HookRun, ToolStep } from '../api/types';
import type { BusEvent, ToolCallWire } from '../api/wire';

/** Empty assistant draft for a turn that just started. */
export function emptyDraft(turnId: string): ChatMessage {
  return { id: `live_${turnId}`, role: 'assistant', content: '', thinking: '', steps: [], rounds: [] };
}

function withRound(m: ChatMessage, idx: number, fn: (r: DisplayRound) => DisplayRound): ChatMessage {
  const rounds = [...(m.rounds || [])];
  while (rounds.length <= idx) rounds.push({ thinking: '', content: '', steps: [] });
  rounds[idx] = fn(rounds[idx]);
  return {
    ...m,
    rounds,
    // Flat fields kept for components that read them during streaming.
    content: rounds[rounds.length - 1].content,
    thinking: rounds.map((r) => r.thinking).filter(Boolean).join('\n\n'),
    steps: rounds.flatMap((r) => r.steps),
  };
}

type AgentState = NonNullable<ToolStep['agent']>;

/** Update the live sub-agent state of whichever step carries `agentId`. */
function withAgent(m: ChatMessage, agentId: string, fn: (a: AgentState) => AgentState): ChatMessage {
  const rounds = (m.rounds || []).map((r) => ({
    ...r,
    steps: r.steps.map((s) => (s.agent && s.agent.id === agentId ? { ...s, agent: fn(s.agent) } : s)),
  }));
  return { ...m, rounds, steps: rounds.flatMap((r) => r.steps) };
}

/** Replace an existing step (any round) by call id; no-op if absent. */
function replaceStep(m: ChatMessage, callId: string, step: ToolStep): ChatMessage {
  const rounds = (m.rounds || []).map((r) => ({
    ...r,
    steps: r.steps.map((s) => (s.call_id === callId && s.name !== 'delegate' ? { ...s, ...step } : s)),
  }));
  return { ...m, rounds, steps: rounds.flatMap((r) => r.steps) };
}

function upsertStep(steps: ToolStep[], step: ToolStep): ToolStep[] {
  const i = steps.findIndex((s) => s.call_id === step.call_id);
  if (i < 0) return [...steps, step];
  const next = [...steps];
  next[i] = { ...next[i], ...step };
  return next;
}

/**
 * Pure reducer: applies one `turn.*` bus event (spec 06 §3) to the live
 * assistant draft. Other events return the draft unchanged. `clock` says when
 * something was, on this PC's clock: now, unless the event is an old one.
 */
export function applyTurnEvent(m: ChatMessage, ev: BusEvent, clock: (at: string) => number = () => Date.now()): ChatMessage {
  const d = ev.data;
  const round = typeof d.round === 'number' ? d.round : 0;
  switch (ev.type) {
    case 'turn.round_started':
      return {
        ...withRound(m, round, (r) => r),
        think_tokens: 0,
        content_tokens: 0,
        reading: null,
        // Thinking time so far carries over; this round starts its own clock.
        think_done_s: m.think_duration_s || 0,
        think_round_start: undefined,
        round_limits: {
          max_tokens: d.max_tokens == null ? null : Number(d.max_tokens),
          thinking_budget: d.thinking_budget == null ? null : Number(d.thinking_budget),
        },
      };
    case 'turn.prompt_progress': {
      const total = Number(d.total || 0);
      const done = Math.min(total, Number(d.cached || 0) + Number(d.processed || 0));
      return { ...m, reading: total > 0 && done < total ? { done, total } : null };
    }
    case 'turn.delta': {
      const text = String(d.text || '');
      const next = withRound(m, round, (r) =>
        d.channel === 'thinking' ? { ...r, thinking: r.thinking + text } : { ...r, content: r.content + text }
      );
      // llama.cpp streams one token per delta: count them for the status line.
      // A turn joined halfway has many in one piece: how many, and since when.
      const tokens = Number(d.n ?? 1);
      // Live thinking time (the saved message replaces it): first to latest
      // thinking token of each round, added up.
      if (d.channel === 'thinking') {
        const now = clock(ev.at);
        const start = m.think_round_start ?? clock(String(d.from ?? ev.at));
        return {
          ...next,
          reading: null,
          think_tokens: (m.think_tokens || 0) + tokens,
          think_round_start: start,
          think_duration_s: (m.think_done_s || 0) + (now - start) / 1000,
        };
      }
      return { ...next, reading: null, content_tokens: (m.content_tokens || 0) + tokens };
    }
    case 'turn.approval_required':
      return withRound(m, round, (r) => ({
        ...r,
        steps: upsertStep(r.steps, {
          type: 'tool',
          call_id: String(d.call_id),
          name: String(d.name),
          args: (d.args as Record<string, unknown>) || {},
          status: 'awaiting',
          output: '',
          approval_id: String(d.approval_id),
          preview: d.preview as ToolStep['preview'],
          is_subprocess: Boolean(d.is_subprocess),
          ...(d.mcp ? { mcp: d.mcp as ToolStep['mcp'] } : {}),
        }),
      }));
    case 'turn.question':
      return withRound(m, round, (r) => ({
        ...r,
        steps: upsertStep(r.steps, {
          type: 'tool',
          call_id: String(d.call_id),
          name: 'ask_user',
          args: { questions: d.questions },
          status: 'awaiting',
          output: '',
          question_id: String(d.question_id),
          questions: d.questions as ToolStep['questions'],
        }),
      }));
    case 'turn.tool_running':
      return withRound(m, round, (r) => ({
        ...r,
        steps: upsertStep(r.steps, {
          type: 'tool',
          call_id: String(d.call_id),
          name: String(d.name),
          args: (d.args as Record<string, unknown>) || {},
          status: 'running',
          output: '',
          started_at: clock(ev.at),
          ...(d.allowed_by ? { allowed_by: String(d.allowed_by) } : {}),
          ...(d.mcp ? { mcp: d.mcp as ToolStep['mcp'], starting: Boolean(d.starting) } : {}),
        }),
      }));
    // Sub-agent progress (05 §13), attached to its delegate call.
    case 'agent.started':
      return withRound(m, round, (r) => ({
        ...r,
        steps: upsertStep(r.steps, {
          type: 'tool',
          call_id: String(d.call_id),
          name: 'delegate',
          args: { model_id: d.model_id, task: d.task, effort: d.effort },
          status: 'running',
          output: '',
          agent: {
            id: String(d.agent_id),
            model_id: String(d.model_id),
            provider: String(d.provider || ''),
            effort: String(d.effort || ''),
            task: String(d.task || ''),
            status: 'starting…',
            text: '',
            changes: d.changes as NonNullable<ToolStep['agent']>['changes'],
          },
        }),
      }));
    case 'agent.tool_result':
      // A sub-agent tool that needed approval shows as a card: settle it.
      return withAgent(
        replaceStep(m, (d.call as ToolCallWire).call_id, toolStep(d.call as ToolCallWire)),
        String(d.agent_id),
        (a) => ({ ...a, status: `used ${(d.call as ToolCallWire).name}` })
      );
    case 'agent.delta':
    case 'agent.prompt_progress':
    case 'agent.finished':
      return withAgent(m, String(d.agent_id), (a) => {
        if (ev.type === 'agent.finished') {
          return {
            ...a,
            finished: true,
            status: String(d.stop_reason || 'done'),
            rounds_used: typeof d.rounds_used === 'number' ? d.rounds_used : a.rounds_used,
            files_opened: Array.isArray(d.files_opened) ? (d.files_opened as string[]) : a.files_opened,
          };
        }
        if (ev.type === 'agent.prompt_progress') return { ...a, status: 'reading prompt…' };
        if (ev.type === 'agent.tool_result') {
          const call = d.call as { name?: string } | undefined;
          return { ...a, status: `used ${call?.name || 'a tool'}` };
        }
        return d.channel === 'content'
          ? { ...a, status: 'answering…', text: a.text + String(d.text || '') }
          : { ...a, status: 'thinking…' };
      });
    // The user's hooks (05 §18): the one running is the status line; those of
    // a tool come with its result.
    case 'turn.hook': {
      const { state, name } = d as { state: string; name: string };
      if (d.agent_id) return withAgent(m, String(d.agent_id), (a) => ({ ...a, status: state === 'running' ? `Hook: ${name}` : a.status }));
      if (state === 'running') return { ...m, hook_running: name };
      const next = { ...m, hook_running: null };
      return d.call_id ? next : { ...next, hooks: [...(m.hooks || []), d as unknown as HookRun] };
    }
    case 'turn.tool_result':
      return withRound(m, round, (r) => ({ ...r, steps: upsertStep(r.steps, toolStep(d.call as ToolCallWire)) }));
    default:
      return m;
  }
}

/** Optimistic: a card the user just answered stops waiting. */
export function applyQuestionAnswer(m: ChatMessage, questionId: string): ChatMessage {
  const mark = (s: ToolStep): ToolStep => (s.question_id === questionId ? { ...s, status: 'running' } : s);
  return { ...m, steps: (m.steps || []).map(mark), rounds: (m.rounds || []).map((r) => ({ ...r, steps: r.steps.map(mark) })) };
}

/** Optimistic local status for a step the user just approved or declined. */
export function applyApproval(m: ChatMessage, approvalId: string, approved: boolean): ChatMessage {
  const mark = (s: ToolStep): ToolStep =>
    s.approval_id === approvalId
      ? { ...s, status: approved ? (s.is_subprocess ? 'running' : 'done') : 'declined' }
      : s;
  return {
    ...m,
    steps: (m.steps || []).map(mark),
    rounds: (m.rounds || []).map((r) => ({ ...r, steps: r.steps.map(mark) })),
  };
}
