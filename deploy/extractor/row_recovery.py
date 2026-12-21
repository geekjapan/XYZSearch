# SPDX-License-Identifier: AGPL-3.0-or-later
"""Match roles inside a row. Stored records contain only numbers and nulls."""
from hashlib import sha256
import re
from typing import NamedTuple


class Shape(NamedTuple):
    tag: int
    parent: int
    previous: int
    following: int
    classes: int
    role: int
    children: int
    product: int
    kind: int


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


def product(node):
    while node is not None:
        if key := identity(node):
            return key
        node = node.getparent()
    return 0


def field_role(node):
    return token(next((k + "=" + node.get(k) for k in ("itemprop", "data-field", "data-role")
                       if node.get(k)), ""))


def shape(node, value):
    classes = " ".join(sorted(node.get("class", "").split()))
    return Shape(tag(node), tag(node.getparent()), tag(node.getprevious()), tag(node.getnext()),
                 token(classes), field_role(node), token(" ".join(c.tag for c in node)),
                 product(node), value_kind(value))


def match_rows(document, selected, model):
    """A changed row selector needs a stable public product identifier."""
    if selected:
        for row in selected[:50]:
            prior = [s for s in model if s["id"] == identity(row) and s["tag"] == tag(row)]
            # Without a key, recovery is safe only for a shared field layout.
            saved = prior[0] if prior and all(s == prior[0] for s in prior) else None
            yield row, saved, "unregistered" if model and not prior else "exact"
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
    if expected.tag != candidate.tag or expected.product != candidate.product:
        return 0
    same_class = expected.classes and expected.classes == candidate.classes
    same_role = expected.role and expected.role == candidate.role
    # Position or product alone cannot distinguish a replacement charge.
    if not same_role and (expected.role or not same_class):
        return 0
    points = (5 if same_class else 0) + (7 if same_role else 0)
    for attr, weight in (("parent", 2), ("previous", 2), ("following", 2), ("children", 1)):
        target = getattr(expected, attr)
        if target and target == getattr(candidate, attr):
            points += weight
    return points


def recover(row, saved):
    if saved is None:
        return None, "missing"
    best, runner_up, selected = 0, 0, None
    for node in row.iterdescendants():
        if tag(node) != saved.tag:
            continue
        points = score(saved, shape(node, None))
        if points > best:
            best, runner_up, selected = points, best, node
        elif points > runner_up:
            runner_up = points
    if not best:
        return None, "missing"
    if best == runner_up:
        return None, "ambiguous"
    if best - runner_up <= 2:
        return None, "near_tie"
    return selected, "relocated"
