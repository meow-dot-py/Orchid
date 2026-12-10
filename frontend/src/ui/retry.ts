// A file another program holds open (409 file_in_use, Phase 7.7): say so in
// Orchid's own dialog and offer Retry, instead of failing once.
import { ApiError } from '../api/client';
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
