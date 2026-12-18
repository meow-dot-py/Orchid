// Question card (07-ui §4, 05-agent §16): the model asks 1–4 questions and the
// turn waits. Options are radio buttons or checkboxes (keys 1–6 pick for the
// focused question), each question has Other with a text box, and the card has
// Send and Skip. Once answered it shrinks to the answers.
import { useState } from 'react';
import { CircleHelp } from 'lucide-react';
import type { AskQuestion, ToolStep } from '../../api/types';

export type QuestionAnswer = { answers: { selected: string[]; other?: string }[] } | { skipped: true };

function questionsOf(step: ToolStep): AskQuestion[] {
  if (step.questions?.length) return step.questions;
  const raw = (step.args.questions as AskQuestion[] | undefined) || [];
  return raw.map((q) => ({
    ...q,
    header: (q.header || q.question || '').slice(0, 12),
    options: (q.options || []).map((o) => (typeof o === 'string' ? { label: o } : o)),
  }));
}

export function QuestionCard({ step, onAnswer }: { step: ToolStep; onAnswer: (questionId: string, answer: QuestionAnswer) => void }) {
  const questions = questionsOf(step);
  const waiting = step.status === 'awaiting' && Boolean(step.question_id);
  const [picked, setPicked] = useState<string[][]>(() => questions.map(() => []));
  const [other, setOther] = useState<string[]>(() => questions.map(() => ''));
  const [focus, setFocus] = useState(0);

  const toggle = (qi: number, label: string) =>
    setPicked((prev) =>
      prev.map((sel, i) => {
        if (i !== qi) return sel;
        if (questions[qi].multi_select) return sel.includes(label) ? sel.filter((l) => l !== label) : [...sel, label];
        return sel[0] === label ? [] : [label];
      })
    );
  const complete = questions.every((_, i) => picked[i].length > 0 || other[i].trim().length > 0);
  const send = () =>
    complete &&
    onAnswer(step.question_id!, {
      answers: questions.map((_, i) => ({ selected: picked[i], ...(other[i].trim() ? { other: other[i].trim() } : {}) })),
    });

  if (!waiting) {
    const answered = step.status === 'done' && step.output && !step.output.startsWith('The user skipped');
    return (
      <div className="rounded-lg border border-obsidian-border bg-obsidian-surface px-3 py-2 text-xs space-y-1">
        <div className="flex items-center gap-1.5 font-mono text-[11px] text-obsidian-muted">
          <CircleHelp className="w-3.5 h-3.5 text-orchid-blue" /> Questions ·{' '}
          {step.status === 'done' ? (answered ? 'answered' : 'skipped') : step.status === 'error' ? 'not shown' : step.status}
        </div>
        {answered ? (
          <div className="whitespace-pre-wrap text-obsidian-text">{step.output.replace(/^The user answered:\n/, '')}</div>
        ) : (
          step.status === 'error' && <div className="font-mono text-[11px] text-orchid-crimson">{step.output}</div>
        )}
      </div>
    );
  }

  return (
    <div
      className="rounded-lg border border-orchid-blue/50 bg-obsidian-surface overflow-hidden"
      role="group"
      aria-label="Questions from the model"
      onKeyDown={(e) => {
        const target = e.target as HTMLElement;
        if (target.tagName === 'INPUT' && (target as HTMLInputElement).type === 'text') return;
        const n = Number(e.key);
        const opts = questions[focus]?.options || [];
        if (n >= 1 && n <= opts.length) {
          e.preventDefault();
          toggle(focus, opts[n - 1].label);
        }
      }}
    >
      <div className="px-3.5 py-2 border-b border-obsidian-border flex items-center gap-1.5 font-mono text-[11px] text-orchid-blue">
        <CircleHelp className="w-3.5 h-3.5" /> The model is asking
      </div>
      <div className="px-3.5 py-3 space-y-4">
        {questions.map((q, qi) => (
          <fieldset key={qi} className="space-y-1.5" onFocus={() => setFocus(qi)}>
            <legend className="text-[12.5px] text-obsidian-text">
              <span className="mr-1.5 px-1.5 py-0.5 rounded bg-obsidian-elevated font-mono text-[10px] text-obsidian-muted">{q.header}</span>
              {q.question}
            </legend>
            {q.options.map((o, oi) => (
              <label key={o.label} className="flex items-start gap-2 cursor-pointer text-xs">
                <input
                  type={q.multi_select ? 'checkbox' : 'radio'}
                  name={`q-${step.call_id}-${qi}`}
                  checked={picked[qi].includes(o.label)}
                  onChange={() => toggle(qi, o.label)}
                  onClick={(e) => {
                    // A second click on a picked radio clears it.
                    if (!q.multi_select && picked[qi].includes(o.label)) {
                      e.preventDefault();
                      toggle(qi, o.label);
                    }
                  }}
                  className="mt-0.5 accent-orchid-blue"
                />
                <span>
                  <span className="font-mono text-[10px] text-obsidian-muted mr-1">{oi + 1}</span>
                  <span className="text-obsidian-text">{o.label}</span>
                  {o.description && <span className="block text-obsidian-muted">{o.description}</span>}
                </span>
              </label>
            ))}
            <input
              type="text"
              aria-label={`Other answer for ${q.header}`}
              placeholder="Other: write your own answer"
              value={other[qi]}
              onChange={(e) => setOther((prev) => prev.map((v, i) => (i === qi ? e.target.value : v)))}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  send();
                }
              }}
              className="w-full h-7 px-2 rounded bg-obsidian-bg border border-obsidian-border text-xs text-obsidian-text focus:outline-none focus:border-orchid-blue/60"
            />
          </fieldset>
        ))}
      </div>
      <div className="px-3.5 py-2 border-t border-obsidian-border flex items-center justify-end gap-2">
        <button
          type="button"
          onClick={() => onAnswer(step.question_id!, { skipped: true })}
          className="px-3 py-1 rounded-md bg-obsidian-elevated hover:bg-obsidian-border text-xs text-obsidian-muted hover:text-obsidian-text transition"
        >
          Skip
        </button>
        <button
          type="button"
          disabled={!complete}
          onClick={send}
          className="px-3 py-1 rounded-md bg-orchid-blue hover:bg-blue-500 disabled:opacity-40 text-xs font-medium text-white transition"
        >
          Send
        </button>
      </div>
    </div>
  );
}
