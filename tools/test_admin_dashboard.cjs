// SPDX-License-Identifier: AGPL-3.0-or-later
// The Rust integration fixture owns the loopback server and synthetic records.
const assert = require('node:assert/strict');
const { chromium } = require('playwright');
const { mkdirSync } = require('node:fs');
const { join } = require('node:path');

async function verify() {
  const base = new URL(process.argv[2]);
  assert.equal(base.hostname, '127.0.0.1');
  assert.equal(base.protocol, 'http:');
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1360, height: 960 } });
    page.setDefaultTimeout(3500);
    const issues = [];
    page.on('pageerror', e => issues.push(e.message));
    page.on('request', request => {
      const url = new URL(request.url());
      if (url.origin !== base.origin || url.search) issues.push('unexpected request');
      if (request.headers().authorization && url.pathname !== '/api/v1/admin/dashboard') issues.push('credentials');
    });
    const click = name => page.getByRole('button', { name, exact: true }).click();
    const text = selector => page.locator(selector).innerText();
    const shot = async name => {
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (process.env.XYZ_DASHBOARD_SHOTS) {
        mkdirSync(process.env.XYZ_DASHBOARD_SHOTS, { recursive: true });
        await page.screenshot({ path: join(process.env.XYZ_DASHBOARD_SHOTS, name + '.png'), fullPage: true });
      }
    };
    const response = await page.goto(new URL('/admin', base).href);
    assert.equal(response.status(), 401);
    assert.equal(response.headers()['cache-control'], 'no-store');
    const token = page.getByLabel('管理用トークン');
    assert.equal(await token.getAttribute('type'), 'password');
    await shot('login');
    await token.fill('test-only-reader');
    await click('運用状況を表示');
    await page.getByRole('alert').waitFor();
    assert.equal(await page.locator('#dashboard').isVisible(), false);
    assert.equal(await token.inputValue(), '');
    await token.fill('test-only-operator');
    await click('運用状況を表示');
    await page.locator('#dashboard').waitFor();
    assert.equal(await token.inputValue(), '');
    assert.match(await text('#success'), /100%[\s\S]*4 \/ 4/);
    assert.match(await text('#empty'), /25%[\s\S]*1 \/ 4/);
    assert.match(await text('#fallback'), /33\.3%[\s\S]*1 \/ 3/);
    assert.match(await text('#legacy'), /20%[\s\S]*1 \/ 5/);
    assert.match(await text('#standby'), /20%[\s\S]*1 \/ 5/);
    assert.match(await text('#routes'), /未観測/);
    await shot('routes');
    await click('今日');
    assert.match(await text('#legacy'), /0%[\s\S]*0 \/ 3/);
    await click('7日間');
    await click('索引と巡回');
    assert.match(await text('#indexes'), /技術資料/);
    assert.match(await text('#indexes'), /分離資料/);
    await page.locator('summary').click();
    assert.match(await text('#indexes'), /abcdecafabcdecafabcdecafabcdecaf/);
    assert.match(await text('#indexes'), /実行中断 1/);
    assert.match(await text('#indexes'), /確認画面 1/);
    assert.match(await text('#indexes'), /取得制限 1/);
    assert.match(await text('#indexes'), /正常.*0 件/);
    assert.match(await text('#indexes'), /未設定/);
    assert.match(await text('#indexes'), /不明/);
    await shot('indexes');
    await click('ツールと資源');
    assert.match(await text('#resources'), /search/);
    assert.match(await text('#resources'), /MiB/);
    if (process.env.XYZ_DASHBOARD_SECOND_SAMPLE === '1') {
      await page.waitForFunction(() => {
        if (/\d+(?:\.\d+)?%/.test(document.querySelector('#resources').innerText)) return true;
        document.querySelector('#refresh').click();
        return false;
      }, undefined, { polling: 5000, timeout: 76000 });
    }
    await shot('resources');
    await page.setViewportSize({ width: 390, height: 844 });
    await shot('mobile-resources');
    await click('索引と巡回');
    await shot('mobile-indexes');
    await click('検索経路');
    await shot('mobile-routes');
    await page.emulateMedia({ colorScheme: 'dark' });
    await page.setViewportSize({ width: 320, height: 760 });
    await shot('compact-dark');
    const updated = page.waitForResponse(r => new URL(r.url()).pathname === '/api/v1/admin/dashboard');
    await click('更新');
    assert.equal((await updated).status(), 200);
    await page.waitForFunction(() => !document.querySelector('#refresh').disabled);
    const content = await page.content();
    assert.doesNotMatch(content, /test-only-|private-|00aabbcc11223344556677889911eeff|needle/);
    assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0,0]);
    await click('終了');
    assert.equal(await page.locator('#dashboard').isVisible(), false);
    assert.doesNotMatch(await page.content(), /技術資料/);
    assert.deepEqual(issues, []);
    console.log('Admin dashboard verified on Chromium ' + browser.version());
  } finally {
    await browser.close();
  }
}
verify().catch(error => { console.error(error); process.exitCode = 1; });
