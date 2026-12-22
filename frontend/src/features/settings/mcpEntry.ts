// What the MCP pages need to know about an entry (05-agent §19).
import type { McpClaims, McpEntry, McpPasted, McpServer } from '../../api/types';

const SECRET = /\$\{secret:([A-Za-z0-9_.-]{1,64})\}/g;

/** The names of the secrets an entry uses, wherever they are. */
export function secretsIn(e: McpEntry): string[] {
  const text = JSON.stringify([e.command, e.args, e.cwd, e.env, e.url, e.headers]);
  return [...new Set([...text.matchAll(SECRET)].map((m) => m[1]))];
}

export const isProgram = (e: McpEntry) => e.type === 'stdio';

/** What decides which program runs or which address is contacted. */
export const launch = (e: McpEntry) =>
  JSON.stringify(
    isProgram(e)
      ? [e.type, e.command?.trim() || '', e.args || [], e.cwd?.trim() || '', Object.entries(e.env || {}).sort()]
      : [e.type, e.url?.trim() || '', Object.entries(e.headers || {}).sort()]
  );

/** Can be saved without connecting: the user has seen what this very program
 * or address offers. */
export const isKnown = (s: McpServer | null, e: McpEntry) => Boolean(s?.tried) && launch((s!.differs ?? s!.entry) as McpEntry) === launch(e);

const shown = (v: unknown) => (v === undefined ? '(nothing)' : typeof v === 'string' ? v : JSON.stringify(v));

/** `field: before → now`, for each that isn't the same. */
export function differences(was: McpEntry, now: McpEntry): string[] {
  const keys = [...new Set([...Object.keys(was), ...Object.keys(now)])];
  return keys.filter((k) => JSON.stringify(was[k]) !== JSON.stringify(now[k])).map((k) => `${k}: ${shown(was[k])} → ${shown(now[k])}`);
}

/** Everything the entry says, a line each. */
export const inFull = (e: McpEntry) => Object.entries(e).map(([k, v]) => `${k}: ${shown(v)}`);

const LOCAL = /^(localhost|127(\.\d+){3}|\[::1\])$/i;
/** A key would travel readable by anyone on the way. */
export function keysInTheOpen(e: McpEntry): boolean {
  if (isProgram(e) || !/^http:\/\//i.test(e.url || '')) return false;
  const host = (e.url || '').replace(/^http:\/\//i, '').split(/[/?#]/)[0].replace(/:\d+$/, '');
  return !LOCAL.test(host) && (secretsIn(e).length > 0 || Object.keys(e.headers || {}).length > 0);
}

/** A key typed straight into the address or an argument. */
export function keyInTheText(e: McpEntry, secretNames: string[]): boolean {
  const looks = (name: string) => secretNames.some((s) => name.toLowerCase().includes(s));
  const args = isProgram(e) ? e.args || [] : [];
  const texts = isProgram(e) ? args : [e.url || ''];
  // The key's name and the key itself.
  const found = texts.flatMap((t) => [...t.matchAll(/[?&]([^=&#]+)=([^&#]+)/g), ...t.matchAll(/^--?([\w-]+)=(.+)$/g)].map((m) => [m[1], m[2]]));
  args.forEach((a, i) => {
    const header = /^(?:--header|-H)=([^:]+):(.*)$/.exec(a);
    if (header) found.push([header[1], header[2]]);
    const next = args[i + 1];
    if (next === undefined || next.startsWith('-')) return;
    if (a === '--header' || a === '-H') found.push([next.split(':')[0], next.split(':').slice(1).join(':')]);
    else if (a.startsWith('--') && !a.includes('=')) found.push([a, next]);
  });
  return found.some(([name, key]) => looks(name) && key.trim() !== '' && !key.includes('${'));
}

/** A name for a secret, from that of its variable or header. */
export function secretName(from: string, taken: string[]): string {
  const base = from.toUpperCase().replace(/[^A-Z0-9]/g, '_').slice(0, 60) || 'SECRET';
  let name = base;
  for (let n = 2; taken.includes(name); n++) name = `${base}_${n}`;
  return name;
}

/** The keys stay out of the server's answer; whoever pasted them has them. */
export function pastedSecrets(text: string, found: McpPasted['secrets_found'], entry: number): Record<string, string> {
  const doc = JSON.parse(text.trim().replace(/^\ufeff/, '')) as unknown;
  const out: Record<string, string> = {};
  for (const f of found.filter((x) => x.entry === entry)) {
    const v = f.path.reduce<unknown>((o, k) => (o as Record<string | number, unknown> | undefined)?.[k], doc);
    if (typeof v === 'string') out[f.name] = v.slice(f.start, f.end);
  }
  return out;
}

const CLAIMS: Array<[keyof NonNullable<McpClaims>, string, string]> = [
  ['read_only', 'only reads', 'changes things'],
  ['destructive', 'can delete or overwrite', "doesn't delete or overwrite"],
  ['idempotent', 'doing it twice is the same as once', 'doing it twice does it twice'],
  ['open_world', 'reaches outside', 'stays inside'],
];
/** What the server claims about a tool, in words. */
export const claimsText = (c: McpClaims): string => CLAIMS.filter(([k]) => c?.[k] !== undefined).map(([k, yes, no]) => (c![k] ? yes : no)).join(', ');
