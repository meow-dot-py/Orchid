// Fit badge (04-inference §3.3): whether a local model fits before loading.
import type { FitBadge as Badge } from '../../api/types';

const LOOK: Record<Badge, { label: string; cls: string }> = {
  fits: { label: 'Fits in VRAM', cls: 'border-orchid-emerald/40 text-orchid-emerald' },
  partial: { label: 'Partly on CPU', cls: 'border-orchid-amber/40 text-orchid-amber' },
  cpu: { label: 'CPU only', cls: 'border-obsidian-border text-obsidian-muted' },
  too_large: { label: 'Too large', cls: 'border-orchid-crimson/40 text-orchid-crimson' },
  unknown: { label: 'Fit unknown', cls: 'border-obsidian-border text-obsidian-muted' },
};

export function FitBadge({ badge, reason }: { badge: Badge; reason?: string }) {
  const l = LOOK[badge] || LOOK.unknown;
  return (
    <span data-testid="fit-badge" title={reason ? `About: ${reason}` : undefined} className={`px-1 rounded border font-mono text-[9.5px] ${l.cls}`}>
      {l.label}
    </span>
  );
}
