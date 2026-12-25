// REST client for API v2 (spec 06) plus the event-stream subscription.
import { recordToMessage, toPatch, toView } from './adapter';
import type {
  ApproveExtra,
  HookEntry,
  HooksInfo,
  McpEntry,
  McpInfo,
  McpPasted,
  McpServer,
  McpTry,
  SkillInfo,
  LeftFile,
  AgentConfigInfo,
  AppConfig,
  BackgroundProcess,
  BootstrapPayload,
  ChatMessage,
  EngineStatus,
  FlavorData,
  HardwareInfo,
  ModelProfile,
  PresetData,
  SessionDetail,
  SessionFileInfo,
  SessionSummary,
  ShellChoice,
  ShellInfo,
  TerminalInfo,
  CatalogTier,
  DownloadItem,
  EngineReleaseRow,
  FitReport,
  HubFile,
  LocalServer,
  ModelFit,
  ModelBenchmark,
  ProviderInfo,
  ProviderPreset,
  ChangedFile,
  CheckpointTurn,
  TreeEntry,
  TaskItem,
  TaskList,
  SearchHit, EnginesInfo } from './types';
import type { BusEvent, MessageRecordWire, SessionMetaWire, TurnMode, TurnSoFar } from './wire';

/** API error with the stable code from `{ error: { code, message } }`. */
export class ApiError extends Error {
  constructor(
    message: string,
    public code: string,
    public status: number,
    /** The whole body, for codes that say more (a hook's field). */
    public details?: Record<string, unknown>
  ) {
    super(message);
  }
}

async function req<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, init);
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    let code = 'http_error';
    let details: Record<string, unknown> | undefined;
    try {
      const data = await res.json();
      details = data;
      if (data?.error?.message) msg = String(data.error.message);
      if (data?.error?.code) code = String(data.error.code);
    } catch {
      // non-JSON body
    }
    throw new ApiError(msg, code, res.status, details);
  }
  return res.json() as Promise<T>;
}

const jsonHeaders = { 'Content-Type': 'application/json' };
const post = (body?: unknown): RequestInit => ({
  method: 'POST',
  headers: jsonHeaders,
  body: JSON.stringify(body ?? {}),
});
const put = (body: unknown): RequestInit => ({ method: 'PUT', headers: jsonHeaders, body: JSON.stringify(body) });
const sid = (id: string) => `/api/sessions/${encodeURIComponent(id)}`;
const filePath = (id: string, path: string) =>
  `${sid(id)}/files/${path.split('/').map(encodeURIComponent).join('/')}`;

interface SessionPayloadWire {
  session: SessionMetaWire;
  messages: MessageRecordWire[];
  files: SessionFileInfo[];
  recap: string;
  rules_file?: string | null;
  tasks?: TaskList;
  left_files?: LeftFile[];
  turn?: TurnSoFar | null;
}

export interface SessionPayload {
  session: SessionDetail;
  files: SessionFileInfo[];
  recap: string;
  /** After a rewind: files of another linked folder, left as they are. */
  left_files?: LeftFile[];
  /** The answer that is being written. */
  turn?: TurnSoFar | null;
}

const toPayload = (p: SessionPayloadWire): SessionPayload => ({
  session: { ...toView(p.session, p.messages), rules_file: p.rules_file ?? null, tasks: p.tasks },
  files: p.files,
  recap: p.recap,
  left_files: p.left_files,
  turn: p.turn,
});

/** A settings change: top-level keys, objects with only the keys that
 *  changed, lists whole. */
export type ConfigPatch = {
  [K in keyof AppConfig]?: NonNullable<AppConfig[K]> extends unknown[]
    ? AppConfig[K]
    : NonNullable<AppConfig[K]> extends object
      ? Partial<NonNullable<AppConfig[K]>>
      : AppConfig[K];
};
/** Settings that hold a list. */
export type ConfigListKey = { [K in keyof AppConfig]-?: NonNullable<AppConfig[K]> extends unknown[] ? K : never }[keyof AppConfig];

/** The top-level settings in `next` that differ from `base`. */
export function changedSettings(base: AppConfig, next: AppConfig): Partial<AppConfig> {
  const keys = Object.keys(next) as Array<keyof AppConfig>;
  return Object.fromEntries(keys.filter((k) => JSON.stringify(next[k]) !== JSON.stringify(base[k])).map((k) => [k, next[k]]));
}

// Settings saves run one at a time, in the order they were made, so a
// list change always starts from the result of the save before it.
const LIST_SAVE_TRIES = 5;
let configQueue: Promise<unknown> = Promise.resolve();
function queuedConfig<T>(job: () => Promise<T>): Promise<T> {
  const run = configQueue.then(job, job);
  configQueue = run.catch(() => undefined);
  return run;
}

export const api = {
  bootstrap: () => req<BootstrapPayload>('/api/bootstrap'),

  /** In the queue too, so an older answer never replaces a newer save. */
  getConfig: () => queuedConfig(() => req<AppConfig>('/api/config')),
  /** Save only the settings that changed: the server merges them into the
   *  saved config (objects key by key, lists whole) and returns the result.
   *  Never send the whole config: a stale copy would undo other changes. */
  saveConfig: (patch: ConfigPatch) => queuedConfig(() => req<AppConfig>('/api/config', put(patch))),
  /** Change one list setting. A list is saved whole, so the change starts
   *  from the saved list; if that one changed meanwhile (an Always allow on a
   *  card), the server refuses and the change is made again on the new one. */
  updateConfigList: <K extends ConfigListKey>(key: K, change: (list: NonNullable<AppConfig[K]>) => NonNullable<AppConfig[K]>) =>
    queuedConfig(async () => {
      for (let tries = LIST_SAVE_TRIES; ; tries--) {
        const saved = await req<AppConfig>('/api/config');
        const was = (saved[key] ?? []) as NonNullable<AppConfig[K]>;
        try {
          return await req<AppConfig>('/api/config/list', put({ key, was, now: change(was) }));
        } catch (e) {
          if (tries <= 1 || !(e instanceof ApiError) || e.code !== 'list_changed') throw e;
        }
      }
    }),
  getAgentConfig: () => req<AgentConfigInfo>('/api/config/agent'),

  getModels: () => req<{ models: ModelProfile[] }>('/api/models'),
  saveModels: (models: ModelProfile[]) => req<{ models: ModelProfile[] }>('/api/models', put({ models })),
  getCheckpoints: (id: string) => req<{ turns: CheckpointTurn[] }>(`${sid(id)}/checkpoints`),
  getCheckpointDiff: (id: string, turnId: string) =>
    req<{ turn_id: string; files: ChangedFile[] }>(`${sid(id)}/checkpoints/${encodeURIComponent(turnId)}/diff`),
  undoCheckpoint: (id: string, turnId: string, paths?: string[]) =>
    req<{ restored: ChangedFile[]; left: LeftFile[] }>(`${sid(id)}/checkpoints/${encodeURIComponent(turnId)}/undo`, post({ paths })),
  redoCheckpoint: (id: string, turnId: string, paths?: string[]) =>
    req<{ reapplied: ChangedFile[]; left: LeftFile[] }>(`${sid(id)}/checkpoints/${encodeURIComponent(turnId)}/redo`, post({ paths })),
  searchWorkspace: (id: string, q: string) =>
    req<{ files: string[] }>(`/api/sessions/${encodeURIComponent(id)}/workspace/search?q=${encodeURIComponent(q)}`),
  getTree: (id: string, root: 'files' | 'linked', path = '') =>
    req<{ root: string; path: string; entries: TreeEntry[] }>(
      `${sid(id)}/tree?root=${root}&path=${encodeURIComponent(path)}`
    ),
  getTasks: (id: string) => req<TaskList>(`${sid(id)}/tasks`),
  putTasks: (id: string, items: TaskItem[]) => req<TaskList>(`${sid(id)}/tasks`, put({ items })),
  forkSession: (id: string, messageId: string) =>
    req<{ session: SessionMetaWire }>(`${sid(id)}/fork`, post({ message_id: messageId })),
  exportSession: (id: string) => req<{ path: string }>(`${sid(id)}/export`, post()),
  searchSessions: (query: string) => req<{ sessions: SearchHit[] }>(`/api/sessions?query=${encodeURIComponent(query)}`),
  agentTranscript: (id: string, agentId: string) =>
    req<{ header: Record<string, unknown>; messages: { rounds?: unknown[] }[] }>(
      `${sid(id)}/agents/${encodeURIComponent(agentId)}`
    ),
  // Commands left running, and the user's terminals (05-agent §20-21).
  listProcesses: (id: string) => req<{ processes: BackgroundProcess[] }>(`${sid(id)}/processes`),
  processOutput: (id: string, pid: string, since: number) =>
    req<{ text: string; line: string; next: number; dropped: number }>(`${sid(id)}/processes/${encodeURIComponent(pid)}/output?since=${since}`),
  stopProcess: (id: string, pid: string) => req<{ process: BackgroundProcess }>(`${sid(id)}/processes/${encodeURIComponent(pid)}/stop`, post()),
  shells: () => req<{ shells: ShellInfo[] }>('/api/terminals/shells'),
  listTerminals: (id: string) => req<{ terminals: TerminalInfo[] }>(`${sid(id)}/terminals`),
  openTerminal: (id: string, how: { shell?: ShellChoice; cols: number; rows: number }) => req<{ terminal: TerminalInfo }>(`${sid(id)}/terminals`, post(how)),
  closeTerminal: (tid: string) => req<{ closed: boolean }>(`/api/terminals/${encodeURIComponent(tid)}`, { method: 'DELETE' }),
  terminalSocket: (tid: string) => `ws://${window.location.host}/api/terminals/${encodeURIComponent(tid)}/ws`,
  openUrl: (url: string) => req<{ opened: string }>('/api/system/open-url', post({ url })),
  notify: (title: string, body: string) => req<{ shown: boolean; reason?: string }>('/api/system/notify', post({ title, body })),
  pickFolder: () => req<{ path: string | null }>('/api/system/pick-folder', post()),
  getProviders: () => req<{ providers: ProviderInfo[]; presets: ProviderPreset[] }>('/api/providers'),
  saveProviders: (providers: ProviderInfo[]) =>
    req<{ providers: ProviderInfo[]; presets: ProviderPreset[] }>(
      '/api/providers',
      put({ providers: providers.map(({ has_key: _h, ...p }) => p) })
    ),
  setProviderKey: (id: string, key: string) =>
    req<{ has_key: boolean }>(`/api/providers/${encodeURIComponent(id)}/key`, put({ key })),
  deleteProviderKey: (id: string) =>
    req<{ has_key: boolean }>(`/api/providers/${encodeURIComponent(id)}/key`, { method: 'DELETE' }),
  testProvider: (id: string) =>
    req<{ ok: boolean; models?: number; error?: { code: string; message: string } }>(
      `/api/providers/${encodeURIComponent(id)}/test`,
      post()
    ),
  detectLocalServers: () => req<{ servers: LocalServer[] }>('/api/providers/detect', post()),
  fetchProviderModels: (id: string) =>
    req<{
      models: string[];
      contexts?: Record<string, number>;
      max_outputs?: Record<string, number>;
      vision?: Record<string, boolean>;
      thinking?: Record<string, boolean>;
      effort_levels?: Record<string, string[]>;
    }>(`/api/providers/${encodeURIComponent(id)}/models/fetch`, post()),
  addProviderModels: (
    id: string,
    remoteModels: string[],
    opts?: {
      contexts?: Record<string, number>;
      max_outputs?: Record<string, number>;
      vision?: Record<string, boolean>;
      thinking?: Record<string, boolean>;
      effort_levels?: Record<string, string[]>;
    }
  ) =>
    req<{ models: ModelProfile[]; added: string[] }>(
      `/api/providers/${encodeURIComponent(id)}/models`,
      post({
        remote_models: remoteModels,
        contexts: opts?.contexts,
        max_outputs: opts?.max_outputs,
        vision: opts?.vision,
        thinking: opts?.thinking,
        effort_levels: opts?.effort_levels,
      })
    ),
  modelsFit: () => req<FitReport>('/api/models/fit'),
  // Opt-in downloads (04-inference §2.5).
  listDownloads: () => req<{ downloads: DownloadItem[] }>('/api/downloads'),
  pauseDownload: (id: string) => req<{ downloads: DownloadItem[] }>(`/api/downloads/${id}/pause`, post()),
  resumeDownload: (id: string) => req<{ downloads: DownloadItem[] }>(`/api/downloads/${id}/resume`, post()),
  cancelDownload: (id: string) => req<{ downloads: DownloadItem[] }>(`/api/downloads/${id}`, { method: 'DELETE' }),
  engineReleases: () => req<{ build: string; rows: EngineReleaseRow[] }>('/api/engine/releases'),
  engineDownload: (row: number) => req<{ id: string }>('/api/engine/download', post({ row })),
  hubFiles: (repo: string) => req<{ repo: string; files: HubFile[] }>(`/api/models/hub?repo=${encodeURIComponent(repo)}`),
  hubHeader: (repo: string, file: string) =>
    req<Pick<ModelFit, 'header' | 'estimate' | 'ctx'>>(`/api/models/hub/header?repo=${encodeURIComponent(repo)}&file=${encodeURIComponent(file)}`),
  modelDownload: (repo: string, file: string, mmproj?: string | null) =>
    req<{ id: string }>('/api/models/download', post({ repo, file, mmproj: mmproj || undefined })),
  modelCatalog: () => req<{ vram_mb: number; tiers: CatalogTier[]; matched: boolean }>('/api/models/catalog'),
  setHfToken: (token: string) => req<{ has_token: boolean }>('/api/credentials/huggingface', put({ token })),
  benchmarkModel: (id: string) => req<ModelBenchmark>(`/api/models/${encodeURIComponent(id)}/benchmark`, post()),
  scanModels: (directory: string) => req<{ models: ModelProfile[] }>('/api/models/scan', post({ directory })),

  getInstructions: () => req<{ content: string }>('/api/profile/instructions'),
  saveInstructions: (content: string) => req<{ content: string }>('/api/profile/instructions', put({ content })),
  getAboutMe: () => req<{ content: string }>('/api/profile/about-me'),
  saveAboutMe: (content: string) => req<{ content: string }>('/api/profile/about-me', put({ content })),

  savePreset: (name: string, content: string) =>
    req<PresetData>(`/api/presets/${encodeURIComponent(name)}`, put({ content })),
  getFlavor: () => req<FlavorData>('/api/flavor'),
  systemHardware: () => req<HardwareInfo>('/api/system/hardware'),
  migrate: (from: string) => req<Record<string, unknown>>('/api/system/migrate', post({ from })),

  engineStatus: () => req<EngineStatus>('/api/engine'),
  engineLogs: () => req<{ logs: string[] }>('/api/engine/logs'),
  getEngines: () => req<EnginesInfo>('/api/engine/engines'),
  refreshEngines: () => req<EnginesInfo>('/api/engine/engines/refresh', post()),
  lastRequests: (sessionId: string) =>
    req<{ requests: unknown[] }>(`/api/engine/requests?session_id=${encodeURIComponent(sessionId)}`),
  /** `ctx` omitted: the model's own default context. */
  engineLoad: (model_id: string, ctx: number | undefined, vision: boolean) =>
    req<EngineStatus>('/api/engine/load', post({ model_id, ctx, vision })),
  /** A one-click fix for a failed load (04-inference §2.3). */
  engineFix: (action: string, model_id: string, session_id?: string | null) =>
    req<{ ok: boolean; changed: string }>('/api/engine/fix', post({ action, model_id, session_id: session_id || undefined })),
  engineUnload: () => req<EngineStatus>('/api/engine/unload', post()),

  listSessions: () => req<{ sessions: SessionSummary[]; incognito?: SessionSummary[] }>('/api/sessions'),
  /** Create with every composer setting in one call (title omitted = provisional + auto-title). */
  createSession: async (payload: {
    title?: string;
    preset: string;
    model_id?: string;
    ctx: number;
    incognito?: boolean;
    settings?: Partial<SessionDetail>;
  }) =>
    toPayload(
      await req<SessionPayloadWire>(
        '/api/sessions',
        post({
          title: payload.title,
          preset: payload.preset,
          model_id: payload.model_id,
          ctx: payload.ctx,
          incognito: payload.incognito || undefined,
          patch: payload.settings ? toPatch(payload.settings) : undefined,
        })
      )
    ),
  getSession: async (id: string) => toPayload(await req<SessionPayloadWire>(sid(id))),
  /** PATCH with a v2 `session.json` patch as is (e.g. `workspace`). */
  patchSessionRaw: (id: string, patch: Record<string, unknown>) =>
    req<{ session: SessionMetaWire }>(sid(id), { method: 'PATCH', headers: jsonHeaders, body: JSON.stringify(patch) }),
  patchSession: async (id: string, patch: Partial<SessionDetail>) => {
    const r = await req<{ session: SessionMetaWire }>(sid(id), {
      method: 'PATCH',
      headers: jsonHeaders,
      body: JSON.stringify(toPatch(patch)),
    });
    return r.session;
  },
  /** `files_in_use`: files of an incognito chat that go later (03 §3.2). */
  deleteSession: (id: string) => req<{ deleted: boolean; files_in_use: number }>(sid(id), { method: 'DELETE' }),
  /** An incognito chat becomes a normal one (05 §17). */
  keepSession: async (id: string) => (await req<{ session: SessionMetaWire }>(`${sid(id)}/keep`, post())).session,
  truncateSession: async (id: string, keep_count: number) =>
    toPayload(await req<SessionPayloadWire>(`${sid(id)}/truncate`, post({ keep_count }))),
  rewindSession: async (id: string, message_id: string) =>
    toPayload(await req<SessionPayloadWire>(`${sid(id)}/rewind`, post({ message_id }))),
  reloadAboutMe: (id: string) => req<{ session: SessionMetaWire }>(`${sid(id)}/about-me/reload`, post()),
  compactSession: (id: string) =>
    req<{ compacted: boolean; reason?: string; session: SessionMetaWire }>(`${sid(id)}/compact`, post()),
  openSessionFolder: (id: string) => req<{ opened: string }>(`${sid(id)}/open-folder`, post()),
  saveRecap: (id: string, content: string) => req<{ content: string }>(`${sid(id)}/recap`, put({ content })),
  refreshRecap: (id: string) => req<{ content: string }>(`${sid(id)}/recap/refresh`, post()),

  listFiles: (id: string) => req<{ files: SessionFileInfo[] }>(`${sid(id)}/files`),
  uploadFiles: (id: string, files: File[]) => {
    const form = new FormData();
    files.forEach((f) => form.append('files', f));
    return req<{ uploaded: string[]; files: SessionFileInfo[] }>(`${sid(id)}/files`, {
      method: 'POST',
      body: form,
    });
  },
  getFileText: async (id: string, path: string): Promise<string> => {
    const res = await fetch(filePath(id, path));
    if (!res.ok) throw new Error(`Failed to read ${path}`);
    return res.text();
  },
  saveFileText: (id: string, path: string, content: string) =>
    req<{ saved: string; files: SessionFileInfo[] }>(filePath(id, path), put({ content })),
  renameInTree: (id: string, root: 'files' | 'linked', from: string, to: string) =>
    req<{ root: string; from: string; to: string }>(`${sid(id)}/tree/rename`, post({ root, from, to })),
  trashInTree: (id: string, root: 'files' | 'linked', path: string) =>
    req<{ root: string; trashed: string; recycle_bin: boolean }>(`${sid(id)}/tree/trash`, post({ root, path })),
  deleteFile: (id: string, path: string) =>
    req<{ deleted: string; files: SessionFileInfo[] }>(filePath(id, path), { method: 'DELETE' }),
  openFileInWindows: (id: string, path: string) => req<{ opened: boolean }>(`${filePath(id, path)}/open`, post()),

  /** Start a turn; progress arrives on the event stream. 409 = engine_busy / turn_active. */
  startTurn: (id: string, text: string, mentions: string[], mode: TurnMode = 'normal') =>
    req<{ turn_id: string }>(`${sid(id)}/turns`, post({ text, mentions, mode })),
  cancelTurn: (turnId: string) => req<{ cancelled: boolean }>(`/api/turns/${encodeURIComponent(turnId)}/cancel`, post()),
  answerQuestion: (turnId: string, questionId: string, answer: unknown) =>
    req<{ resolved: boolean }>(`/api/turns/${encodeURIComponent(turnId)}/questions/${encodeURIComponent(questionId)}`, post(answer)),
  getHooks: () => req<HooksInfo>('/api/hooks'),
  /** Replace the list, if it is still `was`: the user's OK for all of it. */
  saveHooks: (was: HookEntry[], now: HookEntry[]) => req<HooksInfo>('/api/hooks', put({ was, now })),
  getMcp: (sessionId?: string | null) => req<McpInfo>(`/api/mcp${sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : ''}`),
  /** Start or contact it, without saving. `id`: the saved one it changes. */
  tryMcp: (entry: McpEntry, secrets: Record<string, string>, id = '') => req<McpTry>('/api/mcp/try', post({ entry, secrets, id })),
  endMcpTry: (tryId: string) => req<{ ok: boolean }>(`/api/mcp/try/${encodeURIComponent(tryId)}`, { method: 'DELETE' }),
  /** Save one server, if it is still `was` (`null`: a new one). */
  saveMcp: (body: {
    was: McpEntry | null;
    entry: McpEntry;
    secrets?: Record<string, string>;
    try_id?: string;
    accept?: { name: string; hash: string }[];
    accept_instructions?: boolean;
    forget?: string[];
  }) => req<{ server: McpServer }>('/api/mcp', put(body)),
  removeMcp: (was: McpEntry) => req<{ ok: boolean }>('/api/mcp', { method: 'DELETE', headers: jsonHeaders, body: JSON.stringify({ was }) }),
  parseMcp: (text: string) => req<McpPasted>('/api/mcp/parse', post({ text })),
  startMcp: (id: string) => req<{ state: string }>(`/api/mcp/${encodeURIComponent(id)}/start`, post()),
  stopMcp: (id: string) => req<{ state: string }>(`/api/mcp/${encodeURIComponent(id)}/stop`, post()),
  mcpLog: (id: string) => req<{ lines: string[] }>(`/api/mcp/${encodeURIComponent(id)}/log`),
  listSkills: (sessionId?: string | null) =>
    req<{ skills: SkillInfo[]; skipped: { folder: string; reason: string }[]; folder: string }>(
      `/api/skills${sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : ''}`
    ),
  getSkill: (name: string) => req<{ skill: SkillInfo; content: string; editable: boolean }>(`/api/skills/${encodeURIComponent(name)}`),
  saveSkill: (name: string, content?: string) => req<{ skill: SkillInfo }>(`/api/skills/${encodeURIComponent(name)}`, put({ content })),
  deleteSkill: (name: string) => req<{ removed: string }>(`/api/skills/${encodeURIComponent(name)}`, { method: 'DELETE' }),
  openSkillFolder: (name: string) => req<{ opened: string }>(`/api/skills/${encodeURIComponent(name)}/open-folder`, post()),
  approveTool: (turnId: string, approvalId: string, approved: boolean, extra: ApproveExtra = {}) =>
    req<{ resolved: boolean }>(
      `/api/turns/${encodeURIComponent(turnId)}/approvals/${encodeURIComponent(approvalId)}`,
      post({ approved, always_allow: extra.alwaysAllow, allow_in_chat: extra.inChat })
    ),
  alwaysAllowedInfo: () => req<{ suggestions: string[]; folders: string[] }>('/api/config/always-allowed'),
};

/** The saved assistant message carried by `turn.finished`. */
export function finishedMessage(data: Record<string, unknown>): ChatMessage | null {
  const rec = data.message as MessageRecordWire | undefined;
  return rec ? recordToMessage(rec) : null;
}

/**
 * One long-lived subscription to `GET /api/events` (spec 06 §3). EventSource
 * reconnects by itself and sends `Last-Event-ID`, so missed events replay.
 */
export function subscribeEvents(since: number, onEvent: (ev: BusEvent) => void): () => void {
  const es = new EventSource(`/api/events?since=${since}`);
  es.onmessage = (msg) => {
    try {
      onEvent(JSON.parse(msg.data) as BusEvent);
    } catch {
      // ignore malformed frame
    }
  };
  return () => es.close();
}
