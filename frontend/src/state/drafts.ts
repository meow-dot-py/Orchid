import type { EffortLevel, FamilyEffort, ModelProfile, SamplersConfig } from '../api/types';

/** Greeting pool key in flavor.json for the current local time. */
export function timeBucket(): 'morning' | 'afternoon' | 'evening' | 'late_night' {
  const h = new Date().getHours();
  if (h >= 5 && h < 12) return 'morning';
  if (h >= 12 && h < 18) return 'afternoon';
  if (h >= 18 && h < 22) return 'evening';
  return 'late_night';
}

const EFFORT_ALIASES: Record<string, string> = {
  off: 'none',
  none: 'off',
  med: 'medium',
  medium: 'med',
};

const EFFORT_RANKS: Record<string, number> = {
  off: 0,
  none: 0,
  minimal: 1,
  min: 1,
  low: 2,
  med: 3,
  medium: 3,
  high: 4,
  // A tie goes to the lower one, so `xhigh` never turns into `max`.
  xhigh: 5,
  max: 6,
};

const EFFORT_LABELS: Record<string, string> = {
  off: 'Off',
  none: 'None',
  minimal: 'Minimal',
  min: 'Min',
  low: 'Low',
  med: 'Med',
  medium: 'Med',
  high: 'High',
  xhigh: 'XHigh',
  max: 'Max',
};

/** True when a wire effort string disables thinking (`off` or `none`). */
export function isEffortOff(effort: string): boolean {
  const low = effort.trim().toLowerCase();
  return low === 'off' || low === 'none';
}

/** Format a wire effort token (`off`, `none`, `minimal`, `med`, `xhigh`, …) for UI pills/buttons. */
export function formatEffortLabel(s: string): string {
  const clean = s.trim();
  if (!clean) return 'Med';
  const low = clean.toLowerCase();
  if (EFFORT_LABELS[low]) return EFFORT_LABELS[low];
  return clean.charAt(0).toUpperCase() + clean.slice(1);
}

/** Legacy alias for `formatEffortLabel`. */
export const capEffort = formatEffortLabel;

/** Mirror Rust `pattern_matches`: `=exact` checks whole part or trailing `/` / `\` segment; others are case-insensitive substrings. */
function patternMatches(pattern: string, parts: string[]): boolean {
  if (!pattern) return false;
  if (pattern.startsWith('=')) {
    const exact = pattern.slice(1).trim().toLowerCase();
    if (!exact) return false;
    return parts.some((part) => {
      const p = part.trim().toLowerCase();
      if (!p) return false;
      return p === exact || p.split(/[/\\]/).pop() === exact;
    });
  }
  const pat = pattern.toLowerCase();
  return parts.some((part) => part.toLowerCase().includes(pat));
}

/** Ordered supported effort levels for `model` (empty array hides the effort picker). */
export function effortLevelsForModel(
  model: ModelProfile | undefined,
  familyEfforts: FamilyEffort[] = []
): string[] {
  const generic =
    familyEfforts.find((f) => f.match.length === 0)?.effort_levels ?? ['off', 'low', 'med', 'high'];
  if (!model) return generic;
  if (!model.supports_thinking) return [];
  if (Array.isArray(model.effort_levels)) return model.effort_levels;
  if (model.family) {
    const byId = familyEfforts.find((f) => f.id.toLowerCase() === model.family!.toLowerCase());
    if (byId) return byId.effort_levels;
  }
  const parts = [model.id, model.remote_model || '', model.gguf_path || ''];
  for (const fam of familyEfforts) {
    if (fam.match.length === 0) continue;
    if (fam.match.some((tok) => patternMatches(tok, parts))) {
      return fam.effort_levels;
    }
  }
  return generic;
}

/**
 * Resolve `requested` effort against a model's ordered `supported` list,
 * mirroring Rust `Effort::resolve_for` (exact → alias → nearest/default).
 */
export function resolveEffortForModel(
  requested: string,
  supported: string[],
  policy: 'nearest' | 'default' = 'nearest'
): EffortLevel {
  const norm = requested.trim().toLowerCase() || 'med';
  if (supported.length === 0) return norm;
  const exact = supported.find((s) => s.toLowerCase() === norm);
  if (exact) return exact.toLowerCase();
  const alias = EFFORT_ALIASES[norm];
  if (alias) {
    const hit = supported.find((s) => s.toLowerCase() === alias);
    if (hit) return hit.toLowerCase();
  }
  const defaultPick = (): string => {
    const med = supported.find((s) => s.toLowerCase() === 'med' || s.toLowerCase() === 'medium');
    return (med ?? supported[Math.floor(supported.length / 2)]).toLowerCase();
  };
  if (policy === 'default') return defaultPick();
  const targetRank = EFFORT_RANKS[norm];
  if (targetRank === undefined) return defaultPick();
  let best: { diff: number; rank: number; level: string } | null = null;
  for (const s of supported) {
    const r = EFFORT_RANKS[s.toLowerCase()];
    if (r === undefined) continue;
    const diff = Math.abs(r - targetRank);
    if (!best || diff < best.diff || (diff === best.diff && r < best.rank)) {
      best = { diff, rank: r, level: s.toLowerCase() };
    }
  }
  return best ? best.level : defaultPick();
}

/**
 * Sampler values for a model at a given effort: instruct profile when thinking
 * is off or unsupported, thinking profile otherwise, completed from the
 * backend's fallback (`/api/bootstrap -> fallback_samplers`).
 */
export function resolveModelSamplers(
  model: ModelProfile | undefined,
  effort: EffortLevel,
  fallback: SamplersConfig
): SamplersConfig {
  const base: SamplersConfig = { ...fallback, max_tokens: fallback.max_tokens ?? null };
  if (!model) return base;
  const useInstruct = !model.supports_thinking || isEffortOff(effort);
  const chosen = useInstruct
    ? model.samplers_instruct || model.samplers_thinking
    : model.samplers_thinking || model.samplers_instruct;
  return chosen ? { ...base, ...chosen, max_tokens: chosen.max_tokens ?? base.max_tokens ?? null } : base;
}

/** Session id-friendly slug of the first message, or `fallback`. */
export function slugTitle(raw: string, fallback: string): string {
  return (
    (raw || fallback)
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .slice(0, 28) || fallback
  );
}

/** Placeholder until bootstrap delivers the real fallback samplers. */
export const UNSET_SAMPLERS: SamplersConfig = {
  temperature: 0,
  min_p: 0,
  top_p: 0,
  top_k: 0,
  presence_penalty: 0,
  repeat_penalty: 0,
  max_tokens: null,
};
