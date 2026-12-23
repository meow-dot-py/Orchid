export type PermissionLevel = 'off' | 'ask' | 'auto';
export type EffortLevel = string;

export interface AppConfig {
  offline: boolean;
  notifications: boolean;
  confirm_cloud: boolean;
  host: string;
  port: number;
  llama_port: number;
  llama_server_path: string;
  engine: string;
  engine_device: string;
  /** Let llama.cpp fit models to memory (decision 0033). */
  engine_fit: boolean;
  /** When a local projector loads unless the model says (04-inference §2.4). */
  vision_load_default: 'always' | 'when_needed';
  engine_preference: string[];
  models_dir: string;
  default_model_id: string;
  /** Marked for the model as the preferred reviewer (05 §14); empty = it picks. */
  reviewer_model_id?: string;
  auto_load_on_startup: boolean;
  about_me_default: boolean;
  auto_title: boolean;
  sessions_dir: string;
  think_animation: 'pulse' | 'spin';
  thinking_budget_field: string;
  effort_fallback?: 'nearest' | 'default';
  skills_from?: { path: string; on: boolean }[];
  skills_in_linked_folder?: boolean;
  skills_off?: string[];
  /** Command starts run without asking on `ask`, each for a folder (05 §5). */
  always_allowed_commands?: AllowedCommand[];
  omit_max_tokens_when_auto?: boolean;
  anthropic_default_max_output?: number;
  local_request_extra: Record<string, unknown>;
  reasoning_budget_message: string;
  tailscale_host: string;
  auth_token: string;
  idle_unload_minutes: number;
  python_path?: string;
  permission_defaults: Record<string, PermissionLevel>;
  session_defaults: { title: string; preset: string; ctx: number };
  limits?: { queue_max_per_chat?: number } & Record<string, number | undefined>;
  guards?: AgentGuards;
  /** The user's terminals (05-agent §21). */
  terminal?: { shell: ShellChoice };
}

/** Turn-loop guards the user can turn off or tune (05-agent §14). */
export interface AgentGuards {
  loop_guard: boolean;
  loop_span_chars: number | null;
  loop_repeats: number | null;
  repeat_call_block: boolean;
  output_cleanup: boolean;
  /** Installs and downloads ask even on auto (05-agent §5). */
  ask_on_installs: boolean;
  /** Private files ask before a cloud model sees them (05-agent §5.1). */
  ask_on_private_files: boolean;
  /** Rewrite github.com /blob/ and /raw/ links to raw.githubusercontent.com (05-agent §9, §14). */
  fetch_github_raw: boolean;
  /** Strip reasoning / think blocks from history sent back to models (05-agent §3, §14). */
  strip_thinking_history: boolean;
}

/** Opt-in downloads (04-inference §2.5). */
export interface DownloadFile {
  name: string;
  size: number;
  done: number;
  sha256?: string | null;
}
export interface DownloadItem {
  id: string;
  kind: 'engine' | 'model';
  label: string;
  files: DownloadFile[];
  state: 'queued' | 'running' | 'paused' | 'failed' | 'done';
  error?: string | null;
  verified?: 'sha256' | 'size' | null;
  /** Live, from download.progress. */
  bytes_per_s?: number;
  live_done?: number;
}
export interface EngineReleaseRow {
  row: number;
  gpu: string;
  backend: string;
  suggested: boolean;
  asset: string;
  companion?: string | null;
  size: number;
  folder: string;
}
export interface HubFile {
  name: string;
  size: number;
  shards: number;
  quant?: string | null;
  mmproj: boolean;
}
export interface CatalogModel {
  label: string;
  repo: string;
  quant: string;
  note?: string;
}
export interface CatalogTier {
  vram_mb: number;
  label: string;
  models: CatalogModel[];
}

/** One agent setting's allowed values, from `GET /config/agent`. */
export interface AgentRange {
  field: string;
  min: number;
  max: number;
  /** What 0 means ("no limit", "off"), when 0 is allowed. */
  zero?: string;
  nullable: boolean;
}

export interface AgentConfigInfo {
  defaults: { limits: Record<string, number>; guards: AgentGuards };
  ranges: AgentRange[];
}

export interface ModelProfile {
  id: string;
  label: string;
  /** `local` or a provider id (spec 04 §1). */
  provider?: string;
  remote_model?: string | null;
  family?: string | null;
  type: 'dense' | 'moe';
  gguf_path: string;
  mmproj_path: string | null;
  default_ctx: number;
  max_output?: number | null;
  effort_levels?: string[] | null;
  default_cpu_moe: number | null;
  /** Pins -ngl; empty lets llama.cpp fit the model (04-inference §2.2). */
  gpu_layers?: number | null;
  /** The last quick benchmark (04-inference §3.5). */
  benchmark?: ModelBenchmark | null;
  /** Cloud: sees images (null = the provider preset's default). */
  vision?: boolean | null;
  /** Local: when the projector loads (null = the config default). */
  vision_load?: 'always' | 'when_needed' | null;
  mmproj_cpu_moe_delta: number;
  kv_quant: string | null;
  supports_thinking: boolean;
  cache_reuse: number;
  extra_args: string[];
  samplers_thinking?: SamplersConfig | null;
  samplers_instruct?: SamplersConfig | null;
}

export interface PresetData {
  name: string;
  label: string;
  temperature: number;
  min_p: number;
  top_p: number;
  top_k: number;
  presence_penalty: number;
  max_tokens: number;
  permissions: Record<string, PermissionLevel>;
  body: string;
  raw: string;
}

export interface CommandData {
  name: string;
  description: string;
  template: string;
}

export interface FlavorData {
  greetings: Record<string, string[]>;
  thinking_words: string[];
  thinking_rotation_ms: number;
}

export interface EngineStatus {
  state: 'idle' | 'loading' | 'ready' | 'error';
  model_id: string | null;
  model_label: string | null;
  ctx: number;
  vision: boolean;
  error: string | null;
  uptime_s: number;
  engine?: string | null;
  device?: string | null;
  notice?: string | null;
  /** How the layers were placed (04-inference §2.2). */
  placement?: 'fit' | 'layers' | 'cpu' | null;
  /** Why the load failed, with fixes (04-inference §2.3). */
  diagnosis?: EngineDiagnosis | null;
}

export interface ModelBenchmark {
  at: string;
  prompt_tps: number;
  gen_tps: number;
  placement: string | null;
  device: string | null;
  ctx: number;
}

/** GET /models/fit (04-inference §3.2–3.3). */
export type FitBadge = 'fits' | 'partial' | 'cpu' | 'too_large' | 'unknown';
export interface ModelFit {
  id: string;
  ctx: number;
  header: {
    architecture: string;
    name: string | null;
    layers: number;
    experts: number;
    experts_used: number;
    native_ctx: number | null;
    weights_mb: number;
    expert_mb: number;
    thinking_template: boolean;
    shards: number;
  } | null;
  damaged?: string;
  estimate: {
    badge: FitBadge;
    reason: string;
    gpu_mb?: number;
    ram_mb?: number;
    kv_mb?: number;
    gpu_layers?: number;
    experts_on_cpu?: number;
  };
}
export interface FitReport {
  device: { id: string; free_mb: number } | null;
  ram_available_mb: number;
  models: ModelFit[];
}

/** A failed load's cause and the fixes that can help (decision 0033). */
export interface EngineDiagnosis {
  id: string;
  title: string;
  message: string;
  fixes: Array<'fit' | 'lower_context' | 'cpu' | 'update_engine' | string>;
}

/** GET /engine/engines (04-inference §2.1). */
export interface EngineDevice {
  id: string;
  backend: string;
  name: string;
  total_mb: number;
  free_mb: number;
}
export interface EngineInfo {
  name: string;
  path: string;
  build: string | null;
  devices: EngineDevice[];
  /** The build understands `--fit` (04-inference §2.2). */
  fit?: boolean;
  error: string | null;
}
export interface EnginesInfo {
  engines: EngineInfo[];
  config: { engine: string; device: string; fit?: boolean };
  selected: { engine: string | null; device: string | null; error: string | null };
  guide: { releases_url: string; intro: string; rows: Array<{ gpu: string; zip: string; note: string }> } | null;
}

export interface SessionSummary {
  pinned?: boolean;
  linked?: boolean;
  folder?: string;
  provider?: string;
  cloud?: boolean;
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  model_id: string;
  preset?: string;
  message_count: number;
}

export interface SamplersConfig {
  temperature: number;
  min_p: number;
  top_p: number;
  top_k: number;
  presence_penalty: number;
  repeat_penalty: number;
  max_tokens?: number | null;
}

/** `folder`: a linked folder's path, `*` (everywhere) or `` (chats without one). */
export interface AllowedCommand {
  command: string;
  folder: string;
  /** Also when it is to go on in the background (05 §20.2). */
  background?: boolean;
}

/** A command the model left running (05-agent §20). `left`: it ended, but
 *  something it started still runs. */
export interface BackgroundProcess {
  id: string;
  command: string;
  folder: string;
  state: 'running' | 'left' | 'ended' | 'stopped';
  exit_code?: number | null;
  reason?: string | null;
  started_at: string;
  ended_at?: string | null;
  unread: boolean;
}

/** `auto`, a found shell's id, or another program. */
export type ShellChoice = string | { command: string; args: string[] };
export interface ShellInfo {
  id: string;
  name: string;
  command: string;
  args: string[];
}
/** One of the user's terminals (05-agent §21). */
export interface TerminalInfo {
  id: string;
  title: string;
  shell: ShellChoice;
  state: 'running' | 'ended';
  exit_code: number | null;
  /** Something besides the shell runs in it. */
  busy: boolean;
  /** False: this shell may write down what is typed, in a chat that shouldn't. */
  traceless: boolean;
  windows_build: number | null;
}

/** Why a call waits: the private files in it, and who would get them. */
export interface PrivateAsk {
  files: { path: string; why: 'ignored' | 'named' }[];
  providers: string[];
  /** What can be allowed for the rest of the chat. */
  remember: InChat[];
}
export type InChat = 'file' | 'folder' | 'tool';

/** How a card is allowed: its command from now on, or its file in this chat. */
export interface ApproveExtra {
  alwaysAllow?: string;
  inChat?: InChat;
}

export interface ToolStep {
  type: 'tool';
  call_id: string;
  name: string;
  args: Record<string, unknown>;
  status: 'done' | 'error' | 'blocked' | 'timeout' | 'declined' | 'cancelled' | 'awaiting' | 'running';
  output: string;
  artifacts_changed?: boolean;
  approval_id?: string;
  /** ask_user (05 §16): the pending card's id and its checked questions. */
  question_id?: string;
  questions?: AskQuestion[];
  preview?: {
    kind: string;
    path?: string;
    diff?: string;
    command?: string;
    code?: string;
    risky?: string[];
    /** Install and download flags (05-agent §5). */
    installs?: string[];
    /** run_command: the entry Always allow would save, or null (05 §5). */
    always_allow?: { entry: string; folder: string } | null;
    /** A tool of an MCP server (05 §19). */
    mcp?: McpAsk;
    /** Private files that would go to a cloud model (05 §5.1). */
    private?: PrivateAsk;
    /** Generic previews (e.g. delegate): one line on what happens. */
    note?: string;
    args?: Record<string, unknown>;
    /** delegate with `changes`: the files whose diff goes along (05 §13). */
    changes?: { scope: 'turn' | 'chat'; files: SentChange[] };
  };
  is_subprocess?: boolean;
  /** Its MCP server and the tool's own name there (05 §19). */
  mcp?: { server_id: string; server: string; tool: string };
  /** The server is being started for this call. */
  starting?: boolean;
  /** Images it returned, as paths in the chat. */
  images?: string[];
  started_at?: number;
  /** The always-allowed entry that let it run without asking (05 §5). */
  allowed_by?: string;
  /** The user's hooks that ran on it (05 §18). */
  hooks?: HookRun[];
  /** The background process it started, read or stopped (05 §20). */
  process?: { id: string; command: string; state: string };
  /** delegate calls: the sub-agent run (saved id, rounds, and live state while it runs). */
  agent_id?: string;
  agent_rounds?: number;
  agent?: {
    id: string;
    model_id: string;
    provider: string;
    effort: string;
    task: string;
    status: string;
    text: string;
    finished?: boolean;
    rounds_used?: number;
    files_opened?: string[];
    /** The changed files it was given. */
    changes?: { scope: string; files: string[] };
  };
}

/** One changed file a sub-agent gets: its diff, or only its name and why. */
export interface SentChange {
  path: string;
  status: 'new' | 'changed' | 'deleted';
  added: number | null;
  removed: number | null;
  left_out: string | null;
}

export interface TurnTelemetry {
  tok_per_sec?: number;
  completion_tokens?: number;
  prompt_tokens?: number;
  cached_tokens?: number;
  cache_hit_pct?: number;
  total_ctx?: number;
  model_id?: string;
}

export interface ChatMessage {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  mentions?: string[];
  thinking?: string;
  think_duration_s?: number;
  steps?: ToolStep[];
  telemetry?: TurnTelemetry;
  stopped?: boolean;
  error?: string;
  /** Stable code of `error`: auth, quota, provider, offline, no_key. */
  error_code?: string;
  /** Rounds in model order (assistant only): each round's text, then its tool calls. */
  rounds?: DisplayRound[];
  stop_reason?: string;
  /** When it was written (saved messages). */
  at?: string;
  /** Hooks that ran when the chat started or the answer ended (05 §18). */
  hooks?: HookRun[];
  /** Live drafts only: the hook running now. */
  hook_running?: string | null;
  /** Live drafts only: the status line (07-ui §4). Counts are per round. */
  think_tokens?: number;
  content_tokens?: number;
  /** Live thinking clock: seconds from earlier rounds, and this round's start. */
  think_done_s?: number;
  think_round_start?: number;
  /** Prompt reading progress before the first token of the round. */
  reading?: { done: number; total: number } | null;
  /** The round's limits: denominators of the status line. */
  round_limits?: { max_tokens: number | null; thinking_budget: number | null };
}

export interface DisplayRound {
  thinking: string;
  content: string;
  steps: ToolStep[];
  /** The loop guard stopped this round; the repeated tail is collapsed. */
  loop?: { channel: string; repeats: number };
}

/** View of a session used by components (built from the v2 wire by api/adapter). */
export interface SessionDetail {
  id: string;
  title: string;
  title_is_provisional: boolean;
  provider: string;
  created_at: string;
  updated_at: string;
  preset: string;
  model_id: string;
  ctx: number;
  effort: string;
  /** null: follow the model (04-inference §2.4); true/false: this chat's /vision. */
  vision: boolean | null;
  plan_mode: boolean;
  /** The user confirmed sending this chat to its cloud provider. */
  cloud_confirmed?: boolean;
  /** Linked folder (spec 05 §6). */
  workspace?: { linked_folder: string | null; access: 'read' | 'read_write' };
  /** Rules file the linked folder adds to the prompt, if any. */
  rules_file?: string | null;
  tasks?: TaskList;
  /** Deleted when it closes or Orchid quits (05 §17). */
  incognito?: boolean;
  memory_enabled: boolean;
  memory_snapshot: string | null;
  samplers: SamplersConfig;
  custom_samplers: boolean;
  permissions: Record<string, PermissionLevel>;
  compacted_summary: string;
  used_tokens: number;
  messages: ChatMessage[];
}

export interface SessionFileInfo {
  name: string;
  size: number;
  ext: string;
  is_image: boolean;
  is_text: boolean;
  lines: number | null;
  tier: 'inline' | 'pointer' | 'image';
}

export interface EditionInfo {
  mode: 'main' | 'keiki';
  portable: boolean;
  home: string;
  runtime: string;
}

export interface GpuDeviceInfo {
  name: string;
  vendor: string;
  vram_bytes: number;
  free_vram_bytes?: number | null;
  device?: string | null;
  engine?: string | null;
}

export interface HardwareInfo {
  cpu_physical_cores: number;
  cpu_logical_cores: number;
  ram_total_bytes: number;
  ram_available_bytes: number;
  gpus: GpuDeviceInfo[];
}

export interface AskQuestion {
  question: string;
  header: string;
  options: { label: string; description?: string }[];
  multi_select?: boolean;
}

/** One run of a hook (05-agent §18). */
export interface HookRun {
  name: string;
  event: HookMoment;
  state: 'done' | 'blocked' | 'failed';
  ms: number;
  /** What it printed, when no tool result has it. */
  output?: string;
}
export type HookMoment = 'before_tool' | 'after_tool' | 'turn_end' | 'chat_start';
/** An entry of hooks.json; fields this build doesn't know are kept. */
export interface HookEntry {
  id?: string;
  name: string;
  on: HookMoment;
  tools?: string[];
  paths?: string[];
  folder: string;
  command?: string | null;
  block?: string | null;
  timeout_s?: number | null;
  enabled?: boolean;
  incognito?: boolean;
  state?: 'on' | 'off' | 'waiting';
  [more: string]: unknown;
}
export interface HooksInfo {
  /** The ones in force. */
  hooks: HookEntry[];
  /** The user saved this list on this PC. */
  saved: boolean;
  /** hooks.json, when it isn't what is in force. */
  file?: { hooks?: HookEntry[]; error?: string };
  problems: { id: string; name: string; field: string; reason: string }[];
  examples: HookEntry[];
  tools: { name: string; group: string; files: boolean }[];
  /** The MCP servers, as a hook names them. */
  servers: { group: string; label: string; tools: string[] }[];
  folders: string[];
}

/** What a server says about a tool; nobody checks it. */
export type McpClaims = Partial<Record<'read_only' | 'destructive' | 'idempotent' | 'open_world', boolean>> | null;
/** The part of an approval card about an MCP server's tool. */
export interface McpAsk {
  server: string;
  tool: string;
  description: string;
  claims: McpClaims;
  on_this_pc: boolean;
  /** Who gets the call, when it isn't a program. */
  host?: string;
  first_use: boolean;
  args: Record<string, unknown>;
  remember: string[];
}
/** An entry of mcp.json; fields this build doesn't know are kept. */
export interface McpEntry {
  id?: string;
  slug?: string;
  name: string;
  enabled?: boolean;
  type: string;
  command?: string;
  args?: string[];
  cwd?: string;
  env?: Record<string, string>;
  url?: string;
  headers?: Record<string, string>;
  folder: string;
  level?: PermissionLevel;
  /** Only the tools that aren't simply on. */
  tools?: Record<string, 'on' | 'ask' | 'off'>;
  timeout_s?: number | null;
  local_files?: boolean;
  stop_offline?: boolean;
  in_plan?: boolean;
  use_instructions?: boolean;
  never_full?: boolean;
  [more: string]: unknown;
}
export interface McpSaid {
  description: string;
  parameters: unknown;
  claims: McpClaims;
}
export interface McpTool extends McpSaid {
  name: string;
  full_name: string;
  hash: string;
  /** Not in a try. */
  level?: 'on' | 'ask' | 'off';
  state?: 'ok' | 'new' | 'changed' | 'gone' | 'unusable';
  reason?: string;
  was?: McpSaid;
}
export interface McpServer {
  entry: McpEntry;
  state: 'off' | 'waiting' | 'stopped' | 'starting' | 'running' | 'failed';
  error?: string;
  /** The entry breaks a rule. */
  problem?: { field: string; reason: string };
  on_this_pc?: boolean;
  secrets?: { name: string; set: boolean }[];
  tools?: McpTool[];
  /** The user has seen what it offers. */
  tried?: boolean;
  instructions?: string;
  new_instructions?: string;
  /** What was saved here, when the file says something else. */
  differs?: McpEntry;
  /** It is for this chat's folder. */
  here: boolean;
}
export interface McpAllowed {
  server: string;
  tool: string;
  hash: string;
}
export interface McpInfo {
  servers: McpServer[];
  folders: string[];
  /** The tools allowed in this chat. */
  allowed: McpAllowed[];
  secret_names: string[];
  secret_min_chars: number;
  error?: string;
}
export interface McpTry {
  try_id: string;
  protocol: string;
  tools: McpTool[];
  unusable: { name: string; reason: string }[];
  instructions?: string;
}
export interface McpPasted {
  entries: McpEntry[];
  /** Where the pasted text holds a key, and the name it got. */
  secrets_found: { entry: number; name: string; path: (string | number)[]; start: number; end: number }[];
  problems: { entry?: number; field: string; reason: string }[];
}

/** One skill (05-agent §15). */
export interface SkillInfo {
  name: string;
  description: string;
  source: 'profile' | 'folder' | 'linked';
  folder: string;
  on: boolean;
  /** Comes with Orchid, and whether the user edited their copy. */
  shipped: boolean;
  edited: boolean;
  extra: Record<string, string>;
  warnings: string[];
}

export interface FamilyEffort {
  id: string;
  match: string[];
  effort_levels: string[];
}

export interface BootstrapPayload {
  preset_errors?: string[];
  config: AppConfig;
  models: ModelProfile[];
  family_efforts?: FamilyEffort[];
  presets: PresetData[];
  commands: CommandData[];
  flavor: FlavorData;
  engine: EngineStatus;
  sessions: SessionSummary[];
  incognito_sessions?: SessionSummary[];
  /** The background commands that run now, in all chats (05 §20). */
  processes?: { session_id: string; process: BackgroundProcess }[];
  /** How Orchid shows this page: `window`, `app`, `browser` or `none`. */
  ui_mode?: string;
  edition?: EditionInfo;
  fallback_samplers: SamplersConfig;
  providers: ProviderInfo[];
  provider_presets: ProviderPreset[];
  offline: boolean;
  api_version: number;
  event_seq: number;
  damaged_sessions: string[];
}

/** One file a turn changed (Changes panel, spec 05 §7). */
export interface ChangedFile {
  root: 'files' | 'linked';
  path: string;
  status: 'added' | 'modified' | 'deleted';
  undone?: boolean;
  diff?: string | null;
  binary?: boolean;
}

/** A file an undo, redo or rewind left alone: it belongs to `folder`, which
 *  the chat is not linked to now (05 §7). */
export type LeftFile = ChangedFile & { folder: string };

export interface CheckpointTurn {
  turn_id: string;
  at: string;
  /** Where its linked files are, when the chat is linked elsewhere now. */
  folder?: string | null;
  folder_exists?: boolean | null;
  files: ChangedFile[];
}

export interface TreeEntry {
  name: string;
  kind: 'dir' | 'file';
  size: number;
  changed: boolean;
}

export interface TaskItem {
  id: string;
  text: string;
  status: 'pending' | 'in_progress' | 'done' | 'dropped';
}

export interface TaskList {
  items: TaskItem[];
  updated_by?: string;
  updated_at?: string;
}

/** A session search result: the sidebar row plus where the words were found. */
export interface SearchHit extends SessionSummary {
  hits: { message_id: string; snippet: string }[];
}

/** A cloud provider as the API shows it: config plus `has_key`, never the key. */
export interface ProviderInfo {
  id: string;
  kind: string;
  label: string;
  base_url: string;
  default_headers?: Record<string, string>;
  has_key?: boolean;
  /** The server runs on this PC (decision 0032): no key needed, works offline. */
  on_this_pc?: boolean;
}

/** A server found by Detect local servers (04-inference §1.3). */
export interface LocalServer {
  label: string;
  base_url: string;
  models: number;
  added: boolean;
}

export interface ProviderPreset {
  kind: string;
  label: string;
  id: string;
  base_url: string;
  /** Models added under this preset see images until told otherwise (04 §2.4). */
  model_vision?: boolean;
}

export interface MentionItem {
  label: string;
  kind: 'inline' | 'pointer' | 'image' | 'memory' | 'linked';
  meta?: string;
}

declare global {
  interface Window {
    pywebview?: {
      api?: {
        minimize: () => void;
        toggle_maximize: () => void;
        start_drag: () => void;
        close: () => void;
      };
    };
  }
}
