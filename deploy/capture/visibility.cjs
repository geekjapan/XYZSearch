// SPDX-License-Identifier: AGPL-3.0-or-later
// Playwright serializes this function into the page. Send positions, never
// hidden strings, and leave the DOM used for raw HTML and selectors intact.
exports.readLayout = function readLayout({ limit, html }) {
  const source = document.documentElement.outerHTML;
  if (typeof source !== 'string' || source.length > limit) return null;
  const snapshot = html === undefined ? { html: source } : {};
  if (html !== undefined && !html.includes(source)) return snapshot;
  try {
    const nodes = document.querySelectorAll('html, body, body *');
    if (nodes.length > 20000) return snapshot;
    const rows = [];
    let length = 0;
    for (const node of nodes) {
      const tag = node.localName;
      if (!/^[a-zA-Z0-9_-]+$/.test(tag)) return snapshot;
      let state = '+';
      // Metadata and a formula's TeX annotation have their own readers.
      if (!['script', 'style', 'meta', 'link', 'template', 'annotation'].includes(tag)) {
        const css = getComputedStyle(node);
        const positioned = css.position === 'absolute' || css.position === 'fixed';
        if (css.display === 'none' || ['hidden', 'collapse'].includes(css.visibility) ||
            css.contentVisibility === 'hidden' || css.opacity === '0' || css.fontSize === '0px' ||
            css.clipPath === 'inset(50%)' || parseFloat(css.textIndent) <= -9999 ||
            (positioned && css.clip === 'rect(0px, 0px, 0px, 0px)')) {
          state = '-';
        } else if (positioned || css.transform !== 'none') {
          const box = node.getBoundingClientRect();
          const fixed = css.position === 'fixed';
          // Text below the fold is still readable. Scrolled text may be above it.
          if ((box.right < 0 && (fixed || box.right + scrollX < 0)) ||
              (box.bottom < 0 && (fixed || box.bottom + scrollY < 0)) ||
              (fixed && (box.left >= innerWidth || box.top >= innerHeight))) state = '-';
        }
      }
      const row = state + tag + ':' + node.childElementCount;
      length += row.length + 1;
      if (length > Math.min(128 * 1024, limit / 3)) return snapshot;
      rows.push(row);
    }
    return { ...snapshot, layout: rows.join(',') };
  } catch {
    return snapshot;
  }
};
