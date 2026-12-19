import { useDownloads } from '../../state/downloads';
import { useEffect, useRef, useState } from 'react';
import { Check, Cloud, FileDown, Link2, Loader2, Pencil, Pin, Plus, Save, Search, Settings, Trash2, VenetianMask, X } from 'lucide-react';
import { api } from '../../api/client';
import { Splitter, usePanelWidth } from '../../ui/Splitter';
import type { SearchHit, SessionSummary } from '../../api/types';

interface SidebarProps {
  open: boolean;
  sessions: SessionSummary[];
  activeSessionId: string | null;
  /** Open incognito chats (05 §17): their own group, in no search. */
  incognitoSessions: SessionSummary[];
  /** The welcome state is on, in incognito. */
  incognitoDraft: boolean;
  onToggleIncognito: () => void;
  onKeepSession: (id: string) => void;
  onNewChat: () => void;
  onSelectSession: (id: string) => void;
  onRenameSession: (id: string, title: string) => void;
  onDeleteSession: (id: string) => void;
  onExportSession: (id: string) => void;
  onPinSession: (id: string, pinned: boolean) => void;
  onOpenSessionFolder: (id: string) => void;
  /** Chat whose turn is running (badge, checklist H3). */
  runningSessionId: string | null;
  onOpenSettings: () => void;
}

function groupSessions(sessions: SessionSummary[], incognito: SessionSummary[]) {
  const now = Date.now();
  const dayMs = 86_400_000;
  const today: SessionSummary[] = [];
  const week: SessionSummary[] = [];
  const older: SessionSummary[] = [];

  const pinned: SessionSummary[] = [];
  for (const s of sessions) {
    if (s.pinned) {
      pinned.push(s);
      continue;
    }
    const ts = Date.parse(s.updated_at || s.created_at || '') || now;
    const age = now - ts;
    if (age < dayMs) today.push(s);
    else if (age < 7 * dayMs) week.push(s);
    else older.push(s);
  }
  return [
    { label: 'Incognito', items: incognito },
    { label: 'Pinned', items: pinned },
    { label: 'Today', items: today },
    { label: 'Last 7 Days', items: week },
    { label: 'Older', items: older },
  ].filter((g) => g.items.length > 0);
}

export function Sidebar({
  open,
  sessions,
  incognitoSessions,
  incognitoDraft,
  onToggleIncognito,
  onKeepSession,
  activeSessionId,
  onNewChat,
  onSelectSession,
  onRenameSession,
  onDeleteSession,
  onExportSession,
  onPinSession,
  onOpenSessionFolder,
  runningSessionId,
  onOpenSettings,
}: SidebarProps) {
  const downloading = useDownloads().some((d) => d.state === 'running' || d.state === 'queued');
  // Right-click menu (checklist H2).
  const [menu, setMenu] = useState<{ id: string; x: number; y: number } | null>(null);
  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    window.addEventListener('click', close);
    window.addEventListener('keydown', close);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', close);
    };
  }, [menu]);
  const [editingId, setEditingId] = useState<string | null>(null);
  const panel = usePanelWidth('sidebar', 240, 180, 420);
  // Search (Ctrl+F, spec 05 §11): full text over titles, messages, recaps.
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SearchHit[] | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setResults(null);
      return;
    }
    const t = setTimeout(() => {
      api
        .searchSessions(q)
        .then((r) => setResults(r.sessions))
        .catch(() => setResults([]));
    }, 200);
    return () => clearTimeout(t);
  }, [query]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  const [draftTitle, setDraftTitle] = useState('');
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  const groups = groupSessions(sessions, incognitoSessions);
  const isIncognito = (id: string) => incognitoSessions.some((s) => s.id === id);
  // Closing an incognito chat also drops the undo of what it changed in the
  // linked folder: said before the second click.
  const [losesUndo, setLosesUndo] = useState<string | null>(null);
  const askDelete = (id: string) => {
    setConfirmDeleteId(id);
    setLosesUndo(null);
    if (!isIncognito(id)) return;
    api
      .getCheckpoints(id)
      .then((r) => {
        if (r.turns.some((t) => t.files.some((f) => f.root === 'linked' && !f.undone))) setLosesUndo(id);
      })
      .catch(() => {});
  };

  return (
    <aside
      style={{ width: panel.width }}
      className={`fixed lg:relative top-10 bottom-0 left-0 lg:top-0 z-40 shrink-0 bg-obsidian-surface border-r border-obsidian-border flex flex-col transition-transform duration-200 select-none ${
        open ? 'translate-x-0' : '-translate-x-full lg:hidden'
      }`}
    >
      <Splitter side="right" width={panel.width} onResize={panel.setWidth} onReset={panel.reset} label="Resize sidebar" />
      <div className="p-2.5 border-b border-obsidian-border">
        <div className="flex items-center gap-1.5">
        <button
          type="button"
          onClick={onNewChat}
          className="flex-1 min-w-0 h-8 px-3 rounded-md bg-obsidian-elevated hover:bg-[#232834] border border-obsidian-border text-xs font-medium text-obsidian-text flex items-center justify-between transition"
        >
          <span className="flex items-center gap-2">
            <Plus className="w-3.5 h-3.5 text-orchid-blue" />
            <span>New Chat</span>
          </span>
          <span className="font-mono text-[10px] text-obsidian-muted">Ctrl+N</span>
        </button>
        <button
          type="button"
          onClick={onToggleIncognito}
          aria-pressed={incognitoDraft}
          aria-label="New incognito chat"
          title={incognitoDraft ? 'Back to a normal chat' : 'New incognito chat (Ctrl+Shift+N): deleted when you close it'}
          className={`h-8 w-8 shrink-0 rounded-md border flex items-center justify-center transition ${
            incognitoDraft
              ? 'bg-[#E6E8EE]/15 border-[#E6E8EE]/50 text-[#E6E8EE]'
              : 'bg-obsidian-elevated hover:bg-[#232834] border-obsidian-border text-obsidian-muted hover:text-obsidian-text'
          }`}
        >
          <VenetianMask className="w-3.5 h-3.5" />
        </button>
        </div>
        <div className="mt-2 flex items-center gap-1.5 h-7 px-2 rounded-md bg-obsidian-bg border border-obsidian-border focus-within:border-orchid-blue/60">
          <Search className="w-3 h-3 text-obsidian-muted shrink-0" />
          <input
            ref={searchRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => e.key === 'Escape' && setQuery('')}
            autoComplete="off"
            placeholder="Search chats (Ctrl+F)"
            className="flex-1 min-w-0 bg-transparent text-xs text-obsidian-text placeholder-obsidian-muted/70 focus:outline-none"
          />
          {query && (
            <button type="button" onClick={() => setQuery('')} className="text-obsidian-muted hover:text-obsidian-text">
              <X className="w-3 h-3" />
            </button>
          )}
        </div>
      </div>

      {results !== null ? (
        <div className="flex-1 overflow-y-auto p-2 space-y-1">
          {results.length === 0 && (
            <div className="px-2 py-4 text-[11px] font-mono text-obsidian-muted/70 text-center">No chats match</div>
          )}
          {results.map((r) => (
            <button
              key={r.id}
              type="button"
              onClick={() => onSelectSession(r.id)}
              className="w-full text-left px-2 py-1.5 rounded-md hover:bg-obsidian-elevated/60 space-y-0.5"
            >
              <div className="text-xs text-obsidian-text truncate">{r.title}</div>
              {r.hits.map((h) => (
                <div key={h.message_id} className="text-[10.5px] text-obsidian-muted line-clamp-2">
                  {h.snippet}
                </div>
              ))}
            </button>
          ))}
        </div>
      ) : (
      <div className="flex-1 overflow-y-auto p-2 space-y-4">
        {groups.length === 0 && (
          <div className="px-2 py-4 text-[11px] font-mono text-obsidian-muted/70 text-center">
            No saved sessions yet
          </div>
        )}
        {groups.map((grp) => (
          <div key={grp.label}>
            <div className="px-2 mb-1 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
              {grp.label}
            </div>
            <div className="space-y-0.5">
              {grp.items.map((s) => {
                const active = s.id === activeSessionId;
                const isEditing = editingId === s.id;
                const isDeleting = confirmDeleteId === s.id;

                if (isEditing) {
                  return (
                    <div
                      key={s.id}
                      className="flex items-center gap-1 px-1.5 py-1 rounded-md bg-obsidian-elevated border border-orchid-blue/50"
                    >
                      <input
                        autoFocus
                        autoComplete="off"
                        value={draftTitle}
                        onChange={(e) => setDraftTitle(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' && draftTitle.trim()) {
                            onRenameSession(s.id, draftTitle.trim());
                            setEditingId(null);
                          } else if (e.key === 'Escape') {
                            setEditingId(null);
                          }
                        }}
                        className="flex-1 min-w-0 bg-transparent text-xs text-obsidian-text focus:outline-none"
                      />
                      <button
                        type="button"
                        onClick={() => {
                          if (draftTitle.trim()) onRenameSession(s.id, draftTitle.trim());
                          setEditingId(null);
                        }}
                        className="p-0.5 text-orchid-emerald"
                      >
                        <Check className="w-3 h-3" />
                      </button>
                      <button
                        type="button"
                        onClick={() => setEditingId(null)}
                        className="p-0.5 text-obsidian-muted"
                      >
                        <X className="w-3 h-3" />
                      </button>
                    </div>
                  );
                }

                const incognito = isIncognito(s.id);
                return (
                  <div key={s.id}>
                  <div
                    data-testid={incognito ? 'incognito-row' : undefined}
                    onClick={() => onSelectSession(s.id)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setMenu({ id: s.id, x: e.clientX, y: e.clientY });
                    }}
                    className={`group flex items-center justify-between px-2.5 py-1.5 rounded-md text-xs cursor-pointer transition border-l-2 ${
                      active
                        ? 'bg-obsidian-elevated border-l-orchid-blue border-y border-r border-y-obsidian-border/80 border-r-obsidian-border/80 text-obsidian-text'
                        : 'hover:bg-obsidian-elevated/60 border-l-transparent text-obsidian-muted hover:text-obsidian-text'
                    }`}
                  >
                    <span className={`truncate min-w-0 flex items-center gap-1.5 ${active ? 'font-medium' : ''}`}>
                      {s.id === runningSessionId && (
                        <span title="Answering">
                          <Loader2 className="w-3 h-3 shrink-0 text-orchid-amber animate-spin" />
                        </span>
                      )}
                      {incognito && <VenetianMask className="w-3 h-3 shrink-0 text-[#E6E8EE]/80" />}
                      {s.pinned && <Pin className="w-3 h-3 shrink-0 text-obsidian-muted" />}
                      {s.linked && (
                        <span title="A folder is linked">
                          <Link2 className="w-3 h-3 shrink-0 text-orchid-blue/80" />
                        </span>
                      )}
                      {s.cloud && (
                        <span title={`Cloud: ${s.provider}`}>
                          <Cloud className="w-3 h-3 shrink-0 text-violet-400/80" />
                        </span>
                      )}
                      <span className="truncate">{s.title}</span>
                    </span>
                    <div
                      className={`${isDeleting ? 'flex' : 'hidden group-hover:flex'} items-center gap-1 shrink-0`}
                      onClick={(e) => e.stopPropagation()}
                    >
                      {isDeleting ? (
                        <>
                          <button
                            type="button"
                            title={incognito ? 'Close and delete this chat' : 'Confirm delete folder'}
                            onClick={() => {
                              setConfirmDeleteId(null);
                              onDeleteSession(s.id);
                            }}
                            className="px-1.5 py-0.5 rounded bg-orchid-crimson/20 text-orchid-crimson font-mono text-[10px]"
                          >
                            {incognito ? 'Close' : 'Delete'}
                          </button>
                          <button
                            type="button"
                            onClick={() => setConfirmDeleteId(null)}
                            className="p-0.5 text-obsidian-muted hover:text-obsidian-text"
                          >
                            <X className="w-3 h-3" />
                          </button>
                        </>
                      ) : (
                        <>
                          <button
                            type="button"
                            title="Rename"
                            onClick={() => {
                              setEditingId(s.id);
                              setDraftTitle(s.title);
                            }}
                            className="p-0.5 text-obsidian-muted hover:text-obsidian-text"
                          >
                            <Pencil className="w-3 h-3" />
                          </button>
                          {incognito ? (
                            <button
                              type="button"
                              title="Keep this chat: it becomes a normal one"
                              onClick={() => onKeepSession(s.id)}
                              className="p-0.5 text-obsidian-muted hover:text-obsidian-text"
                            >
                              <Save className="w-3 h-3" />
                            </button>
                          ) : (
                            <button
                              type="button"
                              title="Export as Markdown (into the session folder)"
                              onClick={() => onExportSession(s.id)}
                              className="p-0.5 text-obsidian-muted hover:text-obsidian-text"
                            >
                              <FileDown className="w-3 h-3" />
                            </button>
                          )}
                          <button
                            type="button"
                            title={incognito ? 'Close this chat' : 'Delete session'}
                            onClick={() => askDelete(s.id)}
                            className="p-0.5 text-obsidian-muted hover:text-orchid-crimson"
                          >
                            {incognito ? <X className="w-3 h-3" /> : <Trash2 className="w-3 h-3" />}
                          </button>
                        </>
                      )}
                    </div>
                  </div>
                  {isDeleting && losesUndo === s.id && (
                    <div className="px-2.5 py-1 text-[10.5px] leading-snug text-orchid-amber">
                      Its changes in the linked folder stay, and can't be undone after this.
                    </div>
                  )}
                  </div>
                );
              })}
            </div>
          </div>
        ))}
      </div>
      )}

      {menu && (() => {
        const s = sessions.find((x) => x.id === menu.id) ?? incognitoSessions.find((x) => x.id === menu.id);
        if (!s) return null;
        const incognito = isIncognito(s.id);
        const item = (label: string, act: () => void, danger = false) => (
          <button
            type="button"
            onClick={act}
            className={`w-full text-left px-3 py-1.5 text-xs ${danger ? 'text-orchid-crimson hover:bg-orchid-crimson/10' : 'text-obsidian-text hover:bg-obsidian-elevated'}`}
          >
            {label}
          </button>
        );
        return (
          <div
            role="menu"
            style={{ left: Math.min(menu.x, window.innerWidth - 190), top: Math.min(menu.y, window.innerHeight - 200) }}
            className="fixed z-[60] w-44 py-1 rounded-lg bg-obsidian-surface border border-obsidian-border shadow-2xl"
          >
            {item('Rename', () => {
              setEditingId(s.id);
              setDraftTitle(s.title);
            })}
            {!incognito && item(s.pinned ? 'Unpin' : 'Pin to top', () => onPinSession(s.id, !s.pinned))}
            {incognito ? item('Keep this chat', () => onKeepSession(s.id)) : item('Export as Markdown', () => onExportSession(s.id))}
            {item('Open folder', () => onOpenSessionFolder(s.id))}
            {item(incognito ? 'Close…' : 'Delete…', () => askDelete(s.id), true)}
          </div>
        );
      })()}

      <div className="p-2 border-t border-obsidian-border">
        <button
          type="button"
          onClick={onOpenSettings}
          className="w-full h-8 px-2.5 rounded-md hover:bg-obsidian-elevated text-xs text-obsidian-text/75 hover:text-obsidian-text flex items-center justify-between transition"
        >
          <span className="flex items-center gap-2">
            <Settings className="w-3.5 h-3.5" />
            <span>Settings &amp; Models</span>
            {downloading && <span title="A download is running (Settings → Downloads)" data-testid="download-dot" className="w-1.5 h-1.5 rounded-full bg-orchid-blue animate-subtle-pulse" />}
          </span>
          <span className="font-mono text-[10px] text-obsidian-muted/70">v{__APP_VERSION__}</span>
        </button>
      </div>
    </aside>
  );
}
