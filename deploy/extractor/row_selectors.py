# SPDX-License-Identifier: AGPL-3.0-or-later
"""Optional selectors over a public DOM. A field sees a detached row only."""
from copy import deepcopy
import json
import re
from urllib.parse import unquote, urlsplit

from lxml import etree, html
from lxml.cssselect import CSSSelector

from row_recovery import Shape, field_role, identity, match_rows, product, recover, shape, tag, value_kind

RESPONSE_LIMIT = 120_000

PUBLIC = {"href", "src", "alt", "title", "lang", "datetime", "itemprop", "data-sku", "data-product-id"}
# These support ordinary selectors, never attribute extraction or retention.
STRUCTURAL = {"id", "class", "role", "aria-label", "itemtype", "itemscope", "rel", "scope",
              "data-field", "data-type", "data-testid", "data-id", "data-role", "data-test"}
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


def restrict_products(row):
    # Work on an isolated fragment so a nested card can still be a row itself.
    if key := identity(row):
        for child in list(row.iterdescendants()):
            if identity(child) not in (0, key):
                child.drop_tree()
    return row


def public_fragment(element):
    fragment = str(element.html_content)
    # Both the outer row and a conflicting descendant must carry a product
    # identifier. Most fragments can pass straight to the existing text parser.
    if fragment.count("data-sku") + fragment.count("data-product-id") < 2 or not identity(element.attrib):
        return fragment
    node = html.fromstring(fragment, parser=html.HTMLParser(no_network=True))
    return html.tostring(restrict_products(node), encoding="unicode")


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


def extract(markup, syntax, selector, fields, validator, *, attributes, generate, capture, model):
    if (not isinstance(attributes, dict) or not attributes.keys() <= fields.keys()
            or not all(attr in PUBLIC for attr in attributes.values())):
        raise ValueError
    if any(not 1 <= len(name.encode()) <= 64 for name in fields):
        raise ValueError
    if model is not None and (capture or not 1 <= len(model) <= 50):
        raise ValueError
    document = public_document(markup)
    matches = elements(compile_selector(syntax, selector), document)
    compiled = {k: compile_selector(syntax, fields[k], field=True) for k in sorted(fields)}
    rows, learned = [], []
    remaining = RESPONSE_LIMIT
    adaptive = capture or model is not None
    for position, (original, prior, match) in enumerate(match_rows(document, matches, model or []), 1):
        row = restrict_products(deepcopy(original)) if original is not None else None
        values, selectors, decisions, patterns = {}, {}, {}, []
        row_bytes = 0
        for i, (name, select) in enumerate(compiled.items()):
            saved = Shape(*prior["fields"][i]) if prior and prior["fields"][i] else None
            found = elements(select, row) if row is not None else []
            if row is None:
                node, reason = None, match
            elif not found:
                node, reason = recover(row, saved)
            elif adaptive and len(found) > 1:
                node, reason = None, "ambiguous"
            else:
                node, reason = found[0], "exact"
            value = value_of(node, attributes.get(name)) if node is not None else None
            # A nested selector can repeat a large value across many fields
            # and rows. Stop before retaining it or computing its shape.
            if value is not None:
                row_bytes += len(value.encode())
                if row_bytes > remaining:
                    raise OverflowError
            if value is None and node is not None:
                reason = "missing"
            elif saved and value is not None and product(node) != saved.product:
                value, reason = None, "identity_mismatch"
            elif saved and value is not None and saved.role and field_role(node) not in (0, saved.role):
                value, reason = None, "role_mismatch"
            elif saved and value is not None and value_kind(value) != saved.kind:
                value, reason = None, "type_mismatch"
            if value is not None and generate:
                selectors[name] = paths(node, row)
            values[name], decisions[name] = value, reason
            if capture:
                patterns.append(shape(node, value) if value is not None else None)

        if adaptive:
            for error in list(validator.iter_errors(values)):
                if error.path and error.path[0] in values and values[error.path[0]] is not None:
                    name = error.path[0]
                    values[name], decisions[name] = None, "type_mismatch"
                    selectors.pop(name, None)
                    if capture:
                        patterns[list(compiled).index(name)] = None
        result = {"position": position, "values": values, "valid": validator.is_valid(values)}
        if adaptive:
            result.update(row_match=match, decisions=decisions)
        if generate and original is not None:
            result["selectors"] = {"row": paths(original), "fields": selectors}
        if capture:
            learned.append({"id": identity(original), "tag": tag(original), "fields": patterns})
            remaining -= len(json.dumps(learned[-1]).encode())
        remaining -= len(json.dumps(result, ensure_ascii=False).encode())
        if remaining < 0:
            raise OverflowError
        rows.append(result)
    result = {"rows": rows, "truncated": len(matches) > 50}
    if capture:
        result["model"] = learned
    return result
