/** Ctrl+`, by the key's place (left of 1) or by its character: on Spanish and
 *  other layouts the backtick is a dead key, somewhere else. */
export const isPanelKey = (e: KeyboardEvent): boolean => e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && (e.code === 'Backquote' || e.key === '`');
