// Settings → Skills (07-ui §6, 05-agent §15): every skill with where it comes
// from and an on/off switch, warnings, the ones left out and why; new and
// edit for the user's own (Profile/skills/); other folders, off by default.
import { useEffect, useRef, useState } from 'react';
import { FolderOpen, Plus, RotateCcw, Trash2 } from 'lucide-react';
import { api, type ConfigPatch } from '../../api/client';
import type { AppConfig, SkillInfo } from '../../api/types';
import { confirmDialog } from '../../ui/dialog';
import { btnCls, inputCls, primaryBtnCls, SectionTitle, Toggle } from './parts';

const SOURCE: Record<SkillInfo['source'], string> = { profile: 'Yours', folder: 'Other folder', linked: 'Linked folder' };

export function SkillsSection({ config, onConfigSaved, onToast }: { config: AppConfig; onConfigSaved: (c: AppConfig) => void; onToast: (m: string) => void }) {
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [skipped, setSkipped] = useState<{ folder: string; reason: string }[]>([]);
  const [editing, setEditing] = useState<{ name: string; content: string; saved: string; editable: boolean; shipped: boolean; edited: boolean } | null>(null);
  const [newName, setNewName] = useState('');
  const [newFolder, setNewFolder] = useState('');
  const [error, setError] = useState<string | null>(null);

  const reload = () =>
    api
      .listSkills()
      .then((r) => {
        setSkills(r.skills);
        setSkipped(r.skipped);
      })
      .catch((e) => onToast(String(e)));
  // By content: every save returns a new copy of the same list.
  const from = JSON.stringify(config.skills_from);
  useEffect(() => {
    void reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [from, config.skills_in_linked_folder]);

  // A failed save says so and shows what is really saved.
  const pending = useRef(0);
  const settle = async (saving: Promise<AppConfig>) => {
    pending.current++;
    try {
      onConfigSaved(await saving);
      return true;
    } catch (e) {
      onToast(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      // Only after the last of several quick changes: a list read between
      // two of them would flip the second switch back for a moment.
      if (--pending.current === 0) void reload();
    }
  };
  const save = (patch: ConfigPatch) => settle(api.saveConfig(patch));
  // Lists are saved whole, so each change applies to the saved list.
  const setOn = (name: string, on: boolean) => {
    setSkills((prev) => prev.map((s) => (s.name === name ? { ...s, on } : s)));
    void settle(
      api.updateConfigList('skills_off', (saved) => {
        const off = new Set(saved);
        if (on) off.delete(name);
        else off.add(name);
        return [...off];
      })
    );
  };
  const open = async (name: string) => {
    const r = await api.getSkill(name);
    setEditing({ name, content: r.content, saved: r.content, editable: r.editable, shipped: r.skill.shipped, edited: r.skill.edited });
    setError(null);
  };
  const create = async () => {
    const name = newName.trim();
    try {
      await api.saveSkill(name);
      setNewName('');
      await reload();
      await open(name);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const remove = async (name: string) => {
    if (!(await confirmDialog({ title: `Remove ${name}?`, body: 'Its folder goes to the Recycle Bin.', confirmLabel: 'Remove', danger: true }))) return;
    try {
      await api.deleteSkill(name);
      setEditing(null);
      void reload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  // The edited copy goes to the Recycle Bin; the shipped one takes its place.
  const restore = async (name: string) => {
    const body = 'Your edited version goes to the Recycle Bin, and the one that comes with Orchid takes its place.';
    if (!(await confirmDialog({ title: `Restore ${name}?`, body, confirmLabel: 'Restore', danger: true }))) return;
    try {
      await api.deleteSkill(name);
      await open(name);
      void reload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const folders = config.skills_from || [];

  return (
    <div className="space-y-5">
      <SectionTitle
        title="Skills"
        hint="Instructions the model loads when a task calls for one. Only a one-line description of each sits in the prompt. A skill grants no permissions: commands it mentions still ask as usual."
      />

      {editing ? (
        <div className="space-y-2">
          <div className="flex items-center justify-between">
            <span className="font-mono text-xs text-obsidian-text">
              {editing.name}/SKILL.md {editing.editable ? '' : '· read-only'}
            </span>
            <button type="button" className={btnCls} onClick={() => setEditing(null)}>
              Back
            </button>
          </div>
          <textarea
            aria-label="SKILL.md"
            readOnly={!editing.editable}
            value={editing.content}
            onChange={(e) => setEditing({ ...editing, content: e.target.value })}
            className="w-full h-80 p-2.5 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
          />
          {error && (
            <div role="alert" className="text-xs text-orchid-crimson">
              {error}
            </div>
          )}
          {editing.editable && (
            <div className="flex items-center gap-2">
              <button
                type="button"
                className={primaryBtnCls}
                disabled={editing.content === editing.saved}
                onClick={async () => {
                  try {
                    const { skill } = await api.saveSkill(editing.name, editing.content);
                    setEditing({ ...editing, saved: editing.content, edited: skill.edited });
                    setError(null);
                    onToast(`Saved ${editing.name}`);
                    void reload();
                  } catch (e) {
                    setError(e instanceof Error ? e.message : String(e));
                  }
                }}
              >
                Save
              </button>
              <button type="button" className={btnCls} onClick={() => void api.openSkillFolder(editing.name)}>
                <FolderOpen className="w-3.5 h-3.5" /> Open folder
              </button>
              {editing.shipped ? (
                editing.edited && (
                  <button type="button" className={`${btnCls} ml-auto`} onClick={() => void restore(editing.name)}>
                    <RotateCcw className="w-3.5 h-3.5" /> Restore shipped version
                  </button>
                )
              ) : (
                <button type="button" className={`${btnCls} ml-auto`} onClick={() => void remove(editing.name)}>
                  <Trash2 className="w-3.5 h-3.5" /> Remove
                </button>
              )}
            </div>
          )}
        </div>
      ) : (
        <>
          <div className="space-y-1.5">
            {skills.length === 0 && <div className="text-xs text-obsidian-muted">No skills yet. Make one below, or use the ones from another folder.</div>}
            {skills.map((s) => (
              <div key={s.name} className="rounded-lg border border-obsidian-border px-3 py-2 space-y-1">
                <div className="flex items-center gap-2">
                  <input type="checkbox" aria-label={`Use ${s.name}`} checked={s.on} onChange={(e) => setOn(s.name, e.target.checked)} className="accent-orchid-blue" />
                  <button type="button" onClick={() => void open(s.name)} className="font-mono text-xs text-obsidian-text hover:text-orchid-blue">
                    {s.name}
                  </button>
                  <span className="px-1 rounded border border-obsidian-border font-mono text-[9.5px] text-obsidian-muted">
                    {s.shipped ? (s.edited ? 'Comes with Orchid, edited' : 'Comes with Orchid') : SOURCE[s.source]}
                  </span>
                </div>
                <div className="text-[11.5px] text-obsidian-muted line-clamp-2" title={s.description}>
                  {s.description}
                </div>
                {s.extra.compatibility && <div className="text-[11px] text-obsidian-muted">{s.extra.compatibility}</div>}
                {s.warnings.map((w) => (
                  <div key={w} className="text-[11px] text-orchid-amber">
                    {w}
                  </div>
                ))}
              </div>
            ))}
            {skipped.map((s) => (
              <div key={s.folder} className="text-[11px] text-orchid-crimson">
                Not used: {s.folder} · {s.reason}
              </div>
            ))}
          </div>

          <div className="flex items-end gap-2">
            <input
              aria-label="New skill name"
              placeholder="new-skill-name"
              value={newName}
              onChange={(e) => setNewName(e.target.value.toLowerCase())}
              className={`${inputCls} max-w-56`}
            />
            <button type="button" className={primaryBtnCls} disabled={!newName.trim()} onClick={() => void create()}>
              <Plus className="w-3.5 h-3.5" /> New skill
            </button>
            <button type="button" className={btnCls} onClick={() => void api.openSkillFolder('_')}>
              <FolderOpen className="w-3.5 h-3.5" /> Open folder
            </button>
          </div>
          {error && (
            <div role="alert" className="text-xs text-orchid-crimson">
              {error}
            </div>
          )}

          <div className="space-y-2">
            <div className="font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">Also use skills from (read-only)</div>
            {folders.map((f) => (
              <div key={f.path} className="flex items-center gap-2">
                <Toggle checked={f.on} onChange={(on) => void settle(api.updateConfigList('skills_from', (saved) => saved.map((x) => (x.path === f.path ? { ...x, on } : x))))} label={f.path} />
              </div>
            ))}
            <div className="flex items-center gap-2">
              <input aria-label="Another skills folder" placeholder="C:\\path\\to\\skills" value={newFolder} onChange={(e) => setNewFolder(e.target.value)} className={`${inputCls} max-w-80`} />
              <button
                type="button"
                className={btnCls}
                disabled={!newFolder.trim() || folders.some((f) => f.path === newFolder.trim())}
                onClick={() => {
                  const path = newFolder.trim();
                  void settle(api.updateConfigList('skills_from', (saved) => (saved.some((x) => x.path === path) ? saved : [...saved, { path, on: true }]))).then((ok) => ok && setNewFolder(''));
                }}
              >
                Add folder
              </button>
            </div>
            <Toggle
              checked={Boolean(config.skills_in_linked_folder)}
              onChange={(v) => void save({ skills_in_linked_folder: v })}
              label="Skills in the linked folder"
              hint="A project's .agents/skills and .claude/skills. Its authors wrote them, so turn this on only for projects you trust."
            />
          </div>
        </>
      )}
    </div>
  );
}
