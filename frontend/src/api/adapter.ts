// Converts API v2 wire shapes into the view shapes components use, and view
// patches back into v2 patches. Phase 7 (UX polish) replaces the views with v2 types.
import type { ChatMessage, DisplayRound, SessionDetail, ToolStep } from './types';
import type { MessageRecordWire, RoundWire, SessionMetaWire, ToolCallWire } from './wire';

export function toolStep(c: ToolCallWire): ToolStep {
  return {
    type: 'tool',
    call_id: c.call_id,
    name: c.name,
    args: c.args || {},
    status: c.status,
    output: c.output,
    artifacts_changed: c.artifacts_changed,
    agent_id: c.agent_id,
    agent_rounds: c.agent_rounds,
    allowed_by: c.allowed_by,
    hooks: c.hooks,
    process: c.process,
    mcp: c.mcp,
    images: c.images,
    starting: false,
  };
}

/** Keep text up to the end of the first copy of a repeated sample. */
function collapseRepeat(text: string, sample: string): string {
  const i = sample ? text.indexOf(sample) : -1;
  return i >= 0 ? text.slice(0, i + sample.length) : text;
}

export function displayRound(r: RoundWire): DisplayRound {
  const lg = r.loop_guard;
  let thinking = r.thinking || '';
  let content = r.content || '';
  if (lg?.channel === 'thinking') thinking = collapseRepeat(thinking, lg.sample);
  if (lg?.channel === 'content') content = collapseRepeat(content, lg.sample);
  return {
    thinking,
    content,
    steps: (r.tool_calls || []).map(toolStep),
    loop: lg ? { channel: lg.channel, repeats: lg.repeats } : undefined,
  };
}

/** Saved record -> chat bubble. Markers are not displayed. */
export function recordToMessage(r: MessageRecordWire): ChatMessage | null {
  if (r.type === 'user') {
    return { id: r.id, role: 'user', content: r.text, mentions: r.mentions, at: r.at };
  }
  if (r.type !== 'assistant') return null;
  const rounds = r.rounds.map(displayRound);
  return {
    id: r.id,
    at: r.at,
    role: 'assistant',
    content: rounds.length ? rounds[rounds.length - 1].content : '',
    thinking: rounds.map((x) => x.thinking).filter(Boolean).join('\n\n'),
    think_duration_s: Math.round(r.rounds.reduce((a, x) => a + (x.think_ms || 0), 0) / 100) / 10,
    steps: rounds.flatMap((x) => x.steps),
    rounds,
    telemetry: r.telemetry as ChatMessage['telemetry'],
    stopped: r.stop_reason !== 'done',
    stop_reason: r.stop_reason,
    error: r.error ?? undefined,
    error_code: r.error_code,
    hooks: r.hooks,
  };
}

export function toView(meta: SessionMetaWire, records: MessageRecordWire[]): SessionDetail {
  return {
    id: meta.id,
    title: meta.title,
    title_is_provisional: meta.title_is_provisional,
    provider: meta.model.provider,
    created_at: meta.created_at,
    updated_at: meta.updated_at,
    preset: meta.preset,
    model_id: meta.model.model_id,
    ctx: meta.model.ctx,
    effort: meta.model.effort,
    vision: meta.model.vision,
    plan_mode: meta.plan_mode,
    cloud_confirmed: meta.cloud_confirmed ?? false,
    incognito: meta.incognito ?? false,
    workspace: meta.workspace ? { linked_folder: meta.workspace.linked_folder, access: meta.workspace.access } : undefined,
    memory_enabled: meta.about_me.enabled,
    memory_snapshot: meta.about_me.snapshot,
    samplers: meta.generation.custom ?? ({} as SessionDetail['samplers']),
    custom_samplers: meta.generation.mode === 'custom',
    permissions: meta.permissions,
    compacted_summary: meta.compaction.summary,
    used_tokens: meta.usage.context_tokens,
    messages: records.map(recordToMessage).filter((m): m is ChatMessage => m !== null),
  };
}

/** Same session with new metadata, keeping the messages already shown. */
export function withMeta(view: SessionDetail, meta: SessionMetaWire): SessionDetail {
  return { ...toView(meta, []), messages: view.messages };
}

/** View patch (flat legacy keys) -> v2 PATCH body. */
export function toPatch(p: Partial<SessionDetail>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const model: Record<string, unknown> = {};
  if (p.title !== undefined) out.title = p.title;
  if (p.preset !== undefined) out.preset = p.preset;
  if (p.plan_mode !== undefined) out.plan_mode = p.plan_mode;
  if (p.cloud_confirmed !== undefined) out.cloud_confirmed = p.cloud_confirmed;
  if (p.permissions !== undefined) out.permissions = p.permissions;
  if (p.model_id !== undefined) model.model_id = p.model_id;
  if (p.ctx !== undefined) model.ctx = p.ctx;
  if (p.effort !== undefined) model.effort = p.effort;
  if (p.vision !== undefined) model.vision = p.vision;
  if (Object.keys(model).length) out.model = model;
  if (p.memory_enabled !== undefined) out.about_me = { enabled: p.memory_enabled };
  if (p.custom_samplers === true && p.samplers) {
    out.generation = { mode: 'custom', custom: p.samplers };
  } else if (p.custom_samplers === false) {
    out.generation = { mode: 'model_default', custom: null };
  }
  return out;
}
