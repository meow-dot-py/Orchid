// The tools of an MCP server in Settings: what each says, and what the user
// lets it do (05-agent §19).
import { useState, type ReactNode } from 'react';
import type { McpEntry, McpSaid, McpServer, McpTool } from '../../api/types';
import { btnCls, inputCls, Segments } from './parts';
import { claimsText } from './mcpEntry';

function Said({ said }: { said: McpSaid }) {
  const claims = claimsText(said.claims);
  return (
    <div className="space-y-1 font-mono text-[11px] text-obsidian-muted whitespace-pre-wrap break-words">
      <div className="text-obsidian-text">{said.description || '(no description)'}</div>
      {claims && <div>The server says: {claims}. Nobody checks this.</div>}
      <pre className="whitespace-pre-wrap break-words">{JSON.stringify(said.parameters, null, 2)}</pre>
    </div>
  );
}

/** One line, with everything the server says about the tool below it. */
export function ToolDetails({ tool, children }: { tool: McpTool; children?: ReactNode }) {
  return (
    <div data-testid="mcp-tool" className="flex items-start gap-2 rounded px-1.5 py-1 hover:bg-obsidian-elevated/40">
      <details className="flex-1 min-w-0">
        <summary className="cursor-pointer truncate text-[11.5px]">
          <code className="font-mono text-obsidian-text">{tool.name}</code>
          <span className="text-obsidian-muted"> {tool.description.split('\n')[0]}</span>
        </summary>
        <div className="mt-1.5 mb-1 pl-3 border-l border-obsidian-border">
          <Said said={tool} />
        </div>
      </details>
      {tool.reason ? <span className="shrink-0 max-w-[45%] text-[11px] text-orchid-amber">Left out: {tool.reason}</span> : children}
    </div>
  );
}

/** `onSave`: change the entry. `onAccept`: say yes to tools as shown. */
export function McpTools({
  server,
  busy,
  onSave,
  onAccept,
  onForget,
}: {
  server: McpServer;
  busy: boolean;
  onSave: (patch: Partial<McpEntry>) => void;
  onAccept: (tools: McpTool[], instructions: boolean) => void;
  onForget: (tools: McpTool[]) => void;
}) {
  const [filter, setFilter] = useState('');
  const all = server.tools || [];
  const news = all.filter((t) => t.state === 'new' || t.state === 'changed');
  const gone = all.filter((t) => t.state === 'gone');
  const words = filter.toLowerCase().split(/\s+/).filter(Boolean);
  const listed = all.filter((t) => !news.includes(t) && words.every((w) => `${t.name} ${t.description}`.toLowerCase().includes(w)));
  const setMode = (t: McpTool, mode: string) => {
    const tools = { ...(server.entry.tools || {}) };
    if (mode === 'on') delete tools[t.name];
    else tools[t.name] = mode as 'ask' | 'off';
    onSave({ tools });
  };
  const waiting = news.length + (server.new_instructions === undefined ? 0 : 1);
  return (
    <div className="space-y-3">
      {waiting > 0 && (
        <div data-testid="mcp-news" className="rounded-lg border border-orchid-amber/40 bg-orchid-amber/5 p-3 space-y-2 text-[11.5px] text-obsidian-text">
          <div>This server isn't the same as when you last looked. What is new or different stays off until you accept it.</div>
          {news.map((t) => (
            <div key={t.name} className="rounded border border-obsidian-border bg-obsidian-bg p-2 space-y-1.5">
              <div className="flex items-center gap-2">
                <code className="font-mono">{t.name}</code>
                <span className="flex-1 text-obsidian-muted">{t.state === 'new' ? 'New' : 'Changed'}</span>
                <button type="button" disabled={busy} onClick={() => onAccept([t], false)} className={btnCls}>
                  Accept
                </button>
              </div>
              {t.was ? (
                <div className="grid grid-cols-2 gap-3">
                  <div><div className="mb-1 text-obsidian-muted">Before</div><Said said={t.was} /></div>
                  <div><div className="mb-1 text-obsidian-muted">Now</div><Said said={t} /></div>
                </div>
              ) : (
                <Said said={t} />
              )}
            </div>
          ))}
          {server.new_instructions !== undefined && (
            <div className="rounded border border-obsidian-border bg-obsidian-bg p-2 space-y-1.5">
              <div className="flex items-center gap-2">
                <span className="flex-1">Its instructions for the model</span>
                <button type="button" disabled={busy} onClick={() => onAccept([], true)} className={btnCls}>
                  Accept
                </button>
              </div>
              <div className="grid grid-cols-2 gap-3 font-mono text-[11px] text-obsidian-muted whitespace-pre-wrap break-words">
                <div><div className="mb-1 font-sans">Before</div>{server.instructions || '(none)'}</div>
                <div><div className="mb-1 font-sans">Now</div>{server.new_instructions || '(none)'}</div>
              </div>
            </div>
          )}
          {waiting > 1 && (
            <button type="button" disabled={busy} onClick={() => onAccept(news, server.new_instructions !== undefined)} className={btnCls}>
              Accept all
            </button>
          )}
        </div>
      )}
      <div className="flex items-center gap-3">
        <span className="flex-1 text-xs font-semibold text-obsidian-text">Tools</span>
        {gone.length > 1 && (
          <button type="button" disabled={busy} onClick={() => onForget(gone)} className={btnCls}>
            Forget the {gone.length} it no longer has
          </button>
        )}
        <input aria-label="Filter tools" placeholder="Filter" value={filter} onChange={(e) => setFilter(e.target.value)} className={`${inputCls} !w-52`} />
      </div>
      <div className="space-y-0.5">
        {listed.map((t) => (
          <ToolDetails key={t.name} tool={t}>
            {t.state === 'gone' ? (
              <span className="flex shrink-0 items-center gap-2 text-[11px] text-obsidian-muted">
                The server no longer has it
                <button type="button" aria-label={`Forget ${t.name}`} title="Take it off this list. If it comes back, you are asked to accept it." disabled={busy} onClick={() => onForget([t])} className={btnCls}>
                  Forget
                </button>
              </span>
            ) : (
              <Segments label={t.name} disabled={busy} value={t.level || 'on'} options={[['on', 'On'], ['ask', 'Always ask'], ['off', 'Off']]} onChange={(m) => setMode(t, m)} />
            )}
          </ToolDetails>
        ))}
        {listed.length === 0 && <div className="px-1.5 text-[11px] text-obsidian-muted">{all.length ? 'Nothing matches.' : 'It offers no tools.'}</div>}
      </div>
    </div>
  );
}
