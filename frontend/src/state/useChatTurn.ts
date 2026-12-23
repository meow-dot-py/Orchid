import { useCallback, useRef, useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import { api, ApiError, finishedMessage, type SessionPayload } from '../api/client';
import { leftNote, withFileRetry } from '../ui/retry';
import type { ApproveExtra, ChatMessage, EngineDiagnosis, MentionItem, SessionDetail, SessionFileInfo } from '../api/types';
import type { BusEvent, TurnAction, TurnMode } from '../api/wire';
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
}

/**
 * Chat turns over API v2: `POST /sessions/{id}/turns` starts a turn and every
 * update arrives as a bus event (spec 06 §3), filtered here by session. The
 * live draft belongs to the turn's session, so switching sessions mid-turn
 * never mixes streams.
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
  queueCap,
}: Deps) {
  const [live, setLive] = useState<LiveTurn | null>(null);
  // Per-chat queues, and at most one interrupting message per chat, sent
  // as soon as the turn it stopped has finished.
  const [queues, setQueues] = useState<Record<string, QueuedMessage[]>>({});
  const queuesRef = useRef(queues);
  queuesRef.current = queues;
  const interrupts = useRef<Record<string, QueuedMessage>>({});
  const startOnRef = useRef<(sid: string, text: string, ments: string[]) => Promise<void>>(async () => {});
  const liveRef = useRef<LiveTurn | null>(null);
  liveRef.current = live;
  const sending = useRef(false);
  const [loadFailure, setLoadFailure] = useState<LoadFailure | null>(null);
  /** Something to settle in Settings: a hook (05 §18), a server's tools (§19). */
  const [settleNotice, setSettleNotice] = useState<{ sessionId: string; text: string; tab: 'hooks' | 'mcp' } | null>(null);
  /** What the last turn start sent, for Retry after a failed load. */
  const lastSent = useRef<{ sessionId: string; text: string; mentions: string[]; mode?: TurnMode } | null>(null);

  /** Feed every bus event here; non-turn events are ignored. */
  const onEvent = useCallback(
    (ev: BusEvent) => {
      const cur = liveRef.current;
      const ours = ev.type.startsWith('turn.') || ev.type.startsWith('agent.');
      if (!ours || !cur || ev.session_id !== cur.sessionId) return;
      if (cur.turnId && ev.turn_id && ev.turn_id !== cur.turnId) return;

      if (ev.type === 'turn.notice') {
        const tab = ev.data.action === 'open_hooks' ? 'hooks' : ev.data.action === 'open_mcp' ? 'mcp' : null;
        if (tab) setSettleNotice({ sessionId: cur.sessionId, text: String(ev.data.message || ''), tab });
        else showToast(String(ev.data.message || ''));
        return;
      }
      if (ev.type === 'turn.usage') {
        const used = Number(ev.data.context_tokens || 0);
        setActiveSession((prev) => (prev && prev.id === cur.sessionId ? { ...prev, used_tokens: used } : prev));
        return;
      }
      if (ev.type === 'turn.finished') {
        const msg = finishedMessage(ev.data);
        if (msg) {
          setActiveSession((prev) =>
            prev && prev.id === cur.sessionId && !prev.messages.some((m) => m.id === msg.id)
              ? { ...prev, messages: [...prev.messages, msg] }
              : prev
          );
        }
        if (ev.data.error_code === 'engine') {
          const last = lastSent.current?.sessionId === cur.sessionId ? lastSent.current : null;
          setLoadFailure({
            sessionId: cur.sessionId,
            modelId: String(ev.data.model_id || ''),
            error: String(ev.data.error || ''),
            diagnosis: (ev.data.diagnosis as EngineDiagnosis | null) ?? null,
            text: last?.text ?? '',
            mentions: last?.mentions ?? [],
            mode: last?.mode,
          });
        } else if (ev.data.error && ev.data.stop_reason !== 'user') showToast(String(ev.data.error));
        setLive(null);
        // The next queued message starts before React re-renders: the ref
        // must already say no turn is running.
        liveRef.current = null;
        refreshSessions();
        // Next for this chat: an interrupting message first, else the queue.
        {
          const sid = cur.sessionId;
          let next: QueuedMessage | undefined = interrupts.current[sid];
          if (next) {
            delete interrupts.current[sid];
          } else if ((queuesRef.current[sid] || []).length > 0) {
            next = queuesRef.current[sid][0];
            setQueues((prev) => ({ ...prev, [sid]: (prev[sid] || []).slice(1) }));
          }
          if (next) {
            const msg = next;
            setTimeout(() => void startOnRef.current(sid, msg.text, msg.mentions), 0);
          }
        }
        // Replace optimistic ids with the saved records.
        const id = cur.sessionId;
        if (visibleSession.current === id) {
          api
            .getSession(id)
            .then((res) => {
              if (visibleSession.current === id) setActiveSession(res.session);
            })
            .catch(() => {});
        }
        return;
      }
      if (ev.type === 'turn.tool_result') {
        const call = ev.data.call as { artifacts_changed?: boolean } | undefined;
        if (call?.artifacts_changed) {
          const id = cur.sessionId;
          api
            .listFiles(id)
            .then((r) => {
              if (visibleSession.current === id) setSessionFiles(r.files);
            })
            .catch(() => {});
        }
      }
      setLive((prev) => {
        if (!prev) return prev;
        const draft = applyTurnEvent(prev.draft, ev);
        const thinking = ev.type === 'turn.delta' && ev.data.channel === 'thinking';
        return {
          ...prev,
          turnId: prev.turnId ?? ev.turn_id ?? null,
          draft,
          startedAt: prev.startedAt ?? (thinking ? Date.now() : null),
          status: ev.type === 'turn.delta' ? null : prev.status,
        };
      });
    },
    [setActiveSession, setSessionFiles, showToast, refreshSessions, visibleSession]
  );

  /** Engine loading notices shown while the turn waits for the model. */
  const onEngineStatus = useCallback((data: Record<string, unknown>) => {
    setLive((prev) =>
      prev ? { ...prev, status: data.state === 'loading' ? String(data.message || 'Loading model...') : null } : prev
    );
  }, []);

  /** Start a turn; the first cloud send of a session asks before anything
   *  leaves the machine (spec 04 §1.1, decision 0014). */
  const startTurnConfirmingCloud = async (id: string, text: string, ments: string[], mode?: TurnMode) => {
    lastSent.current = { sessionId: id, text, mentions: ments, mode };
    setLoadFailure(null);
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
    if (sending.current || liveRef.current) {
      // Something else is starting: put it back at the head of the queue.
      setQueues((prev) => ({ ...prev, [sid]: [{ id: `q_${Date.now()}`, text, mentions: ments }, ...(prev[sid] || [])] }));
      return;
    }
    sending.current = true;
    try {
      if (visibleSession.current === sid) {
        const optimistic: ChatMessage = { id: `u_opt_${Date.now()}`, role: 'user', content: text || '(referenced files)', mentions: ments };
        setActiveSession((prev) => (prev && prev.id === sid ? { ...prev, messages: [...prev.messages, optimistic] } : prev));
      }
      setLive({ sessionId: sid, turnId: null, draft: emptyDraft('pending'), startedAt: null, status: null });
      const { turn_id } = await startTurnConfirmingCloud(sid, text, ments);
      setLive((prev) => (prev && prev.sessionId === sid ? { ...prev, turnId: turn_id } : prev));
    } catch (err) {
      setLive(null);
      showToast(String(err instanceof Error ? err.message : err));
    } finally {
      sending.current = false;
    }
  };

  /** Queue for the chat whose turn is running. False when the queue is full. */
  const enqueue = (text: string, ments: string[]): boolean => {
    const sid = liveRef.current?.sessionId;
    if (!sid) return false;
    if ((queuesRef.current[sid] || []).length >= queueCap) return false;
    const item = { id: `q_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`, text, mentions: ments };
    setQueues((prev) => ({ ...prev, [sid]: [...(prev[sid] || []), item] }));
    return true;
  };

  /** Stop the running turn (its partial answer is kept) and send this next. */
  const interrupt = (text: string, ments: string[]) => {
    const cur = liveRef.current;
    if (!cur) return;
    interrupts.current[cur.sessionId] = { id: `i_${Date.now()}`, text, mentions: ments };
    if (cur.turnId) api.cancelTurn(cur.turnId).catch(() => {});
  };

  /** A deleted chat sends nothing more. */
  const dropQueue = (sid: string) => {
    delete interrupts.current[sid];
    queuesRef.current = { ...queuesRef.current, [sid]: [] };
    setQueues((prev) => ({ ...prev, [sid]: [] }));
  };

  /** Remove a queued message and return it (to edit it in the composer). */
  const takeQueued = (sid: string, id: string): QueuedMessage | undefined => {
    const item = (queuesRef.current[sid] || []).find((q) => q.id === id);
    setQueues((prev) => ({ ...prev, [sid]: (prev[sid] || []).filter((q) => q.id !== id) }));
    return item;
  };

  const sendQueuedNow = (sid: string, id: string) => {
    const item = takeQueued(sid, id);
    if (item) interrupt(item.text, item.mentions);
  };

  const handleSend = async (rawText: string, overrideMentions?: string[]) => {
    if (sending.current) return;
    sending.current = true;
    const currentMentions = overrideMentions ?? mentions.map((m) => m.label);
    try {
      let target = activeSession;
      if (!target) {
        const created = await createSessionFromDraft();
        target = created.session;
        setActiveSession(target);
        setSessionFiles(created.files);
        setSummaryText(created.recap);
        refreshSessions();
      }
      const optimisticUser: ChatMessage = {
        id: `u_opt_${Date.now()}`,
        role: 'user',
        content: rawText || '(referenced files)',
        mentions: currentMentions,
      };
      setActiveSession((prev) => (prev ? { ...prev, messages: [...prev.messages, optimisticUser] } : prev));
      if (overrideMentions === undefined) setMentions([]);
      setLive({ sessionId: target.id, turnId: null, draft: emptyDraft('pending'), startedAt: null, status: null });
      const { turn_id } = await startTurnConfirmingCloud(target.id, rawText, currentMentions);
      setLive((prev) => (prev && prev.sessionId === target!.id ? { ...prev, turnId: turn_id } : prev));
    } catch (err) {
      setLive(null);
      const busy = err instanceof ApiError && (err.code === 'engine_busy' || err.code === 'turn_active');
      showToast(busy ? 'Another turn is using the engine' : String(err instanceof Error ? err.message : err));
    } finally {
      sending.current = false;
    }
  };

  const resend = async (keepCount: number, text: string, mentionsToSend: string[]) => {
    if (!activeSession || live) return;
    try {
      const res = await api.truncateSession(activeSession.id, keepCount);
      setActiveSession(res.session);
      const left = leftNote(res.left_files);
      if (left) showToast(left);
      await handleSend(text, mentionsToSend);
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleEditMessage = async (idx: number, newText: string, origMentions: string[]) => {
    if (!newText && origMentions.length === 0) return;
    await resend(idx, newText, origMentions);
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
    if (!activeSession || liveRef.current || sending.current) return false;
    sending.current = true;
    const id = activeSession.id;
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
      setLive({ sessionId: id, turnId: null, draft: emptyDraft('pending'), startedAt: null, status: null });
      const { turn_id } = await startTurnConfirmingCloud(id, '', [], mode);
      setLive((prev) => (prev && prev.sessionId === id ? { ...prev, turnId: turn_id } : prev));
    } catch (err) {
      setLive(null);
      const busy = err instanceof ApiError && (err.code === 'engine_busy' || err.code === 'turn_active');
      showToast(busy ? 'Another turn is using the engine' : String(err instanceof Error ? err.message : err));
    } finally {
      sending.current = false;
    }
    return false;
  };

  const handleCancelRun = () => {
    const turnId = liveRef.current?.turnId;
    if (turnId) api.cancelTurn(turnId).catch(() => {});
    showToast('Cancelling...');
  };

  /** Answer a question card (05 §16). */
  const answerQuestion = async (questionId: string, answer: unknown) => {
    const turnId = liveRef.current?.turnId;
    if (!turnId) return;
    await api.answerQuestion(turnId, questionId, answer);
  };

  /** With `extra.alwaysAllow`, saves that entry first (05 §5); a refusal throws. */
  const approve = async (approvalId: string, approved: boolean, extra?: ApproveExtra) => {
    const turnId = liveRef.current?.turnId;
    if (!turnId) return;
    await api.approveTool(turnId, approvalId, approved, extra);
  };

  /** Send the turn whose model failed to load again (after a fix). */
  const retryLoadFailure = async () => {
    const f = loadFailure;
    if (!f) return;
    setLoadFailure(null);
    if (!f.mode || f.mode === 'normal') {
      await startOnRef.current(f.sessionId, f.text, f.mentions);
      return;
    }
    try {
      setLive({ sessionId: f.sessionId, turnId: null, draft: emptyDraft('pending'), startedAt: null, status: null });
      const { turn_id } = await startTurnConfirmingCloud(f.sessionId, f.text, f.mentions, f.mode);
      setLive((prev) => (prev && prev.sessionId === f.sessionId ? { ...prev, turnId: turn_id } : prev));
    } catch (err) {
      setLive(null);
      showToast(String(err instanceof Error ? err.message : err));
    }
  };

  return {
    loadFailure: loadFailure && activeSession && loadFailure.sessionId === activeSession.id ? loadFailure : null,
    retryLoadFailure,
    dismissLoadFailure: () => setLoadFailure(null),
    settleNotice: settleNotice && settleNotice.sessionId === activeSession?.id ? settleNotice : null,
    dismissSettleNotice: () => setSettleNotice(null),
    turnSession: live?.sessionId ?? null,
    streamingActive: live !== null,
    streamingMsg: live?.draft ?? null,
    setStreamingMsg: (fn: (m: ChatMessage | null) => ChatMessage | null) =>
      setLive((prev) => (prev ? { ...prev, draft: fn(prev.draft) ?? prev.draft } : prev)),
    streamingStartedAt: live?.startedAt ?? null,
    statusMessage: live?.status ?? null,
    onEvent,
    onEngineStatus,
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
