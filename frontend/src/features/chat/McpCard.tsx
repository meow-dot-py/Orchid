// What a card shows of an MCP server's tool (07-ui §4, 05-agent §19).
import type { McpAsk } from '../../api/types';
import { claimsText } from '../settings/mcpEntry';

/** Where the call goes, and what the tool is. */
export function McpNote({ ask }: { ask: McpAsk }) {
  const claims = claimsText(ask.claims);
  return (
    <div data-testid="mcp-note" className="px-3.5 py-2 border-b border-obsidian-border text-[11.5px] text-obsidian-text space-y-1">
      <div>
        {ask.on_this_pc ? 'Runs on this PC' : <span className="text-violet-300">Goes to <code className="font-mono">{ask.host}</code></span>}
      </div>
      {ask.first_use && <div className="text-orchid-amber">The first time this chat uses this server, so Orchid asks even on Auto.</div>}
      <details className="text-obsidian-muted">
        <summary className="cursor-pointer hover:text-obsidian-text">What this tool is</summary>
        <div className="mt-1 max-h-48 overflow-y-auto whitespace-pre-wrap break-words">{ask.description || 'The server gives no description.'}</div>
        {claims && <div className="mt-1">The server says: {claims}. Nobody checks this.</div>}
      </details>
    </div>
  );
}

/** Images a tool returned, kept in the chat's files. */
export function McpImages({ images, sessionId }: { images?: string[]; sessionId: string | null }) {
  if (!images?.length || !sessionId) return null;
  return (
    <div data-testid="mcp-images" className="flex flex-wrap gap-2 px-3 py-2 border-t border-obsidian-border">
      {images.map((path) => {
        const src = `/api/sessions/${encodeURIComponent(sessionId)}/files/${path.replace(/^files\//, '').split('/').map(encodeURIComponent).join('/')}?raw=true`;
        return (
          <a key={path} href={src} target="_blank" rel="noreferrer" title={path}>
            <img src={src} alt={path} className="max-h-64 max-w-full rounded border border-obsidian-border" />
          </a>
        );
      })}
    </div>
  );
}
