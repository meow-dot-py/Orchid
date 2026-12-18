// Settings → General (07-ui §6): folders, defaults, startup and look.
import { useEffect, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { api, changedSettings } from '../../api/client';
import { isDesktopWindow } from '../../ui/desktop';
import type { AppConfig, EditionInfo, ModelProfile } from '../../api/types';
import { btnCls, Field, inputCls, primaryBtnCls, SectionTitle, Toggle } from './parts';

/** Opt-in Windows notifications: permission is asked here, while the user
 *  is looking, and a test notification proves it works (07-ui §6). */
function NotificationsToggle({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  // In Orchid's window notifications are native and need no permission; in
  // a normal browser they use the browser's own permission.
  const desktop = isDesktopWindow();
  const web = typeof Notification !== 'undefined';
  const [perm, setPerm] = useState(web ? Notification.permission : 'denied');
  const usable = desktop || perm === 'granted';
  const turn = async (on: boolean) => {
    if (on && !desktop && web && Notification.permission !== 'granted') {
      const p = await Notification.requestPermission();
      setPerm(p);
      if (p !== 'granted') {
        onToast('This browser did not allow notifications.');
        return;
      }
    }
    onConfigSaved(await api.saveConfig({ notifications: on }));
  };
  const test = async () => {
    const body = 'Notifications work. You will see one when an answer is ready.';
    if (!desktop) {
      new Notification('Orchid', { body, icon: '/orchid.svg' });
      return;
    }
    const r = await api.notify('Orchid', body).catch(() => null);
    if (!r?.shown) onToast('Windows did not show it. Check Do not disturb in Windows settings.');
  };
  return (
    <div className="space-y-1.5">
      <Toggle
        checked={config.notifications && usable}
        onChange={(v) => void turn(v)}
        label="Windows notifications"
        hint={
          desktop
            ? 'When an answer is ready or a tool needs approval while Orchid is in the background. Click one to come back.'
            : !web
              ? 'Not available in this browser.'
              : perm === 'denied'
                ? 'This browser blocks notifications for Orchid: allow them in its site settings.'
                : 'When an answer is ready or a tool needs approval while this tab is in the background.'
        }
      />
      {config.notifications && usable && (
        <button type="button" className={btnCls} onClick={() => void test()}>
          Send a test notification
        </button>
      )}
    </div>
  );
}

export function GeneralSection({
  config,
  models,
  edition,
  onConfigSaved,
  onFlavorReload,
  onToast,
}: {
  config: AppConfig;
  models: ModelProfile[];
  edition?: EditionInfo;
  onConfigSaved: (c: AppConfig) => void;
  onFlavorReload: () => void;
  onToast: (m: string) => void;
}) {
  const [draft, setDraft] = useState(config);
  // A save elsewhere (the notifications switch, another section) updates
  // `config`; the fields edited here and not saved yet stay as typed.
  const shown = useRef(config);
  useEffect(() => {
    const before = shown.current;
    shown.current = config;
    setDraft((d) => ({ ...config, ...changedSettings(before, d) }));
  }, [config]);
  const set = <K extends keyof AppConfig>(k: K, v: AppConfig[K]) => setDraft((d) => ({ ...d, [k]: v }));
  const errors = {
    models: draft.models_dir.trim() ? null : 'Needed to scan for GGUF files',
  };
  const dirty = JSON.stringify(draft) !== JSON.stringify(config);

  const save = async () => {
    if (errors.models) return;
    try {
      onConfigSaved(await api.saveConfig(changedSettings(config, draft)));
      onToast('Saved');
    } catch (e) {
      onToast(String(e));
    }
  };

  return (
    <div className="space-y-6">
      <section>
        <SectionTitle title="Folders" hint="Relative paths resolve against Home. Sessions and models can live elsewhere, e.g. on a second drive." />
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <Field label="Home">
            <input className={inputCls} value={edition?.home || ''} disabled />
          </Field>
          <Field label="Runtime (disposable)">
            <input className={inputCls} value={edition?.runtime || ''} disabled />
          </Field>
          <Field label="Extra llama-server (optional)" hint="Engines are found in engine/<name>/ (Settings → Engine). A path outside it adds one more, named custom.">
            <input className={inputCls} value={draft.llama_server_path} placeholder="e.g. D:\llama\llama-server.exe" onChange={(e) => set('llama_server_path', e.target.value)} />
          </Field>
          <Field label="Models folder" error={errors.models}>
            <input className={inputCls} value={draft.models_dir} onChange={(e) => set('models_dir', e.target.value)} />
          </Field>
          <Field label="Sessions folder" hint="Empty = Home\Sessions">
            <input className={inputCls} value={draft.sessions_dir} onChange={(e) => set('sessions_dir', e.target.value)} />
          </Field>
        </div>
      </section>

      <section>
        <SectionTitle title="New chats" />
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <Field label="Default model">
            <select className={inputCls} value={draft.default_model_id} onChange={(e) => set('default_model_id', e.target.value)}>
              <option value="">(none)</option>
              {models.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
          </Field>
        </div>
        <div className="mt-3 space-y-2.5">
          <Toggle checked={draft.auto_title} onChange={(v) => set('auto_title', v)} label="Name chats automatically" hint="After the first answer, a short title replaces “New chat”." />
          <Toggle checked={draft.about_me_default} onChange={(v) => set('about_me_default', v)} label="Include About me in new chats" />
          <Toggle
            checked={draft.auto_load_on_startup}
            onChange={(v) => set('auto_load_on_startup', v)}
            label="Load the default model at startup"
            hint="Off keeps VRAM free until the first message."
          />
          <Toggle checked={draft.offline} onChange={(v) => set('offline', v)} label="Offline" hint="Cloud models, web tools and remote access off together." />
          <Toggle
            checked={draft.confirm_cloud}
            onChange={(v) => set('confirm_cloud', v)}
            label="Ask before a chat's first cloud message"
            hint="Each new chat confirms once before anything goes to a cloud provider. Turn off if you mostly use your own APIs; Offline still blocks everything."
          />
          <NotificationsToggle config={config} onConfigSaved={onConfigSaved} onToast={onToast} />
        </div>
      </section>

      <section>
        <SectionTitle title="Look" />
        <div className="flex items-center gap-2">
          {(['pulse', 'spin'] as const).map((m) => (
            <button
              key={m}
              type="button"
              onClick={() => set('think_animation', m)}
              className={`${btnCls} ${draft.think_animation === m ? 'border-orchid-blue text-orchid-blue' : ''}`}
            >
              {m === 'pulse' ? 'Breathing pulse' : 'Slow spin'}
            </button>
          ))}
          <button type="button" onClick={onFlavorReload} className={btnCls}>
            <RefreshCw className="w-3 h-3" /> Reload greetings (flavor.json)
          </button>
        </div>
      </section>

      <div className="flex justify-end">
        <button type="button" disabled={!dirty || Boolean(errors.models)} onClick={save} className={primaryBtnCls}>
          Save
        </button>
      </div>
    </div>
  );
}
