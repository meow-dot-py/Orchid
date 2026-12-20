// Linked folder (spec 05 §6): link any folder to the chat (e.g. a git repo),
// see its tree with .gitignore applied and change badges, and which rules
// file (ORCHID.md, AGENTS.md, CLAUDE.md) goes into the prompt.
import { useEffect, useState } from 'react';
import { ChevronRight, File, Folder, FolderOpen, Link2, Unlink } from 'lucide-react';
import { api } from '../../api/client';
import { withFileRetry } from '../../ui/retry';
import type { SessionDetail, TreeEntry } from '../../api/types';
import { ContextMenu, RenameInput } from '../../ui/ContextMenu';
import { confirmDialog, promptDialog } from '../../ui/dialog';

/** Shared by every level of the tree: the right-click target and rename. */
interface TreeActions {
  renaming: string | null;
  onMenu: (path: string, kind: 'file' | 'dir', x: number, y: number) => void;
  onRename: (from: string, newName: string) => void;
  onCancelRename: () => void;
}

function Dir({ sessionId, path, refreshKey, actions }: { sessionId: string; path: string; refreshKey: number; actions: TreeActions }) {
  const [entries, setEntries] = useState<TreeEntry[] | null>(null);
  const [open, setOpen] = useState<Set<string>>(new Set());
  useEffect(() => {
    api
      .getTree(sessionId, 'linked', path)
      .then((r) => setEntries(r.entries))
      .catch(() => setEntries([]));
  }, [sessionId, path, refreshKey]);
  if (!entries) return <div className="pl-4 text-[10.5px] text-obsidian-muted">…</div>;
  return (
    <div className="pl-2.5">
      {entries.map((e) => {
        const child = path ? `${path}/${e.name}` : e.name;
        const isOpen = open.has(child);
        return (
          <div key={child}>
            {actions.renaming === child ? (
              <div className="flex items-center gap-1 py-0.5 pl-4">
                <RenameInput initial={e.name} onSave={(v) => actions.onRename(child, v)} onCancel={actions.onCancelRename} />
              </div>
            ) : (
            <button
              type="button"
              onContextMenu={(ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                actions.onMenu(child, e.kind === 'dir' ? 'dir' : 'file', ev.clientX, ev.clientY);
              }}
              onClick={() =>
                e.kind === 'dir' &&
                setOpen((s) => {
                  const n = new Set(s);
                  if (n.has(child)) n.delete(child);
                  else n.add(child);
                  return n;
                })
              }
              title={`@/${child}`}
              className="w-full flex items-center gap-1 py-0.5 text-left font-mono text-[11px] text-obsidian-text hover:bg-obsidian-elevated/60 rounded"
            >
              {e.kind === 'dir' ? (
                <>
                  <ChevronRight className={`w-3 h-3 text-obsidian-muted transition-transform ${isOpen ? 'rotate-90' : ''}`} />
                  {isOpen ? <FolderOpen className="w-3 h-3 text-orchid-blue/80" /> : <Folder className="w-3 h-3 text-orchid-blue/80" />}
                </>
              ) : (
                <>
                  <span className="w-3" />
                  <File className="w-3 h-3 text-obsidian-muted" />
                </>
              )}
              <span className="truncate">{e.name}</span>
              {e.changed && <span className="ml-auto mr-1 w-1.5 h-1.5 rounded-full bg-orchid-amber" title="Changed in this chat" />}
            </button>
            )}
            {e.kind === 'dir' && isOpen && <Dir sessionId={sessionId} path={child} refreshKey={refreshKey} actions={actions} />}
          </div>
        );
      })}
    </div>
  );
}

export function LinkedFolder({
  session,
  rulesFile,
  refreshKey,
  busy,
  onSessionUpdated,
  onToast,
}: {
  session: SessionDetail;
  rulesFile: string | null;
  refreshKey: number;
  /** A turn runs here: its folder can't change under it. */
  busy: boolean;
  onSessionUpdated: (s: SessionDetail) => void;
  onToast: (m: string) => void;
}) {
  const linked = session.workspace?.linked_folder || null;
  const readOnly = session.workspace?.access === 'read';
  const [menu, setMenu] = useState<{ path: string; kind: 'file' | 'dir'; x: number; y: number } | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [bump, setBump] = useState(0);
  const fail = (e: unknown) => onToast(e instanceof Error ? e.message : String(e));
  const actions: TreeActions = {
    renaming,
    onMenu: (path, kind, x, y) => setMenu({ path, kind, x, y }),
    onCancelRename: () => setRenaming(null),
    onRename: (from, newName) => {
      setRenaming(null);
      const dir = from.includes('/') ? from.slice(0, from.lastIndexOf('/') + 1) : '';
      withFileRetry(() => api.renameInTree(session.id, 'linked', from, dir + newName))
        .then(() => setBump((b) => b + 1))
        .catch(fail);
    },
  };
  const trash = async (path: string) => {
    if (!(await confirmDialog({ title: `Move @/${path} to the Recycle Bin?`, body: 'You can restore it from the Recycle Bin.', confirmLabel: 'Move to Recycle Bin', danger: true }))) return;
    withFileRetry(() => api.trashInTree(session.id, 'linked', path))
      .then(() => {
        setBump((b) => b + 1);
        onToast(`Moved ${path} to the Recycle Bin`);
      })
      .catch(fail);
  };

  const setWorkspace = async (workspace: Record<string, unknown>) => {
    try {
      await api.patchSessionRaw(session.id, { workspace });
      const r = await api.getSession(session.id);
      onSessionUpdated(r.session);
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
    }
  };

  const link = async () => {
    const r = await api.pickFolder().catch(() => ({ path: null }));
    const path = r.path || (await promptDialog({ title: 'Link a folder', label: 'Full path of the folder', placeholder: 'C:\\path\\to\\project', confirmLabel: 'Link' }));
    if (path) await setWorkspace({ linked_folder: path });
  };

  if (!linked) {
    return (
      <button
        type="button"
        onClick={link}
        disabled={busy}
        title={busy ? 'Wait for the answer to finish' : undefined}
        className="disabled:opacity-40 disabled:pointer-events-none w-full flex items-center justify-center gap-1.5 py-1.5 rounded-lg border border-dashed border-obsidian-border text-[11px] text-obsidian-muted hover:text-obsidian-text hover:border-orchid-blue/50 transition"
      >
        <Link2 className="w-3.5 h-3.5" /> Link a folder (e.g. a project)
      </button>
    );
  }

  return (
    <div className="rounded-lg border border-obsidian-border bg-obsidian-bg/60 p-2 space-y-1.5">
      <div className="flex items-center gap-1.5">
        <Link2 className="w-3.5 h-3.5 text-orchid-blue shrink-0" />
        <span className="flex-1 font-mono text-[10.5px] text-obsidian-text truncate" title={linked}>
          @/ = {linked}
        </span>
        <button
          type="button"
          title={busy ? 'Unlink: wait for the answer to finish' : 'Unlink'}
          disabled={busy}
          onClick={() => setWorkspace({ linked_folder: null })}
          className="text-obsidian-muted hover:text-orchid-crimson disabled:opacity-40"
        >
          <Unlink className="w-3 h-3" />
        </button>
      </div>
      <div className="flex items-center justify-between gap-2 text-[10.5px] text-obsidian-muted">
        <span>{rulesFile ? `Rules: ${rulesFile} (in the prompt)` : 'No ORCHID.md / AGENTS.md / CLAUDE.md'}</span>
        <label className="flex items-center gap-1">
          <input
            type="checkbox"
            checked={session.workspace?.access === 'read'}
            onChange={(e) => setWorkspace({ access: e.target.checked ? 'read' : 'read_write' })}
          />
          read-only
        </label>
      </div>
      <div className="max-h-64 overflow-y-auto -ml-2.5">
        <Dir sessionId={session.id} path="" refreshKey={refreshKey + bump} actions={actions} />
      </div>
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          onClose={() => setMenu(null)}
          items={[
            { label: 'Copy path', onSelect: () => void navigator.clipboard.writeText(`@/${menu.path}`) },
            {
              label: 'Copy full path',
              onSelect: () => void navigator.clipboard.writeText(`${linked.replace(/[\\/]+$/, '')}\\${menu.path.replace(/\//g, '\\')}`),
            },
            ...(readOnly
              ? []
              : [
                  { label: 'Rename', onSelect: () => setRenaming(menu.path) },
                  { label: 'Move to Recycle Bin…', onSelect: () => trash(menu.path), danger: true },
                ]),
          ]}
        />
      )}
    </div>
  );
}
