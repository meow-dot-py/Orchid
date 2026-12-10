import { expect, test, type Page } from '@playwright/test';

// One run, five README images in assets/screenshots/ (2x). The chats in the sidebar
// are created here, so nothing personal ever appears.
const OUT = '../assets/screenshots';
const shot = (page: Page, name: string) => page.screenshot({ path: `${OUT}/${name}.png` });

test.describe.configure({ mode: 'serial' });

test('readme screenshots', async ({ page, request }) => {
  for (const title of ['Trip budget for March', 'Explain Rust lifetimes', 'Summarize the meeting notes', 'Fix the flaky upload test']) {
    await request.post('/api/sessions', { data: { title } });
  }

  // 1. Welcome: the empty chat with its greeting.
  await page.goto('/');
  await expect(page.getByPlaceholder('Ask anything, @ to mention, / for commands')).toBeVisible();
  if (await page.getByRole('button', { name: 'Files', exact: true }).isVisible()) {
    await page.getByTitle('Toggle Artifacts & Memory Drawer (Ctrl+\\)').click();
  }
  await page.waitForTimeout(600);
  await shot(page, '01-welcome');
  await page.getByTitle('Toggle Artifacts & Memory Drawer (Ctrl+\\)').click();

  // 2. An agent turn: thinking, tasks, a file, a Markdown answer; the page
  // it wrote previewed in the Files panel.
  const composer = page.getByPlaceholder('Ask anything, @ to mention, / for commands');
  await composer.fill('Make a landing page for my bakery, Fern & Crumb. Warm, simple, one file.');
  await composer.press('Enter');
  // Writing a file asks first (the default): the approval card with its diff.
  const approve = page.getByRole('button', { name: /^Approve/ }).first();
  await expect(approve).toBeVisible({ timeout: 60_000 });
  await page.waitForTimeout(400);
  await shot(page, '02-approval');
  await approve.click();
  await expect(page.getByText('Open it in the')).toBeVisible({ timeout: 60_000 });
  const panelOpen = await page.getByRole('button', { name: 'Files', exact: true }).isVisible();
  if (!panelOpen) await page.getByTitle('Toggle Artifacts & Memory Drawer (Ctrl+\\)').click();
  await page.getByRole('button', { name: 'Files', exact: true }).click();
  await page.locator('aside').last().getByText('index.html', { exact: true }).first().click();
  await page.waitForTimeout(1200);
  await page.mouse.move(700, 500);
  await shot(page, '03-agent-turn');

  // 3. The model picker: local and cloud models.
  await page.getByRole('button', { name: /Qwen3\.5 9B/ }).click();
  await expect(page.locator('.popover-panel')).toBeVisible();
  await page.getByTitle('Change model').click();
  await page.waitForTimeout(400);
  await shot(page, '04-models');
  await page.keyboard.press('Escape');

  // 4. Settings → Engine: engines, devices, the download guide.
  await page.getByRole('button', { name: /Settings & Models/ }).click();
  await page.locator('nav').getByRole('button', { name: 'Engine', exact: true }).click();
  await expect(page.getByTestId('engine-selected')).toBeVisible();
  await page.getByText('Which download?').click();
  await page.waitForTimeout(400);
  await shot(page, '05-engine');
});
