import type { EffortLevel, ModelProfile, SamplersConfig } from '../api/types';

/** Greeting pool key in flavor.json for the current local time. */
export function timeBucket(): 'morning' | 'afternoon' | 'evening' | 'late_night' {
  const h = new Date().getHours();
  if (h >= 5 && h < 12) return 'morning';
  if (h >= 12 && h < 18) return 'afternoon';
  if (h >= 18 && h < 22) return 'evening';
  return 'late_night';
}

/** Wire effort (`off|low|med|high`) to the UI label. */
export function capEffort(s: string): EffortLevel {
  const low = s.toLowerCase();
  if (low === 'off') return 'Off';
  if (low === 'low') return 'Low';
  if (low === 'high') return 'High';
  return 'Med';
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
  if (!model) return { ...fallback };
  const useInstruct = !model.supports_thinking || effort === 'Off';
  const chosen = useInstruct
    ? model.samplers_instruct || model.samplers_thinking
    : model.samplers_thinking || model.samplers_instruct;
  return chosen ? { ...fallback, ...chosen } : { ...fallback };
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
  max_tokens: 0,
};
