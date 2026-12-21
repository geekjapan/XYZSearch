
import { randomBytes } from 'node:crypto';
import { constants as fileFlags, open as openFile } from 'node:fs/promises';
import type { LookupFunction } from 'node:net';
import { readLayout } from './visibility.cjs';
import { AccessibleControls, SessionInputs, TargetChanged, accessPrompt, sessionHTML, validAccessibility, validTarget } from './accessibility.cjs';

if (ALLOW_LOCAL_WEBHOOKS || PROXY_SERVER) {
  throw new Error('The browser worker requires direct, public-only network access');
}

const resolvePublic: LookupFunction = (hostname, options, callback) => {
  lookup(hostname, { ...options, all: true }).then(addresses => {
    if (!addresses.length || addresses.some(a => IPAddr.parse(a.address).range() !== 'unicast')) {
      callback(new Error('Blocked internal address'), []);
    } else if (options.all) {
      callback(null, addresses);
    } else {
      callback(null, addresses[0].address, addresses[0].family);
    }
  }, err => callback(err, []));
};

const publicLookup = resolvePublic as typeof import("node:dns").lookup;

const lifetime = Math.min(600000, Math.max(1000, Number(process.env.XYZ_BROWSER_TTL_MS) || 120000));
type Session = {
  owner: string;
  page: Page;
  initialStatus: number;
  checkAccess: () => void;
  accessibility?: AccessibleControls;
  inputs: SessionInputs;
  cdp: import('playwright').CDPSession;
  readonly robotsHeaders: Promise<string[] | undefined>;
  readonly reloadStatus?: Promise<number | undefined>;
  initialDocument?: { url: string; contentType?: string };
  security: ContextSecurityState;
  state: 'idle' | 'busy' | 'closed';
  expire: NodeJS.Timeout;
};
const sessions = new Map<string, Session>();

async function dispose(id: string) {
  const session = sessions.get(id);
  if (!session) return;
  sessions.delete(id);
  session.state = 'closed';
  clearTimeout(session.expire);
  session.accessibility?.clear();
  session.inputs.clear();
  await session.page.context().close().catch(() => {});
  pageSemaphore.release();
}

function validInitialHeaders(value: unknown): value is Record<string, string> {
  return !!value && typeof value === 'object' && !Array.isArray(value) &&
    Object.entries(value).every(([name, header]) => name === 'strict-transport-security' &&
      typeof header === 'string' && /^[\x20-\x7e]{1,256}$/.test(header));
}

async function readInitialDocument(url: string, token: unknown) {
  if (typeof token !== 'string' || !/^[a-f0-9]{32}$/.test(token)) return;
  const target = new URL(url);
  if (target.href !== url || target.protocol !== 'https:' || /[?#]/.test(url) ||
      AD_SERVING_DOMAINS.some(domain => target.hostname.includes(domain))) return;

  const directory = process.env.XYZ_RENDER_DIR || '/run/xyz-render';
  const limit = 512 * 1024;
  try {
    const file = await openFile(`${directory}/${token}`, fileFlags.O_RDONLY | fileFlags.O_NOFOLLOW | fileFlags.O_NONBLOCK);
    try {
      const stat = await file.stat();
      const age = Date.now() - Math.floor(stat.mtimeMs);
      // Each UTF-8 byte can expand to six bytes in JSON, plus the URL and headers.
      if (!stat.isFile() || stat.size > 6 * limit + 32768 || age < 0 || age > 15000) return;
      const text = new TextDecoder('utf-8', { fatal: true }).decode(await file.readFile());
      const document: Record<string, unknown> = JSON.parse(text);
      if (document.url !== url || typeof document.html !== 'string' || !document.html ||
          Buffer.byteLength(document.html) > limit || !validInitialHeaders(document.headers)) return;
      return { body: document.html, headers: document.headers };
    } finally {
      await file.close();
    }
  } catch {
    return;
  }
}

class DocumentUnavailable extends Error {
  readonly statusCode: number;
  readonly challenged: boolean;
  constructor(statusCode: number, challenged: boolean) {
    super('Document unavailable');
    this.statusCode = statusCode;
    this.challenged = challenged;
  }
}

// Remember a blocked main document across actions and delayed navigations.
// A blocked image or embedded frame does not determine access to the page.
function watchAccess(page: Page) {
  let denied: DocumentUnavailable | undefined;
  page.on('response', response => {
    if (!response.request().isNavigationRequest() || response.frame() !== page.mainFrame()) return;
    const challenged = response.headers()['cf-mitigated']?.trim().toLowerCase() === 'challenge';
    if (challenged || [401, 403, 429, 451].includes(response.status())) {
      denied ??= new DocumentUnavailable(response.status(), challenged);
    }
  });
  return () => { if (denied) throw denied; };
}

type BrowserPolicy = {
  origin: string;
  rules: { allow: boolean; pattern: string }[];
  delayMs: number;
  documentOnly?: boolean;
};

// Rust has already selected the applicable product groups and normalized the
// patterns. Match their literal runs without compiling site input as regex.
function browserAllowed(target: URL, policy: BrowserPolicy) {
  if (target.origin !== policy.origin || target.username || target.password) return false;
  const path = (target.pathname + target.search).replace(/%([0-9a-f]{2})/gi, (escape, hex) => {
    const char = String.fromCharCode(parseInt(hex, 16));
    return /[a-z0-9._~-]/i.test(char) ? char : escape.toUpperCase();
  });
  let best = -1, allowed = true;
  for (const { pattern, allow } of policy.rules) {
    if (pattern.length < best) continue;
    const anchored = pattern.endsWith('$');
    const parts = (anchored ? pattern.slice(0, -1) : pattern).split('*');
    if (!path.startsWith(parts[0])) continue;
    let end = parts[0].length;
    for (const part of parts.slice(1)) {
      end = path.indexOf(part, end);
      if (end < 0) break;
      end += part.length;
    }
    if (end < 0 || (anchored && (parts.length === 1 ? end !== path.length : !path.endsWith(parts[parts.length - 1])))) continue;
    allowed = allow || (pattern.length === best && allowed);
    best = pattern.length;
  }
  return allowed;
}

const browserPauses = new Map<string, number>();

async function reserveBrowserRequest(host: string, delay: number) {
  for (;;) {
    const now = Date.now();
    const pause = (browserPauses.get(host) ?? 0) - now;
    if (pause > 6000) return false;
    if (pause <= 0) {
      if (delay) browserPauses.set(host, now + delay);
      return true;
    }
    await new Promise(resolve => setTimeout(resolve, pause));
  }
}

// Playwright routes can miss the second request of an HTTP redirect. Pause
// each Chromium request before the existing DNS and socket checks continue.
async function guardBrowser(page: Page, security: ContextSecurityState, url: string,
                            policy: BrowserPolicy, renderOnly: boolean) {
  const checked = new URL(url);
  checked.hash = '';
  if (!policy || policy.origin !== checked.origin || !Array.isArray(policy.rules) ||
      !Number.isInteger(policy.delayMs) || policy.delayMs < 0 || policy.delayMs > 6000 ||
      policy.rules.some(r => typeof r.allow !== 'boolean' || typeof r.pattern !== 'string') ||
      !browserAllowed(checked, policy)) throw new Error('Unknown or restricted browser target');
  for (const [host, until] of browserPauses) if (until <= Date.now()) browserPauses.delete(host);
  if (browserPauses.size >= 512 && !browserPauses.has(checked.hostname)) throw new Error('Browser busy');
  const cdp = await page.context().newCDPSession(page);
  const { frameTree } = await cdp.send('Page.getFrameTree');
  cdp.on('Fetch.requestPaused', async event => {
    const main = event.resourceType === 'Document' && event.frameId === frameTree.frame.id;
    const { request, requestId } = event;
    try {
      const target = new URL(request.url);
      if (browserAllowed(target, policy) && (main || !policy.documentOnly) &&
          (!main || !renderOnly || (target.href === checked.href && request.method === 'GET' && !event.redirectedRequestId)) &&
          await reserveBrowserRequest(checked.hostname, policy.delayMs)) {
        await cdp.send('Fetch.continueRequest', { requestId });
        return;
      }
    } catch { /* A failed check leaves the request paused. */ }
    if (main) security.blockedNavigationRequestUrl = request.url;
    await cdp.send('Fetch.failRequest', { requestId, errorReason: 'BlockedByClient' }).catch(() => {});
  });
  page.on('response', response => {
    if (response.status() !== 429 && response.status() !== 503) return;
    const hint = response.headers()['retry-after']?.trim();
    if (!hint) return;
    const until = /^\d+$/.test(hint) ? Date.now() + Number(hint) * 1000 : Date.parse(hint);
    if (until > (browserPauses.get(checked.hostname) ?? Date.now())) browserPauses.set(checked.hostname, until);
  });
  await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*', requestStage: 'Request' }] });
  return cdp;
}

async function createSession(owner: string, url: string, renderOnly: boolean, token: unknown, policy: BrowserPolicy) {
  await assertSafeTargetUrl(url);
  if (new URL(url).username || new URL(url).password) throw new InsecureConnectionError(url, 'credentials');
  if (pageSemaphore.getAvailablePermits() === 0) return;
  await pageSemaphore.acquire();
  let context: BrowserContext | undefined;
  try {
    const { context: fresh, securityState } = await createContext();
    context = fresh;
    await context.routeWebSocket('**/*', socket => socket.close());
    const page = await context.newPage();
    const checkAccess = watchAccess(page);
    const cdp = await guardBrowser(page, securityState, url, policy, renderOnly);
    page.setDefaultTimeout(5000);
    context.on('page', popup => void popup.close().catch(() => {}));
    const initial = await readInitialDocument(url, token);
    let robotsHeaders: Session['robotsHeaders'] = Promise.resolve([]);
    page.on('response', response => {
      if (response.request().isNavigationRequest() && response.frame() === page.mainFrame()) {
        robotsHeaders = response.headerValues('x-robots-tag').catch(() => undefined);
      }
    });
    let reloadStatus: Session['reloadStatus'];
    if (initial) {
      await page.route(target => target.href === url, (route, request) => {
        if (request.url() !== url || !request.isNavigationRequest() || request.frame() !== page.mainFrame() ||
            request.method() !== 'GET' || request.redirectedFrom()) return route.fallback();
        // History updates also emit framenavigated. Only a new document request replaces the checked page.
        page.on('request', next => {
          if (next === request || !next.isNavigationRequest() || next.frame() !== page.mainFrame()) return;
          if (next.url() !== url || next.method() !== 'GET' || next.redirectedFrom()) {
            securityState.blockedNavigationRequestUrl = next.url();
            return;
          }
          // The guarded request is still paused here. Bind its load to this exact request.
          reloadStatus = page.waitForNavigation({ waitUntil: 'load' }).then(
            response => response?.request() === next && response.ok() ? response.status() : undefined,
            () => undefined,
          );
        });
        return route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', ...initial });
      }, { times: 1 });
    }
    const response = await page.goto(url, { waitUntil: 'load', timeout: renderOnly ? 11000 : 15000 });
    checkAccess();
    if (!response?.ok() || securityState.blockedNavigationRequestUrl) throw new Error('Navigation failed');
    if (renderOnly && (response.request().redirectedFrom() || response.url() !== url)) {
      throw new Error('Render target changed');
    }
    const id = randomBytes(16).toString('hex');
    const contentType = response.headers()['content-type'];
    const session: Session = {
      owner, page, cdp, checkAccess, inputs: new SessionInputs(), initialStatus: response.status(), security: securityState, state: 'idle',
      get robotsHeaders() { return robotsHeaders; },
      get reloadStatus() { return reloadStatus; },
      initialDocument: { url: response.url(), contentType: contentType && Buffer.byteLength(contentType) <= 512 ? contentType : undefined },
      expire: setTimeout(() => void dispose(id), lifetime),
    };
    page.on('framenavigated', frame => {
      if (frame === page.mainFrame()) {
        session.initialDocument = undefined;
        session.accessibility?.clear();
      }
    });
    sessions.set(id, session);
    page.once('close', () => void dispose(id));
    return id;
  } catch (err) {
    await context?.close().catch(() => {});
    pageSemaphore.release();
    throw err;
  }
}

async function snapshot(session: Session, persistent: boolean, options: unknown) {
  const { page, security, reloadStatus, robotsHeaders } = session;
  const xRobotsTag = await robotsHeaders;
  if (!xRobotsTag) throw new Error('Missing navigation headers');
  const statusCode = reloadStatus ? await reloadStatus : session.initialStatus;
  session.checkAccess();
  if (!statusCode) throw new Error('Reload failed');
  if (security.blockedNavigationRequestUrl) throw new Error('Navigation blocked');
  const url = page.url();
  await assertSafeTargetUrl(url);
  const html = await page.content();
  if (Buffer.byteLength(html) > 2000000) throw new Error('Page too large');
  const snapshot = await page.evaluate(readLayout, { limit: 2000000, html });
  const safe = persistent ? await sessionHTML(page, session.inputs) : { html, title: await page.title() };
  const accessibility = options === undefined ? undefined :
    await (session.accessibility ??= new AccessibleControls(page, session.cdp, session.inputs)).take(options);
  session.checkAccess();
  if (security.blockedNavigationRequestUrl || session.robotsHeaders !== robotsHeaders || session.reloadStatus !== reloadStatus ||
      page.url() !== url || session.state === 'closed') {
    throw new Error('Page changed during read');
  }
  return { url, ...safe, statusCode, xRobotsTag, layout: snapshot?.layout, accessibility };
}

type BrowserAction =
  | { type: 'click'; selector?: string; target?: unknown }
  | { type: 'write'; selector?: string; target?: unknown; text: string }
  | { type: 'press'; selector?: string; target?: unknown; key: string }
  | { type: 'scroll'; direction?: 'up' | 'down' }
  | { type: 'wait'; selector: string }
  | { type: 'wait'; milliseconds: number }
  | { type: 'scrape' };

const keys = ['Enter', 'Tab', 'Escape', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight',
              'Backspace', 'Space', 'PageUp', 'PageDown', 'Home', 'End'];

function validAction(value: unknown): value is BrowserAction {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const { type, selector, target, text, key, direction, milliseconds } = value as Record<string, unknown>;
  if (selector !== undefined && (typeof selector !== 'string' || !selector.trim() ||
      Buffer.byteLength(selector) > 512 || selector.includes('>>'))) return false;
  if (target !== undefined && (selector !== undefined || !validTarget(target))) return false;
  const only = (...fields: string[]) => Object.keys(value).every(k => k === 'type' || fields.includes(k));
  switch (type) {
    case 'click': return only('selector', 'target') && (!!selector || !!target);
    case 'write': return only('selector', 'target', 'text') && typeof text === 'string' && Buffer.byteLength(text) <= 4096;
    case 'press': return only('selector', 'target', 'key') && typeof key === 'string' && keys.includes(key);
    case 'scroll': return only('direction') && (direction === undefined || direction === 'up' || direction === 'down');
    case 'wait': return (only('selector') && !!selector) || (only('milliseconds') &&
      typeof milliseconds === 'number' && Number.isInteger(milliseconds) && milliseconds >= 0 && milliseconds <= 5000);
    case 'scrape': return only();
    default: return false;
  }
}

function validActions(actions: unknown): actions is BrowserAction[] {
  return Array.isArray(actions) && actions.length <= 12 && actions.every(validAction) &&
    actions.reduce((n, a) => n + ('milliseconds' in a ? a.milliseconds : 0), 0) <= 10000;
}

async function waitForAutoSnapshot(page: Page, timeout: number) {
  // A pending navigation can stall the document's execution context past its timeout.
  const deadline = page.waitForTimeout(timeout);
  await Promise.race([
    deadline,
    page.waitForFunction(() => new Promise<boolean>(resolve => {
      const check = () => {
        const body = document.body;
        if (body?.getClientRects().length && body.innerText.replace(/\s/g, '').length >= 200) {
          observer.disconnect();
          resolve(true);
        }
      };
      let timer = setTimeout(check, 100);
      const observer = new MutationObserver(() => {
        clearTimeout(timer);
        timer = setTimeout(check, 100);
      });
      observer.observe(document, { subtree: true, childList: true, characterData: true, attributes: true });
    }), undefined, { timeout }).catch(() => deadline),
  ]);
}

async function checkPrompt(session: Session) {
  const status = await session.page.evaluate(accessPrompt);
  session.checkAccess();
  if (status) throw new DocumentUnavailable(status, status === 200);
}

async function execute(session: Session, actions: BrowserAction[], autoSnapshot: boolean,
                       persistent: boolean, options: unknown) {
  const { page } = session;
  const target = (selector?: string) => page.locator('css=' + (selector ?? ':focus'));
  for (const action of actions) {
    session.checkAccess();
    if (session.security.blockedNavigationRequestUrl) throw new Error('Navigation blocked');
    if (action.type !== 'wait' && action.type !== 'scrape') await checkPrompt(session);
    if ('target' in action && action.target !== undefined) {
      if (!session.accessibility) throw new TargetChanged();
      const handle = await session.accessibility.target(action.target);
      try {
        await checkPrompt(session);
        if (action.type === 'click') await handle.click();
        else if (action.type === 'write') {
          if (persistent) await session.inputs.beforeWrite(handle, action.text);
          await handle.fill(action.text);
        }
        else await handle.press(action.key);
      } finally {
        await handle.dispose().catch(() => {});
      }
      continue;
    }
    switch (action.type) {
      case 'click': await target(action.selector).click(); break;
      case 'write': {
        const editor = target(action.selector);
        if (persistent) await session.inputs.beforeWrite(editor, action.text);
        await editor.fill(action.text);
        break;
      }
      case 'press':
        if (action.selector) await target(action.selector).press(action.key);
        else await page.keyboard.press(action.key);
        break;
      case 'scroll': await page.mouse.wheel(0, action.direction === 'up' ? -700 : 700); break;
      case 'wait':
        if ('selector' in action) await target(action.selector).waitFor();
        else if (autoSnapshot) {
          await waitForAutoSnapshot(page, action.milliseconds);
        } else await page.waitForTimeout(action.milliseconds);
        break;
      case 'scrape': await page.waitForLoadState('domcontentloaded'); break;
    }
  }
  if (persistent) await checkPrompt(session);
  return snapshot(session, persistent, options);
}

app.post('/session/:operation', async (req: Request, res: Response) => {
  const { owner, url, accessibility } = req.body ?? {};
  const operation = req.params.operation;
  const renderOnly = operation === 'scrape' && req.body?.renderOnly === true;
  const opening = operation === 'create' || operation === 'scrape';
  const actions = operation === 'interact' || operation === 'scrape' ? req.body?.actions : [];
  if (typeof operation !== 'string' || typeof owner !== 'string' || owner.length > 256 ||
      !['create', 'close', 'interact', 'scrape'].includes(operation) ||
      (opening && (typeof url !== 'string' || url.length > 4096)) || !validActions(actions) ||
      (operation === 'scrape' && actions.some(action => 'target' in action)) ||
      (accessibility !== undefined && (!['create', 'interact'].includes(operation) || !validAccessibility(accessibility)))) {
    res.status(400).json({ error: 'Invalid request' });
    return;
  }
  let id: string | undefined;
  try {
    const wait = actions[0];
    const autoSnapshot = renderOnly && owner === 'renderer' && req.body.autoSnapshot === true &&
      actions.length === 1 && wait.type === 'wait' && 'milliseconds' in wait && wait.milliseconds === 500;
    const token = autoSnapshot ? req.body.initialDocument : undefined;
    id = opening ? await createSession(owner, url, renderOnly, token, req.body.robotsPolicy) : req.body.id;
    if (opening && !id) {
      res.status(503).json({ error: 'Browser busy' });
      return;
    }
    const session = id && sessions.get(id);
    if (!id || !session || session.owner !== owner) {
      res.status(404).json({ error: 'Session not found' });
      return;
    }
    if (operation === 'close') {
      await dispose(id);
      res.json({ closed: true });
      return;
    }
    if (session.state !== 'idle') {
      res.status(409).json({ error: 'Session busy' });
      return;
    }
    session.state = 'busy';
    const current = id;
    const timer = setTimeout(() => void dispose(current), 20000);
    try {
      const { statusCode, ...result } = await execute(session, actions, autoSnapshot, operation !== 'scrape', accessibility);
      const original = session.initialDocument;
      if (operation === 'scrape' || res.destroyed) await dispose(id);
      else session.state = 'idle';
      if (renderOnly) {
        if (result.url !== url) throw new Error('Render target changed');
        res.json({ ...result, statusCode });
      } else if (operation === 'scrape' && original && original.url === result.url &&
                 actions.length > 0 && actions.every(action => action.type === 'wait')) {
        res.json({ ...result, http: { status_code: statusCode, content_type: original.contentType } });
      } else {
        res.json(operation === 'scrape' ? result : { id, ...result });
      }
    } catch (error) {
      if (error instanceof TargetChanged && operation === 'interact' && sessions.has(id) && !res.destroyed) {
        session.state = 'idle';
        res.status(422).json({ error: 'Target missing, changed or ambiguous' });
        return;
      }
      throw error;
    } finally {
      clearTimeout(timer);
    }
  } catch (error) {
    if (id) await dispose(id);
    if (error instanceof DocumentUnavailable) {
      res.status(502).json({ error: error.message, statusCode: error.statusCode, challenged: error.challenged });
      return;
    }
    res.status(error instanceof InsecureConnectionError ? 403 : 502).json({ error: 'Browser operation failed' });
  }
});
