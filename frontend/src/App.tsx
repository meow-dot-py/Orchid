import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { withMeta } from './api/adapter';
import { api, subscribeEvents } from './api/client';
import { isDesktopWindow } from './ui/desktop';
import type { BusEvent, SessionMetaWire } from './api/wire';
import type {
  SkillInfo,
  AppConfig,
  BackgroundProcess,
  CommandData,
  EngineStatus,
  FamilyEffort,
  FlavorData,
  MentionItem,
  ModelProfile,
  PresetData,
  SamplersConfig,
  SessionDetail,
  SessionFileInfo,
  SessionSummary,
  ProviderInfo,
  ProviderPreset,
  TaskList,
  EditionInfo,
  TerminalInfo,
} from './api/types';
import { ChatStream } from './features/chat/ChatStream';
import { EngineDiagnosisCard } from './features/chat/EngineDiagnosisCard';
import { refreshModelFit } from './state/modelFit';
import { visionOf } from './state/vision';
import { mcpUpdated } from './state/mcp';
import { onDownloadProgress, refreshDownloads } from './state/downloads';
import { Composer } from './features/composer/Composer';
import { ArtifactsDrawer } from './features/panels/ArtifactsDrawer';
import { SettingsModal, type SettingsTab } from './features/settings/SettingsModal';
import { Sidebar } from './features/sidebar/Sidebar';
import { TopBar } from './features/topbar/TopBar';
import { CommandPalette, type PaletteItem } from './ui/CommandPalette';
import { FindBar } from './ui/FindBar';
import { timeBucket, UNSET_SAMPLERS } from './state/drafts';
import { applyApproval, applyQuestionAnswer } from './state/streamEvents';
import { useChatTurn } from './state/useChatTurn';
import { useDraftSettings } from './state/useDraftSettings';
import { useToast } from './state/useToast';
import { confirmDialog, DialogHost } from './ui/dialog';
import { forgetRunning, onProcess, onShowPanel, onTerminalEnded, refreshRunning, whatRuns } from './state/running';
import { isPanelKey } from './features/terminal/keys';

const TerminalPanel = lazy(() => import('./features/terminal/TerminalPanel'));
const TERMINAL_OPEN_KEY = 'orchid.terminal.open';
/** A command that ended by itself after less isn't worth a notification. */
const LONG_RUN_MS = 60_000;

/** Placeholder until /api/bootstrap delivers data/flavor.json. */
const UNSET_FLAVOR: FlavorData = { greetings: {}, thinking_words: [], thinking_rotation_ms: 1000 };

const UNSET_ENGINE: EngineStatus = {
  state: 'idle',
  model_id: null,
  model_label: null,
  ctx: 0,
  vision: false,
  error: null,
  uptime_s: 0,
};

export default function App() {
  const [sidebarOpen, setSidebarOpen] = useState(() => window.innerWidth >= 1024);
  const [drawerOpen, setDrawerOpen] = useState(() => window.innerWidth >= 1024);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>('general');

  const [config, setConfig] = useState<AppConfig | null>(null);
  // Something other than this page's Settings changed the config.
  const refreshConfig = useCallback(() => {
    api.getConfig().then(setConfig).catch(() => {});
  }, []);
  useEffect(() => {
    if (settingsOpen) refreshConfig();
  }, [settingsOpen, refreshConfig]);
  const [models, setModels] = useState<ModelProfile[]>([]);
  const [familyEfforts, setFamilyEfforts] = useState<FamilyEffort[]>([]);
  // Downloads saved by an earlier run (paused ones resume from Settings).
  useEffect(() => {
    void refreshDownloads();
  }, []);
  // Fit badges follow the models and the engine choice (04-inference §3.3).
  const fitKey = JSON.stringify([models, config?.engine, config?.engine_device, config?.engine_fit]);
  useEffect(() => {
    if (models.length) void refreshModelFit();
  }, [fitKey]); // eslint-disable-line react-hooks/exhaustive-deps
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [providerPresets, setProviderPresets] = useState<ProviderPreset[]>([]);
  const [edition, setEdition] = useState<EditionInfo | undefined>(undefined);
  const [apiVersion, setApiVersion] = useState<number | undefined>(undefined);
  const [presets, setPresets] = useState<PresetData[]>([]);
  const [commands, setCommands] = useState<CommandData[]>([]);
  // This chat's skills (05 §15), for `/name`; reread when Settings closes.
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [flavor, setFlavor] = useState<FlavorData>(UNSET_FLAVOR);
  const [fallbackSamplers, setFallbackSamplers] = useState<SamplersConfig>(UNSET_SAMPLERS);
  const [engine, setEngine] = useState<EngineStatus>(UNSET_ENGINE);

  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  // Open incognito chats (05 §17), apart from the saved ones: what is built
  // on `sessions` (palette, @recap picker) can't show them.
  const [incognitoSessions, setIncognitoSessions] = useState<SessionSummary[]>([]);
  const refreshSessions = useCallback(() => {
    api
      .listSessions()
      .then((r) => {
        setSessions(r.sessions);
        setIncognitoSessions(r.incognito ?? []);
      })
      .catch(() => {});
  }, []);
  /** The next new chat is incognito. */
  const [incognitoDraft, setIncognitoDraft] = useState(false);
  const [uiMode, setUiMode] = useState('window');
  const [activeSession, setActiveSession] = useState<SessionDetail | null>(null);
  const [sessionFiles, setSessionFiles] = useState<SessionFileInfo[]>([]);
  const [summaryText, setSummaryText] = useState('');
  const [editingPreset, setEditingPreset] = useState<PresetData | null>(null);
  const [focusedFile, setFocusedFile] = useState<string | null>(null);
  const [mentions, setMentions] = useState<MentionItem[]>([]);

  const visibleSession = useRef<string | undefined>(undefined);
  const openingSession = useRef<string | null>(null);
  visibleSession.current = activeSession?.id;

  const [greetingIdx, setGreetingIdx] = useState(0);
  const { toast, showToast } = useToast();

  const patchActive = useCallback(
    async (patch: Partial<SessionDetail>) => {
      if (!activeSession) return;
      const meta = await api.patchSession(activeSession.id, patch);
      setActiveSession((prev) => (prev && prev.id === meta.id ? withMeta(prev, meta) : prev));
    },
    [activeSession]
  );

  const drafts = useDraftSettings({
    config,
    models,
    familyEfforts,
    presets,
    fallbackSamplers,
    activeSession,
    patchActive,
    showToast,
  });
  const { initFromBootstrap, syncFromSession } = drafts;
  const sessionDefaults = config?.session_defaults;

  /** Provider label when the current chat (or the draft) uses a cloud model. */
  const cloudLabel = useMemo(() => {
    const id = activeSession?.model_id || drafts.modelId;
    const m = models.find((x) => x.id === id);
    if (!m || !m.provider || m.provider === 'local') return null;
    return providers.find((p) => p.id === m.provider)?.label || m.provider;
  }, [activeSession?.model_id, drafts.modelId, models, providers]);
  /** The chat's provider runs on this PC (decision 0032). */
  const cloudOnThisPc = useMemo(() => {
    const id = activeSession?.model_id || drafts.modelId;
    const m = models.find((x) => x.id === id);
    return Boolean(m && providers.find((p) => p.id === m.provider)?.on_this_pc);
  }, [activeSession?.model_id, drafts.modelId, models, providers]);

  const chat = useChatTurn({
    activeSession,
    setActiveSession,
    mentions,
    setMentions,
    createSessionFromDraft: () => drafts.createSessionFromDraft(incognitoDraft),
    visibleSession,
    refreshSessions,
    setSessionFiles,
    setSummaryText,
    showToast,
    queueCap: config?.limits?.queue_max_per_chat ?? 0,
  });
  const {
    turnSession,
    streamingActive,
    streamingMsg,
    setStreamingMsg,
    streamingStartedAt,
    statusMessage,
    handleSend,
    handleEditMessage,
    handleRegenerate,
    handleRewind,
    handleCancelRun,
  } = chat;
  const [eventSeq, setEventSeq] = useState<number | null>(null);
  /** Bumped when the visible chat's files may have changed. */
  const [panelTick, setPanelTick] = useState(0);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [findOpen, setFindOpen] = useState(false);
  // UI zoom (checklist I3), remembered.
  const [zoom, setZoom] = useState(() => Number(localStorage.getItem('orchid.zoom')) || 1);
  useEffect(() => {
    (document.documentElement.style as CSSStyleDeclaration & { zoom: string }).zoom = String(zoom);
    localStorage.setItem('orchid.zoom', String(zoom));
  }, [zoom]);
  const [drawerMax, setDrawerMax] = useState(false);
  // The panel under the chat (05-agent §21), open or not as it was left.
  const [terminalOpen, setTerminalOpen] = useState(() => localStorage.getItem(TERMINAL_OPEN_KEY) === 'true');
  useEffect(() => localStorage.setItem(TERMINAL_OPEN_KEY, String(terminalOpen)), [terminalOpen]);
  /** What the user asked the panel for, in which chat: a tab, or a terminal. */
  const [terminalAsk, setTerminalAsk] = useState<{ chat?: string; tab?: string } | null>(null);
  const toggleTerminal = useCallback(() => {
    if (!visibleSession.current) {
      showToast('A new chat has a terminal after its first message');
      return;
    }
    setTerminalOpen((open) => !open);
    setTerminalAsk({ chat: visibleSession.current });
    // Back to the message box when it closes; an open terminal takes the keys itself.
    setTimeout(() => {
      if (document.activeElement === document.body) (document.querySelector('main textarea') as HTMLTextAreaElement | null)?.focus();
    }, 0);
  }, [showToast]);
  useEffect(
    () =>
      onShowPanel((ask) => {
        setTerminalOpen(true);
        setTerminalAsk({ ...ask, chat: visibleSession.current });
      }),
    []
  );
  const activeId = activeSession?.id;
  useEffect(() => {
    // Another chat, and coming back later, asks for nothing.
    setTerminalAsk(null);
    if (activeId) void refreshRunning(activeId);
  }, [activeId]);

  useEffect(() => {
    api
      .bootstrap()
      .then((data) => {
        setConfig(data.config);
        setModels(data.models);
        setFamilyEfforts(data.family_efforts || []);
        setProviders(data.providers || []);
        setProviderPresets(data.provider_presets || []);
        data.processes?.forEach((p) => onProcess(p.session_id, p.process));
        setEdition(data.edition);
        setApiVersion(data.api_version);
        setPresets(data.presets);
        if (data.preset_errors?.length) showToast(data.preset_errors.join(' · '));
        setCommands(data.commands);
        setFlavor(data.flavor);
        setFallbackSamplers(data.fallback_samplers);
        setEngine(data.engine);
        setSessions(data.sessions);
        setIncognitoSessions(data.incognito_sessions ?? []);
        setUiMode(data.ui_mode || 'window');
        initFromBootstrap(data);
        setEventSeq(data.event_seq);

        const pool = data.flavor.greetings[timeBucket()] || [];
        if (pool.length) setGreetingIdx(Math.floor(Math.random() * pool.length));
      })
      .catch((err) => showToast(`Bootstrap failed: ${err.message}`));
  }, [showToast, initFromBootstrap]);

  // Poll engine status while loading
  useEffect(() => {
    if (engine.state !== 'loading') return;
    const t = setInterval(() => {
      api.engineStatus().then(setEngine).catch(() => {});
    }, 600);
    return () => clearInterval(t);
  }, [engine.state]);

  useEffect(() => {
    if (settingsOpen) return;
    api.listSkills(activeSession?.id).then((r) => setSkills(r.skills)).catch(() => setSkills([]));
    // A skill can need a permission this chat has off.
  }, [activeSession?.id, activeSession?.permissions?.agents, settingsOpen]);

  const enterEmptyState = useCallback((incognito = false) => {
    setIncognitoDraft(incognito);
    openingSession.current = null;
    visibleSession.current = undefined;
    setActiveSession(null);
    setSessionFiles([]);
    setSummaryText('');
    setMentions([]);
    const pool = flavor.greetings[timeBucket()] || [];
    if (pool.length) setGreetingIdx(Math.floor(Math.random() * pool.length));
  }, [flavor]);

  const openSession = useCallback(
    async (id: string) => {
      openingSession.current = id;
      try {
        const res = await api.getSession(id);
        if (openingSession.current !== id) return;
        setActiveSession(res.session);
        setSessionFiles(res.files);
        setSummaryText(res.recap);
        setMentions([]);
        setEditingPreset(null);
        syncFromSession(res.session);
      } catch (e) {
        showToast(String(e));
      }
    },
    [showToast, syncFromSession]
  );

  /** A Windows notification when Orchid needs you and the window is not
   *  focused (checklist I4). Permission is asked the first time. */
  // Read through a ref: the event subscription below is created once.
  const configRef = useRef(config);
  configRef.current = config;
  const notifyIfAway = (title: string, body: string) => {
    if (!configRef.current?.notifications || document.hasFocus()) return;
    // Orchid's window: a native Windows notification (WebView2 shows no web
    // ones). A normal browser: the web Notification API, if allowed.
    if (isDesktopWindow()) {
      api.notify(title, body).catch(() => {});
      return;
    }
    if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
      new Notification(title, { body, icon: '/orchid.svg', silent: false });
    }
  };

  // One event stream for the whole app (spec 06 §3); turn events go to the
  // chat hook, everything else keeps sidebar, engine pill and files in sync.
  const { onEvent: onTurnEvent, onEngineStatus } = chat;
  useEffect(() => {
    if (eventSeq === null) return;
    const handle = (ev: BusEvent) => {
      onTurnEvent(ev);
      const visible = visibleSession.current;
      switch (ev.type) {
        case 'engine.status':
          setEngine((prev) => ({ ...prev, ...(ev.data as Partial<EngineStatus>) }));
          onEngineStatus(ev.data);
          break;
        case 'session.deleted':
          if (ev.session_id) forgetRunning(ev.session_id);
          refreshSessions();
          break;
        case 'session.created':
          refreshSessions();
          break;
        case 'session.updated': {
          refreshSessions();
          const meta = ev.data.session as SessionMetaWire | undefined;
          if (meta && meta.id === visible) {
            setActiveSession((prev) => (prev && prev.id === meta.id ? withMeta(prev, meta) : prev));
          }
          break;
        }
        case 'process.started':
          if (ev.session_id) onProcess(ev.session_id, ev.data.process as BackgroundProcess);
          break;
        case 'process.ended': {
          if (!ev.session_id) break;
          const p = ev.data.process as BackgroundProcess;
          const before = onProcess(ev.session_id, p);
          // Files it wrote between answers show in Files, not in Changes.
          if (ev.session_id === visible) {
            api.listFiles(ev.session_id).then((r) => setSessionFiles(r.files)).catch(() => {});
            setPanelTick((t) => t + 1);
          }
          const ran = Date.parse(p.ended_at ?? '') - Date.parse(p.started_at);
          // Once: what it left behind may end later, with an event of its own.
          // Not the command: Windows keeps notifications, also an incognito chat's.
          if (p.state !== 'stopped' && before?.state !== 'left' && ran > LONG_RUN_MS) {
            notifyIfAway('A background command ended', `It ran for ${Math.round(ran / 60_000)} min${p.exit_code ? ` and ended with code ${p.exit_code}` : ''}.`);
          }
          break;
        }
        case 'terminal.ended':
          if (ev.session_id) onTerminalEnded(ev.session_id, ev.data.terminal as TerminalInfo);
          break;
        case 'mcp.updated':
          mcpUpdated();
          break;
        case 'download.progress':
          onDownloadProgress(ev.data);
          break;
        case 'download.finished':
          void refreshDownloads();
          // A finished model download added entries to models.json.
          if (ev.data.ok && ev.data.kind === 'model') {
            api.getModels().then((r) => setModels(r.models)).catch(() => {});
            showToast('Model downloaded and added to Settings → Models');
          } else if (ev.data.ok && ev.data.kind === 'engine') {
            showToast('Engine downloaded: pick it in Settings → Engine');
          } else if (!ev.data.ok && ev.data.error && ev.data.error !== 'paused' && ev.data.error !== 'cancelled') {
            showToast(`Download failed: ${String(ev.data.error)}`);
          }
          break;
        case 'files.changed':
          if (ev.session_id && ev.session_id === visible) {
            api.listFiles(ev.session_id).then((r) => setSessionFiles(r.files)).catch(() => {});
            setPanelTick((t) => t + 1);
          }
          break;
        case 'turn.approval_required':
          notifyIfAway('Orchid needs your approval', 'A tool is waiting for you to allow it.');
          break;
        case 'turn.question':
          notifyIfAway('Orchid has a question', 'The model is waiting for your answer.');
          break;
        case 'turn.finished':
        case 'checkpoint.undone':
        case 'checkpoint.redone':
          if (ev.type === 'turn.finished' && ev.data.stop_reason !== 'user') {
            notifyIfAway('Answer ready', 'Orchid finished answering.');
          }
          // Changes panel, tree badges and files/ follow the turn's writes.
          if (ev.session_id && ev.session_id === visible) {
            setPanelTick((t) => t + 1);
            api.listFiles(ev.session_id).then((r) => setSessionFiles(r.files)).catch(() => {});
          }
          break;
        case 'tasks.updated':
          if (ev.session_id && ev.session_id === visible) {
            const tasks = ev.data.tasks as TaskList;
            setActiveSession((prev) => (prev && prev.id === ev.session_id ? { ...prev, tasks } : prev));
          }
          break;
        case 'sync.reset':
          refreshSessions();
          if (visible) {
            void refreshRunning(visible);
            api.getSession(visible).then((res) => setActiveSession(res.session)).catch(() => {});
          }
          break;
      }
    };
    return subscribeEvents(eventSeq, handle);
  }, [eventSeq, onTurnEvent, onEngineStatus, refreshSessions]);

  useEffect(() => {
    // Browsers write page titles to their history (03 §3.3): only a tab in
    // the user's own browser names the chat, and never an incognito one.
    const tab = uiMode === 'browser' || uiMode === 'none';
    document.title = tab && activeSession && !activeSession.incognito ? `Orchid — ${activeSession.title}` : 'Orchid';
  }, [uiMode, activeSession?.title, activeSession?.incognito]);

  // Global keyboard shortcuts
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setSettingsOpen(false);
      } else if (isPanelKey(e)) {
        e.preventDefault();
        if (!e.repeat) toggleTerminal();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'b') {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      } else if ((e.ctrlKey || e.metaKey) && e.key === '\\') {
        e.preventDefault();
        setDrawerOpen((v) => !v);
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n') {
        e.preventDefault();
        enterEmptyState(e.shiftKey);
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if ((e.ctrlKey || e.metaKey) && e.key === '/') {
        e.preventDefault();
        setSettingsTab('shortcuts');
        setSettingsOpen(true);
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'l') {
        e.preventDefault();
        (document.querySelector('main textarea') as HTMLTextAreaElement | null)?.focus();
      } else if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        setFindOpen(true);
      } else if ((e.ctrlKey || e.metaKey) && (e.key === '=' || e.key === '+')) {
        e.preventDefault();
        setZoom((z) => Math.min(2, Math.round((z + 0.1) * 10) / 10));
      } else if ((e.ctrlKey || e.metaKey) && e.key === '-') {
        e.preventDefault();
        setZoom((z) => Math.max(0.6, Math.round((z - 0.1) * 10) / 10));
      } else if ((e.ctrlKey || e.metaKey) && e.key === '0') {
        e.preventDefault();
        setZoom(1);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [enterEmptyState, toggleTerminal]);

  // In Orchid's own window, the browser shows through in two places: its
  // right-click menu (Back, Refresh, Print) and its keys (F5, Ctrl+R, Ctrl+P,
  // Alt+arrows). Text fields and selected text keep the copy/paste menu.
  useEffect(() => {
    if (!isDesktopWindow()) return;
    const onMenu = (e: MouseEvent) => {
      const t = e.target as HTMLElement | null;
      const editable = t?.closest('input, textarea, [contenteditable="true"]');
      const selected = (window.getSelection()?.toString() || '').trim().length > 0;
      if (!editable && !selected) e.preventDefault();
    };
    const onKey = (e: KeyboardEvent) => {
      const k = e.key.toLowerCase();
      const reload = k === 'f5' || ((e.ctrlKey || e.metaKey) && k === 'r');
      const print = (e.ctrlKey || e.metaKey) && k === 'p';
      const nav = e.altKey && (k === 'arrowleft' || k === 'arrowright');
      if (reload || print || nav) e.preventDefault();
    };
    window.addEventListener('contextmenu', onMenu);
    window.addEventListener('keydown', onKey, true);
    return () => {
      window.removeEventListener('contextmenu', onMenu);
      window.removeEventListener('keydown', onKey, true);
    };
  }, []);

  /** Vision for the draft model and this chat (04-inference §2.4). */
  const vision = visionOf(models.find((m) => m.id === drafts.modelId), providers, providerPresets, config, drafts.visionMode);

  /** Load the draft model; on failure re-read the real engine state. */
  const loadEngine = async (vision: boolean, pending: string, ready?: string) => {
    // A cloud model never goes to the local engine.
    const target = models.find((m) => m.id === drafts.modelId);
    if (target && target.provider && target.provider !== 'local') return null;
    setEngine((e) => ({ ...e, state: 'loading' }));
    showToast(pending);
    try {
      const st = await api.engineLoad(drafts.modelId, drafts.ctx, vision);
      setEngine(st);
      if (ready) showToast(ready);
      return st;
    } catch (err) {
      const st = await api.engineStatus();
      setEngine(st);
      showToast(String(err));
      return null;
    }
  };

  const handleToggleEngine = async () => {
    if (cloudLabel && engine.state !== 'ready' && engine.state !== 'loading') return;
    if (engine.state === 'ready' || engine.state === 'loading') {
      const st = await api.engineUnload();
      setEngine(st);
      showToast('Unloaded llama-server · VRAM freed');
      return;
    }
    if (!drafts.modelId) {
      setSettingsTab('models');
      setSettingsOpen(true);
      showToast('Configure a GGUF model first');
      return;
    }
    await loadEngine(vision.on, 'Spawning llama-server (Vulkan)...', 'Model ready on Vulkan');
  };

  const handleSlashCommand = async (cmd: string) => {
    if (cmd === '/plan') {
      const next = !drafts.planMode;
      drafts.setPlanMode(next);
      if (activeSession) await patchActive({ plan_mode: next });
      showToast(next ? 'Plan Mode ON (read-only overlay)' : 'Plan Mode OFF (overrides restored)');
    } else if (cmd === '/vision') {
      // Vision belongs to the model; /vision only turns a local projector on
      // or off for this chat (04-inference §2.4).
      if (!vision.canSee) {
        showToast("This model can't see images (Settings → Models)");
        return;
      }
      if (vision.kind === 'cloud') {
        showToast('This model always gets images: nothing to turn on');
        return;
      }
      const next = !vision.on;
      // Back to the model's own setting when that is what the user picked.
      const choice = next === (vision.kind === 'always') ? null : next;
      drafts.setVisionMode(choice);
      if (activeSession) await patchActive({ vision: choice });
      if (drafts.modelId && (engine.state === 'ready' || engine.state === 'loading')) {
        const st = await loadEngine(
          next,
          next ? 'Reloading with --mmproj...' : 'Reloading without --mmproj...'
        );
        if (st) {

          showToast(
            st.vision
              ? 'Vision ready'
              : next
                ? 'Vision unavailable: no projector configured'
                : 'Vision disabled'
          );
        }
      } else {
        showToast(next ? 'Vision ON for next load' : 'Vision OFF');
      }
    } else if (cmd === '/compact') {
      if (!activeSession) {
        showToast('Nothing to compact yet');
        return;
      }
      showToast('Compacting older turns...');
      try {
        const res = await api.compactSession(activeSession.id);
        setActiveSession((prev) => (prev && prev.id === res.session.id ? withMeta(prev, res.session) : prev));
        showToast(res.compacted ? 'Compacted history' : res.reason || 'Already compact');
      } catch (e) {
        showToast(String(e));
      }
    } else if (cmd === '/terminal') {
      toggleTerminal();
    } else if (cmd === '/unload') {
      const st = await api.engineUnload();
      setEngine(st);
      showToast('Unloaded llama-server · VRAM freed');
    } else if (cmd === '/status') {
      showToast(
        `Engine: ${engine.state} · ${engine.model_id || drafts.modelId || 'none'} · -c ${drafts.ctx}`
      );
    }
  };

  const greetingPool = useMemo(
    () => flavor.greetings[timeBucket()] || flavor.greetings.afternoon || [],
    [flavor]
  );
  const currentGreeting = greetingPool.length
    ? greetingPool[greetingIdx % greetingPool.length]
    : '';
  const isEmptyState = !activeSession;

  const paletteItems: PaletteItem[] = [
    { id: 'a-new', group: 'Actions', label: 'New chat', hint: 'Ctrl+N', run: () => enterEmptyState() },
    { id: 'a-incognito', group: 'Actions', label: 'New incognito chat', hint: 'Ctrl+Shift+N', run: () => enterEmptyState(true) },
    { id: 'a-side', group: 'Actions', label: 'Toggle sidebar', hint: 'Ctrl+B', run: () => setSidebarOpen((v) => !v) },
    { id: 'a-panel', group: 'Actions', label: 'Toggle right panel', hint: 'Ctrl+\\', run: () => setDrawerOpen((v) => !v) },
    { id: 'a-terminal', group: 'Actions', label: 'Open or close the terminal', hint: 'Ctrl+`', run: toggleTerminal },
    { id: 'a-find', group: 'Actions', label: 'Find in this chat', hint: 'Ctrl+Shift+F', run: () => setFindOpen(true) },
    { id: 'a-plan', group: 'Actions', label: 'Toggle Plan mode', hint: 'Shift+Tab', run: () => handleSlashCommand('/plan') },
    { id: 'a-compact', group: 'Actions', label: 'Compact this chat', run: () => handleSlashCommand('/compact') },
    ...(activeSession && !activeSession.incognito
      ? [{ id: 'a-export', group: 'Actions', label: 'Export this chat as Markdown', run: () => api.exportSession(activeSession.id).then((r) => showToast(`Exported to ${r.path}`)) }]
      : []),
    ...(['general', 'models', 'providers', 'profile', 'engine', 'permissions', 'hooks', 'mcp', 'terminal', 'shortcuts', 'about'] as SettingsTab[]).map((t) => ({
      id: `s-${t}`,
      group: 'Settings',
      label: `Settings: ${t === 'mcp' ? 'MCP servers' : `${t[0].toUpperCase()}${t.slice(1)}`}`,
      run: () => {
        setSettingsTab(t);
        setSettingsOpen(true);
      },
    })),
    ...models.map((m) => ({ id: `m-${m.id}`, group: 'Models', label: `Use ${m.label}`, hint: m.provider && m.provider !== 'local' ? m.provider : 'local', run: () => drafts.selectModel(m.id) })),
    ...sessions.map((s2) => ({ id: `c-${s2.id}`, group: 'Chats', label: s2.title, run: () => void openSession(s2.id) })),
  ];

  return (
    <div className="h-screen w-screen overflow-hidden flex flex-col bg-obsidian-bg text-obsidian-text font-sans">
      <TopBar
        sessionTitle={activeSession ? activeSession.title : sessionDefaults?.title || ''}
        engine={engine}
        cloudLabel={cloudLabel}
        cloudOnThisPc={cloudOnThisPc}
        offline={Boolean(config?.offline)}
        onToggleSidebar={() => setSidebarOpen((v) => !v)}
        onToggleDrawer={() => setDrawerOpen((v) => !v)}
        onToggleTerminal={activeSession ? toggleTerminal : null}
        terminalOpen={terminalOpen && Boolean(activeSession)}
        onToggleEngine={handleToggleEngine}
      />

      <CommandPalette open={paletteOpen} items={paletteItems} onClose={() => setPaletteOpen(false)} />
      <DialogHost />
      <div className="flex-1 flex min-h-0 relative overflow-hidden">
        <FindBar open={findOpen} onClose={() => setFindOpen(false)} />
        {(sidebarOpen || drawerOpen) && (
          <div
            onClick={() => {
              setSidebarOpen(false);
              setDrawerOpen(false);
            }}
            className="fixed inset-0 bg-black/60 z-30 lg:hidden"
          />
        )}

        <Sidebar
          open={sidebarOpen}
          sessions={sessions}
          incognitoSessions={incognitoSessions}
          activeSessionId={activeSession?.id ?? null}
          incognitoDraft={isEmptyState && incognitoDraft}
          onNewChat={() => enterEmptyState()}
          onToggleIncognito={() => enterEmptyState(!(isEmptyState && incognitoDraft))}
          onKeepSession={async (id) => {
            // Keeping copies the chat's folder, which ends them (05 §20.4).
            const running = whatRuns(await refreshRunning(id));
            if (running && !(await confirmDialog({ title: 'Keep this chat?', body: `Keeping it ends what runs in it: ${running}.`, confirmLabel: 'Keep' }))) return;
            try {
              const meta = await api.keepSession(id);
              setActiveSession((prev) => (prev && prev.id === id ? withMeta(prev, meta) : prev));
              refreshSessions();
              showToast('Kept: this is a normal chat now');
            } catch (e) {
              showToast(e instanceof Error ? e.message : String(e));
            }
          }}
          onSelectSession={openSession}
          onRenameSession={async (id, title) => {
            const meta = await api.patchSession(id, { title });
            setActiveSession((prev) => (prev && prev.id === id ? withMeta(prev, meta) : prev));
            refreshSessions();
          }}
          onDeleteSession={async (id) => {
            const incognito = incognitoSessions.some((s) => s.id === id);
            // Before the request: stopping its turn would send the next one.
            chat.dropQueue(id);
            try {
              const r = await api.deleteSession(id);
              if (visibleSession.current === id) enterEmptyState();
              const left = r.files_in_use;
              showToast(
                !incognito
                  ? 'Deleted session folder'
                  : left
                    ? `Closed. ${left} ${left === 1 ? 'file is' : 'files are'} open in another program: deleted when Orchid quits or next starts`
                    : 'Closed and deleted'
              );
            } catch (e) {
              showToast(e instanceof Error ? e.message : String(e));
            }
            refreshSessions();
          }}
          runningSessionId={streamingActive ? turnSession : null}
          onPinSession={async (id, pinned) => {
            await api.patchSessionRaw(id, { pinned });
            refreshSessions();
          }}
          onOpenSessionFolder={(id) => api.openSessionFolder(id).catch((e) => showToast(String(e)))}
          onExportSession={async (id) => {
            try {
              const r = await api.exportSession(id);
              showToast(`Exported to ${r.path}`);
            } catch (e) {
              showToast(String(e));
            }
          }}
          onOpenSettings={() => {
            setSettingsTab('general');
            setSettingsOpen(true);
          }}
        />

        <div className="flex-1 min-w-0 flex flex-col">
        <main
          className={`flex-1 min-h-0 flex flex-col min-w-0 bg-obsidian-bg relative overflow-x-clip ${
            isEmptyState ? 'justify-center' : ''
          }`}
        >
          <ChatStream
            sessionId={activeSession?.id ?? null}
            isEmptyState={isEmptyState}
            greeting={currentGreeting}
            incognito={incognitoDraft}
            messages={activeSession?.messages || []}
            streamingMsg={turnSession === activeSession?.id ? streamingMsg : null}
            streamingActive={streamingActive && turnSession === activeSession?.id}
            streamingStartedAt={streamingStartedAt}
            statusMessage={statusMessage}
            flavor={flavor}
            thinkAnimation={config?.think_animation || 'pulse'}
            onApproveTool={async (aid, approved, extra) => {
              if (extra?.alwaysAllow) {
                // The entry may be refused: mark the card only once it is saved.
                await chat.approve(aid, approved, extra);
                setStreamingMsg((m) => (m ? applyApproval(m, aid, approved) : m));
                // The list changed on the server: Settings must not send the old one back.
                refreshConfig();
                return;
              }
              setStreamingMsg((m) => (m ? applyApproval(m, aid, approved) : m));
              await chat.approve(aid, approved, extra);
            }}
            onAnswerQuestion={async (qid, answer) => {
              setStreamingMsg((m) => (m ? applyQuestionAnswer(m, qid) : m));
              await chat.answerQuestion(qid, answer);
            }}
            onCancelRun={handleCancelRun}
            onEditMessage={handleEditMessage}
            onRegenerate={handleRegenerate}
            onTurnAction={chat.handleTurnAction}
            onFork={async (idx) => {
              const msg = activeSession?.messages[idx];
              if (!activeSession || !msg) return;
              try {
                const r = await api.forkSession(activeSession.id, msg.id);
                await openSession(r.session.id);
                showToast('Forked into a new chat');
              } catch (e) {
                showToast(String(e));
              }
            }}
            onOpenProviders={() => {
              setSettingsTab('providers');
              setSettingsOpen(true);
            }}
            onRewind={handleRewind}
            onInspectFile={(filename) => {
              setEditingPreset(null);
              setFocusedFile(filename);
              setDrawerOpen(true);
            }}
            onToast={showToast}
          />

          {chat.loadFailure && (
            <div className="px-4 pb-2">
              <div className="max-w-3xl mx-auto">
                <EngineDiagnosisCard
                  diagnosis={chat.loadFailure.diagnosis}
                  error={chat.loadFailure.error}
                  modelId={chat.loadFailure.modelId}
                  sessionId={chat.loadFailure.sessionId}
                  onRetry={() => void chat.retryLoadFailure()}
                  onDismiss={chat.dismissLoadFailure}
                  onOpenEngine={() => {
                    setSettingsTab('engine');
                    setSettingsOpen(true);
                  }}
                  onToast={showToast}
                  onFixed={refreshConfig}
                />
              </div>
            </div>
          )}

          {chat.settleNotice && (
            <div className="px-4 pb-2">
              <div data-testid={`${chat.settleNotice.tab === 'mcp' ? 'mcp' : 'hook'}-notice`} role="alert" className="max-w-3xl mx-auto flex items-center gap-3 rounded-lg border border-orchid-amber/40 bg-orchid-amber/10 px-3 py-2 text-xs text-obsidian-text">
                <span className="flex-1">{chat.settleNotice.text}</span>
                <button
                  type="button"
                  onClick={() => {
                    setSettingsTab(chat.settleNotice!.tab);
                    chat.dismissSettleNotice();
                    setSettingsOpen(true);
                  }}
                  className="shrink-0 text-orchid-amber hover:underline"
                >
                  {chat.settleNotice.tab === 'mcp' ? 'Open MCP servers' : 'Open Hooks'}
                </button>
                <button type="button" onClick={chat.dismissSettleNotice} className="shrink-0 text-obsidian-muted hover:text-obsidian-text">
                  Dismiss
                </button>
              </div>
            </div>
          )}

          <Composer
            isEmptyState={isEmptyState}
            isGenerating={streamingActive && turnSession === activeSession?.id}
            ready={Boolean(config)}
            busyElsewhere={streamingActive && turnSession !== activeSession?.id}
            session={activeSession}
            sessions={sessions}
            files={sessionFiles}
            models={models}
            familyEfforts={familyEfforts}
            presets={presets}
            commands={commands}
            skills={skills}
            onSendSkill={(text, name) => {
              const ments = [...mentions.map((m) => m.label), `skill:${name}`];
              setMentions([]);
              void handleSend(text || `Use the ${name} skill.`, ments);
            }}
            engine={engine}
            draftModelId={drafts.modelId}
            draftCtx={drafts.ctx}
            effort={drafts.effort}
            planMode={drafts.planMode}
            vision={vision}
            activePreset={drafts.preset}
            samplers={drafts.samplers}
            customSamplers={drafts.customSamplers}
            permissions={drafts.permissions}
            mentions={mentions}
            onRemoveMention={(idx) => setMentions((m) => m.filter((_, i) => i !== idx))}
            onAddMention={(m) => {
              if (m.kind === 'image' && !vision.on) {
                showToast(vision.canSee ? 'Vision is off for this chat — run /vision to load the projector' : "This model can't see images: it gets the file name only");
              }
              setMentions((prev) => (prev.some((x) => x.label === m.label) ? prev : [...prev, m]));
            }}
            onUploadFiles={async (picked) => {
              let target = activeSession;
              if (!target) {
                const created = await drafts.createSessionFromDraft(incognitoDraft);
                target = created.session;
                setActiveSession(target);
                refreshSessions();
              }
              const res = await api.uploadFiles(target.id, picked);
              setSessionFiles(res.files);
              const fileMap = new Map(res.files.map((f) => [f.name, f]));
              setMentions((prev) => {
                const next = [...prev];
                for (const name of res.uploaded) {
                  if (!next.some((x) => x.label === name)) {
                    const info = fileMap.get(name);
                    next.push({ label: name, kind: info?.tier ?? 'pointer' });
                  }
                }
                return next;
              });
              showToast(`Attached ${res.uploaded.length} file(s)`);
            }}
            incognito={activeSession ? Boolean(activeSession.incognito) : incognitoDraft}
            onLeaveIncognito={isEmptyState ? () => enterEmptyState() : undefined}
            onSend={handleSend}
            onStop={handleCancelRun}
            queued={chat.queued}
            queueCap={chat.queueCap}
            onQueue={(text) => {
              const ok = chat.enqueue(text, mentions.map((m) => m.label));
              if (ok) setMentions([]);
              return ok;
            }}
            onInterrupt={(text) => {
              chat.interrupt(text, mentions.map((m) => m.label));
              setMentions([]);
            }}
            onEditQueued={(id) => (activeSession ? chat.takeQueued(activeSession.id, id)?.text : undefined)}
            onRemoveQueued={(id) => {
              if (activeSession) chat.takeQueued(activeSession.id, id);
            }}
            onSendQueuedNow={(id) => {
              if (activeSession) chat.sendQueuedNow(activeSession.id, id);
            }}
            lastUserText={[...(activeSession?.messages || [])].reverse().find((m) => m.role === 'user')?.content || ''}
            onTogglePlan={() => handleSlashCommand('/plan')}
            providers={providers}
            providerPresets={providerPresets}
            offline={Boolean(config?.offline)}
            onSlashCommand={handleSlashCommand}
            onSetPermission={drafts.setPermission}
            onOpenMcp={() => {
              setSettingsTab('mcp');
              setSettingsOpen(true);
            }}
            onSelectDraftModel={drafts.selectModel}
            onChangeDraftCtx={drafts.changeCtx}
            onChangeEffort={drafts.changeEffort}
            onSelectPreset={drafts.selectPreset}
            onChangeSamplers={drafts.changeSamplers}
            onResetSamplers={drafts.resetSamplers}
            onEditPreset={(name) => {
              const p = presets.find((x) => x.name === name);
              if (!p) return;
              setEditingPreset(p);
              setDrawerOpen(true);
            }}
            onApplyReload={async () => {
              if (!drafts.modelId) return;
              await loadEngine(
                vision.on,
                `Reloading ${drafts.modelId} (-c ${drafts.ctx})...`,
                'Engine reloaded & ready'
              );
            }}
            onTogglePlanOff={() => handleSlashCommand('/plan')}
            onToggleVision={() => handleSlashCommand('/vision')}
            onEnableVision={() => {
              if (!vision.on) handleSlashCommand('/vision');
            }}
            onCompact={() => handleSlashCommand('/compact')}
            onOpenModelsSettings={() => {
              setSettingsTab('models');
              setSettingsOpen(true);
            }}
          />
        </main>
        {terminalOpen && activeSession && config && (
          <Suspense fallback={null}>
            <TerminalPanel
              key={activeSession.id}
              sessionId={activeSession.id}
              goesTo={cloudLabel && !cloudOnThisPc ? cloudLabel : null}
              zoom={zoom}
              limits={{
                terminalKb: config.limits?.terminal_scrollback_kb ?? 0,
                processKb: config.limits?.background_output_kb ?? 0,
                messageChars: config.limits?.inline_mention_max_chars ?? 0,
              }}
              ask={terminalAsk?.chat === activeSession.id ? terminalAsk : null}
              onClose={() => setTerminalOpen(false)}
              onOpenSettings={() => {
                setSettingsTab('terminal');
                setSettingsOpen(true);
              }}
              onToast={showToast}
            />
          </Suspense>
        )}
        </div>

        <ArtifactsDrawer
          open={drawerOpen}
          session={activeSession}
          files={sessionFiles}
          summaryText={summaryText}
          editingPreset={editingPreset}
          focusedFile={focusedFile}
          onClearFocusedFile={() => setFocusedFile(null)}
          onClearEditingPreset={() => setEditingPreset(null)}
          onPresetSaved={(saved) => {
            setPresets((prev) => prev.map((p) => (p.name === saved.name ? saved : p)));
            setEditingPreset(saved);
          }}
          onFilesUpdated={setSessionFiles}
          onSummaryUpdated={setSummaryText}
          onSessionUpdated={setActiveSession}
          onToast={showToast}
          refreshKey={panelTick}
          busy={streamingActive && turnSession === activeSession?.id}
          maximized={drawerMax}
          onToggleMaximize={() => setDrawerMax((v) => !v)}
        />
      </div>

      {config && (
        <SettingsModal
          open={settingsOpen}
          initialTab={settingsTab}
          config={config}
          models={models}
          familyEfforts={familyEfforts}
          providers={providers}
          providerPresets={providerPresets}
          activeSessionId={activeSession?.id ?? null}
          linkedFolder={activeSession?.workspace?.linked_folder ?? ''}
          engine={engine}
          edition={edition}
          apiVersion={apiVersion}
          onProvidersChange={setProviders}
          onClose={() => setSettingsOpen(false)}
          onConfigSaved={setConfig}
          onModelsSaved={(mods) => {
            setModels(mods);
            if (!drafts.modelId && mods.length > 0) {
              drafts.setModelId(mods[0].id);
              drafts.setCtx(mods[0].default_ctx);
            }
          }}
          onFlavorReload={async () => {
            const f = await api.getFlavor();
            setFlavor(f);
            showToast('Reloaded data/flavor.json');
          }}
          onToast={showToast}
        />
      )}

      {toast && (
        <div className="fixed top-12 left-1/2 -translate-x-1/2 z-50 px-3.5 py-1.5 rounded-lg bg-obsidian-elevated border border-obsidian-border text-xs font-mono text-obsidian-text shadow-xl pointer-events-none">
          {toast}
        </div>
      )}
    </div>
  );
}
