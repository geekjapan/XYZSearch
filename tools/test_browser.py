"""Exercise the local web UI and renderer with real Chromium and a fixture v2 endpoint."""
import base64
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.request import urlopen

from playwright.sync_api import sync_playwright
from test_restore import fixture


def test_bridge(page):
    url = "https://example.org/article"
    html = """<main></main><script>
      document.querySelector("main").textContent=["動的","な","本文"].join("")
    </script>"""
    page.route(url, lambda route: route.fulfill(content_type="text/html; charset=utf-8", body=html))

    class Render(BaseHTTPRequestHandler):
        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert self.path == "/v2/scrape" and data["url"] == url
            assert data["formats"] == ["rawHtml"]
            page.goto(url)
            page.get_by_text("動的な本文").wait_for()
            response = {"success": True, "data": {"rawHtml": page.content()}}
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(response).encode())

    script = Path(__file__).resolve().parents[1] / "deploy/render.py"
    with HTTPServer(("127.0.0.1", 0), Render) as server:
        server.timeout = 6
        env = dict(os.environ, XYZ_RENDER="auto", FIRECRAWL_API_KEY="",
                   FIRECRAWL_URL=f"http://127.0.0.1:{server.server_port}")
        with subprocess.Popen([sys.executable, script], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              env=env, text=True) as process:
            request = {"url": url, "html": html, "max_bytes": 4096}
            print(json.dumps(request), file=process.stdin, flush=True)
            server.handle_request()
            result = json.loads(process.communicate(timeout=8)[0])
            assert "<main>動的な本文</main>" in base64.b64decode(result["body"]).decode()


@contextmanager
def running_site(page, binary, root, *args):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    config = root / "settings.private.toml"
    config.write_text('[mcp]\nauth_token="browser-test"\n[[mcp.agents]]\nname="user"\ntoken="user-test"\ntools=["search"]\n')
    server = subprocess.Popen([binary, "serve", "--config", config, *args,
                               "--bind", "127.0.0.1", "--port", str(port)], cwd=root,
                              env=dict(os.environ, XYZ_JOB_DIR=str(root / "jobs")))
    try:
        for _ in range(100):
            try:
                urlopen(origin + "/healthz", timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        page.route("**/*", lambda route: route.continue_() if route.request.url.startswith(origin + "/")
                   else route.abort())
        yield origin
    finally:
        server.terminate()
        server.wait(timeout=10)


def check_mobile_search(page):
    for width in (320, 390, 768, 1024):
        page.set_viewport_size(dict(width=width, height=800))
        assert page.evaluate("document.documentElement.scrollWidth") <= width, width
        for control in ('input[name="q"]', '[name="mode"]', '[name="time_range"]', "button"):
            box = page.locator("#search-form " + control).first.bounding_box()
            assert box and 0 <= box["x"] < box["x"] + box["width"] <= width, (control, width, box)
        assert page.locator(".tabs").evaluate("""tabs => {
            tabs.scrollLeft = 0;
            const start = tabs.firstElementChild.getBoundingClientRect().left;
            const bounds = tabs.getBoundingClientRect();
            tabs.scrollLeft = tabs.scrollWidth;
            const end = tabs.lastElementChild.getBoundingClientRect().right;
            tabs.scrollLeft = 0;
            return start >= bounds.left - 1 && end <= bounds.right + 1;
        }"""), width
    page.set_viewport_size(dict(width=1280, height=800))


def test_ui(page, binary, root):
    fixture(root, binary)
    with running_site(page, binary, root, "--profile", "clean") as origin:
        page.goto(origin)
        check_mobile_search(page)
        page.fill('[name="q"]', "復旧試験")
        page.select_option('[name="mode"]', "local")
        page.click('#search-form button')
        page.locator('a[href="https://en.wikipedia.org/wiki/Recovery"]').first.wait_for()
        assert page.locator('[name="mode"]').first.input_value() == "local"
        check_mobile_search(page)
        page.goto(origin + "/themes")
        page.fill("#key", "browser-test")
        for topic in ("情報検索", "Rust"):
            page.fill('[name="name"]', topic)
            page.fill('[name="seeds"]', "https://example.org/")
            page.fill('[name="keywords"]', topic + ", search")
            page.click("#editor button")
            page.wait_for_function("(name) => document.querySelector('#themes').value === name", arg=topic)
        page.reload()
        page.fill("#key", "browser-test")
        page.click("#load")
        page.wait_for_function("document.querySelector('#themes').options.length === 2")
        page.select_option("#themes", "情報検索")
        assert page.input_value('[name="keywords"]') == "情報検索, search"


def test_suggestions(page, binary, root):
    with running_site(page, binary, root) as origin:
        page.goto(origin + "/?mode=local&autocomplete=wikipedia")
        page.evaluate("""() => {
            window.requests = [];
            window.fetch = async url => { window.requests.push(url); return new Response('[]'); };
        }""")
        for mode in ("local", "external", "auto", "hybrid", "local_first", "local"):
            page.select_option('[name="mode"]', mode)
            page.fill('[name="q"]', "needle " + mode)
            calls = page.evaluate("() => window.requests.splice(0)")
            if mode in ("external", "hybrid"):
                assert len(calls) == 1 and "backend=wikipedia" in calls[0], (mode, calls)
            else:
                assert not calls, (mode, calls)


if __name__ == "__main__":
    with sync_playwright() as playwright, tempfile.TemporaryDirectory() as tmp:
        browser = playwright.chromium.launch()
        try:
            server = (Path(sys.argv[1]).resolve(), Path(tmp))
            for test, args in [(test_bridge, ()), (test_ui, server), (test_suggestions, server)]:
                page = browser.new_page()
                page.set_default_timeout(6000)
                test(page, *args)
                page.close()
                print(test.__name__, "OK")
        finally:
            browser.close()
