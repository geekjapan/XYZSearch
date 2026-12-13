"""Run a local decision fixture against real Chromium through authenticated XYZSearch tools."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


BOOKS = "https://books.toscrape.com/"
TRAVEL = BOOKS + "catalogue/category/books/travel_2/index.html"
DEMO = "https://demo.playwright.dev/todomvc/"


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        assert self.headers["Authorization"] == "Bearer fixture"
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["response_format"]["type"] == "json_schema"
        variants = body["response_format"]["json_schema"]["schema"]["oneOf"]
        assert all(v["additionalProperties"] is False for v in variants)
        assert 1 <= body["max_tokens"] <= 1024
        messages = body["messages"]
        assert "untrusted" in messages[0]["content"]
        assert "session_id" not in messages[1]["content"]
        request = json.loads(messages[1]["content"])
        page = request["page"]
        self.server.calls.append(page["url"])
        if request["goal"] == "invalid":
            decision = {"action": "execute", "code": "0"}
        elif request["goal"] == "repeat":
            if request["actions_remaining"] == 0:
                assert not page["controls"]
                assert len(variants) == 1 and variants[0]["properties"]["action"]["enum"] == ["finish"]
                decision = {"action": "finish", "answer": "", "quote": ""}
            else:
                decision = {"action": "scroll", "direction": "down"}
        elif request["goal"] == "unsupported quote":
            decision = {"action": "finish", "answer": "Unknown", "quote": "Absent text XYZSearch"}
        elif page["url"] == BOOKS and not request["steps"]:
            decision = {"action": "wait"}
        elif page["url"] == BOOKS:
            assert "A Light in the Attic" in page["markdown"]
            assert [c["label"] for c in page["controls"]] == ["Travel"]
            link = page["controls"][0]
            decision = {"action": "click", "control": link["control"]}
        elif page["url"] == TRAVEL:
            assert "the Himalayas" in page["markdown"]
            decision = {"action": "finish", "answer": "Travel", "quote": "the Himalayas"}
        else:
            assert page["url"].startswith(DEMO)
            decision = {"action": "write", "control": 0, "text": "private"}
        body = json.dumps({"choices": [{"message": {"content": json.dumps(decision)}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


def invoke(goal, *, url=BOOKS, limit=3, path="/api/v1/tools/browser_agent",
           status=200, token="admin"):
    args = (dict(urls=[url], prompt=goal, maxSteps=limit) if path == "/v2/agent"
            else dict(url=url, goal=goal, max_steps=limit))
    req = Request(base + path, json.dumps(args).encode(),
                  {"Content-Type": "application/json", "Authorization": "Bearer " + token})
    try:
        res = urlopen(req, timeout=140)
    except HTTPError as error:
        res = error
    with res:
        result = json.load(res)
        assert res.status == status, (res.status, str(result)[:500])
        return result


def check():
    invoke("Travel", token="restricted", status=422)
    invoke("Travel", url="http://127.0.0.1/", status=422)
    invoke("Travel", limit=0, status=422)
    assert not model.calls
    result = invoke("Select Travel on the homepage", path="/v2/agent")["data"]
    assert result["status"] == "completed" and result["answer"] == "Travel", result
    assert result["sources"] == [BOOKS, TRAVEL] and model.calls == [BOOKS, BOOKS, TRAVEL], result
    assert result["quote"] == "the Himalayas" and len(result["steps"]) == 2
    assert "session_id" not in result
    result = invoke("repeat", limit=1)
    assert result["status"] == "step_limit" and len(result["steps"]) == 1
    invoke("unsupported quote", status=422)
    invoke("write", url=DEMO, status=422)
    invoke("invalid", status=422)
    assert invoke("Travel")["answer"] == "Travel"
    print("Browser agent passed navigation, evidence, limits, refusal and cleanup")


binary = Path(sys.argv[1]).resolve()
assert os.getenv("XYZ_BROWSER_URL")
with tempfile.TemporaryDirectory() as root, HTTPServer(("127.0.0.1", 0), Model) as model:
    model.calls = []
    Thread(target=model.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    Path(root, "settings.toml").write_text(f"""
[research]
enabled=true
base_url="http://127.0.0.1:{model.server_port}/v1"
api_key="fixture"
model="fixture"
[mcp]
http=true
auth_token="admin"
[[mcp.agents]]
name="restricted"
token="restricted"
fetch=true
tools=["browser_agent","browser_create","browser_close"]
""")
    server = subprocess.Popen([binary, "serve", "--profile", "clean", "--config", "settings.toml",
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
        server.terminate()
        server.wait()
