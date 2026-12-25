import { expect, test } from '@playwright/test';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

// Gate (roadmap Phase 3): switching sessions while a turn streams never mixes
// the two conversations, and the finished answer lands in its own session
// exactly once. The mock model thinks for ~3 s, then answers
// "Answer to: <last user message>".

test('switching sessions mid-turn never mixes streams', async ({ page, request }) => {
  // Session B already holds a finished exchange of its own.
  const created = await (await request.post('/api/sessions', { data: { title: 'Other session' } })).json();
  const otherId: string = created.session.id;
  await request.post(`/api/sessions/${otherId}/turns`, { data: { text: 'quiet question', mentions: [] } });
  await expect
    .poll(async () => (await (await request.get(`/api/sessions/${otherId}`)).json()).messages.length, {
      timeout: 20_000,
    })
    .toBe(2);

  // Start a turn in a new session A from the UI.
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('loud question');
  await composer.press('Enter');
  const stop = page.getByTitle('Stop generation (Esc)');
  await expect(stop).toBeVisible();

  // Switch to B while A is still thinking.
  await page.getByText('Other session', { exact: true }).click();
  await expect(page.getByText('Answer to: quiet question')).toBeVisible();
  await expect(stop).toHaveCount(0);
  await expect(page.getByTitle('Send (Enter)')).toBeDisabled(); // engine busy elsewhere

  // Let A finish while B is on screen: nothing of A may appear here.
  await expect(page.getByTitle('Send (Enter)')).toBeEnabled({ timeout: 15_000 });
  await expect(page.getByText('loud question')).toHaveCount(0);
  await expect(page.getByText('Answer to: loud question')).toHaveCount(0);

  // Back to A (auto-titled meanwhile): its answer, exactly once, and none of B's.
  await page.getByText('E2E Title', { exact: true }).click();
  await expect(page.getByText('Answer to: loud question')).toHaveCount(1);
  await expect(page.getByText('Answer to: quiet question')).toHaveCount(0);
});

test('a stop or an interrupt right after sending is not lost', async ({ page, request }) => {
  await page.goto('/');
  const box = page.locator('main textarea');
  const send = page.getByTitle('Send (Enter)');
  // The message takes a moment to arrive: its answer has no id yet. And its
  // model is loaded only then.
  await request.post('/api/engine/unload');
  await page.route('**/api/sessions/*/turns', async (route) => {
    await new Promise((r) => setTimeout(r, 400));
    await route.continue();
  });
  await box.fill('SLOWTYPE stopped early');
  await box.press('Enter');
  await expect(page.getByTitle('Stop generation (Esc)')).toBeVisible();
  await box.press('Escape');
  await expect(send).toBeVisible({ timeout: 4_000 }); // the whole answer takes longer
  await expect(page.getByText('· Stopped by user')).toHaveCount(1);
  await expect(page.getByText('SLOWTYPE stopped early', { exact: true })).toHaveCount(1);

  await box.fill('SLOWTYPE wrong');
  await box.press('Enter');
  await expect(page.getByTitle('Stop generation (Esc)')).toBeVisible();
  await box.fill('better');
  await box.press('Control+Enter');
  await expect(page.getByText('· Stopped by user')).toHaveCount(2, { timeout: 4_000 });
  await expect(page.getByText('better', { exact: true }).first()).toBeVisible();
  await expect(send).toBeVisible({ timeout: 15_000 });
  await page.unroute('**/api/sessions/*/turns');
  const [chat] = (await (await request.get('/api/sessions')).json()).sessions;
  await request.delete(`/api/sessions/${chat.id}`);
});

test('while a turn runs: Enter queues (capped), the queue sends itself, Ctrl+Enter interrupts, Esc stops', async ({ page }) => {
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('first message');
  await composer.press('Enter');
  const busy = page.getByPlaceholder('Enter to queue · Ctrl+Enter to interrupt and send');
  await expect(busy).toBeVisible();

  // Enter queues: a chip, the box clears, the answer keeps going.
  await busy.fill('queued one');
  await busy.press('Enter');
  await expect(page.getByText('queued 1')).toBeVisible();
  await expect(busy).toHaveValue('');
  // The cap is 5: the sixth is refused with a note.
  for (const n of [2, 3, 4, 5]) {
    await busy.fill(`queued ${n} text`);
    await busy.press('Enter');
  }
  await busy.fill('one too many');
  await busy.press('Enter');
  await expect(page.getByText(/Queue full \(5\)/)).toBeVisible();
  await expect(busy).toHaveValue('one too many');
  // Remove four, keep the first one queued.
  for (let k = 0; k < 4; k++) await page.getByTitle('Remove').last().click();
  await busy.fill('');

  // The first answer ends, then the queued message is sent by itself.
  await expect(page.getByText('Answer to: first message')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Answer to: queued one')).toBeVisible({ timeout: 15_000 });

  // Ctrl+Enter interrupts: the running answer stops and the correction goes out.
  await composer.fill('long question');
  await composer.press('Enter');
  await expect(busy).toBeVisible();
  await busy.fill('actually, a correction');
  await busy.press('Control+Enter');
  await expect(page.getByText('· Stopped by user').first()).toBeVisible({ timeout: 10_000 });
  // The stopped question had no answer, so the model gets it and the
  // correction as one message (roles alternate, Phase 7.7): the mock
  // echoes both, the correction as its own paragraph.
  await expect(page.getByText('Answer to: long question')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('actually, a correction', { exact: true })).toHaveCount(2);

  // Up arrow in an empty box recalls the last message; Esc only stops.
  await composer.press('ArrowUp');
  await expect(composer).toHaveValue('actually, a correction');
  await composer.press('Enter');
  await expect(busy).toBeVisible();
  await busy.press('Escape');
  await expect(page.getByTitle('Send (Enter)')).toBeVisible({ timeout: 10_000 });
  await expect(page.getByText(/Stream interrupted/)).toHaveCount(0);
});

test('a message sent while Orchid is still loading goes out once it is ready', async ({ page }) => {
  let loaded = () => {};
  const gate = new Promise<void>((r) => (loaded = r));
  await page.route('**/api/bootstrap', async (route) => {
    await gate;
    await route.continue();
  });
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('early bird');
  await composer.press('Enter');
  await expect(composer).toHaveValue('early bird');
  loaded();
  await expect(page.getByText('Answer to: early bird')).toBeVisible({ timeout: 15_000 });
  await expect(composer).toHaveValue('');
});

test('a question card is answered with the keyboard and the mouse, or skipped', async ({ page }) => {
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('ASKME please');
  await composer.press('Enter');
  const card = page.getByRole('group', { name: 'Questions from the model' });
  await expect(card).toBeVisible({ timeout: 15_000 });
  const send = card.getByRole('button', { name: 'Send' });
  await expect(send).toBeDisabled();
  // Keys pick the option of the question with the focus.
  await card.getByRole('radio', { name: /Axum/ }).focus();
  await page.keyboard.press('2');
  await expect(card.getByRole('radio', { name: /FastAPI/ })).toBeChecked();
  await card.getByRole('checkbox', { name: 'Logs' }).click();
  await card.getByLabel('Other answer for Extras').fill('tracing');
  await send.click();
  await expect(page.getByText('Noted. The user answered: | Framework: FastAPI | Extras: Logs; (in their own words) tracing')).toBeVisible({ timeout: 15_000 });
  await expect(card).toHaveCount(0);
  await expect(page.getByText('Questions · answered')).toBeVisible();

  await composer.fill('ASKME again');
  await composer.press('Enter');
  await expect(card).toBeVisible({ timeout: 15_000 });
  await card.getByRole('button', { name: 'Skip' }).click();
  await expect(page.getByText(/^Noted\. The user skipped/)).toBeVisible({ timeout: 15_000 });
});

test('skills: Settings lists, switches off and makes one; /name loads it', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.getByRole('button', { name: 'Skills', exact: true }).click();
  await expect(page.getByText('Answers in the demo way.')).toBeVisible();
  await page.getByLabel('New skill name').fill('my-notes');
  await page.getByRole('button', { name: 'New skill' }).click();
  const editor = page.getByLabel('SKILL.md');
  await expect(editor).toHaveValue(/name: my-notes/);
  await editor.fill('---\nname: my-notes\n---\nNo description.');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('alert')).toContainText('description');
  await page.getByRole('button', { name: 'Back' }).click();
  await page.getByLabel('Use my-notes').uncheck();
  await expect.poll(async () => (await (await request.get('/api/config')).json()).skills_off).toEqual(['my-notes']);
  await page.keyboard.press('Escape');

  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('/demo');
  await expect(page.getByText('Answers in the demo way.')).toBeVisible();
  await expect(page.getByRole('button', { name: /^\/my-notes/ })).toHaveCount(0);
  await composer.fill('/demo-skill tell me something');
  await composer.press('Enter');
  // The model got the skill's text before the message.
  await expect(page.getByText(/SAY-DEMO when used/)).toBeVisible({ timeout: 15_000 });
  // After the message, the line that says to follow it; it also ends the answer.
  await expect(page.getByText(/tell me something[\s\S]*following the skill demo-skill, every step of it, to the last one\./)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('/demo-skill', { exact: true })).toBeVisible();
  const sent = await (await request.get('/api/sessions')).json();
  const id = sent.sessions[0].id;
  const detail = await (await request.get(`/api/sessions/${id}`)).json();
  expect(detail.messages[0].mentions).toContain('skill:demo-skill');
});

test('a looping answer is stopped, collapsed, and can be retried', async ({ page }) => {
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('LOOP please');
  await composer.press('Enter');

  await expect(page.getByText('Stopped: the model was repeating itself')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/⟳ repeated ×\d+/)).toBeVisible();
  // The repeated tail is collapsed to one copy.
  await expect(page.getByText('Hi is a greeting.', { exact: false })).toHaveCount(1);

  await page.getByRole('button', { name: 'Retry with stronger anti-repetition' }).click();
  await expect(page.getByText('Answer to: LOOP please')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText('Stopped: the model was repeating itself')).toHaveCount(0);
  await expect(page.getByText('LOOP please', { exact: true })).toHaveCount(1);
});

test('a cloud chat asks once, shows the Cloud pill and answers', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Cloud chat', model_id: 'mockcloud-m' } })).json();
  expect(created.session.model.provider).toBe('mockcloud');

  await page.goto('/');
  await page.getByText('Cloud chat', { exact: true }).click();
  await expect(page.getByText('Cloud · Mock Cloud')).toBeVisible();
  // The power button is greyed, unless the local engine still holds VRAM
  // from an earlier chat; then it stays live to unload it (spec 07-ui §3).
  const power = page.getByTitle(/Cloud model — nothing to load|Unload local engine/);
  if ((await power.getAttribute('title'))?.startsWith('Cloud model')) await expect(power).toBeDisabled();
  else await expect(power).toBeEnabled();
  await expect(page.getByText('CLOUD', { exact: true })).toBeVisible();

  // Never the browser's own dialog: Orchid's in-app one.
  page.on('dialog', () => {
    throw new Error('a native browser dialog appeared');
  });
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('first cloud question');
  await composer.press('Enter');
  const ask = page.getByRole('dialog', { name: 'Send this chat to Mock Cloud?' });
  await expect(ask).toBeVisible();
  await ask.getByRole('button', { name: 'Send' }).click();
  await expect(page.getByText('Cloud answer to: first cloud question')).toBeVisible({ timeout: 15_000 });

  await composer.fill('second cloud question');
  await composer.press('Enter');
  await expect(page.getByText('Cloud answer to: second cloud question')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole('dialog')).toHaveCount(0);
});

test('workspace: a turn writes a file, Changes shows and undoes it, tasks and search work', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Workspace chat' } })).json();
  const id: string = created.session.id;
  await request.put(`/api/sessions/${id}/files/note.txt`, { data: { content: 'original\n' } });

  await page.goto('/');
  await page.getByText('Workspace chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('WRITE the note');
  await composer.press('Enter');
  // files_write is "ask" by default: approve in the card.
  await page.getByRole('button', { name: /^Approve/ }).first().click({ timeout: 15_000 });
  await expect(page.getByText('Tool step finished.')).toBeVisible({ timeout: 15_000 });
  expect((await (await request.get(`/api/sessions/${id}/files/note.txt?raw=true`)).text())).toBe('written by the model\n');

  await page.getByRole('button', { name: 'Changes', exact: true }).click();
  await page.getByText(/1 file\(s\)/).click();
  await expect(page.getByText('+written by the model')).toBeVisible();
  await expect(page.getByText('-original')).toBeVisible();
  // Split view (F4): old and new side by side; the choice is remembered.
  await page.getByRole('button', { name: 'split', exact: true }).click();
  const split = page.getByTestId('split-diff');
  await expect(split.getByText('original', { exact: true })).toBeVisible();
  await expect(split.getByText('written by the model', { exact: true })).toBeVisible();
  expect(await page.evaluate(() => localStorage.getItem('orchid.diffMode'))).toBe('split');
  // Undo asks nothing; the banner offers Redo, which puts the turn back.
  await page.getByRole('button', { name: /Undo turn/ }).click();
  await expect(page.getByRole('status').getByText('Undone · 1 file')).toBeVisible();
  await expect
    .poll(async () => (await request.get(`/api/sessions/${id}/files/note.txt?raw=true`)).text())
    .toBe('original\n');
  await page.getByRole('status').getByRole('button', { name: 'Redo' }).click();
  await expect
    .poll(async () => (await request.get(`/api/sessions/${id}/files/note.txt?raw=true`)).text())
    .toBe('written by the model\n');
  await page.getByRole('button', { name: /Undo turn/ }).click();
  await expect
    .poll(async () => (await request.get(`/api/sessions/${id}/files/note.txt?raw=true`)).text())
    .toBe('original\n');
  await page.evaluate(() => localStorage.removeItem('orchid.diffMode'));

  await composer.fill('TASKS please');
  await composer.press('Enter');
  await expect(page.getByText('Tool step finished.').nth(1)).toBeVisible({ timeout: 15_000 });
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(page.getByText('Do the work', { exact: true })).toBeVisible();
  // "Do the work" is still in progress, so Orchid nudged the model once
  // (05-agent §1 item 8); wait for that round to finish.
  await expect(page.getByText(/Answer to: Your task list still has open items.*say so in one line\./)).toBeVisible({ timeout: 20_000 });

  await page.getByPlaceholder('Search chats (Ctrl+F)').fill('TASKS please');
  await expect(page.locator('aside').getByText('Workspace chat')).toBeVisible();
});

test('a delegated sub-agent shows as a card with its answer and transcript', async ({ page, request }) => {
  await request.post('/api/sessions', { data: { title: 'Delegation chat' } });
  await page.goto('/');
  await page.getByText('Delegation chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('DELEGATE this');
  await composer.press('Enter');
  // agents is "ask" by default: the card says it runs on the local engine.
  await expect(page.getByText('Runs on the local engine.').first()).toBeVisible({ timeout: 15_000 });
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  // Unfolded while it runs, folded once done; a click opens it again.
  const card = page.getByRole('button', { name: /Sub-agent/ });
  await expect(card).toHaveAttribute('aria-expanded', 'true', { timeout: 15_000 });
  await expect(page.getByText('Tool step finished.')).toBeVisible({ timeout: 15_000 });
  await expect(card).toHaveAttribute('aria-expanded', 'false');
  // The saved answer takes the live one's place first, with a folded card.
  await expect(page.getByTitle('Regenerate response')).toBeVisible();
  await card.click();
  await expect(page.getByText('Sub answer to: List three orchid colors.').first()).toBeVisible();
  await page.getByRole('button', { name: 'Transcript' }).click();
  await expect(page.locator('pre').getByText('Sub answer to: List three orchid colors.')).toBeVisible();

  // Opened again later, the finished card is folded.
  await page.reload();
  await page.getByText('Delegation chat', { exact: true }).click();
  await expect(card).toHaveAttribute('aria-expanded', 'false');
  await expect(page.getByRole('button', { name: 'Transcript' })).toHaveCount(0);
});

test('a review card names the changes it sends, and so does the sub-agent card', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Review chat' } })).json();
  await request.patch(`/api/sessions/${created.session.id}`, { data: { permissions: { files_write: 'auto', agents: 'ask' } } });
  await page.goto('/');
  await page.getByText('Review chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('REVIEWME');
  await composer.press('Enter');
  const sent = page.getByTestId('sent-changes');
  await expect(sent).toContainText('Changes since your last message · 1 file', { timeout: 15_000 });
  await expect(sent).toContainText('files/reviewed.txt');
  await expect(sent).toContainText('+2 −0');
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(page.getByText('Tool step finished.')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByTitle('Regenerate response')).toBeVisible(); // saved

  // Also in a chat opened later.
  await page.reload();
  await page.getByText('Review chat', { exact: true }).click();
  await page.getByRole('button', { name: /Sub-agent/ }).click();
  await expect(page.getByTestId('agent-changes')).toContainText('files/reviewed.txt');
});

test('the preferred reviewer is picked in Settings and survives a reload', async ({ page, request }) => {
  const openAgent = async () => {
    await page.goto('/');
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Agent', exact: true }).click();
  };
  await openAgent();
  const pick = page.getByLabel('Preferred reviewer');
  await expect(pick).toHaveValue('');
  await pick.selectOption({ label: 'E2E Mock' });
  const saved = async () => (await (await request.get('/api/config')).json()).reviewer_model_id;
  await expect.poll(saved).toBe('e2e');
  await openAgent();
  await expect(pick).toHaveValue('e2e');
  await pick.selectOption({ label: 'The model picks' });
  await expect.poll(saved).toBe('');
});

test('a skill that comes with Orchid: labelled, edited and restored', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.getByRole('button', { name: 'Skills', exact: true }).click();
  await expect(page.getByText('Comes with Orchid', { exact: true })).toBeVisible();
  await expect(page.getByText(/32K or more is the practical minimum/)).toBeVisible();
  await page.getByRole('button', { name: 'review-loop', exact: true }).click();
  const editor = page.getByLabel('SKILL.md');
  await expect(editor).toHaveValue(/name: review-loop/);
  const shipped = await editor.inputValue();
  const restore = page.getByRole('button', { name: 'Restore shipped version' });
  await expect(restore).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Remove', exact: true })).toHaveCount(0);
  await editor.fill(`${shipped}\nMy own step.\n`);
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await restore.click();
  await page.getByRole('button', { name: 'Restore', exact: true }).click();
  await expect(editor).toHaveValue(shipped);
  await expect(restore).toHaveCount(0);
});

test('model picker fits a small window and drills down into a searchable list', async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 620 });
  await page.goto('/');
  await page.getByRole('button', { name: /E2E Mock/ }).click();
  const panel = page.locator('.popover-panel');
  await expect(panel).toBeVisible();
  const box = (await panel.boundingBox())!;
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.y + box.height).toBeLessThanOrEqual(620);

  await page.getByTitle('Change model').click();
  const search = page.getByPlaceholder('Search models');
  await expect(search).toBeFocused();
  await expect(panel.getByText('Local', { exact: true })).toBeVisible();
  await expect(panel.getByText('Mock Cloud', { exact: true })).toBeVisible();
  await search.fill('cloud');
  await expect(panel.getByText('E2E Mock', { exact: true })).toHaveCount(0);
  await search.press('Enter');
  // Picking returns to the main view with the new model.
  await expect(page.getByTitle('Change model')).toContainText('Mock Cloud Model');
  await page.getByTitle('Change model').click();
  await page.getByPlaceholder('Search models').press('Escape');
  await expect(page.getByTitle('Change model')).toBeVisible();
});

test('panels resize by dragging, remember it, and an HTML preview maximizes', async ({ page, request }) => {
  await page.setViewportSize({ width: 1400, height: 820 });
  const created = await (await request.post('/api/sessions', { data: { title: 'Preview chat' } })).json();
  const id: string = created.session.id;
  await request.put(`/api/sessions/${id}/files/page.html`, { data: { content: '<h1>Hello preview</h1>' } });
  await page.goto('/');
  await page.getByText('Preview chat', { exact: true }).click();

  // Drag the right panel's edge 200 px to the left: it gets wider and stays so.
  const panel = page.locator('aside').last();
  const before = (await panel.boundingBox())!.width;
  const handle = page.getByRole('separator', { name: 'Resize panel' });
  const hb = (await handle.boundingBox())!;
  await page.mouse.move(hb.x + hb.width / 2, hb.y + 200);
  await page.mouse.down();
  await page.mouse.move(hb.x - 200, hb.y + 200, { steps: 5 });
  await page.mouse.up();
  const after = (await panel.boundingBox())!.width;
  expect(after).toBeGreaterThan(before + 150);
  await page.reload();
  await page.getByText('Preview chat', { exact: true }).click();
  expect((await page.locator('aside').last().boundingBox())!.width).toBeCloseTo(after, -1);
  await page.getByRole('separator', { name: 'Resize panel' }).dblclick();
  expect((await page.locator('aside').last().boundingBox())!.width).toBeCloseTo(before, -1);

  // Open the HTML file and maximize it; Esc restores.
  await page.locator('aside').last().getByText('page.html').first().click();
  // The sandboxed preview has an opaque origin: check what it renders.
  await expect(page.locator('iframe')).toHaveAttribute('srcdoc', /Hello preview/);
  await expect(page.getByTitle('Open in your default browser')).toBeVisible();
  await page.getByTitle('Full view').click();
  expect((await page.locator('aside').last().boundingBox())!.width).toBeGreaterThan(1300);
  await page.keyboard.press('Escape');
  expect((await page.locator('aside').last().boundingBox())!.width).toBeLessThan(1000);
});

test('settings: sections, search, models validation, Esc', async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 680 });
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  for (const s of ['General', 'Models', 'Providers', 'Profile', 'Engine', 'Permissions', 'Shortcuts', 'About']) {
    await expect(page.locator('nav').getByRole('button', { name: s, exact: true })).toBeVisible();
  }
  // No stale names anywhere.
  await expect(page.getByText(/global\.md|memory\.md|Remote \(v2\)/)).toHaveCount(0);

  const search = page.getByPlaceholder('Search settings');
  await search.fill('spill');
  await expect(page.getByText('Engine', { exact: true }).last()).toBeVisible();
  await expect(page.getByText('The local llama-server. Cloud models don’t use it.').or(page.getByText("The local llama-server. Cloud models don't use it."))).toBeVisible();
  await search.fill('gemini');
  await expect(page.getByRole('button', { name: 'Add provider' })).toBeVisible();
  await search.fill('');

  await page.locator('nav').getByRole('button', { name: 'Models', exact: true }).click();
  await page.getByRole('button', { name: 'E2E Mock', exact: true }).click();
  const name = page.getByLabel('Name');
  await name.fill('');
  await expect(page.getByText('Needs a name')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Save models' })).toBeDisabled();
  await name.fill('E2E Mock');
  await expect(page.getByRole('button', { name: 'Save models' })).toBeDisabled(); // nothing changed

  await page.keyboard.press('Escape');
  await expect(page.getByPlaceholder('Search settings')).toHaveCount(0);
});

test('palette, pins, find, zoom and the shortcut list', async ({ page, request }) => {
  await request.post('/api/sessions', { data: { title: 'Palette target' } });
  await page.goto('/');
  // The shortcuts listen once the app has rendered (WebKit was quicker to the key).
  await expect(page.getByPlaceholder('Ask anything, @ to mention, / for commands')).toBeVisible();

  // Ctrl+K: search a chat and open it, once the chats are loaded.
  await expect(page.locator('aside').first().getByText('Palette target', { exact: true })).toBeVisible();
  await page.keyboard.press('Control+k');
  const palette = page.getByPlaceholder('Search chats, actions, settings, models');
  await palette.fill('palette target');
  await palette.press('Enter');
  await expect(page.locator('header').getByText('Palette target')).toBeVisible();

  // Right-click → Pin: the chat moves into a Pinned group.
  await page.locator('aside').first().getByText('Palette target', { exact: true }).click({ button: 'right' });
  await page.getByRole('menu').getByText('Pin to top').click();
  await expect(page.locator('aside').first().getByText('Pinned', { exact: true })).toBeVisible();

  // Ctrl+Shift+F opens find; Ctrl+= zooms and Ctrl+0 resets.
  await page.keyboard.press('Control+Shift+F');
  await expect(page.getByPlaceholder('Find in chat')).toBeVisible();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Control+=');
  expect(await page.evaluate(() => (document.documentElement.style as CSSStyleDeclaration & { zoom: string }).zoom)).toBe('1.1');
  await page.keyboard.press('Control+0');
  expect(await page.evaluate(() => (document.documentElement.style as CSSStyleDeclaration & { zoom: string }).zoom)).toBe('1');

  // Ctrl+/ opens the shortcut list.
  await page.keyboard.press('Control+/');
  await expect(page.getByText('Interrupt the answer and send now')).toBeVisible();
  await page.keyboard.press('Escape');
});

test('one status line: phase, timer and counts, then "Thought for"', async ({ page, browserName }) => {
  // WebKit (advisory in CI) finished the answer without the live phases ever
  // matching: likely coarser stream delivery. Revisit with Safari at hand.
  test.fixme(browserName === 'webkit', 'live phases not verified on WebKit yet');
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('status line please SLOWTYPE');
  await composer.press('Enter');
  const live = page.getByTestId('live-status');
  await expect(live).toHaveText(/^· Thinking · \d+s · \d+ \/ 2,048 tks$/, { timeout: 10_000 });
  await expect(live).toHaveText(/^· Writing · \d+s · \d+ \/ [\d,]+ tks$/, { timeout: 10_000 });
  await expect(page.getByText(/to write slowly/)).toBeVisible({ timeout: 15_000 });
  await expect(live).toHaveCount(0, { timeout: 10_000 });
  await expect(page.getByText(/^Thought for \d+\.\ds$/).last()).toBeVisible();
});

test('a cloud model that streams no reasoning still shows a live line', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Cloud wait chat', model_id: 'mockcloud-m' } })).json();
  await page.goto('/');
  await page.getByText('Cloud wait chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('CLOUDWAIT please');
  await composer.press('Enter');
  await page.getByRole('dialog').getByRole('button', { name: 'Send' }).click();
  await expect(page.getByTestId('live-status')).toHaveText(/^· \d+s$/, { timeout: 10_000 });
  await expect(page.getByText('Cloud answer to: CLOUDWAIT please')).toBeVisible({ timeout: 15_000 });
  expect(created.session.id).toBeTruthy();
});

test('context presets follow the model: local 4K–128K, cloud up to its window', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /E2E Mock/ }).click();
  const panel = page.locator('.popover-panel');
  await expect(panel.getByRole('button', { name: '128K', exact: true })).toBeVisible();
  await expect(panel.getByText('larger can write slower on a full GPU')).toBeVisible();
  await page.getByTitle('Change model').click();
  await page.getByPlaceholder('Search models').fill('cloud');
  await page.getByPlaceholder('Search models').press('Enter');
  await expect(panel.getByText('up to 1,048,576 · set by the provider')).toBeVisible();
  await expect(panel.getByRole('button', { name: '1M', exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: '512K', exact: true })).toBeVisible();
  const ctx = panel.getByLabel('Context window');
  await expect(ctx).toHaveValue('1048576');
  // Esc gives back the value from before typing, and keeps the panel open.
  await ctx.fill('4096');
  await ctx.press('Escape');
  await expect(ctx).toHaveValue('1048576');
  await ctx.fill('8192');
  await ctx.press('Enter');
  await expect(ctx).toHaveValue('8192');
});

test('the effort picker shows only what the model accepts', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /E2E Mock/ }).click();
  const panel = page.locator('.popover-panel');
  for (const name of ['Off', 'Low', 'Med', 'High']) await expect(panel.getByRole('button', { name, exact: true })).toBeVisible();
  await page.getByTitle('Change model').click();
  await page.getByPlaceholder('Search models').fill('kimi');
  await page.getByPlaceholder('Search models').press('Enter');
  for (const name of ['Low', 'High', 'Max']) await expect(panel.getByRole('button', { name, exact: true })).toBeVisible();
  for (const name of ['Off', 'Med']) await expect(panel.getByRole('button', { name, exact: true })).toHaveCount(0);
});

test('files: right-click renames in place and moves to the Recycle Bin', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Files menu chat' } })).json();
  const id: string = created.session.id;
  await request.put(`/api/sessions/${id}/files/draft.md`, { data: { content: '# draft\n' } });
  await page.goto('/');
  await page.getByText('Files menu chat', { exact: true }).click();
  const panel = page.locator('aside').last();

  await panel.getByText('draft.md', { exact: true }).first().click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Rename' }).click();
  const box = page.getByRole('textbox', { name: 'New name' });
  await expect(box).toBeFocused();
  await box.press('Control+a');
  await box.fill('final.md');
  await box.press('Enter');
  await expect(panel.getByText('final.md', { exact: true }).first()).toBeVisible();
  expect((await request.get(`/api/sessions/${id}/files/final.md?raw=true`)).status()).toBe(200);

  await panel.getByText('final.md', { exact: true }).first().click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Move to Recycle Bin…' }).click();
  await page.getByRole('dialog', { name: 'Move files/final.md to the Recycle Bin?' }).getByRole('button', { name: 'Move to Recycle Bin' }).click();
  await expect(panel.getByText('files/ is empty')).toBeVisible();
});

test('tasks reorder by drag and by Alt+arrows; in-progress pulses', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Tasks order chat' } })).json();
  const id: string = created.session.id;
  await request.put(`/api/sessions/${id}/tasks`, {
    data: { items: ['First', 'Second', 'Third'].map((text, i) => ({ id: '', text, status: i === 1 ? 'in_progress' : 'pending' })) },
  });
  const order = async () => ((await (await request.get(`/api/sessions/${id}/tasks`)).json()).items as { text: string }[]).map((t) => t.text);
  await page.goto('/');
  await page.getByText('Tasks order chat', { exact: true }).click();
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  const rows = page.getByTestId('task-row');
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1).locator('.animate-subtle-pulse')).toHaveCount(1);

  // Drag "Third" onto the top half of "First": it becomes first.
  const first = (await rows.nth(0).boundingBox())!;
  await rows.nth(2).dragTo(rows.nth(0), { targetPosition: { x: 20, y: 2 } });
  await expect.poll(order).toEqual(['Third', 'First', 'Second']);
  expect(first.height).toBeGreaterThan(0);

  // Alt+↓ on the first row moves it down one.
  await rows.nth(0).focus();
  await page.keyboard.press('Alt+ArrowDown');
  await expect.poll(order).toEqual(['First', 'Third', 'Second']);
});

test('engine & device: engines are listed, the device choice sticks, the guide opens', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Engine', exact: true }).click();
  await expect(page.getByTestId('engine-selected')).toHaveText('Next load uses custom · Vulkan0');
  await expect(page.getByText('build 4242 · Vulkan0')).toBeVisible();
  await page.getByLabel('Device').selectOption('cpu');
  await expect(page.getByTestId('engine-selected')).toHaveText('Next load uses custom · cpu');
  expect((await (await request.get('/api/config')).json()).engine_device).toBe('cpu');
  await page.getByText('Which download?').click();
  await expect(page.getByText('No GPU / CPU only')).toBeVisible();
  await page.getByLabel('Device').selectOption('auto');
  await expect(page.getByTestId('engine-selected')).toHaveText('Next load uses custom · Vulkan0');
});

test('a narrow composer keeps the send button inside its box', async ({ page }) => {
  // Both side panels open and wide: the composer card is ~390 px while the
  // window is still 1100 px, so viewport breakpoints never kick in.
  await page.setViewportSize({ width: 1100, height: 700 });
  await page.goto('/');
  await page.evaluate(() => {
    localStorage.setItem('orchid.width.drawer', '420');
    localStorage.setItem('orchid.width.sidebar', '260');
  });
  await page.reload();
  if (!(await page.getByRole('button', { name: 'Files', exact: true }).isVisible())) {
    await page.getByTitle('Toggle Artifacts & Memory Drawer (Ctrl+\\)').click();
  }
  const send = page.getByTitle('Send (Enter)');
  const card = send.locator('xpath=ancestor::div[contains(@class, "rounded-2xl")][1]');
  await expect(send).toBeVisible();
  const s = (await send.boundingBox())!;
  const c = (await card.boundingBox())!;
  expect(c.width).toBeLessThan(420);
  expect(s.x + s.width).toBeLessThanOrEqual(c.x + c.width);
  await page.evaluate(() => {
    localStorage.removeItem('orchid.width.drawer');
    localStorage.removeItem('orchid.width.sidebar');
  });
});

test('user messages render Markdown and math, but prices stay prices', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Markdown chat' } })).json();
  const id: string = created.session.id;
  await request.post(`/api/sessions/${id}/turns`, { data: { text: '**bold** costs $50 and $80, while $x^2$ is math', mentions: [] } });
  await expect
    .poll(async () => (await (await request.get(`/api/sessions/${id}`)).json()).messages.length, { timeout: 15_000 })
    .toBe(2);
  await page.goto('/');
  await page.getByPlaceholder('Search chats (Ctrl+F)').fill('Markdown chat');
  await page.getByRole('button', { name: /^Markdown chat/ }).click(); // the result, not the row it replaces
  const bubble = page.locator('div.rounded-tr-sm').filter({ hasText: 'costs' });
  await expect(bubble.locator('strong')).toHaveText('bold');
  await expect(bubble).toContainText('$50 and $80');
  await expect(bubble.locator('.katex')).toHaveCount(1);
});

test("in Orchid's window the browser's right-click menu and reload/print keys stay out", async ({ page }) => {
  // Look like the desktop window (WebView2 exposes window.chrome.webview).
  await page.addInitScript(() => {
    const w = window as unknown as { chrome?: Record<string, unknown> };
    w.chrome = { ...(w.chrome || {}), webview: {} };
  });
  await page.goto('/');
  await expect(page.getByPlaceholder('Ask anything, @ to mention, / for commands')).toBeVisible();
  const prevented = (selector: string, type: 'contextmenu' | 'keydown', init: Record<string, unknown> = {}) =>
    page.evaluate(
      ([sel, t, i]) => {
        const el = document.querySelector(sel as string) as HTMLElement;
        const ev = t === 'contextmenu' ? new MouseEvent('contextmenu', { bubbles: true, cancelable: true }) : new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...(i as object) });
        el.dispatchEvent(ev);
        return ev.defaultPrevented;
      },
      [selector, type, init] as const
    );
  expect(await prevented('main', 'contextmenu')).toBe(true);
  expect(await prevented('textarea', 'contextmenu')).toBe(false);
  expect(await prevented('main', 'keydown', { key: 'F5' })).toBe(true);
  expect(await prevented('main', 'keydown', { key: 'r', ctrlKey: true })).toBe(true);
  expect(await prevented('main', 'keydown', { key: 'p', ctrlKey: true })).toBe(true);
  expect(await prevented('main', 'keydown', { key: 'k', ctrlKey: true })).toBe(true);
});

test('agent settings: shipped values, save, inline range error, reset, no-limit warning', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Agent', exact: true }).click();

  const rounds = page.getByLabel('Tool rounds per turn', { exact: true });
  await expect(rounds).toHaveValue('40');
  await expect(page.getByText('1–200, or 0 (no limit); default 40.')).toBeVisible();

  // Out of range: shown at the field, nothing saved.
  await rounds.fill('500');
  await rounds.press('Enter');
  await expect(page.getByRole('alert')).toHaveText('Out of range: 1–200, or 0 (no limit)');
  expect((await (await request.get('/api/config')).json()).limits.max_tool_rounds).toBe(40);

  // A valid value saves; Reset brings back the shipped one.
  await rounds.fill('30');
  await rounds.press('Enter');
  await expect.poll(async () => (await (await request.get('/api/config')).json()).limits.max_tool_rounds).toBe(30);
  await page.getByRole('button', { name: 'Reset Tool rounds per turn to default' }).click();
  await expect(rounds).toHaveValue('40');
  await expect.poll(async () => (await (await request.get('/api/config')).json()).limits.max_tool_rounds).toBe(40);

  // No limit + loop guard off: the warning says what that means; then undo both.
  await rounds.fill('0');
  await rounds.press('Enter');
  await page.getByLabel('Stop repeating answers').uncheck();
  await expect(page.getByRole('note')).toContainText('runs until the model stops on its own or you press Stop');
  await expect.poll(async () => (await (await request.get('/api/config')).json()).guards.loop_guard).toBe(false);
  await page.getByLabel('Stop repeating answers').check();
  await page.getByRole('button', { name: 'Reset Tool rounds per turn to default' }).click();
  await expect(page.getByRole('note')).toHaveCount(0);
});

test('too big for the model: the card says why and Compact & retry recovers', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Big chat' } })).json();
  const id: string = created.session.id;
  const count = async () => (await (await request.get(`/api/sessions/${id}`)).json()).messages.length;
  // Enough turns that there is something to compact, then one that doesn't fit.
  for (const [i, text] of ['one', 'two', 'three', 'four', 'five', 'TOOBIG question'].entries()) {
    await request.post(`/api/sessions/${id}/turns`, { data: { text, mentions: [] } });
    await expect.poll(count, { timeout: 30_000 }).toBe((i + 1) * 2);
  }
  await page.goto('/');
  await page.getByText('Big chat', { exact: true }).click();
  await expect(page.getByText("needs 30123 tokens, but this model's context holds 16384")).toBeVisible();
  await page.getByRole('button', { name: 'Compact & retry' }).click();
  await expect(page.getByText('Answer to: TOOBIG question')).toBeVisible({ timeout: 30_000 });
});

// Phase 7.8 gate (04-inference §1.3, decision 0032): a provider on this PC
// shows "Local (external)" instead of CLOUD, answers with Offline on and
// asks no confirmation; Detect lists it as already added.
test('a provider on this PC: Local (external) badge, works offline, Detect finds it', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'PC box chat', model_id: 'pcbox-m' } })).json();
  expect(created.session.model.provider).toBe('pcbox');
  await request.put('/api/config', { data: { offline: true } });
  try {
    await page.goto('/');
    await page.getByText('PC box chat', { exact: true }).click();
    await expect(page.getByText('Local (external) · PC Box')).toBeVisible();
    await expect(page.getByText('CLOUD', { exact: true })).toHaveCount(0);
    page.on('dialog', () => {
      throw new Error('a native browser dialog appeared');
    });
    const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
    await composer.fill('question for the box');
    await composer.press('Enter');
    await expect(page.getByText('Cloud answer to: question for the box')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole('dialog')).toHaveCount(0);

    // Settings → Providers: the badge, and Detect marks the server as added.
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Providers', exact: true }).click();
    await expect(page.getByText('Local (external)').first()).toBeVisible();
    await page.getByRole('button', { name: 'Detect local servers' }).click();
    await expect(page.getByText('PC Box server')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Added' })).toBeDisabled();
  } finally {
    await request.put('/api/config', { data: { offline: false } });
  }
});

// Phase 7.8 gate (04-inference §2.3, decision 0033): a model that fails to
// load says why in the chat, a fix applies, and Retry tries again.
test('a failed load shows the diagnosis with fixes and Retry', async ({ page, request }) => {
  await request.post('/api/sessions', { data: { title: 'Too big chat', model_id: 'e2e-big' } });
  await page.goto('/');
  await page.getByText('Too big chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('will this fit?');
  await composer.press('Enter');
  const card = page.getByTestId('engine-diagnosis');
  await expect(card).toBeVisible({ timeout: 20_000 });
  await expect(card.getByText('Not enough GPU memory')).toBeVisible();
  await expect(card.getByRole('button', { name: 'Run on CPU' })).toBeVisible();
  await card.getByRole('button', { name: 'Lower the context' }).click();
  await expect(card.getByRole('button', { name: '✓ Lower the context' })).toBeDisabled();
  const models = (await (await request.get('/api/models')).json()).models as Array<{ id: string; default_ctx: number }>;
  expect(models.find((m) => m.id === 'e2e-big')!.default_ctx).toBeLessThan(32768);
  // Retry sends the same message again (and fails again, the mock can't load).
  await card.getByRole('button', { name: 'Retry' }).click();
  await expect(page.getByTestId('engine-diagnosis')).toBeVisible({ timeout: 20_000 });
  await page.getByRole('button', { name: 'Dismiss' }).click();
  await expect(page.getByTestId('engine-diagnosis')).toHaveCount(0);
});

// A fix on the card changes settings on the server: Settings shows it, so
// "Settings → Engine changes it back" is true.
test('a fix applied from the failed-load card shows in Settings', async ({ page, request }) => {
  const { engine_device } = await (await request.get('/api/config')).json();
  await request.post('/api/sessions', { data: { title: 'CPU fix chat', model_id: 'e2e-big' } });
  try {
    await page.goto('/');
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.keyboard.press('Escape');
    await page.getByText('CPU fix chat', { exact: true }).click();
    const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
    await composer.fill('will this fit?');
    await composer.press('Enter');
    const card = page.getByTestId('engine-diagnosis');
    await card.getByRole('button', { name: 'Run on CPU' }).click({ timeout: 20_000 });
    await expect(card.getByRole('button', { name: '✓ Run on CPU' })).toBeDisabled();
    await page.getByRole('button', { name: 'Dismiss' }).click();
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Engine', exact: true }).click();
    await expect(page.getByLabel('Device', { exact: true })).toHaveValue('cpu');
  } finally {
    await request.put('/api/config', { data: { engine_device } });
  }
});

// Opening Settings reloads the config; what is being typed in General stays.
test('settings: a reload keeps unsaved edits, and a list edit survives a change in between', async ({ page, request }) => {
  const config = async () => (await request.get('/api/config')).json();
  const before = await config();
  await page.goto('/');
  await expect(page.getByPlaceholder('Ask anything, @ to mention, / for commands')).toBeVisible();
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route('**/api/config', async (route) => {
    if (route.request().method() === 'GET') await held;
    await route.continue();
  });
  try {
    await request.put('/api/config', { data: { auto_title: !before.auto_title } });
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    const sessions = page.getByLabel('Sessions folder');
    await sessions.fill('D:\\typed');
    const title = page.getByLabel(/Name chats automatically/);
    await expect(title).toBeChecked({ checked: before.auto_title });
    release();
    await expect(title).toBeChecked({ checked: !before.auto_title });
    await expect(sessions).toHaveValue('D:\\typed');
    await page.unroute('**/api/config');

    // An Always allow lands between reading the list and saving it.
    const card = { command: 'git log', folder: '*' };
    let saves = 0;
    await page.route('**/api/config/list', async (route) => {
      if (saves++ === 0) await request.put('/api/config', { data: { always_allowed_commands: [...before.always_allowed_commands, card] } });
      await route.continue();
    });
    await page.locator('nav').getByRole('button', { name: 'Permissions', exact: true }).click();
    const list = page.getByTestId('always-allowed');
    await list.getByLabel('Command start to add').fill('cargo check');
    await list.getByRole('button', { name: 'Add', exact: true }).click();
    await expect.poll(async () => (await config()).always_allowed_commands).toEqual([...before.always_allowed_commands, card, { command: 'cargo check', folder: '*' }]);
    expect(saves).toBe(2);
  } finally {
    release();
    const { auto_title, always_allowed_commands } = before;
    await request.put('/api/config', { data: { auto_title, always_allowed_commands } });
  }
});

// Phase 7.9 gate (04-inference §3.2–3.5, decisions 0034–0035): Settings →
// Models shows the model file's facts and a fit badge; setting Experts on CPU
// makes it Unknown with a note; Benchmark shows its result. The composer
// list has the badge.
test('model fit badge, unknown with own experts on CPU, and benchmark', async ({ page }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Models', exact: true }).click();
  await page.getByRole('button', { name: 'E2E Mock', exact: true }).click();
  const fit = page.getByTestId('model-fit');
  await expect(fit.getByText(/e2e · 4 layers · 2 of 8 experts/)).toBeVisible();
  await expect(fit.getByTestId('fit-badge')).toHaveText('Partly on CPU');
  await expect(fit.getByText(/About: .*experts of \d layers on the CPU/)).toBeVisible();
  await expect(fit.getByRole('button', { name: 'Use' })).toHaveCount(0);
  await page.getByLabel('Experts on CPU').fill('2');
  await page.getByRole('button', { name: 'Save models' }).click();
  await expect(fit.getByTestId('fit-badge')).toHaveText('Fit unknown');
  await expect(fit.getByText(/compute buffer llama\.cpp sizes itself/)).toBeVisible();
  await fit.getByRole('button', { name: 'Benchmark' }).click();
  await expect(fit.getByTestId('benchmark-result')).toContainText('22.6 tok/s', { timeout: 20_000 });

  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: /E2E Mock/ }).click();
  await page.getByTitle('Change model').click();
  await expect(page.locator('.popover-panel').getByTestId('fit-badge').first()).toBeVisible();
});

// Phase 7.10 gate (04-inference §2.4, decision 0036): vision follows the
// model. A local model with a projector loads it always (no chip); turning
// it off for a chat shows VISION OFF, whose × goes back to the model; a
// cloud chat never shows a vision chip; Settings has the model and default.
test('vision follows the model: chips and settings', async ({ page, request }) => {
  const created = await (await request.post('/api/sessions', { data: { title: 'Vision chat' } })).json();
  const id: string = created.session.id;
  await page.goto('/');
  await page.getByText('Vision chat', { exact: true }).click();
  await expect(page.getByText('VISION OFF')).toHaveCount(0);
  await expect(page.getByText('VISION (--mmproj)')).toHaveCount(0);

  await request.patch(`/api/sessions/${id}`, { data: { model: { vision: false } } });
  await page.reload();
  await page.getByText('Vision chat', { exact: true }).click();
  const off = page.getByText('VISION OFF');
  await expect(off).toBeVisible();
  await page.getByTitle("Back to the model's setting (always on)").click();
  await expect(off).toHaveCount(0);
  await expect.poll(async () => (await (await request.get(`/api/sessions/${id}`)).json()).session.model.vision).toBeNull();

  // A cloud chat: no vision chip at all.
  await request.post('/api/sessions', { data: { title: 'Cloud vision chat', model_id: 'mockcloud-m' } });
  await page.getByText('Cloud vision chat', { exact: true }).click();
  await expect(page.getByText(/^VISION/)).toHaveCount(0);

  // Settings: the model's projector mode and the default.
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Models', exact: true }).click();
  await page.getByRole('button', { name: 'E2E Mock', exact: true }).click();
  await expect(page.getByLabel('Projector loads')).toHaveValue('');
  await page.getByRole('button', { name: 'Mock Cloud Model', exact: true }).click();
  await expect(page.getByLabel('Sees images')).toBeVisible();
  await page.locator('nav').getByRole('button', { name: 'Engine', exact: true }).click();
  await expect(page.getByLabel('Vision projector default')).toHaveValue('always');
});

// Phase 7.11 gate (05-agent §5, decision 0038): a command that installs
// software shows the Installs / Network badge on its approval card.
test('an install command is flagged on its approval card', async ({ page, request }) => {
  await request.post('/api/sessions', { data: { title: 'Install chat' } });
  await page.goto('/');
  await page.getByText('Install chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('INSTALLER please');
  await composer.press('Enter');
  await expect(page.getByText('Installs / Network')).toBeVisible({ timeout: 20_000 });
  await page.getByRole('button', { name: 'Reject' }).first().click();
});

// Phase 8.2 gate (05-agent §5, decision 0046): Always allow on a card saves
// the entry (a refused edit says why and the card waits), the next matching
// command runs without a card, and Settings lists, refuses, suggests, moves
// and removes entries.
test('always-allowed commands: from the card and in Settings', async ({ page, request }) => {
  await request.post('/api/sessions', { data: { title: 'Allow chat', patch: { permissions: { shell: 'ask' } } } });
  await page.goto('/');
  await page.getByText('Allow chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('ALLOWME one');
  await composer.press('Enter');
  const row = page.getByTestId('always-allow');
  await expect(row).toBeVisible({ timeout: 20_000 });
  const box = row.getByLabel('Command start to always allow');
  await expect(box).toHaveValue('git version');
  await box.fill('git');
  await row.getByRole('button', { name: 'Always allow' }).click();
  await expect(row.getByRole('alert')).toContainText('alone would allow');
  await box.fill('git version');
  await row.getByRole('button', { name: 'Always allow' }).click();
  await expect(page.getByText('Tool step finished.').last()).toBeVisible({ timeout: 20_000 });

  await composer.fill('ALLOWME two');
  await composer.press('Enter');
  await expect(page.getByTestId('allowed-by').last()).toContainText('git version', { timeout: 20_000 });
  await expect(page.getByTestId('always-allow')).toHaveCount(0);

  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Permissions', exact: true }).click();
  const list = page.getByTestId('always-allowed');
  await expect(list.getByText('git version', { exact: true })).toBeVisible();
  await expect(list.getByLabel('Where git version applies')).toHaveValue('');
  await expect(list.getByText(/Test and build commands run the project's own code/)).toBeVisible();
  await list.getByLabel('Command start to add').fill('python');
  await list.getByRole('button', { name: 'Add', exact: true }).click();
  await expect(list.getByRole('alert')).toContainText('would allow anything');
  await list.getByRole('button', { name: '+ git status' }).click();
  await expect(list.getByText('git status', { exact: true })).toBeVisible();
  await expect(list.getByRole('alert')).toHaveCount(0);
  await list.getByLabel('Where git status applies').selectOption('');
  await expect.poll(async () => (await (await request.get('/api/config')).json()).always_allowed_commands).toContainEqual({ command: 'git status', folder: '' });
  await list.getByText('git version', { exact: true }).locator('..').getByRole('button', { name: 'Remove' }).click();
  await expect(list.getByText('git version', { exact: true })).toHaveCount(0);
});

// Phase 8.5 gate (05-agent §5.1): a private file asks before a cloud model
// sees it, says why and who gets it, and "in this chat" holds for later turns.
test('a private file asks before a cloud model sees it', async ({ page, request }) => {
  const made = await (await request.post('/api/sessions', { data: { title: 'Private chat', patch: { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true, permissions: { files_read: 'auto' } } } })).json();
  await request.post(`/api/sessions/${made.session.id}/files`, { multipart: { file: { name: '.env', mimeType: 'text/plain', buffer: Buffer.from('K=1') } } });
  await page.goto('/');
  await page.getByText('Private chat', { exact: true }).click();
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('PRIVATE one');
  await composer.press('Enter');
  const note = page.getByTestId('private-note');
  await expect(note).toContainText('files/.env is named like a secret', { timeout: 20_000 });
  await expect(note).toContainText('goes to Mock Cloud');
  await expect(page.getByText('Private file', { exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Allow this folder in this chat' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Decline' }).click();
  await expect(page.getByText('Cloud answer to: PRIVATE one')).toBeVisible({ timeout: 20_000 });

  await composer.fill('PRIVATE two');
  await composer.press('Enter');
  await page.getByRole('button', { name: 'Allow in this chat' }).click();
  await expect(page.getByText('Cloud answer to: PRIVATE two')).toBeVisible({ timeout: 20_000 });
  await composer.fill('PRIVATE three');
  await composer.press('Enter');
  await expect(page.getByText('Cloud answer to: PRIVATE three')).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId('private-note')).toHaveCount(0);
});

// Phase 8.5 gate (05-agent §18): hooks from an example, edit, order, a rule
// broken on its field, what a chat shows, and a file changed outside settled
// every way.
test('hooks: make, order, see them work, settle a changed file', async ({ page, request }) => {
  const { edition } = await (await request.get('/api/bootstrap')).json();
  const [file, saved] = [join(edition.home, 'Profile', 'hooks.json'), join(edition.runtime, 'hooks-saved.json')];
  const openHooks = async () => {
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Hooks', exact: true }).click();
  };
  const rows = page.getByTestId('hook-row');
  const form = page.getByTestId('hook-form');
  const field = (name: string) => form.getByLabel(new RegExp(`^${name}`));
  const box = page.getByTestId('hooks-settle');
  const made = await (await request.post('/api/sessions', { data: { title: 'Hooked chat', patch: { model: { model_id: 'mockcloud-m' }, cloud_confirmed: true, permissions: { files_read: 'auto' } } } })).json();
  await request.post(`/api/sessions/${made.session.id}/files`, { multipart: { file: { name: '.env', mimeType: 'text/plain', buffer: Buffer.from('K=1') } } });
  try {
    await page.goto('/');
    await page.getByText('Hooked chat', { exact: true }).click();
    await openHooks();
    await expect(page.getByText('None yet.')).toBeVisible();

    // From an example, on this chat's folder, not everywhere.
    await page.getByLabel('Start from an example').selectOption({ label: 'Close a folder' });
    await expect(field('Name')).toHaveValue('Close a folder');
    await expect(field('Where')).toHaveValue('');
    await field('Which files').fill('*.env, @/secrets/**');
    await expect(form).toContainText('own line');
    await field('Which files').fill('*.env\n@/secrets/**');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toContainText('*.env, @/secrets/**');

    // Each broken rule on its field.
    await page.getByRole('button', { name: 'New hook' }).click();
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(form).toContainText('Give it a name');
    await field('Name').fill('End check');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(form).toContainText('Pick at least one tool');
    await field('When').selectOption('turn_end');
    await field('Command').fill('echo GREEN 2>&1');
    await expect(form).toContainText("Don't redirect errors");
    await field('Command').fill('echo GREEN');
    await field('Which files').fill('src/*.rs');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(form).toContainText('must start with');
    await field('Which files').fill('');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(rows).toHaveCount(2);

    // Order and edit.
    await page.getByRole('button', { name: 'Move End check up' }).click();
    await expect(rows.first()).toContainText('End check');
    await rows.first().getByRole('button', { name: 'Edit' }).click();
    await field('Name').fill('Final check');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(rows.first()).toContainText('Final check');

    // The list changes under an open form: the form keeps what was typed and
    // saves over its own hook, or says that it is gone.
    const list = async () => (await (await request.get('/api/hooks')).json()).hooks;
    const names = async () => (await list()).map((h: { name: string }) => h.name);
    await rows.first().getByRole('button', { name: 'Edit' }).click();
    await field('Name').fill('Last check');
    await page.getByRole('button', { name: 'Move Close a folder up' }).click();
    await expect.poll(names).toEqual(['Close a folder', 'Final check']);
    await expect(field('Name')).toHaveValue('Last check');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(form).toHaveCount(0);
    expect(await names()).toEqual(['Close a folder', 'Last check']);
    await rows.nth(1).getByRole('button', { name: 'Edit' }).click();
    await field('Name').fill('Final check');
    const both = await list();
    await request.put('/api/hooks', { data: { was: both, now: [both[0]] } });
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(rows).toHaveCount(1);
    await expect(field('Name')).toHaveValue('Final check');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(form).toContainText('removed in the meantime');
    await form.getByRole('button', { name: 'Save hook' }).click();
    await expect(rows).toHaveCount(2);
    expect(await names()).toEqual(['Close a folder', 'Final check']);
    await page.getByRole('button', { name: 'Move Final check up' }).click();
    await expect(rows.first()).toContainText('Final check');
    await page.keyboard.press('Escape');

    // The call is stopped before the private-file card; the check at the end
    // is a line of its own.
    const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
    await composer.fill('PRIVATE hooked');
    await composer.press('Enter');
    await expect(page.getByText('Cloud answer to: PRIVATE hooked')).toBeVisible({ timeout: 20_000 });
    const lines = page.getByTestId('hook-lines');
    await expect(lines.filter({ hasText: 'Hook · Close a folder' })).toContainText('blocked');
    await expect(page.getByTestId('private-note')).toHaveCount(0);
    // The saved answer takes the live one's place first, with closed lines.
    await expect(page.getByTitle('Regenerate response')).toBeVisible();
    await lines.getByText(/Hook · Final check/).click();
    await expect(lines.getByText('GREEN')).toBeVisible();

    // Changed outside: the notice leads to the box, and both ways settle it.
    const text = readFileSync(file, 'utf8');
    const weaker = JSON.parse(text);
    weaker.hooks[1].enabled = false;
    writeFileSync(file, JSON.stringify(weaker));
    await composer.fill('PRIVATE again');
    await composer.press('Enter');
    await expect(page.getByText('Cloud answer to: PRIVATE again')).toBeVisible({ timeout: 20_000 });
    await expect(lines.filter({ hasText: 'Hook · Close a folder' })).toHaveCount(2);
    await page.getByTestId('hook-notice').getByRole('button', { name: 'Open Hooks' }).click();
    await expect(box).toContainText('enabled: (nothing) → false');
    await box.getByRole('button', { name: 'Put back the saved ones' }).click();
    await expect(box).toHaveCount(0);
    expect(JSON.parse(readFileSync(file, 'utf8')).hooks[1].enabled).toBeUndefined();
    writeFileSync(file, JSON.stringify(weaker));
    await page.keyboard.press('Escape');
    await openHooks();
    await box.getByRole('button', { name: 'Use the file' }).click();
    await expect(box).toHaveCount(0);
    await expect(rows.nth(1).getByRole('checkbox')).not.toBeChecked();

    // Nothing saved on this PC: everything is shown, nothing can be edited.
    await page.keyboard.press('Escape');
    rmSync(saved);
    writeFileSync(file, JSON.stringify({ hooks: [...weaker.hooks, { name: 'odd', on: 'turn_end', command: 'x' }] }));
    await openHooks();
    await expect(box).toContainText('command: echo GREEN');
    await expect(box).toContainText('"odd" can\'t be used');
    await expect(box.getByRole('button', { name: 'Use the file' })).toBeDisabled();
    await expect(rows).toHaveCount(0);
    await box.getByRole('button', { name: 'Remove them' }).click();
    await expect(page.getByText('None yet.')).toBeVisible();

    // Something that is no hook, and a saved copy that is broken: shown, and
    // there is a way out.
    await page.keyboard.press('Escape');
    writeFileSync(file, '{"hooks":[null]}');
    await openHooks();
    await expect(box).toContainText('is not a hook');
    await page.keyboard.press('Escape');
    writeFileSync(file, '{"hooks":[]}');
    writeFileSync(saved, '{');
    await openHooks();
    await expect(box).toContainText('no tool runs');
    await box.getByRole('button', { name: 'Start without hooks' }).click();
    await expect(page.getByText('None yet.')).toBeVisible();
  } finally {
    rmSync(file, { force: true });
    rmSync(saved, { force: true });
  }
});

// Settings saves send only what changed, so quick saves in a row and
// changes made elsewhere while Settings is open (here over the API, like an
// Always allow on a card) all persist.
test('settings: back-to-back saves and changes made elsewhere all persist', async ({ page, request }) => {
  const config = async () => (await request.get('/api/config')).json();
  const before = await config();
  const sent: unknown[] = [];
  page.on('request', (r) => {
    if (r.method() === 'PUT' && r.url().endsWith('/api/config')) sent.push(r.postDataJSON());
  });
  try {
    await page.goto('/');
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Permissions', exact: true }).click();
    const list = page.getByTestId('always-allowed');
    await expect(list).toBeVisible();

    // The page doesn't know about these.
    const elsewhere = { command: 'git log', folder: '*' };
    await request.put('/api/config', { data: { auto_title: !before.auto_title, always_allowed_commands: [elsewhere] } });

    // Both clicks in one go, before the first save can answer.
    const level = (label: string, name: string) => page.getByText(label, { exact: true }).locator('..').getByRole('button', { name, exact: true });
    const calc = before.permission_defaults.calc === 'off' ? 'ask' : 'off';
    const web = before.permission_defaults.web_search === 'off' ? 'ask' : 'off';
    const first = await level('Calculator', calc).elementHandle();
    const second = await level('Web search', web).elementHandle();
    await page.evaluate(([a, b]) => {
      (a as HTMLElement).click();
      (b as HTMLElement).click();
    }, [first, second]);
    await expect.poll(async () => (await config()).permission_defaults).toEqual({ ...before.permission_defaults, calc, web_search: web });
    expect(sent).toEqual([{ permission_defaults: { calc } }, { permission_defaults: { web_search: web } }]);

    // A list is saved whole, starting from the saved one.
    await list.getByLabel('Command start to add').fill('git status');
    await list.getByRole('button', { name: 'Add', exact: true }).click();
    await expect.poll(async () => (await config()).always_allowed_commands).toEqual([elsewhere, { command: 'git status', folder: '*' }]);
    expect((await config()).auto_title).toBe(!before.auto_title);
  } finally {
    const { permission_defaults, auto_title, always_allowed_commands } = before;
    await request.put('/api/config', { data: { permission_defaults, auto_title, always_allowed_commands } });
  }
});

// Phase 7.11 gate (04-inference §2.5, decisions 0037–0039): the catalog
// looks a model up, its header and fit show before downloading, Download
// adds it; Offline turns the buttons off; on Windows, a build downloads.
test('downloads: a model from the hub, an engine build, offline', async ({ page, request }) => {
  await page.goto('/');
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Models', exact: true }).click();
  await page.getByRole('button', { name: 'Download', exact: true }).click();
  const hub = page.getByTestId('hub-download');
  await expect(hub.getByTestId('catalog-first-tier')).toContainText('Tiny Test');
  await hub.getByRole('button', { name: /Tiny Test/ }).click();
  const fit = hub.getByTestId('hub-fit');
  await expect(fit.getByText(/e2e · 4 layers/)).toBeVisible({ timeout: 20_000 });
  await expect(fit.getByTestId('fit-badge')).toBeVisible();
  await fit.getByRole('button', { name: 'Download' }).click();
  // Settings → Downloads opens with the item, which finishes.
  const item = page.getByTestId('download-item').first();
  await expect(item).toContainText('e2e/tiny', { timeout: 10_000 });
  await expect(item).toContainText('Done', { timeout: 20_000 });
  await expect.poll(async () => (await (await request.get('/api/models')).json()).models.some((m: { gguf_path: string }) => m.gguf_path.includes('tiny-Q4_K_M'))).toBe(true);

  if (process.platform === 'win32') {
    await page.locator('nav').getByRole('button', { name: 'Engine', exact: true }).click();
    await page.getByRole('button', { name: 'Check for a build' }).click();
    const rows = page.getByTestId('engine-release-row');
    await expect(rows.first()).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText('Suggested')).toHaveCount(1);
    await rows.filter({ hasText: 'No GPU' }).getByRole('button', { name: 'Download' }).click();
    await expect.poll(async () => (await (await request.get('/api/engine/engines')).json()).engines.some((e: { name: string }) => e.name === 'cpu-b9000'), { timeout: 20_000 }).toBe(true);
  }

  // Offline: the buttons are off.
  await request.put('/api/config', { data: { offline: true } });
  try {
    await page.keyboard.press('Escape');
    await page.reload();
    await page.getByRole('button', { name: /Settings & Models/ }).click();
    await page.locator('nav').getByRole('button', { name: 'Models', exact: true }).click();
    await page.getByRole('button', { name: 'Download', exact: true }).click();
    await expect(page.getByText('Offline is on: downloads are off.')).toBeVisible();
    await page.getByLabel('Hugging Face repository').fill('e2e/tiny');
    await expect(page.getByRole('button', { name: 'Look up' })).toBeDisabled();
  } finally {
    await request.put('/api/config', { data: { offline: false } });
  }
});

test('incognito: opens three ways, shows in no search, and closing deletes it', async ({ page, request }) => {
  // As in a tab of the user's own browser, where a normal chat names the page.
  await page.route('**/api/bootstrap', async (route) => {
    const res = await route.fetch();
    await route.fulfill({ response: res, json: { ...(await res.json()), ui_mode: 'browser' } });
  });
  const listed = async () => (await (await request.get('/api/sessions')).json()) as { sessions: { id: string }[]; incognito: { id: string }[] };
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  const note = page.getByTestId('incognito-note');
  const chip = page.getByTestId('incognito-chip');
  const mask = page.getByLabel('New incognito chat');

  // The button is a switch; Ctrl+Shift+N and the palette open one too.
  await expect(composer).toBeEnabled();
  await expect(note).toHaveCount(0);
  await mask.click();
  await expect(note).toContainText('Deleted from this PC when you close it');
  await expect(chip).toBeVisible();
  await mask.click();
  await expect(chip).toHaveCount(0);
  await page.keyboard.press('Control+Shift+N');
  await expect(chip).toBeVisible();
  await page.keyboard.press('Control+N');
  await expect(chip).toHaveCount(0);
  await page.keyboard.press('Control+K');
  await page.keyboard.type('incognito');
  await page.keyboard.press('Enter');
  await expect(note).toBeVisible();

  await composer.fill('quokkaword question');
  await composer.press('Enter');
  await expect(page.getByText('Answer to: quokkaword question')).toBeVisible({ timeout: 15_000 });
  const row = page.getByTestId('incognito-row');
  await expect(row).toHaveCount(1);
  await expect(page.getByText('Incognito', { exact: true })).toBeVisible();
  await expect(chip).toBeVisible();
  const id = (await listed()).incognito[0].id;
  expect((await listed()).sessions.some((s) => s.id === id)).toBe(false);

  // Not in search or the palette, no Recap tab, and the page title keeps quiet.
  await expect(row).toContainText('E2E Title', { timeout: 15_000 });
  await request.patch(`/api/sessions/${id}`, { data: { title: 'Hidden walrus' } });
  await expect(row).toContainText('Hidden walrus');
  await expect(page).toHaveTitle('Orchid');
  await page.getByPlaceholder('Search chats (Ctrl+F)').fill('quokkaword');
  await expect(page.getByText('No chats match')).toBeVisible();
  await page.getByPlaceholder('Search chats (Ctrl+F)').fill('');
  await page.keyboard.press('Control+K');
  await page.keyboard.type('walrus');
  await expect(page.getByText('Hidden walrus')).toHaveCount(2); // the row and the top bar
  await page.keyboard.press('Escape');
  await expect(page.getByRole('button', { name: 'Tasks', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Recap', exact: true })).toHaveCount(0);

  // It stays open while another chat is on screen, then closes in two clicks,
  // saying what can't be undone afterwards.
  await page.keyboard.press('Control+N');
  await expect(row).toHaveCount(1);
  await page.route(`**/api/sessions/${id}/checkpoints`, (route) =>
    route.fulfill({ json: { turns: [{ turn_id: 'T', at: '', files: [{ root: 'linked', path: 'a.txt', status: 'modified' }] }] } })
  );
  await row.hover();
  await row.getByTitle('Close this chat').click();
  await expect(page.getByText("can't be undone after this")).toBeVisible();
  expect((await listed()).incognito).toHaveLength(1);
  await row.getByTitle('Close and delete this chat').click();
  await expect(row).toHaveCount(0);
  expect((await request.get(`/api/sessions/${id}`)).status()).toBe(404);

  // A normal chat in this tab does name it.
  await composer.fill('plain question');
  await composer.press('Enter');
  await expect(page).toHaveTitle(/^Orchid — /, { timeout: 15_000 });
  await expect(page.getByText('Answer to: plain question')).toBeVisible({ timeout: 15_000 });
});

test('incognito: closing mid-answer drops its queue, and Keep makes a normal chat', async ({ page, request }) => {
  await page.goto('/');
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  const row = page.getByTestId('incognito-row');
  await page.getByLabel('New incognito chat').click();
  await composer.fill('closed early');
  await composer.press('Enter');
  const busy = page.getByPlaceholder('Enter to queue · Ctrl+Enter to interrupt and send');
  await busy.fill('never sent');
  await busy.press('Enter');
  await expect(page.getByText('queued 1')).toBeVisible();
  await row.hover();
  await row.getByTitle('Close this chat').click();
  await row.getByTitle('Close and delete this chat').click();
  await expect(row).toHaveCount(0);
  await expect(page.getByText('never sent')).toHaveCount(0);
  // Orchid is free again, and the next chat is a normal one.
  await expect(page.getByTestId('incognito-chip')).toHaveCount(0);

  await page.getByLabel('New incognito chat').click();
  await composer.fill('worth keeping');
  await composer.press('Enter');
  await expect(page.getByText('Answer to: worth keeping')).toBeVisible({ timeout: 15_000 });
  await expect(row).toContainText('E2E Title', { timeout: 15_000 });
  await row.click({ button: 'right' });
  const menu = page.getByRole('menu');
  await expect(menu.getByText('Pin to top')).toHaveCount(0);
  await expect(menu.getByText('Export as Markdown')).toHaveCount(0);
  await menu.getByText('Keep this chat').click();
  await expect(page.getByText('Kept: this is a normal chat now')).toBeVisible();
  await expect(row).toHaveCount(0);
  await expect(page.getByTestId('incognito-chip')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Recap', exact: true })).toBeVisible();
  const found = await (await request.get('/api/sessions?query=worth%20keeping')).json();
  expect(found.sessions).toHaveLength(1);
});
