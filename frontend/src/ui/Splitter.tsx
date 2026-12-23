// Draggable panel edge (checklist B1): drag to resize, double-click to reset.
// Widths persist per panel in localStorage.
import { useCallback, useState } from 'react';

export function usePanelWidth(key: string, initial: number, min: number, max: number) {
  const [width, setWidthRaw] = useState<number>(() => {
    const saved = Number(localStorage.getItem(`orchid.width.${key}`));
    return Number.isFinite(saved) && saved >= min && saved <= max ? saved : initial;
  });
  const setWidth = useCallback(
    (w: number) => {
      const clamped = Math.round(Math.min(max, Math.max(min, w)));
      setWidthRaw(clamped);
      localStorage.setItem(`orchid.width.${key}`, String(clamped));
    },
    [key, min, max]
  );
  const reset = useCallback(() => {
    setWidthRaw(initial);
    localStorage.removeItem(`orchid.width.${key}`);
  }, [key, initial]);
  return { width, setWidth, reset };
}

/** A vertical handle on one edge of a panel. `side` is the edge it sits on. */
export function Splitter({
  side,
  width,
  onResize,
  onReset,
  label,
}: {
  side: 'left' | 'right';
  width: number;
  onResize: (w: number) => void;
  onReset: () => void;
  label: string;
}) {
  const onMouseDown = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = width;
    // The mouse counts in the window's pixels, the width in the page's.
    const zoom = Number(document.documentElement.style.getPropertyValue('zoom')) || 1;
    const move = (ev: MouseEvent) => {
      const dx = (ev.clientX - startX) / zoom;
      onResize(side === 'right' ? startW + dx : startW - dx);
    };
    const up = () => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      title={`${label} (drag; double-click resets)`}
      onMouseDown={onMouseDown}
      onDoubleClick={onReset}
      className={`hidden lg:block absolute top-0 bottom-0 ${side === 'right' ? '-right-1' : '-left-1'} w-2 z-20 cursor-col-resize group`}
    >
      <div className="mx-auto h-full w-px bg-transparent group-hover:bg-orchid-blue/60 transition-colors" />
    </div>
  );
}
