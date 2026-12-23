// Numbers of config.json as rows (05-agent §14): the shipped values and the
// ranges come from GET /config/agent, so none is written on the page.
import { useState } from 'react';
import { RotateCcw } from 'lucide-react';
import { api, type ConfigPatch } from '../../api/client';
import type { AgentConfigInfo, AgentRange, AppConfig } from '../../api/types';
import { inputCls } from './parts';

export interface NumberRow {
  field: string; // "limits.x" or "guards.x"
  label: string;
  hint?: string;
}

export function read(cfg: AppConfig, field: string): number | null | undefined {
  const [group, key] = field.split('.');
  const obj = (group === 'limits' ? cfg.limits : cfg.guards) as Record<string, unknown> | undefined;
  const v = obj?.[key];
  return typeof v === 'number' ? v : v === null ? null : undefined;
}

function shipped(info: AgentConfigInfo, field: string): number | null {
  const [group, key] = field.split('.');
  const v = (group === 'limits' ? info.defaults.limits : info.defaults.guards) as unknown as Record<string, unknown>;
  return typeof v[key] === 'number' ? (v[key] as number) : null;
}

function rangeText(r: AgentRange): string {
  return `${r.min}–${r.max}${r.zero ? `, or 0 (${r.zero})` : ''}${r.nullable ? ', or empty' : ''}`;
}

/** Parse a typed value against its range: a number, null (empty), or an error. */
function check(text: string, r: AgentRange): { value: number | null } | { error: string } {
  const t = text.trim();
  if (t === '') return r.nullable ? { value: null } : { error: `Required: ${rangeText(r)}` };
  if (!/^\d+$/.test(t)) return { error: `A whole number: ${rangeText(r)}` };
  const n = Number(t);
  if ((n >= r.min && n <= r.max) || (n === 0 && r.zero)) return { value: n };
  return { error: `Out of range: ${rangeText(r)}` };
}

export function patchFor(field: string, value: unknown): ConfigPatch {
  const [group, key] = field.split('.');
  return { [group]: { [key]: value } } as ConfigPatch;
}

export function NumberRows({ rows, info, config, onConfigSaved }: { rows: NumberRow[]; info: AgentConfigInfo; config: AppConfig; onConfigSaved: (c: AppConfig) => void }) {
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const ranges = new Map(info.ranges.map((r) => [r.field, r]));

  const save = async (field: string, value: unknown) => {
    try {
      onConfigSaved(await api.saveConfig(patchFor(field, value)));
      setErrors((e) => ({ ...e, [field]: '' }));
      setDraft((d) => {
        const { [field]: _, ...rest } = d;
        return rest;
      });
    } catch (e) {
      setErrors((x) => ({ ...x, [field]: e instanceof Error ? e.message : String(e) }));
    }
  };

  const commit = (field: string) => {
    const r = ranges.get(field);
    const text = draft[field];
    if (!r || text === undefined) return;
    const res = check(text, r);
    if ('error' in res) {
      setErrors((e) => ({ ...e, [field]: res.error }));
      return;
    }
    if (res.value === read(config, field)) {
      setDraft(({ [field]: _, ...rest }) => rest);
      setErrors((e) => ({ ...e, [field]: '' }));
      return;
    }
    void save(field, res.value);
  };

  return (
    <>
      {rows.map((row) => {
        const r = ranges.get(row.field);
        if (!r) return null;
        const current = read(config, row.field);
        const def = shipped(info, row.field);
        const text = draft[row.field] ?? (current === null || current === undefined ? '' : String(current));
        const err = errors[row.field];
        const isDefault = (current ?? null) === def;
        const zeroOn = current === 0 && r.zero;
        return (
          <div key={row.field} className="grid grid-cols-[1fr_auto] items-start gap-3 rounded-md px-2 py-1.5 hover:bg-obsidian-elevated/40">
            <div className="min-w-0">
              <span className="block text-xs text-obsidian-text">{row.label}</span>
              {err ? (
                <span role="alert" className="block text-[11px] text-orchid-crimson">{err}</span>
              ) : (
                <span className="block text-[11px] text-obsidian-muted">
                  {zeroOn ? `${r.zero![0].toUpperCase()}${r.zero!.slice(1)}. ` : ''}
                  {row.hint ? `${row.hint} ` : ''}
                  {rangeText(r)}; default {def ?? 'the model’s'}.
                </span>
              )}
            </div>
            <div className="flex items-center gap-1">
              <input
                aria-label={row.label}
                inputMode="numeric"
                className={`${inputCls} w-24 text-right ${err ? 'border-orchid-crimson/70' : ''}`}
                value={text}
                placeholder={def === null ? 'model' : String(def)}
                onChange={(e) => setDraft((d) => ({ ...d, [row.field]: e.target.value }))}
                onBlur={() => commit(row.field)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') commit(row.field);
                  if (e.key === 'Escape') {
                    setDraft(({ [row.field]: _, ...rest }) => rest);
                    setErrors((x) => ({ ...x, [row.field]: '' }));
                  }
                }}
              />
              <button
                type="button"
                title="Reset to default"
                aria-label={`Reset ${row.label} to default`}
                disabled={isDefault && !draft[row.field]}
                onClick={() => save(row.field, def)}
                className="p-1.5 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated disabled:opacity-30 disabled:pointer-events-none"
              >
                <RotateCcw className="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
        );
      })}
    </>
  );
}
