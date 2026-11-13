import { useCallback, useState, type PointerEvent } from 'react';

/** A width the person can drag, kept between runs. */
export function usePanelWidth(key: string, initial: number, min: number, max: number) {
  const [width, setWidth] = useState(() => {
    try {
      const saved = Number(localStorage.getItem(key));
      return saved >= min && saved <= max ? saved : initial;
    } catch {
      return initial;
    }
  });
  const set = useCallback(
    (next: number) => {
      const clamped = Math.round(Math.min(max, Math.max(min, next)));
      setWidth(clamped);
      try {
        localStorage.setItem(key, String(clamped));
      } catch {
        /* the width just isn't remembered */
      }
    },
    [key, min, max],
  );
  return [width, set, initial] as const;
}

/**
 * A thin bar on a panel's edge: drag to resize, double-click to go back to the default.
 * `edge` is which side of the panel it sits on, so dragging away from the panel makes it wider.
 */
export function ResizeHandle({
  width,
  onResize,
  initial,
  edge,
  label,
}: {
  width: number;
  onResize: (width: number) => void;
  initial: number;
  edge: 'left' | 'right';
  label: string;
}) {
  const [dragging, setDragging] = useState(false);
  function start(event: PointerEvent<HTMLDivElement>) {
    event.preventDefault();
    const from = event.clientX;
    const base = width;
    const target = event.currentTarget;
    target.setPointerCapture(event.pointerId);
    setDragging(true);
    document.body.classList.add('select-none', 'cursor-col-resize');
    const move = (e: globalThis.PointerEvent) => onResize(base + (edge === 'right' ? e.clientX - from : from - e.clientX));
    const end = () => {
      setDragging(false);
      document.body.classList.remove('select-none', 'cursor-col-resize');
      target.removeEventListener('pointermove', move);
      target.removeEventListener('pointerup', end);
      target.removeEventListener('pointercancel', end);
    };
    target.addEventListener('pointermove', move);
    target.addEventListener('pointerup', end);
    target.addEventListener('pointercancel', end);
  }
  return (
    <div className="relative z-20 w-0 shrink-0">
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label={label}
        aria-valuenow={width}
        tabIndex={0}
        onPointerDown={start}
        onDoubleClick={() => onResize(initial)}
        onKeyDown={e => {
          if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
            e.preventDefault();
            const grow = (e.key === 'ArrowRight') === (edge === 'right');
            onResize(width + (grow ? 16 : -16));
          }
        }}
        className={`absolute inset-y-0 -left-1 w-2 cursor-col-resize outline-none after:absolute after:inset-y-0 after:left-[3px] after:w-0.5 after:transition-colors hover:after:bg-primary/40 focus-visible:after:bg-primary/60 ${dragging ? 'after:bg-primary/60' : ''}`}
      />
    </div>
  );
}
