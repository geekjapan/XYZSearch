"""Live user journeys against a disposable XYZSearch server. See docs/scenarios.md."""
import base64
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from mcp_http import mcp_client

BOOKS = "https://books.toscrape.com/"
TRAVEL = BOOKS + "catalogue/category/books/travel_2/index.html"
EXAMPLE = "https://example.org/"
PDF = "https://www.w3.org/WAI/ER/tests/xhtml/testfiles/resources/pdf/dummy.pdf"
MODEL = os.getenv("XYZ_TEST_MODEL")


class Workflow(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        self.base = f"http://127.0.0.1:{port}"
        self.token = secrets.token_hex(16)
        config = f"""
[server]
base_url="{self.base}"
[mcp]
http=true
auth_token="{self.token}"
"""
        if MODEL:
            config += f"""
[research]
enabled=true
model={json.dumps(MODEL)}
base_url="http://127.0.0.1:11434/v1"
api_key="ollama"
timeout=75
deadline=100
"""
        Path(root.name, "settings.toml").write_text(config)
        env = dict(os.environ, XYZ_ALLOW_FETCH="1", XYZ_ALLOW_INDEX="1", XYZ_TOOLS="full",
                   XYZ_JOB_DIR=root.name, XYZ_MCP_TOKEN=self.token, XYZ_WEBHOOK_URL="",
                   XYZ_SCREENSHOT_URL=os.environ["XYZ_BROWSER_URL"],
                   XYZ_EXTRACTOR_URL="http://127.0.0.1:8090")
        server = subprocess.Popen([binary, "serve", "--bind", "127.0.0.1", "--profile", "clean",
                                   "--config", "settings.toml", "--port", str(port)], cwd=root.name, env=env)
        self.addCleanup(server.wait, timeout=10)
        self.addCleanup(server.terminate)
        for _ in range(100):
            try:
                urlopen(self.base + "/healthz", timeout=1).close()
                return
            except OSError:
                time.sleep(.05)
        self.fail("XYZSearch did not start")

    def v2(self, path, body=None, *, status=200, method=None):
        data = json.dumps(body).encode() if body is not None else None
        request = Request(self.base + "/v2/" + path, data, method=method, headers={
            "Authorization": "Bearer " + self.token, "Content-Type": "application/json"})
        try:
            reply = urlopen(request, timeout=135)
        except HTTPError as error:
            reply = error
        with reply:
            result = json.load(reply)
            self.assertEqual(reply.status, status, str(result)[:400])
            self.assertEqual(result["success"], status == 200, str(result)[:400])
            return result

    def wait_index(self, call, job, term, count):
        for _ in range(120):
            job = call("get_job_status", job_id=job["job_id"])
            if job["status"] not in ("queued", "running"):
                break
            time.sleep(.3)
        self.assertEqual(job["status"], "completed", job)
        self.assertEqual(job["indexed"], count, job)
        for _ in range(25):
            result = call("search", query=term, mode="local")
            if len(result["results"]) == count:
                return result
            time.sleep(.2)
        self.fail(f"Expected {count} local hits for {term}, got {len(result['results'])}")

    @unittest.skipUnless(os.getenv("XYZ_TEST_CATALOG") == "1", "set XYZ_TEST_CATALOG=1 for 20 pages")
    def test_catalog_names(self):
        # Compare the rendered heading to the independent cover image metadata in static HTML.
        from html.parser import HTMLParser

        class Covers(HTMLParser):
            first = None

            def handle_starttag(self, tag, attrs):
                attrs = dict(attrs)
                if tag == "img" and "thumbnail" in attrs.get("class", "").split() and self.first is None:
                    self.first = attrs["alt"]

        for number in range(1, 21):
            url = BOOKS + f"catalogue/page-{number}.html"
            with self.subTest(page=number):
                parser = Covers()
                parser.feed(self.v2("scrape", dict(url=url, formats=["rawHtml"]))["data"]["rawHtml"])
                self.assertTrue(parser.first)
                time.sleep(1)
                goal = "最初の書籍名を教えてください" if number % 2 else "Give me the first book title."
                data = self.v2("agent", dict(urls=[url], prompt=goal, maxSteps=1))["data"]
                self.assertEqual(data["model_calls"], 0)
                self.assertEqual(data["answer"], parser.first)
                self.assertEqual(data["quote"], parser.first)
                self.assertEqual(data["source_url"], url)
            time.sleep(1)

    def test_bilingual_index(self):
        call = mcp_client(self.base, self.token)
        urls = ["https://docs.python.org/ja/3/tutorial/index.html",
                "https://docs.python.org/3/tutorial/index.html"]
        job = call("batch_scrape", urls=urls, index=True)
        result = self.wait_index(call, job, "Python", 2)
        self.assertFalse(result["fallback_used"])
        self.assertCountEqual([r["url"] for r in result["results"]], urls)
        for term, url in zip(["Python チュートリアル", "Python tutorial"], urls):
            hits = self.v2("search", dict(query=term, mode="local"))
            self.assertFalse(hits["fallbackUsed"])
            self.assertEqual(hits["data"]["web"][0]["url"], url)

    def test_index_search_map_read(self):
        call = mcp_client(self.base, self.token)
        query = dict(query="Himalayas", mode="local")
        before = call("search", **query)
        self.assertFalse(before["fallback_used"])
        self.assertEqual(before["results"], [])
        job = call("crawl_site", url=TRAVEL, max_depth=0, max_pages=1, index=True)
        result = self.wait_index(call, job, "Himalayas", 1)
        self.assertFalse(result["fallback_used"])
        self.assertEqual([r["url"] for r in result["results"]], [TRAVEL])
        mapped = call("map_site", url=BOOKS, sitemap="skip", links=False, search="Travel")
        self.assertFalse(mapped["fallback_used"])
        self.assertEqual([(u["source"], u["url"]) for u in mapped["data"][0]["urls"]],
                         [("search", TRAVEL)])
        hits = self.v2("search", dict(query, mode="auto", scrapeOptions={"formats": ["markdown"]}))
        self.assertFalse(hits["fallbackUsed"])
        page = hits["data"]["web"][0]
        self.assertEqual(page["url"], TRAVEL)
        self.assertIn("the Himalayas", page["markdown"])
        excluded = self.v2("search", dict(query, excludeDomains=["books.toscrape.com"]))
        self.assertEqual(excluded["data"]["web"], [])
        self.assertFalse(excluded["fallbackUsed"])

    def wait_job(self, path):
        for _ in range(100):
            job = self.v2(path)
            if job["status"] != "scraping":
                return job
            time.sleep(.4)
        self.fail(f"Job timed out: {path}")

    def test_discovery_and_batch(self):
        results = self.v2("map", dict(url=BOOKS, sitemap="skip", links=True,
                                      search="travel", limit=2))
        self.assertEqual(results["links"], [{"url": TRAVEL}])
        path = "batch/scrape"
        discovered = results["links"][0]["url"]
        urls = [discovered, discovered + "#top", EXAMPLE]
        job = self.v2(path, dict(urls=urls))
        path += "/" + job["id"]
        first = self.wait_job(path + "?limit=1")
        self.assertEqual((first["status"], first["total"], first["completed"]), ("completed", 2, 2))
        self.assertEqual(len(first["data"]), 1)
        self.assertIn("the Himalayas", first["data"][0]["markdown"])
        self.assertEqual(first["next"], self.base + "/v2/" + path + "?skip=1&limit=1")
        last = self.v2(path + "?skip=1&limit=1")
        self.assertNotIn("next", last)
        self.assertEqual(last["data"][0]["metadata"]["sourceURL"], EXAMPLE)
        self.assertIn("documentation examples", last["data"][0]["markdown"])

    def test_crawl_scope(self):
        job = self.v2("crawl", dict(url=BOOKS, limit=3, maxDiscoveryDepth=1,
                                     includePaths=["/catalogue/category/books/travel_2/"]))
        result = self.wait_job("crawl/" + job["id"])
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result["completed"], 2)
        self.assertEqual([d["metadata"]["sourceURL"] for d in result["data"]], [BOOKS, TRAVEL])
        self.assertIn("the Himalayas", result["data"][1]["markdown"])

    def test_cancel_crawl(self):
        job = self.v2("crawl", dict(url=BOOKS, limit=5, maxDiscoveryDepth=1))
        path = "crawl/" + job["id"]
        self.v2(path, method="DELETE")
        result = self.wait_job(path)
        self.assertEqual(result["status"], "cancelled")
        self.assertLess(result["total"], 5)

    def test_interact_across_apis(self):
        call = mcp_client(self.base, self.token)
        sid = self.v2("browser", dict(url=BOOKS))["id"]
        path = "interact/" + sid
        try:
            page = call("interact", session_id=sid, actions=[
                {"type": "click", "selector": "li.next a"},
                {"type": "wait", "selector": "li.previous a"}])
            self.assertIn("In Her Wake", page["markdown"])
            view = self.v2(path + "/execute", dict(actions=[]))
            self.assertEqual(view["data"]["url"], BOOKS + "catalogue/page-2.html")
            self.assertIn("In Her Wake", view["output"])
        finally:
            self.v2(path, method="DELETE")
        self.v2(path + "/execute", dict(actions=[]), status=422)

    def test_screenshot(self):
        params = dict(url=EXAMPLE, formats=["screenshot", "markdown"])
        self.v2("scrape", dict(params, waitFor=100), status=422)
        data = self.v2("scrape", params)["data"]
        self.assertIn("documentation examples", data["markdown"])
        prefix, image = data["screenshot"].split(",", 1)
        self.assertEqual(prefix, "data:image/jpeg;base64")
        raw = base64.b64decode(image, validate=True)
        self.assertTrue(raw.startswith(bytes.fromhex("ffd8ff")) and raw.endswith(bytes.fromhex("ffd9")))

    def test_pdf_without_ocr(self):
        call = mcp_client(self.base, self.token)
        data = call("parse_document", url=PDF, ocr="never")
        self.assertEqual(data["markdown"].strip(), "Dummy PDF file")
        self.assertEqual(data["ocr_pages"], [])
        self.assertEqual(data["blocks"][0]["number"], 1)

    def test_selectors(self):
        call = mcp_client(self.base, self.token)
        for syntax, selector, field in [("css", "article.product_pod", "h3 a"),
                                         ("xpath", "//article", ".//h3/a")]:
            with self.subTest(syntax=syntax):
                result = call("extract_rows", url=TRAVEL, syntax=syntax, selector=selector,
                              fields={"book": field}, schema={"required": ["book"]})
                self.assertEqual(result["source_url"], TRAVEL)
                row = result["rows"][0]
                self.assertTrue(row["valid"])
                self.assertEqual(row["values"]["book"], "It's Only the Himalayas")

    def test_monitor_multiple(self):
        call = mcp_client(self.base, self.token)
        created = call("monitor_create", urls=[EXAMPLE, TRAVEL], interval_seconds=0)
        key = dict(monitor_id=created["monitor_id"])
        for state in ("baseline", "unchanged"):
            summary = call("monitor_check", **key)
            self.assertEqual(summary["status"], state, summary)
            self.assertEqual(summary["failed_urls"], [])
            self.assertEqual(summary["pending_notifications"], 0)
        call("monitor_stop", **key)
        history = call("monitor_history", **key)
        self.assertFalse(history["monitor"]["active"])
        self.assertEqual(history["changes"], [])

    def test_action_failure_releases_capacity(self):
        self.v2("scrape", dict(url=EXAMPLE, actions=[{"type": "click", "selector": "#missing"}]),
                status=422)
        sessions = []
        try:
            for _ in range(2):
                sessions.append(self.v2("browser", dict(url=EXAMPLE))["id"])
            self.assertNotEqual(sessions[0], sessions[1])
            self.v2("browser", dict(url=EXAMPLE), status=422)
        finally:
            for sid in sessions:
                self.v2("browser/" + sid, method="DELETE")

    def test_invalid_options(self):
        for path, args in [
            ("map", dict(url=BOOKS, limit=201)),
            ("map", dict(url=BOOKS, sitemap="unknown")),
            ("crawl", dict(url=BOOKS, maxDiscoveryDepth=6)),
            ("crawl", dict(url=BOOKS, includePaths=["catalogue"])),
            ("batch/scrape", dict(urls=[EXAMPLE] * 101)),
            ("scrape", dict(url=BOOKS, keepSession=True, actions=[{"type": "scrape"}])),
            ("search", dict(query="books", mode="local", sources=["news"], scrapeOptions={})),
        ]:
            with self.subTest(path=path, fields=list(args)):
                self.v2(path, args, status=422)

    @unittest.skipUnless(MODEL, "set XYZ_TEST_MODEL for Ollama")
    def test_model_extract(self):
        schema = dict(type="object", properties={"title": {"type": "string"}},
                      required=["title"], additionalProperties=False)
        result = self.v2("extract", dict(urls=[EXAMPLE], schema=schema,
                                         prompt="Read the page title, return it as the title field."))
        self.assertEqual(result["sources"], [EXAMPLE])
        self.assertEqual(result["data"], {"title": "Example Domain"})

    @unittest.skipUnless(MODEL, "set XYZ_TEST_MODEL for Ollama")
    def test_model_select_evidence(self):
        prompt = "Which domain is described here? Return its name as shown on this page."
        result = self.v2("agent", dict(urls=[EXAMPLE], prompt=prompt, maxSteps=1))["data"]
        self.assertEqual(result["status"], "completed", result)
        self.assertGreater(result["model_calls"], 0)
        self.assertEqual(result["evidence_id"], result["evidence"][0]["id"])
        self.assertEqual(result["quote"], result["evidence"][0]["text"])
        self.assertIn("Example Domain", result["answer"])
        self.assertIn("Example Domain", result["quote"])

    def test_model_direct(self):
        prompt = "Give the title of this page with the exact quote. Finish immediately."
        result = self.v2("agent", dict(urls=[EXAMPLE], prompt=prompt, maxSteps=1))["data"]
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result["source_url"], EXAMPLE)
        self.assertEqual(result["steps"], [])
        self.assertEqual(result["model_calls"], 0)
        self.assertEqual(result["evidence"][0]["kind"], "title")
        self.assertIn("Example Domain", result["answer"])
        self.assertIn("Example Domain", result["quote"])

    def test_model_navigation(self):
        prompt = ("Click the Travel link on the homepage. On the Travel category page, "
                  "answer with its first book's title. Quote the exact book title from the Travel page.")
        result = self.v2("agent", dict(urls=[BOOKS], prompt=prompt, maxSteps=3))["data"]
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result["source_url"], TRAVEL)
        self.assertEqual(result["model_calls"], 0)
        self.assertEqual(result["evidence"][0]["kind"], "product")
        self.assertEqual(len(result["steps"]), 1)
        self.assertIn("It's Only the Himalayas", result["answer"])
        self.assertIn("It's Only the Himalayas", result["quote"])


if __name__ == "__main__":
    binary = Path(sys.argv.pop(1)).resolve()
    unittest.main(verbosity=2)
