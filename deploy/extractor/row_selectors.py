# SPDX-License-Identifier: AGPL-3.0-or-later
"""Optional selectors over a public DOM. A field sees a detached row only."""
from copy import deepcopy
import re
from urllib.parse import unquote, urlsplit

from lxml import etree, html
from lxml.cssselect import CSSSelector

PUBLIC = {"href", "src", "alt", "title", "lang", "datetime", "itemprop", "data-sku", "data-product-id"}
STRUCTURAL = {"id", "class", "role"}
PRIVATE = {"script", "style", "noscript", "template", "input", "textarea", "select", "option",
           "iframe", "object", "embed", "meta", "link", "base", "head"}
HIDDEN = re.compile(r"(?:^|;)\s*(?:display\s*:\s*none|visibility\s*:\s*hidden)\b", re.I)


def public_url(value):
    if not value or re.search(r"[?#\\\s\x00-\x1f\x7f]", unquote(value)):
        return False
    try:
        url = urlsplit(value)
        return (url.scheme in ("", "http", "https") and url.username is None
                and (not url.scheme or url.hostname is not None))
    except ValueError:
        return False


def public_document(markup):
    root = html.document_fromstring(markup, parser=html.HTMLParser(no_network=True, remove_comments=True))
    for node in list(root.iter()):
        if (node.tag in PRIVATE or "hidden" in node.attrib or "inert" in node.attrib
                or node.get("aria-hidden", "").lower() == "true" or HIDDEN.search(node.get("style", ""))):
            if node is root:
                raise ValueError
            node.drop_tree()
            continue
        for attr in list(node.attrib):
            if attr not in PUBLIC and attr not in STRUCTURAL:
                del node.attrib[attr]
            elif attr in {"href", "src"} and not public_url(node.get(attr)):
                del node.attrib[attr]
    return root


def compile_selector(syntax, expression, *, field=False):
    if not isinstance(expression, str) or not 1 <= len(expression.encode()) <= 512:
        raise ValueError
    if syntax == "css":
        return CSSSelector(expression, translator="html")
    if syntax != "xpath":
        raise ValueError
    if field and (not expression.startswith("./") or any(token in expression for token in
            ("..", "|", "ancestor::", "ancestor-or-self::", "following::", "preceding::", "parent::", "/@"))):
        raise ValueError
    return etree.XPath(expression)


def elements(selector, root):
    result = selector(root)
    if not isinstance(result, list) or any(not isinstance(n, etree._Element) for n in result):
        raise ValueError
    return result


def paths(node, row=None):
    """Use tag names and same-tag positions only, never page IDs or attribute values."""
    if node is row:
        return {"css": ":scope", "xpath": "./self::*"}
    css, xpath = [], []
    while node is not row:
        if node is None or not re.fullmatch(r"[a-z][a-z0-9_-]*", node.tag):
            return None
        position = 1 + sum(1 for _ in node.itersiblings(node.tag, preceding=True))
        css.append(f"{node.tag}:nth-of-type({position})")
        xpath.append(f"{node.tag}[{position}]")
        node = node.getparent()
    result = {"css": (":scope > " if row is not None else "") + " > ".join(reversed(css)),
              "xpath": ("./" if row is not None else "/") + "/".join(reversed(xpath))}
    if any(len(expr.encode()) > 512 for expr in result.values()):
        return None
    return result


def value_of(node, attribute):
    if attribute:
        if (attribute == "href" and node.tag != "a") or (attribute == "src" and node.tag != "img"):
            return None
        return node.get(attribute) or None
    return " ".join(node.text_content().split()) or None


def extract(markup, syntax, selector, fields, validator, *, attributes, generate):
    if (not isinstance(attributes, dict) or not attributes.keys() <= fields.keys()
            or not all(attr in PUBLIC for attr in attributes.values())):
        raise ValueError
    if any(not 1 <= len(name.encode()) <= 64 for name in fields):
        raise ValueError
    document = public_document(markup)
    matches = elements(compile_selector(syntax, selector), document)
    compiled = {k: compile_selector(syntax, expr, field=True) for k, expr in fields.items()}
    rows = []
    for position, original in enumerate(matches[:50], 1):
        row = deepcopy(original)
        values, selectors = {}, {}
        for name, select in compiled.items():
            found = elements(select, row)
            node = found[0] if found else None
            values[name] = value_of(node, attributes.get(name)) if node is not None else None
            if generate and node is not None:
                selectors[name] = paths(node, row)
        result = {"position": position, "values": values, "valid": validator.is_valid(values)}
        if generate:
            result["selectors"] = {"row": paths(original), "fields": selectors}
        rows.append(result)
    return {"rows": rows, "truncated": len(matches) > 50}
