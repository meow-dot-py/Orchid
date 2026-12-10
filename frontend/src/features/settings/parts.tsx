// Small building blocks shared by the Settings sections.
import type { ReactNode } from 'react';

export const inputCls =
  'w-full h-8 px-2.5 rounded bg-obsidian-bg border border-obsidian-border font-mono text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60 disabled:opacity-50';
export const btnCls =
  'inline-flex items-center gap-1.5 px-3 h-8 rounded-lg border border-obsidian-border bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-text transition disabled:opacity-40';
export const primaryBtnCls =
  'inline-flex items-center gap-1.5 px-3.5 h-8 rounded-lg bg-orchid-blue hover:bg-blue-500 text-xs font-medium text-white transition disabled:opacity-40';

export function SectionTitle({ title, hint }: { title: string; hint?: string }) {
  return (
    <div className="mb-3">
      <h3 className="text-sm font-semibold text-obsidian-text">{title}</h3>
      {hint && <p className="mt-0.5 text-[11.5px] text-obsidian-muted leading-relaxed">{hint}</p>}
    </div>
  );
}

/** A labelled field with an inline error under it (checklist G6). */
export function Field({ label, hint, error, children }: { label: string; hint?: string; error?: string | null; children: ReactNode }) {
  return (
    <label className="block space-y-1">
      <span className="block font-mono text-[10px] uppercase tracking-wider text-obsidian-muted">{label}</span>
      {children}
      {error ? (
        <span className="block text-[11px] text-orchid-crimson">{error}</span>
      ) : (
        hint && <span className="block text-[11px] text-obsidian-muted">{hint}</span>
      )}
    </label>
  );
}

export function Toggle({ checked, onChange, label, hint }: { checked: boolean; onChange: (v: boolean) => void; label: string; hint?: string }) {
  return (
    <label className="flex items-start gap-2.5 cursor-pointer">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} className="mt-0.5 accent-orchid-blue" />
      <span>
        <span className="block text-xs text-obsidian-text">{label}</span>
        {hint && <span className="block text-[11px] text-obsidian-muted">{hint}</span>}
      </span>
    </label>
  );
}
