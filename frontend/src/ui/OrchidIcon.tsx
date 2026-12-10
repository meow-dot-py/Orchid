/** Orchid mark — "Star-Wash Bloom" (spec 07-ui §1, decision 0011).
 *  `full` adds the translucent calyx; `sm` drops it for sizes <= 20px. */
const CALYX = 'M32 5 C37.5 10.5 38 17.5 34.5 23 L29.5 23 C26 17.5 26.5 10.5 32 5 Z';
const PETAL = 'M32 6 C39 10.8 41.8 16.8 37.8 23.2 C36.2 25.6 33.8 25.8 32 24.2 C30.2 25.8 27.8 25.6 26.2 23.2 C22.2 16.8 25 10.8 32 6 Z';
const CALYX_ANGLES = [36, 108, 180, 252, 324];
const PETAL_ANGLES = [0, 72, 144, 216, 288];

interface OrchidIconProps {
  className?: string;
  animate?: 'none' | 'pulse' | 'spin';
  variant?: 'full' | 'sm';
}

export function OrchidIcon({
  className = 'w-4 h-4',
  animate = 'none',
  variant = 'full',
}: OrchidIconProps) {
  const animClass =
    animate === 'pulse'
      ? 'animate-orchid-pulse'
      : animate === 'spin'
        ? 'animate-orchid-spin'
        : '';

  return (
    <svg
      className={`${className} ${animClass}`}
      viewBox="0 0 64 64"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-label="Orchid"
    >
      {variant === 'full' && (
        <g fill="currentColor" fillOpacity={0.32}>
          {CALYX_ANGLES.map((a) => (
            <path key={a} d={CALYX} transform={`rotate(${a} 32 32)`} />
          ))}
        </g>
      )}
      <g fill="currentColor">
        {PETAL_ANGLES.map((a) => (
          <path key={a} d={PETAL} transform={a ? `rotate(${a} 32 32)` : undefined} />
        ))}
      </g>
    </svg>
  );
}
