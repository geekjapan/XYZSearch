# SPDX-License-Identifier: AGPL-3.0-or-later
import json
from multiprocessing import get_context
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from worker import Server, Handler


class Extraction(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        server = Server(("127.0.0.1", 0), Handler)
        cls.url = f"http://127.0.0.1:{server.server_port}"
        process = get_context("fork").Process(target=server.serve_forever, daemon=True)
        process.start()
        cls.addClassCleanup(server.server_close)
        cls.addClassCleanup(process.join)
        cls.addClassCleanup(process.terminate)

    def extract(self, path="/extract", **args):
        request = Request(self.url + path, json.dumps(args).encode(),
                          {"Content-Type": "application/json"})
        with urlopen(request, timeout=10) as response:
            return json.load(response)

    def test_validate_arbitrary_nested_output_and_preflight_schema(self):
        schema = {"type": "array", "items": {"$ref": "#/$defs/book"},
                  "$defs": {"book": {"type": "object", "required": ["price"],
                                     "properties": {"price": {"type": "number"}}}}}
        self.assertTrue(self.extract("/validate", schema=schema)["valid"])
        for value, valid in [([{"price": 2.5}], True), ([{"price": "2.5"}], False), (None, False)]:
            self.assertEqual(self.extract("/validate", schema=schema, data=value)["valid"], valid)
        for schema in [{"type": "typo"}, {"items": {"$ref": "https://example.invalid/book"}}]:
            with self.assertRaises(HTTPError) as error:
                self.extract("/validate", schema=schema)
            self.assertEqual(error.exception.code, 400)

    def test_table_after_dom_change_and_missing_cell(self):
        for cell in ["Tea", "<span>Tea</span>"]:
            result = self.extract(
                html=f"<table><tr><td>{cell}</td><td>1</td></tr><tr><td>Coffee</td></tr></table>",
                syntax="css", selector="table tr",
                fields={"name": "td:first-child", "price": "td:nth-child(2)"},
                schema={"properties": {"price": {"type": "string"}}},
            )
            self.assertEqual(result["rows"], [
                {"position": 1, "values": {"name": "Tea", "price": "1"}, "valid": True},
                {"position": 2, "values": {"name": "Coffee", "price": None}, "valid": False},
            ])

    def test_xpath_list_preserves_empty_rows_and_caps_output(self):
        result = self.extract(html="<ul><li></li>" + "<li><b>東京</b></li>" * 50 + "</ul>",
                              syntax="xpath", selector="//li", fields={"city": ".//b"}, schema={})
        self.assertEqual(len(result["rows"]), 50)
        self.assertTrue(result["truncated"])
        self.assertEqual(result["rows"][0]["values"], {"city": None})
        self.assertEqual(result["rows"][1]["values"], {"city": "東京"})

    def test_plain_xpath_cannot_read_private_values_through_predicates(self):
        args = dict(html="""<li><input value='private'><span data-token='secret'>Shown</span>
                            <b data-field='price'>20</b></li>""",
                    syntax="xpath", selector="//li", schema={})
        result = self.extract(**args, fields={
            "private": ".//span[../input[@value='private']]",
            "token": ".//span[@data-token='secret']",
            "price": ".//b[@data-field='price']",
        })
        self.assertEqual(result["rows"][0]["values"], {"private":None,"token":None,"price":"20"})

    def test_generated_paths_round_trip_in_the_same_row(self):
        html = """<ul><li><a href="/first">Tea</a><b>¥10</b><b>¥12</b></li>
                     <li><a href="/second">Coffee</a><b>¥22</b><b>¥23</b></li></ul>"""
        for syntax, selector, fields in [
            ("css", "ul li", {"link": "a", "price": "b:nth-of-type(2)"}),
            ("xpath", "//ul/li", {"link": "./a", "price": "./b[2]"}),
        ]:
            expected = [{"link": "/first", "price": "¥12"}, {"link": "/second", "price": "¥23"}]
            args = dict(html=html, syntax=syntax, schema={}, attributes={"link": "href"})
            result = self.extract(**args, selector=selector, fields=fields, generate=True)
            self.assertEqual([r["values"] for r in result["rows"]], expected)
            self.assertNotIn("model", result)
            for row, values in zip(result["rows"], expected):
                paths = row["selectors"]
                replay = self.extract(**args, selector=paths["row"][syntax],
                                      fields={k: v[syntax] for k, v in paths["fields"].items()})
                self.assertEqual([r["values"] for r in replay["rows"]], [values])

    def test_attributes_only_return_public_values_within_the_row(self):
        html = """<a href="/outside">Other</a>
            <li><input type=hidden value="private"><a href="/item?token=private">Item</a></li>
            <li><a href="https://name:private@invalid.test/">Other</a></li>
            <li><a href="javascript:private">Other</a></li>"""
        args = dict(html=html, syntax="xpath", selector="//li", schema={})
        for attr in ["value", "data-token", "onclick", "style", "nonce", "srcdoc", "cookie"]:
            with self.assertRaises(HTTPError):
                self.extract(**args, fields={"link": ".//input"}, attributes={"link": attr})
        for expr in [".//a/@href", "./../a", ".//a | //a", ".//preceding::a"]:
            with self.assertRaises(HTTPError):
                self.extract(**args, fields={"link": expr}, attributes={"link": "href"})
        result = self.extract(**args, fields={"link": ".//a"}, attributes={"link": "href"})
        self.assertEqual([r["values"]["link"] for r in result["rows"]], [None] * 3)
        self.assertNotIn("private", json.dumps(result))

    def test_recovery_uses_only_the_saved_row_and_abstains_on_uncertainty(self):
        before = """<section><article class="card" data-sku="Q7">
            <h2>Private example</h2><span class="sale" itemprop="price">¥220</span>
            <input type="hidden" name="token" value="private">
            </article></section>"""
        for syntax, selector, price in [("css", ".card", ".sale"), ("xpath", "//article[@class='card']", ".//span[@class='sale']")]:
            args = dict(syntax=syntax, selector=selector, fields={"price": price},
                        schema={"properties": {"price": {"type": "string", "pattern": "^¥[0-9]+$"}}})
            first = self.extract(**args, html=before, capture=True)
            self.assertEqual(first["rows"][0]["values"], {"price": "¥220"})
            for forbidden in ["Q7", "¥220", "Private example", "token", "private", "sale", "itemprop"]:
                self.assertNotIn(forbidden, json.dumps(first["model"], ensure_ascii=False))
            for body, reason, expected in [
                ("<span class='sale'>¥230</span><span itemprop='price'>¥900</span>", "exact", "¥230"),
                ("<span class='new' itemprop='price'>¥230</span>", "relocated", "¥230"),
                ("<div><span itemprop='price'>¥240</span></div>", "relocated", "¥240"),
                ("<span itemprop='price'>¥220</span><span itemprop='price'>¥210</span>", "near_tie", None),
                ("<i><span itemprop='price'>¥220</span></i><i><span itemprop='price'>¥210</span></i>", "ambiguous", None),
                ("<span itemprop='price'>unknown</span>", "type_mismatch", None),
                ("<span itemprop='price'>$220</span>", "type_mismatch", None),
                ("<span itemprop='tax'>¥240</span>", "missing", None),
                ("<div data-sku='Other'><span itemprop='price'>¥500</span></div>", "missing", None),
                ("", "missing", None),
            ]:
                candidate = f"<article class='card' data-sku='Q7'><h2>Example</h2>{body}</article>"
                other = "<article data-sku='New'><span itemprop='price'>¥300</span></article>"
                answer = self.extract(**args, html=other+candidate, model=first["model"], generate=True)
                self.assertEqual(len(answer["rows"]), 1)
                row = answer["rows"][0]
                self.assertEqual(row["decisions"]["price"], reason, body)
                self.assertEqual(row["values"]["price"], expected)
                self.assertEqual(row["valid"], expected is not None)
                self.assertNotIn("model", answer)

    def test_plain_and_generated_fields_ignore_nested_products_but_keep_independent_rows(self):
        html = """<article data-sku='A'><h2>Tea</h2><article data-sku='B'>
                  <h2>Other</h2><b class='price'>30</b></article></article>"""
        for generate in (False, True):
            for syntax, selector, field in [("css","article","b"),("xpath","//article",".//b")]:
                result = self.extract(html=html, syntax=syntax, selector=selector,
                                      fields={"price":field}, schema={}, generate=generate)
                self.assertEqual([r["values"]["price"] for r in result["rows"]], [None, "30"])

    def test_recovery_never_crosses_an_embedded_product_identity(self):
        args = dict(syntax="css", selector="li", fields={"price": "b.sale"}, schema={})
        for before, changed in [
            ("<b class=sale data-sku=A itemprop=price>¥10</b>", "<b data-sku=B itemprop=price>¥20</b>"),
            ("<b class=sale itemprop=price>¥10</b>", "<aside data-sku=B><b itemprop=price>¥20</b></aside>"),
            ("<b class=sale>¥10</b>", "<b class=shipping>¥20</b>"),
        ]:
            model = self.extract(**args, html=f"<li><h2>Tea</h2>{before}</li>", capture=True)["model"]
            result = self.extract(**args, html=f"<li><h2>Tea</h2>{changed}</li>", model=model)
            self.assertIsNone(result["rows"][0]["values"]["price"])
            self.assertEqual(result["rows"][0]["decisions"]["price"], "missing")

        before = "<li data-sku=A><h2>Tea</h2><b class=sale data-field=price>¥10</b></li>"
        model = self.extract(**args, html=before, capture=True)["model"]
        after = "<li data-sku=A><h2>Tea</h2><b class=new data-field=price>¥11</b></li>"
        row = self.extract(**args, html=after, model=model)["rows"][0]
        self.assertEqual(row["values"]["price"], "¥11")
        self.assertEqual(row["decisions"]["price"], "relocated")
        before = "<li><b data-sku=A class=sale>¥10</b></li>"
        model = self.extract(**args, html=before, capture=True)["model"]
        changed = before.replace("sku=A", "sku=B")
        row = self.extract(**args, html=changed, model=model)["rows"][0]
        self.assertIsNone(row["values"]["price"])
        self.assertEqual(row["decisions"]["price"], "identity_mismatch")

    def test_adaptive_extraction_bounds_values_before_accumulating_fields(self):
        from unittest.mock import patch
        import row_selectors
        from worker import extract
        markup = "<article><p>" + "本" * 40001 + "</p></article>"
        for mode in ({"capture": True}, {"generate": True}):
            with patch.object(row_selectors, "value_of", wraps=row_selectors.value_of) as read:
                with self.assertRaises(OverflowError):
                    extract(markup, "css", "article", {"a": "p", "b": "p"}, {}, **mode)
                self.assertEqual(read.call_count, 1)

    def test_exact_match_rejects_a_conflicting_explicit_role(self):
        for syntax, selector, field in [("css", "article", ".cost"),
                                        ("xpath", "//article", ".//b[@class='cost']")]:
            args = dict(syntax=syntax, selector=selector, fields={"price": field},
                        schema={"type": "object", "properties": {"price": {"type": "string"}}})
            for attr in ["itemprop", "data-field", "data-role"]:
                source = f"<article data-sku='A'><b class='cost' {attr}='price'>¥10</b></article>"
                model = self.extract(**args, html=source, capture=True)["model"]
                modified = source.replace("price", "shippingRate").replace("¥10", "¥25").replace(
                    "</article>", f"<b {attr}='price'>¥100</b></article>")
                wrong = self.extract(**args, html=modified, model=model, generate=True)["rows"][0]
                self.assertIsNone(wrong["values"]["price"])
                self.assertFalse(wrong["valid"])
                self.assertEqual(wrong["decisions"]["price"], "role_mismatch")
                self.assertNotIn("price", wrong["selectors"]["fields"])
                unchanged = source.replace(f" {attr}='price'", "").replace("¥10", "¥12")
                row = self.extract(**args, html=unchanged, model=model)["rows"][0]
                self.assertEqual(row["values"]["price"], "¥12")
                self.assertEqual(row["decisions"]["price"], "exact")

    def test_only_a_missing_row_selector_can_relocate_a_row(self):
        args = dict(syntax="css", selector="article.card", fields={"price": ".cost"}, schema={})
        def card(sku, cls, amount):
            return f"<article class='{cls}' data-sku='{sku}'><b class='cost'>{amount}</b></article>"
        model = self.extract(**args, html=card("A","card",7), capture=True)["model"]
        target = card("A","product",8)
        other = card("B","product",9)
        for html, decision, value in [
            (other + target, "relocated", "8"),
            (other, "missing", None),
            (target + target, "ambiguous", None),
        ]:
            row = self.extract(**args, html=html, model=model)["rows"][0]
            self.assertEqual(row["row_match"], decision)
            self.assertEqual(row["values"], {"price":value})
        exact = self.extract(**args, html=card("B","card",9)+target, model=model)
        self.assertEqual([r["values"] for r in exact["rows"]], [{"price":"9"}])
        self.assertEqual(exact["rows"][0]["row_match"], "unregistered")

    def test_bad_schema_or_external_reference(self):
        for schema in [{"type": "invalid"}, {"$ref": "https://example.invalid/schema"}]:
            with self.assertRaises(HTTPError) as error:
                self.extract(html="<li><b>X</b></li>", syntax="css", selector="li",
                             fields={"city": "b"}, schema=schema)
            self.assertEqual(error.exception.code, 400)

    def test_optional_features_observe_worker_limits(self):
        args = dict(html="<ul>"+"<li><b>Tea</b></li>"*51+"</ul>",
                    syntax="css", selector="li", fields={"name":"b"}, schema={})
        response = self.extract(**args, capture=True)
        self.assertTrue(response["truncated"])
        self.assertEqual(len(response["model"]), 50)
        self.assertEqual(len(self.extract(**args, model=response["model"])["rows"]), 50)
        for override, code in [
            (dict(fields={str(i): "b" for i in range(21)}), 400),
            (dict(selector="a"*513), 400),
            (dict(fields={"name":"a"*513}), 400),
            (dict(html="x"*2_000_001), 400),
            (dict(html="<li><b>"+"x"*121000+"</b></li>"), 413),
        ]:
            with self.assertRaises(HTTPError) as error:
                self.extract(**(args|override), generate=True)
            self.assertEqual(error.exception.code,code)

    def test_output_limit(self):
        with self.assertRaises(HTTPError) as error:
            self.extract(html="<li><b>" + "x" * 121000 + "</b></li>", syntax="css",
                         selector="li", fields={"text": "b"}, schema={})
        self.assertEqual(error.exception.code, 413)
