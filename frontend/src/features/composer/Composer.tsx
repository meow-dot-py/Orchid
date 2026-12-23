import { useEffect, useRef, useState } from 'react';
import { ArrowUp, ChevronUp, Paperclip, Shield, Square, VenetianMask } from 'lucide-react';
import { api } from '../../api/client';
import { isOnThisPc, LocalExternalChip } from './ModelList';
import type { VisionState } from '../../state/vision';
import { onAddToMessage, runs, showPanel, useRunning } from '../../state/running';
import { effortLevelsForModel, formatEffortLabel } from '../../state/drafts';
import type {
  SkillInfo,
  CommandData,
  EffortLevel,
  EngineStatus,
  FamilyEffort,
  MentionItem,
  ModelProfile,
  PermissionLevel,
  PresetData,
  SamplersConfig,
  SessionDetail,
  SessionFileInfo,
  SessionSummary,
  ProviderInfo,
  ProviderPreset,
} from '../../api/types';
import {
  type ActivePopover,
  ContextPopover,
  MentionPopover,
  ModelPopover,
  PermissionsPopover,
  SlashPopover,
  getMentionItems,
  getSlashItems,
} from './ComposerPopovers';

interface ComposerProps {
  isEmptyState: boolean;
  isGenerating: boolean;
  busyElsewhere?: boolean;
  /** False until Orchid's first data arrived: a message waits for it. */
  ready: boolean;
  session: SessionDetail | null;
  sessions: SessionSummary[];
  incognito?: boolean;
  /** Set while the chat hasn't started: it can still be a normal one. */
  onLeaveIncognito?: () => void;
  files: SessionFileInfo[];
  models: ModelProfile[];
  familyEfforts: FamilyEffort[];
  presets: PresetData[];
  commands: CommandData[];
  /** Skills of this chat, for `/name` (05 §15). */
  skills?: SkillInfo[];
  /** `/name rest`: send `rest` with that skill loaded first. */
  onSendSkill?: (text: string, skill: string) => void;
  engine: EngineStatus;
  draftModelId: string;
  draftCtx: number;
  effort: EffortLevel;
  planMode: boolean;
  /** Vision for this model and chat (04-inference §2.4). */
  vision: VisionState;
  activePreset: string;
  samplers: SamplersConfig;
  customSamplers: boolean;
  permissions: Record<string, PermissionLevel>;
  mentions: MentionItem[];
  onRemoveMention: (idx: number) => void;
  onAddMention: (m: MentionItem) => void;
  onUploadFiles: (files: File[]) => void;
  onSend: (text: string) => void;
  onStop: () => void;
  /** Messages waiting for this chat's running turn (decision 0020). */
  queued: { id: string; text: string }[];
  queueCap: number;
  /** Enter while generating. False = the queue is full. */
  onQueue: (text: string) => boolean;
  /** Ctrl+Enter while generating: stop the turn and send this next. */
  onInterrupt: (text: string) => void;
  onEditQueued: (id: string) => string | undefined;
  onRemoveQueued: (id: string) => void;
  onSendQueuedNow: (id: string) => void;
  /** Last user message of this chat, for ↑ recall in an empty composer. */
  lastUserText: string;
  onTogglePlan: () => void;
  /** Cloud providers and the Offline switch, for model availability. */
  providers: ProviderInfo[];
  providerPresets?: ProviderPreset[];
  offline: boolean;
  onSlashCommand: (cmd: string) => void;
  onSetPermission: (key: string, level: PermissionLevel) => void;
  onOpenMcp: () => void;
  onSelectDraftModel: (id: string) => void;
  onChangeDraftCtx: (ctx: number) => void;
  onChangeEffort: (e: EffortLevel) => void;
  onSelectPreset: (name: string) => void;
  onChangeSamplers: (s: SamplersConfig) => void;
  onResetSamplers: () => void;
  onEditPreset: (name: string) => void;
  onApplyReload: () => void;
  onTogglePlanOff: () => void;
  /** /vision: turn a local projector on or off for this chat. */
  onToggleVision: () => void;
  onEnableVision: () => void;
  onCompact: () => void;
  onOpenModelsSettings: () => void;
}

export function Composer(props: ComposerProps) {
  const [text, setText] = useState('');
  const [popover, setPopover] = useState<ActivePopover>(null);
  const [popoverIdx, setPopoverIdx] = useState(0);
  const [mentionFilter, setMentionFilter] = useState('');
  const [mentionRange, setMentionRange] = useState<{ start: number; end: number } | null>(null);
  // `@` also searches the linked folder (checklist D4), debounced.
  const [linkedHits, setLinkedHits] = useState<string[]>([]);
  const sessionIdForSearch = props.session?.id ?? null;
  useEffect(() => {
    if (popover !== 'mention' || !sessionIdForSearch) {
      setLinkedHits([]);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      api
        .searchWorkspace(sessionIdForSearch, mentionFilter)
        .then((r) => live && setLinkedHits(mentionFilter ? r.files : r.files.slice(0, 8)))
        .catch(() => live && setLinkedHits([]));
    }, 120);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [popover, mentionFilter, sessionIdForSearch]);
  const [dragOver, setDragOver] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const close = (e: MouseEvent) => {
      // composedPath keeps the ancestors even when the clicked element was
      // re-rendered away (e.g. a drill-down button inside the panel).
      const inside = e.composedPath().some(
        (el) => el instanceof HTMLElement && (el.classList.contains('popover-panel') || el.hasAttribute('data-popover-trigger'))
      );
      if (!inside) setPopover(null);
    };
    document.addEventListener('click', close);
    return () => document.removeEventListener('click', close);
  }, []);

  const resize = () => {
    const ta = textareaRef.current;
    if (!ta) return;
    ta.style.height = 'auto';
    ta.style.height = `${Math.min(ta.scrollHeight, 160)}px`;
  };

  const handleInput = (val: string, caretPos?: number) => {
    setText(val);
    requestAnimationFrame(resize);

    const pos = caretPos ?? val.length;
    if (/^\/[a-zA-Z0-9_-]*$/.test(val)) {
      setPopover('slash');
      setPopoverIdx(0);
      setMentionRange(null);
      return;
    }

    const beforeCaret = val.slice(0, pos);
    const m = /(?:^|\s)@([^\s@]*)$/.exec(beforeCaret);
    if (m) {
      const query = m[1];
      setMentionFilter(query);
      setMentionRange({ start: pos - query.length - 1, end: pos });
      setPopover('mention');
      setPopoverIdx(0);
      return;
    }

    setMentionRange(null);
    setMentionFilter('');
    if (popover === 'slash' || popover === 'mention') {
      setPopover(null);
    }
  };

  const [queueNote, setQueueNote] = useState<string | null>(null);

  // What the user sends here from a terminal (05-agent §21).
  useEffect(
    () =>
      onAddToMessage((more) => {
        setText((t) => (t.trim() ? `${t.replace(/\s+$/, '')}\n\n${more}` : more));
        requestAnimationFrame(() => {
          resize();
          const ta = textareaRef.current;
          ta?.focus();
          ta?.setSelectionRange(ta.value.length, ta.value.length);
        });
      }),
    []
  );
  const running = useRunning(props.session?.id ?? null).processes.filter(runs);

  const sendWhenReady = useRef(false);

  /** Enter sends (or queues while a turn runs); Ctrl+Enter interrupts
   *  (spec 07-ui §7, decision 0020). */
  const handleSubmit = (interrupt = false) => {
    if (props.busyElsewhere) return;
    const trimmed = text.trim();
    if (!trimmed && props.mentions.length === 0) return;
    if (!props.ready) {
      sendWhenReady.current = true;
      return;
    }

    if (props.isGenerating) {
      const expanded = expandCommand(trimmed);
      if (interrupt) {
        props.onInterrupt(expanded);
      } else if (!props.onQueue(expanded)) {
        setQueueNote(`Queue full (${props.queueCap}). Wait for the answer, or press Ctrl+Enter to interrupt.`);
        return;
      }
      setQueueNote(null);
      setText('');
      requestAnimationFrame(resize);
      setPopover(null);
      return;
    }

    // `/name …` of a skill (a command with that name wins).
    const skillCall = /^\/([a-z0-9-]+)(?:\s+([\s\S]*))?$/.exec(trimmed);
    if (
      skillCall &&
      props.onSendSkill &&
      !props.commands.some((c) => c.name === skillCall[1]) &&
      !getSlashItems([], '').some((c) => c.cmd === `/${skillCall[1]}`) &&
      (props.skills || []).some((s) => s.on && s.name === skillCall[1])
    ) {
      setText('');
      requestAnimationFrame(resize);
      setPopover(null);
      props.onSendSkill((skillCall[2] || '').trim(), skillCall[1]);
      return;
    }

    if (trimmed.startsWith('/') && !trimmed.includes(' ')) {
      setText('');
      requestAnimationFrame(resize);
      setPopover(null);
      props.onSlashCommand(trimmed);
      return;
    }

    // Expand custom prompt command if entered with arguments: `/summarize focus on margin`
    if (trimmed.startsWith('/')) {
      const spaceIdx = trimmed.indexOf(' ');
      const cmdName = (spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx)).slice(1);
      const args = spaceIdx === -1 ? '' : trimmed.slice(spaceIdx + 1).trim();
      const found = props.commands.find((c) => c.name === cmdName);
      if (found) {
        const expanded = found.template.replace(/\$ARGUMENTS/g, args).trim();
        setText('');
        requestAnimationFrame(resize);
        setPopover(null);
        props.onSend(expanded);
        return;
      }
    }

    setText('');
    requestAnimationFrame(resize);
    setPopover(null);
    props.onSend(trimmed);
  };

  // Enter was pressed while Orchid was still loading: send it now.
  useEffect(() => {
    if (!props.ready || !sendWhenReady.current) return;
    sendWhenReady.current = false;
    handleSubmit();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.ready]);

  /** `/name args` of a prompt command becomes its template. */
  const expandCommand = (trimmed: string) => {
    if (!trimmed.startsWith('/')) return trimmed;
    const spaceIdx = trimmed.indexOf(' ');
    const cmdName = (spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx)).slice(1);
    const args = spaceIdx === -1 ? '' : trimmed.slice(spaceIdx + 1).trim();
    const found = props.commands.find((c) => c.name === cmdName);
    return found ? found.template.replace(/\$ARGUMENTS/g, args).trim() : trimmed;
  };

  const handleSlashPick = (cmd: string) => {
    setPopover(null);
    if (text.trim().startsWith('/')) {
      setText('');
      requestAnimationFrame(resize);
    }
    const skill = (props.skills || []).find((s) => `/${s.name}` === cmd);
    if (skill && !props.commands.some((c) => `/${c.name}` === cmd)) {
      setText(`${cmd} `);
      requestAnimationFrame(resize);
      textareaRef.current?.focus();
      return;
    }
    const custom = props.commands.find((c) => `/${c.name}` === cmd);
    if (custom) {
      setText(custom.template.replace(/\$ARGUMENTS/g, '').trim());
      requestAnimationFrame(resize);
      textareaRef.current?.focus();
      return;
    }
    props.onSlashCommand(cmd);
  };

  const handleMentionPick = (m: MentionItem) => {
    setPopover(null);
    if (mentionRange) {
      const before = text.slice(0, mentionRange.start);
      const after = text.slice(mentionRange.end);
      const joined = (before + after).replace(/ {2,}/g, ' ');
      setText(joined);
      requestAnimationFrame(resize);
    } else if (text.endsWith('@')) {
      setText((prev) => prev.slice(0, -1));
    }
    setMentionRange(null);
    setMentionFilter('');
    props.onAddMention(m);
    textareaRef.current?.focus();
  };

  const slashFilter = text.startsWith('/') ? text : '/';
  const slashItems = getSlashItems(props.commands, slashFilter, props.skills);
  const mentionItems = getMentionItems(
    props.files,
    props.sessions,
    props.session?.id ?? null,
    mentionFilter,
    linkedHits
  );

  const netOn = props.permissions.web_search !== 'off' || props.permissions.fetch_url !== 'off';
  const activeModelObj = props.models.find((m) => m.id === props.draftModelId);
  const effortLevels = effortLevelsForModel(activeModelObj, props.familyEfforts);
  const modelLabel = activeModelObj ? activeModelObj.label.split('(')[0].trim() : 'Select Model';
  const usedK = ((props.session?.used_tokens ?? 0) / 1000).toFixed(1) + 'K';
  // Context meter turns amber near the limit and red at it (checklist D6).
  const ctxRatio = (props.session?.used_tokens ?? 0) / Math.max(1, props.draftCtx || 16384);
  const meterCls = ctxRatio >= 0.95 ? 'text-orchid-crimson' : ctxRatio >= 0.8 ? 'text-orchid-amber' : '';
  const dotCls = ctxRatio >= 0.95 ? 'bg-orchid-crimson' : ctxRatio >= 0.8 ? 'bg-orchid-amber' : 'bg-orchid-blue';
  const limitK = Math.round((props.draftCtx || 16384) / 1024) + 'K';
  const hasImageMention = props.mentions.some((m) => m.kind === 'image');
  const hasChips =
    Boolean(props.incognito) ||
    props.planMode || (props.vision.choice !== null && props.vision.kind !== 'cloud') || props.mentions.length > 0;

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = Array.from(e.clipboardData?.items || []);
    const imgFiles: File[] = [];
    for (const item of items) {
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const blob = item.getAsFile();
        if (blob) {
          const ext = item.type.split('/')[1]?.replace('jpeg', 'jpg') || 'png';
          imgFiles.push(
            new File([blob], `paste-${Date.now()}.${ext}`, { type: item.type })
          );
        }
      }
    }
    if (imgFiles.length > 0) {
      e.preventDefault();
      props.onUploadFiles(imgFiles);
    }
  };

  return (
    <div
      className={`relative z-20 shrink-0 px-4 pt-2 bg-transparent transition-all duration-300 ${
        props.isEmptyState ? 'pb-12' : 'pb-4'
      }`}
    >
      <div className="max-w-3xl mx-auto relative">
        {running.length > 0 && (
          <button
            type="button"
            data-testid="running-chip"
            onClick={() => showPanel({ tab: `p:${running[running.length - 1].id}` })}
            title={running.map((p) => `${p.id}: ${p.command}`).join('\n')}
            className="mb-1.5 inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-obsidian-surface border border-obsidian-border text-[11px] text-obsidian-muted hover:text-obsidian-text hover:border-orchid-emerald/50 transition"
          >
            <span className="w-1.5 h-1.5 rounded-full bg-orchid-emerald animate-subtle-pulse" />
            {running.length} running
          </button>
        )}
        {popover === 'slash' && (
          <SlashPopover
            commands={props.commands}
            skills={props.skills}
            filter={slashFilter}
            activeIndex={popoverIdx}
            onSelect={handleSlashPick}
          />
        )}
        {popover === 'mention' && (
          <MentionPopover
            files={props.files}
            sessions={props.sessions}
            activeSessionId={props.session?.id ?? null}
            filter={mentionFilter}
            linked={linkedHits}
            activeIndex={popoverIdx}
            onSelect={handleMentionPick}
          />
        )}
        {popover === 'permissions' && (
          <PermissionsPopover
            sessionId={props.session?.id ?? null}
            onOpenMcp={() => {
              setPopover(null);
              props.onOpenMcp();
            }}
            permissions={props.permissions}
            planMode={props.planMode}
            onChange={props.onSetPermission}
          />
        )}
        {popover === 'model' && (
          <ModelPopover
            models={props.models}
            familyEfforts={props.familyEfforts}
            presets={props.presets}
            providerPresets={props.providerPresets}
            activeModelId={props.draftModelId}
            activeCtx={props.draftCtx}
            runningModelId={props.engine.model_id}
            runningCtx={props.engine.ctx}
            effort={props.effort}
            activePreset={props.activePreset}
            samplers={props.samplers}
            customSamplers={props.customSamplers}
            onSelectDraftModel={props.onSelectDraftModel}
            onChangeDraftCtx={props.onChangeDraftCtx}
            onChangeEffort={props.onChangeEffort}
            onSelectPreset={props.onSelectPreset}
            onChangeSamplers={props.onChangeSamplers}
            onResetSamplers={props.onResetSamplers}
            onEditPreset={(name) => {
              setPopover(null);
              props.onEditPreset(name);
            }}
            onApplyReload={() => {
              setPopover(null);
              props.onApplyReload();
            }}
            onOpenModelsSettings={() => {
              setPopover(null);
              props.onOpenModelsSettings();
            }}
            providers={props.providers}
            offline={props.offline}
          />
        )}
        {popover === 'ctx' && (
          <ContextPopover
            session={props.session}
            draftCtx={props.draftCtx}
            onCompact={() => {
              setPopover(null);
              props.onCompact();
            }}
          />
        )}

        <div
          onDragOver={(e) => {
            e.preventDefault();
            setDragOver(true);
          }}
          onDragLeave={() => setDragOver(false)}
          onDrop={(e) => {
            e.preventDefault();
            setDragOver(false);
            const dropped = Array.from(e.dataTransfer.files);
            if (dropped.length > 0) props.onUploadFiles(dropped);
          }}
          className={`@container rounded-2xl bg-obsidian-surface border shadow-[inset_0_1px_0_rgba(255,255,255,0.04)] shadow-xl transition-colors ${
            dragOver
              ? 'border-orchid-blue bg-orchid-blue/5'
              : props.planMode
                ? 'border-obsidian-border border-t-orchid-amber/70'
                : 'border-obsidian-border focus-within:border-orchid-blue/45'
          }`}
        >
          {hasChips && (
            <div className="px-3 pt-2.5 flex items-center gap-1.5 flex-wrap">
              {props.incognito && (
                <span
                  data-testid="incognito-chip"
                  title="Deleted from this PC when you close it or quit Orchid. This doesn't hide anything from a cloud provider, or from programs, commands and MCP servers used in the chat."
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md border border-[#E6E8EE]/50 font-mono text-[10.5px] text-[#E6E8EE]"
                >
                  <VenetianMask className="w-3 h-3" />
                  INCOGNITO
                  {props.onLeaveIncognito && (
                    <button type="button" title="Back to a normal chat" onClick={props.onLeaveIncognito} className="hover:text-white">
                      &times;
                    </button>
                  )}
                </span>
              )}
              {props.incognito && props.session?.workspace?.linked_folder && (
                <span className="text-[10.5px] text-obsidian-muted">Changes in the linked folder stay, and can't be undone once this chat is gone.</span>
              )}
              {props.planMode && (
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-orchid-amber/15 border border-orchid-amber/40 font-mono text-[10.5px] text-orchid-amber">
                  PLAN (READ-ONLY)
                  <button type="button" onClick={props.onTogglePlanOff} className="hover:text-white">
                    &times;
                  </button>
                </span>
              )}
              {/* Only a chat's own choice shows: a "when needed" projector
                  turned on, or an "always" one turned off (04 §2.4). */}
              {props.vision.kind === 'when_needed' && props.vision.on && (
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-orchid-blue/15 border border-orchid-blue/40 font-mono text-[10.5px] text-orchid-blue">
                  VISION (--mmproj)
                  <button type="button" title="Back to the model's setting (off)" onClick={props.onToggleVision} className="hover:text-white">
                    &times;
                  </button>
                </span>
              )}
              {props.vision.kind === 'always' && !props.vision.on && (
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-obsidian-elevated border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted">
                  VISION OFF
                  <button type="button" title="Back to the model's setting (always on)" onClick={props.onToggleVision} className="hover:text-white">
                    &times;
                  </button>
                </span>
              )}
              {hasImageMention && !props.vision.canSee && (
                <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-orchid-amber/10 border border-orchid-amber/30 font-mono text-[10.5px] text-orchid-amber">
                  This model can't see images
                </span>
              )}
              {hasImageMention && props.vision.canSee && !props.vision.on && (
                <button
                  type="button"
                  onClick={props.onEnableVision}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-orchid-amber/15 hover:bg-orchid-amber/25 border border-orchid-amber/40 font-mono text-[10.5px] text-orchid-amber transition"
                >
                  Vision OFF · Enable &amp; reload
                </button>
              )}
              {props.mentions.map((m, idx) => (
                <span
                  key={m.label}
                  className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md bg-obsidian-bg border border-obsidian-border font-mono text-[10.5px] text-obsidian-text"
                >
                  {m.kind === 'image' && props.session?.id ? (
                    <img
                      src={`/api/sessions/${encodeURIComponent(props.session.id)}/files/${m.label.split('/').map(encodeURIComponent).join('/')}?raw=true`}
                      alt={m.label}
                      className="w-4 h-4 rounded-sm object-cover shrink-0"
                    />
                  ) : (
                    <span className="text-orchid-blue">@</span>
                  )}
                  <span className="max-w-36 truncate">{m.label}</span>
                  <button
                    type="button"
                    onClick={() => props.onRemoveMention(idx)}
                    className="text-obsidian-muted hover:text-obsidian-text"
                  >
                    &times;
                  </button>
                </span>
              ))}
            </div>
          )}

          <input
            ref={fileInputRef}
            type="file"
            multiple
            className="hidden"
            onChange={(e) => {
              const picked = Array.from(e.target.files || []);
              if (picked.length > 0) props.onUploadFiles(picked);
              e.target.value = '';
            }}
          />

          {(props.queued.length > 0 || queueNote) && (
            <div className="px-3 pt-2.5 space-y-1">
              {props.queued.map((q, i) => (
                <div key={q.id} className="group flex items-center gap-2 rounded-md bg-obsidian-elevated/70 border border-obsidian-border px-2 py-1 text-[11.5px]">
                  <span className="font-mono text-[10px] text-orchid-amber shrink-0">queued {i + 1}</span>
                  <span className="flex-1 truncate text-obsidian-text" title={q.text}>{q.text}</span>
                  <button
                    type="button"
                    title="Edit (moves it back into the box)"
                    onClick={() => {
                      const t = props.onEditQueued(q.id);
                      if (t !== undefined) {
                        setText(t);
                        requestAnimationFrame(resize);
                      }
                    }}
                    className="text-obsidian-muted hover:text-obsidian-text"
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    title="Stop the answer and send this now (Ctrl+Enter)"
                    onClick={() => props.onSendQueuedNow(q.id)}
                    className="text-obsidian-muted hover:text-orchid-amber"
                  >
                    Send now
                  </button>
                  <button type="button" title="Remove" onClick={() => props.onRemoveQueued(q.id)} className="text-obsidian-muted hover:text-orchid-crimson">
                    ×
                  </button>
                </div>
              ))}
              {queueNote && <div className="text-[11px] text-orchid-amber">{queueNote}</div>}
            </div>
          )}
          <textarea
            ref={textareaRef}
            rows={1}
            autoComplete="off"
            value={text}
            onChange={(e) => handleInput(e.target.value, e.target.selectionStart)}
            onPaste={handlePaste}
            onKeyDown={(e) => {
              if (popover === 'slash' && slashItems.length > 0) {
                if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  setPopoverIdx((i) => (i + 1) % slashItems.length);
                  return;
                }
                if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  setPopoverIdx((i) => (i - 1 + slashItems.length) % slashItems.length);
                  return;
                }
                if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') {
                  e.preventDefault();
                  const chosen = slashItems[Math.min(popoverIdx, slashItems.length - 1)];
                  if (chosen) handleSlashPick(chosen.cmd);
                  return;
                }
              }
              if (popover === 'mention' && mentionItems.length > 0) {
                if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  setPopoverIdx((i) => (i + 1) % mentionItems.length);
                  return;
                }
                if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  setPopoverIdx((i) => (i - 1 + mentionItems.length) % mentionItems.length);
                  return;
                }
                if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') {
                  e.preventDefault();
                  const chosen = mentionItems[Math.min(popoverIdx, mentionItems.length - 1)];
                  if (chosen) handleMentionPick(chosen);
                  return;
                }
              }
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault();
                handleSubmit(e.ctrlKey || e.metaKey);
              } else if (e.key === 'ArrowUp' && !text && props.lastUserText) {
                // ↑ in an empty composer recalls the last message.
                e.preventDefault();
                setText(props.lastUserText);
                requestAnimationFrame(resize);
              } else if (e.key === 'Tab' && e.shiftKey) {
                e.preventDefault();
                props.onTogglePlan();
              } else if (e.key === 'Escape') {
                if (popover) setPopover(null);
                else if (props.isGenerating) props.onStop();
              }
            }}
            placeholder={props.isGenerating ? "Enter to queue · Ctrl+Enter to interrupt and send" : "Ask anything, @ to mention, / for commands"}
            className="w-full bg-transparent px-3.5 pt-3 pb-2 text-[13.5px] text-obsidian-text placeholder-obsidian-muted/70 focus:outline-none resize-none max-h-40 leading-relaxed"
          />

          <div className="px-2.5 pb-2.5 pt-1 flex items-center justify-between gap-2">
            <div className="flex items-center gap-1 shrink-0">
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                title="Attach file or image to session files/"
                className="p-1.5 rounded-lg text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
              >
                <Paperclip className="w-4 h-4" />
              </button>
              <button
                type="button"
                data-popover-trigger
                onClick={() => {
                  setPopoverIdx(0);
                  setPopover((p) => (p === 'slash' ? null : 'slash'));
                }}
                title="Slash commands (/)"
                className="px-2 py-1 rounded-lg font-mono text-xs text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
              >
                /
              </button>
              <button
                type="button"
                data-popover-trigger
                onClick={() => {
                  setMentionFilter('');
                  setMentionRange(null);
                  setPopoverIdx(0);
                  setPopover((p) => (p === 'mention' ? null : 'mention'));
                }}
                title="Mention file or memory (@)"
                className="px-2 py-1 rounded-lg font-mono text-xs text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
              >
                @
              </button>
            </div>

            <div className="flex items-center gap-1.5 min-w-0">
              <button
                type="button"
                data-popover-trigger
                onClick={() => setPopover((p) => (p === 'permissions' ? null : 'permissions'))}
                title="Tool Permissions Matrix"
                className="relative h-7 px-2 rounded-lg hover:bg-obsidian-elevated text-obsidian-muted hover:text-obsidian-text flex items-center gap-1.5 text-xs shrink-0 transition"
              >
                <Shield className="w-3.5 h-3.5 shrink-0" />
                <span className="hidden @[480px]:inline font-mono text-[11px]">Perms</span>
                {netOn && (
                  <span
                    className="absolute top-0.5 right-0.5 w-2 h-2 rounded-full bg-orchid-blue ring-2 ring-obsidian-surface"
                    title="Internet egress active"
                  />
                )}
              </button>

              <button
                type="button"
                data-popover-trigger
                onClick={() => setPopover((p) => (p === 'model' ? null : 'model'))}
                className="h-7 px-2.5 rounded-lg hover:bg-obsidian-elevated text-xs text-obsidian-muted hover:text-obsidian-text flex items-center gap-1.5 min-w-0 shrink transition"
              >
                {isOnThisPc(activeModelObj, props.providers) ? (
                  <LocalExternalChip className="shrink-0" />
                ) : activeModelObj?.provider && activeModelObj.provider !== 'local' && (
                  <span
                    title="This model runs on a cloud provider: messages and @-mentioned files leave this PC"
                    className="px-1 rounded border border-violet-400/40 bg-violet-400/10 font-mono text-[9.5px] font-semibold tracking-wide text-violet-300 shrink-0"
                  >
                    CLOUD
                  </span>
                )}
                <span className="font-medium text-obsidian-text/90 max-w-36 truncate">{modelLabel}</span>
                {effortLevels.length > 0 && (
                  <>
                    <span className="text-obsidian-muted/60 shrink-0">·</span>
                    <span className="font-mono text-[11px] shrink-0">{formatEffortLabel(props.effort)}</span>
                  </>
                )}
                <ChevronUp className="w-3.5 h-3.5 text-obsidian-muted shrink-0" />
              </button>

              <button
                type="button"
                data-popover-trigger
                onClick={() => setPopover((p) => (p === 'ctx' ? null : 'ctx'))}
                title={ctxRatio >= 0.8 ? 'Context almost full: compact or start a new chat' : 'Context usage & /compact'}
                className={`h-7 px-2 rounded-lg hover:bg-obsidian-elevated font-mono text-[11px] text-obsidian-muted hover:text-obsidian-text hidden @[380px]:flex items-center gap-1.5 shrink-0 transition ${meterCls}`}
              >
                <span className={`w-1.5 h-1.5 rounded-full ${dotCls}`} />
                <span>
                  {usedK}/{limitK}
                </span>
              </button>

              <button
                type="button"
                disabled={props.busyElsewhere}
                onClick={props.isGenerating ? props.onStop : () => handleSubmit()}
                title={props.isGenerating ? 'Stop generation (Esc)' : 'Send (Enter)'}
                className={`h-7 w-7 rounded-lg flex items-center justify-center shrink-0 transition active:scale-95 ${
                  props.isGenerating
                    ? 'bg-orchid-crimson/20 hover:bg-orchid-crimson/30 border border-orchid-crimson/50 text-orchid-crimson'
                    : 'bg-orchid-blue hover:bg-blue-500 text-white'
                }`}
              >
                {props.isGenerating ? (
                  <Square className="w-3.5 h-3.5 fill-current" />
                ) : (
                  <ArrowUp className="w-4 h-4" />
                )}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
