// The MCP servers (05-agent §19) as Settings and the permissions popover see
// them. App passes the `mcp.updated` events on.
import { useCallback, useEffect, useState } from 'react';
import { api } from '../api/client';
import type { McpInfo, McpServer, PermissionLevel } from '../api/types';

const listeners = new Set<() => void>();
export const mcpUpdated = () => listeners.forEach((l) => l());

/** `sessionId`: also which servers are for that chat. */
export function useMcp(sessionId: string | null, onError?: (m: string) => void) {
  const [info, setInfo] = useState<McpInfo | null>(null);
  const reload = useCallback(
    () =>
      api
        .getMcp(sessionId)
        .then(setInfo)
        .catch((e) => onError?.(e instanceof Error ? e.message : String(e))),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sessionId]
  );
  useEffect(() => {
    void reload();
    // Starting a server sends several in a row.
    let t: ReturnType<typeof setTimeout> | undefined;
    const soon = () => {
      clearTimeout(t);
      t = setTimeout(() => void reload(), 100);
    };
    listeners.add(soon);
    return () => {
      listeners.delete(soon);
      clearTimeout(t);
    };
  }, [reload]);
  return { info, reload };
}

/** The level in force in a chat, without Plan mode: what the chat says about
 * this server, then about all of them, then the server's own. */
export const levelIn = (s: McpServer, permissions: Record<string, PermissionLevel>): PermissionLevel =>
  permissions[`mcp:${s.entry.id}`] ?? permissions.mcp ?? s.entry.level ?? 'ask';
