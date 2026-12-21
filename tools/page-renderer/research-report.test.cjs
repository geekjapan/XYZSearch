// SPDX-License-Identifier: AGPL-3.0-or-later
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { pathToFileURL } = require('node:url');
const { resolve } = require('node:path');
const { firefox } = require('playwright');

test('offline comparison distinguishes the requested period, observations and failures', async t => {
  const browser = await firefox.launch();
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 375, height: 840 } });
  const remote = [];
  page.on('request', request => { if (/^https?:/.test(request.url())) remote.push(request.url()); });
  await page.goto(pathToFileURL(resolve(__dirname, '../research-report.html')).href);
  const first = '2026-11-22', week = '2026-12-15', last = '2026-12-21';
  const sample = { articles: 0, pages: 1, page_limit: 1, requests: 1, elapsed_ms: 5 };
  const report = { start: first, end: last, timeline: [{ text: 'sensitive' }], comparison: {
    x: { ...sample, articles: 2, warning: 'recent_window_only', status: 'partial',
         effective_start: week, effective_end: last, observed_start: week, observed_end: last, has_more: true },
    reddit: { ...sample, pages: 0, status: 'error', warning: 'authentication_failed' },
    youtube: { ...sample, status: 'empty', effective_start: first, effective_end: last },
    feed: { ...sample, pages: 0, status: 'error', warning: 'login_required',
            feeds: [{ discovery_url: 'https://example.org/sensitive' }] },
    bogus: { warning: '<img src="https://example.org/sensitive">' }
  }};
  await page.locator('textarea').fill(JSON.stringify({ result: { structuredContent: report } }));
  await page.getByRole('button', { name: '集計を表示' }).click();
  const rows = page.locator('tbody tr');
  assert.equal(await rows.count(), 4);
  const text = await page.locator('main').innerText();
  for (const expected of [first, last, week, '2件', '認証失敗', '正常・0件', '続きあり', 'フィード', 'ログインが必要']) {
    assert.ok(text.includes(expected), expected);
  }
  assert.doesNotMatch(text, /sensitive|bogus/);
  assert.equal(await page.locator('textarea').inputValue(), '');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  report.count_scope = 'known_ids';
  report.comparison.x.effective_start = null;
  await page.locator('textarea').fill(JSON.stringify(report));
  await page.getByRole('button', { name: '集計を表示' }).click();
  assert.match(await page.locator('#period').innerText(), /既知ID/);
  assert.doesNotMatch(await page.locator('#period').innerText(), /2026-/);
  await page.locator('textarea').fill('{}');
  await page.getByRole('button', { name: '集計を表示' }).click();
  assert.equal(await rows.count(), 0);
  assert.deepEqual(remote, []);
});
