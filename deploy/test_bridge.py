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
        self.wfile.write(b'{"success": true, "data": {"rawHtml": "<p>Dynamic</p>"}}')


class Bridge(unittest.TestCase):
    def test_config(self):
        overlay = tomllib.loads("\n".join(config({"XYZ_MCP_TOKEN": 'abc"def'})))
        self.assertEqual(overlay["mcp"]["auth_token"], 'abc"def')
        self.assertEqual(overlay["search"]["local_index_path"], "/data/index-docs")

    def test_renderer(self):
        with HTTPServer(("127.0.0.1", 0), Server) as server:
            worker = threading.Thread(target=server.serve_forever)
            worker.start()
            self.addCleanup(worker.join)
            self.addCleanup(server.shutdown)
            url = "https://example.org/"
            def render(html):
                result = subprocess.check_output(
                    [sys.executable, str(Path(__file__).with_name("render.py"))],
                    input=json.dumps({"url": url, "html": html, "max_bytes": 1024}).encode(),
                    env={"FIRECRAWL_URL": f"http://127.0.0.1:{server.server_port}", "FIRECRAWL_API_KEY": "test"})
                return base64.b64decode(json.loads(result)["body"]).decode()
            self.assertEqual(render("日本語"), "日本語")
            self.assertFalse(hasattr(server, "request_data"))
            self.assertEqual(render("<script src='app.js'></script>"), "<p>Dynamic</p>")
            path, auth, params = server.request_data
            self.assertEqual((path, auth, params["url"]), ("/v2/scrape", "Bearer test", url))


if __name__ == "__main__":
    unittest.main()
