import { expect, test, type APIRequestContext, type Page } from '@playwright/test';

// Phase 8.7 gate (05-agent §20-21, 07-ui §2-3): the terminal panel and the
// commands the model leaves running, with real shells.

const WIN = process.platform === 'win32';
/** The plain shell of each system: it starts fast and pastes line by line. */
const SHELL = WIN ? 'cmd' : 'sh';
const LONG = WIN ? 'ping -t 127.0.0.1' : 'cat';
const shot = async (page: Page, name: string) => {
  if (process.env.ORCHID_E2E_SHOTS) await page.screenshot({ path: `${process.env.ORCHID_E2E_SHOTS}/${name}.png` });
};

async function chat(request: APIRequestContext, title: string) {
  const r = await request.post('/api/sessions', { data: { title, patch: { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true } } });
  return (await r.json()).session.id as string;
}
const panel = (page: Page) => page.getByRole('region', { name: 'Terminal panel' });
/** What the terminal on top shows, as xterm draws it. */
const screen = (page: Page) => panel(page).locator('[data-terminal]:not(.hidden) .xterm-rows');
const type = async (page: Page, text: string) => {
  await page.keyboard.type(text);
  await page.keyboard.press('Enter');
};
async function openTerminal(page: Page) {
  // The chat is there.
  await expect(page.getByRole('button', { name: 'Terminal (Ctrl+`)', exact: true })).toHaveAttribute('aria-disabled', 'false');
  await page.keyboard.press('Control+Backquote');
  await expect(screen(page)).toContainText(WIN ? '>' : '$', { timeout: 20_000 });
}

test.beforeEach(async ({ page, request }) => {
  await request.put('/api/config', { data: { terminal: { shell: SHELL } } });
  // The clipboard of the test, on every browser: what is written is kept here.
  await page.addInitScript(() => {
    const w = window as unknown as { copied: string[] };
    w.copied = [];
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (t: string) => void w.copied.push(t), readText: async () => '' } });
  });
});
test.afterEach(async ({ request }) => {
  const all = await (await request.get('/api/sessions')).json();
  for (const s of all.sessions) if (s.title.startsWith('Term ')) await request.delete(`/api/sessions/${s.id}`);
  await request.put('/api/config', { data: { terminal: { shell: 'auto' }, offline: false } });
});

test('terminal: the shortcut on two layouts, two tabs, another chat and back', async ({ page, request }) => {
  await chat(request, 'Term other');
  await chat(request, 'Term one');
  await page.goto('/');
  // A chat that doesn't exist yet has none.
  await page.keyboard.press('Control+Backquote');
  await expect(page.getByText('A new chat has a terminal after its first message')).toBeVisible();
  await expect(panel(page)).toHaveCount(0);

  await page.getByText('Term one').first().click();
  await openTerminal(page);
  await type(page, 'echo from-the-first');
  await expect(screen(page)).toContainText('from-the-first');
  await shot(page, 'terminal');

  // The key left of 1 is º on a Spanish keyboard; the backtick is elsewhere.
  const press = (code: string, key: string) =>
    page.evaluate(([code, key]) => document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { code, key, ctrlKey: true, bubbles: true, cancelable: true })), [code, key]);
  await press('Backquote', 'º');
  await expect(panel(page)).toHaveCount(0);
  await press('BracketLeft', '`');
  await expect(screen(page)).toContainText('from-the-first');

  // Keys that are Orchid's elsewhere are the shell's here.
  await page.keyboard.press('Control+k');
  await expect(page.getByPlaceholder('Search chats, actions, settings, models')).toHaveCount(0);

  await panel(page).getByRole('button', { name: 'New terminal', exact: true }).click();
  await expect(panel(page).getByRole('tab')).toHaveCount(2);
  await expect(screen(page)).toContainText(WIN ? '>' : '$');
  await type(page, 'echo from-the-second');
  await expect(screen(page)).toContainText('from-the-second');
  await panel(page).getByRole('tab').first().click();
  await expect(screen(page)).toContainText('from-the-first');
  await expect(screen(page)).not.toContainText('from-the-second');

  // Another chat has its own, none so far; coming back shows what was there.
  await page.getByText('Term other').first().click();
  await expect(panel(page).getByRole('button', { name: 'Open a terminal' })).toBeVisible();
  await page.getByText('Term one').first().click();
  await expect(panel(page).getByRole('tab')).toHaveCount(2);
  await expect(screen(page)).toContainText('from-the-first');
  const before = await screen(page).innerText();
  await page.waitForTimeout(500);
  expect(await screen(page).innerText()).toBe(before);
  // And it still is a terminal.
  await panel(page).getByRole('tab').first().click();
  await type(page, 'echo still-here');
  await expect(screen(page)).toContainText('still-here');

  // The shell ends: the tab stays, with its code and Restart.
  await type(page, 'exit 3');
  await expect(page.getByTestId('terminal-ended')).toContainText('The shell ended with code 3.');
  await panel(page).getByRole('button', { name: 'Restart' }).click();
  await expect(page.getByTestId('terminal-ended')).toHaveCount(0);
  await expect(panel(page).getByRole('tab')).toHaveCount(2);
  await expect(screen(page)).toContainText(WIN ? '>' : '$');
});

test('terminal: a reload finds it again, and a second window takes it over', async ({ page, request, context }) => {
  const id = await chat(request, 'Term windows');
  await page.goto('/');
  await page.getByText('Term windows').first().click();
  await openTerminal(page);
  await type(page, 'echo before-the-reload');
  await expect(screen(page)).toContainText('before-the-reload');

  // The panel was left open: its terminal is there again, and no other one.
  const again = async (p: Page) => {
    await p.goto('/');
    await p.getByText('Term windows').first().click();
    await expect(screen(p)).toContainText('before-the-reload');
  };
  await again(page);
  await expect(panel(page).getByRole('tab')).toHaveCount(1);

  // One window at a time: the shell has one size, and one place that answers it.
  const second = await context.newPage();
  await again(second);
  await expect(page.getByText('Another window shows this terminal now.')).toBeVisible();
  await panel(second).getByRole('tab').first().click();
  await type(second, 'echo from-the-second-window');
  await expect(screen(second)).toContainText('from-the-second-window');
  await expect(screen(page)).not.toContainText('from-the-second-window');
  await page.getByRole('button', { name: 'Show it here' }).click();
  await expect(second.getByText('Another window shows this terminal now.')).toBeVisible();
  await expect(screen(page)).toContainText('from-the-second-window');
  await type(page, 'echo back-in-the-first');
  await expect(screen(page)).toContainText('back-in-the-first');
  expect((await (await request.get(`/api/sessions/${id}/terminals`)).json()).terminals).toHaveLength(1);
  await second.close();
});

test('terminal: one that just appears takes no keys, and the panel keeps its size when zoomed', async ({ page, request }) => {
  const id = await chat(request, 'Term focus');
  await page.addInitScript(() => localStorage.setItem('orchid.zoom', '1.3'));
  await page.goto('/');
  await page.getByText('Term focus').first().click();
  await openTerminal(page);
  // The handle follows the mouse, and the chat keeps its part of the window.
  const bar = panel(page).getByRole('separator');
  const height = async () => (await panel(page).boundingBox())!.height;
  const drag = async (by: number) => {
    const b = (await bar.boundingBox())!;
    await page.mouse.move(b.x + 200, b.y + b.height / 2);
    await page.mouse.down();
    await page.mouse.move(b.x + 200, b.y + b.height / 2 - by, { steps: 4 });
    await page.mouse.up();
  };
  const before = await height();
  await drag(-60);
  expect(Math.abs((await height()) - (before - 60))).toBeLessThan(4);
  await drag(2000);
  const inner = await page.evaluate(() => window.innerHeight);
  expect((await height()) / inner).toBeGreaterThan(0.7);
  expect((await height()) / inner).toBeLessThan(0.77);
  await bar.dblclick();

  // Left open: the terminal comes back by itself while a message is written.
  await page.route(`**/api/sessions/${id}/terminals`, async (route) => {
    await new Promise((r) => setTimeout(r, 1200));
    await route.continue();
  });
  await page.goto('/');
  await page.getByText('Term focus').first().click();
  const message = page.locator('main textarea');
  await message.click();
  await page.keyboard.type('echo half-a');
  await expect(screen(page)).toContainText(WIN ? '>' : '$');
  await page.waitForTimeout(300);
  await page.keyboard.type('-message');
  await expect(message).toHaveValue('echo half-a-message');
  await expect(screen(page)).not.toContainText('message');
  // Asked for, it takes them.
  await panel(page).getByRole('tab').first().click();
  await type(page, 'echo now-here');
  await expect(screen(page)).toContainText('now-here');
});

test('terminal: a busy one asks before it closes', async ({ page, request }) => {
  await chat(request, 'Term busy');
  await page.goto('/');
  await page.getByText('Term busy').first().click();
  await openTerminal(page);
  await type(page, LONG);
  if (WIN) await expect(screen(page)).toContainText('127.0.0.1:');
  else await page.waitForTimeout(500);
  await panel(page).getByRole('button', { name: /^Close (?!the panel)/ }).click();
  const sure = panel(page).getByRole('button', { name: /a program still runs in it/ });
  await expect(sure).toHaveText('End it?');
  await sure.click();
  await expect(panel(page).getByRole('tab')).toHaveCount(0);
});

test('terminal: Send to chat fills the message box and sends nothing', async ({ page, request }) => {
  const id = await chat(request, 'Term send');
  // Zoomed: what is under the mouse must still be what is picked.
  await page.addInitScript(() => localStorage.setItem('orchid.zoom', '1.3'));
  await page.goto('/');
  await page.getByText('Term send').first().click();
  await openTerminal(page);
  await type(page, WIN ? 'echo pick```me' : "echo 'pick```me'");
  const line = screen(page).locator('> div').filter({ hasText: /^pick/ }).first();
  await expect(line).toBeVisible();
  const at = (await line.boundingBox())!;
  await page.mouse.click(at.x + 12, at.y + at.height / 2, { clickCount: 3 });
  // This chat's model is a cloud one: the button says who gets it.
  const send = panel(page).getByRole('button', { name: /^Send to chat \(goes to .+\)$/ });
  await expect(send).toBeVisible();
  await shot(page, 'terminal-send');
  await send.click();
  const box = page.locator('main textarea');
  // Nothing in the text can end the code block.
  await expect(box).toHaveValue('````\npick```me\n````\n');
  await expect(box).toBeFocused();
  expect((await (await request.get(`/api/sessions/${id}`)).json()).messages).toHaveLength(0);
});

test('terminal: Ctrl+C copies or stops, several lines ask, the clipboard stays closed', async ({ page, request }) => {
  const id = await chat(request, 'Term keys');
  // What a file can hold: a code that writes to the clipboard.
  await request.put(`/api/sessions/${id}/files/osc.txt`, { data: { content: 'before\n\x1b]52;c;c3RvbGVu\x07after\n' } });
  await page.goto('/');
  await page.getByText('Term keys').first().click();
  await openTerminal(page);
  const copied = () => page.evaluate(() => (window as unknown as { copied: string[] }).copied);

  await type(page, 'echo copy-me');
  const line = screen(page).locator('> div').filter({ hasText: /^copy-me/ }).first();
  await expect(line).toBeVisible();
  const at = (await line.boundingBox())!;
  await page.mouse.click(at.x + 12, at.y + at.height / 2, { clickCount: 3 });
  await page.keyboard.press('Control+c');
  await expect.poll(async () => (await copied()).map((t) => t.trim())).toEqual(['copy-me']);

  // With nothing selected it is the shell's.
  await type(page, LONG);
  if (WIN) await expect(screen(page)).toContainText('127.0.0.1:');
  else await page.waitForTimeout(500);
  await page.keyboard.press('Control+c');
  await expect(screen(page)).toContainText('^C');
  await type(page, 'echo after-stop');
  await expect(screen(page).locator('> div').filter({ hasText: /^after-stop/ })).toHaveCount(1);
  expect(await copied()).toHaveLength(1);

  const paste = (text: string) =>
    page.evaluate((text) => {
      const data = new DataTransfer();
      data.setData('text/plain', text);
      document.activeElement!.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
    }, text);
  // sh gets both lines before it answers the first: the second answer is
  // right after its prompt.
  const pasted = (what: string) => screen(page).locator('> div').filter({ hasText: new RegExp(`^(\\$ )?${what}`) });
  await paste('echo line-1\necho line-2\n');
  const ask = page.getByRole('dialog', { name: 'Paste 2 lines?' });
  await expect(ask).toContainText('echo line-2');
  await ask.getByRole('button', { name: 'Cancel' }).click();
  await page.waitForTimeout(300);
  await expect(pasted('line-1')).toHaveCount(0);
  await paste('echo line-1\necho line-2\n');
  await ask.getByRole('button', { name: 'Paste' }).click();
  await expect(pasted('line-1')).toHaveCount(1);
  await expect(pasted('line-2')).toHaveCount(1);
  // One line needs no question.
  await paste('echo single');
  await page.keyboard.press('Enter');
  await expect(pasted('single')).toHaveCount(1);

  await type(page, WIN ? 'type files\\osc.txt || type osc.txt' : 'cat files/osc.txt || cat osc.txt');
  await expect(pasted('after')).not.toHaveCount(0);
  expect(await copied()).toHaveLength(1);
});

test('background: the badge, the chip, the tab with its output, Stop', async ({ page, request }) => {
  const id = await chat(request, 'Term background');
  await page.goto('/');
  await page.getByText('Term background').first().click();
  const command = WIN ? 'Set-Content made.txt x; Write-Output ready-now; Start-Sleep 120' : 'echo x > made.txt; echo ready-now; sleep 120';
  // A small model writes the word: the card must say it all the same.
  await page.locator('main textarea').fill(`CALLTOOL run_command ${JSON.stringify({ command, background: 'true' })}`);
  await page.keyboard.press('Enter');
  await expect(page.getByText('Keeps running in the background')).toBeVisible();
  await expect(page.getByText(/can't be undone/)).toBeVisible();
  await expect(page.getByTestId('running-chip')).toHaveCount(0);
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  const chip = page.getByTestId('running-chip');
  await expect(chip).toHaveText('1 running');
  await expect(page.getByText(/^Cloud answer to/)).toBeVisible({ timeout: 20_000 });
  // The answer is over, the command isn't: also after a reload, and before
  // its chat is opened.
  await request.put('/api/config', { data: { offline: true } });
  await page.reload();
  await expect(page.getByTitle(/A command that runs in the background can still use the network/)).toBeVisible();
  await request.put('/api/config', { data: { offline: false } });
  await page.getByText('Term background').first().click();
  // What puts files back says that it may write them again.
  const again = 'p1 still runs in this chat and may write files again.';
  await page.getByRole('button', { name: 'Changes', exact: true }).click();
  await expect(page.getByText(again)).toBeVisible();
  await page.getByText('CALLTOOL run_command').first().hover();
  await page.getByTitle(/^Rewind/).first().click();
  await expect(page.getByRole('dialog')).toContainText(again);
  await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();
  await page.locator('main').getByText('run_command').first().click();
  await expect(page.getByTestId('background-line')).toContainText(/p1 · Running · \d+s/);
  await chip.click();
  const view = page.getByTestId('process-view');
  await expect(view).toContainText('ready-now');
  await expect(view.getByTestId('process-state')).toContainText(/^Running/);
  // Read-only, and asking for it started no terminal.
  await expect(panel(page).getByRole('tab')).toHaveCount(1);
  await shot(page, 'background');

  await view.getByRole('button', { name: 'Stop', exact: false }).click();
  await expect(view.getByTestId('process-state')).toContainText('Stopped by the user');
  await expect(chip).toHaveCount(0);
  await expect(page.getByText(again)).toHaveCount(0);
  await expect(page.getByTestId('background-line')).toContainText('Stopped by the user');
  const all = await (await request.get(`/api/sessions/${id}/processes`)).json();
  expect(all.processes.map((p: { state: string }) => p.state)).toEqual(['stopped']);
  await panel(page).getByRole('button', { name: 'Put p1 away' }).click();
  await expect(panel(page).getByRole('tab')).toHaveCount(0);
});

test('terminal: keeping an incognito chat says what it ends', async ({ page, request }) => {
  const made = await (await request.post('/api/sessions', { data: { title: 'Term secret', incognito: true, patch: { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true } } })).json();
  const id: string = made.session.id;
  await page.goto('/');
  const row = page.getByTestId('incognito-row');
  await row.click();
  await openTerminal(page);
  const keep = async () => {
    await row.click({ button: 'right' });
    await page.getByText('Keep this chat').click();
  };
  await keep();
  const ask = page.getByRole('dialog', { name: 'Keep this chat?' });
  await expect(ask).toContainText('Keeping it ends what runs in it: 1 terminal.');
  await ask.getByRole('button', { name: 'Cancel' }).click();
  expect((await (await request.get(`/api/sessions/${id}/terminals`)).json()).terminals).toHaveLength(1);
  await keep();
  await ask.getByRole('button', { name: 'Keep', exact: true }).click();
  await expect(row).toHaveCount(0);
  expect((await (await request.get(`/api/sessions/${id}/terminals`)).json()).terminals).toHaveLength(0);
});

test('terminal: its settings, and a command allowed in the background', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  const nav = page.locator('nav');
  await nav.getByRole('button', { name: 'Terminal', exact: true }).click();
  const shell = page.getByRole('combobox', { name: 'Shell' });
  await expect(shell).toHaveValue(SHELL);
  await expect(shell.locator('option').first()).toHaveText(/^Automatic \(.+\)$/);
  await shot(page, 'terminal-settings');
  await shell.selectOption('other');
  await page.getByRole('textbox', { name: 'Program' }).fill(WIN ? 'cmd.exe' : '/bin/sh');
  await page.getByRole('textbox', { name: 'Arguments' }).fill(WIN ? '/K\necho two words' : '-i');
  await page.getByRole('button', { name: 'Use this program' }).click();
  const saved = async () => (await (await request.get('/api/config')).json()).terminal.shell;
  await expect.poll(saved).toEqual(WIN ? { command: 'cmd.exe', args: ['/K', 'echo two words'] } : { command: '/bin/sh', args: ['-i'] });
  await shell.selectOption('auto');
  await expect.poll(saved).toBe('auto');

  await nav.getByRole('button', { name: 'Agent', exact: true }).click();
  await expect(page.getByRole('region', { name: 'Background commands' }).getByRole('textbox')).toHaveCount(5);
  await nav.getByRole('button', { name: 'Permissions', exact: true }).click();
  const list = page.getByTestId('always-allowed');
  await list.getByRole('textbox', { name: 'Command start to add' }).fill('npm test');
  await list.getByRole('button', { name: 'Add', exact: true }).click();
  const also = list.getByRole('checkbox', { name: 'npm test also in the background' });
  await expect(also).not.toBeChecked();
  await also.click();
  await expect(also).toBeChecked();
  const entry = async () => (await (await request.get('/api/config')).json()).always_allowed_commands.find((e: { command: string }) => e.command === 'npm test');
  await expect.poll(async () => (await entry()).background).toBe(true);
  await list.getByRole('button', { name: 'Remove' }).last().click();
  await expect(also).toHaveCount(0);
});
