import { useEffect, useState } from 'react';
import { Cloud, Cpu, Minus, PanelLeft, PanelRight, Power, Square, SquareTerminal, WifiOff, X } from 'lucide-react';
import { useAllRunning } from '../../state/running';
import type { EngineStatus } from '../../api/types';
import { OrchidIcon } from '../../ui/OrchidIcon';

interface TopBarProps {
  sessionTitle: string;
  engine: EngineStatus;
  /** Label of the cloud provider serving the current chat, if any. */
  cloudLabel: string | null;
  /** The provider runs on this PC: "Local (external)" instead of Cloud. */
  cloudOnThisPc?: boolean;
  offline: boolean;
  onToggleSidebar: () => void;
  onToggleDrawer: () => void;
  /** Null while the chat doesn't exist yet. */
  onToggleTerminal: (() => void) | null;
  terminalOpen: boolean;
  onToggleEngine: () => void;
}

export function TopBar({
  sessionTitle,
  engine,
  cloudLabel,
  cloudOnThisPc = false,
  offline,
  onToggleSidebar,
  onToggleDrawer,
  onToggleTerminal,
  terminalOpen,
  onToggleEngine,
}: TopBarProps) {
  const running = useAllRunning();
  const [hasPywebview, setHasPywebview] = useState(() => Boolean(window.pywebview?.api));

  useEffect(() => {
    const sync = () => setHasPywebview(Boolean(window.pywebview?.api));
    window.addEventListener('pywebviewready', sync);
    return () => window.removeEventListener('pywebviewready', sync);
  }, []);

  const pillColor =
    engine.state === 'ready'
      ? 'text-orchid-emerald'
      : engine.state === 'loading'
        ? 'text-orchid-amber'
        : engine.state === 'error'
          ? 'text-orchid-crimson'
          : 'text-obsidian-muted';

  const dotClass =
    engine.state === 'ready'
      ? 'bg-orchid-emerald'
      : engine.state === 'loading'
        ? 'bg-orchid-amber animate-subtle-pulse'
        : engine.state === 'error'
          ? 'bg-orchid-crimson'
          : 'bg-obsidian-muted';

  const statusText =
    engine.state === 'ready'
      ? 'Ready'
      : engine.state === 'loading'
        ? 'Loading...'
        : engine.state === 'error'
          ? 'Error'
          : 'Idle';

  const isLoaded = engine.state === 'ready' || engine.state === 'loading';
  // On a cloud chat the local load state means nothing: the pill says Cloud,
  // and the power button only stays live to free VRAM still held locally
  // (spec 07-ui §3).
  const cloud = Boolean(cloudLabel);
  const powerEnabled = !cloud || isLoaded;

  return (
    <header className="h-10 shrink-0 bg-obsidian-surface border-b border-obsidian-border px-2.5 flex items-center justify-between gap-2 z-30 select-none">
      <div className="flex items-center gap-2 min-w-0 pywebview-no-drag">
        <button
          type="button"
          onClick={onToggleSidebar}
          title="Toggle Sidebar (Ctrl+B)"
          className="p-1.5 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
        >
          <PanelLeft className="w-4 h-4" />
        </button>

        <div className="flex items-center gap-2 min-w-0">
          <OrchidIcon className="w-5 h-5 shrink-0 text-orchid-blue" variant="sm" />
          <span className="text-[13px] font-semibold tracking-tight text-obsidian-text hidden sm:inline">
            Orchid
          </span>
          <span className="text-obsidian-muted/50 hidden sm:inline">/</span>
          <span className="font-mono text-xs text-obsidian-muted truncate">{sessionTitle}</span>
        </div>
      </div>

      {/* Native OS window drag handle */}
      <div
        onMouseDown={(e) => {
          if (e.button === 0 && window.pywebview?.api?.start_drag) {
            e.preventDefault();
            window.pywebview.api.start_drag();
          }
        }}
        onDoubleClick={() => window.pywebview?.api?.toggle_maximize()}
        className={`flex-1 h-full min-w-8 ${hasPywebview ? '' : 'pywebview-drag-region'}`}
      />

      <div className="flex items-center gap-1.5 shrink-0 pywebview-no-drag">
        {offline && (
          <div
            className="flex items-center gap-1 px-2 h-7 rounded-md border border-orchid-crimson/40 bg-orchid-crimson/10 font-mono text-[11px] text-orchid-crimson"
            title={`Offline: cloud models, web tools and remote access are off (Settings → General)${
              running ? `. ${running === 1 ? 'A command that runs' : `${running} commands that run`} in the background can still use the network` : ''
            }`}
          >
            <WifiOff className="w-3 h-3" />
            <span>Offline</span>
          </div>
        )}
        <div
          className="flex items-center rounded-md bg-obsidian-bg border border-obsidian-border overflow-hidden"
          title={
            cloud
              ? `This chat runs on ${cloudLabel}${cloudOnThisPc ? ', another program on this PC' : ''}`
              : engine.error || (engine.model_label ? `${engine.model_label} (-c ${engine.ctx})` : '0 GB VRAM')
          }
        >
          {cloud ? (
            cloudOnThisPc ? (
              <div className="flex items-center gap-1.5 px-2 h-7 font-mono text-[11px] text-orchid-emerald">
                <Cpu className="w-3 h-3" />
                <span>Local (external) · {cloudLabel}</span>
              </div>
            ) : (
              <div className="flex items-center gap-1.5 px-2 h-7 font-mono text-[11px] text-violet-400">
                <Cloud className="w-3 h-3" />
                <span>Cloud · {cloudLabel}</span>
              </div>
            )
          ) : (
            <div className={`flex items-center gap-1.5 px-2 h-7 font-mono text-[11px] ${pillColor}`}>
              <span className={`w-1.5 h-1.5 rounded-full ${dotClass}`} />
              <span>{statusText}</span>
            </div>
          )}
          <button
            type="button"
            onClick={onToggleEngine}
            disabled={!powerEnabled}
            title={
              cloud
                ? isLoaded
                  ? 'Unload local engine & free VRAM'
                  : 'Cloud model — nothing to load'
                : isLoaded
                  ? 'Unload model & free VRAM (/unload)'
                  : 'Load active model on Vulkan'
            }
            className={`h-7 px-2 border-l border-obsidian-border text-obsidian-muted transition flex items-center disabled:opacity-35 disabled:cursor-not-allowed ${
              !powerEnabled ? '' : isLoaded ? 'hover:bg-obsidian-elevated hover:text-orchid-crimson' : 'hover:bg-obsidian-elevated hover:text-orchid-emerald'
            }`}
          >
            <Power className="w-3.5 h-3.5" />
          </button>
        </div>

        <button
          type="button"
          onClick={() => onToggleTerminal?.()}
          aria-disabled={!onToggleTerminal}
          aria-pressed={terminalOpen}
          title={onToggleTerminal ? 'Terminal (Ctrl+`)' : 'Terminal: a new chat has one after its first message'}
          className={`p-1.5 rounded-md transition ${
            !onToggleTerminal ? 'text-obsidian-muted opacity-35 cursor-not-allowed' : terminalOpen ? 'text-obsidian-text bg-obsidian-elevated' : 'text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated'
          }`}
        >
          <SquareTerminal className="w-4 h-4" />
        </button>

        <button
          type="button"
          onClick={onToggleDrawer}
          title="Toggle Artifacts & Memory Drawer (Ctrl+\)"
          className="p-1.5 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated transition"
        >
          <PanelRight className="w-4 h-4" />
        </button>

        {hasPywebview && (
          <div className="flex items-stretch self-stretch -mr-2.5 ml-1">
            <button
              type="button"
              onClick={() => window.pywebview?.api?.minimize()}
              title="Minimize"
              className="w-[46px] h-10 text-obsidian-muted hover:text-obsidian-text hover:bg-white/[0.08] flex items-center justify-center transition-colors duration-100"
            >
              <Minus className="w-3.5 h-3.5" />
            </button>
            <button
              type="button"
              onClick={() => window.pywebview?.api?.toggle_maximize()}
              title="Maximize / Restore"
              className="w-[46px] h-10 text-obsidian-muted hover:text-obsidian-text hover:bg-white/[0.08] flex items-center justify-center transition-colors duration-100"
            >
              <Square className="w-3 h-3" />
            </button>
            <button
              type="button"
              onClick={() => window.pywebview?.api?.close()}
              title="Close Orchid"
              className="w-[46px] h-10 text-obsidian-muted hover:text-white hover:bg-[#c42b1c] flex items-center justify-center transition-colors duration-100"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        )}
      </div>
    </header>
  );
}
