# SPDX-License-Identifier: AGPL-3.0-or-later
"""Match roles inside a row. Stored records contain only numbers and nulls."""
from hashlib import sha256
import re


def token(value):
    if not value:
        return 0
    return int.from_bytes(sha256(value.encode()).digest()[:8], "big")


def identity(node):
    for attr in ("data-sku", "data-product-id"):
        value = node.get(attr, "")
        if re.fullmatch(r"[A-Za-z0-9_.-]{1,80}", value):
            return token(attr + "=" + value)
    return 0


def value_kind(value):
    if not value:
        return 0
    if re.fullmatch(r"[+-]?[0-9]+(?:[,.][0-9]+)*", value):
        return 1
    if re.fullmatch(r"(?:[$¥￥€£]\s*[0-9,.]+|[0-9,.]+\s*(?:円|USD|EUR|JPY))", value):
        return 2
    if re.fullmatch(r"\d{4}-\d\d-\d\d.*", value):
        return 3
    return 4


def tag(element):
    return token(element.tag) if element is not None else 0


def shape(node, value):
    classes = " ".join(sorted(node.get("class", "").split()))
    return [tag(node), tag(node.getparent()), tag(node.getprevious()), tag(node.getnext()),
            token(classes), token(node.get("itemprop")), token(" ".join(c.tag for c in node)),
            value_kind(value)]


def match_rows(document, selected, model):
    """A changed row selector needs a stable public product identifier."""
    if selected:
        for row in selected[:50]:
            prior = [s for s in model if s["id"] == identity(row) and s["tag"] == tag(row)]
            # Without a key, recovery is safe only for a shared field layout.
            saved = prior[0] if prior and all(s == prior[0] for s in prior) else None
            yield row, saved, "exact"
        return
    candidates = {}
    for node in document.iter():
        key = identity(node)
        if key:
            candidates.setdefault((key, tag(node)), []).append(node)
    for saved in model:
        found = candidates.get((saved["id"], saved["tag"]), [])
        if len(found) == 1:
            yield found[0], saved, "relocated"
        else:
            yield None, saved, "ambiguous" if found else "missing"


def score(expected, candidate):
    if expected[0] != candidate[0] or expected[5] and expected[5] != candidate[5]:
        return 0
    # One persistent class or semantic role can survive a move. A class
    # change needs support from both hierarchy and neighboring elements.
    return sum(weight for weight, left, right in zip((2, 2, 2, 5, 7, 1), expected[1:], candidate[1:])
               if left and left == right)


def recover(row, saved):
    if saved is None:
        return None, "missing"
    best, runner_up, selected = 0, 0, None
    for node in row.iterdescendants():
        if tag(node) != saved[0]:
            continue
        points = score(saved, shape(node, None))
        if points > best:
            best, runner_up, selected = points, best, node
        elif points > runner_up:
            runner_up = points
    if best < 4:
        return None, "missing"
    if best == runner_up:
        return None, "ambiguous"
    if best - runner_up <= 2:
        return None, "near_tie"
    return selected, "relocated"
