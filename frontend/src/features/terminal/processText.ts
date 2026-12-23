import type { BackgroundProcess } from '../../api/types';

const span = (s: number) => (s < 60 ? `${s}s` : s < 3600 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`);

/** How long it ran, or has been running. */
export const ranFor = (p: BackgroundProcess) => span(Math.max(0, Math.round(((p.ended_at ? Date.parse(p.ended_at) : Date.now()) - Date.parse(p.started_at)) / 1000)));

/** Its state in words (05-agent §20.3). */
export function stateText(p: BackgroundProcess): string {
  const code = p.exit_code === null || p.exit_code === undefined ? '' : ` with code ${p.exit_code}`;
  switch (p.state) {
    case 'running':
      return `Running · ${ranFor(p)}`;
    case 'left':
      return `Ended${code}, but something it started still runs`;
    case 'stopped':
      return `Stopped${p.reason ? ` ${p.reason}` : ''} · ${ranFor(p)}`;
    default:
      return `Ended${code} · ${ranFor(p)}`;
  }
}

export const stateDot = (p: BackgroundProcess) =>
  p.state === 'running' || p.state === 'left' ? 'bg-orchid-emerald animate-subtle-pulse' : p.state === 'ended' && p.exit_code ? 'bg-orchid-crimson' : 'bg-obsidian-muted';
