// SPDX-License-Identifier: AGPL-3.0-or-later
// Timing fixture. The only document comes from the test binary's page.html.
// All browser traffic is intercepted, including favicon and subresource loads.
'use strict';
const { chromium } = require('playwright');
const { readFileSync } = require('node:fs');
const { createServer } = require('node:http');
const { performance } = require('node:perf_hooks');
const { readLayout } = require(process.env.TRIAL_VISIBILITY || '../../deploy/capture/visibility.cjs');

const fixed = () => readFileSync('page.html', 'utf8');
const source = () => readFileSync('ready', 'utf8').split('\n')[1];

let pooled;
let active = false;
let sequence = -1;
const server = createServer(async (req,res) => {
  if (req.method !== 'POST' || req.url !== '/session/scrape' || active) {
    return res.writeHead(400).end();
  }
  active = true;
  let context, browser;
  const start = performance.now();
  try {
    let input = '';
    for await (const chunk of req) {
      if (input.length + chunk.length > 16384) throw Error('oversize request');
      input += chunk;
    }
    const origin = source();
    if (!origin.startsWith("http://example.com:") || !/^[0-9]+$/.test(origin.split(":").pop())) throw Error("fixed origin required");
    const {url,actions,robotsPolicy} = JSON.parse(input);
    // One cold launch followed by alternating pairs AB, BA, AB...
    const position = sequence++;
    const fresh = position >= 0 && [0, 3].includes(position % 4);
    if (url !== origin + '/dynamic' || !Array.isArray(robotsPolicy?.rules) ||
        actions.length !== 1 || actions[0].milliseconds !== 500) throw Error('unexpected request');
    const launching = fresh || !pooled;
    browser = launching ? await chromium.launch() : pooled;
    if (!fresh) pooled = browser;
    context = await browser.newContext({serviceWorkers:'block',acceptDownloads:false});
    await context.routeWebSocket('**/*', socket => socket.close());
    await context.route('**/*', route => route.request().url() === url && route.request().isNavigationRequest()
      ? route.fulfill({body:fixed(), contentType:'text/html; charset=utf-8',status:200}) : route.abort());
    const page = await context.newPage();
    await page.goto(url,{timeout:5000,waitUntil:'load'});
    await page.waitForTimeout(500);
    if (!await page.evaluate(() => {
      if (document.cookie || localStorage.length) return false;
      document.cookie = 'trial=1';
      localStorage.setItem('trial','1');
      return document.cookie === 'trial=1' && localStorage.length === 1;
    })) throw Error('context leak');
    const html = await page.content();
    const layout = (await page.evaluate(readLayout,{limit:2000000,html}))?.layout;
    await context.close();
    context = null;
    if (fresh) await browser.close();
    browser = null;
    console.log(JSON.stringify({fresh,launching,renderMs:performance.now()-start}));
    res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify({url,html,statusCode:200,layout}));
  } catch {
    if (context) await context.close().catch(()=>{});
    if (browser && browser!==pooled) await browser.close().catch(()=>{});
    res.writeHead(500).end();
  } finally { active = false; }
});
server.listen(Number(process.env.PORT || 3000), process.env.TRIAL_CONTAINER === '1' ? '0.0.0.0' : '127.0.0.1');
process.on('SIGTERM',async()=>{server.close(); if(pooled) await pooled.close();});
