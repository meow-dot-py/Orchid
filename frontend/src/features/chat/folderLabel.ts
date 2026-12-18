/** Where an always-allowed entry applies, in words (05 §5). */
export function folderLabel(folder: string): string {
  if (folder === '*') return 'everywhere';
  if (!folder) return 'chats without a linked folder';
  return folder.split(/[\\/]/).filter(Boolean).pop() || folder;
}
