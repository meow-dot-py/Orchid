// The MCP servers' part of the permissions popover (07-ui §4, 05-agent §19).
import { useState } from 'react';
import { X } from 'lucide-react';
import { api } from '../../api/client';
import type { McpAllowed, PermissionLevel } from '../../api/types';
import { levelIn, useMcp } from '../../state/mcp';
import { LevelButtons, PlanLock, permRow } from './permissionParts';

export function McpPermissions({
  sessionId,
  permissions,
  planMode,
  onChange,
  onOpenSettings,
}: {
  sessionId: string | null;
  permissions: Record<string, PermissionLevel>;
  planMode: boolean;
  onChange: (key: string, level: PermissionLevel) => void;
  onOpenSettings: () => void;
}) {
  const [error, setError] = useState('');
  const { info, reload } = useMcp(sessionId, setError);
  if (!info) return error ? <div className="mt-2 px-2 text-[11px] text-orchid-crimson">{error}</div> : null;
  const usable = info.servers.filter((s) => s.here && s.state !== 'off' && s.state !== 'waiting');
  const waiting = info.servers.filter((s) => s.state === 'waiting').length;
  const takeBack = async (a: McpAllowed) => {
    if (!sessionId) return;
    try {
      await api.patchSessionRaw(sessionId, { mcp_allowed: info.allowed.filter((x) => x !== a) });
      setError('');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    await reload();
  };
  if (!usable.length && !waiting && !info.error) return null;
  return (
    <div data-testid="mcp-permissions" className="mt-3 space-y-1.5">
      <div className="px-2 font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">MCP servers</div>
      {usable.map((s) => {
        const allowed = info.allowed.filter((a) => a.server === s.entry.id);
        return (
          <div key={s.entry.id} className="space-y-1">
            <div data-testid="mcp-permission" className={permRow}>
              <span className="font-mono text-[11px] text-obsidian-text truncate" title={s.entry.name}>{s.entry.name}</span>
              {planMode && !s.entry.in_plan ? (
                <PlanLock />
              ) : (
                <LevelButtons label={s.entry.name} value={levelIn(s, permissions)} onChange={(level) => onChange(`mcp:${s.entry.id}`, level)} />
              )}
            </div>
            {allowed.map((a) => (
              <div key={a.tool} className="flex items-center gap-1.5 pl-4 pr-2 text-[11px] text-obsidian-muted">
                <span className="flex-1 min-w-0 truncate">
                  <code className="font-mono">{a.tool}</code> runs without asking in this chat
                </span>
                <button type="button" title="Ask again" aria-label={`Ask again for ${a.tool}`} onClick={() => void takeBack(a)} className="p-0.5 hover:text-orchid-crimson">
                  <X className="w-3 h-3" />
                </button>
              </div>
            ))}
          </div>
        );
      })}
      {(waiting > 0 || info.error) && (
        <button type="button" onClick={onOpenSettings} className="px-2 text-left text-[11px] text-orchid-amber hover:underline">
          {info.error
            ? "The file with your servers can't be read. Open Settings"
            : `${waiting === 1 ? 'One server is' : `${waiting} servers are`} waiting for you in Settings`}
        </button>
      )}
      {error && <div className="px-2 text-[11px] text-orchid-crimson">{error}</div>}
    </div>
  );
}
