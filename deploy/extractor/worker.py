# SPDX-License-Identifier: AGPL-3.0-or-later
"""Extract rows or validate JSON. No browser or URL fetcher is used."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
import signal
from socketserver import ForkingMixIn

os.environ["LITELLM_LOCAL_MODEL_COST_MAP"] = "True"

from crawl4ai import JsonCssExtractionStrategy, JsonXPathExtractionStrategy
from jsonschema import Draft202012Validator
from lxml import etree
from referencing import Registry
from scrapling import Selector
import soupsieve

import row_selectors


def schema_validator(schema):
    if not isinstance(schema, dict) or len(json.dumps(schema, ensure_ascii=False).encode()) > 16_384:
        raise ValueError
    Draft202012Validator.check_schema(schema)
    # Preflight every branch, even if the model will not select it.
    pending = [schema]
    while pending:
        node = pending.pop()
        if isinstance(node, dict):
            for key, value in node.items():
                if key in ("$ref", "$dynamicRef", "$recursiveRef") and isinstance(value, str):
                    if not value.startswith("#"):
                        raise ValueError
                pending.append(value)
        elif isinstance(node, list):
            pending.extend(node)
    return Draft202012Validator(schema, registry=Registry())


def validate(schema, data=...):
    validator = schema_validator(schema)
    return {"valid": data is ... or validator.is_valid(data)}


def extract(html, syntax, selector, fields, schema, generate=False, attributes=None,
            capture=False, model=None):
    if not (1 <= len(fields) <= 20 and 1 <= len(selector) <= 512):
        raise ValueError
    if len(html.encode()) > 2_000_000:
        raise ValueError
    validator = schema_validator(schema)
    if generate or attributes or capture or model is not None:
        return row_selectors.extract(html, syntax, selector, fields, validator,
                                     attributes=attributes or {}, generate=generate,
                                     capture=capture, model=model)
    # A predicate can probe attributes even when the field only returns text.
    document = Selector(root=row_selectors.public_document(html))
    if syntax == "css":
        elements = document.css(selector)
        strategy = JsonCssExtractionStrategy
    elif syntax == "xpath":
        elements = document.xpath(selector)
        strategy = JsonXPathExtractionStrategy
    else:
        raise ValueError
    specs = []
    for name, expression in fields.items():
        if not (1 <= len(name) <= 64 and 1 <= len(expression) <= 512):
            raise ValueError
        if syntax == "css":
            soupsieve.compile(expression)
        elif expression.startswith("./"):
            etree.XPath(expression)
        else:
            raise ValueError
        specs.append({"name": name, "selector": expression, "type": "text"})

    rows = []
    remaining = row_selectors.RESPONSE_LIMIT
    for position, element in enumerate(elements[:50], 1):
        # A separate fragment keeps missing rows aligned with their source position.
        parser = strategy({"baseSelector": element.tag if syntax == "css" else ".",
                           "fields": specs,
                           "baseFields": [{"name": "", "type": "text"}]})
        item = parser.extract("", row_selectors.public_fragment(element))[0]
        values = {name: item.get(name) for name in fields}
        remaining -= len(json.dumps(values, ensure_ascii=False).encode())
        if remaining < 0:
            raise OverflowError
        rows.append({"position": position, "values": values, "valid": validator.is_valid(values)})
    return {"rows": rows, "truncated": len(elements) > 50}


class Server(ForkingMixIn, HTTPServer):
    max_children = 2

    def finish_request(self, request, client_address):
        signal.alarm(8)
        super().finish_request(request, client_address)


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        operation = {"/extract": extract, "/validate": validate}.get(self.path)
        if not operation:
            return self.send_error(404)
        try:
            length = int(self.headers.get("Content-Length", 0))
            limit = 100_000 if operation is validate else 4_500_000
            if not 0 < length <= limit:
                return self.send_error(413)
            result = operation(**json.loads(self.rfile.read(length)))
            body = json.dumps(result, ensure_ascii=False).encode()
        except OverflowError:
            return self.send_error(413)
        except Exception:
            return self.send_error(400, "Invalid extraction input")
        if len(body) > row_selectors.RESPONSE_LIMIT:
            return self.send_error(413)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    Server((os.getenv("BIND", "127.0.0.1"), 8090), Handler).serve_forever()
