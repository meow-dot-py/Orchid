// A file another program holds open (409 file_in_use, Phase 7.7): say so in
// Orchid's own dialog and offer Retry, instead of failing once.
import { ApiError } from '../api/client';
import type { LeftFile } from '../api/types';
import { confirmDialog } from './dialog';

/** Run `action`; while it fails with "file in use", ask to retry. */
export async function withFileRetry<T>(action: () => Promise<T>): Promise<T> {
  for (;;) {
    try {
      return await action();
    } catch (e) {
      if (!(e instanceof ApiError && e.code === 'file_in_use')) throw e;
      const again = await confirmDialog({ title: 'File in use', body: e.message, confirmLabel: 'Retry', cancelLabel: 'Cancel' });
      if (!again) throw e;
    }
  }
}

/** Why some files didn't go back, or null when all did (05 §7 item 1). */
export function leftNote(left: LeftFile[] | undefined): string | null {
  if (!left?.length) return null;
  const folders = [...new Set(left.map((f) => f.folder))].join(', ');
  return `${left.length} file${left.length === 1 ? '' : 's'} left as ${left.length === 1 ? 'it is' : 'they are'}: the chat was linked to ${folders} then`;
}
