// The fit report (04-inference §3.3), shared by Settings → Models and the
// composer's model list. App refreshes it when models or the engine choice
// change; components read it through `useModelFit`.
import { useEffect, useState } from 'react';
import { api } from '../api/client';
import type { FitReport } from '../api/types';

let report: FitReport | null = null;
const listeners = new Set<(r: FitReport | null) => void>();

export function refreshModelFit(): Promise<void> {
  return api
    .modelsFit()
    .then((r) => {
      report = r;
      listeners.forEach((l) => l(r));
    })
    .catch(() => {});
}

export function useModelFit(): FitReport | null {
  const [r, setR] = useState(report);
  useEffect(() => {
    listeners.add(setR);
    return () => {
      listeners.delete(setR);
    };
  }, []);
  return r;
}
