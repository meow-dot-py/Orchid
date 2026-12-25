import { expect, test, type APIRequestContext, type Page } from '@playwright/test';

// A page joins an answer that is already being written (06-api §3): after a
// reload, in a second window, in another chat, and when events were lost.

const WIN = process.platform === 'win32';
const composer = (page: Page) => page.locator('main textarea');
const stop = (page: Page) => page.getByTitle('Stop generation (Esc)');
const run = (page: Page) => page.getByRole('button', { name: 'Run', exact: true });

async function chat(request: APIRequestContext, title: string, cloud = true): Promise<string> {
  const patch = cloud ? { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true } : {};
  return (await (await request.post('/api/sessions', { data: { title, patch } })).json()).session.id;
}
async function open(page: Page, title: string) {
  await page.goto('/');
  await page.getByText(title, { exact: true }).click();
}
async function send(page: Page, text: string) {
  await composer(page).fill(text);
  await composer(page).press('Enter');
}
/** What is being thought is folded until it is clicked. */
const unfold = async (page: Page) => page.getByTestId('live-status').click({ timeout: 15_000 });

/** A cloud answer that waits for its card, then ends with `Cloud answer to:`. */
const command = (word: string) => `CALLTOOL run_command ${JSON.stringify({ command: WIN ? `Write-Output ${word}` : `echo ${word}` })}`;
const saved = async (request: APIRequestContext, id: string) => (await (await request.get(`/api/sessions/${id}`)).json()).messages.length;

/** Switches that make the page lose events, and tell it that it did. */
async function losing(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as { deaf?: boolean; reset?: () => void };
    const Real = window.EventSource;
    window.EventSource = class extends Real {
      set onmessage(fn: ((e: MessageEvent) => void) | null) {
        w.reset = () => fn?.(new MessageEvent('message', { data: JSON.stringify({ seq: 0, at: '', type: 'sync.reset', data: {} }) }));
        super.onmessage = (e: MessageEvent) => (w.deaf ? undefined : fn?.(e));
      }
    } as typeof EventSource;
  });
  const deaf = (on: boolean) => page.evaluate((v) => void ((window as unknown as { deaf: boolean }).deaf = v), on);
  const reset = () => page.evaluate(() => (window as unknown as { reset: () => void }).reset());
  return { deaf, reset };
}

test.afterEach(async ({ request }) => {
  const all = await (await request.get('/api/sessions')).json();
  for (const s of all.sessions) if (s.title.startsWith('Join ')) await request.delete(`/api/sessions/${s.id}`);
});

test('join: an answer goes on after a reload, whole and once', async ({ page, request }) => {
  const id = await chat(request, 'Join reload', false);
  // Long enough for a slow PC to load the page while it is written.
  const text = 'SLOWTYPE tell me one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen';
  await open(page, 'Join reload');
  await send(page, text);
  await unfold(page);
  await expect(page.getByText(/step 2\./).first()).toBeVisible({ timeout: 15_000 });
  await open(page, 'Join reload');
  await expect(stop(page)).toBeVisible();
  await unfold(page);
  // What was thought before the reload is there, in order.
  await expect(page.getByText(/step 0\. step 1\. step 2\./).first()).toBeVisible();
  await expect(page.getByText(text, { exact: true })).toHaveCount(1);
  // It is still being written, not only shown at the end.
  await expect(page.getByText(/^Answer to: SLOWTYPE/)).toBeVisible({ timeout: 15_000 });
  expect(await saved(request, id)).toBe(1);
  await expect(page.getByTitle('Send (Enter)')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(`Answer to: ${text} and some more words to write slowly`)).toHaveCount(1);
  await expect(page.getByText(text, { exact: true })).toHaveCount(1);

  // Stop works too in a page that didn't start it.
  await send(page, text);
  await expect(stop(page)).toBeVisible();
  await open(page, 'Join reload');
  await stop(page).click();
  await expect(page.getByTitle('Send (Enter)')).toBeVisible({ timeout: 15_000 });
});

test('join: a waiting card is there after a reload and can be answered', async ({ page, request }) => {
  await chat(request, 'Join card');
  await open(page, 'Join card');
  await send(page, command('after-reload'));
  await expect(run(page)).toBeVisible({ timeout: 15_000 });
  await open(page, 'Join card');
  await expect(run(page)).toBeVisible();
  await expect(page.getByText('Awaiting Approval')).toHaveCount(1);
  await run(page).click();
  await expect(page.getByText(/^Cloud answer to:/)).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTitle('Send (Enter)')).toBeVisible();
});

test('join: two windows follow the same answer', async ({ page, context, request }) => {
  await chat(request, 'Join windows');
  await open(page, 'Join windows');
  const other = await context.newPage();
  await open(other, 'Join windows');
  await expect(composer(other)).toBeVisible();
  await send(page, command('from-two'));
  // The other one shows the question, and answers the card.
  await expect(other.getByText(/^CALLTOOL run_command/)).toHaveCount(1, { timeout: 15_000 });
  await run(other).click({ timeout: 15_000 });
  for (const p of [page, other]) {
    await expect(p.getByText(/^Cloud answer to:/)).toHaveCount(1, { timeout: 20_000 });
    await expect(p.getByText(/^CALLTOOL run_command/)).toHaveCount(1);
    await expect(p.getByTitle('Send (Enter)')).toBeVisible();
  }
});

test('join: two cloud chats answer at once, each with its own card and queue', async ({ page, request }) => {
  const one = await chat(request, 'Join one');
  const two = await chat(request, 'Join two');
  await request.post(`/api/sessions/${two}/turns`, { data: { text: 'hi', mentions: [] } }); // the sidebar lists no empty chats
  await expect.poll(() => saved(request, two)).toBe(2);
  let streams = 0;
  page.on('request', (r) => void (streams += r.url().includes('/api/events') ? 1 : 0));
  await open(page, 'Join one');
  await send(page, 'CLOUDWAIT first');
  await expect(stop(page)).toBeVisible();
  await send(page, 'and after that'); // queued
  // Meanwhile the other one gets a card.
  await page.getByText('Join two', { exact: true }).click();
  await expect(page.getByText('Cloud answer to: hi')).toBeVisible(); // it is open
  await send(page, command('second-chat'));
  await expect(run(page)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTitle('Answering')).toHaveCount(2);
  await page.getByText('Join one', { exact: true }).click();
  await expect(run(page)).toHaveCount(0);
  // The queued message goes out by itself, in its own chat.
  await expect(page.getByText('Cloud answer to: and after that')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(/second-chat/)).toHaveCount(0);
  await page.getByText('Join two', { exact: true }).click();
  await run(page).click();
  await expect(page.getByText(/^Cloud answer to: CALLTOOL/)).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTitle('Answering')).toHaveCount(0);
  await expect.poll(() => saved(request, one)).toBe(4);
  // One connection for all of it.
  expect(streams).toBe(1);
});

test('join: a page that lost events catches up, also when the answer ended meanwhile', async ({ page, request }) => {
  const { deaf, reset } = await losing(page);
  const id = await chat(request, 'Join lost', false);
  await open(page, 'Join lost');
  await send(page, 'SLOWTYPE lost words');
  await unfold(page);
  await expect(page.getByText(/step 0\./).first()).toBeVisible({ timeout: 15_000 });
  await deaf(true);
  await page.waitForTimeout(1200);
  await deaf(false);
  await reset();
  // Nothing is missing in the middle.
  await expect(page.getByText(/step 0\. step 1\. step 2\. step 3\. step 4\./).first()).toBeVisible();
  await expect(stop(page)).toBeVisible();
  await deaf(true);
  await expect.poll(() => saved(request, id), { timeout: 20_000 }).toBe(2);
  await deaf(false);
  await reset();
  await expect(page.getByTitle('Send (Enter)')).toBeVisible();
  await expect(page.getByText('Answer to: SLOWTYPE lost words and some more words to write slowly')).toHaveCount(1);
});

test('join: two windows that both queue a message lose none', async ({ page, context, request }) => {
  const id = await chat(request, 'Join queues');
  await open(page, 'Join queues');
  const other = await context.newPage();
  await open(other, 'Join queues');
  await expect(composer(other)).toBeVisible();
  await send(page, 'CLOUDWAIT start');
  for (const [p, text] of [[page, 'CLOUDWAIT from the first'], [other, 'CLOUDWAIT from the second']] as const) {
    await expect(stop(p)).toBeVisible();
    await send(p, text);
    await expect(p.getByText('queued 1')).toBeVisible();
  }
  // Both start when the answer ends, and one is refused: it goes on waiting,
  // and isn't among the messages meanwhile.
  await expect.poll(() => saved(request, id), { timeout: 20_000 }).toBe(3);
  for (const p of [page, other]) await expect(p.locator('main p').filter({ hasText: /from the/ })).toHaveCount(1);
  await expect.poll(() => saved(request, id), { timeout: 20_000 }).toBe(6);
  for (const p of [page, other]) {
    await expect(p.getByText(/^Cloud answer to: CLOUDWAIT from the (first|second)$/)).toHaveCount(2);
    await expect(p.getByText(/^CLOUDWAIT from the (first|second)$/)).toHaveCount(2);
    await expect(p.getByText('queued 1')).toHaveCount(0);
  }
});

test('join: a message that waits for the engine goes out although the end was not heard', async ({ page, request }) => {
  const { deaf, reset } = await losing(page);
  const busy = await chat(request, 'Join busy', false);
  const id = await chat(request, 'Join waits', false);
  await open(page, 'Join waits');
  await request.post(`/api/sessions/${busy}/turns`, { data: { text: 'hold it', mentions: [] } });
  await send(page, 'my turn?');
  await expect(page.getByText('queued 1')).toBeVisible();
  await expect(page.locator('main p').filter({ hasText: 'my turn?' })).toHaveCount(0);
  await deaf(true);
  await expect.poll(() => saved(request, busy), { timeout: 20_000 }).toBe(2);
  await deaf(false);
  await reset();
  await expect(page.getByText('Answer to: my turn?')).toBeVisible({ timeout: 20_000 });
  expect(await saved(request, id)).toBe(2);
});

test('join: asking again changes nothing while another chat has the engine', async ({ page, request }) => {
  const one = await chat(request, 'Join asked', false);
  await chat(request, 'Join holds', false);
  await request.post(`/api/sessions/${one}/turns`, { data: { text: 'keep me', mentions: [] } });
  await expect.poll(() => saved(request, one), { timeout: 20_000 }).toBe(2);
  await open(page, 'Join holds');
  await send(page, 'SLOWTYPE a long one two three four five six seven eight');
  await expect(stop(page)).toBeVisible();
  await page.getByText('Join asked', { exact: true }).click();
  await expect(page.getByText('Answer to: keep me')).toBeVisible();
  await page.getByTitle('Regenerate response').click();
  await expect(page.getByText('Another turn is using the engine')).toBeVisible();
  await expect(page.getByText('Answer to: keep me')).toBeVisible();
  // A refused edit keeps what was typed.
  await page.getByText('keep me', { exact: true }).hover();
  await page.getByTitle('Edit & resend from here').click();
  const editor = page.locator('main textarea').first();
  await editor.fill('keep me, changed');
  await page.getByRole('button', { name: 'Save & Resend' }).click();
  await expect(page.getByRole('button', { name: 'Save & Resend' })).toBeVisible();
  await expect(editor).toHaveValue('keep me, changed');
  expect(await saved(request, one)).toBe(2);
});

test('join: a retry in one window takes the failed card away in the other', async ({ page, context, request }) => {
  const big = await (await request.post('/api/sessions', { data: { title: 'Join retry', model_id: 'e2e-big' } })).json();
  await open(page, 'Join retry');
  const other = await context.newPage();
  await open(other, 'Join retry');
  await expect(composer(other)).toBeVisible();
  await send(page, 'will it load?');
  for (const p of [page, other]) await expect(p.getByTestId('engine-diagnosis')).toBeVisible({ timeout: 20_000 });
  await request.patch(`/api/sessions/${big.session.id}`, { data: { model: { provider: 'mockcloud', model_id: 'mockcloud-m' }, cloud_confirmed: true } });
  await page.getByRole('button', { name: 'Retry' }).click();
  for (const p of [page, other]) {
    await expect(p.getByText('Cloud answer to: will it load?')).toHaveCount(1, { timeout: 15_000 });
    await expect(p.getByTestId('engine-diagnosis')).toHaveCount(0);
  }
});

test('join: a chat deleted while events were lost blocks no other', async ({ page, request }) => {
  const { deaf, reset } = await losing(page);
  const gone = await chat(request, 'Join gone', false);
  await open(page, 'Join gone');
  await send(page, 'SLOWTYPE soon deleted');
  await expect(stop(page)).toBeVisible();
  await page.getByRole('button', { name: 'New Chat' }).click();
  await composer(page).fill('may I?');
  await expect(page.getByTitle('Send (Enter)')).toBeDisabled();
  await deaf(true);
  await request.delete(`/api/sessions/${gone}`);
  await deaf(false);
  await reset();
  await expect(page.getByTitle('Send (Enter)')).toBeEnabled();
});

test('join: what one chat waits for is nothing to another', async ({ page, request }) => {
  const big = await (await request.post('/api/sessions', { data: { title: 'Join big', model_id: 'e2e-big' } })).json();
  const other = await chat(request, 'Join other');
  await request.post(`/api/sessions/${other}/turns`, { data: { text: 'hi', mentions: [] } });
  await expect.poll(() => saved(request, other)).toBe(2);
  await open(page, 'Join big');
  await send(page, 'too big a load');
  const card = page.getByTestId('engine-diagnosis');
  await expect(card).toBeVisible({ timeout: 20_000 });
  // This chat's start hangs; the other one sends all the same.
  await page.route(`**/api/sessions/${big.session.id}/turns`, () => {});
  await card.getByRole('button', { name: 'Retry' }).click();
  await expect(stop(page)).toBeVisible();
  await page.getByText('Join other', { exact: true }).click();
  await expect(page.getByText('Cloud answer to: hi')).toBeVisible();
  await send(page, 'and me?');
  await expect(page.getByText('Cloud answer to: and me?')).toBeVisible({ timeout: 15_000 });
  await page.unroute(`**/api/sessions/${big.session.id}/turns`);

  // A failed load's card, with the only copy of its message, stays too.
  await open(page, 'Join big');
  await send(page, 'too big once more');
  await expect(card).toBeVisible({ timeout: 20_000 });
  await page.getByText('Join other', { exact: true }).click();
  await expect(card).toHaveCount(0);
  await send(page, 'me again');
  await expect(page.getByText('Cloud answer to: me again')).toBeVisible({ timeout: 15_000 });
  await page.getByText('Join big', { exact: true }).click();
  await expect(card).toBeVisible();
});
