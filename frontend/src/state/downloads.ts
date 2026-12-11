// The download queue (04-inference §2.5), shared by Settings and the
// Settings button's progress dot. App feeds it the download.* events.
import { useEffect, useState } from 'react';
import { api } from '../api/client';
import type { DownloadItem } from '../api/types';

let list: DownloadItem[] = [];
const listeners = new Set<(l: DownloadItem[]) => void>();
const emit = () => listeners.forEach((l) => l(list));

export function setDownloads(l: DownloadItem[]) {
  list = l;
  emit();
}

export function refreshDownloads(): Promise<void> {
  return api
    .listDownloads()
    .then((r) => setDownloads(r.downloads))
    .catch(() => {});
}

/** `download.progress { id, done, total, bytes_per_s }`. */
export function onDownloadProgress(d: Record<string, unknown>) {
  const id = String(d.id || '');
  if (!list.some((x) => x.id === id)) {
    void refreshDownloads();
    return;
  }
  list = list.map((x) => (x.id === id ? { ...x, state: 'running', live_done: Number(d.done || 0), bytes_per_s: Number(d.bytes_per_s || 0) } : x));
  emit();
}

export function useDownloads(): DownloadItem[] {
  const [l, setL] = useState(list);
  useEffect(() => {
    listeners.add(setL);
    return () => {
      listeners.delete(setL);
    };
  }, []);
  return l;
}
