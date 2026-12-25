import { useCallback, useRef, useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import { api, ApiError, finishedMessage, type SessionPayload } from '../api/client';
import { leftNote, withFileRetry } from '../ui/retry';
import type { ApproveExtra, ChatMessage, EngineDiagnosis, MentionItem, SessionDetail, SessionFileInfo } from '../api/types';
import type { BusEvent, TurnAction, TurnMode, TurnSoFar } from '../api/wire';
import { applyTurnEvent, emptyDraft } from './streamEvents';
import { confirmDialog } from '../ui/dialog';
import { mayWriteAgain } from './running';

type Setter<T> = Dispatch<SetStateAction<T>>;

interface Deps {
  activeSession: SessionDetail | null;
  setActiveSession: Setter<SessionDetail | null>;
  mentions: MentionItem[];
  setMentions: Setter<MentionItem[]>;
  /** Creates the session from the composer drafts (no title = auto-title). */
  createSessionFromDraft: () => Promise<SessionPayload>;
  /** Id of the session currently on screen. */
  visibleSession: MutableRefObject<string | undefined>;
  refreshSessions: () => void;
  setSessionFiles: Setter<SessionFileInfo[]>;
  setSummaryText: Setter<string>;
  showToast: (msg: string) => void;
  /** The open chat's model runs on this PC's engine. */
  usesEngine: boolean;
  /** `limits.queue_max_per_chat` (spec 07-ui §7). */
  queueCap: number;
}

/** A message waiting for its chat's running turn to end (decision 0020). */
export interface QueuedMessage {
  id: string;
  text: string;
  mentions: string[];
}

/** A turn that could not load its local model (04-inference §2.3): the
 *  card offers the diagnosis' fixes, then Retry sends the same message. */
export interface LoadFailure {
  sessionId: string;
  modelId: string;
  error: string;
  diagnosis: EngineDiagnosis | null;
  text: string;
  mentions: string[];
  mode?: TurnMode;
}

interface LiveTurn {
  sessionId: string;
  turnId: string | null;
  draft: ChatMessage;
  startedAt: number | null;
  status: string | null;
  /** On this PC's engine, which answers one chat at a time. */
  local: boolean;
  /** The last event that is in it. */
  seq: number;
  /** To be stopped as soon as it has its id. */
  stopping?: boolean;
}

const newTurn = (sessionId: string): LiveTurn => ({ sessionId, turnId: null, draft: emptyDraft('pending'), startedAt: null, status: null, local: true, seq: 0 });

/** One more event of the turn. `clock` as in `applyTurnEvent`. */
function step(t: LiveTurn, ev: BusEvent, clock: (at: string) => number = () => Date.now()): LiveTurn {
  const next = { ...t, turnId: t.turnId ?? ev.turn_id ?? null, seq: ev.seq };
  if (ev.type === 'turn.started') return { ...next, local: ev.data.local !== false };
  // Its model is being loaded, or is there.
  if (ev.type === 'engine.status') return { ...next, status: ev.data.state === 'loading' ? String(ev.data.message || 'Loading model...') : null };
  const thinking = ev.type === 'turn.delta' && ev.data.channel === 'thinking';
  return {
    ...next,
    draft: applyTurnEvent(t.draft, ev, clock),
    startedAt: t.startedAt ?? (thinking ? clock(String(ev.data.from ?? ev.at)) : null),
    status: ev.type === 'turn.delta' ? null : t.status,
  };
}

/** What was asked, as the turn's first event has it. */
function askedIn(turn: TurnSoFar) {
  const d = turn.events[0]?.data ?? {};
  return { text: String(d.text ?? ''), mentions: (d.mentions as string[] | undefined) ?? [], mode: (d.mode as TurnMode | undefined) ?? 'normal' };
}

const NO_TEXT = '(referenced files)';
const asked = (id: string, text: string, mentions: string[]): ChatMessage => ({ id: `u_opt_${id}`, role: 'user', content: text || NO_TEXT, mentions });

/** Until the model is loaded, the message isn't in the chat yet. An older one
 *  can be the last there: one whose answer was never saved. */
const withAsked = (s: SessionDetail, message: ChatMessage): SessionDetail => {
  const last = s.messages.at(-1);
  const there = last?.role === 'user' && (last.content.trim() || NO_TEXT) === message.content.trim();
  return there ? s : { ...s, messages: [...s.messages, message] };
};

/** Something each chat can have one of. The ref is always current; the state
 *  draws the page. */
function usePerChat<T>() {
  const [all, setAll] = useState<Record<string, T>>({});
  const ref = useRef(all);
  const set = useCallback((id: string, value: T | null | undefined) => {
    if (ref.current[id] === value) return;
    const next = { ...ref.current };
    if (value == null) delete next[id];
    else next[id] = value;
    ref.current = next;
    setAll(next);
  }, []);
  return [all, ref, set] as const;
}

/**
 * Chat turns over API v2: `POST /sessions/{id}/turns` starts a turn and every
 * update arrives as a bus event (spec 06 §3), filtered here by session. The
 * live draft belongs to the turn's session, so switching sessions mid-turn
 * never mixes streams. A turn that something else started (this page before a
 * reload, another window, the council's bridge) is joined when its chat opens.
 */
export function useChatTurn({
  activeSession,
  setActiveSession,
  mentions,
  setMentions,
  createSessionFromDraft,
  visibleSession,
  refreshSessions,
  setSessionFiles,
  setSummaryText,
  showToast,
  usesEngine,
  queueCap,
}: Deps) {
  // The running turns this page follows.
  const [lives, livesRef, putLive] = usePerChat<LiveTurn>();
  const setLive = useCallback((id: string, next: LiveTurn | null | ((prev: LiveTurn) => LiveTurn)) => {
    const prev = livesRef.current[id];
    // A change to a turn that is over by now changes nothing.
    let turn = typeof next === 'function' ? prev && next(prev) : next;
    if (turn?.stopping && turn.turnId) {
      api.cancelTurn(turn.turnId).catch(() => {});
      turn = { ...turn, stopping: false };
    }
    putLive(id, turn);
  }, [livesRef, putLive]);
  const live = (activeSession && lives[activeSession.id]) || null;
  /** Another chat has this PC's engine, and this one needs it. */
  const engineTaken = (all: Record<string, LiveTurn>) => usesEngine && Object.values(all).some((t) => t.local && t.sessionId !== activeSession?.id);
  /** Asked before anything of the chat is changed for a new answer. */
  const refusedNow = () => {
    if (!engineTaken(livesRef.current)) return false;
    showToast('Another turn is using the engine');
    return true;
  };
  const liveNow = () => (activeSession ? livesRef.current[activeSession.id] : undefined);
  /** Chats being fetched, each with the events heard since it was asked for. */
  const fetching = useRef(new Map<string, Set<BusEvent[]>>());
  // Per-chat queues, and at most one interrupting message per chat, sent
  // as soon as the turn it stopped has finished.
  const [queues, queuesRef, setQueue] = usePerChat<QueuedMessage[]>();
  /** Chats whose next message was refused because something else was busy. */
  const waiting = useRef(new Set<string>());
  /** When a turn, of any chat, was last over; and when each start was asked for. */
  const lastOver = useRef(0);
  const lastUpdate = useRef<Record<string, number>>({});
  const askedAt = useRef<Record<string, number>>({});
  const interrupts = useRef<Record<string, QueuedMessage>>({});
  const startOnRef = useRef<(sid: string, text: string, ments: string[]) => Promise<void>>(async () => {});
  /** Chats in which a turn is being started, or prepared. */
  const sending = useRef(new Set<string>());
  /** While its card is open, the chat's queue waits. */
  const [failures, failuresRef, setFailure] = usePerChat<LoadFailure>();
  /** Something to settle in Settings: a hook (05 §18), a server's tools (§19). */
  const [settleNotice, setSettleNotice] = useState<{ sessionId: string; text: string; tab: 'hooks' | 'mcp' } | null>(null);
  /** What each chat's last turn was sent, for Retry after a failed load. */
  const lastSent = useRef<Record<string, { text: string; mentions: string[]; mode?: TurnMode }>>({});

  /** The next message of a chat whose turn is over: an interrupting one first,
   *  else the queue. */
  const sendNext = useCallback((id: string) => {
    if (failuresRef.current[id]) return;
    waiting.current.delete(id);
    const queue = queuesRef.current[id] ?? [];
    const next: QueuedMessage | undefined = interrupts.current[id] ?? queue[0];
    if (!next) return;
    if (interrupts.current[id]) delete interrupts.current[id];
    else setQueue(id, queue.slice(1));
    setTimeout(() => void startOnRef.current(id, next.text, next.mentions), 0);
  }, [failuresRef, queuesRef, setQueue]);

  /** To the queue, with an interrupting one that waited for this turn to stop:
   *  at its head when it came from there, else after what waits already. */
  const putBack = useCallback((id: string, text: string, mentions: string[], first = true) => {
    const also = interrupts.current[id];
    delete interrupts.current[id];
    const back = [{ id: `q_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`, text, mentions }, ...(also ? [also] : [])];
    const queue = queuesRef.current[id] ?? [];
    setQueue(id, first ? [...back, ...queue] : [...queue, ...back]);
  }, [queuesRef, setQueue]);

  /** A chat as it is saved, and the turn that runs in it: from here on the page
   *  follows that one. `again`: events were lost, so also one it follows. */
  const load = useCallback(
    async (id: string, again = false): Promise<SessionPayload> => {
      let ended = false;
      for (let tries = 1; ; tries++) {
        const heard: BusEvent[] = [];
        const lists = fetching.current.get(id) ?? new Set();
        fetching.current.set(id, lists.add(heard));
        let res: SessionPayload;
        try {
          res = await api.getSession(id);
        } finally {
          lists.delete(heard);
          if (lists.size === 0) fetching.current.delete(id);
        }
        const { turn } = res;
        const followed = livesRef.current[id];
        // One this page is starting has no id yet: it can't have missed any.
        if (!followed || (again && followed.turnId)) {
          // A turn began or ended while this was on its way: it may be half told.
          const late = heard.some((e) => (e.type === 'turn.started' && e.seq > (turn?.seq ?? 0)) || e.type === 'turn.finished');
          ended ||= heard.some((e) => e.type === 'turn.finished');
          if (late && tries < 5) continue;
          if (turn) {
            const ahead = Date.now() - Date.parse(turn.at);
            const clock = (at: string) => Date.parse(at) + ahead;
            lastSent.current[id] = askedIn(turn);
            setFailure(id, null);
            setLive(id, { ...turn.events.reduce((t, e) => step(t, e, clock), newTurn(id)), turnId: turn.turn_id, seq: turn.seq });
            heard.forEach((e) => onEventRef.current(e));
          } else if (followed) {
            setLive(id, null);
            sendNext(id);
          } else if (ended) {
            // One that this page never followed: its queue waited for it too.
            sendNext(id);
          }
        }
        if (turn && askedIn(turn).mode === 'normal') {
          const { text, mentions: with_ } = askedIn(turn);
          res.session = withAsked(res.session, asked(turn.turn_id, text, with_));
        }
        return res;
      }
    },
    [livesRef, setLive, setFailure, sendNext]
  );

  /** A deleted chat answers and sends nothing more. */
  const forget = useCallback(
    (id: string) => {
      delete interrupts.current[id];
      waiting.current.delete(id);
      setQueue(id, null);
      setFailure(id, null);
      setLive(id, null);
    },
    [setQueue, setFailure, setLive]
  );

  /** Fetch a chat again, and show it if it is the open one. `missing`: it
   *  wasn't found a moment ago; its folder may only have been renamed. */
  const refresh = useCallback(
    async (id: string, again = false, missing = false) => {
      const res = await load(id, again).catch((e) => {
        // Deleted while events were lost; or Orchid isn't back yet.
        if (e instanceof ApiError && e.status === 404) {
          if (missing) forget(id);
          else setTimeout(() => void refreshRef.current(id, again, true), 1000);
        } else if (again) setTimeout(() => void refreshRef.current(id, true), 2000);
        return null;
      });
      if (!res || visibleSession.current !== id) return;
      setActiveSession((prev) => {
        // A message sent meanwhile is not in there yet.
        const last = prev?.id === id ? prev.messages.at(-1) : undefined;
        return livesRef.current[id] && last?.id.startsWith('u_opt_') ? withAsked(res.session, last) : res.session;
      });
    },
    [load, forget, livesRef, setActiveSession, visibleSession]
  );
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  /** Events were lost (a long pause, Orchid started again): ask for all of it. */
  const resync = useCallback(() => {
    const ids = new Set(Object.keys(livesRef.current));
    if (visibleSession.current) ids.add(visibleSession.current);
    void Promise.all([...ids].map((id) => refresh(id, true))).then(() => {
      // What they waited for may have ended unheard.
      [...waiting.current].filter((w) => !livesRef.current[w]).forEach(sendNext);
    });
  }, [livesRef, refresh, sendNext, visibleSession]);

  /** Feed every bus event here; those of no turn are ignored. */
  const onEvent = useCallback(
    (ev: BusEvent) => {
      const id = ev.session_id;
      // What was refused may be free without a turn that ended: a chat that was
      // being kept, the engine after a benchmark.
      const free = ev.type === 'session.updated' ? id : ev.type === 'engine.status' && !id && ev.data.state !== 'loading' ? '*' : undefined;
      if (free === '*') lastOver.current = performance.now();
      else if (free) lastUpdate.current[free] = performance.now();
      if (free) [...waiting.current].filter((w) => (free === '*' || w === free) && !livesRef.current[w]).forEach(sendNext);
      const ours = ev.type.startsWith('turn.') || ev.type.startsWith('agent.') || ev.type === 'engine.status';
      if (!ours || !id) return;
      // Whoever fetches this chat decides later which of these are news.
      const lists = fetching.current.get(id);
      lists?.forEach((heard) => heard.push(ev));
      // Something is over: what was refused for it can be tried again.
      if (ev.type === 'turn.finished') {
        lastOver.current = performance.now();
        [...waiting.current].filter((w) => !livesRef.current[w]).forEach(sendNext);
      }
      // Tried again, here or in another window.
      if (ev.type === 'turn.started') setFailure(id, null);
      const cur = livesRef.current[id];
      if (!cur) {
        // A chat that is open, or has messages waiting, began to answer, or
        // did, without this page.
        const matters = id === visibleSession.current || Boolean(queuesRef.current[id]?.length);
        if (!lists && matters && (ev.type === 'turn.started' || ev.type === 'turn.finished')) void refresh(id);
        return;
      }
      if (cur.turnId && ev.turn_id && ev.turn_id !== cur.turnId) return;
      if (ev.seq <= cur.seq) return;

      if (ev.type === 'turn.notice') {
        const tab = ev.data.action === 'open_hooks' ? 'hooks' : ev.data.action === 'open_mcp' ? 'mcp' : null;
        if (tab) setSettleNotice({ sessionId: id, text: String(ev.data.message || ''), tab });
        else showToast(String(ev.data.message || ''));
        return;
      }
      if (ev.type === 'turn.usage') {
        const used = Number(ev.data.context_tokens || 0);
        setActiveSession((prev) => (prev && prev.id === id ? { ...prev, used_tokens: used } : prev));
        return;
      }
      if (ev.type === 'turn.finished') {
        const msg = finishedMessage(ev.data);
        if (msg) {
          setActiveSession((prev) =>
            prev && prev.id === id && !prev.messages.some((m) => m.id === msg.id)
              ? { ...prev, messages: [...prev.messages, msg] }
              : prev
          );
        }
        if (ev.data.error_code === 'engine') {
          const last = lastSent.current[id];
          setFailure(id, {
            sessionId: id,
            modelId: String(ev.data.model_id || ''),
            error: String(ev.data.error || ''),
            diagnosis: (ev.data.diagnosis as EngineDiagnosis | null) ?? null,
            text: last?.text ?? '',
            mentions: last?.mentions ?? [],
            mode: last?.mode,
          });
        } else if (ev.data.error && ev.data.stop_reason !== 'user') showToast(String(ev.data.error));
        setLive(id, null);
        refreshSessions();
        sendNext(id);
        // Replace optimistic ids with the saved records.
        if (visibleSession.current === id) void refresh(id);
        return;
      }
      if (ev.type === 'turn.tool_result') {
        const call = ev.data.call as { artifacts_changed?: boolean } | undefined;
        if (call?.artifacts_changed) {
          api
            .listFiles(id)
            .then((r) => {
              if (visibleSession.current === id) setSessionFiles(r.files);
            })
            .catch(() => {});
        }
      }
      setLive(id, (prev) => step(prev, ev));
    },
    [livesRef, queuesRef, setLive, setFailure, sendNext, refresh, setActiveSession, setSessionFiles, showToast, refreshSessions, visibleSession]
  );
  const onEventRef = useRef(onEvent);
  onEventRef.current = onEvent;

  /** The start of a turn was refused. `message`: what it was to send, which
   *  goes to the queue when it only came too early. `queued`: it came from
   *  there, and goes back whatever the reason. */
  const notStarted = (id: string | undefined, err: unknown, message?: { text: string; mentions: string[] }, queued = false) => {
    const code = err instanceof ApiError ? err.code : '';
    const busy = code === 'turn_active' || code === 'engine_busy';
    if (id) {
      setLive(id, null);
      if (message && (busy || queued)) {
        putBack(id, message.text, message.mentions, queued);
        // It waits below, not in the chat.
        const shown = asked('', message.text, message.mentions).content;
        setActiveSession((prev) => {
          const last = prev?.id === id ? prev.messages.at(-1) : undefined;
          return prev && last?.id.startsWith('u_opt_') && last.content === shown ? { ...prev, messages: prev.messages.slice(0, -1) } : prev;
        });
        if (busy) waiting.current.add(id);
        // It was over before the refusal got here.
        if (busy && Math.max(lastOver.current, lastUpdate.current[id] ?? 0) > askedAt.current[id]) sendNext(id);
        // Without the message; and with the turn that runs there, if one does.
        else void refresh(id);
      } else {
        if (interrupts.current[id]) {
          const { text, mentions: with_ } = interrupts.current[id];
          delete interrupts.current[id];
          putBack(id, text, with_);
        }
        // A Continue or Retry: the chat as it is, and the turn that runs there.
        if (!message) void refresh(id);
      }
    }
    // One that waited already goes on waiting: its chip says so.
    if (busy && queued) return;
    const later = busy && message ? ': your message waits in the queue' : '';
    showToast(
      code === 'turn_active'
        ? `This chat is already answering${later}`
        : code === 'engine_busy'
          ? `Another turn is using the engine${later}`
          : String(err instanceof Error ? err.message : err)
    );
  };

  /** Start a turn; the first cloud send of a session asks before anything
   *  leaves the machine (spec 04 §1.1, decision 0014). */
  const startTurnConfirmingCloud = async (id: string, text: string, ments: string[], mode?: TurnMode) => {
    lastSent.current[id] = { text, mentions: ments, mode };
    askedAt.current[id] = performance.now();
    setFailure(id, null);
    try {
      return await api.startTurn(id, text, ments, mode);
    } catch (err) {
      if (!(err instanceof ApiError) || err.code !== 'cloud_confirm_required') throw err;
      const label = err.message || 'the cloud provider';
      const ok = await confirmDialog({
        title: `Send this chat to ${label}?`,
        body: `Your messages, and any files or images you @-mention, go to ${label}. Each new chat asks once (you can turn this off in Settings → General).`,
        confirmLabel: 'Send',
      });
      if (!ok) throw new Error('Not sent: cloud send was not confirmed.');
      await api.patchSession(id, { cloud_confirmed: true });
      return api.startTurn(id, text, ments, mode);
    }
  };

  /** Start a turn in an existing chat (queued and interrupting messages). */
  startOnRef.current = async (sid: string, text: string, ments: string[]) => {
    if (sending.current.has(sid)) {
      // Something else is starting there.
      setTimeout(() => void startOnRef.current(sid, text, ments), 200);
      return;
    }
    if (livesRef.current[sid]) {
      // Another window was first.
      putBack(sid, text, ments);
      return;
    }
    sending.current.add(sid);
    try {
      if (visibleSession.current === sid) {
        const optimistic = asked(String(Date.now()), text, ments);
        setActiveSession((prev) => (prev && prev.id === sid ? { ...prev, messages: [...prev.messages, optimistic] } : prev));
      }
      setLive(sid, newTurn(sid));
      const { turn_id } = await startTurnConfirmingCloud(sid, text, ments);
      setLive(sid, (prev) => ({ ...prev, turnId: turn_id }));
    } catch (err) {
      notStarted(sid, err, { text, mentions: ments }, true);
    } finally {
      sending.current.delete(sid);
    }
  };

  /** Queue for the chat whose turn is running. False when the queue is full. */
  const enqueue = (text: string, ments: string[]): boolean => {
    const sid = liveNow()?.sessionId;
    if (!sid) return false;
    if ((queuesRef.current[sid] || []).length >= queueCap) return false;
    const item = { id: `q_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`, text, mentions: ments };
    setQueue(sid, [...(queuesRef.current[sid] ?? []), item]);
    return true;
  };

  /** Stop the running turn (its partial answer is kept) and send this next. */
  const interrupt = (text: string, ments: string[]) => {
    const cur = liveNow();
    if (!cur) return;
    interrupts.current[cur.sessionId] = { id: `i_${Date.now()}`, text, mentions: ments };
    setLive(cur.sessionId, (prev) => ({ ...prev, stopping: true }));
  };

  /** A deleted chat sends nothing more. */
  const dropQueue = (sid: string) => {
    delete interrupts.current[sid];
    setQueue(sid, null);
  };

  /** Remove a queued message and return it (to edit it in the composer). */
  const takeQueued = (sid: string, id: string): QueuedMessage | undefined => {
    const item = (queuesRef.current[sid] || []).find((q) => q.id === id);
    setQueue(sid, (queuesRef.current[sid] ?? []).filter((q) => q.id !== id));
    return item;
  };

  const sendQueuedNow = (sid: string, id: string) => {
    const item = takeQueued(sid, id);
    if (!item) return;
    if (livesRef.current[sid]) interrupt(item.text, item.mentions);
    else void startOnRef.current(sid, item.text, item.mentions);
  };

  const handleSend = async (rawText: string, overrideMentions?: string[]) => {
    const currentMentions = overrideMentions ?? mentions.map((m) => m.label);
    let target = activeSession;
    // A new chat has no id until it is made.
    const place = target?.id ?? '';
    if (sending.current.has(place)) {
      if (!target) return;
      // The chat is being compacted, say: it goes out after that.
      setQueue(target.id, [...(queuesRef.current[target.id] ?? []), { id: `q_${Date.now()}`, text: rawText, mentions: currentMentions }]);
      waiting.current.add(target.id);
      if (overrideMentions === undefined) setMentions([]);
      return;
    }
    sending.current.add(place);
    try {
      if (!target) {
        const created = await createSessionFromDraft();
        target = created.session;
        setActiveSession(target);
        setSessionFiles(created.files);
        setSummaryText(created.recap);
        refreshSessions();
      }
      const optimisticUser = asked(String(Date.now()), rawText, currentMentions);
      setActiveSession((prev) => (prev ? { ...prev, messages: [...prev.messages, optimisticUser] } : prev));
      if (overrideMentions === undefined) setMentions([]);
      setLive(target.id, newTurn(target.id));
      const { turn_id } = await startTurnConfirmingCloud(target.id, rawText, currentMentions);
      setLive(target.id, (prev) => ({ ...prev, turnId: turn_id }));
    } catch (err) {
      notStarted(target?.id, err, { text: rawText, mentions: currentMentions });
    } finally {
      sending.current.delete(place);
    }
  };

  /** False when nothing was changed: the text is still the caller's. */
  const resend = async (keepCount: number, text: string, mentionsToSend: string[]): Promise<boolean> => {
    if (!activeSession || live || refusedNow()) return false;
    try {
      const res = await api.truncateSession(activeSession.id, keepCount);
      setActiveSession(res.session);
      const left = leftNote(res.left_files);
      if (left) showToast(left);
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e));
      return false;
    }
    await handleSend(text, mentionsToSend);
    return true;
  };

  const handleEditMessage = async (idx: number, newText: string, origMentions: string[]): Promise<boolean> => {
    if (!newText && origMentions.length === 0) return true;
    return resend(idx, newText, origMentions);
  };

  const handleRegenerate = async (idx: number) => {
    if (!activeSession) return;
    const msgs = activeSession.messages;
    let userIdx = idx - 1;
    while (userIdx >= 0 && msgs[userIdx].role !== 'user') userIdx--;
    if (userIdx < 0) return;
    await resend(userIdx, msgs[userIdx].content, msgs[userIdx].mentions || []);
  };

  const handleRewind = async (idx: number) => {
    if (!activeSession || live) return;
    const target = activeSession.messages[idx];
    if (!target) return;
    if (
      !(await confirmDialog({
        title: 'Rewind to here?',
        body: ['Later messages are removed, and files changed after this point go back to how they were.', mayWriteAgain(activeSession.id)].filter(Boolean).join('\n\n'),
        confirmLabel: 'Rewind',
        danger: true,
      }))
    )
      return;
    try {
      const res = await withFileRetry(() => api.rewindSession(activeSession.id, target.id));
      setActiveSession(res.session);
      showToast(leftNote(res.left_files) ?? 'Rewound conversation');
    } catch (e) {
      showToast(String(e));
    }
  };

  /** Continue a cut answer, or retry a looping one with stronger
   *  anti-repetition (spec 04 §4.3–4.4). No user message is added. */
  /** Returns true when a `compact` action compacted the chat. */
  const handleTurnAction = async (action: TurnAction): Promise<boolean> => {
    if (!activeSession || liveNow() || sending.current.has(activeSession.id) || refusedNow()) return false;
    const id = activeSession.id;
    sending.current.add(id);
    let mode: TurnMode = action === 'compact_continue' || action === 'compact' ? 'continue' : action;
    try {
      // Context full (05-agent §1 item 6): compact first, then go on.
      if (action === 'compact' || action === 'compact_continue') {
        const r = await api.compactSession(id);
        if (!r.compacted) {
          showToast(r.reason || 'Nothing to compact yet.');
          return false;
        }
        if (action === 'compact') {
          showToast('Compacted.');
          const fresh = await api.getSession(id);
          if (visibleSession.current === id) setActiveSession(fresh.session);
          return true;
        }
        mode = 'continue';
      }
      if (mode === 'retry_anti_repeat') {
        // The server replaces the looping answer; hide it right away.
        setActiveSession((prev) =>
          prev && prev.id === id && prev.messages.at(-1)?.role === 'assistant'
            ? { ...prev, messages: prev.messages.slice(0, -1) }
            : prev
        );
      }
      setLive(id, newTurn(id));
      const { turn_id } = await startTurnConfirmingCloud(id, '', [], mode);
      setLive(id, (prev) => ({ ...prev, turnId: turn_id }));
    } catch (err) {
      notStarted(id, err);
    } finally {
      sending.current.delete(id);
      if (waiting.current.has(id) && !livesRef.current[id]) sendNext(id);
    }
    return false;
  };

  const handleCancelRun = () => {
    if (activeSession) setLive(activeSession.id, (prev) => ({ ...prev, stopping: true }));
    showToast('Cancelling...');
  };

  /** Answer a question card (05 §16). */
  const answerQuestion = async (questionId: string, answer: unknown) => {
    const turnId = liveNow()?.turnId;
    if (!turnId) return;
    await api.answerQuestion(turnId, questionId, answer);
  };

  /** With `extra.alwaysAllow`, saves that entry first (05 §5); a refusal throws. */
  const approve = async (approvalId: string, approved: boolean, extra?: ApproveExtra) => {
    const turnId = liveNow()?.turnId;
    if (!turnId) return;
    await api.approveTool(turnId, approvalId, approved, extra);
  };

  /** Send the turn whose model failed to load again (after a fix). */
  const retryLoadFailure = async () => {
    const f = activeSession && failuresRef.current[activeSession.id];
    if (!f || refusedNow()) return;
    setFailure(f.sessionId, null);
    if (!f.mode || f.mode === 'normal') {
      await startOnRef.current(f.sessionId, f.text, f.mentions);
      return;
    }
    try {
      setLive(f.sessionId, newTurn(f.sessionId));
      const { turn_id } = await startTurnConfirmingCloud(f.sessionId, f.text, f.mentions, f.mode);
      setLive(f.sessionId, (prev) => ({ ...prev, turnId: turn_id }));
    } catch (err) {
      notStarted(f.sessionId, err);
    }
  };

  return {
    loadFailure: (activeSession && failures[activeSession.id]) || null,
    retryLoadFailure,
    dismissLoadFailure: () => {
      if (!activeSession) return;
      setFailure(activeSession.id, null);
      sendNext(activeSession.id);
    },
    settleNotice: settleNotice && settleNotice.sessionId === activeSession?.id ? settleNotice : null,
    dismissSettleNotice: () => setSettleNotice(null),
    /** The chats that are answering, as far as this page knows. */
    answering: Object.keys(lives),
    engineTaken: engineTaken(lives),
    streamingActive: live !== null,
    streamingMsg: live?.draft ?? null,
    setStreamingMsg: (fn: (m: ChatMessage) => ChatMessage) => {
      if (activeSession) setLive(activeSession.id, (prev) => ({ ...prev, draft: fn(prev.draft) }));
    },
    streamingStartedAt: live?.startedAt ?? null,
    statusMessage: live?.status ?? null,
    onEvent,
    load,
    resync,
    forget,
    handleSend,
    handleEditMessage,
    handleRegenerate,
    handleRewind,
    handleCancelRun,
    handleTurnAction,
    approve,
    answerQuestion,
    queued: activeSession ? queues[activeSession.id] || [] : [],
    queueCap,
    enqueue,
    interrupt,
    takeQueued,
    dropQueue,
    sendQueuedNow,
  };
}
