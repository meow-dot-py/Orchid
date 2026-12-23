// What runs in a chat besides its answer: the commands the model left running
// (05-agent §20) and the user's terminals (§21). App passes the events on.
import { useSyncExternalStore } from 'react';
import { api } from '../api/client';
import type { BackgroundProcess, TerminalInfo, ToolStep } from '../api/types';

export interface Running {
  processes: BackgroundProcess[];
  terminals: TerminalInfo[];
}

const NONE: Running = { processes: [], terminals: [] };
const chats = new Map<string, Running>();
const listeners = new Set<() => void>();
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
};
const change = (id: string, r: Partial<Running>) => {
  chats.set(id, { ...(chats.get(id) ?? NONE), ...r });
  listeners.forEach((l) => l());
};

/** A call that leaves its command running, read as Orchid reads it: small
 *  models write the word. An MCP tool may have an argument of that name. */
export const leavesRunning = (step: ToolStep) => step.name === 'run_command' && !step.mcp && String(step.args.background).trim().toLowerCase() === 'true';
export const runs = (p: BackgroundProcess) => p.state === 'running' || p.state === 'left';
export const runningIn = (id: string | null | undefined): Running => (id && chats.get(id)) || NONE;

/** Goes up with each event of a chat: a list asked for before it is old. */
const news = new Map<string, number>();
const heard = (id: string) => news.set(id, (news.get(id) ?? 0) + 1);

/** Ask Orchid again. A list it doesn't give (another PC) stays empty. */
export async function refreshRunning(id: string, tries = 3): Promise<Running> {
  const before = news.get(id);
  const [p, t] = await Promise.all([
    api.listProcesses(id).then((r) => r.processes).catch(() => []),
    api.listTerminals(id).then((r) => r.terminals).catch(() => []),
  ]);
  if (news.get(id) !== before && tries > 1) return refreshRunning(id, tries - 1);
  change(id, { processes: p, terminals: t });
  return runningIn(id);
}

const put = <T extends { id: string }>(all: T[], one: T) => (all.some((x) => x.id === one.id) ? all.map((x) => (x.id === one.id ? one : x)) : [...all, one]);

/** `process.started` and `process.ended`. Returns how it was known before. */
export function onProcess(id: string, p: BackgroundProcess): BackgroundProcess | undefined {
  const all = runningIn(id).processes;
  heard(id);
  change(id, { processes: put(all, p) });
  return all.find((x) => x.id === p.id);
}

export function onTerminalEnded(id: string, t: TerminalInfo) {
  heard(id);
  if (runningIn(id).terminals.some((x) => x.id === t.id)) change(id, { terminals: put(runningIn(id).terminals, t) });
}

export function forgetRunning(id: string) {
  if (chats.delete(id)) listeners.forEach((l) => l());
}

/** What runs in this chat. App asks for it when the chat opens. */
export function useRunning(id: string | null): Running {
  return useSyncExternalStore(subscribe, () => runningIn(id));
}

/** One of a chat's processes, for its card. */
export function useProcess(id: string | null, pid: string | undefined): BackgroundProcess | undefined {
  return useSyncExternalStore(subscribe, () => (pid ? runningIn(id).processes.find((p) => p.id === pid) : undefined));
}

/** How many run in all chats: those of the start, and the events since. */
export function useAllRunning(): number {
  return useSyncExternalStore(subscribe, () => [...chats.values()].reduce((n, r) => n + r.processes.filter(runs).length, 0));
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "1 command and 2 terminals", or null when nothing runs. */
export function whatRuns(r: Running): string | null {
  const p = r.processes.filter(runs).length;
  const t = r.terminals.filter((x) => x.state === 'running').length;
  return [p && plural(p, 'command', 'commands'), t && plural(t, 'terminal', 'terminals')].filter(Boolean).join(' and ') || null;
}

/** For what puts files back: a command that still runs may write them again. */
export function mayWriteAgain(id: string): string | null {
  const ids = runningIn(id).processes.filter(runs).map((p) => p.id);
  return ids.length ? `${ids.join(' and ')} still ${ids.length === 1 ? 'runs' : 'run'} in this chat and may write files again.` : null;
}

// ---- asking for the panel, and for a place in the message box ----------------

type Ask = { tab?: string };
const panel = new Set<(a: Ask) => void>();
/** Open the panel, on one of its tabs (`p:p1`). */
export const showPanel = (a: Ask = {}) => panel.forEach((l) => l(a));
export const onShowPanel = (l: (a: Ask) => void) => {
  panel.add(l);
  return () => {
    panel.delete(l);
  };
};

const boxes = new Set<(text: string) => void>();
/** Put text in the message box, after what is there. Sends nothing. */
export const addToMessage = (text: string) => boxes.forEach((l) => l(text));
export const onAddToMessage = (l: (text: string) => void) => {
  boxes.add(l);
  return () => {
    boxes.delete(l);
  };
};
