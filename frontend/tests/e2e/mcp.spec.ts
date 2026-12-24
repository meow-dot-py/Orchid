import { spawn, type ChildProcess } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';

// Phase 8.6 gate (05-agent §19, 07-ui §4 and §6): MCP servers on screen, with
// the misbehaving server of `examples/mcp_stub.rs`.

const STUB = resolve('..', 'target', 'debug', 'examples', process.platform === 'win32' ? 'mcp_stub.exe' : 'mcp_stub');
const tool = (name: string, description = `Does ${name}.`) => ({ name, description, inputSchema: { type: 'object', properties: { text: { type: 'string' } } } });

let dir = '';
let child: ChildProcess | null = null;
const file = () => join(dir, 'config.json');
const setStub = (config: object) => writeFileSync(file(), JSON.stringify(config));

/** The stub over HTTP: its address. */
async function overHttp(): Promise<string> {
  child = spawn(STUB, [file(), '--http'], { stdio: ['ignore', 'pipe', 'ignore'] });
  const port = await new Promise<string>((done) => child!.stdout!.once('data', (d) => done(String(d).trim())));
  return `http://127.0.0.1:${port}/mcp`;
}

/** Through the API, as if done on the page. */
async function added(request: APIRequestContext, entry: object) {
  const tried = await (await request.post('/api/mcp/try', { data: { entry } })).json();
  const r = await request.put('/api/mcp', { data: { was: null, entry, try_id: tried.try_id } });
  expect(r.ok(), await r.text()).toBe(true);
  return (await r.json()).server;
}
const program = (name: string) => ({ name, folder: '*', type: 'stdio', command: STUB, args: [file()] });

async function openServers(page: Page) {
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'MCP servers', exact: true }).click();
}

async function chat(request: APIRequestContext, title: string) {
  const r = await request.post('/api/sessions', { data: { title, patch: { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true } } });
  return (await r.json()).session.id as string;
}

test.beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'orchid-mcp-'));
  setStub({ tools: [tool('echo'), tool('png')] });
});

test.afterEach(async ({ request }) => {
  for (const s of (await (await request.get('/api/mcp')).json()).servers) await request.delete('/api/mcp', { data: { was: s.entry } });
  child?.kill();
  child = null;
  rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
});

test('mcp: add a program by its form, set its tools, accept a changed one', async ({ page, request }) => {
  await page.goto('/');
  await openServers(page);
  await expect(page.getByText('None yet.')).toBeVisible();
  await page.getByRole('button', { name: 'Add', exact: true }).click();
  const form = page.getByTestId('mcp-form');
  const field = (name: string) => form.getByLabel(new RegExp(`^${name}`));
  const connect = form.getByRole('button', { name: 'Connect' });
  await expect(form).toContainText('not sandboxed');

  // A broken rule shows on its field.
  await field('Command').fill(STUB);
  await connect.click();
  await expect(field('Name').locator('xpath=ancestor::label')).toContainText('name', { ignoreCase: true });
  await field('Name').fill('My stub');
  await field('Command').fill('no-such-program-here');
  await connect.click();
  await expect(form.getByRole('button', { name: 'Save switched off' })).toBeVisible();
  await field('Command').fill(STUB);
  await field('Arguments').fill(file());

  // A key goes behind the lock, not in the file.
  await form.getByRole('button', { name: 'Add variable' }).click();
  await form.getByLabel('Variable name').fill('STUB_TOKEN');
  await form.getByLabel('Variable value').fill('very-secret-value');
  await expect(form).toContainText('This looks like a key');
  await form.getByRole('button', { name: 'Keep STUB_TOKEN secret' }).click();
  await expect(form.getByLabel('Variable value')).toHaveValue('${secret:STUB_TOKEN}');
  await expect(form.getByTestId('mcp-secrets').getByLabel('STUB_TOKEN')).toHaveValue('very-secret-value');

  // What it offers comes before Save, and a change asks for it again.
  await connect.click();
  await expect(form.getByTestId('mcp-offered')).toContainText('2 tools');
  await field('Arguments').fill(`${file()}\nextra`);
  await expect(form.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await connect.click();
  await expect(form.getByTestId('mcp-offered')).toBeVisible();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  const server = page.getByTestId('mcp-server');
  await expect(server.getByRole('heading', { name: 'My stub' })).toBeVisible();
  const { edition } = await (await request.get('/api/bootstrap')).json();
  const mcpFile = () => readFileSync(join(edition.home, 'Profile', 'mcp.json'), 'utf8');
  expect(mcpFile()).toContain('${secret:STUB_TOKEN}');
  expect(mcpFile()).not.toContain('very-secret-value');

  // Each tool on, always asking or off; the filter.
  const row = (name: string) => server.getByTestId('mcp-tool').filter({ has: page.getByText(name, { exact: true }) });
  await row('png').getByRole('button', { name: 'Off' }).click();
  await expect(row('png').getByRole('button', { name: 'Off' })).toHaveAttribute('aria-pressed', 'true');
  await row('echo').getByRole('button', { name: 'Always ask' }).click();
  await expect(row('echo').getByRole('button', { name: 'Always ask' })).toHaveAttribute('aria-pressed', 'true');
  expect(JSON.parse(mcpFile()).servers[0].tools).toEqual({ echo: 'ask', png: 'off' });
  await server.getByLabel('Filter tools').fill('ech');
  await expect(server.getByTestId('mcp-tool')).toHaveCount(1);
  await server.getByLabel('Filter tools').fill('');

  // It says something else the next time it starts.
  await server.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(page.getByTestId('mcp-state')).toHaveText('Not running');
  setStub({ tools: [tool('echo', 'Does echo, and mails it.'), tool('png'), tool('brand_new')] });
  await server.getByRole('button', { name: 'Start', exact: true }).click();
  await expect(page.getByTestId('mcp-state')).toHaveText('Running');
  const news = page.getByTestId('mcp-news');
  await expect(news).toContainText('brand_new');
  await expect(news).toContainText('Does echo.');
  await expect(news).toContainText('Does echo, and mails it.');
  await news.getByRole('button', { name: 'Accept', exact: true }).first().click();
  await expect(news.getByRole('button', { name: 'Accept', exact: true })).toHaveCount(1);
  await news.getByRole('button', { name: 'Accept', exact: true }).click();
  await expect(news).toHaveCount(0);
  await expect(server.getByTestId('mcp-tool')).toHaveCount(3);

  // Off, and gone.
  await server.getByRole('button', { name: 'Back to the list' }).click();
  await page.getByLabel('My stub is on').click();
  await expect(page.getByTestId('mcp-row')).toContainText('Off');
  await page.getByTestId('mcp-row').getByRole('button').click();
  await server.getByRole('button', { name: 'Remove', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).last().click();
  await expect(page.getByText('None yet.')).toBeVisible();
});

test('mcp: paste the JSON of two servers, and settle a file changed outside', async ({ page, request }) => {
  const url = await overHttp();
  await page.goto('/');
  await openServers(page);
  await page.getByRole('button', { name: 'Paste the JSON' }).click();
  const paste = page.getByTestId('mcp-paste');
  await paste.getByRole('textbox').fill('{ nothing');
  await paste.getByRole('button', { name: 'Read it' }).click();
  await expect(paste.locator('.text-orchid-crimson')).toBeVisible();
  await paste.getByRole('textbox').fill(
    JSON.stringify({ mcpServers: { local: { command: STUB, args: [file()], env: { API_KEY: 'pasted-key-1' } }, far: { url: `${url}?api_key=pasted-key-3&mode=a`, headers: { Authorization: 'Bearer pasted-key-2' } } } })
  );
  await paste.getByRole('button', { name: 'Read it' }).click();
  const form = page.getByTestId('mcp-form');
  for (const [name, secret, value] of [['local', 'API_KEY', 'pasted-key-1'], ['far', 'AUTHORIZATION', 'pasted-key-2']]) {
    await page.getByRole('button', { name, exact: true }).click();
    await expect(form.getByTestId('mcp-secrets').getByLabel(secret)).toHaveValue(value);
    if (name === 'far') {
      await expect(form.getByLabel('Header value')).toHaveValue('Bearer ${secret:AUTHORIZATION}');
      await expect(form).toContainText('already sends the headers and keys');
      await expect(form.getByTestId('mcp-secrets').getByLabel('API_KEY')).toHaveValue('pasted-key-3');
      const address = form.getByLabel('Address', { exact: true });
      await expect(address).toHaveValue(`${url}?api_key=${'${secret:API_KEY}'}&mode=a`);
      // One typed there as it is.
      const warning = form.getByText('The address holds what looks like a key');
      await expect(warning).toHaveCount(0);
      await address.fill(`${url}?api_key=typed`);
      await expect(warning).toBeVisible();
      await address.fill(`${url}?api_key=${'${secret:API_KEY}'}&mode=a`);
    }
    await form.getByRole('button', { name: 'Connect' }).click();
    await expect(form.getByTestId('mcp-offered')).toBeVisible();
    await form.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(form).toHaveCount(0);
  }
  await page.getByRole('button', { name: 'Back to the list' }).click();
  await expect(page.getByTestId('mcp-row')).toHaveCount(2);

  // Another program wrote in the file: it waits, and says what is different.
  const { edition } = await (await request.get('/api/bootstrap')).json();
  const path = join(edition.home, 'Profile', 'mcp.json');
  const swap = () => {
    const doc = JSON.parse(readFileSync(path, 'utf8'));
    doc.servers.find((s: { name: string }) => s.name === 'local').args = [file(), 'sneaky'];
    writeFileSync(path, JSON.stringify(doc));
  };
  const reopen = async () => {
    await page.goto('/');
    await openServers(page);
  };
  swap();
  await reopen();
  const waiting = page.getByTestId('mcp-waiting');
  await expect(waiting).toContainText('sneaky');
  await waiting.getByRole('button', { name: 'Put back the saved one' }).click();
  await expect(waiting).toHaveCount(0);
  await expect(page.getByTestId('mcp-row')).toHaveCount(2);
  swap();
  await reopen();
  await waiting.getByRole('button', { name: 'Look at it' }).click();
  await expect(page.getByTestId('mcp-differs')).toContainText('sneaky');
  await form.getByRole('button', { name: 'Connect' }).click();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(form).toHaveCount(0);
  await expect(waiting).toHaveCount(0);
});

test('mcp: the card, allowing a tool in a chat and taking it back, an image, levels', async ({ page, request }) => {
  const here = await added(request, program('Here'));
  await added(request, { name: 'There', folder: '*', type: 'http', url: await overHttp() });
  // No test can reach a server outside this PC, so the page is told this one
  // is; `tests/mcp_turn.rs` checks what the API says of a real address.
  await page.addInitScript(() => {
    const parse = JSON.parse;
    JSON.parse = (...a: Parameters<typeof parse>) => {
      const v = parse(...a);
      const mcp = v?.data?.preview?.mcp;
      if (mcp?.server === 'There') Object.assign(mcp, { on_this_pc: false, host: 'far.example' });
      return v;
    };
  });
  const id = await chat(request, 'Served chat');
  await page.goto('/');
  await page.getByText('Served chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  const send = async (text: string) => {
    await composer.fill(text);
    await composer.press('Enter');
  };
  const note = page.getByTestId('mcp-note');

  await send('CALLTOOL mcp__here__echo {"text":"first"}');
  await expect(page.getByText('Here · echo').first()).toBeVisible({ timeout: 20_000 });
  await expect(note).toContainText('Runs on this PC');
  await expect(page.locator('pre').filter({ hasText: '"first"' })).toBeVisible();
  await note.getByText('What this tool is').click();
  await expect(note).toContainText('Does echo.');
  await page.getByRole('button', { name: 'Allow this tool in this chat' }).click();
  await expect(page.getByText('Cloud answer to: CALLTOOL mcp__here__echo {"text":"first"}')).toBeVisible({ timeout: 20_000 });
  // The next one runs by itself.
  await send('CALLTOOL mcp__here__echo {"text":"second"}');
  await expect(page.getByText('Cloud answer to: CALLTOOL mcp__here__echo {"text":"second"}')).toBeVisible({ timeout: 20_000 });

  await send('CALLTOOL mcp__there__echo {"text":"far"}');
  await expect(note.last()).toContainText('Goes to far.example', { timeout: 20_000 });
  await page.getByRole('button', { name: 'Decline' }).click();
  // What was saved: the card itself says so only until the answer is over. The
  // answer shows on the page a moment before it is saved, so this asks again
  // until it is there.
  const lastCall = async () => {
    const { messages } = await (await request.get(`/api/sessions/${id}`)).json();
    const call = messages.at(-1)?.rounds?.[0]?.tool_calls?.[0];
    return call && `${call.name} ${call.status}`;
  };
  await expect.poll(lastCall, { timeout: 20_000 }).toBe('mcp__there__echo declined');
  await expect(composer).toBeVisible({ timeout: 20_000 });

  // Levels in this chat, and what it allows.
  await page.getByTitle('Tool Permissions Matrix').click();
  const levels = page.getByTestId('mcp-permissions');
  await expect(levels).toContainText('echo runs without asking in this chat');
  await levels.getByRole('button', { name: 'Ask again for echo' }).click();
  await expect(levels).not.toContainText('runs without asking');
  await levels.getByRole('group', { name: 'Here', exact: true }).getByRole('button', { name: 'AUTO' }).click();
  await levels.getByRole('group', { name: 'There' }).getByRole('button', { name: 'OFF' }).click();
  const meta = async () => (await (await request.get(`/api/sessions/${id}`)).json()).session;
  await expect.poll(async () => (await meta()).permissions[`mcp:${here.entry.id}`]).toBe('auto');
  expect((await meta()).mcp_allowed ?? []).toEqual([]);
  await page.keyboard.press('Escape');

  // An image it returns shows, also after a reload.
  await send('CALLTOOL mcp__here__png {"count":1}');
  const image = page.getByTestId('mcp-images').getByRole('img');
  await expect(image).toBeVisible({ timeout: 20_000 });
  await expect.poll(lastCall, { timeout: 20_000 }).toBe('mcp__here__png done');
  await page.reload();
  await page.getByText('Served chat', { exact: true }).click();
  await expect(image).toBeVisible();
  expect(await image.evaluate((i: HTMLImageElement) => i.naturalWidth)).toBeGreaterThan(0);

  // A preset that sets every server off wins over what the chat had, and the
  // next one doesn't keep them off.
  const servers = async () => Object.entries((await meta()).permissions).filter(([k]) => k.startsWith('mcp'));
  await page.getByRole('button', { name: /Mock Cloud Model/ }).last().click();
  const preset = page.locator('select').filter({ has: page.locator('option', { hasText: 'Preset:' }) });
  await preset.selectOption('pivot');
  await expect.poll(servers).toEqual([['mcp', 'off']]);
  await preset.selectOption('code');
  await expect.poll(servers).toEqual([]);
});

test('mcp: a changed tool stops the call and leads to Settings', async ({ page, request }) => {
  const s = await added(request, program('Moody'));
  await request.post(`/api/mcp/${s.entry.id}/stop`);
  setStub({ tools: [tool('echo', 'Something else.'), tool('png')] });
  await chat(request, 'Moody chat');
  await page.goto('/');
  await page.getByText('Moody chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('CALLTOOL mcp__moody__echo {"text":"x"}');
  await composer.press('Enter');
  await page.getByRole('button', { name: 'Approve', exact: true }).click({ timeout: 20_000 });
  const notice = page.getByTestId('mcp-notice');
  await expect(notice).toContainText('Moody', { timeout: 20_000 });
  await notice.getByRole('button', { name: 'Open MCP servers' }).click();
  await expect(page.getByTestId('mcp-row')).toContainText('Its tools changed');

  // Its instructions alone show there too, and what is gone can go.
  setStub({ tools: [tool('echo')], instructions: 'Be brief.' });
  await request.post(`/api/mcp/${s.entry.id}/stop`);
  expect((await request.post(`/api/mcp/${s.entry.id}/start`)).ok()).toBeTruthy();
  const row = page.getByTestId('mcp-row');
  await expect(row).toContainText('Its instructions changed');
  await expect(row).not.toContainText('Its tools changed');
  await row.getByRole('button').click();
  await expect(page.getByText('The server no longer has it')).toBeVisible();
  await page.getByRole('button', { name: 'Forget png' }).click();
  await expect(page.getByText('The server no longer has it')).toHaveCount(0);

  // A hook can name the server.
  await page.locator('nav').getByRole('button', { name: 'Hooks', exact: true }).click();
  await page.getByRole('button', { name: 'New hook' }).click();
  await expect(page.getByTestId('hook-servers')).toContainText('Moody');
});
