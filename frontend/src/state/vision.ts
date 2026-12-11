// Vision per model (04-inference §2.4, decision 0036), as the composer sees
// it: whether the model can see images, whether this chat sends them, and
// which chip (if any) to show. Mirrors `inference/vision.rs`.
import type { AppConfig, ModelProfile, ProviderInfo, ProviderPreset } from '../api/types';

export interface VisionState {
  /** The model can see images at all. */
  canSee: boolean;
  /** Images are sent (a local projector loads). */
  on: boolean;
  /** `cloud`: always on when it sees images; `always` / `when_needed`: local projector modes. */
  kind: 'cloud' | 'always' | 'when_needed' | 'none';
  /** This chat chose with /vision (null = follow the model). */
  choice: boolean | null;
}

export function visionOf(
  m: ModelProfile | null | undefined,
  providers: ProviderInfo[],
  presets: ProviderPreset[],
  cfg: AppConfig | null | undefined,
  choice: boolean | null
): VisionState {
  if (!m) return { canSee: false, on: false, kind: 'none', choice };
  if (m.provider && m.provider !== 'local') {
    const kind = providers.find((p) => p.id === m.provider)?.kind;
    const canSee = m.vision ?? Boolean(presets.find((p) => p.kind === kind)?.model_vision);
    return { canSee, on: canSee, kind: canSee ? 'cloud' : 'none', choice };
  }
  if (!m.mmproj_path) return { canSee: false, on: false, kind: 'none', choice };
  const mode = (m.vision_load || cfg?.vision_load_default) === 'when_needed' ? 'when_needed' : 'always';
  return { canSee: true, on: choice ?? mode === 'always', kind: mode, choice };
}
