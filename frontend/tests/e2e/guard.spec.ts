import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test } from '@playwright/test';

// Spec 06 §1, decision 0051: Orchid answers its own page only. The rules are
// in tests/guard.rs; here, what real browsers send and make of the answers.

let site: Server;
let address = '';

test.beforeAll(async () => {
  site = createServer((_, res) => res.setHeader('Content-Type', 'text/html').end('<title>Another site</title><body></body>'));
  await new Promise<void>((done) => site.listen(0, '127.0.0.1', done));
  address = `http://127.0.0.1:${(site.address() as AddressInfo).port}/`;
});
test.afterAll(() => site.close());

test('guard: another site can neither call Orchid nor frame it', async ({ page, request, baseURL }) => {
  const before = (await (await request.get('/api/sessions')).json()).sessions.length;
  // What Orchid answered, whatever the page itself is told of it.
  const answers = new Map<string, number>();
  page.context().on('response', (r) => {
    const { origin, pathname, search } = new URL(r.url());
    if (origin === baseURL) answers.set(`${r.request().method()} ${pathname}${search}`, r.status());
  });
  await page.goto(address);
  const seen = await page.evaluate(async (orchid) => {
    const call = (path: string, init: RequestInit) => fetch(orchid + path, init).then((r) => `${r.type} ${r.status}`, () => 'refused');
    const socket = new Promise<string>((done) => {
      const ws = new WebSocket(orchid.replace('http', 'ws') + '/api/terminals/x/ws');
      ws.onopen = () => done('open');
      ws.onerror = () => done('refused');
    });
    return {
      read: await call('/api/sessions', {}),
      // The kinds of request a browser sends without asking the server first.
      blind: await call('/api/engine/unload', { method: 'POST', mode: 'no-cors' }),
      // This one names no origin: only Sec-Fetch-Site tells.
      silent: (await call('/api/config', { mode: 'no-cors' })).replace('opaque 0', 'refused'),
      json: await call('/api/sessions', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' }),
      socket: await socket,
    };
  }, baseURL!);
  expect(seen).toEqual({ read: 'refused', blind: 'opaque 0', silent: 'refused', json: 'refused', socket: 'refused' });
  const popup = page.context().waitForEvent('page');
  await page.evaluate((orchid) => { window.open(`${orchid}/api/config?popup`); }, baseURL!);
  await expect((await popup).locator('body')).toContainText('foreign_origin');
  expect([answers.get('POST /api/engine/unload'), answers.get('GET /api/config'), answers.get('GET /api/config?popup')]).toEqual([403, 403, 403]);
  expect((await (await request.get('/api/sessions')).json()).sessions.length).toBe(before);

  // In a frame there is nothing to click on.
  await page.evaluate((orchid) => {
    const f = document.createElement('iframe');
    f.src = orchid;
    document.body.append(f);
  }, baseURL!);
  await page.waitForTimeout(1500);
  for (const f of page.frames().slice(1)) expect(await f.locator('textarea, button').count()).toBe(0);

  // A link to it still opens it.
  await page.evaluate((orchid) => { location.href = orchid; }, baseURL!);
  await expect(page.getByPlaceholder('Ask anything, @ to mention, / for commands')).toBeVisible();
});

test('guard: a saved page opened by its address has no rights', async ({ page, request }) => {
  const { session } = await (await request.post('/api/sessions', { data: { title: 'Saved page' } })).json();
  const at = `/api/sessions/${session.id}/files/page.html`;
  const content = `<title>still</title><body>A page</body><script>document.title = 'ran'; fetch('/api/config').then(() => { document.title = 'read'; });</script>`;
  expect((await request.put(at, { data: { content } })).ok()).toBeTruthy();
  await page.goto(`${at}?raw=true`);
  await expect(page.getByText('A page')).toBeVisible();
  await page.waitForTimeout(500);
  await expect(page).toHaveTitle('still');
  await request.delete(`/api/sessions/${session.id}`);
});
