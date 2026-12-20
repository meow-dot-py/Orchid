import { useEffect, useRef, useState } from 'react';
import {
  FileCode2,
  FileText,
  ExternalLink,
  Image as ImageIcon,
  Maximize2,
  Minimize2,
  LayoutTemplate,
  RefreshCw,
  Sparkles,
  Trash2,
  Upload,
} from 'lucide-react';
import { withMeta } from '../../api/adapter';
import { api } from '../../api/client';
import { withFileRetry } from '../../ui/retry';
import type { PresetData, SessionDetail, SessionFileInfo, TaskList } from '../../api/types';
import { MarkdownView } from '../chat/MarkdownView';
import { ChangesPanel } from './ChangesPanel';
import { LinkedFolder } from './LinkedFolder';
import { TasksPanel } from './TasksPanel';
import { Splitter, usePanelWidth } from '../../ui/Splitter';
import { ContextMenu, RenameInput } from '../../ui/ContextMenu';
import { confirmDialog } from '../../ui/dialog';

interface ArtifactsDrawerProps {
  open: boolean;
  session: SessionDetail | null;
  files: SessionFileInfo[];
  summaryText: string;
  editingPreset: PresetData | null;
  focusedFile?: string | null;
  onClearFocusedFile?: () => void;
  onClearEditingPreset: () => void;
  onPresetSaved: (preset: PresetData) => void;
  onFilesUpdated: (files: SessionFileInfo[]) => void;
  onSummaryUpdated: (text: string) => void;
  onSessionUpdated: (session: SessionDetail) => void;
  onToast: (msg: string) => void;
  /** Bumped when a turn finishes or files change: panels reload. */
  refreshKey: number;
  /** A turn of this chat is running (undo waits for it). */
  busy: boolean;
  /** Takes over the chat area (checklist B3); Esc returns. */
  maximized: boolean;
  onToggleMaximize: () => void;
}

export function ArtifactsDrawer({
  open,
  session,
  files,
  summaryText,
  editingPreset,
  focusedFile,
  onClearFocusedFile,
  onClearEditingPreset,
  onPresetSaved,
  onFilesUpdated,
  onSummaryUpdated,
  onSessionUpdated,
  onToast,
  refreshKey,
  busy,
  maximized,
  onToggleMaximize,
}: ArtifactsDrawerProps) {
  const panel = usePanelWidth('drawer', 340, 260, 900);
  useEffect(() => {
    if (!maximized) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onToggleMaximize();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [maximized, onToggleMaximize]);
  const [tab, setTab] = useState<'files' | 'changes' | 'tasks' | 'memory'>('files');
  useEffect(() => {
    if (session?.incognito) setTab((t) => (t === 'memory' ? 'files' : t));
  }, [session?.incognito]);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState('');
  const fileKey = JSON.stringify([session?.id, selectedFile]);
  const [loadedKey, setLoadedKey] = useState('');
  const drafts = useRef(new Map<string, string>());
  // Files with edits not yet saved (checklist F2); drafts survive switching.
  const [dirty, setDirty] = useState<Set<string>>(new Set());
  const isText = files.some(f => f.name === selectedFile && f.is_text);
  const [rawMode, setRawMode] = useState(false);
  const [presetDraft, setPresetDraft] = useState('');
  const [summaryDraft, setSummaryDraft] = useState(summaryText);
  const [refreshingSummary, setRefreshingSummary] = useState(false);
  const uploadRef = useRef<HTMLInputElement>(null);
  // Files list: right-click menu and inline rename (checklist F3).
  const [fileMenu, setFileMenu] = useState<{ name: string; x: number; y: number } | null>(null);
  const [renamingFile, setRenamingFile] = useState<string | null>(null);
  const refreshFiles = (sid: string) => api.listFiles(sid).then((r) => onFilesUpdated(r.files)).catch(() => {});
  const trashFile = async (sid: string, name: string) => {
    // What an incognito chat made is deleted for good (05 §17).
    const ask = session?.incognito
      ? { title: `Delete files/${name}?`, body: "This chat is incognito: it doesn't go to the Recycle Bin.", confirmLabel: 'Delete' }
      : { title: `Move files/${name} to the Recycle Bin?`, body: 'You can restore it from the Recycle Bin.', confirmLabel: 'Move to Recycle Bin' };
    if (!(await confirmDialog({ ...ask, danger: true }))) return;
    try {
      await withFileRetry(() => api.trashInTree(sid, 'files', name));
      if (selectedFile === name) setSelectedFile(null);
      await refreshFiles(sid);
      onToast(session?.incognito ? `Deleted ${name}` : `Moved ${name} to the Recycle Bin`);
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    }
  };
  const renameFile = async (sid: string, from: string, newName: string) => {
    setRenamingFile(null);
    const dir = from.includes('/') ? from.slice(0, from.lastIndexOf('/') + 1) : '';
    try {
      const r = await withFileRetry(() => api.renameInTree(sid, 'files', from, dir + newName));
      if (selectedFile === from) setSelectedFile(r.to);
      await refreshFiles(sid);
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    }
  };

  useEffect(() => {
    setSummaryDraft(summaryText);
  }, [summaryText, session?.id]);

  useEffect(() => {
    if (editingPreset) {
      setTab('files');
      setPresetDraft(editingPreset.raw);
    }
  }, [editingPreset]);

  useEffect(() => {
    if (focusedFile) {
      setTab('files');
      setSelectedFile(focusedFile);
      setRawMode(false);
      onClearFocusedFile?.();
    }
  }, [focusedFile, onClearFocusedFile]);

  useEffect(() => {
    if (!session) {
      setSelectedFile(null);
      setFileContent('');
      return;
    }
    if (files.length === 0) {
      setSelectedFile(null);
      setFileContent('');
      return;
    }
    const stillThere = files.some((f) => f.name === selectedFile);
    const target = stillThere ? selectedFile! : files[0].name;
    setSelectedFile(target);
  }, [session?.id, files]);

  useEffect(() => {
    if (!session || !selectedFile || editingPreset) return;
    setLoadedKey('');
    if (drafts.current.has(fileKey)) {
      setFileContent(drafts.current.get(fileKey)!);
      setLoadedKey(fileKey);
      return;
    }
    if (!isText) {
      setFileContent('');
      return;
    }
    let cancelled = false;
    api
      .getFileText(session.id, selectedFile)
      .then((txt) => {
        if (!cancelled) { setFileContent(txt); setLoadedKey(fileKey); }
      })
      .catch(() => {
        if (!cancelled) setFileContent('');
      });
    return () => {
      cancelled = true;
    };
  }, [session?.id, selectedFile, editingPreset, isText, fileKey]);

  const activeInfo = files.find((f) => f.name === selectedFile) || null;
  const isHtmlOrSvg = activeInfo && (activeInfo.ext === '.html' || activeInfo.ext === '.htm' || activeInfo.ext === '.svg');
  const isMd = activeInfo?.ext === '.md';

  const handleSaveEditor = async () => {
    if (editingPreset) {
      try {
        const saved = await api.savePreset(editingPreset.name, presetDraft);
        onPresetSaved(saved);
        onToast(`Saved data/presets/${editingPreset.name}.md`);
      } catch (e) {
        onToast(String(e));
      }
      return;
    }
    if (!session || !selectedFile || loadedKey !== fileKey) return;
    try {
      const res = await api.saveFileText(session.id, selectedFile, fileContent);
      onFilesUpdated(res.files);
      setDirty((d) => {
        const n = new Set(d);
        n.delete(selectedFile);
        return n;
      });
      onToast(`Saved ${selectedFile} to files/`);
    } catch (e) {
      onToast(String(e));
    }
  };

  const handleToggleGlobalMem = async () => {
    if (!session) return;
    try {
      const res = await api.patchSession(session.id, {
        memory_enabled: !session.memory_enabled,
      });
      onSessionUpdated(withMeta(session, res));
      onToast(res.about_me.enabled ? 'About me pinned to session' : 'About me disabled for session');
    } catch (e) {
      onToast(String(e));
    }
  };

  const handleReloadGlobalMem = async () => {
    if (!session) return;
    try {
      const res = await api.reloadAboutMe(session.id);
      onSessionUpdated(withMeta(session, res.session));
      onToast('Reloaded About me snapshot');
    } catch (e) {
      onToast(String(e));
    }
  };

  const handleRefreshSummary = async () => {
    if (!session) return;
    setRefreshingSummary(true);
    try {
      const res = await api.refreshRecap(session.id);
      setSummaryDraft(res.content);
      onSummaryUpdated(res.content);
      onToast('Updated recap.md');
    } catch (e) {
      onToast(String(e));
    } finally {
      setRefreshingSummary(false);
    }
  };

  return (
    <aside
      style={maximized ? undefined : { width: panel.width }}
      className={`${
        maximized ? 'fixed left-0 right-0 top-10 bottom-0 z-40 w-auto' : 'fixed lg:relative top-10 bottom-0 right-0 lg:top-0 z-40'
      } shrink-0 bg-obsidian-surface border-l border-obsidian-border flex flex-col transition-transform duration-200 ${
        open ? 'translate-x-0' : 'translate-x-full lg:hidden'
      }`}
    >
      {!maximized && (
        <Splitter side="left" width={panel.width} onResize={panel.setWidth} onReset={panel.reset} label="Resize panel" />
      )}
      <div className="h-10 px-3 border-b border-obsidian-border flex items-center justify-between shrink-0 select-none">
        <div className="flex items-center gap-0.5">
          {(
            [
              ['files', 'Files'],
              ['changes', 'Changes'],
              ['tasks', 'Tasks'],
              ['memory', 'Recap'],
            ] as const
          )
            .filter(([id]) => !(id === 'memory' && session?.incognito))
            .map(([id, label]) => (
            <button
              key={id}
              type="button"
              onClick={() => setTab(id)}
              className={`px-2 py-1 rounded-md text-xs font-medium transition ${
                tab === id ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted hover:text-obsidian-text'
              }`}
            >
              {label}
              {id === 'tasks' && (session?.tasks?.items.filter((t) => t.status === 'in_progress').length || 0) > 0 && (
                <span className="ml-1 inline-block w-1.5 h-1.5 rounded-full bg-orchid-amber align-middle" />
              )}
            </button>
          ))}
        </div>
        <div className="flex items-center gap-1.5">
          <span className="font-mono text-[10px] text-obsidian-muted">
            {tab === 'files' ? (editingPreset ? `presets/${editingPreset.name}.md` : 'files/') : tab === 'memory' ? 'recap.md' : ''}
          </span>
          <button
            type="button"
            onClick={onToggleMaximize}
            title={maximized ? 'Restore (Esc)' : 'Maximize panel'}
            className="p-1 rounded text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
          >
            {maximized ? <Minimize2 className="w-3.5 h-3.5" /> : <Maximize2 className="w-3.5 h-3.5" />}
          </button>
        </div>
      </div>

      {tab === 'changes' || tab === 'tasks' ? (
        !session ? (
          <div className="flex-1 flex items-center justify-center p-6 text-center font-mono text-xs text-obsidian-muted">
            Start or select a chat first
          </div>
        ) : tab === 'changes' ? (
          <ChangesPanel
            sessionId={session.id}
            refreshKey={refreshKey}
            busy={busy}
            onToast={onToast}
            onChanged={() => api.listFiles(session.id).then((r) => onFilesUpdated(r.files)).catch(() => {})}
          />
        ) : (
          <TasksPanel
            sessionId={session.id}
            tasks={session.tasks || null}
            onTasks={(t: TaskList) => onSessionUpdated({ ...session, tasks: t })}
            onToast={onToast}
          />
        )
      ) : tab === 'files' ? (
        editingPreset ? (
          <div className="flex-1 flex flex-col min-h-0">
            <div className="px-3 py-2 border-b border-obsidian-border flex items-center justify-between bg-obsidian-bg/60">
              <span className="font-mono text-xs text-orchid-blue">
                {editingPreset.name}.md
              </span>
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={onClearEditingPreset}
                  className="px-2 py-0.5 rounded bg-obsidian-elevated border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text transition"
                >
                  Back
                </button>
                <button
                  type="button"
                  onClick={handleSaveEditor}
                  className="px-2 py-0.5 rounded bg-orchid-blue/15 border border-orchid-blue/40 font-mono text-[10.5px] text-orchid-blue hover:bg-orchid-blue/25 transition"
                >
                  Save
                </button>
              </div>
            </div>
            <div className="flex-1 p-3 bg-obsidian-bg">
              <textarea
                value={presetDraft}
                onChange={(e) => setPresetDraft(e.target.value)}
                onKeyDown={(e) => {
                  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
                    e.preventDefault();
                    handleSaveEditor();
                  }
                }}
                className="w-full h-full bg-transparent font-mono text-xs leading-relaxed text-obsidian-text focus:outline-none resize-none"
              />
            </div>
          </div>
        ) : !session ? (
          <div className="flex-1 flex items-center justify-center p-6 text-center font-mono text-xs text-obsidian-muted">
            Start or select a chat to inspect session files/
          </div>
        ) : (
          <div className="flex-1 flex flex-col min-h-0">
            <div className="p-2 border-b border-obsidian-border shrink-0">
              <LinkedFolder
                session={session}
                rulesFile={session.rules_file ?? null}
                refreshKey={refreshKey}
                busy={busy}
                onSessionUpdated={onSessionUpdated}
                onToast={onToast}
              />
            </div>
            <div className="p-2 border-b border-obsidian-border space-y-0.5 shrink-0 max-h-48 overflow-y-auto select-none">
              <div className="flex items-center justify-between px-1.5 pb-1">
                <span className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">
                  {files.length} file{files.length === 1 ? '' : 's'}
                </span>
                <input
                  ref={uploadRef}
                  type="file"
                  multiple
                  className="hidden"
                  onChange={async (e) => {
                    const picked = Array.from(e.target.files || []);
                    e.target.value = '';
                    if (!picked.length || !session) return;
                    const res = await api.uploadFiles(session.id, picked);
                    onFilesUpdated(res.files);
                    onToast(`Uploaded ${res.uploaded.length} file(s)`);
                  }}
                />
                <button
                  type="button"
                  onClick={() => uploadRef.current?.click()}
                  className="flex items-center gap-1 font-mono text-[10px] text-orchid-blue hover:underline"
                >
                  <Upload className="w-3 h-3" />
                  <span>Upload</span>
                </button>
              </div>

              {files.length === 0 && (
                <div className="px-2 py-3 text-center font-mono text-[11px] text-obsidian-muted/70">
                  files/ is empty
                </div>
              )}

              {fileMenu && (
                <ContextMenu
                  x={fileMenu.x}
                  y={fileMenu.y}
                  onClose={() => setFileMenu(null)}
                  items={[
                    { label: 'Open with Windows', onSelect: () => void api.openFileInWindows(session.id, fileMenu.name).catch(() => {}) },
                    { label: 'Copy path', onSelect: () => void navigator.clipboard.writeText(`files/${fileMenu.name}`) },
                    { label: 'Rename', onSelect: () => setRenamingFile(fileMenu.name) },
                    { label: session.incognito ? 'Delete…' : 'Move to Recycle Bin…', onSelect: () => void trashFile(session.id, fileMenu.name), danger: true },
                  ]}
                />
              )}
              {files.map((f) => {
                const active = f.name === selectedFile;
                const Icon = f.is_image
                  ? ImageIcon
                  : f.ext === '.html' || f.ext === '.svg'
                    ? LayoutTemplate
                    : f.is_text
                      ? FileText
                      : FileCode2;
                return (
                  <div
                    key={f.name}
                    onClick={() => {
                      setSelectedFile(f.name);
                      setRawMode(false);
                    }}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setFileMenu({ name: f.name, x: e.clientX, y: e.clientY });
                    }}
                    className={`group w-full px-2.5 py-1.5 rounded-md text-xs flex items-center justify-between cursor-pointer transition ${
                      active
                        ? 'bg-obsidian-elevated text-obsidian-text'
                        : 'hover:bg-obsidian-elevated/60 text-obsidian-muted hover:text-obsidian-text'
                    }`}
                  >
                    <span className="flex items-center gap-2 font-mono text-[11.5px] min-w-0">
                      <Icon className={`w-3.5 h-3.5 shrink-0 ${active ? 'text-orchid-blue' : ''}`} />
                      {renamingFile === f.name ? (
                        <RenameInput
                          initial={f.name.split('/').pop() || f.name}
                          onSave={(v) => void renameFile(session.id, f.name, v)}
                          onCancel={() => setRenamingFile(null)}
                        />
                      ) : (
                      <span className="truncate">{f.name}{dirty.has(f.name) && <span title="Unsaved edits (Ctrl+S)" className="ml-1.5 inline-block w-1.5 h-1.5 rounded-full bg-orchid-amber align-middle" />}</span>
                      )}
                    </span>
                    <span className="flex items-center gap-1.5 shrink-0">
                      <span className="font-mono text-[10px] text-obsidian-muted">
                        {Math.max(1, Math.round(f.size / 1024))} KB
                      </span>
                      <button
                        type="button"
                        onClick={async (e) => {
                          e.stopPropagation();
                          await trashFile(session.id, f.name);
                        }}
                        className="hidden group-hover:inline-flex p-0.5 text-obsidian-muted hover:text-orchid-crimson"
                      >
                        <Trash2 className="w-3 h-3" />
                      </button>
                    </span>
                  </div>
                );
              })}
            </div>

            {activeInfo && (
              <>
                <div className="px-3 py-2 border-b border-obsidian-border flex items-center justify-between bg-obsidian-bg/60 shrink-0">
                  <span className="font-mono text-xs text-obsidian-text truncate">
                    {activeInfo.name}
                  </span>
                  {activeInfo.is_text && (
                    <div className="flex items-center gap-1">
                      {isHtmlOrSvg && (
                        <button
                          type="button"
                          title="Open in your default browser"
                          onClick={() => api.openFileInWindows(session.id, activeInfo.name)}
                          className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-obsidian-elevated border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text transition"
                        >
                          <ExternalLink className="w-3 h-3" /> Browser
                        </button>
                      )}
                      <button
                        type="button"
                        title={maximized ? 'Restore (Esc)' : 'Full view'}
                        onClick={onToggleMaximize}
                        className="p-1 rounded bg-obsidian-elevated border border-obsidian-border text-obsidian-muted hover:text-obsidian-text transition"
                      >
                        {maximized ? <Minimize2 className="w-3 h-3" /> : <Maximize2 className="w-3 h-3" />}
                      </button>
                      {(isMd || isHtmlOrSvg) && (
                        <button
                          type="button"
                          onClick={() => setRawMode((v) => !v)}
                          className="px-2 py-0.5 rounded bg-obsidian-elevated border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text transition"
                        >
                          {rawMode ? 'Preview' : isHtmlOrSvg ? 'Code' : 'Raw'}
                        </button>
                      )}
                      <button
                        type="button"
                        disabled={loadedKey !== fileKey}
                        onClick={handleSaveEditor}
                        className="px-2 py-0.5 rounded bg-orchid-blue/15 border border-orchid-blue/40 font-mono text-[10.5px] text-orchid-blue hover:bg-orchid-blue/25 transition"
                      >
                        Save
                      </button>
                    </div>
                  )}
                </div>

                <div className="flex-1 min-h-0 overflow-y-auto p-3 bg-obsidian-bg">
                  {activeInfo.is_image ? (
                    <div className="space-y-3">
                      <img
                        src={`/api/sessions/${encodeURIComponent(session.id)}/files/${activeInfo.name.split('/').map(encodeURIComponent).join('/')}?raw=true`}
                        alt={activeInfo.name}
                        className="w-full rounded-lg border border-obsidian-border"
                      />
                      <button
                        type="button"
                        onClick={() => api.openFileInWindows(session.id, activeInfo.name)}
                        className="w-full py-1.5 rounded-lg bg-obsidian-elevated hover:bg-obsidian-border border border-obsidian-border text-xs text-obsidian-text transition"
                      >
                        Open in Windows
                      </button>
                    </div>
                  ) : !activeInfo.is_text ? (
                    <div className="h-full flex flex-col items-center justify-center text-center p-4 space-y-3">
                      <div className="text-xs font-medium text-obsidian-text">{activeInfo.name}</div>
                      <div className="font-mono text-[11px] text-obsidian-muted">
                        {Math.max(1, Math.round(activeInfo.size / 1024))} KB · {activeInfo.ext || 'binary'}
                      </div>
                      <button
                        type="button"
                        onClick={() => api.openFileInWindows(session.id, activeInfo.name)}
                        className="px-3 py-1.5 rounded-lg bg-obsidian-elevated hover:bg-obsidian-border border border-obsidian-border text-xs text-obsidian-text transition"
                      >
                        Open in Windows
                      </button>
                    </div>
                  ) : isHtmlOrSvg && !rawMode ? (
                    <iframe
                      sandbox="allow-scripts"
                      srcDoc={`<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:">${fileContent}`}
                      title={activeInfo.name}
                      className="w-full h-full min-h-[280px] rounded-lg border border-obsidian-border bg-obsidian-bg"
                    />
                  ) : isMd && !rawMode ? (
                    <MarkdownView text={fileContent} />
                  ) : (
                    <textarea
                      value={fileContent}
                      disabled={loadedKey !== fileKey}
                      onChange={(e) => { drafts.current.set(fileKey, e.target.value); setFileContent(e.target.value); if (selectedFile) setDirty((d) => new Set(d).add(selectedFile)); }}
                      onKeyDown={(e) => {
                        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
                          e.preventDefault();
                          handleSaveEditor();
                        }
                      }}
                      className="w-full h-full min-h-[260px] bg-transparent font-mono text-xs leading-relaxed text-obsidian-text focus:outline-none resize-none"
                    />
                  )}
                </div>
              </>
            )}
          </div>
        )
      ) : !session ? (
        <div className="flex-1 flex items-center justify-center p-6 text-center font-mono text-xs text-obsidian-muted">
          Start or select a chat to see its recap
        </div>
      ) : (
        <div className="flex-1 flex flex-col min-h-0 p-3 space-y-3">
          {/* Pinned Global Memory Card */}
          <div className="p-2.5 rounded-lg bg-obsidian-bg border border-obsidian-border space-y-2">
            <div className="flex items-center justify-between gap-2">
              <div>
                <div className="text-xs font-semibold text-obsidian-text">About me (about-me.md)</div>
                <div className="font-mono text-[10px] text-obsidian-muted">
                  {session.memory_enabled
                    ? `Pinned snapshot (${(session.memory_snapshot || '').length} chars)`
                    : 'Disabled (0 tokens used)'}
                </div>
              </div>
              <button
                type="button"
                onClick={handleToggleGlobalMem}
                className={`px-2 py-0.5 rounded font-mono text-[10.5px] border transition ${
                  session.memory_enabled
                    ? 'bg-orchid-blue/15 border-orchid-blue/40 text-orchid-blue'
                    : 'bg-obsidian-surface border-obsidian-border text-obsidian-muted'
                }`}
              >
                {session.memory_enabled ? 'ON' : 'OFF'}
              </button>
            </div>
            {session.memory_enabled && (
              <button
                type="button"
                onClick={handleReloadGlobalMem}
                className="w-full py-1 rounded bg-obsidian-surface hover:bg-obsidian-elevated border border-obsidian-border font-mono text-[10.5px] text-obsidian-muted hover:text-obsidian-text flex items-center justify-center gap-1.5 transition"
              >
                <RefreshCw className="w-3 h-3 text-orchid-blue" />
                <span>Reload about-me.md</span>
              </button>
            )}
          </div>

          <div className="flex items-center justify-between">
            <div>
              <div className="text-xs font-semibold text-obsidian-text">Session recap</div>
              <div className="font-mono text-[10.5px] text-obsidian-muted">
                recap.md (read by list_recaps)
              </div>
            </div>
            <button
              type="button"
              disabled={refreshingSummary}
              onClick={handleRefreshSummary}
              className="px-2.5 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border border border-obsidian-border text-[11px] text-obsidian-text flex items-center gap-1.5 transition disabled:opacity-50"
            >
              <Sparkles className="w-3 h-3 text-orchid-blue" />
              <span>{refreshingSummary ? 'Working...' : 'Refresh'}</span>
            </button>
          </div>

          <textarea
            value={summaryDraft}
            onChange={(e) => setSummaryDraft(e.target.value)}
            placeholder="No recap yet. Click Refresh or write short notes about this chat."
            className="flex-1 w-full p-2.5 rounded-lg bg-obsidian-bg border border-obsidian-border font-mono text-xs leading-relaxed text-obsidian-text focus:outline-none focus:border-orchid-blue resize-none"
          />

          <button
            type="button"
            onClick={async () => {
              await api.saveRecap(session.id, summaryDraft);
              onSummaryUpdated(summaryDraft);
              onToast('Saved recap.md');
            }}
            className="w-full py-1.5 rounded-lg bg-orchid-blue hover:bg-blue-500 text-xs font-medium text-white transition"
          >
            Save recap.md
          </button>
        </div>
      )}
    </aside>
  );
}
