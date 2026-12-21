import base64
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from unittest.mock import patch

import render
from start import config


class Server(BaseHTTPRequestHandler):
    def do_POST(self):
        self.server.firecrawl_marker = self.headers.get("X-XYZSearch-Firecrawl")
        self.server.request_data = (self.path, self.headers.get("Authorization"),
                                    json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(getattr(self.server, "status", 200))
        self.end_headers()
        if self.path == "/session/scrape":
            self.wfile.write(json.dumps(self.server.snapshot, ensure_ascii=False).encode())
            return
        self.wfile.write(json.dumps({
            "success": True,
            "data": {"rawHtml": "<p>Dynamic</p>",
                     "metadata": {"url": "https://example.org/", "statusCode": 200}}
        }).encode())


class Bridge(unittest.TestCase):
    def renderer(self):
        server = HTTPServer(("127.0.0.1", 0), Server)
        self.addCleanup(server.server_close)
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)
        self.server = server
        self.endpoint = f"http://127.0.0.1:{server.server_port}"

    def render(self, html, mode="auto", target="https://example.org/", capture=False, **fields):
        env = {"FIRECRAWL_URL": self.endpoint, "FIRECRAWL_API_KEY": "test", "XYZ_RENDER": mode}
        if capture:
            env["XYZ_RENDER_URL"] = self.endpoint + "/"
        result = subprocess.check_output(
            [sys.executable, str(Path(__file__).with_name("render.py"))],
            input=json.dumps({"url": target, "html": html, "max_bytes": 1024, **fields}).encode(),
            env=env, timeout=15)
        self.message = message = json.loads(result)
        if message["type"] == "blocked":
            return message
        if message["type"] == "error":
            raise ValueError(message["message"])
        return base64.b64decode(message["body"]).decode()

    def test_config(self):
        overlay = tomllib.loads("\n".join(config({"XYZ_MCP_TOKEN": 'abc"def'})))
        self.assertEqual(overlay["mcp"]["auth_token"], 'abc"def')
        self.assertEqual(overlay["search"]["local_index_path"], "/data/index-docs")

    def test_renderer(self):
        self.renderer()
        self.assertEqual(self.render("日本語"), "日本語")
        self.assertEqual(self.render("<script></script>", "off"), "<script></script>")
        self.assertFalse(hasattr(self.server, "request_data"))
        self.assertEqual(self.render("<script src='app.js'></script>", initial_response={}), "<p>Dynamic</p>")
        self.assertEqual(self.server.firecrawl_marker, "1")
        path, auth, params = self.server.request_data
        self.assertNotIn("initialDocument", params)
        self.assertNotIn("html", params)
        self.assertEqual((path, auth, params["url"]), ("/v2/scrape", "Bearer test", "https://example.org/"))
        self.assertEqual((params["waitFor"], params["maxAge"]), (500, 0))
        self.assertEqual(self.render(None, "always"), "<p>Dynamic</p>")
        self.assertEqual(self.server.request_data[2]["maxAge"], 0)
        with self.assertRaisesRegex(ValueError, "Firecrawl rendering failed"):
            self.render(None, target="https://example.org/redirect")

    def test_capture_renderer(self):
        self.renderer()
        url = "https://quotes.toscrape.com/js/"
        html = '<div class="quote"><small class="author">Albert Einstein</small></div>'
        self.server.snapshot = {"url": url, "title": "Quotes to Scrape", "html": html, "statusCode": 200}
        shell = "<script src='app.js'></script>"
        for source, mode, auto in ((None, "auto", False), (shell, "auto", True),
                                   (None, "always", False), (shell, "always", False)):
            self.assertEqual(self.render(source, mode=mode, target=url, capture=True, initial_response={}), html)
            path, auth, params = self.server.request_data
            self.assertNotIn("initialDocument", params)
            self.assertNotIn("html", params)
            self.assertEqual(path, "/session/scrape")
            self.assertIsNone(auth)
            self.assertEqual(params["url"], url)
            self.assertTrue(params["renderOnly"])
            self.assertIs(params.get("autoSnapshot", False), auto)
            self.assertEqual(params["actions"], [{"type": "wait", "milliseconds": 500}])

    def test_capture_preserves_document_access_errors(self):
        self.renderer()
        self.server.status = 502
        for status, challenged in [(200, True), (403, False), (429, False)]:
            self.server.snapshot = {"error": "Document unavailable", "statusCode": status,
                                    "challenged": challenged, "html": "private"}
            self.assertEqual(self.render(None, capture=True),
                             {"type": "blocked", "status_code": status, "challenged": challenged})
        self.server.snapshot = {"error": "Browser operation failed"}
        with self.assertRaisesRegex(ValueError, "Capture rendering failed"):
            self.render(None, capture=True)

    def test_capture_asks_for_a_new_check_before_navigation(self):
        self.renderer()
        self.server.snapshot = {"url": "https://example.org/", "html": "<main>Read</main>",
                                "statusCode": 200}
        page = {"url": "https://example.org/", "html": None, "max_bytes": 1024, "check_navigation": True}
        policy = {"origin": "https://example.org", "delayMs": 150, "rules": []}
        output = subprocess.check_output(
            [sys.executable, str(Path(__file__).with_name("render.py"))],
            input=(json.dumps(page) + "\n" + json.dumps(policy) + "\n").encode(),
            env={"XYZ_RENDER_URL": self.endpoint}, timeout=15)
        self.assertEqual(json.loads(output.splitlines()[0])["type"], "navigate")
        self.assertEqual(self.server.request_data[2].get("robotsPolicy"), policy)

    def test_capture_keeps_visibility_separate_from_html(self):
        self.renderer()
        layout = "+html:2,+body:1,-main:0"
        html = "<main>Example</main>"
        self.server.snapshot = {"url": "https://example.org/", "html": html,
                                "statusCode": 200, "layout": layout}
        self.assertEqual(self.render(None, capture=True), html)
        self.assertEqual(self.message.get("layout"), layout)

    def test_capture_preserves_each_robots_header_for_the_reader(self):
        self.renderer()
        tags = ["unrelated: none", "nosnippet"]
        self.server.snapshot = {"url": "https://example.org/", "html": "<main>Read</main>",
                                "statusCode": 200, "xRobotsTag": tags}
        self.render(None, capture=True)
        self.assertEqual(self.message.get("xRobotsTag"), tags)

    def test_capture_rejects_invalid_snapshot_without_firecrawl_retry(self):
        self.renderer()
        url = "https://example.org/"
        for change in ({"url": url + "redirect"}, {"statusCode": 503}, {"html": "あ" * 342}):
            with self.subTest(change=list(change)):
                self.server.snapshot = {"url": url, "html": "<p>Content</p>", "statusCode": 200, **change}
                with self.assertRaisesRegex(ValueError, "Capture rendering failed"):
                    self.render(None, target=url, capture=True)
                self.assertEqual(self.server.request_data[0], "/session/scrape")

    def test_capture_shares_checked_html_only_during_the_request(self):
        url = "https://example.org/"
        html = "<script>document.title = '記事'</script>"
        headers = {"strict-transport-security": "max-age=31536000"}
        page = {"url": url, "html": html, "initial_response": headers, "max_bytes": 1024}
        env = {"XYZ_RENDER_URL": "http://capture:3000/", "FIRECRAWL_API_KEY": "private"}
        with tempfile.TemporaryDirectory() as directory, patch.object(render, "DOCUMENTS", Path(directory)):
            def receive(endpoint, params, limit):
                self.assertEqual(endpoint, "http://capture:3000/session/scrape")
                token = params["initialDocument"]
                self.assertRegex(token, r"^[0-9a-f]{32}\Z")
                self.assertEqual(params, {"url": url, "owner": "renderer", "renderOnly": True,
                                          "autoSnapshot": True, "initialDocument": token,
                                          "actions": [{"type": "wait", "milliseconds": 500}]})
                file = Path(directory) / token
                self.assertEqual(file.stat().st_mode & 0o777, 0o644)
                self.assertEqual(json.loads(file.read_bytes()), {"url": url, "html": html, "headers": headers})
                return {"url": url, "statusCode": 200, "html": "<p>Rendered</p>"}

            with patch.object(render, "post", receive):
                self.assertEqual(render.render(page, env), "<p>Rendered</p>")
            self.assertEqual(list(Path(directory).iterdir()), [])
            with patch.object(render, "post", side_effect=OSError) as post:
                with self.assertRaises(OSError):
                    render.render({**page, "initial_response": {}}, env)
                post.assert_called_once()
                self.assertIn("initialDocument", post.call_args.args[1])
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_capture_falls_back_without_sharing_input(self):
        url = "https://example.org/"
        page = {"url": url, "html": "<script></script>", "initial_response": {}, "max_bytes": 1024}
        env = {"XYZ_RENDER_URL": "http://capture:3000"}
        reply = {"url": url, "statusCode": 200, "html": "<p>Rendered</p>"}
        with tempfile.TemporaryDirectory() as directory, patch.object(render, "DOCUMENTS", Path(directory)):
            def fresh(request, config):
                with patch.object(render, "post", return_value=reply) as post:
                    self.assertEqual(render.render(request, config), reply["html"])
                    post.assert_called_once()
                    self.assertNotIn("initialDocument", post.call_args.args[1])

            fresh(page, {**env, "XYZ_RENDER": "always"})
            fresh({**page, "html": None}, env)
            fresh(page, {"XYZ_RENDER_URL": "http://capture:3000/custom"})
            fresh({**page, "initial_response": None}, env)
            with patch.object(render, "DOCUMENTS", Path(directory) / "absent"):
                fresh(page, env)
            with patch.object(Path, "chmod", side_effect=OSError):
                fresh(page, env)
            self.assertEqual(list(Path(directory).iterdir()), [])
            token = "a" * 32
            owned = Path(directory) / token
            owned.write_text("another request")
            with patch.object(render.secrets, "token_hex", return_value=token):
                fresh(page, env)
            self.assertEqual(owned.read_text(), "another request")

    def test_capture_reclaims_abandoned_files_only_after_expiry(self):
        page = {"url": "https://example.org/", "html": "<script></script>",
                "initial_response": {}, "max_bytes": 1024}
        env = {"XYZ_RENDER_URL": "http://capture:3000"}
        reply = {"url": page["url"], "statusCode": 200, "html": "<p>Rendered</p>"}
        with tempfile.TemporaryDirectory() as tmp, patch.object(render, "DOCUMENTS", Path(tmp)):
            abandoned, active, unrelated, link = (Path(tmp) / name for name in
                                                  ("a" * 32, "b" * 32, "notes", "c" * 32))
            for path in abandoned, active, unrelated:
                path.touch()
            for path in abandoned, unrelated:
                os.utime(path, (1, 1))
            link.symlink_to(unrelated)
            with patch.object(render, "post", return_value=reply) as post:
                self.assertEqual(render.render(page, env), reply["html"])
                self.assertIn("initialDocument", post.call_args.args[1])
            self.assertEqual(set(Path(tmp).iterdir()), {active, unrelated, link})


if __name__ == "__main__":
    unittest.main()
