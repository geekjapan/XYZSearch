"""Exercise XYZSearch REST tools with a running capture worker and Playwright demo."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


URL = "https://demo.playwright.dev/todomvc/"
actions = [
    {"type": "write", "selector": ".new-todo", "text": "XYZSearch fixture"},
    {"type": "press", "key": "Enter"},
    {"type": "wait", "milliseconds": 200},
]


def call(tool, token="alice", expect=200, **arguments):
    req = Request(base + "/api/v1/tools/" + tool, json.dumps(arguments).encode(),
                  {"Content-Type": "application/json", "Authorization": "Bearer " + token})
    try:
        reply = urlopen(req, timeout=60)
    except HTTPError as error:
        reply = error
    with reply:
        result = json.load(reply)
        assert reply.status == expect, (tool, reply.status, str(result)[:300])
        return result


def check():
    call("browser_create", url="http://127.0.0.1/", expect=422)
    call("browser_create", token="no-fetch", url=URL, expect=422)
    call("scrape_page", token="no-interact", url=URL, actions=actions, expect=422)
    page = call("browser_create", url=URL)
    sid = page["session_id"]
    try:
        call("interact", token="bob", session_id=sid, actions=[], expect=422)
        call("interact", session_id=sid, actions=actions)
        page = call("interact", session_id=sid, actions=[])
        assert "XYZSearch fixture" in page["markdown"], page
        page = call("interact", session_id=sid, actions=[
            {"type": "click", "selector": ".toggle"},
            {"type": "scroll", "direction": "down"},
        ])
        assert any("Clear completed" in c["label"] for c in page["controls"]), page
    finally:
        call("browser_close", session_id=sid)
    call("interact", session_id=sid, actions=[], expect=422)
    page = call("scrape_page", url=URL, actions=actions)
    assert "XYZSearch fixture" in page["markdown"], page
    sid = call("browser_create", url="https://books.toscrape.com/")["session_id"]
    try:
        result = call("interact", session_id=sid, actions=[
            {"type": "click", "selector": "li.next a"},
            {"type": "wait", "selector": "li.previous a"},
        ])
        assert result["url"].endswith("/catalogue/page-2.html"), result["url"]
        assert "In Her Wake" in result["markdown"], result["markdown"][:300]
    finally:
        call("browser_close", session_id=sid)
    print("Browser ownership, access, interaction, cleanup and scrape actions passed")


binary = str(Path(sys.argv[1]).resolve())
assert os.environ.get("XYZ_BROWSER_URL")
with tempfile.TemporaryDirectory() as root:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    with open(Path(root, "settings.toml"), "w") as settings:
        print('[mcp]\nhttp=true\nauth_token="test-admin"', file=settings)
        for name in ("alice", "bob", "no-fetch", "no-interact"):
            tools = ["browser_create", "browser_close", "scrape_page"]
            if name != "no-interact":
                tools.append("interact")
            print(f'[[mcp.agents]]\nname="{name}"\ntoken="{name}"\n'
                  f'fetch={json.dumps(name != "no-fetch")}\ntools={json.dumps(tools)}', file=settings)
    proc = subprocess.Popen([binary, "serve", "--profile", "clean", "--config", "settings.toml",
                             "--port", str(port)], cwd=root,
                            env=dict(os.environ, XYZ_ALLOW_FETCH="1", XYZ_TOOLS="full", XYZ_JOB_DIR=root))
    try:
        for _ in range(100):
            try:
                urlopen(base + "/healthz", timeout=1).close()
                break
            except OSError:
                time.sleep(.05)
        check()
    finally:
        proc.terminate()
        proc.wait()
