// SPDX-License-Identifier: AGPL-3.0-or-later
const { randomBytes } = require('node:crypto');

class TargetChanged extends Error {}
exports.TargetChanged = TargetChanged;

function record(value, fields) {
  return value && typeof value === 'object' && !Array.isArray(value) &&
    Object.keys(value).every(key => fields.includes(key));
}

exports.validAccessibility = function (options) {
  if (!record(options, ['scope', 'max_depth', 'max_items', 'max_chars', 'diff'])) return false;
  const { scope = 'body', max_depth = 8, max_items = 40, max_chars = 4096, diff = false } = options;
  const within = (n, max) => Number.isInteger(n) && n >= 1 && n <= max;
  return typeof scope === 'string' && scope.trim() !== '' && !scope.includes('>>') &&
    Buffer.byteLength(scope) <= 512 && typeof diff === 'boolean' &&
    within(max_depth, 16) && within(max_items, 80) && within(max_chars, 4096);
};

exports.validTarget = function (target) {
  return (record(target, ['ref']) && typeof target.ref === 'string' && /^[a-f0-9]{24}$/.test(target.ref)) ||
    (record(target, ['role', 'name']) && typeof target.role === 'string' && /^[a-z]{1,32}$/.test(target.role) &&
      typeof target.name === 'string' && target.name.trim() !== '' && [...target.name].length <= 160);
};

// Runs in the page. Only the worker keeps a handle to the observed elements.
// Positions are used to read ARIA snapshots, never to dispatch an action.
function observe(root, { depth, limit, prior }) {
  const elements = [], rows = [], endpoints = [];
  const matches = 'button,a[href],input,textarea,select,option,summary,[role]';
  const excluded = 'input[type=password i],input[type=file i],input[type=hidden i],[inert],[aria-hidden=true i]';
  function hidden(el) {
    const style = getComputedStyle(el);
    return el.matches(excluded) || el.isContentEditable || style.display === 'none' ||
      style.visibility !== 'visible' || style.opacity === '0' || style.contentVisibility === 'hidden';
  }
  // Compare destinations inside the page so query strings stay private.
  function endpoint(el) {
    if (el.matches('a[href]')) return JSON.stringify([el.href, el.target, el.download]);
    if (el.matches('button,input,select,textarea')) {
      return JSON.stringify([el.type, el.name, el.formAction, el.formMethod, el.form?.action, el.form?.method]);
    }
    return null;
  }
  function state(el) {
    const flags = {};
    if (el.matches(':disabled') || el.closest('[aria-disabled=true i]')) flags.disabled = true;
    if (el.matches('input[type=checkbox i],input[type=radio i]')) flags.checked = el.checked;
    if (el.indeterminate === true) flags.mixed = true;
    if (el.matches('option')) flags.selected = el.selected;
    if (el.matches('summary') && el.parentElement?.matches('details')) flags.expanded = el.parentElement.open;
    for (const key of ['expanded', 'pressed', 'checked', 'selected']) {
      const flag = el.getAttribute('aria-' + key);
      if (flag === 'mixed') flags.mixed = true;
      if (flag === 'true' || flag === 'false') flags[key] = flag === 'true';
    }
    return flags;
  }
  let visited = 0, truncated = false, stopped = false;
  function walk(el, path, level) {
    if (++visited > 2048) { truncated = stopped = true; return; }
    if (hidden(el)) return;
    if (el.matches(matches)) {
      if (elements.length === limit) { truncated = stopped = true; return; }
      const destination = endpoint(el);
      const index = prior?.root === root ? prior.elements.indexOf(el) : -1;
      const previous = index >= 0 && prior.endpoints[index] === destination ? index : -1;
      endpoints.push(destination);
      elements.push(el);
      rows.push({ path, state: state(el), previous });
    }
    if (level === depth) {
      if (el.childElementCount) truncated = true;
      return;
    }
    let ordinal = 0;
    for (const child of el.children) {
      if (stopped) break;
      walk(child, path + ' > :nth-child(' + (++ordinal) + ')', level + 1);
    }
  }
  function visibleRoot() {
    for (let el = root; el; el = el.parentElement) if (hidden(el)) return false;
    return root.isConnected;
  }
  if (visibleRoot()) walk(root, ':scope', 0);
  prior = undefined; // Do not retain a chain of previous snapshots.
  function live(index) {
    const el = elements[index], row = rows[index];
    if (!el?.isConnected || !visibleRoot() || (el !== root && root.querySelector(row.path) !== el)) return false;
    for (let node = el; node !== root; node = node.parentElement) if (hidden(node)) return false;
    return endpoint(el) === endpoints[index] && JSON.stringify(state(el)) === JSON.stringify(row.state);
  }
  return { root, elements, endpoints, rows, truncated, live };
}

const fields = 'input:not([type=radio i],[type=checkbox i],[type=submit i],[type=button i],[type=reset i]),textarea';
const roles = new Set(['button', 'link', 'checkbox', 'radio', 'textbox', 'searchbox', 'combobox', 'listbox',
  'option', 'switch', 'tab', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'slider', 'spinbutton', 'treeitem']);

async function describe(cdp, scope, paths) {
  if (!paths.length) return [];
  // Ask Chromium about each element itself. A subtree's first accessible
  // node may be a child, and its value may contain form data.
  const { root } = await cdp.send('DOM.getDocument', { depth: 0 });
  const { nodeId } = await cdp.send('DOM.querySelector', { nodeId: root.nodeId, selector: scope });
  const selector = paths.filter(path => path !== ':scope').join(',');
  const { nodeIds } = selector ? await cdp.send('DOM.querySelectorAll', { nodeId, selector }) : { nodeIds: [] };
  if (paths[0] === ':scope') nodeIds.unshift(nodeId);
  if (nodeIds.length !== paths.length) throw new TargetChanged();
  return Promise.all(nodeIds.map(async nodeId => {
    const { nodes } = await cdp.send('Accessibility.getPartialAXTree', { nodeId, fetchRelatives: false });
    const node = nodes[0], role = node?.role?.value, name = node?.name?.value;
    if (!node?.ignored && roles.has(role) && name?.trim()) return { role, name };
  }));
}

function changes(old, items, truncated) {
  const prior = new Map([...old].map(item => [item.ref, item]));
  const added = [], changed = [];
  for (const item of items) {
    const previous = prior.get(item.ref);
    if (!previous) added.push(item);
    else if (JSON.stringify(previous) !== JSON.stringify(item)) changed.push(item);
    prior.delete(item.ref);
  }
  return { mode: 'diff', added, removed: [...prior.keys()], changed, truncated };
}

// Retain only values touched by write actions, in worker memory. A new
// document may be on another origin. Never pass prior values into its JS.
exports.SessionInputs = class SessionInputs {
  #values = new Set();
  #bytes = 0;

  async beforeWrite(editor, text) {
    const previous = await editor.evaluate(el =>
      typeof el.value === 'string' ? el.value : el.isContentEditable ? el.textContent : '');
    for (const value of [previous, text]) {
      if (!value || this.#values.has(value)) continue;
      this.#bytes += Buffer.byteLength(value);
      // Fail before editing rather than forget an older value.
      if (this.#values.size >= 128 || this.#bytes > 65536) throw new Error('Input limit reached');
      this.#values.add(value);
    }
  }

  echoes(text) {
    for (const value of this.#values) if (text.includes(value)) return true;
    return false;
  }

  get empty() { return !this.#values.size; }

  clear() {
    this.#values.clear();
    this.#bytes = 0;
  }
};

exports.AccessibleControls = class AccessibleControls {
  constructor(page, cdp, inputs) {
    this.inputs = inputs;
    this.page = page;
    this.cdp = cdp;
    this.generation = 0;
  }

  clear() {
    this.generation++;
    if (this.previous) void this.previous.holder.dispose().catch(() => {});
    this.previous = undefined;
  }

  async take(options) {
    const { scope = 'body', max_depth = 8, max_items = 40, max_chars = 4096, diff = false } = options;
    const key = JSON.stringify([scope, max_depth, max_items, max_chars]);
    const old = this.previous?.key === key ? this.previous : undefined;
    const root = this.page.locator('css=' + scope);
    const generation = this.generation;
    let holder;
    try {
      if (await root.count() !== 1) throw new TargetChanged();
      holder = await root.evaluateHandle(observe, { depth: max_depth, limit: max_items, prior: old?.holder });
      let { rows, truncated } = await holder.evaluate(s => ({ rows: s.rows, truncated: s.truncated }));
      const descriptions = await describe(this.cdp, scope, rows.map(row => row.path));
      const safe = await root.evaluate((current, { s, names, fields }) => {
        if (s.root !== current || !s.rows.every((_, index) => s.live(index))) return null;
        const entered = Array.from(document.querySelectorAll(fields), field => field.value).filter(Boolean);
        return names.map(name => !!name && !entered.some(value => name.includes(value)));
      }, { s: holder, fields, names: descriptions.map(item => item?.name) });
      if (!safe || this.generation !== generation) throw new TargetChanged();
      const entries = new Map();
      let budget = max_chars;
      for (const [i, row] of rows.entries()) {
        if (!safe[i] || this.inputs.echoes(descriptions[i].name)) continue;
        const description = descriptions[i];
        const length = [...description.name].length;
        if (length > 160 || length > budget) { truncated = true; continue; }
        budget -= length;
        const ref = old?.entries.get(row.previous)?.ref ?? randomBytes(12).toString('hex');
        entries.set(i, { ref, ...description, state: row.state });
      }
      const items = [...entries.values()];
      const result = diff && old ? changes(old.entries.values(), items, truncated) :
        { mode: 'full', items, truncated };
      this.clear();
      this.previous = { key, root, holder, entries, scope };
      return result;
    } catch {
      await holder?.dispose().catch(() => {});
      throw new TargetChanged();
    }
  }

  async target(target) {
    const old = this.previous;
    if (!old) throw new TargetChanged();
    const candidates = [...old.entries].filter(([, item]) => target.ref ? item.ref === target.ref :
      item.role === target.role && item.name === target.name);
    if (candidates.length !== 1) throw new TargetChanged();
    const [index, item] = candidates[0];
    try {
      if (item.state.disabled || await old.root.count() !== 1) throw new TargetChanged();
      if (!target.ref) {
        const matches = this.page.getByRole(item.role, { name: item.name, exact: true });
        const exact = await matches.evaluateAll((nodes, { s, i }) => {
          const inside = nodes.filter(node => s.root.contains(node));
          return inside.length === 1 && inside[0] === s.elements[i];
        }, { s: old.holder, i: index });
        if (!exact) throw new TargetChanged();
      }
      const path = await old.holder.evaluate((s, i) => s.rows[i].path, index);
      const [current] = await describe(this.cdp, old.scope, [path]);
      if (current?.role !== item.role || current.name !== item.name) throw new TargetChanged();
      const handle = await old.root.evaluateHandle((root, { s, i }) =>
        s.root === root && s.live(i) ? s.elements[i] : null, { s: old.holder, i: index });
      if (old !== this.previous || !handle.asElement()) {
        await handle.dispose();
        throw new TargetChanged();
      }
      return handle.asElement();
    } catch {
      throw new TargetChanged();
    }
  }
};

// Only persistent sessions need the text and controls projection. Keep
// renderer and explicit raw scrape responses byte-for-byte unchanged.
function project({ fields, compare }) {
  const entered = new Set(Array.from(document.querySelectorAll(fields), field => field.value).filter(Boolean));
  // Import into an inert document. Cloning in the live page can run custom
  // element constructors and change the very page being read.
  const copy = document.implementation.createHTMLDocument('').importNode(document.documentElement, true);
  for (const input of copy.querySelectorAll('input,textarea')) input.removeAttribute('value');
  const editors = 'textarea,[contenteditable]:not([contenteditable=false i]),[role=textbox i],[role=searchbox i]';
  function echoed(text) {
    for (const value of entered) if (text.includes(value)) return true;
    return false;
  }
  const nodes = [];
  const walker = document.createTreeWalker(copy, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT | NodeFilter.SHOW_COMMENT);
  do {
    const node = walker.currentNode;
    if (node.nodeType === Node.COMMENT_NODE) {
      node.data = '';
    } else if (node.nodeType === Node.TEXT_NODE) {
      if (node.parentElement.closest(editors) || echoed(node.data)) node.data = '';
      else if (compare) nodes.push(node);
    } else if (entered.size || compare) {
      for (const attr of Array.from(node.attributes)) {
        if (echoed(attr.value)) node.removeAttributeNode(attr);
        else if (compare) nodes.push(attr);
      }
    }
    if (nodes.length > 100000) throw new Error('Too many fields');
  } while (walker.nextNode());
  const title = echoed(document.title) ? '' : document.title;
  if (!compare) return { html: copy.outerHTML, title };
  return { copy, nodes, title };
}

exports.sessionHTML = async (page, inputs) => {
  if (inputs.empty) return page.evaluate(project, { fields, compare: false });
  const holder = await page.evaluateHandle(project, { fields, compare: true });
  try {
    // Only the indices to suppress cross back into the browser.
    const strings = await holder.evaluate(s => s.nodes.map(n => n.nodeValue));
    const omit = [];
    for (const [index, text] of strings.entries()) if (inputs.echoes(text)) omit.push(index);
    const result = await holder.evaluate(({ copy, nodes, title }, omit) => {
      for (const index of omit) {
        const node = nodes[index];
        if (node.nodeType === Node.ATTRIBUTE_NODE) node.ownerElement.removeAttributeNode(node);
        else node.data = '';
      }
      return { html: copy.outerHTML, title };
    }, omit);
    if (inputs.echoes(result.title)) result.title = '';
    return result;
  } finally {
    await holder.dispose().catch(() => {});
  }
};

// Stop between actions even if a site updates the DOM without navigating.
exports.accessPrompt = function accessPrompt() {
  const title = document.title.trim().toLowerCase();
  const lead = (document.body?.innerText ?? '').trim().slice(0, 512).toLowerCase();
  const challenge = /^(please )?((verify|confirm|prove) (that )?(you are|you're) (a human|human|not a robot)|are you a robot|prove your humanity|(complete|solve) the (captcha|verification|security check)|checking your browser|checking if the site connection is secure|enable javascript and cookies to continue|人間(であること|かどうか)を確認|ロボットで(は)?ないことを確認|私はロボットではありません|ブラウザを確認しています)/;
  const prompt = lead.replace(/^(captcha|security check|human verification|just a moment|本人確認)[.!…。\s]*\n+/, '');
  if (challenge.test(title) || challenge.test(prompt) ||
      /^(just a moment|security check|human verification|本人確認)[.!…。\s]*$/.test(title) ||
      document.querySelector('#challenge-form')) return 200;
  const login = /^(sign in|log in|login|ログイン)/;
  if (document.querySelector('input[type=password i]') && (login.test(title) || login.test(lead))) return 401;
  return 0;
};
