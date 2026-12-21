// SPDX-License-Identifier: AGPL-3.0-or-later
// Chromium, no network. Drive the handler mounted by the production worker.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { chromium } = require('playwright');

const measure = process.env.XYZ_MEASURE_ACCESSIBILITY;
const origin = 'https://fixture.invalid';
const display = { scope: '#panel' };
const reference = ref => ({ type: 'click', target: { ref } });
const named = name => ({ type: 'click', target: { role: 'button', name } });
const pageHtml = `<!doctype html><html lang="ja"><title>Fixtures</title>
  <button>Outside</button>
  <main id="panel">
    <button id="toggle" aria-expanded="false">設定</button>
    <button id="first">Next</button><button id="second">Next</button>
    <label for="query">Search</label><input id="query" value="prefilled-canary">
    <input type="password" aria-label="Password" value="password-canary">
    <textarea aria-label="Notes">textarea-canary</textarea>
    <button hidden>Hidden</button>
    <div><button>Nested</button></div>
    <div id="branch"></div>
  </main>
  <script>
    const toggle = document.querySelector('#toggle');
    toggle.onclick = () => {
      const open = toggle.getAttribute('aria-expanded') !== 'true';
      toggle.setAttribute('aria-expanded', String(open));
      document.querySelector('#branch').innerHTML = open ? '<button>適用</button>' : '';
    };
    document.addEventListener('click', e => { if (e.target.id) console.log('clicked:' + e.target.id); });
  </script></html>`;

async function harness(t, html = pageHtml) {
  const browser = await chromium.launch();
  t.after(() => browser.close());
  let handler;
  const clicks = [], pages = [], requests = [];
  Object.assign(globalThis, {
    ALLOW_LOCAL_WEBHOOKS: false, PROXY_SERVER: undefined,
    app: { post(path, callback) { handler = callback; } },
    pageSemaphore: { getAvailablePermits: () => 2, acquire() {}, release() {} },
    InsecureConnectionError: class extends Error {},
    assertSafeTargetUrl(url) { assert.equal(new URL(url).origin, origin); },
    async createContext() {
      const context = await browser.newContext({ offline: true, serviceWorkers: 'block' });
      context.on('page', page => {
        pages.push(page);
        page.on('console', message => {
          if (message.text().startsWith('clicked:')) clicks.push(message.text().slice(8));
        });
      });
      await context.route('**/*', route => {
        requests.push(route.request().url());
        return route.fulfill({ contentType: 'text/html; charset=utf-8', body: html });
      });
      return { context, securityState: {} };
    },
  });
  await import('./sessions.ts');
  async function request(operation, args = {}, expected = 200) {
    let status = 200, reply;
    const body = { owner: 'reader', url: origin + '/demo', actions: [],
      robotsPolicy: { origin, rules: [], delayMs: 0 }, ...args };
    await handler({ params: { operation }, body }, {
      status(code) { status = code; return this; },
      json(value) { reply = value; },
    });
    assert.equal(status, expected, operation);
    return reply;
  }
  return { request, clicks, pages, browser, requests };
}

test('scoped role references bind to the observed control, owner and document', { skip: !!measure }, async t => {
  process.env.XYZ_BROWSER_TTL_MS = '3500';
  const { request, clicks, pages, requests } = await harness(t);
  const initial = await request('create');
  assert.equal(initial.accessibility, undefined);
  const { id } = initial;
  const read = (actions, accessibility = { ...display, diff: true }, code) =>
    request('interact', { id, actions, accessibility }, code);
  const full = await read([], display);
  assert.equal(full.accessibility?.mode, 'full');
  const items = full.accessibility.items;
  assert.deepEqual(items.map(control => control.name), ['設定', 'Next', 'Next', 'Search', 'Notes', 'Nested']);
  assert.ok(items.every(i => /^[a-f0-9]{24}$/.test(i.ref)));
  assert.equal(new Set(items.map(i => i.ref)).size, items.length);
  assert.equal(items[0].state.expanded, false);
  assert.doesNotMatch(JSON.stringify(full), /(?:password|prefilled|textarea)-canary/);
  await read([named('Next')], display, 422);
  await request('interact', { id, actions: [reference(items[1].ref)], owner: 'other' }, 404);
  const other = await request('create', { accessibility: display });
  await request('interact', { id: other.id, actions: [reference(items[1].ref)] }, 422);
  await request('close', { id: other.id });
  assert.deepEqual(clicks, []);

  const delta = (await read([named('設定')])).accessibility;
  assert.equal(delta.mode, 'diff');
  assert.equal(delta.items, undefined);
  assert.deepEqual(delta.added.map(i => i.name), ['適用']);
  assert.deepEqual(delta.removed, []);
  assert.equal(delta.changed.length, 1);
  assert.equal(delta.changed[0].ref, items[0].ref);
  assert.equal(delta.changed[0].state.expanded, true);
  const closed = (await read([reference(items[0].ref)])).accessibility;
  assert.deepEqual(closed.removed, [delta.added[0].ref]);
  assert.deepEqual(clicks, ['toggle', 'toggle']);

  const written = await read([{ type: 'write', target: { ref: items[3].ref }, text: 'typed-canary' }]);
  assert.doesNotMatch(JSON.stringify(written), /canary/);
  assert.equal(await pages[0].locator('#query').inputValue(), 'typed-canary');
  await read([reference(items[2].ref)]);
  assert.deepEqual(clicks, ['toggle', 'toggle', 'second']);
  await pages[0].evaluate(() => {
    const el = document.querySelector('#second');
    el.replaceWith(el.cloneNode(true));
  });
  await read([reference(items[2].ref)], display, 422);
  const swapped = (await read([])).accessibility;
  assert.deepEqual(swapped.removed, [items[2].ref]);
  assert.notEqual(swapped.added[0].ref, items[2].ref);
  await pages[0].locator('#toggle').evaluate(el => el.setAttribute('aria-label', 'Changed'));
  await read([reference(items[0].ref)], display, 422);
  assert.deepEqual(clicks, ['toggle', 'toggle', 'second']);
  await pages[0].goto(origin + '/next');
  await read([reference(items[1].ref)], display, 422);
  const fresh = (await read([])).accessibility;
  assert.equal(fresh.mode, 'full');
  assert.notEqual(fresh.items[0].ref, items[0].ref);
  await read([{ type: 'click', selector: '#first' }]);
  assert.deepEqual(clicks, ['toggle', 'toggle', 'second', 'first']);
  await request('close', { id });
  await read([reference(fresh.items[0].ref)], display, 404);

  const bounded = await request('create', { accessibility: { ...display, max_depth: 1, max_items: 2, max_chars: 6 } });
  assert.equal(bounded.accessibility.truncated, true);
  assert.deepEqual(bounded.accessibility.items.map(i => i.name), ['設定', 'Next']);
  const limits = await request('interact', { id: bounded.id, actions: [], accessibility: { ...display, max_depth: 1 } });
  assert.ok(!limits.accessibility.items.some(i => i.name === 'Nested'));
  for (const invalid of [{scope: 'x >> y'}, {max_depth: 17}, {max_items: 81}, {max_chars: 4097}, {values:true}]) {
    await request('interact', { id: bounded.id, accessibility: invalid }, 400);
  }
  await request('interact', { id: bounded.id, actions: Array(13).fill(named('設定')) }, 400);
  await request('interact', { id: bounded.id, actions: [{...named('設定'), selector: 'button'}] }, 400);
  await t.test('a name outside the returned range still makes a target ambiguous', async () => {
    await request('interact', { id: bounded.id, accessibility: { ...display, max_items: 2 } });
    await request('interact', { id: bounded.id, actions: [named('Next')] }, 422);
  });
  await request('close', { id: bounded.id });

  await t.test('moving the scope selector cannot authorize an old or replacement button', async () => {
    const page = await request('create', { accessibility: display });
    await pages.at(-1).evaluate(() => {
      const root = document.querySelector('#panel');
      const copy = root.cloneNode(true);
      root.id = 'previous';
      document.body.append(copy);
    });
    await request('interact', { id: page.id, actions: [reference(page.accessibility.items[0].ref)] }, 422);
    await request('interact', { id: page.id, actions: [named('設定')] }, 422);
    await request('close', { id: page.id });
  });

  await t.test('typed values echoed into accessible names, titles and prose stay private', async () => {
    const page = await request('create', { accessibility: display });
    await pages.at(-1).locator('#query').evaluate(el => {
      el.oninput = () => {
        document.title = el.value;
        document.querySelector('#toggle').setAttribute('aria-label', 'Edit ' + el.value);
        document.querySelector('#branch').textContent = '入力した内容 ' + el.value;
        el.value = '';
      };
    });
    const update = await request('interact', { id: page.id, accessibility: display, actions: [
      { type: 'write', target: { role: 'textbox', name: 'Search' }, text: 'echo-canary' },
    ] });
    assert.doesNotMatch(JSON.stringify(update), /canary/);
    await pages.at(-1).locator('#query').evaluate(el => {
      el.value = 'prior-canary';
      const prior = el.value;
      el.oninput = () => {
        document.title = prior;
        document.querySelector('#toggle').setAttribute('aria-label', 'Edit ' + prior);
        document.querySelector('#branch').textContent = prior + ' ' + el.value;
        el.value = '';
      };
    });
    const next = await request('interact', { id: page.id, accessibility: { ...display, diff: true }, actions: [
      { type: 'write', selector: '#query', text: 'second-canary' },
    ] });
    assert.doesNotMatch(JSON.stringify(next), /canary/);
    assert.doesNotMatch(JSON.stringify(await request('interact', { id: page.id })), /canary/);
    await request('close', { id: page.id });
  });

  await t.test('a presentational wrapper cannot impersonate its child, and the scope can be the target', async () => {
    const { id } = await request('create');
    const options = { scope: '#branch' };
    await pages.at(-1).locator('#branch').evaluate(el => {
      el.innerHTML = '<div role="presentation"><button>Child</button></div>' +
        '<button aria-pressed="true" disabled>Busy</button><label><input type="checkbox" checked>確認</label>';
    });
    const result = await request('interact', { id, accessibility: options });
    const items = result.accessibility.items;
    assert.deepEqual(items.map(item => item.name), ['Child', 'Busy', '確認']);
    assert.deepEqual(items[1].state, { disabled: true, pressed: true });
    assert.deepEqual(items[2].state, { checked: true });
    await request('interact', { id, actions: [reference(items[1].ref)] }, 422);
    await pages.at(-1).locator('input[type=checkbox]').evaluate(el => { el.checked = false; });
    await request('interact', { id, actions: [reference(items[2].ref)] }, 422);
    const update = await request('interact', { id, accessibility: { ...options, diff: true } });
    assert.equal(update.accessibility.changed[0].ref, items[2].ref);
    await request('interact', { id, accessibility: { scope: '#toggle' } });
    await request('interact', { id, actions: [named('設定')] });
    assert.equal(clicks.pop(), 'toggle');
    await request('close', { id });
  });

  await t.test('a changed link destination invalidates the old control', async () => {
    const { id } = await request('create');
    const panel = pages.at(-1).locator('#branch');
    await panel.evaluate(el => { el.innerHTML = '<a href="/safe">Details</a><input type=submit value="Send">'; });
    const options = { scope: '#branch' };
    const result = await request('interact', { id, accessibility: options });
    const [link, send] = result.accessibility.items;
    assert.equal(link.name, 'Details');
    await panel.locator('a').evaluate(el => { el.href = '/different'; });
    const before = requests.length;
    await request('interact', { id, actions: [reference(link.ref)] }, 422);
    assert.equal(requests.length, before);
    const updated = await request('interact', { id, accessibility: { ...options, diff: true } });
    assert.deepEqual(updated.accessibility.removed, [link.ref]);
    assert.equal(updated.accessibility.added[0].name, 'Details');
    assert.equal(send.name, 'Send');
    await request('close', { id });
  });

  await t.test('reading a page does not instantiate its custom elements or send another request', async () => {
    const { id } = await request('create');
    const page = pages.at(-1);
    await page.evaluate(() => {
      window.instances = 0;
      customElements.define('fixture-component', class extends HTMLElement {
        constructor() { super(); window.instances++; }
      });
      document.body.append(document.createElement('fixture-component'));
    });
    const before = requests.length;
    await request('interact', { id, accessibility: display });
    assert.equal(await page.evaluate(() => window.instances), 1);
    assert.equal(requests.length, before);
    await request('close', { id });
  });

  const gate = await request('create', { accessibility: display });
  await pages.at(-1).locator('#first').evaluate(el => {
    el.onclick = () => {
      document.title = 'Just a moment...';
      document.querySelector('#panel').prepend('Verify you are human to continue');
    };
  });
  const blocked = await request('interact', { id: gate.id, actions: [
    { type: 'click', selector: '#first' }, reference(gate.accessibility.items[2].ref),
  ] }, 502);
  assert.equal(blocked.challenged, true);
  assert.deepEqual(clicks, ['toggle', 'toggle', 'second', 'first', 'first']);
  await request('interact', { id: gate.id }, 404);

  const localized = await request('create', { accessibility: display });
  await pages.at(-1).locator('#first').evaluate(el => {
    el.onclick = () => {
      document.body.innerHTML = '<h1>本人確認</h1><p>人間であることを確認してください。</p><button id="continue">次へ</button>';
    };
  });
  const challenge = await request('interact', { id: localized.id, actions: [
    { type: 'click', selector: '#first' }, { type: 'click', selector: '#continue' },
  ] }, 502);
  assert.equal(challenge.challenged, true);
  assert.equal(clicks.at(-1), 'first');

  const expires = await request('create', { accessibility: display });
  await new Promise(resolve => setTimeout(resolve, 3650));
  await request('interact', { id: expires.id, actions: [reference(expires.accessibility.items[0].ref)] }, 404);
});

// Run each mode in a fresh Node process on Linux with the same Chromium build.
if (measure) test('one-session Chromium response size, latency and sampled memory', async t => {
  assert.ok(['none', 'full', 'diff'].includes(measure));
  const { readFileSync } = require('node:fs');
  const buttons = Array.from({ length: 40 }, (_, i) =>
    '<button aria-pressed="false">' + (i % 2 ? '選択肢' : 'Option ') + (i + 1) + '</button>');
  const html = '<title>Options</title><main id="panel">' + buttons.join('') + '</main>' +
    '<script>const el = document.querySelector("button"); el.onclick = () => ' +
    'el.setAttribute("aria-pressed", String(el.getAttribute("aria-pressed") !== "true"))</script>';
  const { browser, request, requests } = await harness(t, html);
  const options = measure === 'none' ? {} : { accessibility: { ...display, diff: measure === 'diff' } };
  const first = await request('create', options);
  const cdp = await browser.newBrowserCDPSession();
  const processes = async () => (await cdp.send('SystemInfo.getProcessInfo')).processInfo.map(p => p.id).sort();
  const pids = await processes();
  let peak = 0;
  function sample() {
    let bytes = process.memoryUsage.rss();
    for (const pid of pids) {
      const status = readFileSync('/proc/' + pid + '/status', 'utf8');
      bytes += 1024 * Number(/^VmRSS:\s+(\d+)/m.exec(status)[1]);
    }
    peak = Math.max(peak, bytes);
  }
  const timer = setInterval(sample, 10);
  t.after(() => clearInterval(timer));
  const times = [], payloads = [], views = [];
  for (let i = 0; i < 34; ++i) {
    const start = performance.now();
    const result = await request('interact', { id: first.id, ...options,
      actions: [{ type: 'click', selector: 'button:first-child' }] });
    const bytes = Buffer.byteLength(JSON.stringify(result));
    const elapsed = performance.now() - start;
    sample();
    if (measure === 'diff') {
      assert.equal(result.accessibility.mode, 'diff');
      assert.equal(result.accessibility.changed.length, 1);
      assert.equal(result.accessibility.changed[0].state.pressed, i % 2 === 0);
    } else if (measure === 'full') {
      assert.equal(result.accessibility.items.length, 40);
      assert.equal(result.accessibility.items[0].state.pressed, i % 2 === 0);
    } else assert.equal(result.accessibility, undefined);
    if (i >= 3) {
      times.push(elapsed);
      payloads.push(bytes);
      views.push(result.accessibility ? Buffer.byteLength(JSON.stringify(result.accessibility)) : 0);
    }
  }
  clearInterval(timer);
  assert.deepEqual(await processes(), pids);
  assert.deepEqual(requests, [origin + '/demo']);
  await request('close', { id: first.id });
  const quantile = (data, q) => data.sort((a, b) => a - b)[Math.ceil(data.length * q) - 1];
  console.log(JSON.stringify({ mode: measure, node: process.version, chromium: browser.version(),
    playwright: require('playwright/package.json').version, documents: requests.length, samples: times.length,
    bytes: quantile(payloads, .5), accessibilityBytes: quantile(views, .5), p50_ms: quantile(times, .5),
    p95_ms: quantile(times, .95), peakRssMiB: peak / (1024 * 1024) }));
});
