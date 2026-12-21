// Node 22.18+ with Playwright and Chromium installed.
// NODE_PATH=tools/page-renderer/node_modules node --test deploy/capture/sessions.test.cjs
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { chromium } = require('playwright');

test('capture sessions', async t => {
  const browser = await chromium.launch();
  t.after(() => browser.close());
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'xyz-render-'));
  t.after(() => fs.rmSync(directory, { recursive: true }));
  process.env.XYZ_RENDER_DIR = directory;
  const guarded = [];
  const paced = [];
  let responseHeaders;
  const article = 'An article rendered by JavaScript. '.repeat(12);
  const fixture = `<main></main><aside hidden>${article}</aside>
    <script>
      const main = document.querySelector('main');
      if (location.pathname === '/ready') {
        main.textContent = 'Partial article. '.repeat(20);
        setTimeout(() => main.textContent = ${JSON.stringify(article)}, 40);
      }
      if (location.pathname === '/navigate') {
        setTimeout(() => location.replace('/other'), 30);
      }
      setTimeout(() => main.textContent = 'Late update', 350);
    </script>`;
  let handler;
  // The capture image appends sessions.ts to Firecrawl's api.ts.
  Object.assign(globalThis, {
    ALLOW_LOCAL_WEBHOOKS: false, PROXY_SERVER: undefined, AD_SERVING_DOMAINS: ['ads.fixture.invalid'],
    app: { post: (path, callback) => { handler = callback; } },
    pageSemaphore: { getAvailablePermits: () => 1, acquire() {}, release() {} },
    InsecureConnectionError: class extends Error {},
    assertSafeTargetUrl(url) {
      if (!['fixture.invalid', 'ads.fixture.invalid', 'paced.fixture.invalid'].includes(new URL(url).hostname)) {
        throw new InsecureConnectionError();
      }
    },
    async createContext() {
      const context = await browser.newContext({ offline: true, serviceWorkers: 'block' });
      context.on('response', response => {
        if (response.request().isNavigationRequest() && !response.frame().parentFrame()) {
          responseHeaders = response.headers();
        }
      });
      await context.route('**/*', (route, request) => {
        guarded.push(request.url());
        if (request.url().startsWith('https://ads.fixture.invalid/')) return route.abort();
        if (request.url().startsWith('https://paced.fixture.invalid/')) paced.push(performance.now());
        if (request.url().endsWith('/layout')) {
          return route.fulfill({ status: 200, contentType: 'text/html',
            body: '<style>.quiet{opacity:0}</style><main><p class="quiet">Hidden</p><p>Visible</p></main>' });
        }
        if (request.url().endsWith('/paced')) {
          return route.fulfill({ status: 200, contentType: 'text/html', body: '<main>OK</main><script src="/app.js"></script>' });
        }
        if (request.url().endsWith('/later')) {
          return route.fulfill({ status: 503, headers: { 'retry-after': '3600' } });
        }
        if (request.url().endsWith('/restricted')) {
          return route.fulfill({ status: 200, contentType: 'text/html', body: fixture,
                                 headers: { 'X-Robots-Tag': 'nosnippet' } });
        }
        if (request.url().endsWith('/redirect')) return route.fulfill({ status: 302, headers: { location: '/ready' } });
        if (request.url().endsWith('/challenge')) {
          return route.fulfill({ status: 200, headers: { 'cf-mitigated': 'challenge' }, contentType: 'text/html', body: fixture });
        }
        if (request.url().endsWith('/next')) {
          return route.fulfill({ status: 200, contentType: 'text/html',
                                 body: "<script>setTimeout(() => location.replace('/challenge'), 15)</script>" });
        }
        if (request.url().endsWith('/forbidden')) return route.fulfill({ status: 403, contentType: 'text/html', body: fixture });
        if (request.url().endsWith('/limited')) return route.fulfill({ status: 429, contentType: 'text/html', body: fixture });
        if (request.url().endsWith('/error')) return route.fulfill({ status: 503, contentType: 'text/html', body: fixture });
        if (request.url().endsWith('/no-content')) return route.fulfill({ status: 204 });
        if (request.url().endsWith('/pending')) return;
        if (request.url().endsWith('/app.js')) {
          return route.fulfill({ contentType: 'application/javascript',
                                 body: "document.title = document.querySelector('main').innerText" });
        }
        return route.fulfill({ status: 203, contentType: 'text/html', body: fixture });
      });
      return { context, securityState: {} };
    },
  });
  await import('./sessions.ts');

  async function scrape(path, options, expected = 200, operation = 'scrape') {
    const body = { url: 'https://fixture.invalid/' + path, owner: 'renderer', renderOnly: true,
                   actions: [{ type: 'wait', milliseconds: 500 }], ...options };
    if (!Object.hasOwn(body, 'robotsPolicy')) {
      body.robotsPolicy = { origin: new URL(body.url).origin, delayMs: 0, rules: [] };
    }
    let reply, status = 200;
    await handler({ params: { operation }, body }, {
      status(code) { status = code; return this; },
      json: result => { reply = result; },
    });
    assert.equal(status, expected);
    return reply;
  }

  await t.test('only a stable, visible article ends the automatic wait early', async () => {
    assert.ok((await scrape('ready', { autoSnapshot: true })).html.includes(`<main>${article}</main>`));
    assert.match((await scrape('delayed', { autoSnapshot: true })).html, /<main>Late update<\/main>/);
    assert.match((await scrape('ready')).html, /<main>Late update<\/main>/);
    const waited = await scrape('ready', { renderOnly: false });
    assert.match(waited.html, /<main>Late update<\/main>/);
    assert.deepEqual(waited.http, { status_code: 203, content_type: 'text/html' });
    const moved = await scrape('navigate', { renderOnly: false });
    assert.equal(moved.url, 'https://fixture.invalid/other');
    assert.equal(moved.http, undefined);
  });

  await t.test('blocked navigations report the document status without returning a snapshot', async () => {
    for (const [path, statusCode, challenged] of [
      ['challenge', 200, true], ['forbidden', 403, false], ['limited', 429, false], ['next', 200, true],
    ]) {
      guarded.length = 0;
      const reply = await scrape(path, { renderOnly: path !== 'next' }, 502);
      assert.deepEqual(reply, { error: 'Document unavailable', statusCode, challenged });
      assert.equal(guarded.length, path === 'next' ? 2 : 1);
      assert.equal(browser.contexts().length, 0);
    }
  });

  await t.test('computed visibility accompanies the original snapshot without another request', async () => {
    for (const renderOnly of [true, false]) {
      guarded.length = 0;
      const page = await scrape('layout', { renderOnly, actions: [] });
      assert.ok(page.html.includes('<p class="quiet">Hidden</p><p>Visible</p>'));
      assert.equal(page.layout, '+html:2,+body:1,+main:2,-p:0,+p:0');
      assert.deepEqual(guarded, ['https://fixture.invalid/layout']);
    }
  });

  await t.test('the navigation robots headers survive a rendering or an action', async () => {
    for (const renderOnly of [true, false]) {
      const page = await scrape('restricted', { renderOnly, actions: [] });
      assert.deepEqual(page.xRobotsTag, ['nosnippet']);
    }
  });

  await t.test('disallowed documents and resources stop before reaching the network guard', async () => {
    const robotsPolicy = { origin: 'https://fixture.invalid', delayMs: 0, rules: [
      { allow: false, pattern: '/other' },
      { allow: false, pattern: '/blocked/*' },
      { allow: true, pattern: '/blocked/article$' },
      { allow: false, pattern: '/app.js' },
    ] };
    const args = { robotsPolicy, renderOnly: false, actions: [] };
    for (const path of ['blocked/item', '%62locked/item', 'blocked/article?other=1']) {
      guarded.length = 0;
      await scrape(path, args, 502);
      assert.deepEqual(guarded, []);
    }
    guarded.length = 0;
    await scrape('blocked/article', args);
    assert.deepEqual(guarded, ['https://fixture.invalid/blocked/article']);
    guarded.length = 0;
    await scrape('navigate', { ...args, actions: [{ type: 'wait', milliseconds: 150 }] }, 502);
    assert.deepEqual(guarded, ['https://fixture.invalid/navigate']);
    guarded.length = 0;
    const name = 'abcdef0123456789'.repeat(2);
    const doc = { url: 'https://fixture.invalid/ready', html: '<script src="/app.js"></script><p>Article</p>', headers: {} };
    fs.writeFileSync(path.join(directory, name), JSON.stringify(doc));
    const rendered = await scrape('ready', { robotsPolicy, autoSnapshot: true, initialDocument: name });
    assert.match(rendered.html, /Article/);
    assert.deepEqual(guarded, []);
    await scrape('ready', { robotsPolicy: null }, 502);
    assert.deepEqual(guarded, []);
  });

  await t.test('resource starts observe the host delay and a long Retry-After defers later requests', async () => {
    const origin = 'https://paced.fixture.invalid';
    const robotsPolicy = { origin, rules: [], delayMs: 120 };
    const request = (path, status) => scrape(path, { robotsPolicy, url: origin + '/' + path, actions: [] }, status);
    await request('paced', 200);
    assert.equal(paced.length, 2);
    assert.ok(paced[1] - paced[0] >= 100, JSON.stringify(paced));
    await request('later', 502);
    await request('ready', 502);
    assert.equal(paced.length, 3);
  });

  const token = '0123456789abcdef'.repeat(2);
  const file = path.join(directory, token);
  const options = { autoSnapshot: true, initialDocument: token };
  const document = { url: 'https://fixture.invalid/ready',
                     html: '<main>記事</main><script src="app.js"></script><iframe src="child"></iframe>',
                     headers: { 'strict-transport-security': 'max-age=31536000' } };
  await t.test('the checked document runs scripts through the normal request guards', async () => {
    guarded.length = 0;
    fs.writeFileSync(file, JSON.stringify(document));
    const result = await scrape('ready', { ...options, html: '<title>posted content</title>' });
    assert.equal(result.statusCode, 200);
    assert.equal(result.title, '記事');
    assert.deepEqual(guarded.sort(), ['https://fixture.invalid/app.js', 'https://fixture.invalid/child']);
    assert.equal(responseHeaders['content-type'], 'text/html; charset=utf-8');
    assert.equal(responseHeaders['strict-transport-security'], 'max-age=31536000');
  });

  await t.test('a same-document history update keeps the checked snapshot', async () => {
    fs.writeFileSync(file, JSON.stringify({ ...document, headers: {},
      html: '<title>Original</title><script>history.replaceState({}, "", location.href)</script>' }));
    const result = await scrape('ready', options);
    assert.equal(result.title, 'Original');
    assert.equal(result.statusCode, 200);
    assert.equal(responseHeaders['strict-transport-security'], undefined);
  });

  for (const [when, script] of [
    ['immediate', 'location.reload()'],
    ['delayed', 'setTimeout(() => location.reload(), 30)'],
  ]) {
    await t.test(`a guarded ${when} reload returns the new document and status`, async () => {
      guarded.length = 0;
      fs.writeFileSync(file, JSON.stringify({ ...document, headers: {}, html: `<script>${script}</script>` }));
      const result = await scrape('ready', options);
      assert.deepEqual(guarded, [document.url]);
      assert.equal(result.statusCode, 203);
      assert.ok(result.html.includes(`<main>${article}</main>`));
    });
  }

  await t.test('only a successful same-URL GET can replace a checked document', async () => {
    for (const [target, action = 'location.reload()', guardedTarget = target] of [
      ['ready', 'location.replace("/other")', 'other'],
      ['ready', 'document.forms[0].submit()'],
      ['redirect'], ['error'], ['no-content'], ['pending'],
    ]) {
      guarded.length = 0;
      const url = 'https://fixture.invalid/' + target;
      const html = `<form method="post"></form><script>setTimeout(() => ${action}, 30)</script>`;
      fs.writeFileSync(file, JSON.stringify({ ...document, url, html }));
      const result = await scrape(target, options, 502);
      assert.deepEqual(result, { error: 'Browser operation failed' });
      assert.deepEqual(guarded, action === 'location.reload()' ? ['https://fixture.invalid/' + guardedTarget] : []);
    }
  });

  await t.test('a second same-URL reload during the snapshot invalidates the read', async t => {
    guarded.length = 0;
    fs.writeFileSync(file, JSON.stringify({ ...document, html: '<script>location.reload()</script>' }));
    const check = globalThis.assertSafeTargetUrl;
    t.mock.method(globalThis, 'assertSafeTargetUrl', async url => {
      check(url);
      const page = browser.contexts()[0]?.pages()[0];
      if (page) await page.reload();
    });
    await scrape('ready', options, 502);
    assert.deepEqual(guarded, [document.url, document.url]);
  });

  async function fresh(overrides = {}) {
    guarded.length = 0;
    const result = await scrape('ready', { ...options, ...overrides });
    assert.deepEqual(guarded, [overrides.url ?? document.url]);
    assert.equal(result.statusCode ?? result.http.status_code, 203);
  }

  await t.test('interactive, explicit and non-renderer requests always navigate normally', async () => {
    fs.writeFileSync(file, JSON.stringify(document));
    await fresh({ autoSnapshot: false });
    await fresh({ owner: 'another' });
    await fresh({ renderOnly: false });
    await fresh({ actions: [{ type: 'wait', milliseconds: 1 }] });
    await fresh({ actions: [{ type: 'wait', milliseconds: 500 }, { type: 'scrape' }] });
    guarded.length = 0;
    const session = await scrape('ready', options, 200, 'create');
    await scrape('ready', { id: session.id }, 200, 'close');
    assert.deepEqual(guarded, [document.url]);
  });

  await t.test('the posted body cannot provide HTML or name an arbitrary file', async () => {
    fs.writeFileSync(file, JSON.stringify(document));
    await fresh({ initialDocument: document, html: document.html });
    await fresh({ initialDocument: `../${path.basename(directory)}/${token}` });
    await fresh({ initialDocument: 'f'.repeat(32), html: document.html });
    const link = 'e'.repeat(32);
    fs.symlinkSync(file, path.join(directory, link));
    await fresh({ initialDocument: link });
    fs.utimesSync(file, 1, 1);
    await fresh();
    fs.writeFileSync(file, 'broken JSON');
    await fresh();
  });

  await t.test('invalid bodies, URLs and headers fall back to the guarded response', async () => {
    for (const change of [{ url: document.url + '/elsewhere' }, { html: 'あ'.repeat(175000) },
                          { html: null }, { headers: { 'set-cookie': 'id=1' } },
                          ...['', 'a'.repeat(257), 'a\nb', '非ASCII'].map(value => ({
                            headers: { 'strict-transport-security': value },
                          }))]) {
      fs.writeFileSync(file, JSON.stringify({ ...document, ...change }));
      await fresh();
    }
    for (const url of [document.url + '?key=value', document.url + '?', 'http://fixture.invalid/ready']) {
      fs.writeFileSync(file, JSON.stringify({ ...document, url }));
      await fresh({ url });
    }
  });

  await t.test('a handoff never bypasses URL or ad blocking', async () => {
    for (const [url, status] of [['https://127.0.0.1/ready', 403], ['https://user@fixture.invalid/ready', 403],
                                 ['https://ads.fixture.invalid/ready', 502], [document.url + '#hash', 502]]) {
      fs.writeFileSync(file, JSON.stringify({ ...document, url }));
      guarded.length = 0;
      const result = await scrape('ready', { ...options, url }, status);
      assert.deepEqual(result, { error: 'Browser operation failed' });
      assert.deepEqual(guarded, status === 403 ? [] : [url.split('#')[0]]);
    }
  });
});
