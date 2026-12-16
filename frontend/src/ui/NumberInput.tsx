// Draft-buffered numeric input: never snaps back to 0 or a minimum while the
// user is clearing or typing intermediate text (e.g. deleting "16384" to type
// "1048576", or typing "0." before "0.05"). Commits valid values live so Save
// buttons activate immediately, and normalizes/reverts only on blur or Enter.
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';

interface BaseProps {
  className?: string;
  placeholder?: string;
  step?: number;
  min?: number;
  max?: number;
  /** Enforce integer-only values (rejects decimals). */
  integer?: boolean;
  /** If true, clamp out-of-range values to [min, max] on blur instead of reverting. */
  clampOnBlur?: boolean;
  /** Only emit live onChange when value is inside [min, max] (default true). */
  enforceBoundsLive?: boolean;
  'aria-label'?: string;
  disabled?: boolean;
}

interface RequiredProps extends BaseProps {
  value: number;
  nullable?: false;
  onChange: (value: number) => void;
}

interface NullableProps extends BaseProps {
  value: number | null | undefined;
  nullable: true;
  onChange: (value: number | null) => void;
}

type Props = RequiredProps | NullableProps;

const INT_RE = /^-?\d+$/;
const DEC_RE = /^-?(\d+(\.\d+)?|\.\d+)$/;

function stepDecimals(step: number): number {
  const s = String(step);
  const idx = s.indexOf('.');
  return idx === -1 ? 0 : s.length - idx - 1;
}

function parseStrict(raw: string, integer: boolean): number | null {
  const t = raw.trim();
  if (!t) return null;
  if (!(integer ? INT_RE : DEC_RE).test(t)) return null;
  const n = Number(t);
  return Number.isFinite(n) ? n : null;
}

export function NumberInput(props: Props) {
  const {
    value,
    className,
    placeholder,
    step,
    min,
    max,
    integer = false,
    clampOnBlur = false,
    enforceBoundsLive = true,
    disabled,
  } = props;

  const formatVal = (v: number | null | undefined) => (v === null || v === undefined || Number.isNaN(v) ? '' : String(v));
  const [text, setText] = useState(() => formatVal(value));
  const [focused, setFocused] = useState(false);
  // The value when the box got focus: Esc goes back to it.
  const before = useRef(value);
  const cancelled = useRef(false);

  useEffect(() => {
    if (!focused) {
      setText(formatVal(value));
    }
  }, [value, focused]);

  const inBounds = (n: number) =>
    (min === undefined || n >= min) && (max === undefined || n <= max);

  const clamp = (n: number) => {
    let out = n;
    if (min !== undefined && out < min) out = min;
    if (max !== undefined && out > max) out = max;
    return out;
  };

  const commit = (raw: string) => {
    const t = raw.trim();
    if (!t) {
      if (props.nullable) {
        props.onChange(null);
        setText('');
      } else {
        setText(formatVal(value));
      }
      return;
    }
    const parsed = parseStrict(t, integer);
    if (parsed === null) {
      setText(formatVal(value));
      return;
    }
    const finalVal = clampOnBlur ? clamp(parsed) : parsed;
    if (!clampOnBlur && enforceBoundsLive && !inBounds(finalVal)) {
      setText(formatVal(value));
      return;
    }
    if (props.nullable) {
      props.onChange(finalVal);
    } else {
      props.onChange(finalVal);
    }
    setText(String(finalVal));
  };

  const handleChange = (next: string) => {
    setText(next);
    const t = next.trim();
    if (!t) {
      if (props.nullable) props.onChange(null);
      return;
    }
    const parsed = parseStrict(t, integer);
    if (parsed === null) return;
    if (enforceBoundsLive && !inBounds(parsed)) return;
    if (props.nullable) {
      props.onChange(parsed);
    } else {
      props.onChange(parsed);
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      commit(text);
    } else if (e.key === 'Escape') {
      cancelled.current = true;
      e.stopPropagation();
      setText(formatVal(before.current));
      if (props.nullable) props.onChange(before.current ?? null);
      else if (typeof before.current === 'number') props.onChange(before.current);
      e.currentTarget.blur();
    } else if ((e.key === 'ArrowUp' || e.key === 'ArrowDown') && step) {
      e.preventDefault();
      const base = parseStrict(text, integer) ?? (typeof value === 'number' ? value : 0);
      const delta = e.key === 'ArrowUp' ? step : -step;
      const decimals = integer ? 0 : stepDecimals(step);
      const next = clamp(Number((base + delta).toFixed(decimals)));
      setText(String(next));
      if (props.nullable) {
        props.onChange(next);
      } else {
        props.onChange(next);
      }
    }
  };

  return (
    <input
      type="text"
      inputMode={integer ? 'numeric' : 'decimal'}
      aria-label={props['aria-label']}
      placeholder={placeholder}
      disabled={disabled}
      className={className}
      value={text}
      onFocus={() => {
        before.current = value;
        cancelled.current = false;
        setFocused(true);
      }}
      onChange={(e) => handleChange(e.target.value)}
      onBlur={() => {
        setFocused(false);
        if (!cancelled.current) commit(text);
      }}
      onKeyDown={handleKeyDown}
    />
  );
}
