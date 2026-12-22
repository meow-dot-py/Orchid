import { useCallback, useState } from 'react';
import { api } from '../api/client';
import type {
  AppConfig,
  BootstrapPayload,
  EffortLevel,
  FamilyEffort,
  ModelProfile,
  PermissionLevel,
  PresetData,
  SamplersConfig,
  SessionDetail,
} from '../api/types';
import { effortLevelsForModel, resolveEffortForModel, resolveModelSamplers, UNSET_SAMPLERS } from './drafts';

type Patch = (patch: Partial<SessionDetail>) => Promise<void>;

interface Deps {
  config: AppConfig | null;
  models: ModelProfile[];
  familyEfforts: FamilyEffort[];
  presets: PresetData[];
  fallbackSamplers: SamplersConfig;
  activeSession: SessionDetail | null;
  patchActive: Patch;
  showToast: (msg: string) => void;
}

/**
 * Composer settings ("drafts"): edited freely in the empty state and synced
 * with the active session once one exists. Every value starts unset and is
 * filled from `/api/bootstrap` (config session/permission defaults, model
 * defaults), never from constants in the UI.
 */
export function useDraftSettings({
  config,
  models,
  familyEfforts,
  presets,
  fallbackSamplers,
  activeSession,
  patchActive,
  showToast,
}: Deps) {
  const [modelId, setModelId] = useState('');
  const [ctx, setCtx] = useState(0);
  const [effort, setEffort] = useState<EffortLevel>('med');
  const [preset, setPreset] = useState('');
  const [samplers, setSamplers] = useState<SamplersConfig>(UNSET_SAMPLERS);
  const [customSamplers, setCustomSamplers] = useState(false);
  const [planMode, setPlanMode] = useState(false);
  /** This chat's /vision choice; null follows the model (04 §2.4). */
  const [visionMode, setVisionMode] = useState<boolean | null>(null);
  const [permissions, setPermissions] = useState<Record<string, PermissionLevel>>({});

  const initFromBootstrap = useCallback((data: BootstrapPayload) => {
    const defId = data.config.default_model_id || data.models[0]?.id || '';
    const defModel = data.models.find((m) => m.id === defId);
    const levels = effortLevelsForModel(defModel, data.family_efforts || []);
    const eff = resolveEffortForModel('med', levels, data.config.effort_fallback || 'nearest');
    setModelId(defId);
    setEffort(eff);
    setPreset(data.config.session_defaults.preset);
    setPermissions({ ...data.config.permission_defaults });
    setCtx(defModel ? defModel.default_ctx : data.config.session_defaults.ctx);
    setSamplers(resolveModelSamplers(defModel, eff, data.fallback_samplers));
  }, []);

  const syncFromSession = useCallback(
    (s: SessionDetail) => {
      const d = config?.session_defaults;
      const m = models.find((x) => x.id === s.model_id);
      const levels = effortLevelsForModel(m, familyEfforts);
      const eff = resolveEffortForModel(s.effort || 'med', levels, config?.effort_fallback || 'nearest');
      setModelId(s.model_id || '');
      setCtx(s.ctx || d?.ctx || 0);
      setEffort(eff);
      setPreset(s.preset || d?.preset || '');
      setSamplers(
        s.custom_samplers
          ? s.samplers
          : resolveModelSamplers(m, eff, fallbackSamplers)
      );
      setCustomSamplers(s.custom_samplers);
      setPlanMode(s.plan_mode);
      setVisionMode(s.vision);
      setPermissions(s.permissions);
    },
    [config, models, familyEfforts, fallbackSamplers]
  );

  /** Create a session carrying every composer setting in one call. No title:
   *  the backend uses a provisional one and auto-titles after the first reply. */
  const createSessionFromDraft = (incognito: boolean) =>
    api.createSession({
      incognito,
      preset,
      model_id: modelId,
      ctx,
      settings: {
        effort: effort.trim().toLowerCase(),
        vision: visionMode,
        plan_mode: planMode,
        samplers,
        custom_samplers: customSamplers,
        permissions,
      },
    });

  const setPermission = async (key: string, level: PermissionLevel) => {
    const next = { ...permissions, [key]: level };
    setPermissions(next);
    if (activeSession) await patchActive({ permissions: next });
  };

  const selectModel = async (id: string) => {
    setModelId(id);
    const m = models.find((x) => x.id === id);
    const levels = effortLevelsForModel(m, familyEfforts);
    const nextEffort = resolveEffortForModel(effort, levels, config?.effort_fallback || 'nearest');
    setEffort(nextEffort);
    const nextSamplers = resolveModelSamplers(m, nextEffort, fallbackSamplers);
    setSamplers(nextSamplers);
    setCustomSamplers(false);
    if (m) setCtx(m.default_ctx);
    if (activeSession) {
      await patchActive({
        model_id: id,
        effort: nextEffort,
        samplers: nextSamplers,
        custom_samplers: false,
        ...(m ? { ctx: m.default_ctx } : {}),
      });
    }
  };

  const changeCtx = async (next: number) => {
    setCtx(next);
    if (activeSession) await patchActive({ ctx: next });
  };

  const changeEffort = async (eff: EffortLevel) => {
    const norm = eff.trim().toLowerCase();
    setEffort(norm);
    const m = models.find((x) => x.id === modelId);
    if (!customSamplers) {
      const nextSamplers = resolveModelSamplers(m, norm, fallbackSamplers);
      setSamplers(nextSamplers);
      if (activeSession) {
        await patchActive({ effort: norm, samplers: nextSamplers });
      }
    } else if (activeSession) {
      await patchActive({ effort: norm });
    }
  };

  const selectPreset = async (name: string) => {
    const p = presets.find((x) => x.name === name);
    if (!p) return;
    // Its level for all MCP servers is this preset's or none, and counts only
    // where the chat has none for the server itself (05 §19).
    const nextPerms: Record<string, PermissionLevel> = { ...permissions, ...p.permissions };
    const mcp = p.permissions?.mcp ?? config?.permission_defaults.mcp;
    const drop = Object.keys(nextPerms).filter((k) => (k === 'mcp' ? !mcp : k.startsWith('mcp:') && p.permissions?.mcp));
    drop.forEach((k) => delete nextPerms[k]);
    if (mcp) nextPerms.mcp = mcp;
    setPreset(name);
    setPermissions(nextPerms);
    // `null` takes it out of the saved chat.
    const gone = Object.fromEntries(drop.map((k) => [k, null])) as unknown as Record<string, PermissionLevel>;
    if (activeSession) await patchActive({ preset: name, permissions: { ...nextPerms, ...gone } });
    showToast(`Loaded preset: ${name}.md (system + permissions)`);
  };

  const changeSamplers = async (s: SamplersConfig) => {
    setSamplers(s);
    setCustomSamplers(true);
    if (activeSession) await patchActive({ samplers: s, custom_samplers: true });
  };

  const resetSamplers = async () => {
    const m = models.find((x) => x.id === modelId);
    const nextSamplers = resolveModelSamplers(m, effort, fallbackSamplers);
    setSamplers(nextSamplers);
    setCustomSamplers(false);
    if (activeSession) await patchActive({ samplers: nextSamplers, custom_samplers: false });
    showToast('Reset samplers to model defaults');
  };

  return {
    modelId,
    ctx,
    effort,
    preset,
    samplers,
    customSamplers,
    planMode,
    visionMode,
    permissions,
    setModelId,
    setCtx,
    setPlanMode,
    setVisionMode,
    initFromBootstrap,
    syncFromSession,
    createSessionFromDraft,
    setPermission,
    selectModel,
    changeCtx,
    changeEffort,
    selectPreset,
    changeSamplers,
    resetSamplers,
  };
}
