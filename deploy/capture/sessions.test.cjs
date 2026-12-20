// Node 22.18+ with Playwright and Chromium installed.
// NODE_PATH=tools/page-renderer/node_modules node --test deploy/capture/sessions.test.cjs
const assert = require('node:assert/strict');
const test = require('node:test');
const { chromium } = require('playwright');

test('only a stable, visible article ends the automatic wait early', async t => {
  const browser = await chromium.launch();
  t.after(() => browser.close());
  const article = 'An article rendered by JavaScript. '.repeat(12);
  const fixture = `<main></main><aside hidden>${article}</aside>
    <script>
      const main = document.querySelector('main');
      if (location.pathname === '/ready') {
        main.textContent = 'Partial article. '.repeat(20);
        setTimeout(() => main.textContent = ${JSON.stringify(article)}, 40);
      }
      setTimeout(() => main.textContent = 'Late update', 350);
    </script>`;
  let handler;
  // The capture image appends sessions.ts to Firecrawl's api.ts.
  Object.assign(globalThis, {
    ALLOW_LOCAL_WEBHOOKS: false, PROXY_SERVER: undefined,
    app: { post: (path, callback) => { handler = callback; } },
    pageSemaphore: { getAvailablePermits: () => 1, acquire() {}, release() {} },
    InsecureConnectionError: class extends Error {},
    assertSafeTargetUrl: url => assert.equal(new URL(url).hostname, 'fixture.invalid'),
    async createContext() {
      const context = await browser.newContext({ offline: true, serviceWorkers: 'block' });
      await context.route('**/*', route => route.fulfill({ contentType: 'text/html', body: fixture }));
      return { context, securityState: {} };
    },
  });
  await import('./sessions.ts');

  async function scrape(path, options) {
    const body = { url: 'https://fixture.invalid/' + path, owner: 'renderer', renderOnly: true,
                   actions: [{ type: 'wait', milliseconds: 500 }], ...options };
    let html;
    await handler({ params: { operation: 'scrape' }, body }, {
      status: code => assert.fail('Capture returned ' + code),
      json: result => { html = result.html; },
    });
    return html;
  }

  assert.ok((await scrape('ready', { autoSnapshot: true })).includes(`<main>${article}</main>`));
  assert.match(await scrape('delayed', { autoSnapshot: true }), /<main>Late update<\/main>/);
  assert.match(await scrape('ready'), /<main>Late update<\/main>/);
});
