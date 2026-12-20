import base64
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import subprocess
import sys
import threading
import tomllib
import unittest

from start import config


class Server(BaseHTTPRequestHandler):
    def do_POST(self):
        self.server.request_data = (self.path, self.headers.get("Authorization"),
                                    json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(200)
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

    def render(self, html, mode="auto", target="https://example.org/", capture=False):
        env = {"FIRECRAWL_URL": self.endpoint, "FIRECRAWL_API_KEY": "test", "XYZ_RENDER": mode}
        if capture:
            env["XYZ_RENDER_URL"] = self.endpoint + "/"
        result = subprocess.check_output(
            [sys.executable, str(Path(__file__).with_name("render.py"))],
            input=json.dumps({"url": target, "html": html, "max_bytes": 1024}).encode(),
            env=env, timeout=15)
        message = json.loads(result)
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
        self.assertEqual(self.render("<script src='app.js'></script>"), "<p>Dynamic</p>")
        path, auth, params = self.server.request_data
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
            self.assertEqual(self.render(source, mode=mode, target=url, capture=True), html)
            path, auth, params = self.server.request_data
            self.assertEqual(path, "/session/scrape")
            self.assertIsNone(auth)
            self.assertEqual(params["url"], url)
            self.assertTrue(params["renderOnly"])
            self.assertIs(params.get("autoSnapshot", False), auto)
            self.assertEqual(params["actions"], [{"type": "wait", "milliseconds": 500}])

    def test_capture_rejects_invalid_snapshot_without_firecrawl_retry(self):
        self.renderer()
        url = "https://example.org/"
        for change in ({"url": url + "redirect"}, {"statusCode": 503}, {"html": "あ" * 342}):
            with self.subTest(change=list(change)):
                self.server.snapshot = {"url": url, "html": "<p>Content</p>", "statusCode": 200, **change}
                with self.assertRaisesRegex(ValueError, "Capture rendering failed"):
                    self.render(None, target=url, capture=True)
                self.assertEqual(self.server.request_data[0], "/session/scrape")


if __name__ == "__main__":
    unittest.main()
