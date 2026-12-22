import { expect, test, type Locator, type Page } from '@playwright/test';
import { MAIN_NAV_FILE, siteFile } from './fixture';

function topLevelTitles(yaml: string): string[] {
    return [...yaml.matchAll(/^ {2}- title: (.+)$/gm)].map((m) => m[1].trim());
}

/**
 * Drags a tree row's handle vertically onto another row's slot.
 *
 * TreeBuilder projects nesting depth from the horizontal drag distance, so the
 * pointer stays on the handle's x axis: a pure vertical move reorders without
 * changing depth. dnd-kit also needs real, incremental pointer movement past
 * its activation distance.
 */
async function dragVertically(page: Page, handle: Locator, target: Locator): Promise<void> {
    const from = await handle.boundingBox();
    const to = await target.boundingBox();
    if (!from || !to) throw new Error('drag source or target is not visible');

    const x = from.x + from.width / 2;
    const startY = from.y + from.height / 2;
    const endY = to.y + to.height / 2;

    await page.mouse.move(x, startY);
    await page.mouse.down();
    await page.mouse.move(x, startY - 8, { steps: 4 });
    await page.mouse.move(x, endY, { steps: 20 });
    await page.mouse.up();

    // dnd-kit's PointerSensor swallows every document click for 50ms after a
    // drop (see `detach()` in @dnd-kit/core). A person never clicks that fast,
    // but Playwright does, so wait out the window before the next click.
    await expect(page.getByRole('status').filter({ hasText: /^Dropped / })).toBeVisible();
    await page.waitForTimeout(120);
}

/** Clicks Save and waits for the server to accept the PUT. */
async function saveNavigation(page: Page): Promise<void> {
    const saved = page.waitForResponse(
        (r) => r.request().method() === 'PUT' && r.url().includes('/cp/navigations/'),
    );
    await page.getByRole('button', { name: 'Save Navigation' }).click();
    const response = await saved;
    expect(response.status(), `navigation save returned ${response.status()}`).toBeLessThan(400);
}

async function rowLevels(tree: Locator): Promise<string[]> {
    return tree.getByRole('treeitem').evaluateAll((rows) =>
        rows.map((row) => `${row.getAttribute('aria-level')}:${row.textContent?.match(/Home|About|Articles/)?.[0]}`),
    );
}

test.describe.configure({ mode: 'serial' });

test('reorders navigation items by pointer drag and saves to YAML', async ({ page }) => {
    await page.goto('/cp/navigations');
    const tree = page.getByRole('tree', { name: 'Main Navigation hierarchy' });
    await expect(tree.getByRole('treeitem')).toHaveCount(3);

    await dragVertically(
        page,
        tree.getByRole('button', { name: 'Drag About' }),
        tree.getByRole('treeitem', { name: /Drag Articles/ }),
    );

    await expect.poll(() => rowLevels(tree)).toEqual(['1:Home', '1:About', '1:Articles']);
    await saveNavigation(page);

    await expect.poll(() => topLevelTitles(siteFile(MAIN_NAV_FILE))).toEqual(['Home', 'About', 'Articles']);
    const reorderedYaml = siteFile(MAIN_NAV_FILE);
    expect(reorderedYaml).not.toContain('children:');
    expect(reorderedYaml).not.toMatch(/^\s*-?\s*id:/m);

    await page.reload();
    await expect.poll(() => rowLevels(tree)).toEqual(['1:Home', '1:About', '1:Articles']);
});

test('nests an item with the keyboard and saves the hierarchy', async ({ page }) => {
    await page.goto('/cp/navigations');
    const tree = page.getByRole('tree', { name: 'Main Navigation hierarchy' });

    // After the previous test the order is Home, About, Articles: nest Articles under About.
    const articles = tree.getByRole('treeitem', { name: /Drag Articles/ });
    await articles.click();
    await expect(articles).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Alt+ArrowRight');

    await expect.poll(() => rowLevels(tree)).toEqual(['1:Home', '1:About', '2:Articles']);
    await saveNavigation(page);

    await expect.poll(() => topLevelTitles(siteFile(MAIN_NAV_FILE))).toEqual(['Home', 'About']);
    const yaml = siteFile(MAIN_NAV_FILE);
    expect(yaml).toMatch(/title: About[\s\S]*children:\s*\n\s+- title: Articles/);
    expect(yaml).not.toMatch(/^\s*-?\s*id:/m);
});
