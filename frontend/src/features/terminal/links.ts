// Web addresses a terminal shows: which cells they cover, and opening them.
import type { IBufferRange, ILink, Terminal } from '@xterm/xterm';
import { api } from '../../api/client';
import { confirmDialog } from '../../ui/dialog';

const ADDRESS = /https?:\/\/[^\s"'<>`\u2500-\u257f]+/g;
/** What ends a sentence, not an address. */
const AFTER = /[.,;:!?)\]}]+$/;
/** Lines one address may go over. */
const LINES = 20;

/** What stands in a range of the screen. */
export function textIn(term: Terminal, r: IBufferRange): string {
  let out = '';
  for (let y = r.start.y; y <= r.end.y; y++) {
    out += term.buffer.active.getLine(y - 1)?.translateToString(true, y === r.start.y ? r.start.x - 1 : 0, y === r.end.y ? r.end.x : undefined) ?? '';
  }
  return out;
}

/** The addresses on a line, also one that goes on over the next lines. */
export function linksOn(term: Terminal, y: number, open: (event: MouseEvent, address: string, shown: string) => void, hover: (address: string | null) => void): ILink[] {
  const buffer = term.buffer.active;
  let first = y - 1;
  while (first > 0 && y - first < LINES && buffer.getLine(first)?.isWrapped) first--;
  let text = '';
  const cells: Array<{ x: number; y: number }> = [];
  for (let row = first; row - first < LINES; row++) {
    const line = buffer.getLine(row);
    if (!line || (row > first && !line.isWrapped)) break;
    for (let x = 0; x < term.cols; x++) {
      const cell = line.getCell(x);
      // The second half of a wide character.
      if (!cell || cell.getWidth() === 0) continue;
      for (const c of cell.getChars() || ' ') {
        text += c;
        for (let i = 0; i < c.length; i++) cells.push({ x: x + 1, y: row + 1 });
      }
    }
  }
  return [...text.matchAll(ADDRESS)].flatMap((m) => {
    const address = m[0].replace(AFTER, '');
    const range = { start: cells[m.index], end: cells[m.index + address.length - 1] };
    if (range.start.y > y || range.end.y < y) return [];
    return [{ range, text: address, activate: (e: MouseEvent) => open(e, address, address), hover: () => hover(address), leave: () => hover(null) }];
  });
}

/** Ctrl+click opens it in the system browser. A text that says another
 *  address than the real one is shown with it first. */
export async function openLink(event: MouseEvent, address: string, shown: string, onToast: (m: string) => void) {
  if (!event.ctrlKey && !event.metaKey) return;
  if (!/^https?:\/\//i.test(address)) return;
  if (shown.trim() !== address) {
    const ok = await confirmDialog({ title: 'Open this address?', body: `The text says: ${shown.trim().slice(0, 200)}\nIt opens: ${address}`, confirmLabel: 'Open' });
    if (!ok) return;
  }
  api.openUrl(address).catch((e) => onToast(e instanceof Error ? e.message : String(e)));
}
