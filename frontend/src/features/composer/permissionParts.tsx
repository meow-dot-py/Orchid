// One row of the permissions popover.
import type { PermissionLevel } from '../../api/types';

export const permRow = 'flex items-center justify-between gap-2 px-2 py-1 rounded-lg bg-obsidian-bg border border-obsidian-border/80';

const ON: Record<PermissionLevel, string> = {
  off: 'bg-orchid-crimson/20 text-orchid-crimson',
  ask: 'bg-orchid-amber/20 text-orchid-amber',
  auto: 'bg-orchid-emerald/20 text-orchid-emerald',
};

export function LevelButtons({ label, value, onChange }: { label: string; value: PermissionLevel; onChange: (level: PermissionLevel) => void }) {
  return (
    <div role="group" aria-label={label} className="inline-flex items-center gap-0.5 p-0.5 rounded bg-obsidian-surface border border-obsidian-border shrink-0">
      {(['off', 'ask', 'auto'] as const).map((mode) => (
        <button
          key={mode}
          type="button"
          aria-pressed={value === mode}
          onClick={() => onChange(mode)}
          className={`px-1.5 py-0.5 rounded font-mono text-[10px] ${value === mode ? ON[mode] : 'text-obsidian-muted hover:text-obsidian-text transition'}`}
        >
          {mode.toUpperCase()}
        </button>
      ))}
    </div>
  );
}

export const PlanLock = () => (
  <span className="px-2 py-0.5 rounded bg-orchid-amber/15 border border-orchid-amber/30 font-mono text-[10px] text-orchid-amber shrink-0">PLAN→OFF</span>
);
