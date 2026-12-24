// API v2 wire types (spec 06). Components use the view types in ./types; the
// adapter in ./adapter converts between the two.
import type { HookRun, PermissionLevel, SamplersConfig } from './types';

export type StopReason =
  | 'done'
  | 'user'
  | 'error'
  | 'loop_guard'
  | 'max_rounds'
  | 'max_tokens'
  | 'thinking_budget'
  | 'permission_revoked'
  | 'context_full';

/** What a turn does with the conversation (spec 06 §2). */
export type TurnMode = 'normal' | 'continue' | 'retry_anti_repeat';
/** Client-side actions offered after a stop: a turn mode, or compact first. */
export type TurnAction = TurnMode | 'compact_continue' | 'compact';

export type ToolStatusWire =
  | 'blocked'
  | 'declined'
  | 'cancelled'
  | 'running'
  | 'done'
  | 'error'
  | 'timeout';

export interface SessionMetaWire {
  schema: number;
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  pending_folder_rename: string | null;
  model: { provider: string; model_id: string; ctx: number; effort: string; vision: boolean | null };
  generation: { mode: 'model_default' | 'custom'; custom: SamplersConfig | null };
  preset: string;
  permissions: Record<string, PermissionLevel>;
  plan_mode: boolean;
  cloud_confirmed?: boolean;
  workspace?: { linked_folder: string | null; access: 'read' | 'read_write'; rules_file: string | null };
  about_me: { enabled: boolean; snapshot: string | null };
  compaction: { summary: string; through_message_id: string | null };
  usage: { context_tokens: number };
  title_is_provisional: boolean;
  incognito?: boolean;
}

export interface ToolCallWire {
  call_id: string;
  name: string;
  args: Record<string, unknown>;
  status: ToolStatusWire;
  output: string;
  exit_code: number | null;
  artifacts_changed?: boolean;
  agent_id?: string;
  agent_rounds?: number;
  allowed_by?: string;
  hooks?: HookRun[];
  process?: { id: string; command: string; state: string };
  mcp?: { server_id: string; server: string; tool: string };
  images?: string[];
}

export interface RoundWire {
  thinking: string;
  think_ms: number;
  content: string;
  tool_calls: ToolCallWire[];
  /** Set when the loop guard stopped this round. */
  loop_guard?: { channel: 'thinking' | 'content'; sample: string; repeats: number };
}

export type MessageRecordWire =
  | { type: 'user'; id: string; at: string; text: string; mentions: string[] }
  | {
      type: 'assistant';
      id: string;
      at: string;
      turn_id: string;
      model: { provider: string; model_id: string };
      rounds: RoundWire[];
      stop_reason: StopReason;
      error: string | null;
      error_code?: string;
      telemetry: Record<string, unknown>;
      migrated?: boolean;
      continues?: string;
      hooks?: HookRun[];
    }
  | { type: 'marker'; id: string; at: string; kind: string; through_message_id: string | null };

/** A turn that is still running, with all it has said (06 §3). */
export interface TurnSoFar {
  turn_id: string;
  /** The last event that is in here, or came before it. */
  seq: number;
  /** Now, by the clock of the events. */
  at: string;
  events: BusEvent[];
}

export interface BusEvent {
  seq: number;
  at: string;
  type: string;
  session_id?: string;
  turn_id?: string;
  data: Record<string, unknown>;
}
