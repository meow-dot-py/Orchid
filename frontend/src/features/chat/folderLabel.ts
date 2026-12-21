/** Where an always-allowed entry applies, in words (05 §5). */
export function folderLabel(folder: string): string {
  if (folder === '*') return 'everywhere';
  if (!folder) return 'chats without a linked folder';
  return folder.split(/[\\/]/).filter(Boolean).pop() || folder;
}

/** The choices of a "where it applies" select. */
export function folderOptions(folders: string[]): Array<[string, string]> {
  const real = Array.from(new Set(folders.filter((f) => f && f !== '*')));
  return [['*', 'Everywhere'], ['', 'Chats without a linked folder'], ...real.map((f): [string, string] => [f, f])];
}
