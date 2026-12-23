import { useEffect, useState } from 'react';

/** Draws again every second while `on`: for how long something has run. */
export function useTick(on: boolean) {
  const [, tick] = useState(0);
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [on]);
}
